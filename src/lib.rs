pub mod backup;
pub mod cli;
pub mod doctor;
pub mod error;
pub mod fingerprint;
pub mod metadata;
pub mod output;
pub mod scanner;
pub mod schema;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;

use clap::Parser;
use serde::Serialize;

use crate::cli::{Cli, Command};
use crate::error::{exit_code, CliError};
use crate::output::{write_output, OutputFormat};

#[derive(Serialize)]
struct JsonError {
    error: String,
    exit_code: i32,
}

pub fn run<I, T, R, W1, W2>(args: I, _stdin: R, mut stdout: W1, mut stderr: W2) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
    R: Read,
    W1: Write,
    W2: Write,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let wants_json = raw_args
        .iter()
        .any(|a| a == "--json" || a == "--ndjson");

    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code();
            if code == 0 {
                let _ = write!(stdout, "{err}");
            } else if wants_json {
                let payload = JsonError {
                    error: err.to_string(),
                    exit_code: code,
                };
                let _ = serde_json::to_writer(&mut stderr, &payload);
                let _ = writeln!(stderr);
            } else {
                let _ = write!(stderr, "{err}");
            }
            return code;
        }
    };

    let format = cli.output_format();
    let result = dispatch(&cli, format, &mut stdout, &mut stderr);

    match result {
        Ok(()) => exit_code::OK,
        Err(err) => {
            let code = err.exit_code();
            if matches!(format, OutputFormat::Json | OutputFormat::Ndjson) {
                let payload = JsonError {
                    error: err.to_string(),
                    exit_code: code,
                };
                let _ = serde_json::to_writer(&mut stderr, &payload);
                let _ = writeln!(stderr);
            } else {
                let _ = writeln!(stderr, "error: {err}");
            }
            code
        }
    }
}

fn require_db_path(cli: &Cli) -> Result<PathBuf, CliError> {
    cli.db.clone().ok_or_else(|| {
        CliError::Usage("Missing Catalog path: pass --db <PATH> or set DIGIKAM_DB".to_string())
    })
}

fn dispatch(
    cli: &Cli,
    format: OutputFormat,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<(), CliError> {
    match &cli.command {
        Command::Init { db_path } => {
            let target = db_path
                .clone()
                .or_else(|| cli.db.clone())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Missing database path: pass `init <DB_PATH>` or `--db <PATH>`".to_string(),
                    )
                })?;
            let report = schema::init_catalog(&target, cli.force)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(
                    out,
                    "Initialized digiKam v{} Catalog at {} (WAL: {}, tables: {}, indexes: {}, triggers: {}, internal tags: {})",
                    report.schema_version,
                    report.db_path,
                    report.journal_mode,
                    report.tables_created,
                    report.indexes_created,
                    report.triggers_created,
                    report.internal_tags_seeded,
                )
            })?;
            Ok(())
        }
        Command::Backup { dest_path } => {
            let db_path = require_db_path(cli)?;
            let report = backup::run_backup(&db_path, dest_path, cli.force, stderr)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(
                    out,
                    "Backed up {} -> {} ({} bytes, integrity: {})",
                    report.source_db,
                    report.dest_path,
                    report.bytes,
                    if report.integrity_ok { "ok" } else { "failed" }
                )
            })?;
            Ok(())
        }
        Command::Doctor => {
            let db_path = require_db_path(cli)?;
            let report = doctor::run_doctor(&db_path, stderr)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(out, "Catalog: {}", report.db_path)?;
                writeln!(
                    out,
                    "Status:  {}",
                    if report.healthy { "HEALTHY" } else { "ISSUES FOUND" }
                )?;
                writeln!(
                    out,
                    "Integrity: {} | Schema: v{} (required v{}, uniqueHash v{}) | WAL: {} ({} bytes)",
                    if report.integrity_ok { "ok" } else { "FAILED" },
                    report
                        .schema_version
                        .map_or_else(|| "missing".to_string(), |v| v.to_string()),
                    report
                        .schema_required_version
                        .map_or_else(|| "missing".to_string(), |v| v.to_string()),
                    report
                        .unique_hash_version
                        .map_or_else(|| "missing".to_string(), |v| v.to_string()),
                    report.wal.journal_mode,
                    report.wal.wal_bytes,
                )?;
                writeln!(
                    out,
                    "Orphans: albums={}, images={}, image_tags={}, child_rows={}",
                    report.orphans.albums_without_root,
                    report.orphans.images_without_album,
                    report.orphans.image_tags_without_image
                        + report.orphans.image_tags_without_tag,
                    report.orphans.child_rows_without_image,
                )?;
                writeln!(
                    out,
                    "Duplicates: {} groups ({} items)",
                    report.duplicates.duplicate_groups, report.duplicates.duplicate_items
                )?;
                Ok(())
            })?;
            if !report.integrity_ok {
                return Err(CliError::IntegrityFailed(
                    report.integrity_messages.join("; "),
                ));
            }
            Ok(())
        }
        Command::Scan {
            root_path,
            media,
            full_rescan,
            no_exiftool,
            exiftool_only,
            prune_missing,
            ignore,
            include_hidden,
            jobs,
        } => {
            let db_path = require_db_path(cli)?;
            let opts = scanner::ScanOptions {
                db_path,
                root_path: root_path.clone(),
                media: (*media).into(),
                full_rescan: *full_rescan,
                no_exiftool: *no_exiftool,
                exiftool_only: *exiftool_only,
                prune_missing: *prune_missing,
                ignore_globs: ignore.clone(),
                include_hidden: *include_hidden,
                jobs: *jobs,
                force: cli.force,
            };
            let report = scanner::run_scan(&opts, stderr)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(
                    out,
                    "Scanned {} (root #{}): {} albums | +{} added, ~{} updated, ={} skipped, {} obsoleted, {} pruned",
                    report.root_path,
                    report.album_root_id,
                    report.albums_scanned,
                    report.items_added,
                    report.items_updated,
                    report.items_skipped,
                    report.items_obsoleted,
                    report.items_pruned,
                )
            })?;
            Ok(())
        }
    }
}
