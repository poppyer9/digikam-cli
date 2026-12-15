use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::error::CliError;
use crate::oplog::{
    commit_and_journal_with_fs, JournalOp, MutationOptions, MutationReport, SidecarMove,
};
use crate::schema::resolve_album_root_path;

#[derive(Debug, Clone, Deserialize)]
struct MoveManifestEntry {
    id: i64,
    album: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RenameManifestEntry {
    id: i64,
    name: String,
}

#[derive(Debug, Clone)]
struct ItemLocation {
    album_id: i64,
    album_root_id: i64,
    album_rel: String,
    name: String,
    root_path: PathBuf,
    src_path: PathBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct DiskRenameStep {
    pub src: PathBuf,
    pub dst: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DiskPlan {
    pub dirs_to_create: Vec<PathBuf>,
    pub renames: Vec<DiskRenameStep>,
}

impl DiskPlan {
    pub fn is_empty(&self) -> bool {
        self.dirs_to_create.is_empty() && self.renames.is_empty()
    }
}

pub(crate) struct DiskRollbackGuard {
    completed_renames: Vec<(PathBuf, PathBuf)>,
    created_dirs: Vec<PathBuf>,
    armed: bool,
}

impl DiskRollbackGuard {
    fn new() -> Self {
        Self {
            completed_renames: Vec::new(),
            created_dirs: Vec::new(),
            armed: true,
        }
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }

    fn rollback_inner(&mut self) -> Result<(), String> {
        if !self.armed {
            return Ok(());
        }
        self.armed = false;
        let mut errors = Vec::new();
        for (from, to) in self.completed_renames.drain(..).rev() {
            if let Err(err) = fs::rename(&to, &from) {
                errors.push(format!(
                    "failed to restore '{}' -> '{}': {err}",
                    to.display(),
                    from.display()
                ));
            }
        }
        for dir in self.created_dirs.drain(..).rev() {
            let _ = fs::remove_dir(&dir);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl Drop for DiskRollbackGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.rollback_inner();
        }
    }
}

fn create_dir_all_tracked(
    dir: &Path,
    created_dirs: &mut Vec<PathBuf>,
) -> Result<(), CliError> {
    if dir.exists() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.exists() {
            break;
        }
        missing.push(p.to_path_buf());
        cur = p.parent();
    }
    for p in missing.into_iter().rev() {
        fs::create_dir(&p)?;
        created_dirs.push(p);
    }
    Ok(())
}

pub(crate) fn execute_disk_plan(plan: &DiskPlan) -> Result<DiskRollbackGuard, CliError> {
    let mut guard = DiskRollbackGuard::new();
    if plan.is_empty() {
        guard.disarm();
        return Ok(guard);
    }

    for dir in &plan.dirs_to_create {
        if let Err(err) = create_dir_all_tracked(dir, &mut guard.created_dirs) {
            let rb_note = match guard.rollback_inner() {
                Ok(()) => String::new(),
                Err(rb_err) => format!(" (rollback warning: {rb_err})"),
            };
            return Err(CliError::Other(format!(
                "Failed to create directory '{}': {err}{rb_note}",
                dir.display()
            )));
        }
    }

    for step in &plan.renames {
        if let Err(err) = fs::rename(&step.src, &step.dst) {
            let rb_note = match guard.rollback_inner() {
                Ok(()) => String::new(),
                Err(rb_err) => format!(" (rollback warning: {rb_err})"),
            };
            return Err(CliError::Other(format!(
                "Failed to move '{}' -> '{}': {err}{rb_note}",
                step.src.display(),
                step.dst.display()
            )));
        }
        guard
            .completed_renames
            .push((step.src.clone(), step.dst.clone()));
    }

    Ok(guard)
}

pub fn normalize_album_rel(raw: &str) -> Result<String, CliError> {
    if raw.contains('\\') || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(CliError::Usage(format!(
            "Invalid album path '{raw}': contains disallowed characters"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage("Album path cannot be empty".to_string()));
    }
    if trimmed == "/" {
        return Ok("/".to_string());
    }
    let inner = trimmed.trim_matches('/');
    if inner.is_empty() {
        return Ok("/".to_string());
    }
    let mut parts = Vec::new();
    for seg in inner.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(CliError::Usage(format!(
                "Invalid album path '{raw}': path traversal or empty segment"
            )));
        }
        parts.push(seg);
    }
    Ok(format!("/{}", parts.join("/")))
}

pub fn validate_item_filename(raw: &str) -> Result<String, CliError> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.chars().any(char::is_control)
    {
        return Err(CliError::Usage(format!(
            "Invalid filename '{raw}': must be a single non-empty filename without '/', '\\', or traversal segments"
        )));
    }
    Ok(raw.to_string())
}

