use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

use crate::output::OutputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliMediaFilter {
    Photos,
    Videos,
    All,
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

#[derive(Debug, Parser)]
#[command(
    name = "digikam-cli",
    version,
    about = "Headless Rust CLI for digiKam's Core Database (digikam4.db, schema v17)"
)]
pub struct Cli {
    /// Path to digiKam Core Database (digikam4.db)
    #[arg(long, global = true, env = "DIGIKAM_DB", value_name = "PATH")]
    pub db: Option<PathBuf>,

    /// Path to external Operation Journal (defaults to <db>.oplog.jsonl)
    #[arg(long, global = true, value_name = "PATH")]
    pub oplog: Option<PathBuf>,

    /// Emit structured JSON output
    #[arg(long, global = true, conflicts_with = "ndjson")]
    pub json: bool,

    /// Emit newline-delimited JSON output
    #[arg(long, global = true, conflicts_with = "json")]
    pub ndjson: bool,

    /// Suppress non-error stdout output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Override safety guards (overwrite existing target or force non-v17 writes)
    #[arg(long, global = true)]
    pub force: bool,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    pub fn output_format(&self) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else if self.ndjson {
            OutputFormat::Ndjson
        } else {
            OutputFormat::Table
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
    /// Query and filter Catalog Items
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
        #[arg(long, value_name = "N")]
        limit: Option<usize>,

        /// Number of matching Items to skip
        #[arg(long, value_name = "N")]
        offset: Option<usize>,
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

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Batch-set pick and/or color labels on one or more Items
    Label {
        /// Pick label to assign
        #[arg(long, value_enum)]
        pick: Option<CliPickLabel>,

        /// Color label to assign
        #[arg(long, value_enum)]
        color: Option<CliColorLabel>,

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Batch-set (or clear with "") caption on one or more Items
    Caption {
        /// Caption text (pass "" to clear)
        #[arg(value_name = "TEXT")]
        text: String,

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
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

        /// Preview inverse operations without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TagCommand {
    /// Create a Tag (and any missing parent Tags along the path)
    Create {
        /// Hierarchical Tag path (e.g. Places/Japan/Tokyo)
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Rename an existing Tag
    Rename {
        /// Existing Tag path (e.g. Places/OldName)
        #[arg(value_name = "OLD_PATH")]
        old_path: String,

        /// New Tag leaf name (single segment without '/')
        #[arg(value_name = "NEW_NAME")]
        new_name: String,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Move a Tag (and its subtree) under another parent Tag (or / for root)
    Move {
        /// Existing Tag path to move
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        /// Target parent Tag path (or / for top-level root)
        #[arg(long, value_name = "PARENT")]
        under: String,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Attach a Tag to one or more Items (auto-creating missing Tags in the path)
    Add {
        /// Hierarchical Tag path (e.g. Places/Japan/Tokyo)
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
    /// Detach an existing Tag from one or more Items
    Remove {
        /// Hierarchical Tag path
        #[arg(value_name = "TAG_PATH")]
        tag_path: String,

        /// Target Item IDs
        #[arg(value_name = "ID")]
        ids: Vec<i64>,

        /// Read target Item IDs from stdin (newline, JSON array, or NDJSON)
        #[arg(long)]
        ids_from_stdin: bool,

        /// Preview planned changes without modifying the Catalog or Operation Journal
        #[arg(long)]
        dry_run: bool,

        /// Create a WAL-safe backup snapshot before committing
        #[arg(long)]
        backup: bool,
    },
}
