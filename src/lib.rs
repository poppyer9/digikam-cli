pub mod backup;
pub mod catalog;
pub mod cli;
pub mod doctor;
pub mod error;
pub mod fingerprint;
pub mod fs_ops;
pub mod metadata;
pub mod oplog;
pub mod output;
pub mod relocate;
pub mod scanner;
pub mod schema;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;

use clap::Parser;
use serde::Serialize;

use crate::cli::{
    resolve_target_ids, AlbumCommand, Cli, CliProgressMode, Command, MutationFlags, TagCommand,
};
use crate::error::{exit_code, CliError};
use crate::output::{write_ndjson_iter, write_ndjson_line, write_output, OutputFormat};

#[derive(Serialize)]
struct JsonError {
    code: &'static str,
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
    exit_code: i32,
}

fn write_json_error(
    stderr: &mut dyn Write,
    code: &'static str,
    error: String,
    hint: Option<&'static str>,
    exit_code: i32,
) {
    let payload = JsonError {
        code,
        error,
        hint,
        exit_code,
    };
    let _ = serde_json::to_writer(&mut *stderr, &payload);
    let _ = writeln!(stderr);
}

fn emit_cli_error(err: &CliError, json_mode: bool, stderr: &mut dyn Write) -> i32 {
    let code = err.exit_code();
    if json_mode {
        write_json_error(stderr, err.error_code(), err.to_string(), err.hint(), code);
    } else {
        let _ = writeln!(stderr, "error: {err}");
    }
    code
}

fn format_root_prefix(root_label: Option<&str>, album_root_id: Option<i64>) -> String {
    root_label
        .filter(|s| !s.is_empty())
        .map(|l| format!("[{l}] "))
        .or_else(|| album_root_id.map(|id| format!("[root#{id}] ")))
        .unwrap_or_default()
}

fn format_rating(rating: Option<i64>) -> String {
    rating.map_or_else(|| "-".to_string(), |r| r.to_string())
}

fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "-".to_string()
    } else {
        tags.join(",")
    }
}

pub fn run<I, T, R, W1, W2>(args: I, stdin: R, stdout: W1, stderr: W2) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
    R: Read,
    W1: Write,
    W2: Write,
{
    run_with_tty(args, stdin, stdout, stderr, false)
}

pub fn run_with_tty<I, T, R, W1, W2>(
    args: I,
    mut stdin: R,
    mut stdout: W1,
    mut stderr: W2,
    stderr_is_tty: bool,
) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
    R: Read,
    W1: Write,
    W2: Write,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let wants_json = raw_args.iter().any(|a| a == "--json" || a == "--ndjson")
        || matches!(
            cli::env_output_format(),
            Ok(Some(OutputFormat::Json | OutputFormat::Ndjson))
        );

    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code();
            if code == 0 {
                let _ = write!(stdout, "{err}");
            } else if wants_json {
                write_json_error(&mut stderr, "USAGE_ERROR", err.to_string(), None, code);
            } else {
                let _ = write!(stderr, "{err}");
            }
            return code;
        }
    };

    let format = match cli.output_format() {
        Ok(fmt) => fmt,
        Err(err) => return emit_cli_error(&err, wants_json, &mut stderr),
    };
    let result = dispatch(
        &cli,
        format,
        stderr_is_tty,
        &mut stdin,
        &mut stdout,
        &mut stderr,
    );

    match result {
        Ok(()) => exit_code::OK,
        Err(err) => emit_cli_error(
            &err,
            matches!(format, OutputFormat::Json | OutputFormat::Ndjson),
            &mut stderr,
        ),
    }
}