fn join_album_dir(root_path: &Path, relative_path: &str) -> PathBuf {
    let trimmed = relative_path.trim_start_matches('/');
    if trimmed.is_empty() {
        root_path.to_path_buf()
    } else {
        root_path.join(trimmed)
    }
}

type ItemLocationRow = (
    Option<i64>,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn resolve_item_location(conn: &Connection, item_id: i64) -> Result<ItemLocation, CliError> {
    let row: Option<ItemLocationRow> = conn
        .query_row(
            "SELECT i.album, i.name, a.albumRoot, a.relativePath, ar.identifier, ar.specificPath
             FROM Images i
             LEFT JOIN Albums a ON a.id = i.album
             LEFT JOIN AlbumRoots ar ON ar.id = a.albumRoot
             WHERE i.id = ?1",
            [item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;

    let Some((album_id_opt, name, root_id_opt, rel_opt, ident_opt, spec_opt)) = row else {
        return Err(CliError::NotFound(format!(
            "Item #{item_id} not found in Catalog"
        )));
    };
    let (Some(album_id), Some(album_root_id), Some(album_rel)) =
        (album_id_opt, root_id_opt, rel_opt)
    else {
        return Err(CliError::NotFound(format!(
            "Item #{item_id} has no Album (cannot locate on disk)"
        )));
    };
    let root_str = resolve_album_root_path(ident_opt.as_deref(), spec_opt.as_deref())
        .ok_or_else(|| {
            CliError::NotFound(format!(
                "Cannot resolve Collection Root #{album_root_id} path on disk"
            ))
        })?;
    let root_path = PathBuf::from(root_str);
    let src_path = join_album_dir(&root_path, &album_rel).join(&name);

    Ok(ItemLocation {
        album_id,
        album_root_id,
        album_rel,
        name,
        root_path,
        src_path,
    })
}

fn ensure_dir_writable_or_creatable(dir: &Path, create_album: bool) -> Result<(), CliError> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(CliError::AlreadyExists(format!(
                "Destination '{}' exists on disk and is not a directory",
                dir.display()
            )));
        }
        if fs::metadata(dir)?.permissions().readonly() {
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("Destination directory '{}' is read-only", dir.display()),
            )));
        }
        return Ok(());
    }

    if !create_album {
        return Err(CliError::NotFound(format!(
            "Destination directory '{}' does not exist on disk (pass --create-album to create it)",
            dir.display()
        )));
    }

    let mut cur = dir.parent();
    while let Some(p) = cur {
        if p.exists() {
            if !p.is_dir() {
                return Err(CliError::AlreadyExists(format!(
                    "Ancestor '{}' exists on disk and is not a directory",
                    p.display()
                )));
            }
            if fs::metadata(p)?.permissions().readonly() {
                return Err(CliError::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("Parent directory '{}' is read-only", p.display()),
                )));
            }
            return Ok(());
        }
        cur = p.parent();
    }

    Err(CliError::NotFound(format!(
        "No existing ancestor directory found for '{}'",
        dir.display()
    )))
}

struct PlannedFsItem {
    item_id: i64,
    album_root_id: i64,
    before_album_id: i64,
    before_album_rel: String,
    after_album_id: Option<i64>,
    after_album_rel: String,
    before_name: String,
    after_name: String,
    src_path: PathBuf,
    dst_path: PathBuf,
    sidecars: Vec<SidecarMove>,
}

