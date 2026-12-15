use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use walkdir::{DirEntry, WalkDir};

use crate::cli::MediaFilter;
use crate::error::CliError;
use crate::fingerprint::compute_unique_hash_v3_with_size;
use crate::metadata::exiftool::ExifToolWorker;
use crate::metadata::xmp::{find_sidecar_path, parse_xmp_file};
use crate::metadata::{extract_native, ExtractedMetadata, MetadataFallback};
use crate::schema::open_for_write;
use crate::schema::seed::{COLOR_LABEL_TAGS, INTERNAL_TAGS_ROOT, PICK_LABEL_TAGS};

pub const ITEM_STATUS_VISIBLE: i64 = 1;
pub const ITEM_STATUS_MISSING: i64 = 3;
pub const CATEGORY_IMAGE: i64 = 1;
pub const CATEGORY_VIDEO: i64 = 2;

const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "mpo", "jp2", "j2k", "jpx", "jpc", "pgx", "tif", "tiff", "png", "exr",
    "eps", "fit", "fts", "fits", "gif", "xbm", "xpm", "ppm", "pbm", "pgm", "pnm", "pic", "ico",
    "icns", "pgf", "bmp", "pcx", "tga", "sgi", "rgb", "rgba", "bw", "heic", "heif", "hif", "jxl",
    "avif", "wbmp", "webp", "psd", "psb", "xcf", "kra", "ora", "dng", "cr2", "cr3", "nef", "nrw",
    "arw", "srf", "sr2", "orf", "rw2", "pef", "raf", "raw", "srw", "3fr", "fff", "mrw", "erf",
    "kdc", "dcr", "rwl", "iiq", "x3f",
];

const VIDEO_EXTENSIONS: &[&str] = &[
    "mpeg", "mpg", "mpe", "mts", "vob", "avi", "divx", "wmv", "asf", "mp4", "3gp", "mov", "3g2",
    "m4v", "m2v", "mkv", "webm", "mng", "m2ts", "mxf", "ts",
];

const ALWAYS_IGNORED_NAMES: &[&str] = &[
    ".dtrash",
    "@eaDir",
    ".@__thumb",
    "Photos Library.photoslibrary",
    ".DS_Store",
    "Thumbs.db",
];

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
    category: i64,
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

fn classify_extension(path: &Path) -> Option<i64> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        Some(CATEGORY_IMAGE)
    } else if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        Some(CATEGORY_VIDEO)
    } else {
        None
    }
}

