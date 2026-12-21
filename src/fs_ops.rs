use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::Mutex;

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

struct MoveTarget {
    item_id: i64,
    album_rel: String,
}

struct RenameTarget {
    item_id: i64,
    new_name: String,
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
    completed_renames: Vec<DiskRenameStep>,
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

    pub fn rollback(&mut self) -> Result<(), String> {
        if !self.armed {
            return Ok(());
        }
        self.armed = false;
        let mut errors = Vec::new();
        for step in self.completed_renames.drain(..).rev() {
            if let Err(err) = fs::rename(&step.dst, &step.src) {
                errors.push(format!(
                    "failed to restore '{}' -> '{}': {err}",
                    step.dst.display(),
                    step.src.display()
                ));
            }
        }
        for dir in self.created_dirs.drain(..).rev() {
            if let Err(err) = fs::remove_dir(&dir) {
                let expected_non_empty =
                    err.kind() == std::io::ErrorKind::DirectoryNotEmpty && !errors.is_empty();
                if err.kind() != std::io::ErrorKind::NotFound && !expected_non_empty {
                    errors.push(format!(
                        "failed to remove created dir '{}': {err}",
                        dir.display()
                    ));
                }
            }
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
            let _ = self.rollback();
        }
    }
}

fn rollback_note(guard: &mut DiskRollbackGuard) -> String {
    match guard.rollback() {
        Ok(()) => String::new(),
        Err(rb_err) => format!(" (rollback warning: {rb_err})"),
    }
}

fn create_dir_all_tracked(
    dir: &Path,
    guard: &mut DiskRollbackGuard,
    interrupted: &AtomicBool,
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
        abort_if_interrupted_flag(guard, interrupted)?;
        if let Err(err) = fs::create_dir(&p) {
            let rb_note = rollback_note(guard);
            return Err(CliError::Other(format!(
                "Failed to create directory '{}': {err}{rb_note}",
                dir.display()
            )));
        }
        guard.created_dirs.push(p);
    }
    Ok(())
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
struct SavedSignalHandlers {
    depth: usize,
    sigint: Option<libc::sigaction>,
    sigterm: Option<libc::sigaction>,
}

#[cfg(unix)]
static SIGNAL_HANDLERS: Mutex<Option<SavedSignalHandlers>> = Mutex::new(None);

#[cfg(unix)]
extern "C" fn handle_interrupt_signal(_sig: libc::c_int) {
    // Async-signal-safe: only sets an AtomicBool flag.
    INTERRUPTED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
pub(crate) struct SignalInterruptGuard {
    _private: (),
}

#[cfg(unix)]
impl SignalInterruptGuard {
    pub fn install() -> Self {
        let mut slot = SIGNAL_HANDLERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(saved) = slot.as_mut() {
            saved.depth += 1;
        } else {
            INTERRUPTED.store(false, Ordering::SeqCst);
            // SAFETY: `sigaction` structs are valid when zero-initialized and populated
            // with `sigemptyset` + a valid async-signal-safe `extern "C"` handler.
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = handle_interrupt_signal as *const () as libc::sighandler_t;
                libc::sigemptyset(&mut sa.sa_mask);
                sa.sa_flags = 0;

                let mut prev_int: libc::sigaction = std::mem::zeroed();
                let mut prev_term: libc::sigaction = std::mem::zeroed();
                let sigint =
                    (libc::sigaction(libc::SIGINT, &sa, &mut prev_int) == 0).then_some(prev_int);
                let sigterm =
                    (libc::sigaction(libc::SIGTERM, &sa, &mut prev_term) == 0).then_some(prev_term);
                *slot = Some(SavedSignalHandlers {
                    depth: 1,
                    sigint,
                    sigterm,
                });
            }
        }
        Self { _private: () }
    }
}