fn discover_paired_sidecars(
    src_media: &Path,
    dst_media: &Path,
) -> Result<Vec<SidecarMove>, CliError> {
    let mut sidecars = Vec::new();

    let mut src_dot_os = src_media.as_os_str().to_os_string();
    src_dot_os.push(".xmp");
    let src_dot = PathBuf::from(src_dot_os);

    let mut dst_dot_os = dst_media.as_os_str().to_os_string();
    dst_dot_os.push(".xmp");
    let dst_dot = PathBuf::from(dst_dot_os);

    if fs::symlink_metadata(&src_dot).is_ok() {
        if dst_dot == *dst_media {
            return Err(CliError::Usage(format!(
                "Target path '{}' conflicts with paired sidecar '{}'",
                dst_media.display(),
                dst_dot.display()
            )));
        }
        sidecars.push(SidecarMove {
            src_path: src_dot.display().to_string(),
            dst_path: dst_dot.display().to_string(),
        });
    }

    let src_base = src_media.with_extension("xmp");
    if src_base != *src_media && src_base != src_dot && fs::symlink_metadata(&src_base).is_ok() {
        let dst_base = dst_media.with_extension("xmp");
        if dst_base == *dst_media || dst_base == dst_dot {
            return Err(CliError::Usage(format!(
                "Target path '{}' conflicts with paired sidecar '{}'",
                dst_media.display(),
                dst_base.display()
            )));
        }
        sidecars.push(SidecarMove {
            src_path: src_base.display().to_string(),
            dst_path: dst_base.display().to_string(),
        });
    }

    Ok(sidecars)
}

