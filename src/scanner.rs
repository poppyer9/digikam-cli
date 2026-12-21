use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use walkdir::{DirEntry, WalkDir};

use crate::error::CliError;
use crate::fingerprint::compute_unique_hash_v3_with_size;
use crate::metadata::exiftool::ExifToolWorker;
use crate::metadata::xmp::find_sidecar_path;
use crate::metadata::{
    detect_media_format, extract_native, overlay_sidecar, ExtractedMetadata, MetadataFallback,
    RAW_EXTENSIONS,
};
use crate::schema::seed::{COLOR_LABEL_TAGS, INTERNAL_TAGS_ROOT, PICK_LABEL_TAGS};
use crate::schema::{open_for_write, resolve_album_root_path, CaseSensitivity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFilter {
    Photos,
    Videos,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum ItemStatus {
    Visible = 1,
    Missing = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum ItemCategory {
    Image = 1,
    Video = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
enum CommentType {
    Comment = 1,
    Headline = 2,
    Title = 3,
}

const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "mpo", "jp2", "j2k", "jpx", "jpc", "pgx", "tif", "tiff", "png", "exr",
    "eps", "fit", "fts", "fits", "gif", "xbm", "xpm", "ppm", "pbm", "pgm", "pnm", "pic", "ico",
    "icns", "pgf", "bmp", "pcx", "tga", "sgi", "rgb", "rgba", "bw", "heic", "heif", "hif", "jxl",
    "avif", "wbmp", "webp", "psd", "psb", "xcf", "kra", "ora",
];

const VIDEO_EXTENSIONS: &[&str] = &[
    "mpeg", "mpg", "mpe", "mts", "vob", "avi", "divx", "wmv", "asf", "mp4", "3gp", "mov", "3g2",
    "m4v", "m2v", "mkv", "webm", "mng", "m2ts", "mxf", "ts",
];

const ALWAYS_IGNORED_NAMES: &[&str] = &[".dtrash", "@eaDir", ".@__thumb", ".DS_Store", "Thumbs.db"];

/// Number of items hashed/parsed per parallel chunk before committing to SQLite.
/// Keeps RAM bounded on low-memory NAS hosts and checkpoints progress for Ctrl-C resume.
const DEFAULT_SCAN_CHUNK_SIZE: usize = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressStyle {
    #[default]
    None,
    /// Interactive terminal: overwrites a single line with `\r\x1b[2K`.
    Tty,
    /// Non-TTY (`--progress always`): emits newline-delimited status lines.
    Plain,
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub db_path: PathBuf,
    pub root_path: PathBuf,
    pub media: MediaFilter,
    pub full_rescan: bool,
    pub no_exiftool: bool,
    pub exiftool_only: bool,
    pub prune_missing: bool,
    pub ignore_globs: Vec<String>,
    pub include_hidden: bool,
    pub jobs: Option<usize>,
    pub force: bool,
    pub progress: ProgressStyle,
}

struct ProgressReporter<'a> {
    stderr: &'a mut dyn Write,
    style: ProgressStyle,
    started: Instant,
    last_emit: Option<Instant>,
    line_active: bool,
}

impl<'a> ProgressReporter<'a> {
    fn new(stderr: &'a mut dyn Write, style: ProgressStyle) -> Self {
        Self {
            stderr,
            style,
            started: Instant::now(),
            last_emit: None,
            line_active: false,
        }
    }

    fn is_enabled(&self) -> bool {
        self.style != ProgressStyle::None
    }

    fn min_interval(&self) -> Duration {
        match self.style {
            ProgressStyle::None => Duration::MAX,
            ProgressStyle::Tty => Duration::from_millis(200),
            ProgressStyle::Plain => Duration::from_secs(2),
        }
    }

    fn emit(&mut self, message: &str, force: bool) {
        if !self.is_enabled() {
            return;
        }
        let now = Instant::now();
        if !force
            && self
                .last_emit
                .is_some_and(|prev| now.duration_since(prev) < self.min_interval())
        {
            return;
        }
        match self.style {
            ProgressStyle::None => {}
            ProgressStyle::Tty => {
                let _ = write!(self.stderr, "\r\x1b[2K{message}");
                let _ = self.stderr.flush();
                self.line_active = true;
            }
            ProgressStyle::Plain => {
                let _ = writeln!(self.stderr, "{message}");
                let _ = self.stderr.flush();
            }
        }
        self.last_emit = Some(now);
    }

    fn clear(&mut self) {
        if self.style == ProgressStyle::Tty && self.line_active {
            let _ = write!(self.stderr, "\r\x1b[2K");
            let _ = self.stderr.flush();
            self.line_active = false;
        }
    }

    fn emit_warning(&mut self, message: &str) {
        self.clear();
        let _ = writeln!(self.stderr, "{message}");
    }

    fn emit_discovery(&mut self, items: usize, albums: usize) {
        if !self.is_enabled() {
            return;
        }
        let msg = format!("Scanning: discovering... {items} items in {albums} albums");
        self.emit(&msg, false);
    }

    fn emit_counts(&mut self, counts: ScanProgressCounts, force: bool) {
        if !self.is_enabled() {
            return;
        }
        let msg = format_progress_line(counts, self.started.elapsed());
        self.emit(&msg, force);
    }
}

impl Drop for ProgressReporter<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Debug, Clone, Copy)]
struct ScanProgressCounts {
    done: usize,
    total: usize,
    added: usize,
    updated: usize,
    skipped: usize,
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_secs = secs % 60;
    if hours > 0 {
        format!("{hours}h{mins:02}m{rem_secs:02}s")
    } else if mins > 0 {
        format!("{mins}m{rem_secs:02}s")
    } else {
        format!("{rem_secs}s")
    }
}

