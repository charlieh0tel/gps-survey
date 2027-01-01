//! Surveys a fixed GNSS antenna: records a receiver's raw data, checks
//! it, and makes the RINEX file NRCan's CSRS-PPP service takes.

mod account;
mod average;
mod baseline;
mod capture;
mod check;
mod coordinates;
mod import;
mod log;
mod receiver;
mod rinex;
mod service;
mod signal;
mod statistics;
mod submit;
mod survey;
mod tell;
mod track;

use std::fs;
use std::io::{self, Write, stdout};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::account::Account;
use crate::average::Average;
use crate::baseline::{Baseline, Rtklib};
use crate::check::Report;
use crate::import::Position;
use crate::log::Log;
use crate::receiver::Bands;
use crate::service::Service;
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
    /// Record the raw data of a u-blox F9 or M8.  Its settings change in
    /// RAM only.
    Capture {
        directory: PathBuf,
        /// The receiver's USB port.
        #[arg(long)]
        device: PathBuf,
        /// Which pair, for a receiver with two bands.
        #[arg(long, value_enum)]
        bands: Option<Bands>,
        #[arg(long, default_value_t = capture::HOURS_USUAL, value_parser = capture::parse_hours)]
        hours: f64,
    },
    /// Report whether the raw logs are worth submitting.
    Check { directory: PathBuf },
    /// Average the receiver's own fixes: a position good to meters, without
    /// CSRS-PPP.
    Average { directory: PathBuf },
    /// Measure the survey's antenna from another's, recorded at the same
    /// time nearby, by GPS L1 carrier phase.  Writes baseline.json.
    Baseline {
        directory: PathBuf,
        /// The other survey, with its result.json from two bands.
        #[arg(long)]
        from: PathBuf,
        /// Where RTKLIB's convbin and rnx2rtkp are, if not in PATH.
        #[arg(long)]
        rtklib: Option<PathBuf>,
    },
    /// Read the .sum file CSRS-PPP returns, and write result.json.
    Import {
        directory: PathBuf,
        summary: PathBuf,
    },
    /// Write the RINEX observation file for CSRS-PPP.
    Rinex { directory: PathBuf },
    /// Send the survey to CSRS-PPP as static, in ITRF, and fetch the
    /// results.
    Submit {
        directory: PathBuf,
        /// Submit in spite of what `check` warns of, or before the
        /// products are out.
        #[arg(long)]
        anyway: bool,
        /// Another service, to test with.
        #[arg(long, hide = true, default_value = service::ADDRESS)]
        service: String,
    },
    /// Fetch the results of the last submission, if `submit` could not.
    Fetch {
        directory: PathBuf,
        /// Another service, to test with.
        #[arg(long, hide = true, default_value = service::ADDRESS)]
        service: String,
    },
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
        Command::Average { directory } => {
            let log = Log::read(&Survey::open(&directory)?.raw_logs()?)?;
            write!(stdout(), "{}", Average::new(&log.fixes)?)?;
        }
        Command::Baseline {
            directory,
            from,
            rtklib,
        } => {
            let survey = Survey::open(&directory)?;
            let baseline = Baseline::measure(&survey, &Survey::open(&from)?, &Rtklib::new(rtklib))?;
            let path = survey.baseline_path();
            fs::write(&path, serde_json::to_string_pretty(&baseline)? + "\n")
                .with_context(|| format!("cannot write {}", path.display()))?;
            write!(stdout(), "{baseline}")?;
            writeln!(stdout(), "wrote {}", path.display())?;
        }
        Command::Import { directory, summary } => {
            let survey = Survey::open(&directory)?;
            let text = fs::read_to_string(&summary)
                .with_context(|| format!("cannot read {}", summary.display()))?;
            let position = Position::parse(&text, &survey.settings.marker)?;
            let log = Log::read(&survey.raw_logs()?)?;
            if let [first, .., last] = log.times[..] {
                position.within(first.civil(), last.civil())?;
            }
            let path = survey.result_path();
            fs::write(&path, serde_json::to_string_pretty(&position)? + "\n")
                .with_context(|| format!("cannot write {}", path.display()))?;
            write!(stdout(), "{position}")?;
            writeln!(stdout(), "wrote {}", path.display())?;
        }
        Command::Rinex { directory } => {
            let survey = Survey::open(&directory)?;
            let log = Log::read(&survey.raw_logs()?)?;
            let header = rinex::Header::new(&survey.settings, &log)?;
            let path = survey.rinex_path(header.year());
            rinex::write_file(&path, &header, &log.epochs)
                .with_context(|| format!("cannot write {}", path.display()))?;
            writeln!(stdout(), "wrote {}", path.display())?;
            for problem in Report::new(&log).problems() {
                writeln!(stdout(), "warning: {problem}")?;
            }
        }
        Command::Submit {
            directory,
            anyway,
            service,
        } => {
            let survey = Survey::open(&directory)?;
            let account = Account::read(&Account::path()?)?;
            let summary = submit::submit(&survey, &account, &Service::new(&service), anyway)?;
            tell_next(&directory, &summary)?;
        }
        Command::Fetch { directory, service } => {
            let summary = submit::fetch(&Survey::open(&directory)?, &Service::new(&service))?;
            tell_next(&directory, &summary)?;
        }
    }
    Ok(())
}

/// Says what to do with a summary fetched.
fn tell_next(directory: &Path, summary: &Path) -> io::Result<()> {
    writeln!(
        stdout(),
        "next: gps-survey import {} {}",
        directory.display(),
        summary.display()
    )
}
