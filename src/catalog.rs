use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OptionalExtension,
};
use serde::Serialize;

use crate::error::CliError;
use crate::oplog::{
    apply_journal_op, commit_and_journal, ensure_no_sibling_tag_clash, JournalOp, MutationOptions,
    MutationReport,
};
use crate::schema::seed::{
    COLOR_LABEL_TAGS, INTERNAL_TAGS_ROOT, INTERNAL_TAG_PROPERTY, PICK_LABEL_TAGS,
};
use crate::schema::{count_visible_duplicates, open_for_read, resolve_album_root_path};

#[derive(Debug, Clone, Serialize)]
pub struct CollectionRootEntry {
    pub id: i64,
    pub label: Option<String>,
    pub identifier: Option<String>,
    pub specific_path: Option<String>,
    pub resolved_path: Option<String>,
    pub case_sensitivity: Option<i64>,
    pub album_count: i64,
    pub item_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlbumEntry {
    pub id: i64,
    pub album_root_id: i64,
    pub root_label: Option<String>,
    pub relative_path: String,
    pub full_path: Option<String>,
    pub date: Option<String>,
    pub caption: Option<String>,
    pub item_count: i64,
    pub obsolete_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlbumsReport {
    pub db_path: String,
    pub collection_roots: Vec<CollectionRootEntry>,
    pub albums: Vec<AlbumEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagEntry {
    pub id: i64,
    pub pid: i64,
    pub name: String,
    pub path: String,
    pub internal: bool,
    pub item_count: i64,
    pub recursive_item_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CategoryCounts {
    pub images: i64,
    pub videos: i64,
    pub audio: i64,
    pub other: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatsReport {
    pub db_path: String,
    pub total_items: i64,
    pub obsolete_items: i64,
    pub by_category: CategoryCounts,
    pub collection_roots: i64,
    pub albums: i64,
    pub tags: i64,
    pub internal_tags: i64,
    pub rated_items: i64,
    pub unrated_items: i64,
    pub tagged_items: i64,
    pub untagged_items: i64,
    pub duplicate_groups: i64,
    pub duplicate_items: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickLabelFilter {
    None,
    Rejected,
    Pending,
    Accepted,
}

impl PickLabelFilter {
    const ALL: &[(Self, &'static str, &'static str)] = &[
        (Self::None, "none", "Pick Label None"),
        (Self::Rejected, "rejected", "Pick Label Rejected"),
        (Self::Pending, "pending", "Pick Label Pending"),
        (Self::Accepted, "accepted", "Pick Label Accepted"),
    ];

    fn cli_name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _, _)| *v == self)
            .map(|(_, key, _)| *key)
            .unwrap_or("none")
    }

    fn tag_name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _, _)| *v == self)
            .map(|(_, _, tag)| *tag)
            .unwrap_or("Pick Label None")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorLabelFilter {
    None,
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Magenta,
    Gray,
    Black,
    White,
}

impl ColorLabelFilter {
    const ALL: &[(Self, &'static str, &'static str)] = &[
        (Self::None, "none", "Color Label None"),
        (Self::Red, "red", "Color Label Red"),
        (Self::Orange, "orange", "Color Label Orange"),
        (Self::Yellow, "yellow", "Color Label Yellow"),
        (Self::Green, "green", "Color Label Green"),
        (Self::Blue, "blue", "Color Label Blue"),
        (Self::Magenta, "magenta", "Color Label Magenta"),
        (Self::Gray, "gray", "Color Label Gray"),
        (Self::Black, "black", "Color Label Black"),
        (Self::White, "white", "Color Label White"),
    ];

    fn cli_name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _, _)| *v == self)
            .map(|(_, key, _)| *key)
            .unwrap_or("none")
    }

    fn tag_name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _, _)| *v == self)
            .map(|(_, _, tag)| *tag)
            .unwrap_or("Color Label None")
    }
}

