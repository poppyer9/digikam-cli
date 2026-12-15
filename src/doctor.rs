use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::error::CliError;
use crate::schema::guard::{read_schema_info, warn_if_not_v17};

#[derive(Debug, Clone, Serialize)]
pub struct OrphanCounts {
    pub albums_without_root: i64,
    pub images_without_album: i64,
    pub images_with_null_album: i64,
    pub image_tags_without_image: i64,
    pub image_tags_without_tag: i64,
    pub child_rows_without_image: i64,
}

impl OrphanCounts {
    pub fn total(&self) -> i64 {
        self.albums_without_root
            + self.images_without_album
            + self.image_tags_without_image
            + self.image_tags_without_tag
            + self.child_rows_without_image
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AlbumRootCheck {
    pub id: i64,
    pub label: Option<String>,
    pub identifier: Option<String>,
    pub specific_path: Option<String>,
    pub resolved_path: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateSummary {
    pub duplicate_groups: i64,
    pub duplicate_items: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WalState {
    pub journal_mode: String,
    pub wal_exists: bool,
    pub wal_bytes: u64,
    pub shm_exists: bool,
    pub shm_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub db_path: String,
    pub healthy: bool,
    pub integrity_ok: bool,
    pub integrity_messages: Vec<String>,
    pub schema_version: Option<i64>,
    pub schema_required_version: Option<i64>,
    pub unique_hash_version: Option<i64>,
    pub schema_ok: bool,
    pub wal: WalState,
    pub orphans: OrphanCounts,
    pub album_roots: Vec<AlbumRootCheck>,
    pub duplicates: DuplicateSummary,
}

const IMAGE_CHILD_TABLES: &[&str] = &[
    "ImageInformation",
    "ImageMetadata",
    "VideoMetadata",
    "ImagePositions",
    "ImageComments",
    "ImageCopyright",
    "ImageProperties",
    "ImageHistory",
    "ImageTagProperties",
];

fn sidecar_stat(db_path: &Path, suffix: &str) -> (bool, u64) {
    let path = PathBuf::from(format!("{}{suffix}", db_path.to_string_lossy()));
    match fs::metadata(path) {
        Ok(meta) => (true, meta.len()),
        Err(_) => (false, 0),
    }
}

fn query_i64(conn: &Connection, sql: &str) -> Result<i64, CliError> {
    Ok(conn.query_row(sql, [], |row| row.get(0))?)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, CliError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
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

fn resolve_album_root_path(identifier: Option<&str>, specific_path: Option<&str>) -> Option<String> {
    let ident = identifier?;
    let base = extract_query_param(ident, "mountpath")
        .or_else(|| extract_query_param(ident, "path"))?;
    let sub = specific_path.unwrap_or("");
    if sub.is_empty() || sub == "/" {
        Some(base)
    } else {
        let base_trimmed = base.trim_end_matches('/');
        let sub_trimmed = sub.trim_start_matches('/');
        Some(format!("{base_trimmed}/{sub_trimmed}"))
    }
}

pub fn run_doctor(db_path: &Path, stderr: &mut dyn Write) -> Result<DoctorReport, CliError> {
    if !db_path.exists() {
        return Err(CliError::NotFound(format!(
            "Catalog '{}' does not exist",
            db_path.display()
        )));
    }

    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let integrity_rows: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let integrity_ok = integrity_rows.len() == 1
        && integrity_rows[0].eq_ignore_ascii_case("ok");
    let integrity_messages = if integrity_ok {
        Vec::new()
    } else {
        integrity_rows
    };

    let schema_info = read_schema_info(&conn)?;
    warn_if_not_v17(&schema_info, stderr);

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))?
        .to_lowercase();
    let (wal_exists, wal_bytes) = sidecar_stat(db_path, "-wal");
    let (shm_exists, shm_bytes) = sidecar_stat(db_path, "-shm");

    let has_core_tables = table_exists(&conn, "AlbumRoots")?
        && table_exists(&conn, "Albums")?
        && table_exists(&conn, "Images")?
        && table_exists(&conn, "Tags")?
        && table_exists(&conn, "ImageTags")?;

    let orphans = if has_core_tables {
        let albums_without_root = query_i64(
            &conn,
            "SELECT COUNT(*) FROM Albums WHERE albumRoot NOT IN (SELECT id FROM AlbumRoots)",
        )?;
        let images_without_album = query_i64(
            &conn,
            "SELECT COUNT(*) FROM Images WHERE album IS NOT NULL AND album NOT IN (SELECT id FROM Albums)",
        )?;
        let images_with_null_album = query_i64(
            &conn,
            "SELECT COUNT(*) FROM Images WHERE album IS NULL",
        )?;
        let image_tags_without_image = query_i64(
            &conn,
            "SELECT COUNT(*) FROM ImageTags WHERE imageid NOT IN (SELECT id FROM Images)",
        )?;
        let image_tags_without_tag = query_i64(
            &conn,
            "SELECT COUNT(*) FROM ImageTags WHERE tagid NOT IN (SELECT id FROM Tags)",
        )?;

        let mut child_rows_without_image = 0i64;
        for table in IMAGE_CHILD_TABLES {
            if table_exists(&conn, table)? {
                let sql = format!(
                    "SELECT COUNT(*) FROM {table} WHERE imageid NOT IN (SELECT id FROM Images)"
                );
                child_rows_without_image += query_i64(&conn, &sql)?;
            }
        }
        if table_exists(&conn, "ImageRelations")? {
            child_rows_without_image += query_i64(
                &conn,
                "SELECT COUNT(*) FROM ImageRelations WHERE subject NOT IN (SELECT id FROM Images) OR object NOT IN (SELECT id FROM Images)",
            )?;
        }

        OrphanCounts {
            albums_without_root,
            images_without_album,
            images_with_null_album,
            image_tags_without_image,
            image_tags_without_tag,
            child_rows_without_image,
        }
    } else {
        OrphanCounts {
            albums_without_root: 0,
            images_without_album: 0,
            images_with_null_album: 0,
            image_tags_without_image: 0,
            image_tags_without_tag: 0,
            child_rows_without_image: 0,
        }
    };

    let mut album_roots = Vec::new();
    if table_exists(&conn, "AlbumRoots")? {
        let mut root_stmt = conn.prepare(
            "SELECT id, label, identifier, specificPath FROM AlbumRoots ORDER BY id",
        )?;
        let rows = root_stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (id, label, identifier, specific_path) = row?;
            let resolved_path =
                resolve_album_root_path(identifier.as_deref(), specific_path.as_deref());
            let status = match &resolved_path {
                Some(path) if Path::new(path).is_dir() => "ok".to_string(),
                Some(_) => "missing".to_string(),
                None => "unverified".to_string(),
            };
            album_roots.push(AlbumRootCheck {
                id,
                label,
                identifier,
                specific_path,
                resolved_path,
                status,
            });
        }
    }

    let duplicates = if table_exists(&conn, "Images")? {
        let duplicate_groups = query_i64(
            &conn,
            "SELECT COUNT(*) FROM (
                SELECT 1 FROM Images
                WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
                GROUP BY uniqueHash, fileSize
                HAVING COUNT(*) > 1
            )",
        )?;
        let duplicate_items = query_i64(
            &conn,
            "SELECT COALESCE(SUM(cnt), 0) FROM (
                SELECT COUNT(*) AS cnt FROM Images
                WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
                GROUP BY uniqueHash, fileSize
                HAVING COUNT(*) > 1
            )",
        )?;
        DuplicateSummary {
            duplicate_groups,
            duplicate_items,
        }
    } else {
        DuplicateSummary {
            duplicate_groups: 0,
            duplicate_items: 0,
        }
    };

    let any_missing_root = album_roots.iter().any(|r| r.status == "missing");
    let healthy =
        integrity_ok && schema_info.is_v17 && has_core_tables && orphans.total() == 0 && !any_missing_root;

    Ok(DoctorReport {
        db_path: db_path.display().to_string(),
        healthy,
        integrity_ok,
        integrity_messages,
        schema_version: schema_info.db_version,
        schema_required_version: schema_info.db_version_required,
        unique_hash_version: schema_info.unique_hash_version,
        schema_ok: schema_info.is_v17 && has_core_tables,
        wal: WalState {
            journal_mode,
            wal_exists,
            wal_bytes,
            shm_exists,
            shm_bytes,
        },
        orphans,
        album_roots,
        duplicates,
    })
}