#[cfg(unix)]
impl Drop for SignalInterruptGuard {
    fn drop(&mut self) {
        let mut slot = SIGNAL_HANDLERS.lock().unwrap_or_else(|e| e.into_inner());
        let restore = if let Some(saved) = slot.as_mut() {
            saved.depth -= 1;
            if saved.depth == 0 {
                slot.take()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(saved) = restore {
            // SAFETY: restoring only `sigaction` structs successfully saved by `install()`.
            unsafe {
                if let Some(prev) = saved.sigint.as_ref() {
                    let _ = libc::sigaction(libc::SIGINT, prev, std::ptr::null_mut());
                }
                if let Some(prev) = saved.sigterm.as_ref() {
                    let _ = libc::sigaction(libc::SIGTERM, prev, std::ptr::null_mut());
                }
            }
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct SignalInterruptGuard {
    _private: (),
}

#[cfg(not(unix))]
impl SignalInterruptGuard {
    pub fn install() -> Self {
        Self { _private: () }
    }
}

fn abort_if_interrupted_flag(
    guard: &mut DiskRollbackGuard,
    interrupted: &AtomicBool,
) -> Result<(), CliError> {
    if !interrupted.load(Ordering::Relaxed) {
        return Ok(());
    }
    let moved = guard.completed_renames.len();
    let created = guard.created_dirs.len();
    let rb_note = rollback_note(guard);
    Err(CliError::Other(format!(
        "Operation interrupted by signal; rolled back {moved} disk move(s) and {created} created dir(s){rb_note}"
    )))
}

pub(crate) fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

pub(crate) fn interrupt_flag() -> &'static AtomicBool {
    &INTERRUPTED
}

pub(crate) fn abort_if_interrupted(guard: &mut DiskRollbackGuard) -> Result<(), CliError> {
    abort_if_interrupted_flag(guard, &INTERRUPTED)
}

pub(crate) fn execute_disk_plan(plan: &DiskPlan) -> Result<DiskRollbackGuard, CliError> {
    execute_disk_plan_inner(plan, &INTERRUPTED, |_| {})
}

fn execute_disk_plan_inner(
    plan: &DiskPlan,
    interrupted: &AtomicBool,
    mut after_rename: impl FnMut(usize),
) -> Result<DiskRollbackGuard, CliError> {
    let mut guard = DiskRollbackGuard::new();
    if plan.is_empty() {
        guard.disarm();
        return Ok(guard);
    }

    for dir in &plan.dirs_to_create {
        abort_if_interrupted_flag(&mut guard, interrupted)?;
        create_dir_all_tracked(dir, &mut guard, interrupted)?;
    }

    for step in &plan.renames {
        abort_if_interrupted_flag(&mut guard, interrupted)?;
        if let Err(err) = fs::rename(&step.src, &step.dst) {
            let rb_note = rollback_note(&mut guard);
            return Err(CliError::Other(format!(
                "Failed to move '{}' -> '{}': {err}{rb_note}",
                step.src.display(),
                step.dst.display()
            )));
        }
        guard.completed_renames.push(step.clone());
        after_rename(guard.completed_renames.len());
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

fn validate_single_path_segment(raw: &str, label: &str) -> Result<String, CliError> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.chars().any(char::is_control)
    {
        return Err(CliError::Usage(format!(
            "Invalid {label} '{raw}': must be a single non-empty segment without '/', '\\', or traversal segments"
        )));
    }
    Ok(raw.to_string())
}

pub fn validate_item_filename(raw: &str) -> Result<String, CliError> {
    validate_single_path_segment(raw, "filename")
}

pub fn validate_album_name(raw: &str) -> Result<String, CliError> {
    validate_single_path_segment(raw, "Album name")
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
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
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
    let root_str =
        resolve_album_root_path(ident_opt.as_deref(), spec_opt.as_deref()).ok_or_else(|| {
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

fn ensure_dir_writable(dir: &Path, role: &str) -> Result<(), CliError> {
    if !dir.is_dir() {
        return Err(CliError::AlreadyExists(format!(
            "{role} '{}' exists on disk and is not a directory",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| {
            CliError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{role} directory '{}' contains a NUL byte", dir.display()),
            ))
        })?;
        // SAFETY: `c_path` is a valid NUL-terminated buffer alive for the call duration.
        let rc = unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                libc::W_OK | libc::X_OK,
                libc::AT_EACCESS,
            )
        };
        if rc != 0 {
            let os_err = std::io::Error::last_os_error();
            return Err(CliError::Io(std::io::Error::new(
                os_err.kind(),
                format!(
                    "{role} directory '{}' is not writable: {os_err}",
                    dir.display()
                ),
            )));
        }
    }
    #[cfg(not(unix))]
    {
        if fs::metadata(dir)?.permissions().readonly() {
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{role} directory '{}' is read-only", dir.display()),
            )));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_same_device_ids(
    src_dir: &Path,
    src_dev: u64,
    dst_anchor: &Path,
    dst_dev: u64,
) -> Result<(), CliError> {
    if src_dev != dst_dev {
        return Err(CliError::Io(std::io::Error::other(format!(
            "Cross-filesystem move is not supported (EXDEV): '{}' (dev {src_dev}) and '{}' (dev {dst_dev}) are on different devices",
            src_dir.display(),
            dst_anchor.display()
        ))));
    }
    Ok(())
}

#[cfg(unix)]
fn cached_dir_dev(dir: &Path, dev_cache: &mut HashMap<PathBuf, u64>) -> Result<u64, CliError> {
    use std::os::unix::fs::MetadataExt;
    if let Some(&dev) = dev_cache.get(dir) {
        return Ok(dev);
    }
    let dev = fs::metadata(dir)?.dev();
    dev_cache.insert(dir.to_path_buf(), dev);
    Ok(dev)
}

fn ensure_dir_writable_or_creatable(
    dir: &Path,
    create_flag: bool,
    flag_hint: &str,
) -> Result<PathBuf, CliError> {
    if dir.exists() {
        ensure_dir_writable(dir, "Destination")?;
        return Ok(dir.to_path_buf());
    }

    if !create_flag {
        return Err(CliError::NotFound(format!(
            "Destination directory '{}' does not exist on disk (pass {flag_hint} to create it)",
            dir.display()
        )));
    }

    let mut cur = dir.parent();
    while let Some(p) = cur {
        if p.exists() {
            ensure_dir_writable(p, "Parent")?;
            return Ok(p.to_path_buf());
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

    if src_media.extension().is_some() {
        let src_base = src_media.with_extension("xmp");
        if src_base != *src_media && src_base != src_dot && fs::symlink_metadata(&src_base).is_ok()
        {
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
    }

    Ok(sidecars)
}

fn validate_and_build_disk_plan(
    conn: &Connection,
    items: &[PlannedFsItem],
    create_album: bool,
) -> Result<DiskPlan, CliError> {
    let mut dirs_to_create = Vec::new();
    let mut checked_src_dirs: HashSet<PathBuf> = HashSet::new();
    let mut checked_dst_dirs: HashMap<PathBuf, PathBuf> = HashMap::new();
    #[cfg(unix)]
    let mut dir_dev_cache: HashMap<PathBuf, u64> = HashMap::new();
    #[cfg(unix)]
    let mut checked_dev_pairs: HashSet<(PathBuf, PathBuf)> = HashSet::new();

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
        let src_dir = item.src_path.parent().unwrap_or_else(|| Path::new("."));
        if checked_src_dirs.insert(src_dir.to_path_buf()) {
            ensure_dir_writable(src_dir, "Source")?;
        }
        let dst_dir = item.dst_path.parent().unwrap_or_else(|| Path::new("."));
        let dst_anchor = match checked_dst_dirs.get(dst_dir) {
            Some(anchor) => anchor.clone(),
            None => {
                let anchor =
                    ensure_dir_writable_or_creatable(dst_dir, create_album, "--create-album")?;
                if !dst_dir.exists() {
                    dirs_to_create.push(dst_dir.to_path_buf());
                }
                checked_dst_dirs.insert(dst_dir.to_path_buf(), anchor.clone());
                anchor
            }
        };
        #[cfg(unix)]
        if checked_dev_pairs.insert((src_dir.to_path_buf(), dst_anchor.clone())) {
            let src_dev = cached_dir_dev(src_dir, &mut dir_dev_cache)?;
            let dst_dev = cached_dir_dev(&dst_anchor, &mut dir_dev_cache)?;
            ensure_same_device_ids(src_dir, src_dev, &dst_anchor, dst_dev)?;
        }
    }

    // Track vacated sources and check destination uniqueness/collisions.
    let mut vacated_paths: HashSet<PathBuf> = items.iter().map(|i| i.src_path.clone()).collect();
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

/// Generic cycle-breaking topological execution for `src_key -> dst_key` mutations.
/// Executes any step whose `dst_key` is not currently occupied; breaks cycles by staging `pending[0]`.
fn run_acyclic_with_staging<K, T, FSrc, FDst, FStage, FEmit>(
    mut pending: Vec<T>,
    src_key: FSrc,
    dst_key: FDst,
    mut make_stage: FStage,
    mut emit: FEmit,
) -> Result<(), CliError>
where
    K: Eq + std::hash::Hash + Clone,
    FSrc: Fn(&T) -> K,
    FDst: Fn(&T) -> K,
    FStage: FnMut(&mut T, &HashSet<K>) -> Result<(K, Option<T>), CliError>,
    FEmit: FnMut(T) -> Result<(), CliError>,
{
    let mut occupied: HashSet<K> = pending.iter().map(&src_key).collect();

    while !pending.is_empty() {
        if let Some(pos) = pending
            .iter()
            .position(|item| !occupied.contains(&dst_key(item)))
        {
            let item = pending.swap_remove(pos);
            let s = src_key(&item);
            let d = dst_key(&item);
            occupied.remove(&s);
            occupied.insert(d);
            emit(item)?;
        } else {
            let old_key = src_key(&pending[0]);
            let (stage_key, extra_emit) = make_stage(&mut pending[0], &occupied)?;
            occupied.remove(&old_key);
            occupied.insert(stage_key);
            if let Some(step) = extra_emit {
                emit(step)?;
            }
        }
    }

    Ok(())
}

fn order_disk_renames(steps: Vec<DiskRenameStep>) -> Result<Vec<DiskRenameStep>, CliError> {
    let pending: Vec<DiskRenameStep> = steps.into_iter().filter(|s| s.src != s.dst).collect();
    let mut all_targets: HashSet<PathBuf> = pending
        .iter()
        .flat_map(|s| [s.src.clone(), s.dst.clone()])
        .collect();
    let mut ordered = Vec::with_capacity(pending.len() + 2);
    let mut stage_counter = 0usize;

    run_acyclic_with_staging(
        pending,
        |s| s.src.clone(),
        |s| s.dst.clone(),
        |first, _occupied| {
            let stage = next_stage_path(&first.src, &mut stage_counter, &all_targets);
            let orig_src = std::mem::replace(&mut first.src, stage.clone());
            all_targets.insert(stage.clone());
            Ok((
                stage.clone(),
                Some(DiskRenameStep {
                    src: orig_src,
                    dst: stage,
                }),
            ))
        },
        |step| {
            ordered.push(step);
            Ok(())
        },
    )?;

    Ok(ordered)
}

fn resolve_existing_album_id(
    conn: &Connection,
    album_root_id: i64,
    album_id_opt: Option<i64>,
    album_rel: &str,
) -> Result<Option<i64>, CliError> {
    if let Some(id) = album_id_opt.filter(|&id| id > 0) {
        if let Some(found) = conn
            .query_row("SELECT id FROM Albums WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
        {
            return Ok(Some(found));
        }
    }
    Ok(conn
        .query_row(
            "SELECT id FROM Albums WHERE albumRoot = ?1 AND relativePath = ?2",
            params![album_root_id, album_rel],
            |r| r.get(0),
        )
        .optional()?)
}

fn ensure_album_path_in_tx(
    tx: &Transaction<'_>,
    album_root_id: i64,
    album_rel: &str,
) -> Result<i64, CliError> {
    if let Some(id) = resolve_existing_album_id(tx, album_root_id, None, album_rel)? {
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
    get_id: impl Fn(&T) -> i64,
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

    let entries: Vec<T> = serde_json::from_str(&raw)
        .map_err(|e| CliError::Usage(format!("Failed to parse {label} JSON manifest: {e}")))?;
    if entries.is_empty() {
        return Err(CliError::Usage(format!("{label} manifest cannot be empty")));
    }
    let mut seen_ids = HashSet::new();
    for entry in &entries {
        let id = get_id(entry);
        if id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid item ID {id} in {label} manifest (must be positive)"
            )));
        }
        if !seen_ids.insert(id) {
            return Err(CliError::Usage(format!(
                "Duplicate item ID {id} in {label} manifest"
            )));
        }
    }
    Ok(entries)
}

fn mutate_move_targets(
    db_path: &Path,
    command: String,
    targets: &[MoveTarget],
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

            for target in targets {
                let loc = resolve_item_location(conn, target.item_id)?;
                if loc.album_rel == target.album_rel {
                    continue;
                }
                let cache_key = (loc.album_root_id, target.album_rel.clone());
                let after_album_id = if let Some(cached) = album_cache.get(&cache_key) {
                    *cached
                } else {
                    let found = resolve_existing_album_id(
                        conn,
                        loc.album_root_id,
                        None,
                        &target.album_rel,
                    )?;
                    if found.is_none() && !create_album {
                        return Err(CliError::NotFound(format!(
                            "Destination Album '{}' does not exist in Catalog (pass --create-album to create it)",
                            target.album_rel
                        )));
                    }
                    album_cache.insert(cache_key, found);
                    found
                };

                let dst_path = join_album_dir(&loc.root_path, &target.album_rel).join(&loc.name);
                let sidecars = discover_paired_sidecars(&loc.src_path, &dst_path)?;
                planned.push(PlannedFsItem {
                    item_id: target.item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id,
                    after_album_rel: target.album_rel.clone(),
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
    let targets: Vec<MoveTarget> = item_ids
        .iter()
        .map(|&item_id| MoveTarget {
            item_id,
            album_rel: target_album_rel.clone(),
        })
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
    let entries: Vec<MoveManifestEntry> =
        read_manifest_json(manifest_src, stdin, "move", |e: &MoveManifestEntry| e.id)?;
    let mut targets = Vec::with_capacity(entries.len());
    for entry in entries {
        targets.push(MoveTarget {
            item_id: entry.id,
            album_rel: normalize_album_rel(&entry.album)?,
        });
    }
    let command = format!("move --manifest {manifest_src}");
    mutate_move_targets(db_path, command, &targets, create_album, opts, stderr)
}

fn mutate_rename_targets(
    db_path: &Path,
    command: String,
    targets: &[RenameTarget],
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
            for target in targets {
                let loc = resolve_item_location(conn, target.item_id)?;
                if loc.name == target.new_name {
                    continue;
                }
                let dst_path =
                    join_album_dir(&loc.root_path, &loc.album_rel).join(&target.new_name);
                let sidecars = discover_paired_sidecars(&loc.src_path, &dst_path)?;
                planned.push(PlannedFsItem {
                    item_id: target.item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel.clone(),
                    after_album_id: Some(loc.album_id),
                    after_album_rel: loc.album_rel,
                    before_name: loc.name,
                    after_name: target.new_name.clone(),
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
    mutate_rename_targets(
        db_path,
        command,
        &[RenameTarget { item_id, new_name }],
        opts,
        stderr,
    )
}

pub fn mutate_rename_manifest(
    db_path: &Path,
    manifest_src: &str,
    opts: &MutationOptions<'_>,
    stdin: &mut dyn Read,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let entries: Vec<RenameManifestEntry> =
        read_manifest_json(manifest_src, stdin, "rename", |e: &RenameManifestEntry| {
            e.id
        })?;
    let mut targets = Vec::with_capacity(entries.len());
    for entry in entries {
        targets.push(RenameTarget {
            item_id: entry.id,
            new_name: validate_item_filename(&entry.name)?,
        });
    }
    let command = format!("rename --manifest {manifest_src}");
    mutate_rename_targets(db_path, command, &targets, opts, stderr)
}

#[derive(Debug, Clone)]
struct AlbumLocation {
    album_id: i64,
    album_root_id: i64,
    album_rel: String,
    root_path: PathBuf,
}

struct AlbumMovePlanInput<'a> {
    album_root_id: i64,
    root_path: &'a Path,
    before_album: &'a str,
    after_album: &'a str,
    create_parents: bool,
}

struct AlbumMoveRequest<'a> {
    db_path: &'a Path,
    command: String,
    from_rel: &'a str,
    to_rel: &'a str,
    root_id: Option<i64>,
    create_parents: bool,
}

fn album_descendant_prefix(album_rel: &str) -> String {
    format!("{album_rel}/")
}

fn album_parent_rel(album_rel: &str) -> &str {
    match album_rel.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((parent, _)) => parent,
    }
}

fn resolve_root_path_from_cols(
    album_root_id: i64,
    ident: Option<&str>,
    spec: Option<&str>,
) -> Result<PathBuf, CliError> {
    let root_str = resolve_album_root_path(ident, spec).ok_or_else(|| {
        CliError::NotFound(format!(
            "Cannot resolve Collection Root #{album_root_id} path on disk"
        ))
    })?;
    Ok(PathBuf::from(root_str))
}

fn resolve_root_path_by_id(conn: &Connection, album_root_id: i64) -> Result<PathBuf, CliError> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT identifier, specificPath FROM AlbumRoots WHERE id = ?1",
            [album_root_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((ident, spec)) = row else {
        return Err(CliError::NotFound(format!(
            "Collection Root #{album_root_id} not found in Catalog"
        )));
    };
    resolve_root_path_from_cols(album_root_id, ident.as_deref(), spec.as_deref())
}

fn resolve_album_location(
    conn: &Connection,
    album_rel: &str,
    root_id_opt: Option<i64>,
) -> Result<AlbumLocation, CliError> {
    type AlbumRow = (i64, i64, Option<String>, Option<String>);
    let mut matches: Vec<AlbumRow> = Vec::new();
    if let Some(root_id) = root_id_opt {
        if let Some(row) = conn
            .query_row(
                "SELECT a.id, a.albumRoot, ar.identifier, ar.specificPath
                 FROM Albums a
                 JOIN AlbumRoots ar ON ar.id = a.albumRoot
                 WHERE a.relativePath = ?1 AND a.albumRoot = ?2",
                params![album_rel, root_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
        {
            matches.push(row);
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT a.id, a.albumRoot, ar.identifier, ar.specificPath
             FROM Albums a
             JOIN AlbumRoots ar ON ar.id = a.albumRoot
             WHERE a.relativePath = ?1
             ORDER BY a.albumRoot ASC",
        )?;
        let rows = stmt.query_map([album_rel], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        for row in rows {
            matches.push(row?);
        }
    }

    if matches.is_empty() {
        return match root_id_opt {
            Some(rid) => Err(CliError::NotFound(format!(
                "Album '{album_rel}' not found in Collection Root #{rid}"
            ))),
            None => Err(CliError::NotFound(format!(
                "Album '{album_rel}' not found in Catalog"
            ))),
        };
    }

    if matches.len() > 1 {
        let root_ids: Vec<String> = matches
            .iter()
            .map(|(_, rid, _, _)| format!("#{rid}"))
            .collect();
        return Err(CliError::Usage(format!(
            "Album '{album_rel}' exists in multiple Collection Roots ({}); pass --root <ROOT_ID> to disambiguate",
            root_ids.join(", ")
        )));
    }

    let (album_id, album_root_id, ident, spec) = matches.remove(0);
    let root_path = resolve_root_path_from_cols(album_root_id, ident.as_deref(), spec.as_deref())?;

    Ok(AlbumLocation {
        album_id,
        album_root_id,
        album_rel: album_rel.to_string(),
        root_path,
    })
}

fn validate_album_move_paths(before_album: &str, after_album: &str) -> Result<(), CliError> {
    if before_album == "/" || after_album == "/" {
        return Err(CliError::Usage(
            "Cannot move or rename Collection Root album '/'".to_string(),
        ));
    }
    if after_album.starts_with(&album_descendant_prefix(before_album)) {
        return Err(CliError::Usage(format!(
            "Cannot move Album '{before_album}' into its own descendant '{after_album}'"
        )));
    }
    Ok(())
}

fn validate_and_plan_album_move(
    conn: &Connection,
    input: &AlbumMovePlanInput<'_>,
    plan: &mut DiskPlan,
) -> Result<(PathBuf, PathBuf), CliError> {
    validate_album_move_paths(input.before_album, input.after_album)?;

    let src_dir = join_album_dir(input.root_path, input.before_album);
    let dst_dir = join_album_dir(input.root_path, input.after_album);

    let src_meta = fs::symlink_metadata(&src_dir).map_err(|_| {
        CliError::NotFound(format!(
            "Source Album '{}' does not exist on disk",
            src_dir.display()
        ))
    })?;
    if !src_meta.is_dir() {
        return Err(CliError::Usage(format!(
            "Source Album path '{}' is not a directory on disk",
            src_dir.display()
        )));
    }

    let src_parent = src_dir.parent().unwrap_or(input.root_path);
    ensure_dir_writable(src_parent, "Source parent")?;

    if fs::symlink_metadata(&dst_dir).is_ok() {
        return Err(CliError::AlreadyExists(format!(
            "Destination Album '{}' already exists on disk",
            dst_dir.display()
        )));
    }

    let dst_prefix = album_descendant_prefix(input.after_album);
    let existing_album: Option<String> = conn
        .query_row(
            "SELECT relativePath FROM Albums
             WHERE albumRoot = ?1 AND (relativePath = ?2 OR substr(relativePath, 1, length(?3)) = ?3)
             LIMIT 1",
            params![input.album_root_id, input.after_album, dst_prefix],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(clash) = existing_album {
        return Err(CliError::AlreadyExists(format!(
            "Destination Album '{clash}' already exists in Catalog"
        )));
    }

    let parent_rel = album_parent_rel(input.after_album);
    if !input.create_parents
        && parent_rel != "/"
        && resolve_existing_album_id(conn, input.album_root_id, None, parent_rel)?.is_none()
    {
        return Err(CliError::NotFound(format!(
            "Destination parent Album '{parent_rel}' does not exist in Catalog (pass --create-parents to create it)"
        )));
    }

    let dst_parent = dst_dir.parent().unwrap_or(input.root_path);
    if src_parent != dst_parent {
        // Cross-parent directory rename(2) updates `..` inside `src_dir`, which requires
        // write permission on `src_dir` itself on POSIX systems.
        ensure_dir_writable(&src_dir, "Source Album")?;
    }
    let dst_anchor =
        ensure_dir_writable_or_creatable(dst_parent, input.create_parents, "--create-parents")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let src_dev = fs::metadata(src_parent)?.dev();
        let dst_dev = fs::metadata(&dst_anchor)?.dev();
        ensure_same_device_ids(src_parent, src_dev, &dst_anchor, dst_dev)?;
    }
    if !dst_parent.exists() && !plan.dirs_to_create.iter().any(|d| d == dst_parent) {
        plan.dirs_to_create.push(dst_parent.to_path_buf());
    }
    plan.renames.push(DiskRenameStep {
        src: src_dir.clone(),
        dst: dst_dir.clone(),
    });

    Ok((src_dir, dst_dir))
}

fn mutate_album_move_inner(
    req: AlbumMoveRequest<'_>,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    validate_album_move_paths(req.from_rel, req.to_rel)?;

    commit_and_journal_with_fs(
        req.db_path,
        opts,
        req.command,
        1,
        None,
        |conn| {
            let loc = resolve_album_location(conn, req.from_rel, req.root_id)?;
            if loc.album_rel == req.to_rel {
                return Ok((Vec::new(), DiskPlan::default()));
            }

            let src_prefix = album_descendant_prefix(&loc.album_rel);
            let descendant_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM Albums
                 WHERE albumRoot = ?1 AND substr(relativePath, 1, length(?2)) = ?2",
                params![loc.album_root_id, src_prefix],
                |r| r.get(0),
            )?;

            let mut disk_plan = DiskPlan::default();
            let (src_dir, dst_dir) = validate_and_plan_album_move(
                conn,
                &AlbumMovePlanInput {
                    album_root_id: loc.album_root_id,
                    root_path: &loc.root_path,
                    before_album: &loc.album_rel,
                    after_album: req.to_rel,
                    create_parents: req.create_parents,
                },
                &mut disk_plan,
            )?;

            let op = JournalOp::MoveAlbum {
                album_id: loc.album_id,
                album_root_id: loc.album_root_id,
                before_album: loc.album_rel,
                after_album: req.to_rel.to_string(),
                src_path: src_dir.display().to_string(),
                dst_path: dst_dir.display().to_string(),
                descendant_count: descendant_count.max(0) as usize,
            };
            Ok((vec![op], disk_plan))
        },
        apply_fs_journal_ops_in_tx,
        stderr,
    )
}

pub fn mutate_album_move(
    db_path: &Path,
    from_raw: &str,
    to_raw: &str,
    root_id: Option<i64>,
    create_parents: bool,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let from_rel = normalize_album_rel(from_raw)?;
    let to_rel = normalize_album_rel(to_raw)?;
    let command = format!("album move {from_rel} --to {to_rel}");
    mutate_album_move_inner(
        AlbumMoveRequest {
            db_path,
            command,
            from_rel: &from_rel,
            to_rel: &to_rel,
            root_id,
            create_parents,
        },
        opts,
        stderr,
    )
}

pub fn mutate_album_rename(
    db_path: &Path,
    album_raw: &str,
    new_name_raw: &str,
    root_id: Option<i64>,
    opts: &MutationOptions<'_>,
    stderr: &mut dyn Write,
) -> Result<MutationReport, CliError> {
    let from_rel = normalize_album_rel(album_raw)?;
    let new_name = validate_album_name(new_name_raw)?;
    let parent = album_parent_rel(&from_rel);
    let to_rel = if parent == "/" {
        format!("/{new_name}")
    } else {
        format!("{parent}/{new_name}")
    };
    let command = format!("album rename {from_rel} {new_name}");
    mutate_album_move_inner(
        AlbumMoveRequest {
            db_path,
            command,
            from_rel: &from_rel,
            to_rel: &to_rel,
            root_id,
            create_parents: false,
        },
        opts,
        stderr,
    )
}

pub(crate) fn plan_undo_fs_ops(conn: &Connection, ops: &[JournalOp]) -> Result<DiskPlan, CliError> {
    let mut planned = Vec::new();
    let mut album_plan = DiskPlan::default();
    for op in ops {
        match op {
            JournalOp::MoveItem {
                item_id,
                before_album,
                after_album,
                after_album_id,
                name,
                sidecars,
                ..
            } => {
                let loc = resolve_item_location(conn, *item_id)?;
                if loc.album_rel != *before_album || loc.name != *name {
                    return Err(CliError::Usage(format!(
                        "Cannot undo: Item #{item_id} is currently at '{}/{}', expected '{}/{}'; undo later transactions first",
                        loc.album_rel.trim_end_matches('/'),
                        loc.name,
                        before_album.trim_end_matches('/'),
                        name,
                    )));
                }
                let target_album_id = resolve_existing_album_id(
                    conn,
                    loc.album_root_id,
                    *after_album_id,
                    after_album,
                )?
                .ok_or_else(|| {
                    CliError::NotFound(format!(
                        "Cannot undo: destination Album '{after_album}' no longer exists in Catalog"
                    ))
                })?;

                let dst_path = join_album_dir(&loc.root_path, after_album).join(name);
                let src_dir = loc.src_path.parent().unwrap_or(&loc.root_path);
                let dst_dir = dst_path.parent().unwrap_or(&loc.root_path);
                let remapped_sidecars: Vec<SidecarMove> = sidecars
                    .iter()
                    .filter_map(|s| {
                        let sc_src_name = Path::new(&s.src_path).file_name()?;
                        let sc_dst_name = Path::new(&s.dst_path).file_name()?;
                        Some(SidecarMove {
                            src_path: src_dir.join(sc_src_name).display().to_string(),
                            dst_path: dst_dir.join(sc_dst_name).display().to_string(),
                        })
                    })
                    .collect();

                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id: Some(target_album_id),
                    after_album_rel: after_album.clone(),
                    before_name: loc.name,
                    after_name: name.clone(),
                    src_path: loc.src_path,
                    dst_path,
                    sidecars: remapped_sidecars,
                });
            }
            JournalOp::RenameItem {
                item_id,
                album_id,
                album,
                before_name,
                after_name,
                sidecars,
                ..
            } => {
                let loc = resolve_item_location(conn, *item_id)?;
                if loc.album_rel != *album || loc.name != *before_name {
                    return Err(CliError::Usage(format!(
                        "Cannot undo: Item #{item_id} is currently at '{}/{}', expected '{}/{}'; undo later transactions first",
                        loc.album_rel.trim_end_matches('/'),
                        loc.name,
                        album.trim_end_matches('/'),
                        before_name,
                    )));
                }
                let target_album_id =
                    resolve_existing_album_id(conn, loc.album_root_id, Some(*album_id), album)?
                        .ok_or_else(|| {
                            CliError::NotFound(format!(
                        "Cannot undo: Album '{album}' (#{album_id}) no longer exists in Catalog"
                    ))
                        })?;

                let album_dir = join_album_dir(&loc.root_path, album);
                let dst_path = album_dir.join(after_name);
                let remapped_sidecars: Vec<SidecarMove> = sidecars
                    .iter()
                    .filter_map(|s| {
                        let sc_src_name = Path::new(&s.src_path).file_name()?;
                        let sc_dst_name = Path::new(&s.dst_path).file_name()?;
                        Some(SidecarMove {
                            src_path: album_dir.join(sc_src_name).display().to_string(),
                            dst_path: album_dir.join(sc_dst_name).display().to_string(),
                        })
                    })
                    .collect();

                planned.push(PlannedFsItem {
                    item_id: *item_id,
                    album_root_id: loc.album_root_id,
                    before_album_id: loc.album_id,
                    before_album_rel: loc.album_rel,
                    after_album_id: Some(target_album_id),
                    after_album_rel: album.clone(),
                    before_name: loc.name,
                    after_name: after_name.clone(),
                    src_path: loc.src_path,
                    dst_path,
                    sidecars: remapped_sidecars,
                });
            }
            JournalOp::MoveAlbum {
                album_id,
                album_root_id,
                before_album,
                after_album,
                ..
            } => {
                let row: Option<(i64, String)> = conn
                    .query_row(
                        "SELECT albumRoot, relativePath FROM Albums WHERE id = ?1",
                        [album_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((cur_root, cur_rel)) = row else {
                    return Err(CliError::NotFound(format!(
                        "Cannot undo: Album #{album_id} no longer exists in Catalog"
                    )));
                };
                if cur_root != *album_root_id || cur_rel != *before_album {
                    return Err(CliError::Usage(format!(
                        "Cannot undo: Album #{album_id} is currently at '{cur_rel}', expected '{before_album}'; undo later transactions first"
                    )));
                }
                let root_path = resolve_root_path_by_id(conn, *album_root_id)?;
                validate_and_plan_album_move(
                    conn,
                    &AlbumMovePlanInput {
                        album_root_id: *album_root_id,
                        root_path: &root_path,
                        before_album,
                        after_album,
                        create_parents: true,
                    },
                    &mut album_plan,
                )?;
            }
            _ => {}
        }
    }
    let mut item_plan = validate_and_build_disk_plan(conn, &planned, false)?;
    item_plan.dirs_to_create.extend(album_plan.dirs_to_create);
    item_plan.renames.extend(album_plan.renames);
    Ok(item_plan)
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
    pending: Vec<PendingDbImageUpdate>,
) -> Result<(), CliError> {
    let mut tmp_counter = 0usize;

    run_acyclic_with_staging(
        pending,
        |u| (u.cur_album, u.cur_name.clone()),
        |u| (u.dst_album, u.dst_name.clone()),
        |first, occupied| {
            let stage_name = loop {
                let candidate = format!("__digikam_cli_tmp_{}_{}", first.item_id, tmp_counter);
                tmp_counter += 1;
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM Images WHERE album = ?1 AND name = ?2",
                        params![first.cur_album, candidate],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_none() && !occupied.contains(&(first.cur_album, candidate.clone())) {
                    break candidate;
                }
            };
            tx.execute(
                "UPDATE Images SET name = ?1 WHERE id = ?2",
                params![stage_name, first.item_id],
            )?;
            first.cur_name = stage_name.clone();
            Ok(((first.cur_album, stage_name), None))
        },
        |u| {
            tx.execute(
                "UPDATE Images SET album = ?1, name = ?2 WHERE id = ?3",
                params![u.dst_album, u.dst_name, u.item_id],
            )?;
            Ok(())
        },
    )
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
                let resolved_album_id = match resolve_existing_album_id(
                    tx,
                    album_root_id,
                    *after_album_id,
                    after_album,
                )? {
                    Some(eid) => eid,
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
            JournalOp::MoveAlbum {
                album_id,
                album_root_id,
                before_album,
                after_album,
                ..
            } => {
                let parent_rel = album_parent_rel(after_album);
                ensure_album_path_in_tx(tx, *album_root_id, parent_rel)?;

                let src_prefix = album_descendant_prefix(before_album);
                let mut stmt = tx.prepare(
                    "SELECT id, relativePath FROM Albums
                     WHERE albumRoot = ?1 AND (relativePath = ?2 OR substr(relativePath, 1, length(?3)) = ?3)
                     ORDER BY LENGTH(relativePath) ASC",
                )?;
                let rows: Vec<(i64, String)> = stmt
                    .query_map(params![album_root_id, before_album, src_prefix], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(stmt);

                let actual_descendants = rows.len().saturating_sub(1);
                for (id, rel) in rows {
                    let new_rel = if rel == *before_album {
                        after_album.clone()
                    } else {
                        format!("{after_album}{}", &rel[before_album.len()..])
                    };
                    tx.execute(
                        "UPDATE Albums SET relativePath = ?1 WHERE id = ?2",
                        params![new_rel, id],
                    )?;
                }

                let live_root = resolve_root_path_by_id(tx, *album_root_id)?;
                committed.push(JournalOp::MoveAlbum {
                    album_id: *album_id,
                    album_root_id: *album_root_id,
                    before_album: before_album.clone(),
                    after_album: after_album.clone(),
                    src_path: join_album_dir(&live_root, before_album)
                        .display()
                        .to_string(),
                    dst_path: join_album_dir(&live_root, after_album)
                        .display()
                        .to_string(),
                    descendant_count: actual_descendants,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::init_catalog;
    use rusqlite::TransactionBehavior;

    #[test]
    fn disk_plan_is_empty_reflects_dirs_and_renames() {
        let mut plan = DiskPlan::default();
        assert!(plan.is_empty());

        plan.dirs_to_create.push(PathBuf::from("sub"));
        assert!(!plan.is_empty());

        plan.dirs_to_create.clear();
        plan.renames.push(DiskRenameStep {
            src: PathBuf::from("a"),
            dst: PathBuf::from("b"),
        });
        assert!(!plan.is_empty());
    }

    #[test]
    fn order_disk_renames_skips_existing_stage_files_and_handles_multiple_cycles() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        let pid = std::process::id();
        // Pre-seed stage-0 on disk so next_stage_path must skip it and advance counter.
        let occupied_stage = dir.join(format!(".digikam-cli-stage-{pid}-0"));
        fs::write(&occupied_stage, b"leftover").unwrap();

        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let c = dir.join("c.png");
        let d = dir.join("d.png");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        fs::write(&c, b"C").unwrap();
        fs::write(&d, b"D").unwrap();

        let steps = vec![
            DiskRenameStep {
                src: a.clone(),
                dst: b.clone(),
            },
            DiskRenameStep {
                src: b.clone(),
                dst: a.clone(),
            },
            DiskRenameStep {
                src: c.clone(),
                dst: d.clone(),
            },
            DiskRenameStep {
                src: d.clone(),
                dst: c.clone(),
            },
        ];
        let ordered = order_disk_renames(steps).unwrap();
        assert!(
            ordered
                .iter()
                .all(|s| s.src != occupied_stage && s.dst != occupied_stage),
            "must never overwrite pre-existing stage file on disk"
        );
        let plan = DiskPlan {
            dirs_to_create: Vec::new(),
            renames: ordered,
        };
        let mut guard = execute_disk_plan(&plan).unwrap();
        guard.disarm();

        assert_eq!(fs::read(&a).unwrap(), b"B");
        assert_eq!(fs::read(&b).unwrap(), b"A");
        assert_eq!(fs::read(&c).unwrap(), b"D");
        assert_eq!(fs::read(&d).unwrap(), b"C");
        assert_eq!(fs::read(&occupied_stage).unwrap(), b"leftover");
    }

    #[test]
    fn apply_image_updates_topologically_skips_existing_tmp_names_in_db() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();

        let mut conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
             VALUES ('R', 0, 1, 'volumeid:?path=/tmp', '/', 2)",
            [],
        )
        .unwrap();
        let root_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO Albums (albumRoot, relativePath) VALUES (?1, '/a')",
            [root_id],
        )
        .unwrap();
        let album_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
             VALUES (?1, 'one.png', 1, 1, 10, 'h1')",
            [album_id],
        )
        .unwrap();
        let id1 = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
             VALUES (?1, 'two.png', 1, 1, 10, 'h2')",
            [album_id],
        )
        .unwrap();
        let id2 = conn.last_insert_rowid();

        // Pre-seed tmp_0 collisions for both IDs so tmp_counter must skip _0 and use _1.
        for id in [id1, id2] {
            conn.execute(
                "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
                 VALUES (?1, ?2, 1, 1, 10, 'htmp')",
                params![album_id, format!("__digikam_cli_tmp_{id}_0")],
            )
            .unwrap();
        }

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        apply_image_updates_topologically(
            &tx,
            vec![
                PendingDbImageUpdate {
                    item_id: id1,
                    cur_album: album_id,
                    cur_name: "one.png".to_string(),
                    dst_album: album_id,
                    dst_name: "two.png".to_string(),
                },
                PendingDbImageUpdate {
                    item_id: id2,
                    cur_album: album_id,
                    cur_name: "two.png".to_string(),
                    dst_album: album_id,
                    dst_name: "one.png".to_string(),
                },
            ],
        )
        .unwrap();
        tx.commit().unwrap();

        let name1: String = conn
            .query_row("SELECT name FROM Images WHERE id = ?1", [id1], |r| r.get(0))
            .unwrap();
        let name2: String = conn
            .query_row("SELECT name FROM Images WHERE id = ?1", [id2], |r| r.get(0))
            .unwrap();
        assert_eq!(name1, "two.png");
        assert_eq!(name2, "one.png");
    }

    #[cfg(unix)]
    #[test]
    fn execute_disk_plan_rolls_back_completed_renames_and_created_dirs_on_os_error() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let src1 = tmp.path().join("dir1/one.png");
        let ro_dir = tmp.path().join("dir2");
        let src2 = ro_dir.join("two.png");
        fs::create_dir_all(src1.parent().unwrap()).unwrap();
        fs::create_dir_all(&ro_dir).unwrap();
        fs::write(&src1, b"first").unwrap();
        fs::write(&src2, b"second").unwrap();

        let new_dir = tmp.path().join("Trash");
        let dst1 = new_dir.join("one.png");
        let dst2 = new_dir.join("two.png");

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let plan = DiskPlan {
            dirs_to_create: vec![new_dir.clone()],
            renames: vec![
                DiskRenameStep {
                    src: src1.clone(),
                    dst: dst1.clone(),
                },
                DiskRenameStep {
                    src: src2.clone(),
                    dst: dst2,
                },
            ],
        };
        let err = execute_disk_plan(&plan)
            .err()
            .expect("expected EACCES mid-batch");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.to_string().contains("Failed to move"));

        assert!(src1.is_file(), "one.png must be rolled back");
        assert!(src2.is_file());
        assert!(!dst1.exists());
        assert!(!new_dir.exists(), "newly created Trash dir must be removed");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dir_writable_rejects_readonly_0555_and_non_executable_0666_dirs() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let ro_dir = tmp.path().join("ro_0555");
        let nox_dir = tmp.path().join("nox_0666");
        let ok_dir = tmp.path().join("ok_0755");
        fs::create_dir_all(&ro_dir).unwrap();
        fs::create_dir_all(&nox_dir).unwrap();
        fs::create_dir_all(&ok_dir).unwrap();

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&nox_dir, fs::Permissions::from_mode(0o666)).unwrap();

        // Confirm Permissions::readonly() genuinely misses 0o666 on Unix.
        assert!(!fs::metadata(&nox_dir).unwrap().permissions().readonly());

        let ro_err = ensure_dir_writable(&ro_dir, "Destination").unwrap_err();
        let nox_err = ensure_dir_writable(&nox_dir, "Destination").unwrap_err();
        let ok_res = ensure_dir_writable(&ok_dir, "Destination");

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&nox_dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(ro_err, CliError::Io(_)), "got {ro_err:?}");
        assert!(matches!(nox_err, CliError::Io(_)), "got {nox_err:?}");
        assert!(ok_res.is_ok(), "0o755 dir must pass: {ok_res:?}");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_same_device_ids_accepts_equal_and_rejects_mismatch() {
        let src = Path::new("/mnt/a/album1");
        let dst = Path::new("/mnt/b/album2");
        assert!(ensure_same_device_ids(src, 42, dst, 42).is_ok());

        let err = ensure_same_device_ids(src, 42, dst, 99).unwrap_err();
        assert!(matches!(err, CliError::Io(_)), "got {err:?}");
        let msg = err.to_string();
        assert!(msg.contains("EXDEV"), "missing EXDEV in error: {msg}");
        assert!(
            msg.contains("42") && msg.contains("99"),
            "missing devs: {msg}"
        );
    }

    #[test]
    fn execute_disk_plan_interrupt_mid_batch_rolls_back_renames_and_created_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src_dir = tmp.path().join("src");
        let new_dir = tmp.path().join("new_album");
        fs::create_dir_all(&src_dir).unwrap();
        let src1 = src_dir.join("one.png");
        let src2 = src_dir.join("two.png");
        fs::write(&src1, b"one").unwrap();
        fs::write(&src2, b"two").unwrap();
        let dst1 = new_dir.join("one.png");
        let dst2 = new_dir.join("two.png");

        let plan = DiskPlan {
            dirs_to_create: vec![new_dir.clone()],
            renames: vec![
                DiskRenameStep {
                    src: src1.clone(),
                    dst: dst1.clone(),
                },
                DiskRenameStep {
                    src: src2.clone(),
                    dst: dst2.clone(),
                },
            ],
        };
        let interrupted = AtomicBool::new(false);
        let err = execute_disk_plan_inner(&plan, &interrupted, |moved| {
            if moved == 1 {
                interrupted.store(true, Ordering::Relaxed);
            }
        })
        .err()
        .expect("expected interrupted error after first rename");

        let msg = err.to_string();
        assert!(msg.contains("interrupted by signal"), "got: {msg}");
        assert!(msg.contains("rolled back 1 disk move(s)"), "got: {msg}");
        assert!(msg.contains("1 created dir(s)"), "got: {msg}");
        assert!(src1.is_file(), "one.png must be restored");
        assert!(src2.is_file(), "two.png must remain untouched");
        assert!(!dst1.exists());
        assert!(!dst2.exists());
        assert!(!new_dir.exists(), "created dir must be removed on rollback");
    }

    #[test]
    fn execute_disk_plan_pre_interrupted_creates_zero_dirs_and_moves_zero_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src_dir = tmp.path().join("src");
        let new_dir = tmp.path().join("never_created");
        fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("one.png");
        fs::write(&src, b"one").unwrap();
        let plan = DiskPlan {
            dirs_to_create: vec![new_dir.clone()],
            renames: vec![DiskRenameStep {
                src: src.clone(),
                dst: new_dir.join("one.png"),
            }],
        };

        let interrupted = AtomicBool::new(true);
        let err = execute_disk_plan_inner(&plan, &interrupted, |_| {})
            .err()
            .expect("expected immediate interrupt abort");
        assert!(err.to_string().contains("0 disk move(s)"), "got: {err}");
        assert!(
            !new_dir.exists(),
            "must not create directories after signal"
        );
        assert!(src.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn signal_interrupt_guard_installs_and_restores_sigint_and_sigterm_handlers() {
        fn current_handler(sig: libc::c_int) -> libc::sighandler_t {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::sigaction(sig, std::ptr::null(), &mut action) };
            assert_eq!(rc, 0, "sigaction query failed for signal {sig}");
            action.sa_sigaction
        }

        let before_int = current_handler(libc::SIGINT);
        let before_term = current_handler(libc::SIGTERM);
        let expected = handle_interrupt_signal as *const () as libc::sighandler_t;
        {
            let _outer = SignalInterruptGuard::install();
            {
                let _inner = SignalInterruptGuard::install();
                assert_eq!(current_handler(libc::SIGINT), expected);
                assert_eq!(current_handler(libc::SIGTERM), expected);
            }
            // Inner drop must keep handler active until outer guard drops.
            assert_eq!(current_handler(libc::SIGINT), expected);
        }
        assert_eq!(current_handler(libc::SIGINT), before_int);
        assert_eq!(current_handler(libc::SIGTERM), before_term);
    }

    #[cfg(unix)]
    #[test]
    fn execute_disk_plan_rolls_back_first_created_dir_when_second_mkdir_fails() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let src_dir = tmp.path().join("src");
        let ro_parent = tmp.path().join("ro_parent");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ro_parent).unwrap();
        let src_file = src_dir.join("one.png");
        fs::write(&src_file, b"one").unwrap();

        let ok_new_dir = tmp.path().join("first_created");
        let blocked_dir = ro_parent.join("blocked_child");

        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o555)).unwrap();
        let plan = DiskPlan {
            dirs_to_create: vec![ok_new_dir.clone(), blocked_dir.clone()],
            renames: vec![DiskRenameStep {
                src: src_file.clone(),
                dst: ok_new_dir.join("one.png"),
            }],
        };
        let err = execute_disk_plan(&plan)
            .err()
            .expect("expected mkdir failure on second dirs_to_create entry");
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o755)).unwrap();

        let msg = err.to_string();
        assert!(msg.contains("Failed to create directory"), "got: {msg}");
        assert!(
            !ok_new_dir.exists(),
            "earlier created directory must be removed on rollback"
        );
        assert!(!blocked_dir.exists());
        assert!(
            src_file.is_file(),
            "zero files must be moved when mkdir fails"
        );
    }
}