fn validate_and_build_disk_plan(
    conn: &Connection,
    items: &[PlannedFsItem],
    create_album: bool,
) -> Result<DiskPlan, CliError> {
    let mut dirs_to_create = Vec::new();
    let mut seen_dirs_to_create = HashSet::new();

    for item in items {
        if fs::symlink_metadata(&item.src_path).is_err() {
            return Err(CliError::NotFound(format!(
                "Source file '{}' for Item #{} does not exist on disk",
                item.src_path.display(),
                item.item_id
            )));
        }
        for sc in &item.sidecars {
            let sc_src = Path::new(&sc.src_path);
            if fs::symlink_metadata(sc_src).is_err() {
                return Err(CliError::NotFound(format!(
                    "Paired sidecar '{}' for Item #{} does not exist on disk",
                    sc_src.display(),
                    item.item_id
                )));
            }
        }
        let dst_dir = item.dst_path.parent().unwrap_or_else(|| Path::new("."));
        ensure_dir_writable_or_creatable(dst_dir, create_album)?;
        if !dst_dir.exists() && seen_dirs_to_create.insert(dst_dir.to_path_buf()) {
            dirs_to_create.push(dst_dir.to_path_buf());
        }
    }

    // Track vacated sources and check destination uniqueness/collisions.
    let mut vacated_paths: HashSet<PathBuf> =
        items.iter().map(|i| i.src_path.clone()).collect();
    for item in items {
        for sc in &item.sidecars {
            vacated_paths.insert(PathBuf::from(&sc.src_path));
        }
    }
    let vacated_db_keys: HashSet<(i64, String)> = items
        .iter()
        .map(|i| (i.before_album_id, i.before_name.clone()))
        .collect();

    let mut target_media_paths: HashSet<PathBuf> = HashSet::new();
    let mut target_db_keys: HashSet<(i64, String, String)> = HashSet::new();
    let mut sidecar_src_to_dst: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut sidecar_dst_to_src: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut unique_sidecar_steps: Vec<DiskRenameStep> = Vec::new();

    for item in items {
        if !target_media_paths.insert(item.dst_path.clone()) {
            return Err(CliError::AlreadyExists(format!(
                "Batch collision: multiple items target '{}'",
                item.dst_path.display()
            )));
        }
        if !target_db_keys.insert((
            item.album_root_id,
            item.after_album_rel.clone(),
            item.after_name.clone(),
        )) {
            return Err(CliError::AlreadyExists(format!(
                "Batch collision: multiple items target '{}/{}'",
                item.after_album_rel.trim_end_matches('/'),
                item.after_name
            )));
        }

        if fs::symlink_metadata(&item.dst_path).is_ok() && !vacated_paths.contains(&item.dst_path) {
            return Err(CliError::AlreadyExists(format!(
                "Destination file '{}' already exists on disk",
                item.dst_path.display()
            )));
        }

        if let Some(dst_album_id) = item.after_album_id {
            let existing_id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM Images WHERE album = ?1 AND name = ?2",
                    params![dst_album_id, item.after_name],
                    |r| r.get(0),
                )
                .optional()?;
            if existing_id.is_some()
                && !vacated_db_keys.contains(&(dst_album_id, item.after_name.clone()))
            {
                return Err(CliError::AlreadyExists(format!(
                    "Destination item '{}/{}' already exists in Catalog",
                    item.after_album_rel.trim_end_matches('/'),
                    item.after_name
                )));
            }
        }

        for sc in &item.sidecars {
            let sc_src = PathBuf::from(&sc.src_path);
            let sc_dst = PathBuf::from(&sc.dst_path);
            if let Some(prev_dst) = sidecar_src_to_dst.get(&sc_src) {
                if *prev_dst != sc_dst {
                    return Err(CliError::AlreadyExists(format!(
                        "Batch conflict: shared sidecar '{}' cannot move to both '{}' and '{}'",
                        sc_src.display(),
                        prev_dst.display(),
                        sc_dst.display()
                    )));
                }
                continue;
            }
            if let Some(prev_src) = sidecar_dst_to_src.get(&sc_dst) {
                if *prev_src != sc_src {
                    return Err(CliError::AlreadyExists(format!(
                        "Batch collision: multiple sidecars target '{}'",
                        sc_dst.display()
                    )));
                }
            }
            if fs::symlink_metadata(&sc_dst).is_ok() && !vacated_paths.contains(&sc_dst) {
                return Err(CliError::AlreadyExists(format!(
                    "Destination sidecar '{}' already exists on disk",
                    sc_dst.display()
                )));
            }
            sidecar_src_to_dst.insert(sc_src.clone(), sc_dst.clone());
            sidecar_dst_to_src.insert(sc_dst.clone(), sc_src.clone());
            unique_sidecar_steps.push(DiskRenameStep {
                src: sc_src,
                dst: sc_dst,
            });
        }
    }

    for sc_dst in sidecar_dst_to_src.keys() {
        if target_media_paths.contains(sc_dst) {
            return Err(CliError::AlreadyExists(format!(
                "Batch collision: '{}' is targeted by both an Item and a Sidecar",
                sc_dst.display()
            )));
        }
    }

    let mut raw_renames: Vec<DiskRenameStep> = items
        .iter()
        .map(|i| DiskRenameStep {
            src: i.src_path.clone(),
            dst: i.dst_path.clone(),
        })
        .collect();
    raw_renames.extend(unique_sidecar_steps);

    let renames = order_disk_renames(raw_renames)?;

    Ok(DiskPlan {
        dirs_to_create,
        renames,
    })
}