fn media_allowed(filter: MediaFilter, category: i64) -> bool {
    match filter {
        MediaFilter::All => true,
        MediaFilter::Photos => category == CATEGORY_IMAGE,
        MediaFilter::Videos => category == CATEGORY_VIDEO,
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

fn relative_album_path(root: &Path, file_path: &Path) -> String {
    let parent = file_path.parent().unwrap_or(root);
    match parent.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => "/".to_string(),
        Ok(rel) => format!("/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => "/".to_string(),
    }
}

fn extract_query_param(identifier: &str, key: &str) -> Option<String> {
    let (_, query) = identifier.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn resolve_root_path_from_row(identifier: Option<&str>, specific_path: Option<&str>) -> Option<PathBuf> {
    let ident = identifier?;
    let base = extract_query_param(ident, "mountpath")
        .or_else(|| extract_query_param(ident, "path"))?;
    let sub = specific_path.unwrap_or("");
    let joined = if sub.is_empty() || sub == "/" {
        base
    } else {
        format!("{}/{}", base.trim_end_matches('/'), sub.trim_start_matches('/'))
    };
    Some(PathBuf::from(joined))
}

fn find_or_create_album_root(conn: &Connection, canon_root: &Path) -> Result<i64, CliError> {
    let mut stmt = conn.prepare("SELECT id, identifier, specificPath FROM AlbumRoots ORDER BY id")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;

    for row in rows {
        let (id, identifier, specific_path) = row?;
        if let Some(resolved) = resolve_root_path_from_row(identifier.as_deref(), specific_path.as_deref()) {
            let matches = fs::canonicalize(&resolved).map(|c| c == canon_root).unwrap_or(false)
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
    let case_sensitivity = if cfg!(target_os = "macos") { 0 } else { 1 };

    conn.execute(
        "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
         VALUES (?1, 0, 1, ?2, '/', ?3)",
        params![label, identifier, case_sensitivity],
    )?;
    Ok(conn.last_insert_rowid())
}

fn discover_files(opts: &ScanOptions, canon_root: &Path) -> Result<(Vec<DiscoveredFile>, BTreeMap<String, String>), CliError> {
    let ignores = build_globset(&opts.ignore_globs)?;
    let mut files = Vec::new();
    let mut album_mtimes: BTreeMap<String, String> = BTreeMap::new();

    let walker = WalkDir::new(canon_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !should_skip_entry(e, canon_root, opts.include_hidden, &ignores));

    for entry in walker {
        let entry = entry.map_err(|e| CliError::Other(format!("Walk error: {e}")))?;
        let path = entry.path();
        if entry.file_type().is_dir() {
            let rel = match path.strip_prefix(canon_root) {
                Ok(r) if r.as_os_str().is_empty() => "/".to_string(),
                Ok(r) => format!("/{}", r.to_string_lossy().replace('\\', "/")),
                Err(_) => "/".to_string(),
            };
            let meta = entry.metadata().map_err(|e| CliError::Other(format!("Metadata error: {e}")))?;
            let (mod_str, _) = format_utc_iso(meta.modified()?);
            album_mtimes.insert(rel, mod_str);
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(category) = classify_extension(path) else {
            continue;
        };
        if !media_allowed(opts.media, category) {
            continue;
        }

        let meta = entry.metadata().map_err(|e| CliError::Other(format!("Metadata error: {e}")))?;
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
        let album_rel = relative_album_path(canon_root, path);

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

fn persist_item_metadata(
    conn: &Connection,
    image_id: i64,
    file: &DiscoveredFile,
    meta: &ExtractedMetadata,
) -> Result<(), CliError> {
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
                (imageid, aspectRatio, audioBitRate, audioChannelType, audioCompressor, duration, frameRate, videoCodec)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                image_id,
                meta.aspect_ratio,
                meta.audio_bit_rate,
                meta.audio_channel_type,
                meta.audio_compressor,
                meta.duration_ms,
                meta.frame_rate,
                meta.video_codec,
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
        (1i64, meta.comment.as_deref()),
        (2i64, meta.headline.as_deref()),
        (3i64, meta.title.as_deref()),
    ] {
        if let Some(text) = text_opt {
            conn.execute(
                "INSERT OR REPLACE INTO ImageComments (imageid, type, language, author, comment)
                 VALUES (?1, ?2, 'x-default', '', ?3)",
                params![image_id, ctype, text],
            )?;
        }
    }

    for kw in &meta.keywords {
        if let Some(tag_id) = get_or_create_tag_path(conn, kw)? {
            conn.execute(
                "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
                params![image_id, tag_id],
            )?;
        }
    }

    if let Some(pick) = meta.pick_label {
        if let Some(&name) = PICK_LABEL_TAGS.get(pick as usize) {
            // Clear any previous Pick Label internal tag on this image before assigning.
            for old_name in PICK_LABEL_TAGS {
                if let Some(old_id) = find_internal_label_tag_id(conn, old_name)? {
                    conn.execute(
                        "DELETE FROM ImageTags WHERE imageid = ?1 AND tagid = ?2",
                        params![image_id, old_id],
                    )?;
                }
            }
            if let Some(tag_id) = find_internal_label_tag_id(conn, name)? {
                conn.execute(
                    "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
                    params![image_id, tag_id],
                )?;
            }
        }
    }

    if let Some(color) = meta.color_label {
        if let Some(&name) = COLOR_LABEL_TAGS.get(color as usize) {
            for old_name in COLOR_LABEL_TAGS {
                if let Some(old_id) = find_internal_label_tag_id(conn, old_name)? {
                    conn.execute(
                        "DELETE FROM ImageTags WHERE imageid = ?1 AND tagid = ?2",
                        params![image_id, old_id],
                    )?;
                }
            }
            if let Some(tag_id) = find_internal_label_tag_id(conn, name)? {
                conn.execute(
                    "INSERT OR IGNORE INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
                    params![image_id, tag_id],
                )?;
            }
        }
    }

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
    let (discovered, album_mtimes) = discover_files(opts, &canon_root)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let album_root_id = find_or_create_album_root(&tx, &canon_root)?;

    let mut album_ids: HashMap<String, i64> = {
        let mut stmt = tx.prepare("SELECT id, relativePath FROM Albums WHERE albumRoot = ?1")?;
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
            ex.status == ITEM_STATUS_VISIBLE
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

    let computed: Vec<Result<ComputedItem, CliError>> = run_with_pool(opts.jobs, || {
        to_process
            .into_par_iter()
            .map(|(file, album_id, existing_id)| {
                let (hash, _) = compute_unique_hash_v3_with_size(&file.abs_path)?;
                let mut warning = None;
                let mut meta = if opts.exiftool_only {
                    let fb = fallback.expect("checked above");
                    exiftool_used.store(true, Ordering::Relaxed);
                    let mut m = fb.extract(&file.abs_path)?;
                    if let Some(sidecar) = find_sidecar_path(&file.abs_path) {
                        if let Ok(xmp_meta) = parse_xmp_file(&sidecar) {
                            m.overlay(xmp_meta);
                        }
                    }
                    m
                } else {
                    let (mut native, parsed_native) =
                        extract_native(&file.abs_path, file.category == CATEGORY_VIDEO);
                    if !parsed_native && can_use_fallback {
                        if let Some(fb) = fallback {
                            exiftool_used.store(true, Ordering::Relaxed);
                            match fb.extract(&file.abs_path) {
                                Ok(fb_meta) => {
                                    native.overlay(fb_meta);
                                    if let Some(sidecar) = find_sidecar_path(&file.abs_path) {
                                        if let Ok(xmp_meta) = parse_xmp_file(&sidecar) {
                                            native.overlay(xmp_meta);
                                        }
                                    }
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
                    meta.format = file
                        .abs_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_uppercase());
                }
                Ok(ComputedItem {
                    file,
                    album_id,
                    existing_id,
                    hash,
                    meta,
                    warning,
                })
            })
            .collect()
    });

    let mut items_added = 0usize;
    let mut items_updated = 0usize;
    let warnings = AtomicUsize::new(0);

    for res in computed {
        let item = res?;
        if let Some(w) = &item.warning {
            let _ = writeln!(stderr, "{w}");
            warnings.fetch_add(1, Ordering::Relaxed);
        }
        let image_id = if let Some(id) = item.existing_id {
            tx.execute(
                "UPDATE Images
                 SET status = ?1, category = ?2, modificationDate = ?3, fileSize = ?4, uniqueHash = ?5
                 WHERE id = ?6",
                params![
                    ITEM_STATUS_VISIBLE,
                    item.file.category,
                    item.file.mod_date,
                    item.file.file_size,
                    item.hash,
                    id,
                ],
            )?;
            items_updated += 1;
            id
        } else {
            let check_existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM Images WHERE album = ?1 AND name = ?2",
                    params![item.album_id, item.file.name],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = check_existing {
                tx.execute(
                    "UPDATE Images
                     SET status = ?1, category = ?2, modificationDate = ?3, fileSize = ?4, uniqueHash = ?5
                     WHERE id = ?6",
                    params![
                        ITEM_STATUS_VISIBLE,
                        item.file.category,
                        item.file.mod_date,
                        item.file.file_size,
                        item.hash,
                        id,
                    ],
                )?;
                items_updated += 1;
                id
            } else {
                tx.execute(
                    "INSERT INTO Images (album, name, status, category, modificationDate, fileSize, uniqueHash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        item.album_id,
                        item.file.name,
                        ITEM_STATUS_VISIBLE,
                        item.file.category,
                        item.file.mod_date,
                        item.file.file_size,
                        item.hash,
                    ],
                )?;
                items_added += 1;
                tx.last_insert_rowid()
            }
        };

        persist_item_metadata(&tx, image_id, &item.file, &item.meta)?;
    }

    let mut items_obsoleted = 0usize;
    let mut items_pruned = 0usize;
    for (key, existing) in &existing_items {
        if !seen_keys.contains(key) && media_allowed(opts.media, existing.category) {
            if opts.prune_missing {
                tx.execute("DELETE FROM Images WHERE id = ?1", [existing.id])?;
                items_pruned += 1;
            } else if existing.status != ITEM_STATUS_MISSING {
                tx.execute(
                    "UPDATE Images SET status = ?1 WHERE id = ?2",
                    params![ITEM_STATUS_MISSING, existing.id],
                )?;
                items_obsoleted += 1;
            }
        }
    }

    tx.commit()?;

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
        warnings: warnings.load(Ordering::Relaxed),
    })
}