fn require_db_path(cli: &Cli) -> Result<PathBuf, CliError> {
    cli.db.clone().ok_or_else(|| {
        CliError::Usage("Missing Catalog path: pass --db <PATH> or set DIGIKAM_DB".to_string())
    })
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AlbumsNdjsonRecord<'a> {
    CollectionRoot(&'a catalog::CollectionRootEntry),
    Album(&'a catalog::AlbumEntry),
}

fn mutation_opts<'a>(cli: &'a Cli, flags: &MutationFlags) -> oplog::MutationOptions<'a> {
    oplog::MutationOptions {
        custom_oplog: cli.oplog.as_deref(),
        dry_run: flags.dry_run,
        backup: flags.backup,
        force: cli.force,
    }
}

fn render_mutation_report(
    format: OutputFormat,
    quiet: bool,
    report: &oplog::MutationReport,
    stdout: &mut dyn Write,
) -> Result<(), CliError> {
    if format == OutputFormat::Ndjson {
        write_ndjson_iter(quiet, &report.ops, stdout)?;
        return Ok(());
    }
    write_output(format, quiet, report, stdout, |out| {
        let mode = if report.dry_run {
            "DRY-RUN"
        } else if report.committed {
            "COMMITTED"
        } else {
            "NO-OP"
        };
        writeln!(
            out,
            "[{mode}] {} ({} changes{})",
            report.command,
            report.changed_count,
            report
                .tx_id
                .as_deref()
                .map_or_else(String::new, |id| format!(", tx={id}"))
        )?;
        if let Some(bak) = &report.backup_path {
            writeln!(out, "  backup: {bak}")?;
        }
        for album_dir in &report.created_albums {
            writeln!(out, "  album +create {album_dir}")?;
        }
        for op in &report.ops {
            writeln!(out, "  {}", op.format_human())?;
        }
        Ok(())
    })?;
    Ok(())
}

