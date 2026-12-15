use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection, OptionalExtension};
use serde::Serialize;

use crate::error::CliError;
use crate::schema::open_for_read;
use crate::schema::seed::{
    COLOR_LABEL_TAGS, INTERNAL_TAGS_ROOT, INTERNAL_TAG_PROPERTY, PICK_LABEL_TAGS,
};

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

#[derive(Debug, Clone, Serialize)]
pub struct QueryItem {
    pub id: i64,
    pub album_root_id: i64,
    pub album_id: i64,
    pub album: String,
    pub name: String,
    pub full_path: Option<String>,
    pub status: i64,
    pub category: String,
    pub rating: Option<i64>,
    pub pick: String,
    pub color: String,
    pub tags: Vec<String>,
    pub creation_date: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub format: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub unique_hash: Option<String>,
    pub file_size: Option<i64>,
    pub has_gps: bool,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

fn extract_query_param(identifier: &str, key: &str) -> Option<String> {
    let (_, query) = identifier.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub(crate) fn resolve_album_root_path(
    identifier: Option<&str>,
    specific_path: Option<&str>,
) -> Option<String> {
    let ident = identifier?;
    let base = extract_query_param(ident, "mountpath")
        .or_else(|| extract_query_param(ident, "path"))?;
    let sub = specific_path.unwrap_or("");
    if sub.is_empty() || sub == "/" {
        Some(base)
    } else {
        Some(format!(
            "{}/{}",
            base.trim_end_matches('/'),
            sub.trim_start_matches('/')
        ))
    }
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
struct RawTag {
    id: i64,
    pid: i64,
    name: String,
    direct_count: i64,
    recursive_count: i64,
}

fn load_internal_tag_ids(conn: &Connection) -> Result<HashSet<i64>, CliError> {
    let mut ids = HashSet::new();

    let mut prop_stmt = conn.prepare(
        "SELECT DISTINCT tagid FROM TagProperties WHERE property = ?1 AND tagid IS NOT NULL",
    )?;
    for row in prop_stmt.query_map([INTERNAL_TAG_PROPERTY], |r| r.get::<_, i64>(0))? {
        ids.insert(row?);
    }

    let mut root_stmt =
        conn.prepare("SELECT id FROM Tags WHERE pid = 0 AND name = ?1")?;
    let root_ids: Vec<i64> = root_stmt
        .query_map([INTERNAL_TAGS_ROOT], |r| r.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for rid in root_ids {
        ids.insert(rid);
        let mut desc_stmt = conn.prepare("SELECT id FROM TagsTree WHERE pid = ?1")?;
        for row in desc_stmt.query_map([rid], |r| r.get::<_, i64>(0))? {
            ids.insert(row?);
        }
    }

    Ok(ids)
}

fn build_tag_paths(tags: &[RawTag]) -> HashMap<i64, String> {
    let by_id: HashMap<i64, &RawTag> = tags.iter().map(|t| (t.id, t)).collect();
    let mut out = HashMap::with_capacity(tags.len());

    for tag in tags {
        let mut segments = Vec::new();
        let mut cur_id = tag.id;
        let mut visited = HashSet::new();
        while cur_id > 0 && visited.insert(cur_id) {
            if let Some(node) = by_id.get(&cur_id) {
                segments.push(node.name.as_str());
                cur_id = node.pid;
            } else {
                break;
            }
        }
        segments.reverse();
        out.insert(tag.id, segments.join("/"));
    }

    out
}

pub fn list_tags(
    db_path: &Path,
    include_internal: bool,
    stderr: &mut dyn Write,
) -> Result<Vec<TagEntry>, CliError> {
    let (conn, _) = open_for_read(db_path, stderr)?;
    let internal_ids = load_internal_tag_ids(&conn)?;

    let mut stmt = conn.prepare(
        "SELECT
            t.id,
            COALESCE(t.pid, 0) AS pid,
            t.name,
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

    let raw_tags: Vec<RawTag> = stmt
        .query_map([], |row| {
            Ok(RawTag {
                id: row.get(0)?,
                pid: row.get(1)?,
                name: row.get(2)?,
                direct_count: row.get(3)?,
                recursive_count: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let path_map = build_tag_paths(&raw_tags);
    let mut entries: Vec<TagEntry> = raw_tags
        .into_iter()
        .filter_map(|t| {
            let path = path_map.get(&t.id).cloned().unwrap_or_else(|| t.name.clone());
            let internal = internal_ids.contains(&t.id)
                || path == INTERNAL_TAGS_ROOT
                || path.starts_with(&format!("{INTERNAL_TAGS_ROOT}/"));
            if !include_internal && internal {
                return None;
            }
            Some(TagEntry {
                id: t.id,
                pid: t.pid,
                name: t.name,
                path,
                internal,
                item_count: t.direct_count,
                recursive_item_count: t.recursive_count,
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
    let internal_ids = load_internal_tag_ids(&conn)?;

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

    let total_tags = query_count(&conn, "SELECT COUNT(*) FROM Tags")?;
    let internal_tags = internal_ids.len() as i64;
    let tags = (total_tags - internal_tags).max(0);

    let rated_items = query_count(
        &conn,
        "SELECT COUNT(*)
         FROM Images i
         INNER JOIN ImageInformation ii ON ii.imageid = i.id
         WHERE i.status = 1 AND ii.rating IS NOT NULL AND ii.rating >= 0",
    )?;
    let unrated_items = (total_items - rated_items).max(0);

    let tagged_items = if internal_ids.is_empty() {
        query_count(
            &conn,
            "SELECT COUNT(DISTINCT it.imageid)
             FROM ImageTags it
             INNER JOIN Images i ON i.id = it.imageid
             WHERE i.status = 1",
        )?
    } else {
        let mut sorted: Vec<i64> = internal_ids.iter().copied().collect();
        sorted.sort_unstable();
        let in_list: String = sorted
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT COUNT(DISTINCT it.imageid)
             FROM ImageTags it
             INNER JOIN Images i ON i.id = it.imageid
             WHERE i.status = 1 AND it.tagid NOT IN ({in_list})"
        );
        query_count(&conn, &sql)?
    };
    let untagged_items = (total_items - tagged_items).max(0);

    let duplicate_groups = query_count(
        &conn,
        "SELECT COUNT(*) FROM (
            SELECT 1 FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
        )",
    )?;
    let duplicate_items = query_count(
        &conn,
        "SELECT COALESCE(SUM(cnt), 0) FROM (
            SELECT COUNT(*) AS cnt FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
        )",
    )?;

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

fn join_item_path(
    root_path: Option<&str>,
    relative_path: &str,
    name: &str,
) -> Option<String> {
    let album_dir = join_album_path(root_path, relative_path)?;
    if album_dir == "/" {
        Some(format!("/{name}"))
    } else {
        Some(format!("{album_dir}/{name}"))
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

fn pick_tag_name(pick: PickLabelFilter) -> &'static str {
    match pick {
        PickLabelFilter::None => "Pick Label None",
        PickLabelFilter::Rejected => "Pick Label Rejected",
        PickLabelFilter::Pending => "Pick Label Pending",
        PickLabelFilter::Accepted => "Pick Label Accepted",
    }
}

fn color_tag_name(color: ColorLabelFilter) -> &'static str {
    match color {
        ColorLabelFilter::None => "Color Label None",
        ColorLabelFilter::Red => "Color Label Red",
        ColorLabelFilter::Orange => "Color Label Orange",
        ColorLabelFilter::Yellow => "Color Label Yellow",
        ColorLabelFilter::Green => "Color Label Green",
        ColorLabelFilter::Blue => "Color Label Blue",
        ColorLabelFilter::Magenta => "Color Label Magenta",
        ColorLabelFilter::Gray => "Color Label Gray",
        ColorLabelFilter::Black => "Color Label Black",
        ColorLabelFilter::White => "Color Label White",
    }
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

fn internal_label_maps(
    tags: &[RawTag],
    internal_ids: &HashSet<i64>,
) -> (HashMap<i64, &'static str>, HashMap<i64, &'static str>) {
    let mut pick_by_id = HashMap::new();
    let mut color_by_id = HashMap::new();

    for t in tags {
        if !internal_ids.contains(&t.id) {
            continue;
        }
        match t.name.as_str() {
            "Pick Label None" => {
                pick_by_id.insert(t.id, "none");
            }
            "Pick Label Rejected" => {
                pick_by_id.insert(t.id, "rejected");
            }
            "Pick Label Pending" => {
                pick_by_id.insert(t.id, "pending");
            }
            "Pick Label Accepted" => {
                pick_by_id.insert(t.id, "accepted");
            }
            "Color Label None" => {
                color_by_id.insert(t.id, "none");
            }
            "Color Label Red" => {
                color_by_id.insert(t.id, "red");
            }
            "Color Label Orange" => {
                color_by_id.insert(t.id, "orange");
            }
            "Color Label Yellow" => {
                color_by_id.insert(t.id, "yellow");
            }
            "Color Label Green" => {
                color_by_id.insert(t.id, "green");
            }
            "Color Label Blue" => {
                color_by_id.insert(t.id, "blue");
            }
            "Color Label Magenta" => {
                color_by_id.insert(t.id, "magenta");
            }
            "Color Label Gray" => {
                color_by_id.insert(t.id, "gray");
            }
            "Color Label Black" => {
                color_by_id.insert(t.id, "black");
            }
            "Color Label White" => {
                color_by_id.insert(t.id, "white");
            }
            _ => {}
        }
    }

    (pick_by_id, color_by_id)
}

pub fn query_items(
    db_path: &Path,
    opts: &QueryOptions,
    stderr: &mut dyn Write,
) -> Result<Vec<QueryItem>, CliError> {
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

    let (conn, _) = open_for_read(db_path, stderr)?;
    let internal_ids = load_internal_tag_ids(&conn)?;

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
        let Some(tag_id) = resolve_tag_id_by_path(&conn, tag_path)? else {
            return Ok(Vec::new());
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
                clauses.push("ii.rating IS NOT NULL AND ii.rating >= 0 AND ii.rating <= ?".to_string());
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Gt(v) => {
                clauses.push("ii.rating IS NOT NULL AND ii.rating > ?".to_string());
                bind_params.push(SqlValue::Integer(v));
            }
            RatingFilter::Lt(v) => {
                clauses.push("ii.rating IS NOT NULL AND ii.rating >= 0 AND ii.rating < ?".to_string());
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
        let pick_ids = find_internal_tag_ids_by_names(&conn, PICK_LABEL_TAGS)?;
        if !push_internal_label_clause(
            &mut clauses,
            &mut bind_params,
            &pick_ids,
            PICK_LABEL_TAGS,
            pick_tag_name(pick),
            pick == PickLabelFilter::None,
        ) {
            return Ok(Vec::new());
        }
    }

    if let Some(color) = opts.color {
        let color_ids = find_internal_tag_ids_by_names(&conn, COLOR_LABEL_TAGS)?;
        if !push_internal_label_clause(
            &mut clauses,
            &mut bind_params,
            &color_ids,
            COLOR_LABEL_TAGS,
            color_tag_name(color),
            color == ColorLabelFilter::None,
        ) {
            return Ok(Vec::new());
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

    if let Some(cam) = &opts.camera {
        let trimmed = cam.trim();
        if trimmed.is_empty() {
            return Err(CliError::Usage(
                "Invalid --camera value: search substring cannot be empty".to_string(),
            ));
        }
        let pat = format!("%{}%", escape_like_pattern(&trimmed.to_ascii_lowercase()));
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

    if opts.duplicates {
        let dup_status = if opts.include_obsolete {
            ""
        } else {
            " AND i2.status = 1"
        };
        clauses.push(format!(
            "i.uniqueHash IS NOT NULL AND i.uniqueHash != '' AND EXISTS (SELECT 1 FROM Images i2 WHERE i2.id != i.id AND i2.uniqueHash = i.uniqueHash AND i2.fileSize IS i.fileSize{dup_status})"
        ));
    }

    if opts.untagged {
        if internal_ids.is_empty() {
            clauses.push(
                "NOT EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id)".to_string(),
            );
        } else {
            let mut sorted: Vec<i64> = internal_ids.iter().copied().collect();
            sorted.sort_unstable();
            let in_list: String = sorted
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            clauses.push(format!(
                "NOT EXISTS (SELECT 1 FROM ImageTags it WHERE it.imageid = i.id AND it.tagid NOT IN ({in_list}))"
            ));
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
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
        "SELECT
            i.id,
            a.albumRoot,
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
         INNER JOIN Albums a ON a.id = i.album
         INNER JOIN AlbumRoots ar ON ar.id = a.albumRoot
         LEFT JOIN ImageInformation ii ON ii.imageid = i.id
         LEFT JOIN ImageMetadata im ON im.imageid = i.id
         LEFT JOIN ImagePositions ip ON ip.imageid = i.id
         {where_sql}
         {order_sql}
         {limit_sql}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<QueryItem> = stmt
        .query_map(params_from_iter(bind_params), |row| {
            let album_relative: String = row.get(3)?;
            let name: String = row.get(4)?;
            let identifier: Option<String> = row.get(5)?;
            let specific_path: Option<String> = row.get(6)?;
            let resolved_root =
                resolve_album_root_path(identifier.as_deref(), specific_path.as_deref());
            let full_path = join_item_path(resolved_root.as_deref(), &album_relative, &name);
            let raw_rating: Option<i64> = row.get(9)?;
            let rating = raw_rating.filter(|&r| r >= 0);
            let lat: Option<f64> = row.get(18)?;
            let lon: Option<f64> = row.get(19)?;
            let has_gps = lat.is_some() && lon.is_some();

            Ok(QueryItem {
                id: row.get(0)?,
                album_root_id: row.get(1)?,
                album_id: row.get(2)?,
                album: album_relative,
                name,
                full_path,
                status: row.get(7)?,
                category: category_name(row.get(8)?),
                rating,
                pick: "none".to_string(),
                color: "none".to_string(),
                tags: Vec::new(),
                creation_date: row.get(10)?,
                width: row.get(11)?,
                height: row.get(12)?,
                format: row.get(13)?,
                make: row.get(14)?,
                model: row.get(15)?,
                unique_hash: row.get(16)?,
                file_size: row.get(17)?,
                has_gps,
                latitude: lat,
                longitude: lon,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if items.is_empty() {
        return Ok(items);
    }

    let mut tag_stmt = conn.prepare("SELECT id, COALESCE(pid, 0), name FROM Tags ORDER BY id")?;
    let raw_tags: Vec<RawTag> = tag_stmt
        .query_map([], |row| {
            Ok(RawTag {
                id: row.get(0)?,
                pid: row.get(1)?,
                name: row.get(2)?,
                direct_count: 0,
                recursive_count: 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let path_map = build_tag_paths(&raw_tags);
    let (pick_by_id, color_by_id) = internal_label_maps(&raw_tags, &internal_ids);

    let item_id_list: String = items
        .iter()
        .map(|it| it.id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut it_stmt = conn.prepare(&format!(
        "SELECT imageid, tagid FROM ImageTags WHERE imageid IN ({item_id_list})"
    ))?;

    let mut item_idx: HashMap<i64, usize> = HashMap::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        item_idx.insert(item.id, idx);
    }

    let rows = it_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (image_id, tag_id) = row?;
        let Some(&idx) = item_idx.get(&image_id) else {
            continue;
        };
        if let Some(&pick) = pick_by_id.get(&tag_id) {
            items[idx].pick = pick.to_string();
        } else if let Some(&color) = color_by_id.get(&tag_id) {
            items[idx].color = color.to_string();
        } else if !internal_ids.contains(&tag_id) {
            if let Some(path) = path_map.get(&tag_id) {
                items[idx].tags.push(path.clone());
            }
        }
    }

    for item in &mut items {
        item.tags.sort();
        item.tags.dedup();
    }

    Ok(items)
}
