use clap::{Args, Parser, Subcommand, ValueEnum};
use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;

use crate::error::CliError;
use crate::output::OutputFormat;

#[derive(Debug, Clone, Args)]
pub struct MutationFlags {
    /// Preview planned changes without modifying the Catalog or Operation Journal
    #[arg(long)]
    pub dry_run: bool,

    /// Create a WAL-safe backup snapshot before committing
    #[arg(long)]
    pub backup: bool,
}

#[derive(Debug, Clone, Args)]
pub struct BatchTargetArgs {
    /// Target Item IDs
    #[arg(value_name = "ID")]
    pub ids: Vec<i64>,

    /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
    #[arg(long)]
    pub ids_from_stdin: bool,

    #[command(flatten)]
    pub mutation: MutationFlags,
}

fn extract_id_from_json_value(val: &serde_json::Value) -> Result<i64, CliError> {
    let id = match val {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::Object(map) => map.get("id").and_then(|v| v.as_i64()),
        _ => None,
    }
    .ok_or_else(|| {
        CliError::Usage(format!(
            "Invalid ID entry in stdin JSON (expected integer or object with integer 'id'): {val}"
        ))
    })?;
    if id <= 0 {
        return Err(CliError::Usage(format!(
            "Invalid item ID {id} from stdin (must be positive)"
        )));
    }
    Ok(id)
}

pub fn parse_ids_from_stdin(stdin: &mut dyn Read) -> Result<Vec<i64>, CliError> {
    let mut raw = String::new();
    stdin.read_to_string(&mut raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let mut ids = Vec::new();
    if trimmed.starts_with('[') {
        let parsed: Vec<serde_json::Value> = serde_json::from_str(trimmed).map_err(|e| {
            CliError::Usage(format!("Failed to parse JSON ID array from stdin: {e}"))
        })?;
        for item in &parsed {
            ids.push(extract_id_from_json_value(item)?);
        }
        return Ok(ids);
    }

    if trimmed.starts_with('{') {
        if let Ok(single_obj) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if single_obj.is_object() {
                ids.push(extract_id_from_json_value(&single_obj)?);
                return Ok(ids);
            }
        }
        for (idx, line) in trimmed.lines().enumerate() {
            let line_trim = line.trim();
            if line_trim.is_empty() {
                continue;
            }
            let val: serde_json::Value = serde_json::from_str(line_trim).map_err(|e| {
                CliError::Usage(format!(
                    "Failed to parse NDJSON item at stdin line {}: {e}",
                    idx + 1
                ))
            })?;
            ids.push(extract_id_from_json_value(&val)?);
        }
        return Ok(ids);
    }

    for token in trimmed.split_whitespace() {
        let id: i64 = token.parse().map_err(|_| {
            CliError::Usage(format!(
                "Invalid item ID '{token}' from stdin (expected positive integer)"
            ))
        })?;
        if id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid item ID {id} from stdin (must be positive)"
            )));
        }
        ids.push(id);
    }
    Ok(ids)
}