fn next_stage_path(src: &Path, counter: &mut usize, blocked: &HashSet<PathBuf>) -> PathBuf {
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();
    loop {
        let idx = *counter;
        *counter += 1;
        let candidate = parent.join(format!(".digikam-cli-stage-{pid}-{idx}"));
        if !blocked.contains(&candidate) && fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
}

fn order_disk_renames(steps: Vec<DiskRenameStep>) -> Result<Vec<DiskRenameStep>, CliError> {
    let mut pending: Vec<DiskRenameStep> = steps
        .into_iter()
        .filter(|s| s.src != s.dst)
        .collect();
    let mut occupied: HashSet<PathBuf> = pending.iter().map(|s| s.src.clone()).collect();
    let mut all_targets: HashSet<PathBuf> = pending.iter().map(|s| s.dst.clone()).collect();
    all_targets.extend(occupied.iter().cloned());

    let mut ordered = Vec::with_capacity(pending.len() + 2);
    let mut stage_counter = 0usize;

    while !pending.is_empty() {
        if let Some(pos) = pending.iter().position(|s| !occupied.contains(&s.dst)) {
            let step = pending.swap_remove(pos);
            occupied.remove(&step.src);
            occupied.insert(step.dst.clone());
            ordered.push(step);
        } else {
            // Break cycle by staging the first remaining source to a temp path in the same dir.
            let stage = next_stage_path(&pending[0].src, &mut stage_counter, &all_targets);
            let orig_src = pending[0].src.clone();
            occupied.remove(&orig_src);
            occupied.insert(stage.clone());
            all_targets.insert(stage.clone());
            ordered.push(DiskRenameStep {
                src: orig_src,
                dst: stage.clone(),
            });
            pending[0].src = stage;
        }
    }

    Ok(ordered)
}

fn ensure_album_path_in_tx(
    tx: &Transaction<'_>,
    album_root_id: i64,
    album_rel: &str,
) -> Result<i64, CliError> {
    if let Some(id) = tx
        .query_row(
            "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
            params![album_root_id, album_rel],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }

    let now_str = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut prefixes = vec!["/".to_string()];
    if album_rel != "/" {
        let mut built = String::new();
        for seg in album_rel.trim_start_matches('/').split('/') {
            built.push('/');
            built.push_str(seg);
            prefixes.push(built.clone());
        }
    }

    let mut target_id = None;
    for prefix in prefixes {
        if let Some(existing) = tx
            .query_row(
                "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
                params![album_root_id, prefix],
                |r| r.get(0),
            )
            .optional()?
        {
            target_id = Some(existing);
        } else {
            tx.execute(
                "INSERT INTO Albums (albumRoot, relativePath, modificationDate) VALUES (?1, ?2, ?3)",
                params![album_root_id, prefix, now_str],
            )?;
            target_id = Some(tx.last_insert_rowid());
        }
    }

    target_id.ok_or_else(|| CliError::Other(format!("Failed to resolve Album '{album_rel}'")))
}

fn read_manifest_json<T: DeserializeOwned>(
    manifest_src: &str,
    stdin: &mut dyn Read,
    label: &str,
) -> Result<Vec<T>, CliError> {
    let raw = if manifest_src == "-" {
        let mut buf = String::new();
        stdin.read_to_string(&mut buf)?;
        buf
    } else {
        fs::read_to_string(manifest_src).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CliError::NotFound(format!("Manifest file '{manifest_src}' not found"))
            } else {
                CliError::Io(e)
            }
        })?
    };

    let entries: Vec<T> = serde_json::from_str(&raw).map_err(|e| {
        CliError::Usage(format!("Failed to parse {label} JSON manifest: {e}"))
    })?;
    if entries.is_empty() {
        return Err(CliError::Usage(format!("{label} manifest cannot be empty")));
    }
    Ok(entries)
}

fn mutate_move_targets(
    db_path: &Path,
    command: String,
    targets: &[(i64, String)],
    create_album: bool,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    commit_and_journal_with_fs(
        db_path,
        opts,
        command,
        targets.len(),
        None,
        |conn| {
            let mut planned = Vec::new();
            let mut album_cache: HashMap<(i64, String), Option<i64>> = HashMap::new();

            for (item_id, target_album_rel) in targets {
                let loc = resolve_item_location(conn, *item_id)?;
                if loc.album_rel == *target_album_rel {
                    continue;
                }
                let cache_key = (loc.album_root_id, target_album_rel.clone());
                let after_album_id = if let Some(cached) = album_cache.get(&cache_key) {
                    *cached
                } else {
                    let found: Option<i64> = conn
                        .query_row(
                            "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
                            params![loc.album_root_id, target_album_rel],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if found.is_none() && !create_album {
                        return Err(CliError::NotFound(format!(
                            "Destination Album '{target_album_rel}' does not exist in Catalog (pass --create-album to create it)"
                        )));
                    }
                    album_cache.insert(cache_key, found);
                    found
                };

                let dst_path = join_album_dir(&loc.root_path, target_album_rel).join(&loc.name);
                let sidecars = discover_paired_sidecars(&loc.src_path, &dst_path)?;
                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id,
                    after_album_rel: target_album_rel.clone(),
                    before_name: loc.name.clone(),
                    after_name: loc.name,
                    src_path: loc.src_path,
                    dst_path,
                    sidecars,
                });
            }

            let disk_plan = validate_and_build_disk_plan(conn, &planned, create_album)?;
            let ops = planned
                .into_iter()
                .map(|p| JournalOp::MoveItem {
                    item_id: p.item_id,
                    before_album_id: p.before_album_id,
                    before_album: p.before_album_rel,
                    after_album_id: p.after_album_id,
                    after_album: p.after_album_rel,
                    name: p.after_name,
                    src_path: p.src_path.display().to_string(),
                    dst_path: p.dst_path.display().to_string(),
                    sidecars: p.sidecars,
                })
                .collect();
            Ok((ops, disk_plan))
        },
        apply_fs_journal_ops_in_tx,
        stderr,
    )
}

