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
}
