use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::backup::create_pre_mutation_backup;
use crate::error::CliError;
use crate::schema::open_for_write;

static TX_COUNTER: AtomicU64 = AtomicU64::new(0);

const CROCKFORD_BASE32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn default_oplog_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".oplog.jsonl");
    PathBuf::from(os)
}

pub fn resolve_oplog_path(db_path: &Path, custom_oplog: Option<&Path>) -> PathBuf {
    match custom_oplog {
        Some(p) => p.to_path_buf(),
        None => default_oplog_path(db_path),
    }
}

pub fn generate_tx_id() -> String {
    let millis = Utc::now().timestamp_millis().max(0) as u64;
    let mut rand_bytes = [0u8; 10];
    let urandom_ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut rand_bytes))
        .is_ok();
    if !urandom_ok {
        let seq = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id() as u64;
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
        rand_bytes[..8].copy_from_slice(&(nanos ^ seq.rotate_left(17)).to_be_bytes());
        rand_bytes[8..].copy_from_slice(&(pid as u16).to_be_bytes());
    } else {
        // Mix in monotonic counter into final 2 bytes so same-ms calls are distinct
        let seq = (TX_COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff) as u16;
        let existing = u16::from_be_bytes([rand_bytes[8], rand_bytes[9]]);
        rand_bytes[8..].copy_from_slice(&(existing ^ seq).to_be_bytes());
    }

    let mut out = [b'0'; 26];
    // 48-bit timestamp -> 10 base32 chars (top 2 bits zero)
    let mut ts = millis;
    for i in (0..10).rev() {
        out[i] = CROCKFORD_BASE32[(ts & 0x1f) as usize];
        ts >>= 5;
    }
    // 80-bit randomness -> 16 base32 chars
    let mut bit_buf: u16 = 0;
    let mut bit_count: u8 = 0;
    let mut out_idx = 10;
    for b in rand_bytes {
        bit_buf = (bit_buf << 8) | (b as u16);
        bit_count += 8;
        while bit_count >= 5 {
            bit_count -= 5;
            let idx = ((bit_buf >> bit_count) & 0x1f) as usize;
            out[out_idx] = CROCKFORD_BASE32[idx];
            out_idx += 1;
        }
    }

    String::from_utf8(out.to_vec()).expect("ASCII Crockford base32")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelocateRootState {
    pub identifier: Option<String>,
    pub specific_path: Option<String>,
    pub case_sensitivity: Option<i64>,
    pub root_type: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum JournalOp {
    SetRating {
        item_id: i64,
        before: Option<i64>,
        after: Option<i64>,
    },
    AddTag {
        item_id: i64,
        tag_id: i64,
        tag_path: String,
    },
    RemoveTag {
        item_id: i64,
        tag_id: i64,
        tag_path: String,
    },
    SetCaption {
        item_id: i64,
        before: Option<String>,
        after: Option<String>,
    },
    TagCreate {
        tag_id: i64,
        pid: i64,
        name: String,
        path: String,
    },
    TagDelete {
        tag_id: i64,
        pid: i64,
        name: String,
        path: String,
    },
    TagRename {
        tag_id: i64,
        pid: i64,
        before_name: String,
        after_name: String,
    },
    TagMove {
        tag_id: i64,
        name: String,
        before_pid: i64,
        after_pid: i64,
        before_path: String,
        after_path: String,
    },
    RelocateRoot {
        root_id: i64,
        before: RelocateRootState,
        after: RelocateRootState,
    },
}

impl JournalOp {
    pub fn inverse(&self) -> Self {
        match self {
            Self::SetRating {
                item_id,
                before,
                after,
            } => Self::SetRating {
                item_id: *item_id,
                before: *after,
                after: *before,
            },
            Self::AddTag {
                item_id,
                tag_id,
                tag_path,
            } => Self::RemoveTag {
                item_id: *item_id,
                tag_id: *tag_id,
                tag_path: tag_path.clone(),
            },
            Self::RemoveTag {
                item_id,
                tag_id,
                tag_path,
            } => Self::AddTag {
                item_id: *item_id,
                tag_id: *tag_id,
                tag_path: tag_path.clone(),
            },
            Self::SetCaption {
                item_id,
                before,
                after,
            } => Self::SetCaption {
                item_id: *item_id,
                before: after.clone(),
                after: before.clone(),
            },
            Self::TagCreate {
                tag_id,
                pid,
                name,
                path,
            } => Self::TagDelete {
                tag_id: *tag_id,
                pid: *pid,
                name: name.clone(),
                path: path.clone(),
            },
            Self::TagDelete {
                tag_id,
                pid,
                name,
                path,
            } => Self::TagCreate {
                tag_id: *tag_id,
                pid: *pid,
                name: name.clone(),
                path: path.clone(),
            },
            Self::TagRename {
                tag_id,
                pid,
                before_name,
                after_name,
            } => Self::TagRename {
                tag_id: *tag_id,
                pid: *pid,
                before_name: after_name.clone(),
                after_name: before_name.clone(),
            },
            Self::TagMove {
                tag_id,
                name,
                before_pid,
                after_pid,
                before_path,
                after_path,
            } => Self::TagMove {
                tag_id: *tag_id,
                name: name.clone(),
                before_pid: *after_pid,
                after_pid: *before_pid,
                before_path: after_path.clone(),
                after_path: before_path.clone(),
            },
            Self::RelocateRoot {
                root_id,
                before,
                after,
            } => Self::RelocateRoot {
                root_id: *root_id,
                before: after.clone(),
                after: before.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub tx_id: String,
    pub timestamp: String,
    pub command: String,
    pub reverted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverts_tx_id: Option<String>,
    pub ops: Vec<JournalOp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MutationReport {
    pub db_path: String,
    pub oplog_path: String,
    pub command: String,
    pub dry_run: bool,
    pub committed: bool,
    pub tx_id: Option<String>,
    pub backup_path: Option<String>,
    pub target_items: usize,
    pub changed_count: usize,
    pub ops: Vec<JournalOp>,
}

pub fn append_entry(oplog_path: &Path, entry: &JournalEntry) -> Result<(), CliError> {
    if let Some(parent) = oplog_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(oplog_path)?;
    serde_json::to_writer(&mut file, entry)
        .map_err(|e| CliError::Other(format!("Failed to serialize oplog entry: {e}")))?;
    writeln!(file)?;
    file.flush()?;
    Ok(())
}

pub fn read_journal(oplog_path: &Path) -> Result<Vec<JournalEntry>, CliError> {
    if !oplog_path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(oplog_path)?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let raw = line?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: JournalEntry = serde_json::from_str(trimmed).map_err(|e| {
            CliError::Other(format!(
                "Corrupt Operation Journal entry at {}:{}: {e}",
                oplog_path.display(),
                idx + 1
            ))
        })?;
        entries.push(entry);
    }

    let mut reverted_map: HashMap<String, String> = HashMap::new();
    for entry in &entries {
        if let Some(target) = &entry.reverts_tx_id {
            reverted_map.insert(target.clone(), entry.tx_id.clone());
        }
    }
    for entry in &mut entries {
        if let Some(by) = reverted_map.get(&entry.tx_id) {
            entry.reverted_by = Some(by.clone());
        }
    }

    Ok(entries)
}

pub fn run_history(
    db_path: &Path,
    custom_oplog: Option<&Path>,
    limit: Option<usize>,
) -> Result<Vec<JournalEntry>, CliError> {
    if !db_path.exists() {
        return Err(CliError::NotFound(format!(
            "Catalog '{}' does not exist",
            db_path.display()
        )));
    }
    let oplog_path = resolve_oplog_path(db_path, custom_oplog);
    let mut entries = read_journal(&oplog_path)?;
    entries.reverse();
    if let Some(max) = limit {
        entries.truncate(max);
    }
    Ok(entries)
}

fn ensure_item_exists(conn: &Connection, item_id: i64) -> Result<(), CliError> {
    let exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM Images WHERE id = ?1",
            [item_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if !exists {
        return Err(CliError::NotFound(format!(
            "Cannot undo: Item #{item_id} no longer exists in Catalog"
        )));
    }
    Ok(())
}

fn ensure_tag_exists(conn: &Connection, tag_id: i64) -> Result<(), CliError> {
    let exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM Tags WHERE id = ?1",
            [tag_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if !exists {
        return Err(CliError::NotFound(format!(
            "Cannot undo: Tag #{tag_id} no longer exists in Catalog"
        )));
    }
    Ok(())
}

pub(crate) fn apply_rating(
    conn: &Connection,
    item_id: i64,
    rating: Option<i64>,
) -> Result<(), CliError> {
    let info_exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageInformation WHERE imageid = ?1",
            [item_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if info_exists {
        conn.execute(
            "UPDATE ImageInformation SET rating = ?1 WHERE imageid = ?2",
            params![rating, item_id],
        )?;
    } else if rating.is_some() {
        conn.execute(
            "INSERT INTO ImageInformation (imageid, rating) VALUES (?1, ?2)",
            params![item_id, rating],
        )?;
    }
    Ok(())
}

pub(crate) fn apply_caption(
    conn: &Connection,
    item_id: i64,
    caption: Option<&str>,
) -> Result<(), CliError> {
    match caption {
        Some(text) => {
            conn.execute(
                "INSERT OR REPLACE INTO ImageComments (imageid, type, language, author, comment)
                 VALUES (?1, 1, 'x-default', '', ?2)",
                params![item_id, text],
            )?;
        }
        None => {
            conn.execute(
                "DELETE FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [item_id],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn apply_journal_op(conn: &Connection, op: &JournalOp) -> Result<(), CliError> {
    match op {
        JournalOp::SetRating { item_id, after, .. } => {
            ensure_item_exists(conn, *item_id)?;
            apply_rating(conn, *item_id, *after)?;
        }
        JournalOp::AddTag {
            item_id, tag_id, ..
        } => {
            ensure_item_exists(conn, *item_id)?;
            ensure_tag_exists(conn, *tag_id)?;
            conn.execute(
                "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
                params![item_id, tag_id],
            )?;
        }
        JournalOp::RemoveTag {
            item_id, tag_id, ..
        } => {
            ensure_item_exists(conn, *item_id)?;
            conn.execute(
                "DELETE FROM ImageTags WHERE imageid = ?1 AND tagid = ?2",
                params![item_id, tag_id],
            )?;
        }
        JournalOp::SetCaption { item_id, after, .. } => {
            ensure_item_exists(conn, *item_id)?;
            apply_caption(conn, *item_id, after.as_deref())?;
        }
        JournalOp::TagCreate {
            tag_id, pid, name, ..
        } => {
            let clash: Option<i64> = conn
                .query_row(
                    "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2 AND id != ?3",
                    params![pid, name, tag_id],
                    |r| r.get(0),
                )
                .optional()?;
            if clash.is_some() {
                return Err(CliError::AlreadyExists(format!(
                    "Cannot recreate tag '{name}' under parent #{pid}: conflicting tag already exists"
                )));
            }
            conn.execute(
                "INSERT INTO Tags (id, pid, name) VALUES (?1, ?2, ?3)",
                params![tag_id, pid, name],
            )?;
        }
        JournalOp::TagDelete { tag_id, .. } => {
            conn.execute("DELETE FROM Tags WHERE id = ?1", [tag_id])?;
        }
        JournalOp::TagRename {
            tag_id,
            pid,
            after_name,
            ..
        } => {
            ensure_tag_exists(conn, *tag_id)?;
            let clash: Option<i64> = conn
                .query_row(
                    "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2 AND id != ?3",
                    params![pid, after_name, tag_id],
                    |r| r.get(0),
                )
                .optional()?;
            if clash.is_some() {
                return Err(CliError::AlreadyExists(format!(
                    "Cannot rename tag #{tag_id} to '{after_name}': sibling already exists"
                )));
            }
            conn.execute(
                "UPDATE Tags SET name = ?1 WHERE id = ?2",
                params![after_name, tag_id],
            )?;
        }
        JournalOp::TagMove {
            tag_id,
            name,
            after_pid,
            ..
        } => {
            ensure_tag_exists(conn, *tag_id)?;
            if *after_pid != 0 {
                ensure_tag_exists(conn, *after_pid)?;
            }
            let clash: Option<i64> = conn
                .query_row(
                    "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2 AND id != ?3",
                    params![after_pid, name, tag_id],
                    |r| r.get(0),
                )
                .optional()?;
            if clash.is_some() {
                return Err(CliError::AlreadyExists(format!(
                    "Cannot move tag '{name}' under #{after_pid}: sibling already exists"
                )));
            }
            conn.execute(
                "UPDATE Tags SET pid = ?1 WHERE id = ?2",
                params![after_pid, tag_id],
            )?;
        }
        JournalOp::RelocateRoot { root_id, after, .. } => {
            let exists: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM AlbumRoots WHERE id = ?1",
                    [root_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)?;
            if !exists {
                return Err(CliError::NotFound(format!(
                    "Cannot undo: AlbumRoot #{root_id} no longer exists in Catalog"
                )));
            }
            conn.execute(
                "UPDATE AlbumRoots
                 SET identifier = ?1, specificPath = ?2, caseSensitivity = ?3, type = ?4
                 WHERE id = ?5",
                params![
                    after.identifier,
                    after.specific_path,
                    after.case_sensitivity,
                    after.root_type,
                    root_id
                ],
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_undo(
    db_path: &Path,
    custom_oplog: Option<&Path>,
    tx_id: Option<&str>,
    last: bool,
    dry_run: bool,
    backup: bool,
    force: bool,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    if tx_id.is_none() && !last {
        return Err(CliError::Usage(
            "Specify a transaction ID (`undo <TX_ID>`) or `--last`".to_string(),
        ));
    }

    let (mut conn, _) = open_for_write(db_path, force)?;
    let oplog_path = resolve_oplog_path(db_path, custom_oplog);
    let entries = read_journal(&oplog_path)?;

    let target = if let Some(id) = tx_id {
        entries
            .iter()
            .find(|e| e.tx_id == id)
            .ok_or_else(|| CliError::NotFound(format!("Transaction '{id}' not found in oplog")))?
    } else {
        entries
            .iter()
            .rev()
            .find(|e| e.reverted_by.is_none() && e.reverts_tx_id.is_none())
            .ok_or_else(|| {
                CliError::NotFound("No undoable transactions found in Operation Journal".to_string())
            })?
    };

    if let Some(reverted_by) = &target.reverted_by {
        return Err(CliError::Usage(format!(
            "Transaction '{}' was already undone by '{}'",
            target.tx_id, reverted_by
        )));
    }

    let inverse_ops: Vec<JournalOp> = target.ops.iter().rev().map(JournalOp::inverse).collect();
    let command = format!("undo {}", target.tx_id);

    if dry_run {
        return Ok(MutationReport {
            db_path: db_path.display().to_string(),
            oplog_path: oplog_path.display().to_string(),
            command,
            dry_run: true,
            committed: false,
            tx_id: None,
            backup_path: None,
            target_items: 0,
            changed_count: inverse_ops.len(),
            ops: inverse_ops,
        });
    }

    let backup_path = if backup {
        Some(
            create_pre_mutation_backup(db_path, stderr)?
                .display()
                .to_string(),
        )
    } else {
        None
    };

    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for op in &inverse_ops {
            apply_journal_op(&tx, op)?;
        }
        tx.commit()?;
    }

    let new_tx_id = generate_tx_id();
    let entry = JournalEntry {
        tx_id: new_tx_id.clone(),
        timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        command: command.clone(),
        reverted_by: None,
        reverts_tx_id: Some(target.tx_id.clone()),
        ops: inverse_ops.clone(),
    };
    append_entry(&oplog_path, &entry)?;

    Ok(MutationReport {
        db_path: db_path.display().to_string(),
        oplog_path: oplog_path.display().to_string(),
        command,
        dry_run: false,
        committed: true,
        tx_id: Some(new_tx_id),
        backup_path,
        target_items: 0,
        changed_count: inverse_ops.len(),
        ops: inverse_ops,
    })
}