pub fn mutate_move_to(
    db_path: &Path,
    to_album_raw: &str,
    item_ids: &[i64],
    create_album: bool,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let target_album_rel = normalize_album_rel(to_album_raw)?;
    if item_ids.is_empty() {
        return Err(CliError::Usage(
            "No item IDs provided; pass positional IDs or --ids-from-stdin".to_string(),
        ));
    }
    let targets: Vec<(i64, String)> = item_ids
        .iter()
        .map(|&id| (id, target_album_rel.clone()))
        .collect();
    let command = format!("move --to {target_album_rel}");
    mutate_move_targets(db_path, command, &targets, create_album, opts, stderr)
}

pub fn mutate_move_manifest(
    db_path: &Path,
    manifest_src: &str,
    create_album: bool,
    opts: &MutationOptions<'_>,
    stdin: &mut dyn Read,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let entries: Vec<MoveManifestEntry> = read_manifest_json(manifest_src, stdin, "move")?;
    let mut seen_ids = HashSet::new();
    let mut targets = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid item ID {} in move manifest (must be positive)",
                entry.id
            )));
        }
        if !seen_ids.insert(entry.id) {
            return Err(CliError::Usage(format!(
                "Duplicate item ID {} in move manifest",
                entry.id
            )));
        }
        let album = normalize_album_rel(&entry.album)?;
        targets.push((entry.id, album));
    }
    let command = format!("move --manifest {manifest_src}");
    mutate_move_targets(db_path, command, &targets, create_album, opts, stderr)
}

fn mutate_rename_targets(
    db_path: &Path,
    command: String,
    targets: &[(i64, String)],
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    commit_and_journal_with_fs(
        db_path,
        opts,
        command,
        targets.len(),
        None,
        |conn| {
            let mut planned = Vec::new();
            for (item_id, new_name) in targets {
                let loc = resolve_item_location(conn, *item_id)?;
                if loc.name == *new_name {
                    continue;
                }
                let dst_path = join_album_dir(&loc.root_path, &loc.album_rel).join(new_name);
                let sidecars = discover_paired_sidecars(&loc.src_path, &dst_path)?;
                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel.clone(),
                    after_album_id: Some(loc.album_id),
                    after_album_rel: loc.album_rel,
                    before_name: loc.name,
                    after_name: new_name.clone(),
                    src_path: loc.src_path,
                    dst_path,
                    sidecars,
                });
            }

            let disk_plan = validate_and_build_disk_plan(conn, &planned, false)?;
            let ops = planned
                .into_iter()
                .map(|p| JournalOp::RenameItem {
                    item_id: p.item_id,
                    album_id: p.before_album_id,
                    album: p.before_album_rel,
                    before_name: p.before_name,
                    after_name: p.after_name,
                    src_path: p.src_path.display().to_string(),
                    dst_path: p.dst_path.display().to_string(),
                    sidecars: p.sidecars,
                })
                .collect();
            Ok((ops, disk_plan))
        },
        apply_fs_journal_ops_in_tx,
        stderr,
    )
}

pub fn mutate_rename_single(
    db_path: &Path,
    item_id: i64,
    new_name_raw: &str,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    if item_id <= 0 {
        return Err(CliError::Usage(format!(
            "Invalid item ID {item_id} (must be positive)"
        )));
    }
    let new_name = validate_item_filename(new_name_raw)?;
    let command = format!("rename {item_id} {new_name}");
    mutate_rename_targets(db_path, command, &[(item_id, new_name)], opts, stderr)
}

