use rusqlite::Connection;

use crate::error::CliError;

pub mod ddl;
pub mod guard;
pub mod seed;

pub const SCHEMA_VERSION_V17: i64 = 17;
pub const SCHEMA_VERSION_REQUIRED: i64 = 16;
pub const UNIQUE_HASH_VERSION: i64 = 3;

pub use ddl::init_catalog;
pub use guard::{open_for_read, open_for_write, read_schema_info, SchemaInfo};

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

pub fn resolve_album_root_path(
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

pub fn count_visible_duplicates(conn: &Connection) -> Result<(i64, i64), CliError> {
    let groups: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (
            SELECT 1 FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
        )",
        [],
        |r| r.get(0),
    )?;
    let items: i64 = conn.query_row(
        "SELECT COALESCE(SUM(cnt), 0) FROM (
            SELECT COUNT(*) AS cnt FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
        )",
        [],
        |r| r.get(0),
    )?;
    Ok((groups, items))
}
