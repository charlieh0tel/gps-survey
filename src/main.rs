//! Surveys a fixed GNSS antenna: checks a receiver's raw log and makes
//! the RINEX file NRCan's CSRS-PPP service takes.

mod check;
mod log;
mod rinex;
mod signal;
mod survey;
mod track;

use std::fs::File;
use std::io::{BufWriter, Write, stdout};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::check::Report;
use crate::log::Log;
use crate::survey::Survey;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Make a survey directory with a survey.toml to fill in.
    Init { directory: PathBuf },
    /// Report whether the raw logs are worth submitting.
    Check { directory: PathBuf },
    /// Write the RINEX observation file for CSRS-PPP.
    Rinex { directory: PathBuf },
}

fn main() -> Result<()> {
    match Arguments::parse().command {
        Command::Init { directory } => {
            let path = Survey::create(&directory)?;
            writeln!(stdout(), "fill in {}", path.display())?;
        }
        Command::Check { directory } => {
            let survey = Survey::open(&directory)?;
            let log = Log::read(&survey.raw_logs()?)?;
            write!(stdout(), "{}", Report::new(&log))?;
        }
        Command::Rinex { directory } => {
            let survey = Survey::open(&directory)?;
            let log = Log::read(&survey.raw_logs()?)?;
            let header = rinex::Header::new(&survey.settings, &log)?;
            let path = survey.rinex_path();
            let file =
                File::create(&path).with_context(|| format!("cannot create {}", path.display()))?;
            let mut out = BufWriter::new(file);
            rinex::write(&mut out, &header, &log.epochs)?;
            out.flush()?;
            writeln!(stdout(), "wrote {}", path.display())?;
        }
    }
    Ok(())
}