fn format_progress_line(counts: ScanProgressCounts, elapsed: Duration) -> String {
    let pct = counts
        .done
        .saturating_mul(100)
        .checked_div(counts.total)
        .unwrap_or(100);
    let secs = elapsed.as_secs_f64();
    let rate = if secs >= 0.05 {
        counts.done as f64 / secs
    } else {
        0.0
    };
    format!(
        "Scanning: {}/{} ({pct}%) | +{} ~{} ={} | {rate:.1}/s | {}",
        counts.done,
        counts.total,
        counts.added,
        counts.updated,
        counts.skipped,
        format_duration(elapsed)
    )
}

fn check_discovery_interrupted(
    interrupted: &AtomicBool,
    progress: &mut ProgressReporter<'_>,
) -> Result<(), CliError> {
    if interrupted.load(Ordering::Relaxed) {
        progress.clear();
        return Err(CliError::Other(
            "Scan interrupted by signal during discovery; no Catalog changes committed."
                .to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub db_path: String,
    pub root_path: String,
    pub album_root_id: i64,
    pub albums_scanned: usize,
    pub items_added: usize,
    pub items_updated: usize,
    pub items_skipped: usize,
    pub items_obsoleted: usize,
    pub items_pruned: usize,
    pub exiftool_used: bool,
    pub warnings: usize,
}

#[derive(Debug, Clone)]
struct DiscoveredFile {
    abs_path: PathBuf,
    album_rel: String,
    name: String,
    category: ItemCategory,
    file_size: i64,
    mod_date: String,
    mod_epoch_secs: i64,
    fs_creation_date: String,
}

#[derive(Debug, Clone)]
struct ExistingItem {
    id: i64,
    status: i64,
    category: i64,
    mod_date: Option<String>,
    file_size: Option<i64>,
}

fn classify_extension(path: &Path) -> Option<ItemCategory> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) || RAW_EXTENSIONS.contains(&ext.as_str()) {
        Some(ItemCategory::Image)
    } else if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        Some(ItemCategory::Video)
    } else {
        None
    }
}

fn media_allowed(filter: MediaFilter, category: i64) -> bool {
    match filter {
        MediaFilter::All => true,
        MediaFilter::Photos => category == ItemCategory::Image as i64,
        MediaFilter::Videos => category == ItemCategory::Video as i64,
    }
}

