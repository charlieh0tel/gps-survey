//! Surveys a fixed GNSS antenna: records a receiver's raw data, checks
//! it, and makes the RINEX file NRCan's CSRS-PPP service takes.

mod capture;
mod check;
mod log;
mod receiver;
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
use crate::receiver::Bands;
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
    /// Record a u-blox F9's raw data.  Its settings change in RAM only.
    Capture {
        directory: PathBuf,
        /// The receiver's USB port.
        #[arg(long)]
        device: PathBuf,
        #[arg(long, value_enum)]
        bands: Bands,
        #[arg(long, default_value_t = 24.0, value_parser = capture::parse_hours)]
        hours: f64,
    },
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
        Command::Capture {
            directory,
            device,
            bands,
            hours,
        } => capture::run(&Survey::open(&directory)?, &device, bands, hours)?,
        Command::Check { directory } => {
            let survey = Survey::open(&directory)?;
            let log = Log::read(&survey.raw_logs()?)?;
            write!(stdout(), "{}", Report::new(&log))?;
        }
        Command::Rinex { directory } => {
            let survey = Survey::open(&directory)?;
            let log = Log::read(&survey.raw_logs()?)?;
            let header = rinex::Header::new(&survey.settings, &log)?;
            let path = survey.rinex_path(header.year());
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