#[derive(Debug, Clone, Default)]
pub struct DuplicatesOptions {
    pub album: Option<String>,
    pub include_obsolete: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateItem {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_root_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_path: Option<String>,
    pub status: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<i64>,
    pub pick: String,
    pub color: String,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateGroup {
    pub unique_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size: Option<i64>,
    pub count: usize,
    pub reclaimable_bytes: i64,
    pub items: Vec<DuplicateItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicatesReport {
    pub db_path: String,
    pub group_count: usize,
    pub item_count: usize,
    pub reclaimable_bytes: i64,
    pub groups: Vec<DuplicateGroup>,
}

#[derive(Debug, Clone, Default)]
pub struct QueryOptions {
    pub album: Option<String>,
    pub tag: Option<String>,
    pub rating: Option<String>,
    pub unrated: bool,
    pub pick: Option<PickLabelFilter>,
    pub color: Option<ColorLabelFilter>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub camera: Option<String>,
    pub has_gps: bool,
    pub duplicates: bool,
    pub untagged: bool,
    pub include_obsolete: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

pub const QUERY_ITEM_FIELDS: &[&str] = &[
    "id",
    "album_root_id",
    "root_label",
    "album_id",
    "album",
    "name",
    "full_path",
    "status",
    "category",
    "rating",
    "pick",
    "color",
    "tags",
    "creation_date",
    "width",
    "height",
    "format",
    "make",
    "model",
    "unique_hash",
    "file_size",
    "has_gps",
    "latitude",
    "longitude",
];

pub fn validate_query_fields(fields: &[String]) -> Result<Vec<String>, CliError> {
    if fields.is_empty() {
        return Err(CliError::Usage(format!(
            "--fields cannot be empty (valid fields: {})",
            QUERY_ITEM_FIELDS.join(", ")
        )));
    }
    let mut out = Vec::with_capacity(fields.len());
    for raw in fields {
        let f = raw.trim();
        if !QUERY_ITEM_FIELDS.contains(&f) {
            return Err(CliError::Usage(format!(
                "Unknown --fields entry '{f}' (valid fields: {})",
                QUERY_ITEM_FIELDS.join(", ")
            )));
        }
        if !out.iter().any(|existing: &String| existing == f) {
            out.push(f.to_string());
        }
    }
    Ok(out)
}

pub fn project_query_item(item: &QueryItem, fields: &[String]) -> Result<serde_json::Value, CliError> {
    let full = serde_json::to_value(item).map_err(|e| CliError::Other(e.to_string()))?;
    let Some(obj) = full.as_object() else {
        return Ok(full);
    };
    let mut projected = serde_json::Map::with_capacity(fields.len());
    for field in fields {
        if let Some(val) = obj.get(field) {
            projected.insert(field.clone(), val.clone());
        }
    }
    Ok(serde_json::Value::Object(projected))
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryItem {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_root_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_path: Option<String>,
    pub status: i64,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<i64>,
    pub pick: String,
    pub color: String,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unique_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size: Option<i64>,
    pub has_gps: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
}

fn join_album_path(root_path: Option<&str>, relative_path: &str) -> Option<String> {
    let base = root_path?.trim_end_matches('/');
    if relative_path == "/" || relative_path.is_empty() {
        Some(if base.is_empty() {
            "/".to_string()
        } else {
            base.to_string()
        })
    } else {
        Some(format!("{base}/{}", relative_path.trim_start_matches('/')))
    }
}

fn join_item_path(
    root_path: Option<&str>,
    relative_path: Option<&str>,
    name: &str,
) -> Option<String> {
    let album_dir = join_album_path(root_path, relative_path?)?;
    if album_dir == "/" {
        Some(format!("/{name}"))
    } else {
        Some(format!("{album_dir}/{name}"))
    }
}

pub fn count_collection_roots(db_path: &Path, stderr: &mut dyn Write) -> Result<i64, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;
    query_count(&conn, "SELECT COUNT(*) FROM AlbumRoots")
}

pub fn list_albums(db_path: &Path, stderr: &mut dyn Write) -> Result<AlbumsReport, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;

    let mut root_stmt = conn.prepare(
        "SELECT
            ar.id,
            ar.label,
            ar.identifier,
            ar.specificPath,
            ar.caseSensitivity,
            (SELECT COUNT(*) FROM Albums a WHERE a.albumRoot = ar.id) AS album_count,
            (SELECT COUNT(*) FROM Images i
             INNER JOIN Albums a ON a.id = i.album
             WHERE a.albumRoot = ar.id AND i.status = 1) AS item_count
         FROM AlbumRoots ar
         ORDER BY ar.id",
    )?;

    let collection_roots: Vec<CollectionRootEntry> = root_stmt
        .query_map([], |row| {
            let identifier: Option<String> = row.get(2)?;
            let specific_path: Option<String> = row.get(3)?;
            let resolved_path =
                resolve_album_root_path(identifier.as_deref(), specific_path.as_deref());
            Ok(CollectionRootEntry {
                id: row.get(0)?,
                label: row.get(1)?,
                identifier,
                specific_path,
                resolved_path,
                case_sensitivity: row.get(4)?,
                album_count: row.get(5)?,
                item_count: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let root_lookup: HashMap<i64, (Option<String>, Option<String>)> = collection_roots
        .iter()
        .map(|r| (r.id, (r.label.clone(), r.resolved_path.clone())))
        .collect();

    let mut album_stmt = conn.prepare(
        "SELECT
            a.id,
            a.albumRoot,
            a.relativePath,
            a.date,
            a.caption,
            COALESCE(SUM(CASE WHEN i.status = 1 THEN 1 ELSE 0 END), 0) AS visible_count,
            COALESCE(SUM(CASE WHEN i.status IS NOT NULL AND i.status != 1 THEN 1 ELSE 0 END), 0) AS obsolete_count
         FROM Albums a
         LEFT JOIN Images i ON i.album = a.id
         GROUP BY a.id
         ORDER BY a.albumRoot, a.relativePath",
    )?;

    let albums: Vec<AlbumEntry> = album_stmt
        .query_map([], |row| {
            let album_root_id: i64 = row.get(1)?;
            let relative_path: String = row.get(2)?;
            let (root_label, resolved_root) = root_lookup
                .get(&album_root_id)
                .cloned()
                .unwrap_or((None, None));
            let full_path = join_album_path(resolved_root.as_deref(), &relative_path);
            Ok(AlbumEntry {
                id: row.get(0)?,
                album_root_id,
                root_label,
                relative_path,
                full_path,
                date: row.get(3)?,
                caption: row.get(4)?,
                item_count: row.get(5)?,
                obsolete_count: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(AlbumsReport {
        db_path: db_path.display().to_string(),
        collection_roots,
        albums,
    })
}

#[derive(Debug, Clone)]
struct TagNode {
    id: i64,
    pid: i64,
    name: String,
}

fn load_tag_nodes(conn: &Connection) -> Result<Vec<TagNode>, CliError> {
    let mut stmt = conn.prepare("SELECT id, COALESCE(pid, 0), name FROM Tags ORDER BY id")?;
    let nodes = stmt
        .query_map([], |row| {
            Ok(TagNode {
                id: row.get(0)?,
                pid: row.get(1)?,
                name: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(nodes)
}

fn build_tag_paths(nodes: &[TagNode]) -> HashMap<i64, String> {
    let by_id: HashMap<i64, &TagNode> = nodes.iter().map(|t| (t.id, t)).collect();
    let mut out = HashMap::with_capacity(nodes.len());

    for node in nodes {
        let mut segments = Vec::new();
        let mut cur_id = node.id;
        let mut visited = HashSet::new();
        while cur_id > 0 && visited.insert(cur_id) {
            if let Some(curr) = by_id.get(&cur_id) {
                segments.push(curr.name.as_str());
                cur_id = curr.pid;
            } else {
                break;
            }
        }
        segments.reverse();
        out.insert(node.id, segments.join("/"));
    }

    out
}

fn load_internal_tag_ids(
    conn: &Connection,
    nodes: &[TagNode],
    path_map: &HashMap<i64, String>,
) -> Result<HashSet<i64>, CliError> {
    let valid_ids: HashSet<i64> = nodes.iter().map(|n| n.id).collect();
    let mut ids = HashSet::new();

    let mut prop_stmt = conn.prepare(
        "SELECT DISTINCT tagid FROM TagProperties WHERE property = ?1 AND tagid IS NOT NULL",
    )?;
    for row in prop_stmt.query_map([INTERNAL_TAG_PROPERTY], |r| r.get::<_, i64>(0))? {
        let tid = row?;
        if valid_ids.contains(&tid) {
            ids.insert(tid);
        }
    }

    let internal_prefix = format!("{INTERNAL_TAGS_ROOT}/");
    for node in nodes {
        if let Some(path) = path_map.get(&node.id) {
            if path == INTERNAL_TAGS_ROOT || path.starts_with(&internal_prefix) {
                ids.insert(node.id);
            }
        }
    }

    Ok(ids)
}

fn non_internal_tag_filter_sql(internal_ids: &HashSet<i64>, col: &str) -> String {
    if internal_ids.is_empty() {
        String::new()
    } else {
        let mut sorted: Vec<i64> = internal_ids.iter().copied().collect();
        sorted.sort_unstable();
        let in_list: String = sorted
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        format!(" AND {col} NOT IN ({in_list})")
    }
}

pub fn list_tags(
    db_path: &Path,
    include_internal: bool,
    stderr: &mut dyn Write,
) -> Result<Vec<TagEntry>, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;
    let nodes = load_tag_nodes(&conn)?;
    let path_map = build_tag_paths(&nodes);
    let internal_ids = load_internal_tag_ids(&conn, &nodes, &path_map)?;

    let mut stmt = conn.prepare(
        "SELECT
            t.id,
            (SELECT COUNT(DISTINCT it.imageid)
             FROM ImageTags it
             INNER JOIN Images i ON i.id = it.imageid
             WHERE it.tagid = t.id AND i.status = 1) AS direct_count,
            (SELECT COUNT(DISTINCT it.imageid)
             FROM ImageTags it
             INNER JOIN Images i ON i.id = it.imageid
             WHERE i.status = 1
               AND (it.tagid = t.id OR it.tagid IN (SELECT tt.id FROM TagsTree tt WHERE tt.pid = t.id))) AS recursive_count
         FROM Tags t
         ORDER BY t.id",
    )?;
    let counts: HashMap<i64, (i64, i64)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, (row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;

    let mut entries: Vec<TagEntry> = nodes
        .into_iter()
        .filter_map(|t| {
            let internal = internal_ids.contains(&t.id);
            if !include_internal && internal {
                return None;
            }
            let path = path_map.get(&t.id).cloned().unwrap_or_else(|| t.name.clone());
            let (item_count, recursive_item_count) = counts.get(&t.id).copied().unwrap_or((0, 0));
            Some(TagEntry {
                id: t.id,
                pid: t.pid,
                name: t.name,
                path,
                internal,
                item_count,
                recursive_item_count,
            })
        })
        .collect();

    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    Ok(entries)
}

fn query_count(conn: &Connection, sql: &str) -> Result<i64, CliError> {
    Ok(conn.query_row(sql, [], |r| r.get(0))?)
}

pub fn get_stats(db_path: &Path, stderr: &mut dyn Write) -> Result<StatsReport, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;
    let nodes = load_tag_nodes(&conn)?;
    let path_map = build_tag_paths(&nodes);
    let internal_ids = load_internal_tag_ids(&conn, &nodes, &path_map)?;

    let (total_items, obsolete_items, images, videos, audio, other): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN status = 1 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status != 1 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 1 AND category = 1 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 1 AND category = 2 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 1 AND category = 3 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 1 AND category NOT IN (1, 2, 3) THEN 1 ELSE 0 END), 0)
         FROM Images",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;

    let collection_roots = query_count(&conn, "SELECT COUNT(*) FROM AlbumRoots")?;
    let albums = query_count(&conn, "SELECT COUNT(*) FROM Albums")?;

    let internal_tags = internal_ids.len() as i64;
    let tags = (nodes.len() as i64 - internal_tags).max(0);

    let rated_items = query_count(
        &conn,
        "SELECT COUNT(*)
         FROM Images i
         INNER JOIN ImageInformation ii ON ii.imageid = i.id
         WHERE i.status = 1 AND ii.rating IS NOT NULL AND ii.rating >= 0",
    )?;
    let unrated_items = (total_items - rated_items).max(0);

    let tag_exclusion = non_internal_tag_filter_sql(&internal_ids, "it.tagid");
    let tagged_items = query_count(
        &conn,
        &format!(
            "SELECT COUNT(DISTINCT it.imageid)
             FROM ImageTags it
             INNER JOIN Images i ON i.id = it.imageid
             WHERE i.status = 1{tag_exclusion}"
        ),
    )?;
    let untagged_items = (total_items - tagged_items).max(0);

    let (duplicate_groups, duplicate_items) = count_visible_duplicates(&conn)?;

    Ok(StatsReport {
        db_path: db_path.display().to_string(),
        total_items,
        obsolete_items,
        by_category: CategoryCounts {
            images,
            videos,
            audio,
            other,
        },
        collection_roots,
        albums,
        tags,
        internal_tags,
        rated_items,
        unrated_items,
        tagged_items,
        untagged_items,
        duplicate_groups,
        duplicate_items,
    })
}

fn category_name(category: i64) -> String {
    match category {
        1 => "image".to_string(),
        2 => "video".to_string(),
        3 => "audio".to_string(),
        4 => "other".to_string(),
        _ => "unknown".to_string(),
    }
}

fn normalize_album_prefix(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let with_leading = if trimmed.starts_with('/') {
        trimmed
    } else {
        format!("/{trimmed}")
    };
    if with_leading.len() > 1 {
        with_leading.trim_end_matches('/').to_string()
    } else {
        with_leading
    }
}

fn escape_like_pattern(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, Clone, Copy)]
enum RatingFilter {
    Eq(i64),
    Ge(i64),
    Le(i64),
    Gt(i64),
    Lt(i64),
    Range(i64, i64),
}

fn parse_rating_value(raw: &str, full_expr: &str) -> Result<i64, CliError> {
    let n: i64 = raw.trim().parse().map_err(|_| {
        CliError::Usage(format!(
            "Invalid --rating expression '{full_expr}' (expected 0..5, >=N, <=N, >N, <N, or A..B)"
        ))
    })?;
    if !(0..=5).contains(&n) {
        return Err(CliError::Usage(format!(
            "Invalid --rating value {n} in '{full_expr}' (must be between 0 and 5)"
        )));
    }
    Ok(n)
}

fn parse_rating_expr(raw: &str) -> Result<RatingFilter, CliError> {
    let s = raw.trim();
    if let Some((lo_raw, hi_raw)) = s.split_once("..=").or_else(|| s.split_once("..")) {
        let lo = parse_rating_value(lo_raw, raw)?;
        let hi = parse_rating_value(hi_raw, raw)?;
        if lo > hi {
            return Err(CliError::Usage(format!(
                "Invalid --rating range '{raw}': lower bound {lo} exceeds upper bound {hi}"
            )));
        }
        return Ok(RatingFilter::Range(lo, hi));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Ok(RatingFilter::Ge(parse_rating_value(rest, raw)?));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Ok(RatingFilter::Le(parse_rating_value(rest, raw)?));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Ok(RatingFilter::Gt(parse_rating_value(rest, raw)?));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Ok(RatingFilter::Lt(parse_rating_value(rest, raw)?));
    }
    if let Some(rest) = s.strip_prefix('=') {
        return Ok(RatingFilter::Eq(parse_rating_value(rest, raw)?));
    }
    Ok(RatingFilter::Eq(parse_rating_value(s, raw)?))
}

fn normalize_date_bound(raw: &str, end_of_day: bool) -> Result<String, CliError> {
    let s = raw.trim();
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let suffix = if end_of_day { "23:59:59" } else { "00:00:00" };
        return Ok(format!("{} {suffix}", d.format("%Y-%m-%d")));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt
            .with_timezone(&Utc)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(ndt.format("%Y-%m-%d %H:%M:%S").to_string());
        }
    }
    Err(CliError::Usage(format!(
        "Invalid date '{raw}' (expected YYYY-MM-DD or ISO-8601 datetime)"
    )))
}

fn resolve_tag_id_by_path(conn: &Connection, tag_path: &str) -> Result<Option<i64>, CliError> {
    let segments: Vec<&str> = tag_path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return Err(CliError::Usage(
            "Invalid --tag value: tag path cannot be empty".to_string(),
        ));
    }

    let mut pid = 0i64;
    for seg in segments {
        let found: Option<i64> = conn
            .query_row(
                "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2",
                rusqlite::params![pid, seg],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = found else {
            return Ok(None);
        };
        pid = id;
    }
    Ok(Some(pid))
}

fn find_internal_tag_ids_by_names(
    conn: &Connection,
    names: &[&str],
) -> Result<HashMap<String, i64>, CliError> {
    let root_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM Tags WHERE COALESCE(pid, 0) = 0 AND name = ?1",
            [INTERNAL_TAGS_ROOT],
            |r| r.get(0),
        )
        .optional()?;
    let Some(rid) = root_id else {
        return Ok(HashMap::new());
    };

    let mut out = HashMap::new();
    let mut stmt = conn.prepare("SELECT id, name FROM Tags WHERE pid = ?1")?;
    let rows = stmt.query_map([rid], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, name) = row?;
        if names.contains(&name.as_str()) {
            out.insert(name, id);
        }
    }
    Ok(out)
}

fn push_internal_label_clause(
    clauses: &mut Vec<String>,
    bind_params: &mut Vec<SqlValue>,
    group_ids: &HashMap<String, i64>,
    all_group_names: &[&str],
    target_name: &str,
    is_none: bool,
) -> bool {
    if is_none {
        let non_none_ids: Vec<i64> = all_group_names
            .iter()
            .filter(|&&n| n != target_name)
            .filter_map(|&n| group_ids.get(n).copied())
            .collect();
        if !non_none_ids.is_empty() {
            let in_list: String = non_none_ids
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            clauses.push(format!(
                "NOT EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id AND it.tagid IN ({in_list}))"
            ));
        }
        true
    } else if let Some(&tag_id) = group_ids.get(target_name) {
        clauses.push(
            "EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id AND it.tagid = ?)"
                .to_string(),
        );
        bind_params.push(SqlValue::Integer(tag_id));
        true
    } else {
        false
    }
}

fn internal_label_maps(
    nodes: &[TagNode],
    internal_ids: &HashSet<i64>,
) -> (HashMap<i64, &'static str>, HashMap<i64, &'static str>) {
    let mut pick_by_id = HashMap::new();
    let mut color_by_id = HashMap::new();

    for node in nodes {
        if !internal_ids.contains(&node.id) {
            continue;
        }
        if let Some((_, key, _)) = PickLabelFilter::ALL
            .iter()
            .find(|(_, _, tag)| *tag == node.name)
        {
            pick_by_id.insert(node.id, *key);
        } else if let Some((_, key, _)) = ColorLabelFilter::ALL
            .iter()
            .find(|(_, _, tag)| *tag == node.name)
        {
            color_by_id.insert(node.id, *key);
        }
    }

    (pick_by_id, color_by_id)
}

struct BuiltQueryParts {
    cte_sql: String,
    dup_join_sql: &'static str,
    where_sql: String,
    bind_params: Vec<SqlValue>,
}

fn build_query_parts(
    conn: &Connection,
    opts: &QueryOptions,
    internal_ids: &HashSet<i64>,
) -> Result<Option<BuiltQueryParts>, CliError> {
    let rating_filter = opts
        .rating
        .as_deref()
        .map(parse_rating_expr)
        .transpose()?;
    let after_bound = opts
        .after
        .as_deref()
        .map(|s| normalize_date_bound(s, false))
        .transpose()?;
    let before_bound = opts
        .before
        .as_deref()
        .map(|s| normalize_date_bound(s, true))
        .transpose()?;
    let camera_pat = match &opts.camera {
        Some(cam) => {
            let trimmed = cam.trim();
            if trimmed.is_empty() {
                return Err(CliError::Usage(
                    "Invalid --camera value: search substring cannot be empty".to_string(),
                ));
            }
            Some(format!(
                "%{}%",
                escape_like_pattern(&trimmed.to_ascii_lowercase())
            ))
        }
        None => None,
    };

    let mut clauses: Vec<String> = Vec::new();
    let mut bind_params: Vec<SqlValue> = Vec::new();

    if !opts.include_obsolete {
        clauses.push("i.status = 1".to_string());
    }

    if let Some(album_raw) = &opts.album {
        let norm = normalize_album_prefix(album_raw);
        if norm != "/" {
            let escaped = escape_like_pattern(&norm);
            clauses.push("(a.relativePath = ? OR a.relativePath LIKE ? ESCAPE '\\')".to_string());
            bind_params.push(SqlValue::Text(norm));
            bind_params.push(SqlValue::Text(format!("{escaped}/%")));
        }
    }

    if let Some(tag_path) = &opts.tag {
        let Some(tag_id) = resolve_tag_id_by_path(conn, tag_path)? else {
            return Ok(None);
        };
        clauses.push(
            "EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id AND (it.tagid = ? OR it.tagid IN (SELECT tt.id FROM TagsTree tt WHERE tt.pid = ?)))".to_string(),
        );
        bind_params.push(SqlValue::Integer(tag_id));
        bind_params.push(SqlValue::Integer(tag_id));
    }

    if let Some(rf) = rating_filter {
        match rf {
            RatingFilter::Eq(v) => {
                clauses.push("ii.rating = ?".to_string());
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Ge(v) => {
                clauses.push("ii.rating IS NOT NULL AND ii.rating >= ?".to_string());
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Le(v) => {
                clauses.push(
                    "ii.rating IS NOT NULL AND ii.rating >= 0 AND ii.rating <= ?".to_string(),
                );
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Gt(v) => {
                clauses.push("ii.rating IS NOT NULL AND ii.rating > ?".to_string());
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Lt(v) => {
                clauses.push(
                    "ii.rating IS NOT NULL AND ii.rating >= 0 AND ii.rating < ?".to_string(),
                );
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Range(lo, hi) => {
                clauses.push("ii.rating IS NOT NULL AND ii.rating BETWEEN ? AND ?".to_string());
                bind_params.push(SqlValue::Integer(lo));
                bind_params.push(SqlValue::Integer(hi));
            }
        }
    }

    if opts.unrated {
        clauses.push("(ii.rating IS NULL OR ii.rating < 0)".to_string());
    }

    if let Some(pick) = opts.pick {
        let pick_ids = find_internal_tag_ids_by_names(conn, PICK_LABEL_TAGS)?;
        if !push_internal_label_clause(
            &mut clauses,
            &mut bind_params,
            &pick_ids,
            PICK_LABEL_TAGS,
            pick.tag_name(),
            pick == PickLabelFilter::None,
        ) {
            return Ok(None);
        }
    }

    if let Some(color) = opts.color {
        let color_ids = find_internal_tag_ids_by_names(conn, COLOR_LABEL_TAGS)?;
        if !push_internal_label_clause(
            &mut clauses,
            &mut bind_params,
            &color_ids,
            COLOR_LABEL_TAGS,
            color.tag_name(),
            color == ColorLabelFilter::None,
        ) {
            return Ok(None);
        }
    }

    if let Some(after) = after_bound {
        clauses.push("ii.creationDate IS NOT NULL AND datetime(ii.creationDate) >= ?".to_string());
        bind_params.push(SqlValue::Text(after));
    }

    if let Some(before) = before_bound {
        clauses.push("ii.creationDate IS NOT NULL AND datetime(ii.creationDate) <= ?".to_string());
        bind_params.push(SqlValue::Text(before));
    }

    if let Some(pat) = camera_pat {
        clauses.push(
            "(LOWER(COALESCE(im.make, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(im.model, '')) LIKE ? ESCAPE '\\' OR LOWER(TRIM(COALESCE(im.make, '') || ' ' || COALESCE(im.model, ''))) LIKE ? ESCAPE '\\')".to_string(),
        );
        bind_params.push(SqlValue::Text(pat.clone()));
        bind_params.push(SqlValue::Text(pat.clone()));
        bind_params.push(SqlValue::Text(pat));
    }

    if opts.has_gps {
        clauses.push("ip.latitudeNumber IS NOT NULL AND ip.longitudeNumber IS NOT NULL".to_string());
    }

    let (cte_sql, dup_join_sql) = if opts.duplicates {
        let dup_status = if opts.include_obsolete {
            ""
        } else {
            " AND status = 1"
        };
        (
            format!(
                "WITH dup_keys AS (
                    SELECT uniqueHash, fileSize
                    FROM Images
                    WHERE uniqueHash IS NOT NULL AND uniqueHash != ''{dup_status}
                    GROUP BY uniqueHash, fileSize
                    HAVING COUNT(*) > 1
                 ) "
            ),
            "INNER JOIN dup_keys dk ON i.uniqueHash = dk.uniqueHash AND i.fileSize IS dk.fileSize",
        )
    } else {
        (String::new(), "")
    };

    if opts.untagged {
        let tag_exclusion = non_internal_tag_filter_sql(internal_ids, "it.tagid");
        clauses.push(format!(
            "NOT EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id{tag_exclusion})"
        ));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };

    Ok(Some(BuiltQueryParts {
        cte_sql,
        dup_join_sql,
        where_sql,
        bind_params,
    }))
}

pub fn count_query_items(
    db_path: &Path,
    opts: &QueryOptions,
    stderr: &mut dyn Write,
) -> Result<i64, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;
    let nodes = load_tag_nodes(&conn)?;
    let path_map = build_tag_paths(&nodes);
    let internal_ids = load_internal_tag_ids(&conn, &nodes, &path_map)?;

    let Some(parts) = build_query_parts(&conn, opts, &internal_ids)? else {
        return Ok(0);
    };

    let sql = format!(
        "{}SELECT COUNT(*)
         FROM Images i
         {}
         LEFT JOIN Albums a ON a.id = i.album
         LEFT JOIN AlbumRoots ar ON ar.id = a.albumRoot
         LEFT JOIN ImageInformation ii ON ii.imageid = i.id
         LEFT JOIN ImageMetadata im ON im.imageid = i.id
         LEFT JOIN ImagePositions ip ON ip.imageid = i.id
         {}",
        parts.cte_sql, parts.dup_join_sql, parts.where_sql
    );

    let count: i64 = conn.query_row(&sql, params_from_iter(parts.bind_params), |r| r.get(0))?;
    Ok(count)
}

pub fn stream_query_items<F>(
    db_path: &Path,
    opts: &QueryOptions,
    stderr: &mut dyn Write,
    mut on_item: F,
) -> Result<(), CliError>
where
    F: FnMut(QueryItem) -> Result<(), CliError>,
{
    let (conn, _) = open_for_read(db_path, stderr)?;
    let nodes = load_tag_nodes(&conn)?;
    let path_map = build_tag_paths(&nodes);
    let internal_ids = load_internal_tag_ids(&conn, &nodes, &path_map)?;

    let Some(parts) = build_query_parts(&conn, opts, &internal_ids)? else {
        return Ok(());
    };

    let order_sql = if opts.duplicates {
        "ORDER BY i.uniqueHash ASC, i.fileSize ASC, i.id ASC"
    } else {
        "ORDER BY i.id ASC"
    };

    let limit_sql = match (opts.limit, opts.offset) {
        (Some(l), Some(o)) => format!(" LIMIT {l} OFFSET {o}"),
        (Some(l), None) => format!(" LIMIT {l}"),
        (None, Some(o)) => format!(" LIMIT -1 OFFSET {o}"),
        (None, None) => String::new(),
    };

    let sql = format!(
        "{}SELECT
            i.id,
            a.albumRoot,
            ar.label,
            a.id,
            a.relativePath,
            i.name,
            ar.identifier,
            ar.specificPath,
            i.status,
            i.category,
            ii.rating,
            ii.creationDate,
            ii.width,
            ii.height,
            ii.format,
            im.make,
            im.model,
            i.uniqueHash,
            i.fileSize,
            ip.latitudeNumber,
            ip.longitudeNumber
         FROM Images i
         {}
         LEFT JOIN Albums a ON a.id = i.album
         LEFT JOIN AlbumRoots ar ON ar.id = a.albumRoot
         LEFT JOIN ImageInformation ii ON ii.imageid = i.id
         LEFT JOIN ImageMetadata im ON im.imageid = i.id
         LEFT JOIN ImagePositions ip ON ip.imageid = i.id
         {}
         {order_sql}
         {limit_sql}",
        parts.cte_sql, parts.dup_join_sql, parts.where_sql
    );

    let (pick_by_id, color_by_id) = internal_label_maps(&nodes, &internal_ids);
    let mut stmt = conn.prepare(&sql)?;
    let mut tag_lookup = conn.prepare("SELECT tagid FROM ImageTags WHERE imageid = ?1")?;

    let rows = stmt.query_map(params_from_iter(parts.bind_params), |row| {
        let id: i64 = row.get(0)?;
        let album_root_id: Option<i64> = row.get(1)?;
        let root_label: Option<String> = row.get(2)?;
        let album_id: Option<i64> = row.get(3)?;
        let album: Option<String> = row.get(4)?;
        let name: String = row.get(5)?;
        let identifier: Option<String> = row.get(6)?;
        let specific_path: Option<String> = row.get(7)?;
        let resolved_root =
            resolve_album_root_path(identifier.as_deref(), specific_path.as_deref());
        let full_path = join_item_path(resolved_root.as_deref(), album.as_deref(), &name);
        let raw_rating: Option<i64> = row.get(10)?;
        let rating = raw_rating.filter(|&r| r >= 0);
        let lat: Option<f64> = row.get(19)?;
        let lon: Option<f64> = row.get(20)?;
        let has_gps = lat.is_some() && lon.is_some();

        Ok(QueryItem {
            id,
            album_root_id,
            root_label,
            album_id,
            album,
            name,
            full_path,
            status: row.get(8)?,
            category: category_name(row.get(9)?),
            rating,
            pick: "none".to_string(),
            color: "none".to_string(),
            tags: Vec::new(),
            creation_date: row.get(11)?,
            width: row.get(12)?,
            height: row.get(13)?,
            format: row.get(14)?,
            make: row.get(15)?,
            model: row.get(16)?,
            unique_hash: row.get(17)?,
            file_size: row.get(18)?,
            has_gps,
            latitude: lat,
            longitude: lon,
        })
    })?;

    for row in rows {
        let mut item = row?;
        populate_item_tags_and_labels(
            &mut tag_lookup,
            item.id,
            &pick_by_id,
            &color_by_id,
            &internal_ids,
            &path_map,
            &mut item.pick,
            &mut item.color,
            &mut item.tags,
        )?;
        on_item(item)?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn populate_item_tags_and_labels(
    tag_lookup: &mut rusqlite::Statement<'_>,
    item_id: i64,
    pick_by_id: &HashMap<i64, &'static str>,
    color_by_id: &HashMap<i64, &'static str>,
    internal_ids: &HashSet<i64>,
    path_map: &HashMap<i64, String>,
    pick_out: &mut String,
    color_out: &mut String,
    tags_out: &mut Vec<String>,
) -> Result<(), CliError> {
    let tag_rows = tag_lookup.query_map([item_id], |r| r.get::<_, i64>(0))?;
    for tr in tag_rows {
        let tag_id = tr?;
        if let Some(&pick) = pick_by_id.get(&tag_id) {
            *pick_out = pick.to_string();
        } else if let Some(&color) = color_by_id.get(&tag_id) {
            *color_out = color.to_string();
        } else if !internal_ids.contains(&tag_id) {
            if let Some(path) = path_map.get(&tag_id) {
                tags_out.push(path.clone());
            }
        }
    }
    tags_out.sort();
    tags_out.dedup();
    Ok(())
}

pub fn stream_duplicate_groups<F>(
    db_path: &Path,
    opts: &DuplicatesOptions,
    stderr: &mut dyn Write,
    mut on_group: F,
) -> Result<(), CliError>
where
    F: FnMut(DuplicateGroup) -> Result<(), CliError>,
{
    let (conn, _) = open_for_read(db_path, stderr)?;
    let nodes = load_tag_nodes(&conn)?;
    let path_map = build_tag_paths(&nodes);
    let internal_ids = load_internal_tag_ids(&conn, &nodes, &path_map)?;
    let (pick_by_id, color_by_id) = internal_label_maps(&nodes, &internal_ids);

    let status_clause = if opts.include_obsolete {
        ""
    } else {
        " AND i.status = 1"
    };
    let status_where = if opts.include_obsolete {
        ""
    } else {
        " AND status = 1"
    };

    let mut bind_params: Vec<SqlValue> = Vec::new();
    let album_having = if let Some(album_raw) = &opts.album {
        let norm = normalize_album_prefix(album_raw);
        if norm != "/" {
            let escaped = escape_like_pattern(&norm);
            bind_params.push(SqlValue::Text(norm));
            bind_params.push(SqlValue::Text(format!("{escaped}/%")));
            " AND EXISTS (
                SELECT 1
                FROM Images i2
                LEFT JOIN Albums a2 ON a2.id = i2.album
                WHERE i2.uniqueHash = Images.uniqueHash
                  AND i2.fileSize IS Images.fileSize"
                .to_string()
                + if opts.include_obsolete {
                    ""
                } else {
                    " AND i2.status = 1"
                }
                + " AND (a2.relativePath = ? OR a2.relativePath LIKE ? ESCAPE '\\')
              )"
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let limit_sql = match (opts.limit, opts.offset) {
        (Some(l), Some(o)) => format!(" LIMIT {l} OFFSET {o}"),
        (Some(l), None) => format!(" LIMIT {l}"),
        (None, Some(o)) => format!(" LIMIT -1 OFFSET {o}"),
        (None, None) => String::new(),
    };

    let sql = format!(
        "WITH dup_keys AS (
            SELECT uniqueHash, fileSize
            FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != ''{status_where}{album_having}
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
            ORDER BY uniqueHash ASC, fileSize ASC
            {limit_sql}
         )
         SELECT
            i.uniqueHash,
            i.fileSize,
            i.id,
            a.albumRoot,
            ar.label,
            a.id,
            a.relativePath,
            i.name,
            ar.identifier,
            ar.specificPath,
            i.status,
            ii.rating,
            ii.creationDate
         FROM dup_keys dk
         INNER JOIN Images i ON i.uniqueHash = dk.uniqueHash AND i.fileSize IS dk.fileSize
         LEFT JOIN Albums a ON a.id = i.album
         LEFT JOIN AlbumRoots ar ON ar.id = a.albumRoot
         LEFT JOIN ImageInformation ii ON ii.imageid = i.id
         WHERE 1 = 1{status_clause}
         ORDER BY i.uniqueHash ASC, i.fileSize ASC, i.id ASC"
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut tag_lookup = conn.prepare("SELECT tagid FROM ImageTags WHERE imageid = ?1")?;

    let rows = stmt.query_map(params_from_iter(bind_params), |row| {
        let unique_hash: String = row.get(0)?;
        let file_size: Option<i64> = row.get(1)?;
        let id: i64 = row.get(2)?;
        let album_root_id: Option<i64> = row.get(3)?;
        let root_label: Option<String> = row.get(4)?;
        let album_id: Option<i64> = row.get(5)?;
        let album: Option<String> = row.get(6)?;
        let name: String = row.get(7)?;
        let identifier: Option<String> = row.get(8)?;
        let specific_path: Option<String> = row.get(9)?;
        let resolved_root =
            resolve_album_root_path(identifier.as_deref(), specific_path.as_deref());
        let full_path = join_item_path(resolved_root.as_deref(), album.as_deref(), &name);
        let raw_rating: Option<i64> = row.get(11)?;
        let rating = raw_rating.filter(|&r| r >= 0);

        Ok((
            unique_hash,
            file_size,
            DuplicateItem {
                id,
                album_root_id,
                root_label,
                album_id,
                album,
                name,
                full_path,
                status: row.get(10)?,
                rating,
                pick: "none".to_string(),
                color: "none".to_string(),
                tags: Vec::new(),
                creation_date: row.get(12)?,
            },
        ))
    })?;

    let mut current_key: Option<(String, Option<i64>)> = None;
    let mut current_items: Vec<DuplicateItem> = Vec::new();

    let flush_group = |key: (String, Option<i64>),
                       items: Vec<DuplicateItem>,
                       cb: &mut F|
     -> Result<(), CliError> {
        let count = items.len();
        let reclaimable_bytes = key
            .1
            .unwrap_or(0)
            .max(0)
            .saturating_mul(count.saturating_sub(1) as i64);
        cb(DuplicateGroup {
            unique_hash: key.0,
            file_size: key.1,
            count,
            reclaimable_bytes,
            items,
        })
    };

    for row in rows {
        let (unique_hash, file_size, mut item) = row?;
        populate_item_tags_and_labels(
            &mut tag_lookup,
            item.id,
            &pick_by_id,
            &color_by_id,
            &internal_ids,
            &path_map,
            &mut item.pick,
            &mut item.color,
            &mut item.tags,
        )?;
        let key = (unique_hash, file_size);
        if current_key.as_ref() != Some(&key) {
            if let Some(prev_key) = current_key.take() {
                let items = std::mem::take(&mut current_items);
                flush_group(prev_key, items, &mut on_group)?;
            }
            current_key = Some(key);
        }
        current_items.push(item);
    }

    if let Some(prev_key) = current_key {
        flush_group(prev_key, current_items, &mut on_group)?;
    }

    Ok(())
}

pub fn list_duplicates(
    db_path: &Path,
    opts: &DuplicatesOptions,
    stderr: &mut dyn Write,
) -> Result<DuplicatesReport, CliError> {
    let mut groups = Vec::new();
    let mut item_count = 0usize;
    let mut reclaimable_bytes = 0i64;
    stream_duplicate_groups(db_path, opts, stderr, |group| {
        item_count += group.count;
        reclaimable_bytes = reclaimable_bytes.saturating_add(group.reclaimable_bytes);
        groups.push(group);
        Ok(())
    })?;
    Ok(DuplicatesReport {
        db_path: db_path.display().to_string(),
        group_count: groups.len(),
        item_count,
        reclaimable_bytes,
        groups,
    })
}

pub fn query_items(
    db_path: &Path,
    opts: &QueryOptions,
    stderr: &mut dyn Write,
) -> Result<Vec<QueryItem>, CliError> {
    let mut items = Vec::new();
    stream_query_items(db_path, opts, stderr, |item| {
        items.push(item);
        Ok(())
    })?;
    Ok(items)
}

fn require_non_empty_items(item_ids: &[i64]) -> Result<(), CliError> {
    if item_ids.is_empty() {
        return Err(CliError::Usage(
            "No item IDs provided; pass positional IDs or --ids-from-stdin".to_string(),
        ));
    }
    Ok(())
}

fn validate_items_exist(conn: &Connection, item_ids: &[i64]) -> Result<(), CliError> {
    let mut stmt = conn.prepare("SELECT 1 FROM Images WHERE id = ?1")?;
    for &id in item_ids {
        let exists: Option<i64> = stmt.query_row([id], |r| r.get(0)).optional()?;
        if exists.is_none() {
            return Err(CliError::NotFound(format!(
                "Item #{id} not found in Catalog"
            )));
        }
    }
    Ok(())
}

fn run_planned_mutation(
    db_path: &Path,
    opts: &MutationOptions<'_>,
    command: String,
    target_items: usize,
    plan_ops: impl Fn(&Connection) -> Result<Vec<JournalOp>, CliError>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    commit_and_journal(
        db_path,
        opts,
        command,
        target_items,
        None,
        |conn| plan_ops(conn),
        |tx| {
            let ops = plan_ops(tx)?;
            for op in &ops {
                apply_journal_op(tx, op)?;
            }
            Ok(ops)
        },
        stderr,
    )
}

pub fn mutate_rate(
    db_path: &Path,
    rating: i64,
    item_ids: &[i64],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    if !(0..=5).contains(&rating) {
        return Err(CliError::Usage(format!(
            "Invalid rating {rating} (must be between 0 and 5)"
        )));
    }
    require_non_empty_items(item_ids)?;

    let command = format!("rate {rating}");
    run_planned_mutation(
        db_path,
        opts,
        command,
        item_ids.len(),
        |conn| {
            validate_items_exist(conn, item_ids)?;
            let mut stmt =
                conn.prepare("SELECT rating FROM ImageInformation WHERE imageid = ?1")?;
            let mut ops = Vec::new();
            for &item_id in item_ids {
                let before: Option<i64> = stmt
                    .query_row([item_id], |r| r.get::<_, Option<i64>>(0))
                    .optional()?
                    .flatten();
                if before != Some(rating) {
                    ops.push(JournalOp::SetRating {
                        item_id,
                        before,
                        after: Some(rating),
                    });
                }
            }
            Ok(ops)
        },
        stderr,
    )
}

fn plan_exclusive_label_ops(
    item_id: i64,
    current_tags: &HashSet<i64>,
    group_ids: &HashMap<String, i64>,
    group_names: &[&str],
    target_name: &str,
    ops: &mut Vec<JournalOp>,
) -> Result<(), CliError> {
    let target_id = *group_ids.get(target_name).ok_or_else(|| {
        CliError::NotFound(format!(
            "Internal label tag '{INTERNAL_TAGS_ROOT}/{target_name}' missing from Catalog"
        ))
    })?;

    for &name in group_names {
        if let Some(&tid) = group_ids.get(name) {
            if tid != target_id && current_tags.contains(&tid) {
                ops.push(JournalOp::RemoveTag {
                    item_id,
                    tag_id: tid,
                    tag_path: format!("{INTERNAL_TAGS_ROOT}/{name}"),
                });
            }
        }
    }
    if !current_tags.contains(&target_id) {
        ops.push(JournalOp::AddTag {
            item_id,
            tag_id: target_id,
            tag_path: format!("{INTERNAL_TAGS_ROOT}/{target_name}"),
        });
    }
    Ok(())
}

pub fn mutate_label(
    db_path: &Path,
    pick: Option<PickLabelFilter>,
    color: Option<ColorLabelFilter>,
    item_ids: &[i64],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    if pick.is_none() && color.is_none() {
        return Err(CliError::Usage(
            "Specify at least one of --pick or --color".to_string(),
        ));
    }
    require_non_empty_items(item_ids)?;

    let mut parts = vec!["label".to_string()];
    if let Some(p) = pick {
        parts.push(format!("--pick {}", p.cli_name()));
    }
    if let Some(c) = color {
        parts.push(format!("--color {}", c.cli_name()));
    }
    let command = parts.join(" ");

    run_planned_mutation(
        db_path,
        opts,
        command,
        item_ids.len(),
        |conn| {
            validate_items_exist(conn, item_ids)?;
            let pick_ids = if pick.is_some() {
                find_internal_tag_ids_by_names(conn, PICK_LABEL_TAGS)?
            } else {
                HashMap::new()
            };
            let color_ids = if color.is_some() {
                find_internal_tag_ids_by_names(conn, COLOR_LABEL_TAGS)?
            } else {
                HashMap::new()
            };

            let mut tag_stmt = conn.prepare("SELECT tagid FROM ImageTags WHERE imageid = ?1")?;
            let mut ops = Vec::new();
            for &item_id in item_ids {
                let current_tags: HashSet<i64> = tag_stmt
                    .query_map([item_id], |r| r.get::<_, i64>(0))?
                    .collect::<Result<HashSet<_>, _>>()?;

                if let Some(p) = pick {
                    plan_exclusive_label_ops(
                        item_id,
                        &current_tags,
                        &pick_ids,
                        PICK_LABEL_TAGS,
                        p.tag_name(),
                        &mut ops,
                    )?;
                }
                if let Some(c) = color {
                    plan_exclusive_label_ops(
                        item_id,
                        &current_tags,
                        &color_ids,
                        COLOR_LABEL_TAGS,
                        c.tag_name(),
                        &mut ops,
                    )?;
                }
            }
            Ok(ops)
        },
        stderr,
    )
}

pub fn mutate_caption(
    db_path: &Path,
    text: &str,
    item_ids: &[i64],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    require_non_empty_items(item_ids)?;

    let after = if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    };
    let command = if text.is_empty() {
        "caption \"\"".to_string()
    } else {
        format!("caption {text:?}")
    };

    run_planned_mutation(
        db_path,
        opts,
        command,
        item_ids.len(),
        |conn| {
            validate_items_exist(conn, item_ids)?;
            let mut stmt = conn.prepare(
                "SELECT comment FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
            )?;
            let mut ops = Vec::new();
            for &item_id in item_ids {
                let before: Option<String> = stmt
                    .query_row([item_id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten();
                if before != after {
                    ops.push(JournalOp::SetCaption {
                        item_id,
                        before,
                        after: after.clone(),
                    });
                }
            }
            Ok(ops)
        },
        stderr,
    )
}

fn parse_tag_segments(raw: &str) -> Result<Vec<&str>, CliError> {
    let segments: Vec<&str> = raw
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return Err(CliError::Usage("Tag path cannot be empty".to_string()));
    }
    if segments[0] == INTERNAL_TAGS_ROOT {
        return Err(CliError::Usage(format!(
            "Cannot modify internal tag hierarchy '{INTERNAL_TAGS_ROOT}'; use `label` instead"
        )));
    }
    Ok(segments)
}

struct TagPathPlan {
    existing_leaf_id: Option<i64>,
    missing_segments: Vec<(i64, String, String)>,
    normalized_path: String,
}

fn plan_tag_path(conn: &Connection, segments: &[&str]) -> Result<TagPathPlan, CliError> {
    let normalized_path = segments.join("/");
    let mut pid = 0i64;
    let mut built = Vec::new();
    let mut still_existing = true;
    let mut missing_segments = Vec::new();

    for &seg in segments {
        built.push(seg);
        let full_seg_path = built.join("/");
        if still_existing {
            let existing: Option<i64> = conn
                .query_row(
                    "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2",
                    params![pid, seg],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                pid = id;
                continue;
            }
            still_existing = false;
            missing_segments.push((pid, seg.to_string(), full_seg_path));
            pid = 0;
        } else {
            missing_segments.push((0, seg.to_string(), full_seg_path));
        }
    }

    Ok(TagPathPlan {
        existing_leaf_id: if still_existing { Some(pid) } else { None },
        missing_segments,
        normalized_path,
    })
}

fn ensure_tag_path_in_tx(
    tx: &rusqlite::Transaction<'_>,
    segments: &[&str],
) -> Result<(i64, Vec<JournalOp>), CliError> {
    let mut pid = 0i64;
    let mut built = Vec::new();
    let mut created_ops = Vec::new();

    for &seg in segments {
        built.push(seg);
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2",
                params![pid, seg],
                |r| r.get(0),
            )
            .optional()?;
        pid = if let Some(id) = existing {
            id
        } else {
            tx.execute(
                "INSERT INTO Tags (pid, name) VALUES (?1, ?2)",
                params![pid, seg],
            )?;
            let new_id = tx.last_insert_rowid();
            created_ops.push(JournalOp::TagCreate {
                tag_id: new_id,
                pid,
                name: seg.to_string(),
                path: built.join("/"),
            });
            new_id
        };
    }

    Ok((pid, created_ops))
}

pub fn mutate_tag_create(
    db_path: &Path,
    tag_path: &str,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let segments = parse_tag_segments(tag_path)?;
    let normalized = segments.join("/");
    let command = format!("tag create {normalized}");

    commit_and_journal(
        db_path,
        opts,
        command,
        0,
        None,
        |conn| {
            let plan = plan_tag_path(conn, &segments)?;
            if plan.existing_leaf_id.is_some() {
                return Err(CliError::AlreadyExists(format!(
                    "Tag '{}' already exists",
                    plan.normalized_path
                )));
            }
            Ok(plan
                .missing_segments
                .into_iter()
                .map(|(pid, name, path)| JournalOp::TagCreate {
                    tag_id: 0,
                    pid,
                    name,
                    path,
                })
                .collect())
        },
        |tx| {
            let existing = resolve_tag_id_by_path(tx, &normalized)?;
            if existing.is_some() {
                return Err(CliError::AlreadyExists(format!(
                    "Tag '{normalized}' already exists"
                )));
            }
            let (_, created_ops) = ensure_tag_path_in_tx(tx, &segments)?;
            Ok(created_ops)
        },
        stderr,
    )
}

pub fn mutate_tag_rename(
    db_path: &Path,
    old_path: &str,
    new_name_raw: &str,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let segments = parse_tag_segments(old_path)?;
    let new_name = new_name_raw.trim();
    if new_name.is_empty() || new_name.contains('/') {
        return Err(CliError::Usage(format!(
            "Invalid new tag name '{new_name_raw}' (must be a non-empty single segment without '/')"
        )));
    }
    let normalized = segments.join("/");
    let command = format!("tag rename {normalized} {new_name}");

    run_planned_mutation(
        db_path,
        opts,
        command,
        0,
        |conn| {
            let tag_id = resolve_tag_id_by_path(conn, &normalized)?.ok_or_else(|| {
                CliError::NotFound(format!("Tag '{normalized}' not found in Catalog"))
            })?;
            let (pid, before_name): (i64, String) = conn.query_row(
                "SELECT COALESCE(pid, 0), name FROM Tags WHERE id = ?1",
                [tag_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if before_name == new_name {
                return Ok(Vec::new());
            }
            ensure_no_sibling_tag_clash(
                conn,
                pid,
                new_name,
                Some(tag_id),
                &format!("Sibling tag '{new_name}' already exists under parent #{pid}"),
            )?;
            Ok(vec![JournalOp::TagRename {
                tag_id,
                pid,
                before_name,
                after_name: new_name.to_string(),
            }])
        },
        stderr,
    )
}

pub fn mutate_tag_move(
    db_path: &Path,
    tag_path: &str,
    under_raw: &str,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let segments = parse_tag_segments(tag_path)?;
    let before_path = segments.join("/");
    let under_trimmed = under_raw.trim();
    let under_segments = if under_trimmed == "/" {
        Vec::new()
    } else {
        parse_tag_segments(under_trimmed)?
    };
    let parent_label = if under_segments.is_empty() {
        "/".to_string()
    } else {
        under_segments.join("/")
    };
    let command = format!("tag move {before_path} --under {parent_label}");

    run_planned_mutation(
        db_path,
        opts,
        command,
        0,
        |conn| {
            let tag_id = resolve_tag_id_by_path(conn, &before_path)?.ok_or_else(|| {
                CliError::NotFound(format!("Tag '{before_path}' not found in Catalog"))
            })?;
            let (before_pid, name): (i64, String) = conn.query_row(
                "SELECT COALESCE(pid, 0), name FROM Tags WHERE id = ?1",
                [tag_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;

            let after_pid = if under_segments.is_empty() {
                0
            } else {
                resolve_tag_id_by_path(conn, &parent_label)?.ok_or_else(|| {
                    CliError::NotFound(format!("Parent tag '{parent_label}' not found in Catalog"))
                })?
            };

            if after_pid == tag_id {
                return Err(CliError::Usage(
                    "Cannot move tag under itself or one of its descendants".to_string(),
                ));
            }
            if after_pid != 0 {
                let is_descendant: bool = conn
                    .query_row(
                        "SELECT COUNT(*) FROM TagsTree WHERE id = ?1 AND pid = ?2",
                        params![after_pid, tag_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .map(|n| n > 0)?;
                if is_descendant {
                    return Err(CliError::Usage(
                        "Cannot move tag under itself or one of its descendants".to_string(),
                    ));
                }
            }

            if before_pid == after_pid {
                return Ok(Vec::new());
            }

            ensure_no_sibling_tag_clash(
                conn,
                after_pid,
                &name,
                Some(tag_id),
                &format!("Tag '{name}' already exists under '{parent_label}'"),
            )?;

            let after_path = if under_segments.is_empty() {
                name.clone()
            } else {
                format!("{parent_label}/{name}")
            };

            Ok(vec![JournalOp::TagMove {
                tag_id,
                name,
                before_pid,
                after_pid,
                before_path: before_path.clone(),
                after_path,
            }])
        },
        stderr,
    )
}

pub fn mutate_tag_add(
    db_path: &Path,
    tag_path: &str,
    item_ids: &[i64],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let segments = parse_tag_segments(tag_path)?;
    require_non_empty_items(item_ids)?;
    let normalized = segments.join("/");
    let command = format!("tag add {normalized}");

    commit_and_journal(
        db_path,
        opts,
        command,
        item_ids.len(),
        None,
        |conn| {
            validate_items_exist(conn, item_ids)?;
            let plan = plan_tag_path(conn, &segments)?;
            let mut ops: Vec<JournalOp> = plan
                .missing_segments
                .into_iter()
                .map(|(pid, name, path)| JournalOp::TagCreate {
                    tag_id: 0,
                    pid,
                    name,
                    path,
                })
                .collect();

            if let Some(existing_tid) = plan.existing_leaf_id {
                let mut stmt = conn
                    .prepare("SELECT 1 FROM ImageTags WHERE imageid = ?1 AND tagid = ?2")?;
                for &item_id in item_ids {
                    let already: Option<i64> =
                        stmt.query_row(params![item_id, existing_tid], |r| r.get(0)).optional()?;
                    if already.is_none() {
                        ops.push(JournalOp::AddTag {
                            item_id,
                            tag_id: existing_tid,
                            tag_path: plan.normalized_path.clone(),
                        });
                    }
                }
            } else {
                for &item_id in item_ids {
                    ops.push(JournalOp::AddTag {
                        item_id,
                        tag_id: 0,
                        tag_path: plan.normalized_path.clone(),
                    });
                }
            }
            Ok(ops)
        },
        |tx| {
            validate_items_exist(tx, item_ids)?;
            let (tag_id, mut ops) = ensure_tag_path_in_tx(tx, &segments)?;
            let mut check =
                tx.prepare("SELECT 1 FROM ImageTags WHERE imageid = ?1 AND tagid = ?2")?;
            let mut insert =
                tx.prepare("INSERT INTO ImageTags (imageid, tagid) VALUES (?1, ?2)")?;
            for &item_id in item_ids {
                let already: Option<i64> =
                    check.query_row(params![item_id, tag_id], |r| r.get(0)).optional()?;
                if already.is_none() {
                    insert.execute(params![item_id, tag_id])?;
                    ops.push(JournalOp::AddTag {
                        item_id,
                        tag_id,
                        tag_path: normalized.clone(),
                    });
                }
            }
            Ok(ops)
        },
        stderr,
    )
}

pub fn mutate_tag_remove(
    db_path: &Path,
    tag_path: &str,
    item_ids: &[i64],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let segments = parse_tag_segments(tag_path)?;
    require_non_empty_items(item_ids)?;
    let normalized = segments.join("/");
    let command = format!("tag remove {normalized}");

    run_planned_mutation(
        db_path,
        opts,
        command,
        item_ids.len(),
        |conn| {
            validate_items_exist(conn, item_ids)?;
            let tag_id = resolve_tag_id_by_path(conn, &normalized)?.ok_or_else(|| {
                CliError::NotFound(format!("Tag '{normalized}' not found in Catalog"))
            })?;
            let mut stmt =
                conn.prepare("SELECT 1 FROM ImageTags WHERE imageid = ?1 AND tagid = ?2")?;
            let mut ops = Vec::new();
            for &item_id in item_ids {
                let present: Option<i64> =
                    stmt.query_row(params![item_id, tag_id], |r| r.get(0)).optional()?;
                if present.is_some() {
                    ops.push(JournalOp::RemoveTag {
                        item_id,
                        tag_id,
                        tag_path: normalized.clone(),
                    });
                }
            }
            Ok(ops)
        },
        stderr,
    )
}