fn build_globset(patterns: &[String]) -> Result<GlobSet, CliError> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat)
            .map_err(|e| CliError::Usage(format!("Invalid --ignore glob '{pat}': {e}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| CliError::Usage(format!("Failed to compile --ignore globs: {e}")))
}

fn should_skip_entry(
    entry: &DirEntry,
    root: &Path,
    include_hidden: bool,
    ignores: &GlobSet,
) -> bool {
    if entry.depth() == 0 {
        return false;
    }
    let name = entry.file_name().to_string_lossy();
    if ALWAYS_IGNORED_NAMES.contains(&name.as_ref()) {
        return true;
    }
    if !include_hidden && name.starts_with('.') {
        return true;
    }
    if !ignores.is_empty() {
        if ignores.is_match(name.as_ref()) {
            return true;
        }
        if let Ok(rel) = entry.path().strip_prefix(root) {
            let rel_str = rel.to_string_lossy();
            if ignores.is_match(rel_str.as_ref()) {
                return true;
            }
            if entry.file_type().is_dir() && ignores.is_match(format!("{rel_str}/")) {
                return true;
            }
        }
    }
    false
}

fn format_utc_iso(ts: SystemTime) -> (String, i64) {
    let dt: DateTime<Utc> = ts.into();
    (dt.format("%Y-%m-%dT%H:%M:%SZ").to_string(), dt.timestamp())
}

fn parse_iso_epoch_secs(raw: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return Some(naive.and_utc().timestamp());
    }
    None
}

fn modification_dates_match(stored: Option<&str>, current_secs: i64) -> bool {
    let Some(s) = stored else {
        return false;
    };
    let Some(stored_secs) = parse_iso_epoch_secs(s) else {
        return false;
    };
    (stored_secs - current_secs).abs() <= 1
}

fn relative_album_path(root: &Path, dir_path: &Path) -> String {
    match dir_path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => "/".to_string(),
        Ok(rel) => format!("/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => "/".to_string(),
    }
}

fn find_or_create_album_root(conn: &Connection, canon_root: &Path) -> Result<i64, CliError> {
    let mut stmt =
        conn.prepare("SELECT id, identifier, specificPath FROM AlbumRoots ORDER BY id")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;

    for row in rows {
        let (id, identifier, specific_path) = row?;
        if let Some(resolved) =
            resolve_album_root_path(identifier.as_deref(), specific_path.as_deref())
                .map(PathBuf::from)
        {
            let matches = fs::canonicalize(&resolved)
                .map(|c| c == canon_root)
                .unwrap_or(false)
                || resolved == canon_root;
            if matches {
                return Ok(id);
            }
        }
    }

    let label = canon_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".to_string());
    let identifier = format!("volumeid:?path={}", canon_root.display());
    let case_sensitivity = CaseSensitivity::default_for_os() as i64;

    conn.execute(
        "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
         VALUES (?1, 0, 1, ?2, '/', ?3)",
        params![label, identifier, case_sensitivity],
    )?;
    Ok(conn.last_insert_rowid())
}

fn discover_files(
    opts: &ScanOptions,
    canon_root: &Path,
    progress: &mut ProgressReporter<'_>,
    interrupted: &AtomicBool,
) -> Result<(Vec<DiscoveredFile>, BTreeMap<String, String>), CliError> {
    check_discovery_interrupted(interrupted, progress)?;

    let ignores = build_globset(&opts.ignore_globs)?;
    let mut files = Vec::new();
    let mut album_mtimes: BTreeMap<String, String> = BTreeMap::new();

    let walker = WalkDir::new(canon_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !should_skip_entry(e, canon_root, opts.include_hidden, &ignores));

    for entry in walker {
        check_discovery_interrupted(interrupted, progress)?;
        let entry = entry.map_err(|e| CliError::Other(format!("Walk error: {e}")))?;
        let path = entry.path();
        if entry.file_type().is_dir() {
            let meta = entry
                .metadata()
                .map_err(|e| CliError::Other(format!("Metadata error: {e}")))?;
            let (mod_str, _) = format_utc_iso(meta.modified()?);
            album_mtimes.insert(relative_album_path(canon_root, path), mod_str);
            progress.emit_discovery(files.len(), album_mtimes.len());
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(category) = classify_extension(path) else {
            continue;
        };
        if !media_allowed(opts.media, category as i64) {
            continue;
        }

        let meta = entry
            .metadata()
            .map_err(|e| CliError::Other(format!("Metadata error: {e}")))?;
        let mut effective_mtime = meta.modified()?;
        if let Some(sidecar) = find_sidecar_path(path) {
            if let Ok(sc_meta) = fs::metadata(&sidecar) {
                if let Ok(sc_mtime) = sc_meta.modified() {
                    if sc_mtime > effective_mtime {
                        effective_mtime = sc_mtime;
                    }
                }
            }
        }
        let (mod_date, mod_epoch_secs) = format_utc_iso(effective_mtime);
        let fs_creation_ts = match meta.created() {
            Ok(c) if c < meta.modified()? => c,
            _ => meta.modified()?,
        };
        let (fs_creation_date, _) = format_utc_iso(fs_creation_ts);
        let name = entry.file_name().to_string_lossy().into_owned();
        let album_rel = relative_album_path(canon_root, path.parent().unwrap_or(canon_root));

        files.push(DiscoveredFile {
            abs_path: path.to_path_buf(),
            album_rel,
            name,
            category,
            file_size: meta.len() as i64,
            mod_date,
            mod_epoch_secs,
            fs_creation_date,
        });
        progress.emit_discovery(files.len(), album_mtimes.len());
    }

    Ok((files, album_mtimes))
}

fn run_with_pool<T: Send>(jobs: Option<usize>, f: impl FnOnce() -> T + Send) -> T {
    if let Some(n) = jobs.filter(|&n| n > 0) {
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(n).build() {
            return pool.install(f);
        }
    }
    f()
}

fn get_or_create_tag_path(conn: &Connection, tag_path: &str) -> Result<Option<i64>, CliError> {
    let mut pid = 0i64;
    let mut found_any = false;
    for seg in tag_path.split('/').map(str::trim).filter(|s| !s.is_empty()) {
        found_any = true;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM Tags WHERE pid = ?1 AND name = ?2",
                params![pid, seg],
                |r| r.get(0),
            )
            .optional()?;
        pid = if let Some(id) = existing {
            id
        } else {
            conn.execute(
                "INSERT INTO Tags (pid, name) VALUES (?1, ?2)",
                params![pid, seg],
            )?;
            conn.last_insert_rowid()
        };
    }
    Ok(if found_any { Some(pid) } else { None })
}

fn find_internal_label_tag_id(conn: &Connection, name: &str) -> Result<Option<i64>, CliError> {
    let root_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM Tags WHERE pid = 0 AND name = ?1",
            [INTERNAL_TAGS_ROOT],
            |r| r.get(0),
        )
        .optional()?;
    let Some(rid) = root_id else {
        return Ok(None);
    };
    Ok(conn
        .query_row(
            "SELECT id FROM Tags WHERE pid = ?1 AND name = ?2",
            params![rid, name],
            |r| r.get(0),
        )
        .optional()?)
}