pub fn mutate_rename_manifest(
    db_path: &Path,
    manifest_src: &str,
    opts: &MutationOptions<'_>,
    stdin: &mut dyn Read,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let entries: Vec<RenameManifestEntry> = read_manifest_json(manifest_src, stdin, "rename")?;
    let mut seen_ids = HashSet::new();
    let mut targets = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid item ID {} in rename manifest (must be positive)",
                entry.id
            )));
        }
        if !seen_ids.insert(entry.id) {
            return Err(CliError::Usage(format!(
                "Duplicate item ID {} in rename manifest",
                entry.id
            )));
        }
        let name = validate_item_filename(&entry.name)?;
        targets.push((entry.id, name));
    }
    let command = format!("rename --manifest {manifest_src}");
    mutate_rename_targets(db_path, command, &targets, opts, stderr)
}

pub(crate) fn plan_undo_fs_ops(
    conn: &Connection,
    ops: &[JournalOp],
) -> Result<DiskPlan, CliError> {
    let mut planned = Vec::new();
    for op in ops {
        match op {
            JournalOp::MoveItem {
                item_id,
                after_album,
                after_album_id,
                name,
                src_path,
                dst_path,
                sidecars,
                ..
            } => {
                let loc = resolve_item_location(conn, *item_id)?;
                let target_album_id = match after_album_id {
                    Some(id) => {
                        let exists: Option<i64> = conn
                            .query_row("SELECT id FROM Albums WHERE id = ?1", [id], |r| r.get(0))
                            .optional()?;
                        exists.or(
                            conn.query_row(
                                "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
                                params![loc.album_root_id, after_album],
                                |r| r.get(0),
                            )
                            .optional()?,
                        )
                    }
                    None => conn
                        .query_row(
                            "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
                            params![loc.album_root_id, after_album],
                            |r| r.get(0),
                        )
                        .optional()?,
                }
                .ok_or_else(|| {
                    CliError::NotFound(format!(
                        "Cannot undo: destination Album '{after_album}' no longer exists in Catalog"
                    ))
                })?;

                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id: Some(target_album_id),
                    after_album_rel: after_album.clone(),
                    before_name: loc.name,
                    after_name: name.clone(),
                    src_path: PathBuf::from(src_path),
                    dst_path: PathBuf::from(dst_path),
                    sidecars: sidecars.clone(),
                });
            }
            JournalOp::RenameItem {
                item_id,
                album_id,
                album,
                after_name,
                src_path,
                dst_path,
                sidecars,
                ..
            } => {
                let loc = resolve_item_location(conn, *item_id)?;
                let target_album_id = conn
                    .query_row("SELECT id FROM Albums WHERE id = ?1", [album_id], |r| r.get(0))
                    .optional()?
                    .ok_or_else(|| {
                        CliError::NotFound(format!(
                            "Cannot undo: Album '{album}' (#{album_id}) no longer exists in Catalog"
                        ))
                    })?;

                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id: Some(target_album_id),
                    after_album_rel: album.clone(),
                    before_name: loc.name,
                    after_name: after_name.clone(),
                    src_path: PathBuf::from(src_path),
                    dst_path: PathBuf::from(dst_path),
                    sidecars: sidecars.clone(),
                });
            }
            _ => {}
        }
    }
    validate_and_build_disk_plan(conn, &planned, false)
}

struct PendingDbImageUpdate {
    item_id: i64,
    cur_album: i64,
    cur_name: String,
    dst_album: i64,
    dst_name: String,
}