fn dispatch(
    cli: &Cli,
    format: OutputFormat,
    stderr_is_tty: bool,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<(), CliError> {
    match &cli.command {
        Command::Init { db_path } => {
            let target = db_path.clone().or_else(|| cli.db.clone()).ok_or_else(|| {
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
                    if report.healthy {
                        "HEALTHY"
                    } else {
                        "ISSUES FOUND"
                    }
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
                    report.orphans.image_tags_without_image + report.orphans.image_tags_without_tag,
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
        Command::Relocate {
            from,
            to,
            relocate_type,
            uuid,
            case_sensitive,
            mutation,
        } => {
            let db_path = require_db_path(cli)?;
            let opts = relocate::RelocateOptions {
                from,
                to,
                relocate_type: (*relocate_type).into(),
                uuid: uuid.as_deref(),
                case_sensitive: *case_sensitive,
                mutation: mutation_opts(cli, mutation),
            };
            let report = relocate::run_relocate(&db_path, &opts, stderr)?;
            render_mutation_report(format, cli.quiet, &report, stdout)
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
            progress,
        } => {
            let db_path = require_db_path(cli)?;
            let progress_style = match progress {
                CliProgressMode::Never => scanner::ProgressStyle::None,
                CliProgressMode::Auto => {
                    if !cli.quiet && stderr_is_tty {
                        scanner::ProgressStyle::Tty
                    } else {
                        scanner::ProgressStyle::None
                    }
                }
                CliProgressMode::Always => {
                    if stderr_is_tty {
                        scanner::ProgressStyle::Tty
                    } else {
                        scanner::ProgressStyle::Plain
                    }
                }
            };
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
                progress: progress_style,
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
        Command::Albums => {
            let db_path = require_db_path(cli)?;
            let report = catalog::list_albums(&db_path, stderr)?;
            if format == OutputFormat::Ndjson {
                let records = report
                    .collection_roots
                    .iter()
                    .map(AlbumsNdjsonRecord::CollectionRoot)
                    .chain(report.albums.iter().map(AlbumsNdjsonRecord::Album));
                write_ndjson_iter(cli.quiet, records, stdout)?;
                return Ok(());
            }
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(out, "Collection Roots ({}):", report.collection_roots.len())?;
                for root in &report.collection_roots {
                    writeln!(
                        out,
                        "  #{}  {}  albums={}  items={}  {}",
                        root.id,
                        root.label.as_deref().unwrap_or("-"),
                        root.album_count,
                        root.item_count,
                        root.resolved_path
                            .as_deref()
                            .or(root.identifier.as_deref())
                            .unwrap_or("-"),
                    )?;
                }
                writeln!(out, "Albums ({}):", report.albums.len())?;
                for album in &report.albums {
                    writeln!(
                        out,
                        "  #{}  root={}  items={}  obsolete={}  {}",
                        album.id,
                        album.album_root_id,
                        album.item_count,
                        album.obsolete_count,
                        album.relative_path,
                    )?;
                }
                Ok(())
            })?;
            Ok(())
        }
        Command::Tags { all } => {
            let db_path = require_db_path(cli)?;
            let tags = catalog::list_tags(&db_path, *all, stderr)?;
            if format == OutputFormat::Ndjson {
                write_ndjson_iter(cli.quiet, &tags, stdout)?;
                return Ok(());
            }
            write_output(format, cli.quiet, &tags, stdout, |out| {
                if tags.is_empty() {
                    return writeln!(out, "No tags found.");
                }
                for tag in &tags {
                    writeln!(
                        out,
                        "  #{}  items={}  subtree={}  {}",
                        tag.id, tag.item_count, tag.recursive_item_count, tag.path
                    )?;
                }
                Ok(())
            })?;
            Ok(())
        }
        Command::Stats => {
            let db_path = require_db_path(cli)?;
            let report = catalog::get_stats(&db_path, stderr)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                writeln!(out, "Catalog: {}", report.db_path)?;
                writeln!(
                    out,
                    "Items:      {} visible ({} images, {} videos, {} audio, {} other) | {} obsolete",
                    report.total_items,
                    report.by_category.images,
                    report.by_category.videos,
                    report.by_category.audio,
                    report.by_category.other,
                    report.obsolete_items,
                )?;
                writeln!(
                    out,
                    "Structure:  {} collection roots | {} albums | {} tags ({} internal)",
                    report.collection_roots, report.albums, report.tags, report.internal_tags
                )?;
                writeln!(
                    out,
                    "Curation:   {} rated, {} unrated | {} tagged, {} untagged",
                    report.rated_items,
                    report.unrated_items,
                    report.tagged_items,
                    report.untagged_items
                )?;
                writeln!(
                    out,
                    "Duplicates: {} groups ({} items)",
                    report.duplicate_groups, report.duplicate_items
                )?;
                Ok(())
            })?;
            Ok(())
        }
        Command::Duplicates {
            album,
            include_obsolete,
            limit,
            offset,
        } => {
            let db_path = require_db_path(cli)?;
            let opts = catalog::DuplicatesOptions {
                album: album.clone(),
                include_obsolete: *include_obsolete,
                limit: *limit,
                offset: *offset,
            };
            if format == OutputFormat::Ndjson {
                catalog::stream_duplicate_groups(&db_path, &opts, stderr, |group| {
                    write_ndjson_line(cli.quiet, &group, stdout)?;
                    Ok(())
                })?;
                return Ok(());
            }
            let report = catalog::list_duplicates(&db_path, &opts, stderr)?;
            write_output(format, cli.quiet, &report, stdout, |out| {
                if report.groups.is_empty() {
                    return writeln!(out, "No duplicate items found.");
                }
                writeln!(
                    out,
                    "Duplicates: {} groups ({} items, reclaimable {} bytes)",
                    report.group_count, report.item_count, report.reclaimable_bytes
                )?;
                for (idx, group) in report.groups.iter().enumerate() {
                    let hash_short: String = group.unique_hash.chars().take(12).collect();
                    let size_str = group
                        .file_size
                        .map_or_else(|| "unknown size".to_string(), |s| format!("{s} B"));
                    writeln!(
                        out,
                        "Group {} ({} items, {}, hash={}):",
                        idx + 1,
                        group.count,
                        size_str,
                        hash_short
                    )?;
                    for item in &group.items {
                        let root_prefix =
                            format_root_prefix(item.root_label.as_deref(), item.album_root_id);
                        let location =
                            item.full_path
                                .clone()
                                .unwrap_or_else(|| match item.album.as_deref() {
                                    Some(album) => {
                                        format!("{}/{}", album.trim_end_matches('/'), item.name)
                                    }
                                    None => item.name.clone(),
                                });
                        writeln!(
                            out,
                            "  #{}  {}{}  rating={}  pick={}  color={}  tags={}",
                            item.id,
                            root_prefix,
                            location,
                            format_rating(item.rating),
                            item.pick,
                            item.color,
                            format_tags(&item.tags)
                        )?;
                    }
                }
                Ok(())
            })?;
            Ok(())
        }
        Command::Query {
            album,
            tag,
            rating,
            unrated,
            pick,
            color,
            after,
            before,
            camera,
            has_gps,
            duplicates,
            untagged,
            include_obsolete,
            limit,
            offset,
            count,
            ids_only,
            fields,
        } => {
            let db_path = require_db_path(cli)?;
            let selected_fields = match fields {
                Some(f) => Some(catalog::validate_query_fields(f)?),
                None => None,
            };
            let opts = catalog::QueryOptions {
                album: album.clone(),
                tag: tag.clone(),
                rating: rating.clone(),
                unrated: *unrated,
                pick: (*pick).map(Into::into),
                color: (*color).map(Into::into),
                after: after.clone(),
                before: before.clone(),
                camera: camera.clone(),
                has_gps: *has_gps,
                duplicates: *duplicates,
                untagged: *untagged,
                include_obsolete: *include_obsolete,
                limit: *limit,
                offset: *offset,
            };
            if *count {
                let matched = catalog::count_query_items(&db_path, &opts, stderr)?;
                let payload = serde_json::json!({ "count": matched });
                write_output(format, cli.quiet, &payload, stdout, |out| {
                    writeln!(out, "{matched}")
                })?;
                return Ok(());
            }
            if *ids_only {
                if format == OutputFormat::Ndjson {
                    catalog::stream_query_items(&db_path, &opts, stderr, |item| {
                        write_ndjson_line(cli.quiet, &item.id, stdout)?;
                        Ok(())
                    })?;
                    return Ok(());
                }
                let ids: Vec<i64> = catalog::query_items(&db_path, &opts, stderr)?
                    .into_iter()
                    .map(|item| item.id)
                    .collect();
                write_output(format, cli.quiet, &ids, stdout, |out| {
                    for id in &ids {
                        writeln!(out, "{id}")?;
                    }
                    Ok(())
                })?;
                return Ok(());
            }
            if format == OutputFormat::Ndjson {
                catalog::stream_query_items(&db_path, &opts, stderr, |item| {
                    if let Some(ref f) = selected_fields {
                        let projected = catalog::project_query_item(&item, f)?;
                        write_ndjson_line(cli.quiet, &projected, stdout)?;
                    } else {
                        write_ndjson_line(cli.quiet, &item, stdout)?;
                    }
                    Ok(())
                })?;
                return Ok(());
            }
            let items = catalog::query_items(&db_path, &opts, stderr)?;
            if let Some(ref f) = selected_fields {
                let projected: Vec<serde_json::Value> = items
                    .iter()
                    .map(|item| catalog::project_query_item(item, f))
                    .collect::<Result<Vec<_>, _>>()?;
                write_output(format, cli.quiet, &projected, stdout, |out| {
                    if projected.is_empty() {
                        return writeln!(out, "No matching items.");
                    }
                    for obj in &projected {
                        if let Some(map) = obj.as_object() {
                            let parts: Vec<String> = f
                                .iter()
                                .map(|key| {
                                    let v = map.get(key).map_or_else(
                                        || "-".to_string(),
                                        |val| match val {
                                            serde_json::Value::String(s) => s.clone(),
                                            serde_json::Value::Array(arr) => {
                                                if arr.is_empty() {
                                                    "-".to_string()
                                                } else {
                                                    arr.iter()
                                                        .map(|e| {
                                                            e.as_str().map_or_else(
                                                                || e.to_string(),
                                                                str::to_string,
                                                            )
                                                        })
                                                        .collect::<Vec<_>>()
                                                        .join(",")
                                                }
                                            }
                                            other => other.to_string(),
                                        },
                                    );
                                    format!("{key}={v}")
                                })
                                .collect();
                            writeln!(out, "{}", parts.join("  "))?;
                        }
                    }
                    Ok(())
                })?;
                return Ok(());
            }
            let multi_root = if format == OutputFormat::Table && !items.is_empty() {
                catalog::count_collection_roots(&db_path, stderr)? > 1
            } else {
                false
            };
            write_output(format, cli.quiet, &items, stdout, |out| {
                if items.is_empty() {
                    return writeln!(out, "No matching items.");
                }
                for item in &items {
                    let root_prefix = if multi_root {
                        format_root_prefix(item.root_label.as_deref(), item.album_root_id)
                    } else {
                        String::new()
                    };
                    writeln!(
                        out,
                        "#{}  {}{}  {}  rating={}  pick={}  color={}  tags={}",
                        item.id,
                        root_prefix,
                        item.album.as_deref().unwrap_or("-"),
                        item.name,
                        format_rating(item.rating),
                        item.pick,
                        item.color,
                        format_tags(&item.tags)
                    )?;
                }
                Ok(())
            })?;
            Ok(())
        }
        Command::Tag { action } => {
            let db_path = require_db_path(cli)?;
            let report = match action {
                TagCommand::Create { tag_path, mutation } => catalog::mutate_tag_create(
                    &db_path,
                    tag_path,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
                TagCommand::Rename {
                    old_path,
                    new_name,
                    mutation,
                } => catalog::mutate_tag_rename(
                    &db_path,
                    old_path,
                    new_name,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
                TagCommand::Move {
                    tag_path,
                    under,
                    mutation,
                } => catalog::mutate_tag_move(
                    &db_path,
                    tag_path,
                    under,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
                TagCommand::Add { tag_path, targets } => {
                    let target_ids =
                        resolve_target_ids(&targets.ids, targets.ids_from_stdin, stdin)?;
                    catalog::mutate_tag_add(
                        &db_path,
                        tag_path,
                        &target_ids,
                        &mutation_opts(cli, &targets.mutation),
                        stderr,
                    )?
                }
                TagCommand::Remove { tag_path, targets } => {
                    let target_ids =
                        resolve_target_ids(&targets.ids, targets.ids_from_stdin, stdin)?;
                    catalog::mutate_tag_remove(
                        &db_path,
                        tag_path,
                        &target_ids,
                        &mutation_opts(cli, &targets.mutation),
                        stderr,
                    )?
                }
            };
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Rate { rating, targets } => {
            let db_path = require_db_path(cli)?;
            let target_ids = resolve_target_ids(&targets.ids, targets.ids_from_stdin, stdin)?;
            let report = catalog::mutate_rate(
                &db_path,
                *rating,
                &target_ids,
                &mutation_opts(cli, &targets.mutation),
                stderr,
            )?;
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Label {
            pick,
            color,
            targets,
        } => {
            let db_path = require_db_path(cli)?;
            let target_ids = resolve_target_ids(&targets.ids, targets.ids_from_stdin, stdin)?;
            let report = catalog::mutate_label(
                &db_path,
                (*pick).map(Into::into),
                (*color).map(Into::into),
                &target_ids,
                &mutation_opts(cli, &targets.mutation),
                stderr,
            )?;
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Caption { text, targets } => {
            let db_path = require_db_path(cli)?;
            let target_ids = resolve_target_ids(&targets.ids, targets.ids_from_stdin, stdin)?;
            let report = catalog::mutate_caption(
                &db_path,
                text,
                &target_ids,
                &mutation_opts(cli, &targets.mutation),
                stderr,
            )?;
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::History { limit } => {
            let db_path = require_db_path(cli)?;
            let entries = oplog::run_history(&db_path, cli.oplog.as_deref(), *limit)?;
            if format == OutputFormat::Ndjson {
                write_ndjson_iter(cli.quiet, &entries, stdout)?;
                return Ok(());
            }
            write_output(format, cli.quiet, &entries, stdout, |out| {
                if entries.is_empty() {
                    return writeln!(out, "No transactions recorded.");
                }
                for entry in &entries {
                    let status = entry
                        .reverted_by
                        .as_deref()
                        .map_or_else(|| "active".to_string(), |by| format!("reverted_by={by}"));
                    writeln!(
                        out,
                        "{}  {}  ops={}  {}  [{}]",
                        entry.tx_id,
                        entry.timestamp,
                        entry.ops.len(),
                        entry.command,
                        status
                    )?;
                }
                Ok(())
            })?;
            Ok(())
        }
        Command::Undo {
            tx_id,
            last,
            mutation,
        } => {
            let db_path = require_db_path(cli)?;
            let report = oplog::run_undo(
                &db_path,
                tx_id.as_deref(),
                *last,
                &mutation_opts(cli, mutation),
                stderr,
            )?;
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Move {
            to,
            manifest,
            create_album,
            ids,
            ids_from_stdin,
            mutation,
        } => {
            let db_path = require_db_path(cli)?;
            let report = match (to.as_deref(), manifest.as_deref()) {
                (Some(album), None) => {
                    let target_ids = resolve_target_ids(ids, *ids_from_stdin, stdin)?;
                    fs_ops::mutate_move_to(
                        &db_path,
                        album,
                        &target_ids,
                        *create_album,
                        &mutation_opts(cli, mutation),
                        stderr,
                    )?
                }
                (None, Some(manifest_src)) => fs_ops::mutate_move_manifest(
                    &db_path,
                    manifest_src,
                    *create_album,
                    &mutation_opts(cli, mutation),
                    stdin,
                    stderr,
                )?,
                (None, None) => {
                    return Err(CliError::Usage(
                        "Specify either `--to <ALBUM_PATH>` or `--manifest <FILE|->`".to_string(),
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(CliError::Usage(
                        "Cannot combine `--to` and `--manifest`".to_string(),
                    ));
                }
            };
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Rename {
            id,
            new_name,
            manifest,
            mutation,
        } => {
            let db_path = require_db_path(cli)?;
            let report = match (id, new_name.as_deref(), manifest.as_deref()) {
                (Some(item_id), Some(name), None) => fs_ops::mutate_rename_single(
                    &db_path,
                    *item_id,
                    name,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
                (None, None, Some(manifest_src)) => fs_ops::mutate_rename_manifest(
                    &db_path,
                    manifest_src,
                    &mutation_opts(cli, mutation),
                    stdin,
                    stderr,
                )?,
                _ => {
                    return Err(CliError::Usage(
                        "Specify either `<ID> <NEW_NAME>` or `--manifest <FILE|->`".to_string(),
                    ));
                }
            };
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
        Command::Album { action } => {
            let db_path = require_db_path(cli)?;
            let report = match action {
                AlbumCommand::Move {
                    album_path,
                    to,
                    root,
                    create_parents,
                    mutation,
                } => fs_ops::mutate_album_move(
                    &db_path,
                    album_path,
                    to,
                    *root,
                    *create_parents,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
                AlbumCommand::Rename {
                    album_path,
                    new_name,
                    root,
                    mutation,
                } => fs_ops::mutate_album_rename(
                    &db_path,
                    album_path,
                    new_name,
                    *root,
                    &mutation_opts(cli, mutation),
                    stderr,
                )?,
            };
            render_mutation_report(format, cli.quiet, &report, stdout)
        }
    }
}