fn sync_exclusive_internal_label(
    conn: &Connection,
    image_id: i64,
    group_names: &[&str],
    selected_idx: Option<i64>,
) -> Result<(), CliError> {
    let Some(idx) = selected_idx else {
        return Ok(());
    };
    let Some(&target_name) = group_names.get(idx as usize) else {
        return Ok(());
    };
    for &name in group_names {
        if let Some(tid) = find_internal_label_tag_id(conn, name)? {
            conn.execute(
                "DELETE FROM ImageTags WHERE imageid = ?1 AND tagid = ?2",
                params![image_id, tid],
            )?;
        }
    }
    if let Some(tid) = find_internal_label_tag_id(conn, target_name)? {
        conn.execute(
            "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
            params![image_id, tid],
        )?;
    }
    Ok(())
}

fn persist_item_metadata(
    conn: &Connection,
    image_id: i64,
    file: &DiscoveredFile,
    meta: &ExtractedMetadata,
    is_update: bool,
) -> Result<(), CliError> {
    if is_update {
        for table in [
            "ImageMetadata",
            "VideoMetadata",
            "ImagePositions",
            "ImageComments",
            "ImageTags",
        ] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE imageid = ?1"),
                [image_id],
            )?;
        }
    }

    let creation = meta
        .creation_date
        .as_deref()
        .unwrap_or(&file.fs_creation_date);
    let orientation = meta.orientation.or(Some(1));

    conn.execute(
        "REPLACE INTO ImageInformation
            (imageid, rating, creationDate, digitizationDate, orientation, width, height, format)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            image_id,
            meta.rating,
            creation,
            meta.digitization_date,
            orientation,
            meta.width,
            meta.height,
            meta.format,
        ],
    )?;

    if meta.has_image_metadata() {
        conn.execute(
            "REPLACE INTO ImageMetadata
                (imageid, make, model, lens, aperture, focalLength, focalLength35,
                 exposureTime, exposureProgram, exposureMode, sensitivity, flash,
                 whiteBalance, meteringMode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                image_id,
                meta.make,
                meta.model,
                meta.lens,
                meta.aperture,
                meta.focal_length,
                meta.focal_length_35,
                meta.exposure_time,
                meta.exposure_program,
                meta.exposure_mode,
                meta.sensitivity,
                meta.flash,
                meta.white_balance,
                meta.metering_mode,
            ],
        )?;
    }

    if meta.has_video_metadata() {
        conn.execute(
            "REPLACE INTO VideoMetadata
                (imageid, aspectRatio, duration, frameRate, videoCodec, audioCompressor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                image_id,
                meta.aspect_ratio,
                meta.duration_ms,
                meta.frame_rate,
                meta.video_codec,
                meta.audio_compressor,
            ],
        )?;
    }

    if let (Some(lat), Some(lon)) = (meta.latitude_number, meta.longitude_number) {
        conn.execute(
            "REPLACE INTO ImagePositions
                (imageid, latitude, latitudeNumber, longitude, longitudeNumber, altitude)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                image_id,
                meta.latitude,
                lat,
                meta.longitude,
                lon,
                meta.altitude,
            ],
        )?;
    }

    for (ctype, text_opt) in [
        (CommentType::Comment, meta.comment.as_deref()),
        (CommentType::Headline, meta.headline.as_deref()),
        (CommentType::Title, meta.title.as_deref()),
    ] {
        if let Some(text) = text_opt {
            conn.execute(
                "INSERT OR REPLACE INTO ImageComments (imageid, type, language, author, comment)
                 VALUES (?1, ?2, 'x-default', '', ?3)",
                params![image_id, ctype as i64, text],
            )?;
        }
    }

    for tag_path in &meta.tag_paths {
        if let Some(tag_id) = get_or_create_tag_path(conn, tag_path)? {
            conn.execute(
                "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
                params![image_id, tag_id],
            )?;
        }
    }

    sync_exclusive_internal_label(conn, image_id, PICK_LABEL_TAGS, meta.pick_label)?;
    sync_exclusive_internal_label(conn, image_id, COLOR_LABEL_TAGS, meta.color_label)?;

    Ok(())
}

fn update_image_row(
    conn: &Connection,
    image_id: i64,
    file: &DiscoveredFile,
    hash: &str,
) -> Result<(), CliError> {
    conn.execute(
        "UPDATE Images
         SET status = ?1, category = ?2, modificationDate = ?3, fileSize = ?4, uniqueHash = ?5
         WHERE id = ?6",
        params![
            ItemStatus::Visible as i64,
            file.category as i64,
            file.mod_date,
            file.file_size,
            hash,
            image_id,
        ],
    )?;
    Ok(())
}

pub fn run_scan(opts: &ScanOptions, stderr: &mut dyn Write) -> Result<ScanReport, CliError> {
    let worker = ExifToolWorker::default();
    run_scan_with_fallback(opts, Some(&worker), stderr)
}

pub fn run_scan_with_fallback(
    opts: &ScanOptions,
    fallback: Option<&dyn MetadataFallback>,
    stderr: &mut dyn Write,
) -> Result<ScanReport, CliError> {
    let _signal_guard = crate::fs_ops::SignalInterruptGuard::install();
    run_scan_inner(
        opts,
        fallback,
        stderr,
        crate::fs_ops::interrupt_flag(),
        DEFAULT_SCAN_CHUNK_SIZE,
        |_| {},
    )
}

