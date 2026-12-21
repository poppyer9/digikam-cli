use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::backup::create_pre_mutation_backup;
use crate::error::CliError;
use crate::schema::open_for_write;

static TX_COUNTER: AtomicU64 = AtomicU64::new(0);

const CROCKFORD_BASE32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, Clone, Default)]
pub struct MutationOptions<'a> {
    pub custom_oplog: Option<&'a Path>,
    pub dry_run: bool,
    pub backup: bool,
    pub force: bool,
}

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

fn encode_ulid_bytes(millis: u64, rand_bytes: [u8; 10]) -> String {
    let mut out = [b'0'; 26];
    let mut ts = millis;
    for i in (0..10).rev() {
        out[i] = CROCKFORD_BASE32[(ts & 0x1f) as usize];
        ts >>= 5;
    }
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
        let seq = (TX_COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff) as u16;
        let existing = u16::from_be_bytes([rand_bytes[8], rand_bytes[9]]);
        rand_bytes[8..].copy_from_slice(&(existing ^ seq).to_be_bytes());
    }

    encode_ulid_bytes(millis, rand_bytes)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelocateRootState {
    pub identifier: Option<String>,
    pub specific_path: Option<String>,
    pub case_sensitivity: Option<i64>,
    pub root_type: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarMove {
    pub src_path: String,
    pub dst_path: String,
}

fn format_item_path_op(
    verb: &str,
    item_id: i64,
    src_path: &str,
    dst_path: &str,
    sidecars: &[SidecarMove],
) -> String {
    if sidecars.is_empty() {
        format!("item #{item_id}  {verb}: {src_path} -> {dst_path}")
    } else {
        format!(
            "item #{item_id}  {verb}: {src_path} -> {dst_path} (+{} sidecar(s))",
            sidecars.len()
        )
    }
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
    MoveItem {
        item_id: i64,
        before_album_id: i64,
        before_album: String,
        after_album_id: Option<i64>,
        after_album: String,
        name: String,
        src_path: String,
        dst_path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sidecars: Vec<SidecarMove>,
    },
    RenameItem {
        item_id: i64,
        album_id: i64,
        album: String,
        before_name: String,
        after_name: String,
        src_path: String,
        dst_path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sidecars: Vec<SidecarMove>,
    },
    MoveAlbum {
        album_id: i64,
        album_root_id: i64,
        before_album: String,
        after_album: String,
        src_path: String,
        dst_path: String,
        #[serde(default)]
        descendant_count: usize,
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
            Self::MoveItem {
                item_id,
                before_album_id,
                before_album,
                after_album_id,
                after_album,
                name,
                src_path,
                dst_path,
                sidecars,
            } => Self::MoveItem {
                item_id: *item_id,
                before_album_id: after_album_id.unwrap_or(0),
                before_album: after_album.clone(),
                after_album_id: Some(*before_album_id),
                after_album: before_album.clone(),
                name: name.clone(),
                src_path: dst_path.clone(),
                dst_path: src_path.clone(),
                sidecars: sidecars
                    .iter()
                    .map(|s| SidecarMove {
                        src_path: s.dst_path.clone(),
                        dst_path: s.src_path.clone(),
                    })
                    .collect(),
            },
            Self::RenameItem {
                item_id,
                album_id,
                album,
                before_name,
                after_name,
                src_path,
                dst_path,
                sidecars,
            } => Self::RenameItem {
                item_id: *item_id,
                album_id: *album_id,
                album: album.clone(),
                before_name: after_name.clone(),
                after_name: before_name.clone(),
                src_path: dst_path.clone(),
                dst_path: src_path.clone(),
                sidecars: sidecars
                    .iter()
                    .map(|s| SidecarMove {
                        src_path: s.dst_path.clone(),
                        dst_path: s.src_path.clone(),
                    })
                    .collect(),
            },
            Self::MoveAlbum {
                album_id,
                album_root_id,
                before_album,
                after_album,
                src_path,
                dst_path,
                descendant_count,
            } => Self::MoveAlbum {
                album_id: *album_id,
                album_root_id: *album_root_id,
                before_album: after_album.clone(),
                after_album: before_album.clone(),
                src_path: dst_path.clone(),
                dst_path: src_path.clone(),
                descendant_count: *descendant_count,
            },
        }
    }

    pub fn format_human(&self) -> String {
        match self {
            Self::SetRating {
                item_id,
                before,
                after,
            } => {
                let b = before.map_or_else(|| "none".to_string(), |v| v.to_string());
                let a = after.map_or_else(|| "none".to_string(), |v| v.to_string());
                format!("item #{item_id}  rating: {b} -> {a}")
            }
            Self::AddTag {
                item_id, tag_path, ..
            } => format!("item #{item_id}  +tag {tag_path}"),
            Self::RemoveTag {
                item_id, tag_path, ..
            } => format!("item #{item_id}  -tag {tag_path}"),
            Self::SetCaption {
                item_id,
                before,
                after,
            } => {
                let b = before.as_deref().unwrap_or("<none>");
                let a = after.as_deref().unwrap_or("<none>");
                format!("item #{item_id}  caption: {b:?} -> {a:?}")
            }
            Self::TagCreate { path, .. } => format!("tag +create {path}"),
            Self::TagDelete { path, .. } => format!("tag -delete {path}"),
            Self::TagRename {
                tag_id,
                before_name,
                after_name,
                ..
            } => format!("tag #{tag_id}  rename: {before_name} -> {after_name}"),
            Self::TagMove {
                before_path,
                after_path,
                ..
            } => format!("tag move: {before_path} -> {after_path}"),
            Self::RelocateRoot {
                root_id,
                before,
                after,
            } => format!(
                "root #{root_id}  relocate: {} (path={}, type={}, case={}) -> {} (path={}, type={}, case={})",
                before.identifier.as_deref().unwrap_or("<none>"),
                before.specific_path.as_deref().unwrap_or("<none>"),
                before.root_type,
                before.case_sensitivity.map_or_else(|| "none".to_string(), |c| c.to_string()),
                after.identifier.as_deref().unwrap_or("<none>"),
                after.specific_path.as_deref().unwrap_or("<none>"),
                after.root_type,
                after.case_sensitivity.map_or_else(|| "none".to_string(), |c| c.to_string()),
            ),
            Self::MoveItem {
                item_id,
                src_path,
                dst_path,
                sidecars,
                ..
            } => format_item_path_op("move", *item_id, src_path, dst_path, sidecars),
            Self::RenameItem {
                item_id,
                src_path,
                dst_path,
                sidecars,
                ..
            } => format_item_path_op("rename", *item_id, src_path, dst_path, sidecars),
            Self::MoveAlbum {
                album_id,
                src_path,
                dst_path,
                descendant_count,
                ..
            } => {
                if *descendant_count == 0 {
                    format!("album #{album_id}  move: {src_path} -> {dst_path}")
                } else {
                    format!(
                        "album #{album_id}  move: {src_path} -> {dst_path} (+{descendant_count} sub-album(s))"
                    )
                }
            }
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_albums: Vec<String>,
    pub ops: Vec<JournalOp>,
}

fn open_oplog_append(oplog_path: &Path) -> Result<fs::File, CliError> {
    if let Some(parent) = oplog_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(OpenOptions::new()
        .create(true)
        .append(true)
        .open(oplog_path)?)
}

fn write_journal_entry(file: &mut fs::File, entry: &JournalEntry) -> Result<(), CliError> {
    serde_json::to_writer(&mut *file, entry).map_err(|e| {
        CliError::Other(format!("Failed to serialize Operation Journal entry: {e}"))
    })?;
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

    let mut index_by_tx: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        index_by_tx.insert(entry.tx_id.clone(), idx);
    }

    for i in 0..entries.len() {
        let Some(target_tx) = entries[i].reverts_tx_id.clone() else {
            continue;
        };
        let undo_tx = entries[i].tx_id.clone();
        if let Some(&target_idx) = index_by_tx.get(&target_tx) {
            entries[target_idx].reverted_by = Some(undo_tx);
            // If `target_tx` was itself an undo entry, reinstate the original tx it reverted.
            if let Some(reinstated_tx) = entries[target_idx].reverts_tx_id.clone() {
                if let Some(&orig_idx) = index_by_tx.get(&reinstated_tx) {
                    entries[orig_idx].reverted_by = None;
                }
            }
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

pub(crate) fn ensure_no_tag_cycle(
    conn: &Connection,
    tag_id: i64,
    after_pid: i64,
) -> Result<(), CliError> {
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
    Ok(())
}

pub(crate) fn ensure_no_sibling_tag_clash(
    conn: &Connection,
    pid: i64,
    name: &str,
    exclude_tag_id: Option<i64>,
    context: &str,
) -> Result<(), CliError> {
    let clash: Option<i64> = match exclude_tag_id {
        Some(ex) => conn
            .query_row(
                "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2 AND id != ?3",
                params![pid, name, ex],
                |r| r.get(0),
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT id FROM Tags WHERE COALESCE(pid, 0) = ?1 AND name = ?2",
                params![pid, name],
                |r| r.get(0),
            )
            .optional()?,
    };
    if clash.is_some() {
        return Err(CliError::AlreadyExists(context.to_string()));
    }
    Ok(())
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
        .query_row("SELECT COUNT(*) FROM Tags WHERE id = ?1", [tag_id], |r| {
            r.get::<_, i64>(0)
        })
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
                "INSERT INTO ImageComments (imageid, type, language, author, comment)
                 VALUES (?1, 1, 'x-default', '', ?2)
                 ON CONFLICT(imageid, type, language, author)
                 DO UPDATE SET comment = excluded.comment",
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
            if *pid != 0 {
                ensure_tag_exists(conn, *pid)?;
            }
            ensure_no_sibling_tag_clash(
                conn,
                *pid,
                name,
                Some(*tag_id),
                &format!("Cannot recreate tag '{name}' under parent #{pid}: conflicting tag already exists"),
            )?;
            conn.execute(
                "INSERT INTO Tags (id, pid, name) VALUES (?1, ?2, ?3)",
                params![tag_id, pid, name],
            )?;
        }
        JournalOp::TagDelete { tag_id, path, .. } => {
            let child_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM Tags WHERE COALESCE(pid, 0) = ?1",
                [tag_id],
                |r| r.get(0),
            )?;
            let item_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM ImageTags WHERE tagid = ?1",
                [tag_id],
                |r| r.get(0),
            )?;
            if child_count > 0 || item_count > 0 {
                return Err(CliError::Usage(format!(
                    "Cannot undo creation of Tag '{path}' (#{tag_id}): it still has {child_count} child tag(s) and {item_count} tagged item(s); undo dependent transactions first"
                )));
            }
            conn.execute("DELETE FROM Tags WHERE id = ?1", [tag_id])?;
        }
        JournalOp::TagRename {
            tag_id,
            pid,
            after_name,
            ..
        } => {
            ensure_tag_exists(conn, *tag_id)?;
            ensure_no_sibling_tag_clash(
                conn,
                *pid,
                after_name,
                Some(*tag_id),
                &format!("Cannot rename tag #{tag_id} to '{after_name}': sibling already exists"),
            )?;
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
            ensure_no_tag_cycle(conn, *tag_id, *after_pid)?;
            ensure_no_sibling_tag_clash(
                conn,
                *after_pid,
                name,
                Some(*tag_id),
                &format!("Cannot move tag '{name}' under #{after_pid}: sibling already exists"),
            )?;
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
                    "Cannot undo: Collection Root #{root_id} no longer exists in Catalog"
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
        JournalOp::MoveItem { .. } | JournalOp::RenameItem { .. } | JournalOp::MoveAlbum { .. } => {
            return Err(CliError::Other(
                "Filesystem JournalOp must be executed via fs_ops transactional batch".to_string(),
            ));
        }
    }
    Ok(())
}

fn collect_created_albums(
    planned_ops: &[JournalOp],
    disk_plan: &crate::fs_ops::DiskPlan,
) -> Vec<String> {
    let mut created: Vec<String> = disk_plan
        .dirs_to_create
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    for op in planned_ops {
        if let JournalOp::MoveItem {
            after_album_id: None,
            dst_path,
            ..
        } = op
        {
            if let Some(parent) = Path::new(dst_path).parent() {
                created.push(parent.display().to_string());
            }
        }
    }
    created.sort();
    created.dedup();
    created
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_and_journal_with_fs<P, E>(
    db_path: &Path,
    opts: &MutationOptions<'_>,
    command: String,
    target_items: usize,
    reverts_tx_id: Option<String>,
    plan_ops: P,
    apply_in_tx: E,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError>
where
    P: FnOnce(&Connection) -> Result<(Vec<JournalOp>, crate::fs_ops::DiskPlan), CliError>,
    E: FnOnce(&Transaction<'_>, &[JournalOp]) -> Result<Vec<JournalOp>, CliError>,
{
    commit_and_journal_with_fs_inner(
        db_path,
        opts,
        command,
        target_items,
        reverts_tx_id,
        plan_ops,
        apply_in_tx,
        open_oplog_append,
        stderr,
    )
}

#[allow(clippy::too_many_arguments)]
fn commit_and_journal_with_fs_inner<P, E, O>(
    db_path: &Path,
    opts: &MutationOptions<'_>,
    command: String,
    target_items: usize,
    reverts_tx_id: Option<String>,
    plan_ops: P,
    apply_in_tx: E,
    open_oplog: O,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError>
where
    P: FnOnce(&Connection) -> Result<(Vec<JournalOp>, crate::fs_ops::DiskPlan), CliError>,
    E: FnOnce(&Transaction<'_>, &[JournalOp]) -> Result<Vec<JournalOp>, CliError>,
    O: FnOnce(&Path) -> Result<fs::File, CliError>,
{
    let (mut conn, _) = open_for_write(db_path, opts.force)?;
    let oplog_path = resolve_oplog_path(db_path, opts.custom_oplog);

    if opts.dry_run {
        let (planned_ops, disk_plan) = plan_ops(&conn)?;
        let created_albums = collect_created_albums(&planned_ops, &disk_plan);
        return Ok(MutationReport {
            db_path: db_path.display().to_string(),
            oplog_path: oplog_path.display().to_string(),
            command,
            dry_run: true,
            committed: false,
            tx_id: None,
            backup_path: None,
            target_items,
            changed_count: planned_ops.len(),
            created_albums,
            ops: planned_ops,
        });
    }

    // Reject read-only Catalogs explicitly: in WAL mode, SQLite lets `BEGIN IMMEDIATE`
    // succeed when `-shm` is writable and defers `SQLITE_READONLY` until the first write.
    if conn.is_readonly(rusqlite::MAIN_DB)? {
        return Err(CliError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_READONLY),
            Some("attempt to write a readonly database".to_string()),
        )));
    }

    // Acquire the SQLite write lock before planning or touching disk so lock contention
    // and read-only Catalogs fail fast with zero disk churn and no TOCTOU window.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (planned_ops, disk_plan) = plan_ops(&tx)?;
    let created_albums = collect_created_albums(&planned_ops, &disk_plan);

    if planned_ops.is_empty() {
        return Ok(MutationReport {
            db_path: db_path.display().to_string(),
            oplog_path: oplog_path.display().to_string(),
            command,
            dry_run: false,
            committed: false,
            tx_id: None,
            backup_path: None,
            target_items,
            changed_count: 0,
            created_albums,
            ops: planned_ops,
        });
    }

    let backup_path = if opts.backup {
        Some(
            create_pre_mutation_backup(db_path, stderr)?
                .display()
                .to_string(),
        )
    } else {
        None
    };

    // Open/verify journal file handle before touching disk or committing SQLite.
    let mut oplog_file = open_oplog(&oplog_path)?;

    let mut disk_guard = crate::fs_ops::execute_disk_plan(&disk_plan)?;

    let tx_result = match apply_in_tx(&tx, &planned_ops) {
        Ok(ops) => tx.commit().map(|()| ops).map_err(CliError::from),
        Err(err) => {
            drop(tx);
            Err(err)
        }
    };
    let committed_ops = match tx_result {
        Ok(ops) => ops,
        Err(db_err) => {
            if let Err(rb_err) = disk_guard.rollback() {
                return Err(CliError::Other(format!(
                    "{db_err} (rollback warning: {rb_err})"
                )));
            }
            return Err(db_err);
        }
    };
    disk_guard.disarm();

    if committed_ops.is_empty() {
        return Ok(MutationReport {
            db_path: db_path.display().to_string(),
            oplog_path: oplog_path.display().to_string(),
            command,
            dry_run: false,
            committed: false,
            tx_id: None,
            backup_path,
            target_items,
            changed_count: 0,
            created_albums: Vec::new(),
            ops: committed_ops,
        });
    }

    let tx_id = generate_tx_id();
    let entry = JournalEntry {
        tx_id: tx_id.clone(),
        timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        command: command.clone(),
        reverted_by: None,
        reverts_tx_id,
        ops: committed_ops.clone(),
    };
    if let Err(err) = write_journal_entry(&mut oplog_file, &entry) {
        return Err(CliError::Other(format!(
            "WARNING: disk and Catalog changes were ALREADY COMMITTED (tx_id={tx_id}), \
             but appending to Operation Journal '{}' failed: {err}",
            oplog_path.display()
        )));
    }

    Ok(MutationReport {
        db_path: db_path.display().to_string(),
        oplog_path: oplog_path.display().to_string(),
        command,
        dry_run: false,
        committed: true,
        tx_id: Some(tx_id),
        backup_path,
        target_items,
        changed_count: committed_ops.len(),
        created_albums,
        ops: committed_ops,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_and_journal<P, E>(
    db_path: &Path,
    opts: &MutationOptions<'_>,
    command: String,
    target_items: usize,
    reverts_tx_id: Option<String>,
    plan_ops: P,
    apply_in_tx: E,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError>
where
    P: FnOnce(&Connection) -> Result<Vec<JournalOp>, CliError>,
    E: FnOnce(&Transaction<'_>) -> Result<Vec<JournalOp>, CliError>,
{
    commit_and_journal_with_fs(
        db_path,
        opts,
        command,
        target_items,
        reverts_tx_id,
        |conn| Ok((plan_ops(conn)?, crate::fs_ops::DiskPlan::default())),
        |tx, _| apply_in_tx(tx),
        stderr,
    )
}

pub fn run_undo(
    db_path: &Path,
    tx_id: Option<&str>,
    last: bool,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    if tx_id.is_none() && !last {
        return Err(CliError::Usage(
            "Specify a transaction ID (`undo <TX_ID>`) or `--last`".to_string(),
        ));
    }

    let oplog_path = resolve_oplog_path(db_path, opts.custom_oplog);
    let entries = read_journal(&oplog_path)?;

    let target = if let Some(id) = tx_id {
        entries.iter().find(|e| e.tx_id == id).ok_or_else(|| {
            CliError::NotFound(format!("Transaction '{id}' not found in Operation Journal"))
        })?
    } else {
        entries
            .iter()
            .rev()
            .find(|e| e.reverted_by.is_none() && e.reverts_tx_id.is_none())
            .ok_or_else(|| {
                CliError::NotFound(
                    "No undoable transactions found in Operation Journal".to_string(),
                )
            })?
    };

    if let Some(reverted_by) = &target.reverted_by {
        return Err(CliError::Usage(format!(
            "Transaction '{}' was already undone by '{}'",
            target.tx_id, reverted_by
        )));
    }

    let inverse_ops: Vec<JournalOp> = target.ops.iter().rev().map(JournalOp::inverse).collect();
    let has_fs_ops = inverse_ops.iter().any(|op| {
        matches!(
            op,
            JournalOp::MoveItem { .. } | JournalOp::RenameItem { .. } | JournalOp::MoveAlbum { .. }
        )
    });
    let preview_ops = inverse_ops.clone();
    let command = format!("undo {}", target.tx_id);
    let target_tx_id = target.tx_id.clone();

    commit_and_journal_with_fs(
        db_path,
        opts,
        command,
        0,
        Some(target_tx_id),
        |conn| {
            let disk_plan = if has_fs_ops {
                crate::fs_ops::plan_undo_fs_ops(conn, &preview_ops)?
            } else {
                crate::fs_ops::DiskPlan::default()
            };
            Ok((preview_ops, disk_plan))
        },
        |tx, ops| {
            if has_fs_ops {
                crate::fs_ops::apply_fs_journal_ops_in_tx(tx, ops)
            } else {
                for op in ops {
                    apply_journal_op(tx, op)?;
                }
                Ok(ops.to_vec())
            }
        },
        stderr,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{mutate_tag_create, mutate_tag_move};
    use crate::schema::init_catalog;

    #[test]
    fn out_of_order_tag_move_undo_rejects_descendant_cycle_with_usage_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        mutate_tag_create(&db, "Parent/Child", &opts, &mut sink).unwrap();
        let tx1 = mutate_tag_move(&db, "Parent/Child", "/", &opts, &mut sink)
            .unwrap()
            .tx_id
            .unwrap();
        mutate_tag_move(&db, "Parent", "Child", &opts, &mut sink).unwrap();

        let err = run_undo(&db, Some(&tx1), false, &opts, &mut sink).unwrap_err();
        assert!(
            matches!(err, CliError::Usage(_)),
            "expected CliError::Usage on cycle, got {err:?}"
        );
    }

    #[test]
    fn encode_ulid_bytes_matches_known_ulid_vectors() {
        assert_eq!(
            encode_ulid_bytes(0, [0u8; 10]),
            "00000000000000000000000000"
        );
        assert_eq!(
            encode_ulid_bytes(
                0x0195_0000_0001,
                [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23]
            ),
            "01JM00000104HMASW9NF6YY093"
        );
    }

    #[test]
    fn generate_tx_id_has_valid_crockford_timestamp_and_unique_random_suffix() {
        use std::collections::HashSet;

        let before_ms = Utc::now().timestamp_millis().max(0) as u64;
        let ids: Vec<String> = (0..200).map(|_| generate_tx_id()).collect();
        let after_ms = Utc::now().timestamp_millis().max(0) as u64;

        let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(unique.len(), 200, "generated tx IDs must be unique");

        let mut suffixes = HashSet::new();
        for id in &ids {
            assert_eq!(id.len(), 26, "tx_id must be 26 chars: {id}");
            let mut decoded_ts = 0u64;
            for (idx, b) in id.bytes().enumerate() {
                let val = CROCKFORD_BASE32
                    .iter()
                    .position(|&c| c == b)
                    .unwrap_or_else(|| panic!("invalid Crockford byte {b:?} in {id}"));
                if idx < 10 {
                    decoded_ts = (decoded_ts << 5) | (val as u64);
                }
            }
            assert!(
                before_ms <= decoded_ts && decoded_ts <= after_ms,
                "decoded timestamp {decoded_ts} outside [{before_ms}, {after_ms}] for {id}"
            );
            suffixes.insert(&id[10..]);
        }
        assert!(
            suffixes.len() > 100,
            "random suffix lacks entropy: only {} unique",
            suffixes.len()
        );
    }

    fn setup_item_catalog() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, i64) {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();

        let src_dir = tmp.path().join("src_album");
        let dst_dir = tmp.path().join("dst_album");
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("shot.png");
        fs::write(&src_file, b"imgdata").unwrap();

        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
             VALUES ('R', 0, 1, 'volumeid:?path=/tmp', '/', 2)",
            [],
        )
        .unwrap();
        let root_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO Albums (albumRoot, relativePath) VALUES (?1, '/src_album')",
            [root_id],
        )
        .unwrap();
        let album_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
             VALUES (?1, 'shot.png', 1, 1, 7, 'abc')",
            [album_id],
        )
        .unwrap();
        let item_id = conn.last_insert_rowid();
        (tmp, db, src_file, dst_dir, item_id)
    }

    #[test]
    fn post_disk_apply_failure_rolls_back_disk_and_preserves_db_and_oplog() {
        let (_tmp, db, src_file, dst_dir, item_id) = setup_item_catalog();
        let dst_file = dst_dir.join("shot.png");
        let oplog_path = default_oplog_path(&db);
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let sample_op = JournalOp::SetRating {
            item_id,
            before: None,
            after: Some(5),
        };
        let err = commit_and_journal_with_fs_inner(
            &db,
            &opts,
            "test post-disk failure".to_string(),
            1,
            None,
            |_conn| {
                Ok((
                    vec![sample_op],
                    crate::fs_ops::DiskPlan {
                        dirs_to_create: vec![dst_dir.clone()],
                        renames: vec![crate::fs_ops::DiskRenameStep {
                            src: src_file.clone(),
                            dst: dst_file.clone(),
                        }],
                    },
                ))
            },
            |tx, _ops| {
                // Confirm disk move already happened before DB phase failed.
                assert!(dst_file.is_file());
                tx.execute(
                    "UPDATE ImageInformation SET rating = 5 WHERE imageid = ?1",
                    [item_id],
                )?;
                Err(CliError::Other(
                    "simulated post-disk DB failure".to_string(),
                ))
            },
            open_oplog_append,
            &mut sink,
        )
        .unwrap_err();

        assert!(
            matches!(err, CliError::Other(ref m) if m == "simulated post-disk DB failure"),
            "original DB error must be preserved cleanly when rollback succeeds: {err:?}"
        );
        assert!(src_file.is_file(), "source file must be restored on disk");
        assert!(!dst_file.exists());
        assert!(!dst_dir.exists(), "created destination dir must be removed");
        assert_eq!(fs::read_to_string(&oplog_path).unwrap(), "");

        let conn = Connection::open(&db).unwrap();
        let rating: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [item_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_ne!(rating, Some(5), "SQLite transaction must roll back");
    }

    #[cfg(unix)]
    #[test]
    fn post_disk_apply_failure_surfaces_rollback_warning_when_disk_restore_fails() {
        use std::os::unix::fs::PermissionsExt;

        let (_tmp, db, src_file, dst_dir, item_id) = setup_item_catalog();
        let dst_file = dst_dir.join("shot.png");
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let sample_op = JournalOp::SetRating {
            item_id,
            before: None,
            after: Some(5),
        };
        let err = commit_and_journal_with_fs_inner(
            &db,
            &opts,
            "test rollback warning".to_string(),
            1,
            None,
            |_conn| {
                Ok((
                    vec![sample_op],
                    crate::fs_ops::DiskPlan {
                        dirs_to_create: vec![dst_dir.clone()],
                        renames: vec![crate::fs_ops::DiskRenameStep {
                            src: src_file.clone(),
                            dst: dst_file.clone(),
                        }],
                    },
                ))
            },
            |_tx, _ops| {
                // Make dst_dir read-only so rollback rename(dst -> src) fails with EACCES.
                fs::set_permissions(&dst_dir, PermissionsExt::from_mode(0o555)).unwrap();
                Err(CliError::Other("DB commit aborted".to_string()))
            },
            open_oplog_append,
            &mut sink,
        )
        .unwrap_err();

        // Restore permissions immediately so TempDir cleans up cleanly.
        fs::set_permissions(&dst_dir, PermissionsExt::from_mode(0o755)).unwrap();

        let msg = err.to_string();
        assert!(
            msg.contains("DB commit aborted"),
            "missing original DB error: {msg}"
        );
        assert!(
            msg.contains("rollback warning:"),
            "missing rollback warning: {msg}"
        );
        assert!(
            msg.contains("failed to restore"),
            "missing restore failure detail: {msg}"
        );
    }

    #[test]
    fn post_commit_oplog_append_failure_reports_committed_tx_id() {
        let (_tmp, db, src_file, dst_dir, item_id) = setup_item_catalog();
        let dst_file = dst_dir.join("shot.png");
        let oplog_path = default_oplog_path(&db);
        fs::write(&oplog_path, "").unwrap();
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let sample_op = JournalOp::SetRating {
            item_id,
            before: None,
            after: Some(4),
        };
        let err = commit_and_journal_with_fs_inner(
            &db,
            &opts,
            "test post-commit oplog failure".to_string(),
            1,
            None,
            |_conn| {
                Ok((
                    vec![sample_op],
                    crate::fs_ops::DiskPlan {
                        dirs_to_create: vec![dst_dir.clone()],
                        renames: vec![crate::fs_ops::DiskRenameStep {
                            src: src_file.clone(),
                            dst: dst_file.clone(),
                        }],
                    },
                ))
            },
            |tx, ops| {
                tx.execute(
                    "INSERT INTO ImageInformation (imageid, rating) VALUES (?1, 4)
                     ON CONFLICT(imageid) DO UPDATE SET rating = 4",
                    [item_id],
                )?;
                Ok(ops.to_vec())
            },
            // Open oplog read-only so write_journal_entry fails with real OS write error after commit.
            |p| Ok(fs::File::open(p)?),
            &mut sink,
        )
        .unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("ALREADY COMMITTED"),
            "error must unmistakably state changes committed: {msg}"
        );
        assert!(
            msg.contains("tx_id="),
            "error must include generated tx_id: {msg}"
        );
        assert!(
            msg.contains("Operation Journal"),
            "error must specify Operation Journal append failure: {msg}"
        );

        // Verify disk and Catalog changes really remained committed (no spurious rollback).
        assert!(dst_file.is_file());
        assert!(!src_file.exists());
        let conn = Connection::open(&db).unwrap();
        let rating: i64 = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [item_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rating, 4);
    }
}
