use serde::Serialize;
use std::io::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Table,
    Json,
    Ndjson,
}

pub fn write_output<T, F>(
    format: OutputFormat,
    quiet: bool,
    value: &T,
    stdout: &mut dyn Write,
    render_table: F,
) -> io::Result<()>
where
    T: Serialize,
    F: FnOnce(&mut dyn Write) -> io::Result<()>,
{
    if quiet {
        return Ok(());
    }
    match format {
        OutputFormat::Table => render_table(stdout),
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut *stdout, value).map_err(io::Error::other)?;
            writeln!(stdout)
        }
        OutputFormat::Ndjson => {
            serde_json::to_writer(&mut *stdout, value).map_err(io::Error::other)?;
            writeln!(stdout)
        }
    }
}

pub fn write_ndjson_line<T: Serialize>(
    quiet: bool,
    value: &T,
    stdout: &mut dyn Write,
) -> io::Result<()> {
    if quiet {
        return Ok(());
    }
    serde_json::to_writer(&mut *stdout, value).map_err(io::Error::other)?;
    writeln!(stdout)
}

pub fn write_ndjson_iter<I, T>(
    quiet: bool,
    iter: I,
    stdout: &mut dyn Write,
) -> io::Result<()>
where
    I: IntoIterator<Item = T>,
    T: Serialize,
{
    if quiet {
        return Ok(());
    }
    for item in iter {
        serde_json::to_writer(&mut *stdout, &item).map_err(io::Error::other)?;
        writeln!(stdout)?;
    }
    Ok(())
}
