use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::error::CliError;
use crate::schema::open_for_read;

#[derive(Debug, Clone, Serialize)]
pub struct BackupReport {
    pub source_db: String,
    pub dest_path: String,
    pub bytes: u64,
    pub integrity_ok: bool,
    pub schema_version: Option<i64>,
}

pub fn run_backup(
    db_path: &Path,
    dest_path: &Path,
    force: bool,
    stderr: &mut dyn Write,
) -> Result<BackupReport, CliError> {
    if dest_path.exists() && !force {
        return Err(CliError::AlreadyExists(format!(
            "Backup destination '{}' already exists (pass --force to overwrite)",
            dest_path.display()
        )));
    }

    let (conn, info) = open_for_read(db_path, stderr)?;

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    if dest_path.exists() {
        fs::remove_file(dest_path)?;
    }

    let dest_str = dest_path.to_str().ok_or_else(|| {
        CliError::Usage(format!(
            "Backup destination path is not valid UTF-8: {}",
            dest_path.display()
        ))
    })?;

    conn.execute("VACUUM INTO ?1", [dest_str])?;

    let snap_conn = Connection::open_with_flags(dest_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String =
        snap_conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    let integrity_ok = integrity.eq_ignore_ascii_case("ok");
    if !integrity_ok {
        return Err(CliError::IntegrityFailed(format!(
            "Backup snapshot failed integrity check: {integrity}"
        )));
    }

    let bytes = fs::metadata(dest_path)?.len();

    Ok(BackupReport {
        source_db: db_path.display().to_string(),
        dest_path: dest_path.display().to_string(),
        bytes,
        integrity_ok,
        schema_version: info.db_version,
    })
}

pub fn create_pre_mutation_backup(
    db_path: &Path,
    stderr: &mut dyn Write,
) -> Result<PathBuf, CliError> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let base = db_path.to_string_lossy();
    let mut candidate = PathBuf::from(format!("{base}.backup-{stamp}.db"));
    let mut seq = 1usize;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}.backup-{stamp}-{seq}.db"));
        seq += 1;
    }
    run_backup(db_path, &candidate, false, stderr)?;
    Ok(candidate)
}