fn apply_image_updates_topologically(
    tx: &Transaction<'_>,
    mut pending: Vec<PendingDbImageUpdate>,
) -> Result<(), CliError> {
    let mut occupied: HashSet<(i64, String)> = pending
        .iter()
        .map(|u| (u.cur_album, u.cur_name.clone()))
        .collect();
    let mut tmp_counter = 0usize;

    while !pending.is_empty() {
        if let Some(pos) = pending
            .iter()
            .position(|u| !occupied.contains(&(u.dst_album, u.dst_name.clone())))
        {
            let u = pending.swap_remove(pos);
            occupied.remove(&(u.cur_album, u.cur_name));
            occupied.insert((u.dst_album, u.dst_name.clone()));
            tx.execute(
                "UPDATE Images SET album = ?1, name = ?2 WHERE id = ?3",
                params![u.dst_album, u.dst_name, u.item_id],
            )?;
        } else {
            // Break UNIQUE(album, name) cycle in SQLite with a temporary unique name.
            let stage_name = loop {
                let candidate = format!("__digikam_cli_tmp_{}_{}", pending[0].item_id, tmp_counter);
                tmp_counter += 1;
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM Images WHERE album = ?1 AND name = ?2",
                        params![pending[0].cur_album, candidate],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_none() && !occupied.contains(&(pending[0].cur_album, candidate.clone()))
                {
                    break candidate;
                }
            };
            let cur_album = pending[0].cur_album;
            let old_name = pending[0].cur_name.clone();
            let item_id = pending[0].item_id;
            occupied.remove(&(cur_album, old_name));
            occupied.insert((cur_album, stage_name.clone()));
            tx.execute(
                "UPDATE Images SET name = ?1 WHERE id = ?2",
                params![stage_name, item_id],
            )?;
            pending[0].cur_name = stage_name;
        }
    }
    Ok(())
}

pub(crate) fn apply_fs_journal_ops_in_tx(
    tx: &Transaction<'_>,
    ops: &[JournalOp],
) -> Result<Vec<JournalOp>, CliError> {
    let mut committed = Vec::new();
    let mut db_updates = Vec::new();

    for op in ops {
        match op {
            JournalOp::MoveItem {
                item_id,
                before_album_id,
                before_album,
                after_album_id,
                after_album,
                name,
                src_path,
                dst_path,
                sidecars,
            } => {
                let (cur_album, cur_name, album_root_id): (i64, String, i64) = tx.query_row(
                    "SELECT i.album, i.name, a.albumRoot
                     FROM Images i JOIN Albums a ON a.id = i.album WHERE i.id = ?1",
                    [item_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let resolved_album_id = match after_album_id {
                    Some(id) => {
                        let exists: Option<i64> = tx
                            .query_row("SELECT id FROM Albums WHERE id = ?1", [id], |r| r.get(0))
                            .optional()?;
                        match exists {
                            Some(eid) => eid,
                            None => ensure_album_path_in_tx(tx, album_root_id, after_album)?,
                        }
                    }
                    None => ensure_album_path_in_tx(tx, album_root_id, after_album)?,
                };
                db_updates.push(PendingDbImageUpdate {
                    item_id: *item_id,
                    cur_album,
                    cur_name,
                    dst_album: resolved_album_id,
                    dst_name: name.clone(),
                });
                committed.push(JournalOp::MoveItem {
                    item_id: *item_id,
                    before_album_id: *before_album_id,
                    before_album: before_album.clone(),
                    after_album_id: Some(resolved_album_id),
                    after_album: after_album.clone(),
                    name: name.clone(),
                    src_path: src_path.clone(),
                    dst_path: dst_path.clone(),
                    sidecars: sidecars.clone(),
                });
            }
            JournalOp::RenameItem {
                item_id,
                album_id,
                album,
                before_name,
                after_name,
                src_path,
                dst_path,
                sidecars,
            } => {
                let (cur_album, cur_name): (i64, String) = tx.query_row(
                    "SELECT album, name FROM Images WHERE id = ?1",
                    [item_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                db_updates.push(PendingDbImageUpdate {
                    item_id: *item_id,
                    cur_album,
                    cur_name,
                    dst_album: *album_id,
                    dst_name: after_name.clone(),
                });
                committed.push(JournalOp::RenameItem {
                    item_id: *item_id,
                    album_id: *album_id,
                    album: album.clone(),
                    before_name: before_name.clone(),
                    after_name: after_name.clone(),
                    src_path: src_path.clone(),
                    dst_path: dst_path.clone(),
                    sidecars: sidecars.clone(),
                });
            }
            other => {
                crate::oplog::apply_journal_op(tx, other)?;
                committed.push(other.clone());
            }
        }
    }

    apply_image_updates_topologically(tx, db_updates)?;
    Ok(committed)
}
