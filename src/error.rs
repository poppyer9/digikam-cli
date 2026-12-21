use std::fmt;

/// Deterministic process exit codes for `digikam-cli`.
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const GENERAL_ERROR: i32 = 1;
    pub const USAGE_ERROR: i32 = 2;
    pub const SCHEMA_MISMATCH: i32 = 3;
    pub const CONFLICT_OR_MISSING: i32 = 4;
}

#[derive(Debug)]
pub enum CliError {
    Usage(String),
    SchemaMismatch {
        found: Option<i64>,
        expected: i64,
        detail: String,
    },
    AlreadyExists(String),
    NotFound(String),
    IntegrityFailed(String),
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Other(String),
}

impl CliError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CliError::Usage(_) => exit_code::USAGE_ERROR,
            CliError::SchemaMismatch { .. } => exit_code::SCHEMA_MISMATCH,
            CliError::AlreadyExists(_) | CliError::NotFound(_) => exit_code::CONFLICT_OR_MISSING,
            CliError::IntegrityFailed(_)
            | CliError::Io(_)
            | CliError::Sqlite(_)
            | CliError::Other(_) => exit_code::GENERAL_ERROR,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            CliError::Usage(_) => "USAGE_ERROR",
            CliError::SchemaMismatch { .. } => "SCHEMA_MISMATCH",
            CliError::AlreadyExists(_) => "ALREADY_EXISTS",
            CliError::NotFound(_) => "NOT_FOUND",
            CliError::IntegrityFailed(_) => "INTEGRITY_FAILED",
            CliError::Io(_) => "IO_ERROR",
            CliError::Sqlite(_) => "SQLITE_ERROR",
            CliError::Other(_) => "INTERNAL_ERROR",
        }
    }

    pub fn hint(&self) -> Option<&'static str> {
        match self {
            CliError::SchemaMismatch { .. } => Some("Pass --force to override schema guard"),
            CliError::Usage(msg) if msg.contains("DIGIKAM_DB") => {
                Some("Pass --db <PATH> or set DIGIKAM_DB")
            }
            CliError::Usage(msg) if msg.contains("DIGIKAM_OUTPUT") => {
                Some("Set DIGIKAM_OUTPUT to table, json, or ndjson")
            }
            CliError::NotFound(msg) if msg.contains("--create-album") => {
                Some("Pass --create-album to create missing destination Albums")
            }
            CliError::NotFound(msg) if msg.contains("--create-parents") => {
                Some("Pass --create-parents to create missing destination parent Albums")
            }
            CliError::AlreadyExists(msg) if msg.contains("--force") => {
                Some("Pass --force to overwrite the existing target")
            }
            _ => None,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Usage(msg) => write!(f, "{msg}"),
            CliError::SchemaMismatch {
                found,
                expected,
                detail,
            } => match found {
                Some(v) => write!(
                    f,
                    "Catalog schema version mismatch: found v{v}, expected v{expected} ({detail}). Pass --force to override."
                ),
                None => write!(
                    f,
                    "Catalog schema version missing or invalid (expected v{expected}: {detail}). Pass --force to override."
                ),
            },
            CliError::AlreadyExists(msg) => write!(f, "Already exists: {msg}"),
            CliError::NotFound(msg) => write!(f, "Not found: {msg}"),
            CliError::IntegrityFailed(msg) => write!(f, "Integrity check failed: {msg}"),
            CliError::Io(err) => write!(f, "I/O error: {err}"),
            CliError::Sqlite(err) => write!(f, "SQLite error: {err}"),
            CliError::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for CliError {}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        CliError::Io(value)
    }
}

impl From<rusqlite::Error> for CliError {
    fn from(value: rusqlite::Error) -> Self {
        CliError::Sqlite(value)
    }
}
