use std::time::Duration;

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

/// Parse a positive millisecond override from `var`, falling back to `default_ms`.
pub fn positive_ms_env(var: &str, default_ms: u64) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(default_ms))
}

/// digiKam `CollectionLocation::CaseSensitivity` enum values (`collectionlocation.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum CaseSensitivity {
    Unknown = 0,
    Insensitive = 1,
    Sensitive = 2,
}

impl CaseSensitivity {
    /// OS default matching digiKam's filesystem assumptions (case-insensitive on macOS,
    /// case-sensitive on Linux/POSIX).
    pub fn default_for_os() -> Self {
        if cfg!(target_os = "macos") {
            Self::Insensitive
        } else {
            Self::Sensitive
        }
    }

    pub fn from_override(case_sensitive: Option<bool>) -> Self {
        match case_sensitive {
            Some(true) => Self::Sensitive,
            Some(false) => Self::Insensitive,
            None => Self::default_for_os(),
        }
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn extract_query_param(identifier: &str, key: &str) -> Option<String> {
    let (_, query) = identifier.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(percent_decode(v));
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
    let (groups, items): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(cnt), 0) FROM (
            SELECT COUNT(*) AS cnt FROM Images
            WHERE uniqueHash IS NOT NULL AND uniqueHash != '' AND status = 1
            GROUP BY uniqueHash, fileSize
            HAVING COUNT(*) > 1
        )",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((groups, items))
}