pub fn resolve_target_ids(
    positional_ids: &[i64],
    ids_from_stdin: bool,
    stdin: &mut dyn Read,
) -> Result<Vec<i64>, CliError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &id in positional_ids {
        if id <= 0 {
            return Err(CliError::Usage(format!(
                "Invalid item ID {id} (must be positive)"
            )));
        }
        if seen.insert(id) {
            out.push(id);
        }
    }
    if ids_from_stdin {
        for id in parse_ids_from_stdin(stdin)? {
            if seen.insert(id) {
                out.push(id);
            }
        }
    }
    if out.is_empty() {
        return Err(CliError::Usage(
            "No item IDs provided; pass positional IDs or --ids-from-stdin".to_string(),
        ));
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliMediaFilter {
    Photos,
    Videos,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliProgressMode {
    Auto,
    Always,
    Never,
}

impl From<CliMediaFilter> for crate::scanner::MediaFilter {
    fn from(value: CliMediaFilter) -> Self {
        match value {
            CliMediaFilter::Photos => Self::Photos,
            CliMediaFilter::Videos => Self::Videos,
            CliMediaFilter::All => Self::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliPickLabel {
    None,
    Rejected,
    Pending,
    Accepted,
}

impl From<CliPickLabel> for crate::catalog::PickLabelFilter {
    fn from(value: CliPickLabel) -> Self {
        match value {
            CliPickLabel::None => Self::None,
            CliPickLabel::Rejected => Self::Rejected,
            CliPickLabel::Pending => Self::Pending,
            CliPickLabel::Accepted => Self::Accepted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliColorLabel {
    None,
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Magenta,
    Gray,
    Black,
    White,
}

impl From<CliColorLabel> for crate::catalog::ColorLabelFilter {
    fn from(value: CliColorLabel) -> Self {
        match value {
            CliColorLabel::None => Self::None,
            CliColorLabel::Red => Self::Red,
            CliColorLabel::Orange => Self::Orange,
            CliColorLabel::Yellow => Self::Yellow,
            CliColorLabel::Green => Self::Green,
            CliColorLabel::Blue => Self::Blue,
            CliColorLabel::Magenta => Self::Magenta,
            CliColorLabel::Gray => Self::Gray,
            CliColorLabel::Black => Self::Black,
            CliColorLabel::White => Self::White,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliRelocateType {
    Network,
    LocalUuid,
    LocalPath,
}

impl From<CliRelocateType> for crate::relocate::RelocateType {
    fn from(value: CliRelocateType) -> Self {
        match value {
            CliRelocateType::Network => Self::Network,
            CliRelocateType::LocalUuid => Self::LocalUuid,
            CliRelocateType::LocalPath => Self::LocalPath,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "digikam-cli",
    version = env!("DIGIKAM_VERSION"),
    about = "Headless Rust CLI for digiKam's Core Database (digikam4.db, schema v17)",
    after_help = "Environment:\n  DIGIKAM_DB      Default path to digikam4.db (overridden by --db)\n  DIGIKAM_OUTPUT  Default output format: table, json, or ndjson (overridden by --json/--ndjson)"
)]
pub struct Cli {
    /// Path to digiKam Core Database (digikam4.db)
    #[arg(
        long,
        global = true,
        env = "DIGIKAM_DB",
        value_name = "PATH",
        help_heading = "Global Options"
    )]
    pub db: Option<PathBuf>,

    /// Path to external Operation Journal (defaults to `<db>.oplog.jsonl`)
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help_heading = "Global Options"
    )]
    pub oplog: Option<PathBuf>,

    /// Emit structured JSON output
    #[arg(
        long,
        global = true,
        conflicts_with = "ndjson",
        help_heading = "Global Options"
    )]
    pub json: bool,

    /// Emit newline-delimited JSON output
    #[arg(
        long,
        global = true,
        conflicts_with = "json",
        help_heading = "Global Options"
    )]
    pub ndjson: bool,

    /// Suppress non-error stdout output
    #[arg(short, long, global = true, help_heading = "Global Options")]
    pub quiet: bool,

    /// Override safety guards (overwrite existing target or force non-v17 writes)
    #[arg(long, global = true, help_heading = "Global Options")]
    pub force: bool,

    #[command(subcommand)]
    pub command: Command,
}

pub fn env_output_format() -> Result<Option<OutputFormat>, CliError> {
    let Ok(raw) = std::env::var("DIGIKAM_OUTPUT") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "table" => Ok(Some(OutputFormat::Table)),
        "json" => Ok(Some(OutputFormat::Json)),
        "ndjson" => Ok(Some(OutputFormat::Ndjson)),
        _ => Err(CliError::Usage(format!(
            "Invalid DIGIKAM_OUTPUT='{raw}' (expected 'table', 'json', or 'ndjson')"
        ))),
    }
}

impl Cli {
    pub fn output_format(&self) -> Result<OutputFormat, CliError> {
        if self.json {
            Ok(OutputFormat::Json)
        } else if self.ndjson {
            Ok(OutputFormat::Ndjson)
        } else {
            Ok(env_output_format()?.unwrap_or(OutputFormat::Table))
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create an empty digiKam schema v17 Catalog
    Init {
        /// Target path for the new digikam4.db (defaults to --db / DIGIKAM_DB if omitted)
        #[arg(value_name = "DB_PATH")]
        db_path: Option<PathBuf>,
    },
    /// Create a consistent, WAL-safe snapshot backup of a Catalog
    Backup {
        /// Destination path for the snapshot SQLite file
        #[arg(value_name = "DEST_PATH")]
        dest_path: PathBuf,
    },
    /// Validate Catalog integrity, schema version, WAL state, orphans, and duplicates
    Doctor,
    /// Checkpoint WAL and rewrite Collection Root identifiers/paths for another device
    Relocate {
        /// Source Collection Root path, identifier, or numeric root ID
        #[arg(long, value_name = "PATH_OR_ROOT_ID")]
        from: String,

        /// Target Collection Root path (or volume-relative path for --type local-uuid)
        #[arg(long, value_name = "TARGET_PATH")]
        to: String,

        /// Target Collection Root type
        #[arg(long = "type", value_enum)]
        relocate_type: CliRelocateType,

        /// Partition/volume UUID (required when --type local-uuid)
        #[arg(long, value_name = "UUID")]
        uuid: Option<String>,

        /// Override case sensitivity (true = case-sensitive, false = case-insensitive)
        #[arg(long, value_name = "BOOL")]
        case_sensitive: Option<bool>,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Add or incrementally scan a Collection Root
    Scan {
        /// Path to the Collection Root directory to scan
        #[arg(value_name = "ROOT_PATH")]
        root_path: PathBuf,

        /// Filter media categories to index
        #[arg(long, value_enum, default_value_t = CliMediaFilter::All)]
        media: CliMediaFilter,

        /// Ignore (modificationDate, fileSize) cache and rescan all items
        #[arg(long)]
        full_rescan: bool,

        /// Disable optional exiftool fallback even if installed
        #[arg(long, conflicts_with = "exiftool_only")]
        no_exiftool: bool,

        /// Force using exiftool fallback for all items instead of native Rust parsers
        #[arg(long, conflicts_with = "no_exiftool")]
        exiftool_only: bool,

        /// Permanently delete Catalog rows for missing files instead of marking status = 3
        #[arg(long)]
        prune_missing: bool,

        /// Extra glob patterns to ignore (repeatable)
        #[arg(long = "ignore", value_name = "GLOB")]
        ignore: Vec<String>,

        /// Include dotfiles and dot-directories (except .dtrash)
        #[arg(long)]
        include_hidden: bool,

        /// Worker thread concurrency for hashing and metadata parsing
        #[arg(long, value_name = "N")]
        jobs: Option<usize>,

        /// Progress reporting on stderr (auto = TTY unless --quiet, always = force on, never = off)
        #[arg(long, value_enum, default_value_t = CliProgressMode::Auto)]
        progress: CliProgressMode,
    },
    /// List Collection Roots and Albums with visible item counts
    Albums,
    /// List hierarchical Tag paths with visible item counts
    Tags {
        /// Include _Digikam_Internal_Tags_ and internal property tags
        #[arg(long)]
        all: bool,
    },
    /// Show Catalog summary counts by category, albums, tags, ratings, and duplicates
    Stats,
    /// List exact duplicate Items grouped by Content Fingerprint
    Duplicates {
        /// Filter to duplicate groups with at least one Item under this Album path prefix
        #[arg(long, value_name = "PATH_PREFIX")]
        album: Option<String>,

        /// Include non-visible Items (e.g. status = 3 obsolete/trashed)
        #[arg(long)]
        include_obsolete: bool,

        /// Maximum number of duplicate groups to return
        #[arg(long, value_name = "N")]
        limit: Option<usize>,

        /// Number of duplicate groups to skip
        #[arg(long, value_name = "N")]
        offset: Option<usize>,
    },
    /// Query and filter Catalog Items
    #[command(
        after_help = "Examples:\n  digikam-cli query --album /2026/inbox --untagged --count\n  digikam-cli query --tag Places/Japan --fields id,full_path,rating --json\n  digikam-cli query --album /2026/inbox --untagged --ndjson | digikam-cli tag add Inbox/NeedsReview --ids-from-stdin --dry-run"
    )]
    Query {
        /// Filter by Album path prefix (e.g. /2026 or /2026/tokyo)
        #[arg(long, value_name = "PATH_PREFIX")]
        album: Option<String>,

        /// Filter by hierarchical Tag path (matches descendant tags via TagsTree)
        #[arg(long, value_name = "TAG_PATH")]
        tag: Option<String>,

        /// Filter by rating expression (e.g. >=4, 0, 3..5)
        #[arg(long, value_name = "EXPR", conflicts_with = "unrated")]
        rating: Option<String>,

        /// Match only unrated Items (rating IS NULL or < 0)
        #[arg(long, conflicts_with = "rating")]
        unrated: bool,

        /// Filter by Pick Label
        #[arg(long, value_enum)]
        pick: Option<CliPickLabel>,

        /// Filter by Color Label
        #[arg(long, value_enum)]
        color: Option<CliColorLabel>,

        /// Filter Items created on or after this date/datetime (YYYY-MM-DD or ISO-8601)
        #[arg(long, value_name = "DATE")]
        after: Option<String>,

        /// Filter Items created on or before this date/datetime (YYYY-MM-DD or ISO-8601)
        #[arg(long, value_name = "DATE")]
        before: Option<String>,

        /// Filter by camera make or model substring (case-insensitive)
        #[arg(long, value_name = "SUBSTR")]
        camera: Option<String>,

        /// Match only Items with GPS coordinates
        #[arg(long)]
        has_gps: bool,

        /// Match only Items sharing (uniqueHash, fileSize) with another Item
        #[arg(long)]
        duplicates: bool,

        /// Match only Items with no non-internal Tags
        #[arg(long)]
        untagged: bool,

        /// Include non-visible Items (e.g. status = 3 obsolete/trashed)
        #[arg(long)]
        include_obsolete: bool,

        /// Maximum number of Items to return
        #[arg(long, value_name = "N", conflicts_with = "count")]
        limit: Option<usize>,

        /// Number of matching Items to skip
        #[arg(long, value_name = "N", conflicts_with = "count")]
        offset: Option<usize>,

        /// Return only the count of matching Items (fast, avoids emitting rows)
        #[arg(long, conflicts_with_all = ["ids_only", "fields", "limit", "offset"])]
        count: bool,

        /// Return only matching Item IDs (one per line in table/ndjson, JSON array in --json)
        #[arg(long, conflicts_with_all = ["count", "fields"])]
        ids_only: bool,

        /// Comma-separated subset of Item fields to include (e.g. id,full_path,rating,tags)
        #[arg(long, value_name = "FIELDS", value_delimiter = ',', conflicts_with_all = ["count", "ids_only"])]
        fields: Option<Vec<String>>,
    },
    /// Create, rename, move, add, or remove hierarchical Tags
    Tag {
        #[command(subcommand)]
        action: TagCommand,
    },
    /// Batch-set rating (0..5) on one or more Items
    Rate {
        /// Rating value (0..5)
        #[arg(value_name = "RATING", allow_hyphen_values = true)]
        rating: i64,

        #[command(flatten)]
        targets: BatchTargetArgs,
    },
    /// Batch-set pick and/or color labels on one or more Items
    Label {
        /// Pick label to assign
        #[arg(long, value_enum)]
        pick: Option<CliPickLabel>,

        /// Color label to assign
        #[arg(long, value_enum)]
        color: Option<CliColorLabel>,

        #[command(flatten)]
        targets: BatchTargetArgs,
    },
    /// Batch-set (or clear with "") caption on one or more Items
    Caption {
        /// Caption text (pass "" to clear)
        #[arg(value_name = "TEXT")]
        text: String,

        #[command(flatten)]
        targets: BatchTargetArgs,
    },
    /// Inspect committed transactions in the Operation Journal newest-first
    History {
        /// Maximum number of transactions to show
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Reverse a committed transaction from the Operation Journal
    Undo {
        /// Transaction ID to reverse
        #[arg(value_name = "TX_ID", conflicts_with = "last")]
        tx_id: Option<String>,

        /// Reverse the most recent un-reverted mutation
        #[arg(long, conflicts_with = "tx_id")]
        last: bool,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Move one or more Items (and paired .xmp Sidecars) to another Album on disk and in Catalog
    #[command(
        after_help = "Notes:\n  --to <ALBUM_PATH> resolves relative to each Item's own Collection Root (never moves across roots).\n\nExamples:\n  digikam-cli move --to /Trash --create-album --dry-run 101 102\n  digikam-cli query --album /2026/inbox --ids-only | digikam-cli move --to /2026/archive --create-album --ids-from-stdin --dry-run"
    )]
    Move {
        /// Destination Album path (e.g. /2025/tokyo or /Trash)
        #[arg(long, value_name = "ALBUM_PATH", conflicts_with = "manifest")]
        to: Option<String>,

        /// JSON manifest file path (or '-' for stdin): [{"id": 101, "album": "/2025/tokyo"}, ...]
        #[arg(long, value_name = "FILE_OR_STDIN", conflicts_with_all = ["to", "ids", "ids_from_stdin"])]
        manifest: Option<String>,

        /// Create missing destination Album directories on disk and in Catalog
        #[arg(long)]
        create_album: bool,

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Rename an Item (or batch-rename via JSON --manifest) on disk and in Catalog
    Rename {
        /// Target Item ID (for single-item rename)
        #[arg(value_name = "ID", requires = "new_name", conflicts_with = "manifest")]
        id: Option<i64>,

        /// New filename (single segment without '/')
        #[arg(value_name = "NEW_NAME", requires = "id", conflicts_with = "manifest")]
        new_name: Option<String>,

        /// JSON manifest file path (or '-' for stdin): [{"id": 101, "name": "2025-05-01.jpg"}, ...]
        #[arg(long, value_name = "FILE_OR_STDIN", conflicts_with_all = ["id", "new_name"])]
        manifest: Option<String>,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Move or rename an entire Album (and its sub-albums) on disk and in Catalog
    Album {
        #[command(subcommand)]
        action: AlbumCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum AlbumCommand {
    /// Move an Album (and all sub-albums) to a new path within the same Collection Root
    #[command(
        after_help = "Examples:\n  digikam-cli album move /2026/inbox --to /2026/archive/inbox --create-parents --dry-run\n  digikam-cli album move /2025/trip --to /Archive/2025-trip --create-parents"
    )]
    Move {
        /// Existing Album path (e.g. /2026/inbox)
        #[arg(value_name = "ALBUM_PATH")]
        album_path: String,

        /// Destination Album path within the same Collection Root (must not already exist)
        #[arg(long, value_name = "DEST_ALBUM_PATH")]
        to: String,

        /// Collection Root ID to disambiguate when multiple roots share the same Album path
        #[arg(long, value_name = "ROOT_ID")]
        root: Option<i64>,

        /// Create missing destination parent Albums on disk and in Catalog
        #[arg(long)]
        create_parents: bool,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Rename an Album in place (preserving all Item IDs, tags, ratings, and sub-albums)
    #[command(
        after_help = "Examples:\n  digikam-cli album rename /2026/trip 2026-05-tokyo --dry-run\n  digikam-cli album rename /2026/trip 2026-05-tokyo"
    )]
    Rename {
        /// Existing Album path (e.g. /2026/trip)
        #[arg(value_name = "ALBUM_PATH")]
        album_path: String,

        /// New Album name (single path segment without '/')
        #[arg(value_name = "NEW_NAME")]
        new_name: String,

        /// Collection Root ID to disambiguate when multiple roots share the same Album path
        #[arg(long, value_name = "ROOT_ID")]
        root: Option<i64>,

        #[command(flatten)]
        mutation: MutationFlags,
    },
}

#[derive(Debug, Subcommand)]
pub enum TagCommand {
    /// Create a Tag (and any missing parent Tags along the path)
    Create {
        /// Hierarchical Tag path (e.g. Places/Japan/Tokyo)
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Rename an existing Tag
    Rename {
        /// Existing Tag path (e.g. Places/OldName)
        #[arg(value_name = "OLD_PATH")]
        old_path: String,

        /// New Tag leaf name (single segment without '/')
        #[arg(value_name = "NEW_NAME")]
        new_name: String,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Move a Tag (and its subtree) under another parent Tag (or / for root)
    Move {
        /// Existing Tag path to move
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        /// Target parent Tag path (or / for top-level root)
        #[arg(long, value_name = "PARENT")]
        under: String,

        #[command(flatten)]
        mutation: MutationFlags,
    },
    /// Attach a Tag to one or more Items (auto-creating missing Tags in the path)
    #[command(
        after_help = "Examples:\n  digikam-cli tag add Places/Japan/Tokyo --dry-run 101 102\n  digikam-cli query --album /2026/inbox --untagged --ndjson | digikam-cli tag add Inbox/NeedsReview --ids-from-stdin --dry-run"
    )]
    Add {
        /// Hierarchical Tag path (e.g. Places/Japan/Tokyo)
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        #[command(flatten)]
        targets: BatchTargetArgs,
    },
    /// Detach an existing Tag from one or more Items
    Remove {
        /// Hierarchical Tag path
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        #[command(flatten)]
        targets: BatchTargetArgs,
    },
}
