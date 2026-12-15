use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::error::CliError;
use crate::oplog::{
    apply_journal_op, commit_and_journal, JournalOp, MutationOptions, MutationReport,
    RelocateRootState,
};
use crate::schema::{open_for_write, resolve_album_root_path};

pub const ROOT_TYPE_VOLUME_HARD_WIRED: i64 = 1;
pub const ROOT_TYPE_NETWORK: i64 = 3;

/// digiKam `CollectionLocation::CaseSensitivity` enum values (`collectionlocation.h`).
pub const CASE_SENSITIVITY_INSENSITIVE: i64 = 1;
pub const CASE_SENSITIVITY_SENSITIVE: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocateType {
    Network,
    LocalUuid,
    LocalPath,
}

impl RelocateType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::LocalUuid => "local-uuid",
            Self::LocalPath => "local-path",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RelocateOptions<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub relocate_type: RelocateType,
    pub uuid: Option<&'a str>,
    pub case_sensitive: Option<bool>,
    pub mutation: MutationOptions<'a>,
}

/// Percent-encode a URL query item value matching Qt `QUrlQuery` / RFC 3986 path preservation:
/// keeps ASCII alphanumerics, `-`, `.`, `_`, `~`, and `/` unencoded while `%XX`-encoding
/// spaces, query delimiters (`&`, `=`, `?`, `#`, `+`, `%`), and non-ASCII bytes.
pub fn percent_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            let hi = (b >> 4) & 0x0f;
            let lo = b & 0x0f;
            out.push(char::from_digit(hi as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit(lo as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    out
}

fn normalize_abs_path(raw: &str, flag: &str) -> Result<String, CliError> {
    if raw.trim().is_empty() {
        return Err(CliError::Usage(format!("{flag} path cannot be empty")));
    }
    if !raw.starts_with('/') {
        return Err(CliError::Usage(format!(
            "{flag} must be an absolute path starting with '/' (got '{raw}')"
        )));
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn normalize_match_path(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn read_collection_file_uuid(root_dir: &Path) -> Option<String> {
    let uuid_file = root_dir.join(".dtrash").join("digikam.uuid");
    let raw = fs::read_to_string(uuid_file).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn default_case_sensitivity() -> i64 {
    if cfg!(target_os = "macos") {
        CASE_SENSITIVITY_INSENSITIVE
    } else {
        CASE_SENSITIVITY_SENSITIVE
    }
}

fn build_target_root_state(
    clean_to: &str,
    relocate_type: RelocateType,
    uuid: Option<&str>,
    case_sensitive: Option<bool>,
) -> Result<RelocateRootState, CliError> {
    let case_sensitivity = Some(match case_sensitive {
        Some(true) => CASE_SENSITIVITY_SENSITIVE,
        Some(false) => CASE_SENSITIVITY_INSENSITIVE,
        None => default_case_sensitivity(),
    });

    match relocate_type {
        RelocateType::Network => {
            if uuid.is_some() {
                return Err(CliError::Usage(
                    "--uuid is only valid with --type local-uuid".to_string(),
                ));
            }
            Ok(RelocateRootState {
                identifier: Some(format!(
                    "networkshareid:?mountpath={}",
                    percent_encode_query_value(clean_to)
                )),
                specific_path: Some("/".to_string()),
                case_sensitivity,
                root_type: ROOT_TYPE_NETWORK,
            })
        }
        RelocateType::LocalPath => {
            if uuid.is_some() {
                return Err(CliError::Usage(
                    "--uuid is only valid with --type local-uuid".to_string(),
                ));
            }
            Ok(RelocateRootState {
                identifier: Some(format!(
                    "volumeid:?path={}",
                    percent_encode_query_value(clean_to)
                )),
                specific_path: Some("/".to_string()),
                case_sensitivity,
                root_type: ROOT_TYPE_VOLUME_HARD_WIRED,
            })
        }
        RelocateType::LocalUuid => {
            let raw_uuid = uuid.map(str::trim).filter(|u| !u.is_empty()).ok_or_else(|| {
                CliError::Usage("--uuid <UUID> is required when --type is local-uuid".to_string())
            })?;
            let mut identifier = format!("volumeid:?uuid={}", percent_encode_query_value(raw_uuid));
            if let Some(file_uuid) = read_collection_file_uuid(Path::new(clean_to)) {
                identifier.push_str("&fileuuid=");
                identifier.push_str(&percent_encode_query_value(&file_uuid));
            }
            Ok(RelocateRootState {
                identifier: Some(identifier),
                specific_path: Some(clean_to.to_string()),
                case_sensitivity,
                root_type: ROOT_TYPE_VOLUME_HARD_WIRED,
            })
        }
    }
}

fn paths_match(candidate: &str, from: &str, from_canon: Option<&Path>) -> bool {
    if normalize_match_path(candidate) == normalize_match_path(from) {
        return true;
    }
    if let Some(fc) = from_canon {
        if let Ok(cand_canon) = fs::canonicalize(candidate) {
            return cand_canon == fc;
        }
    }
    false
}

fn match_album_root(
    conn: &Connection,
    from: &str,
) -> Result<(i64, RelocateRootState), CliError> {
    let mut stmt = conn.prepare(
        "SELECT id, identifier, specificPath, caseSensitivity, type
         FROM AlbumRoots
         ORDER BY id",
    )?;
    let rows: Vec<(i64, RelocateRootState)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                RelocateRootState {
                    identifier: row.get(1)?,
                    specific_path: row.get(2)?,
                    case_sensitivity: row.get(3)?,
                    root_type: row.get(4)?,
                },
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Ok(target_id) = from.parse::<i64>() {
        if target_id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid Collection Root ID '{from}' (must be positive)"
            )));
        }
        return rows
            .into_iter()
            .find(|(id, _)| *id == target_id)
            .ok_or_else(|| {
                CliError::NotFound(format!("Collection Root #{target_id} not found in Catalog"))
            });
    }

    let from_canon: Option<PathBuf> = fs::canonicalize(from).ok();
    let mut matches: Vec<(i64, RelocateRootState)> = Vec::new();
    for (id, state) in rows {
        let resolved =
            resolve_album_root_path(state.identifier.as_deref(), state.specific_path.as_deref());
        let matched_resolved = resolved
            .as_deref()
            .is_some_and(|p| paths_match(p, from, from_canon.as_deref()));
        let matched_ident = state.identifier.as_deref() == Some(from);
        let matched_specific = resolved.is_none()
            && state
                .specific_path
                .as_deref()
                .is_some_and(|sp| paths_match(sp, from, from_canon.as_deref()));
        if matched_resolved || matched_ident || matched_specific {
            matches.push((id, state));
        }
    }

    match matches.len() {
        0 => Err(CliError::NotFound(format!(
            "No Collection Root matching '{from}' found in Catalog"
        ))),
        1 => Ok(matches.remove(0)),
        _ => {
            let ids = matches
                .iter()
                .map(|(id, _)| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(CliError::Usage(format!(
                "Ambiguous --from '{from}': matches multiple Collection Roots ({ids}); pass a root ID instead"
            )))
        }
    }
}

fn checkpoint_wal_truncate(db_path: &Path, force: bool) -> Result<(), CliError> {
    let (conn, _) = open_for_write(db_path, force)?;
    let (busy, _log_frames, _checkpointed): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 {
        return Err(CliError::Other(
            "WAL checkpoint was blocked by an active database transaction (busy); close other readers/writers and retry".to_string(),
        ));
    }
    Ok(())
}

pub fn run_relocate(
    db_path: &Path,
    opts: &RelocateOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let from = opts.from.trim();
    if from.is_empty() {
        return Err(CliError::Usage("--from cannot be empty".to_string()));
    }
    let clean_to = normalize_abs_path(opts.to, "--to")?;
    let target_state =
        build_target_root_state(&clean_to, opts.relocate_type, opts.uuid, opts.case_sensitive)?;

    let command = format!(
        "relocate --from {from} --to {clean_to} --type {}",
        opts.relocate_type.as_str()
    );

    let report = commit_and_journal(
        db_path,
        &opts.mutation,
        command,
        1,
        None,
        |conn| {
            let (root_id, before) = match_album_root(conn, from)?;
            if before == target_state {
                Ok(Vec::new())
            } else {
                Ok(vec![JournalOp::RelocateRoot {
                    root_id,
                    before,
                    after: target_state.clone(),
                }])
            }
        },
        |tx| {
            let (root_id, before) = match_album_root(tx, from)?;
            if before == target_state {
                return Ok(Vec::new());
            }
            let op = JournalOp::RelocateRoot {
                root_id,
                before,
                after: target_state.clone(),
            };
            apply_journal_op(tx, &op)?;
            Ok(vec![op])
        },
        stderr,
    )?;

    if !opts.mutation.dry_run {
        checkpoint_wal_truncate(db_path, opts.mutation.force)?;
    }

    Ok(report)
}