fn run_scan_inner(
    opts: &ScanOptions,
    fallback: Option<&dyn MetadataFallback>,
    stderr: &mut dyn Write,
    interrupted: &AtomicBool,
    chunk_size: usize,
    mut on_chunk_committed: impl FnMut(usize),
) -> Result<ScanReport, CliError> {
    if !opts.root_path.is_dir() {
        return Err(CliError::NotFound(format!(
            "Collection Root directory '{}' does not exist or is not a directory",
            opts.root_path.display()
        )));
    }
    if opts.exiftool_only && !fallback.is_some_and(|fb| fb.is_available()) {
        return Err(CliError::NotFound(
            "exiftool fallback is not available on PATH (--exiftool-only requested)".to_string(),
        ));
    }
    let canon_root = fs::canonicalize(&opts.root_path)?;

    let (mut conn, _) = open_for_write(&opts.db_path, opts.force)?;
    let mut progress = ProgressReporter::new(stderr, opts.progress);
    let (discovered, album_mtimes) = discover_files(opts, &canon_root, &mut progress, interrupted)?;
    check_discovery_interrupted(interrupted, &mut progress)?;

    let (album_root_id, album_ids, existing_items) = {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let album_root_id = find_or_create_album_root(&tx, &canon_root)?;

        let mut album_ids: HashMap<String, i64> = {
            let mut stmt =
                tx.prepare("SELECT id, relativePath FROM Albums WHERE albumRoot = ?1")?;
            let map = stmt
                .query_map([album_root_id], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, i64>(0)?))
                })?
                .collect::<Result<HashMap<_, _>, _>>()?;
            map
        };

        for (rel, mtime) in &album_mtimes {
            if let Some(&aid) = album_ids.get(rel) {
                tx.execute(
                    "UPDATE Albums SET modificationDate = ?1 WHERE id = ?2",
                    params![mtime, aid],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO Albums (albumRoot, relativePath, modificationDate) VALUES (?1, ?2, ?3)",
                    params![album_root_id, rel, mtime],
                )?;
                album_ids.insert(rel.clone(), tx.last_insert_rowid());
            }
        }

        let existing_items: HashMap<(i64, String), ExistingItem> = {
            let mut stmt = tx.prepare(
                "SELECT Images.id, Images.album, Images.name, Images.status, Images.category, Images.modificationDate, Images.fileSize
                 FROM Images
                 INNER JOIN Albums ON Albums.id = Images.album
                 WHERE Albums.albumRoot = ?1",
            )?;
            let map = stmt
                .query_map([album_root_id], |row| {
                    Ok((
                        (row.get::<_, i64>(1)?, row.get::<_, String>(2)?),
                        ExistingItem {
                            id: row.get(0)?,
                            status: row.get(3)?,
                            category: row.get(4)?,
                            mod_date: row.get(5)?,
                            file_size: row.get(6)?,
                        },
                    ))
                })?
                .collect::<Result<HashMap<_, _>, _>>()?;
            map
        };

        tx.commit()?;
        (album_root_id, album_ids, existing_items)
    };

    let mut to_process = Vec::new();
    let mut seen_keys = HashSet::new();
    let mut items_skipped = 0usize;

    for file in discovered {
        let album_id = *album_ids
            .get(&file.album_rel)
            .ok_or_else(|| CliError::Other(format!("Missing album '{}'", file.album_rel)))?;
        let key = (album_id, file.name.clone());
        seen_keys.insert(key.clone());
        let existing = existing_items.get(&key);

        let unchanged = existing.is_some_and(|ex| {
            ex.status == ItemStatus::Visible as i64
                && ex.file_size == Some(file.file_size)
                && modification_dates_match(ex.mod_date.as_deref(), file.mod_epoch_secs)
        });
        if !opts.full_rescan && unchanged {
            items_skipped += 1;
        } else {
            to_process.push((file, album_id, existing.map(|e| e.id)));
        }
    }

    struct ComputedItem {
        file: DiscoveredFile,
        album_id: i64,
        existing_id: Option<i64>,
        hash: String,
        meta: ExtractedMetadata,
        warning: Option<String>,
    }

    let exiftool_used = AtomicBool::new(false);
    let can_use_fallback = !opts.no_exiftool && fallback.is_some_and(|fb| fb.is_available());
    let total_to_process = to_process.len();

    if total_to_process > 0 {
        progress.emit_counts(
            ScanProgressCounts {
                done: 0,
                total: total_to_process,
                added: 0,
                updated: 0,
                skipped: items_skipped,
            },
            true,
        );
    }

    let mut items_added = 0usize;
    let mut items_updated = 0usize;
    let mut warnings = 0usize;
    let mut committed_processed = 0usize;
    let chunk_size = chunk_size.max(1);

    let mut iter = to_process.into_iter();
    loop {
        if interrupted.load(Ordering::Relaxed) {
            break;
        }
        let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }

        let in_chunk_done = AtomicUsize::new(0);
        let in_chunk_added = AtomicUsize::new(0);
        let in_chunk_updated = AtomicUsize::new(0);
        let computed: Vec<Result<Option<ComputedItem>, CliError>> = std::thread::scope(|scope| {
            let (tx_done, rx_done) = mpsc::channel();
            let exiftool_used_ref = &exiftool_used;
            let in_chunk_done_ref = &in_chunk_done;
            let in_chunk_added_ref = &in_chunk_added;
            let in_chunk_updated_ref = &in_chunk_updated;
            let handle = scope.spawn(move || {
                let res = run_with_pool(opts.jobs, || {
                    chunk
                        .into_par_iter()
                        .map(|(file, album_id, existing_id)| {
                            if interrupted.load(Ordering::Relaxed) {
                                return Ok(None);
                            }
                            let (hash, _) = match compute_unique_hash_v3_with_size(&file.abs_path) {
                                Ok(v) => v,
                                Err(_) if interrupted.load(Ordering::Relaxed) => return Ok(None),
                                Err(err) => return Err(err),
                            };
                            let is_video = file.category == ItemCategory::Video;
                            let mut warning = None;
                            let mut meta = if opts.exiftool_only {
                                let fb = fallback.expect("checked above");
                                exiftool_used_ref.store(true, Ordering::Relaxed);
                                let mut m = match fb.extract(&file.abs_path) {
                                    Ok(m) => m,
                                    Err(_) if interrupted.load(Ordering::Relaxed) => {
                                        return Ok(None);
                                    }
                                    Err(err) => return Err(err),
                                };
                                overlay_sidecar(&file.abs_path, &mut m);
                                m
                            } else {
                                let (mut native, parsed_native) =
                                    extract_native(&file.abs_path, is_video);
                                if !parsed_native && can_use_fallback {
                                    // Never commit incomplete metadata if interrupted before fallback runs.
                                    if interrupted.load(Ordering::Relaxed) {
                                        return Ok(None);
                                    }
                                    if let Some(fb) = fallback {
                                        exiftool_used_ref.store(true, Ordering::Relaxed);
                                        match fb.extract(&file.abs_path) {
                                            Ok(fb_meta) => {
                                                native.overlay(fb_meta);
                                                overlay_sidecar(&file.abs_path, &mut native);
                                            }
                                            Err(_) if interrupted.load(Ordering::Relaxed) => {
                                                return Ok(None);
                                            }
                                            Err(err) => {
                                                warning = Some(format!(
                                                    "warning: exiftool fallback failed for '{}': {err}",
                                                    file.abs_path.display()
                                                ));
                                            }
                                        }
                                    }
                                }
                                native
                            };
                            if meta.format.is_none() {
                                meta.format = detect_media_format(&file.abs_path, is_video);
                            }
                            in_chunk_done_ref.fetch_add(1, Ordering::Relaxed);
                            if existing_id.is_some() {
                                in_chunk_updated_ref.fetch_add(1, Ordering::Relaxed);
                            } else {
                                in_chunk_added_ref.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(Some(ComputedItem {
                                file,
                                album_id,
                                existing_id,
                                hash,
                                meta,
                                warning,
                            }))
                        })
                        .collect()
                });
                let _ = tx_done.send(());
                res
            });

            loop {
                match rx_done.recv_timeout(Duration::from_millis(200)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if progress.is_enabled() {
                            if interrupted.load(Ordering::Relaxed) {
                                progress.emit(
                                    "Scanning: interrupting, saving completed items...",
                                    false,
                                );
                            } else {
                                progress.emit_counts(
                                    ScanProgressCounts {
                                        done: committed_processed
                                            + in_chunk_done.load(Ordering::Relaxed),
                                        total: total_to_process,
                                        added: items_added + in_chunk_added.load(Ordering::Relaxed),
                                        updated: items_updated
                                            + in_chunk_updated.load(Ordering::Relaxed),
                                        skipped: items_skipped,
                                    },
                                    false,
                                );
                            }
                        }
                    }
                }
            }

            handle.join().expect("scanner worker thread panicked")
        });

        let mut ready = Vec::with_capacity(computed.len());
        let mut first_err: Option<CliError> = None;
        for res in computed {
            match res {
                Ok(Some(item)) => ready.push(item),
                Ok(None) => {}
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        if let Some(err) = first_err {
            if !interrupted.load(Ordering::Relaxed) {
                progress.clear();
                return Err(err);
            }
        }

        if !ready.is_empty() {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut chunk_added = 0usize;
            let mut chunk_updated = 0usize;
            let mut chunk_warnings = Vec::new();

            for item in &ready {
                if let Some(w) = &item.warning {
                    chunk_warnings.push(w.as_str());
                }

                let (image_id, is_update) = if let Some(id) = item.existing_id {
                    update_image_row(&tx, id, &item.file, &item.hash)?;
                    chunk_updated += 1;
                    (id, true)
                } else {
                    let check_existing: Option<i64> = tx
                        .query_row(
                            "SELECT id FROM Images WHERE album = ?1 AND name = ?2",
                            params![item.album_id, item.file.name],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(id) = check_existing {
                        update_image_row(&tx, id, &item.file, &item.hash)?;
                        chunk_updated += 1;
                        (id, true)
                    } else {
                        tx.execute(
                            "INSERT INTO Images (album, name, status, category, modificationDate, fileSize, uniqueHash)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![
                                item.album_id,
                                item.file.name,
                                ItemStatus::Visible as i64,
                                item.file.category as i64,
                                item.file.mod_date,
                                item.file.file_size,
                                item.hash,
                            ],
                        )?;
                        chunk_added += 1;
                        (tx.last_insert_rowid(), false)
                    }
                };

                persist_item_metadata(&tx, image_id, &item.file, &item.meta, is_update)?;
            }

            tx.commit()?;
            for w in chunk_warnings {
                progress.emit_warning(w);
                warnings += 1;
            }
            items_added += chunk_added;
            items_updated += chunk_updated;
            committed_processed += ready.len();
            on_chunk_committed(committed_processed);

            progress.emit_counts(
                ScanProgressCounts {
                    done: committed_processed,
                    total: total_to_process,
                    added: items_added,
                    updated: items_updated,
                    skipped: items_skipped,
                },
                false,
            );
        }
    }

    if interrupted.load(Ordering::Relaxed) {
        progress.emit_counts(
            ScanProgressCounts {
                done: committed_processed,
                total: total_to_process,
                added: items_added,
                updated: items_updated,
                skipped: items_skipped,
            },
            true,
        );
        progress.clear();
        let saved = items_added + items_updated;
        let remaining = total_to_process.saturating_sub(committed_processed);
        return Err(CliError::Other(format!(
            "Scan interrupted by signal; saved {saved} item(s) (+{items_added} added, ~{items_updated} updated, ={items_skipped} skipped, {remaining} remaining). Re-run `scan` to resume."
        )));
    }

    let mut items_obsoleted = 0usize;
    let mut items_pruned = 0usize;
    let missing_ids: Vec<(i64, bool)> = existing_items
        .iter()
        .filter_map(|(key, existing)| {
            if !seen_keys.contains(key) && media_allowed(opts.media, existing.category) {
                if opts.prune_missing {
                    Some((existing.id, true))
                } else if existing.status != ItemStatus::Missing as i64 {
                    Some((existing.id, false))
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect();

    if !missing_ids.is_empty() {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, prune) in missing_ids {
            if prune {
                tx.execute("DELETE FROM Images WHERE id = ?1", [id])?;
                items_pruned += 1;
            } else {
                tx.execute(
                    "UPDATE Images SET status = ?1 WHERE id = ?2",
                    params![ItemStatus::Missing as i64, id],
                )?;
                items_obsoleted += 1;
            }
        }
        tx.commit()?;
    }

    progress.emit_counts(
        ScanProgressCounts {
            done: total_to_process,
            total: total_to_process,
            added: items_added,
            updated: items_updated,
            skipped: items_skipped,
        },
        true,
    );
    progress.clear();

    Ok(ScanReport {
        db_path: opts.db_path.display().to_string(),
        root_path: canon_root.display().to_string(),
        album_root_id,
        albums_scanned: album_mtimes.len(),
        items_added,
        items_updated,
        items_skipped,
        items_obsoleted,
        items_pruned,
        exiftool_used: exiftool_used.load(Ordering::Relaxed),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::run_doctor;
    use crate::schema::init_catalog;
    use tempfile::TempDir;

    fn minimal_png() -> Vec<u8> {
        vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ]
    }

    fn test_opts(db_path: PathBuf, root_path: PathBuf) -> ScanOptions {
        ScanOptions {
            db_path,
            root_path,
            media: MediaFilter::All,
            full_rescan: false,
            no_exiftool: true,
            exiftool_only: false,
            prune_missing: false,
            ignore_globs: Vec::new(),
            include_hidden: false,
            jobs: Some(1),
            force: false,
            progress: ProgressStyle::Plain,
        }
    }

    #[test]
    fn scan_interrupt_during_discovery_makes_zero_catalog_changes() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.png"), minimal_png()).unwrap();

        let interrupted = AtomicBool::new(true);
        let mut stderr = Vec::new();
        let err = run_scan_inner(
            &test_opts(db.clone(), root),
            None,
            &mut stderr,
            &interrupted,
            3,
            |_| {},
        )
        .expect_err("expected interrupt error");
        let msg = err.to_string();
        assert!(
            msg.contains("interrupted by signal"),
            "unexpected error: {msg}"
        );

        let conn = Connection::open(&db).unwrap();
        let roots: i64 = conn
            .query_row("SELECT COUNT(*) FROM AlbumRoots", [], |r| r.get(0))
            .unwrap();
        let images: i64 = conn
            .query_row("SELECT COUNT(*) FROM Images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(roots, 0);
        assert_eq!(images, 0);
    }

    #[test]
    fn scan_interrupt_mid_batch_commits_completed_chunks_skips_obsolete_and_resumes_cleanly() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();

        // Seed one existing item and scan it first, then delete it from disk so we can verify
        // an interrupted scan does NOT prematurely obsolete/prune missing items.
        fs::write(root.join("gone.png"), minimal_png()).unwrap();
        let mut sink = Vec::new();
        let seed_report = run_scan(&test_opts(db.clone(), root.clone()), &mut sink).unwrap();
        assert_eq!(seed_report.items_added, 1);
        fs::remove_file(root.join("gone.png")).unwrap();

        // Add 10 new items on disk.
        for i in 0..10 {
            let mut bytes = minimal_png();
            bytes.extend_from_slice(format!("pad-{i}").as_bytes());
            fs::write(root.join(format!("img_{i:02}.png")), bytes).unwrap();
        }

        // Interrupt right after chunk 1 (3 items) commits.
        let interrupted = AtomicBool::new(false);
        let mut stderr = Vec::new();
        let err = run_scan_inner(
            &test_opts(db.clone(), root.clone()),
            None,
            &mut stderr,
            &interrupted,
            3,
            |committed_so_far| {
                if committed_so_far >= 3 {
                    interrupted.store(true, Ordering::Relaxed);
                }
            },
        )
        .expect_err("expected interrupted scan error");
        let msg = err.to_string();
        assert!(
            msg.contains("interrupted by signal") && msg.contains("resume"),
            "unexpected interrupt message: {msg}"
        );

        let conn = Connection::open(&db).unwrap();
        let visible_new: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM Images WHERE name LIKE 'img_%' AND status = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(visible_new, 3, "first chunk should remain committed");

        let gone_status: i64 = conn
            .query_row(
                "SELECT status FROM Images WHERE name = 'gone.png'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            gone_status,
            ItemStatus::Visible as i64,
            "interrupted scan must not obsolete missing items"
        );

        let mut doc_err = Vec::new();
        let doc = run_doctor(&db, &mut doc_err).unwrap();
        assert!(doc.healthy && doc.integrity_ok);

        // Resume by re-running normal scan: the 3 committed items are skipped, remaining 7 added,
        // and gone.png is now properly marked obsolete.
        let mut resume_err = Vec::new();
        let resumed = run_scan(&test_opts(db.clone(), root), &mut resume_err).unwrap();
        assert_eq!(resumed.items_skipped, 3);
        assert_eq!(resumed.items_added, 7);
        assert_eq!(resumed.items_obsoleted, 1);

        let doc = run_doctor(&db, &mut doc_err).unwrap();
        assert!(doc.healthy && doc.integrity_ok);
    }

    #[test]
    fn scan_interrupt_during_exiftool_fallback_saves_completed_items_in_chunk() {
        struct InterruptingFallback<'a> {
            calls: AtomicUsize,
            interrupted: &'a AtomicBool,
        }

        impl MetadataFallback for InterruptingFallback<'_> {
            fn is_available(&self) -> bool {
                true
            }

            fn extract(&self, _path: &Path) -> Result<ExtractedMetadata, CliError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if n >= 3 {
                    // Simulate child exiftool dying from process-group SIGINT on the 3rd item.
                    self.interrupted.store(true, Ordering::Relaxed);
                    return Err(CliError::Other("exiftool terminated by SIGINT".to_string()));
                }
                Ok(ExtractedMetadata {
                    make: Some("TestCam".to_string()),
                    ..ExtractedMetadata::default()
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();
        let root = tmp.path().join("raws");
        fs::create_dir_all(&root).unwrap();
        for i in 0..5 {
            fs::write(root.join(format!("shot_{i}.cr2")), format!("raw-{i}")).unwrap();
        }

        let interrupted = AtomicBool::new(false);
        let fb = InterruptingFallback {
            calls: AtomicUsize::new(0),
            interrupted: &interrupted,
        };
        let mut opts = test_opts(db.clone(), root);
        opts.no_exiftool = false;
        opts.exiftool_only = true;

        let mut stderr = Vec::new();
        let err = run_scan_inner(&opts, Some(&fb), &mut stderr, &interrupted, 5, |_| {})
            .expect_err("expected interrupt error");
        let msg = err.to_string();
        assert!(
            msg.contains("saved 2 item(s)") && msg.contains("resume"),
            "expected 2 completed items saved before interrupt, got: {msg}"
        );

        let conn = Connection::open(&db).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM Images WHERE status = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn scan_progress_noop_emits_single_line_and_tty_reporter_clears_on_drop() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("digikam4.db");
        init_catalog(&db, false).unwrap();
        let root = tmp.path().join("empty");
        fs::create_dir_all(&root).unwrap();

        let mut stderr = Vec::new();
        let report = run_scan(&test_opts(db, root), &mut stderr).unwrap();
        assert_eq!(report.items_added, 0);
        let text = String::from_utf8(stderr).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("0/0 (100%)")).collect();
        assert_eq!(lines.len(), 1, "expected single 0/0 line, got: {text:?}");

        let mut tty_buf = Vec::new();
        {
            let mut reporter = ProgressReporter::new(&mut tty_buf, ProgressStyle::Tty);
            reporter.emit("Scanning: 1/2 (50%)", true);
        }
        let tty_text = String::from_utf8(tty_buf).unwrap();
        assert!(
            tty_text.ends_with("\r\x1b[2K"),
            "ProgressReporter Drop must clear active TTY line, got: {tty_text:?}"
        );
    }
}
