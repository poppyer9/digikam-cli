use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::output::OutputFormat;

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
}
