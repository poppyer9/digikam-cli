use std::io::Write;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;

use crate::error::CliError;
use crate::schema::SCHEMA_VERSION_V17;

const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5000;
const BUSY_TIMEOUT_ENV: &str = "DIGIKAM_CLI_BUSY_TIMEOUT_MS";

fn busy_timeout_from_env() -> Duration {
    std::env::var(BUSY_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(DEFAULT_BUSY_TIMEOUT_MS))
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaInfo {
    pub db_version: Option<i64>,
    pub db_version_required: Option<i64>,
    pub unique_hash_version: Option<i64>,
    pub is_v17: bool,
}

fn read_setting_i64(conn: &Connection, key: &str) -> Result<Option<i64>, CliError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM Settings WHERE keyword = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|s| s.trim().parse::<i64>().ok()))
}

pub fn read_schema_info(conn: &Connection) -> Result<SchemaInfo, CliError> {
    let settings_exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'Settings'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;

    if !settings_exists {
        return Ok(SchemaInfo {
            db_version: None,
            db_version_required: None,
            unique_hash_version: None,
            is_v17: false,
        });
    }

    let db_version = read_setting_i64(conn, "DBVersion")?;
    let db_version_required = read_setting_i64(conn, "DBVersionRequired")?;
    let unique_hash_version = read_setting_i64(conn, "uniqueHashVersion")?;

    Ok(SchemaInfo {
        db_version,
        db_version_required,
        unique_hash_version,
        is_v17: db_version == Some(SCHEMA_VERSION_V17),
    })
}

fn ensure_exists(db_path: &Path) -> Result<(), CliError> {
    if !db_path.exists() {
        return Err(CliError::NotFound(format!(
            "Catalog '{}' does not exist",
            db_path.display()
        )));
    }
    Ok(())
}

pub fn warn_if_not_v17(info: &SchemaInfo, stderr: &mut dyn Write) {
    if !info.is_v17 {
        match info.db_version {
            Some(v) => {
                let _ = writeln!(
                    stderr,
                    "warning: Catalog schema version is v{v} (expected v{SCHEMA_VERSION_V17}); proceeding in read-only mode"
                );
            }
            None => {
                let _ = writeln!(
                    stderr,
                    "warning: Catalog schema version (Settings.DBVersion) is missing (expected v{SCHEMA_VERSION_V17}); proceeding in read-only mode"
                );
            }
        }
    }
}

pub fn open_for_read(
    db_path: &Path,
    stderr: &mut dyn Write,
) -> Result<(Connection, SchemaInfo), CliError> {
    ensure_exists(db_path)?;
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let info = read_schema_info(&conn)?;
    warn_if_not_v17(&info, stderr);
    Ok((conn, info))
}

pub fn open_for_write(db_path: &Path, force: bool) -> Result<(Connection, SchemaInfo), CliError> {
    ensure_exists(db_path)?;
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(busy_timeout_from_env())?;
    let info = read_schema_info(&conn)?;
    if !info.is_v17 && !force {
        return Err(CliError::SchemaMismatch {
            found: info.db_version,
            expected: SCHEMA_VERSION_V17,
            detail: "refusing write to non-v17 Catalog".to_string(),
        });
    }
    Ok((conn, info))
}
