//! Submits a survey to CSRS-PPP and fetches its results.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use thiserror::Error;

use crate::account::Account;
use crate::check::Report;
use crate::log::{Epoch, Log, LogError};
use crate::rinex::{self, Header, RinexError};
use crate::service::{Key, Service, ServiceError};
use crate::signal::System;
use crate::survey::{Survey, SurveyError};
use crate::tell::tell;

/// Hours after a UTC day's end by which its Rapid products are there.
const RAPID_HOURS: i64 = 18;
/// Minutes after an hour's end by which its Ultra-rapid products are.
const ULTRA_RAPID_MINUTES: i64 = 90;

/// How often to ask for the results: as `PPPdirect` does.
const PAUSE: Duration = Duration::from_secs(10);
/// How long to go on asking.
const WAIT_MOST: Duration = Duration::from_hours(1);

const KEY_FILE: &str = "key.txt";
const ARCHIVE_FILE: &str = "full_output.zip";
const PARTIAL_FILE: &str = "full_output.part";
const SUMMARY_EXTENSION: &str = "sum";

/// Why there are no results.
#[derive(Debug, Error)]
pub(crate) enum SubmitError {
    #[error(transparent)]
    Survey(#[from] SurveyError),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Rinex(#[from] RinexError),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("not submitted, for: {}\n--anyway submits it all the same", .0.join("; "))]
    Problems(Vec<String>),
    #[error("an earlier submission's results are not here: run `fetch`, or remove {}", .0.display())]
    Pending(PathBuf),
    #[error("not submitted: {0}")]
    NotSent(ServiceError),
    #[error(
        "{0}\nCSRS-PPP may have the file all the same: look for its mail or \
         on its page before submitting again"
    )]
    Unclear(ServiceError),
    #[error("{0}")]
    Results(ServiceError),
    #[error("the results are not ready yet: run `fetch` later")]
    Late,
    #[error("nothing in {} was submitted by this program", .0.display())]
    NoSubmission(PathBuf),
    #[error("{} has no key in it", .0.display())]
    NoKey(PathBuf),
    #[error("cannot unpack {} with unzip: {reason}", archive.display())]
    Unpack { archive: PathBuf, reason: String },
    #[error("no .{SUMMARY_EXTENSION} file in {}", .0.display())]
    NoSummary(PathBuf),
}

/// An operation on a path, its failure naming it.
fn on<T>(path: &Path, result: io::Result<T>) -> Result<T, SubmitError> {
    result.map_err(|source| SubmitError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Submits a survey, waits, and gives the path of the summary returned.
/// `anyway` lets it go with what `check` warns of, or too early.
pub(crate) fn submit(
    survey: &Survey,
    account: &Account,
    service: &Service,
    anyway: bool,
) -> Result<PathBuf, SubmitError> {
    if let Some(directory) = newest(survey)?.filter(|path| !path.join(ARCHIVE_FILE).exists()) {
        return Err(SubmitError::Pending(directory));
    }
    let log = Log::read(&survey.raw_logs()?)?;
    let header = Header::new(&survey.settings, &log)?;
    let now = TimeZone::UTC.to_datetime(Timestamp::now());
    let mut problems = Report::new(&log).problems();
    problems.extend(too_early(&log.epochs, now));
    if !problems.is_empty() && !anyway {
        return Err(SubmitError::Problems(problems));
    }
    let path = survey.rinex_path(header.year());
    on(&path, rinex::write_file(&path, &header, &log.epochs))?;
    let rinex = on(&path, fs::read(&path))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    service.greet().map_err(SubmitError::NotSent)?;
    let directory = survey.submission_path(&now.strftime("%Y%m%dT%H%M%SZ").to_string());
    on(&directory, fs::create_dir_all(&directory))?;
    tell(&format!("submitting {}", path.display()));
    let key = service.submit(account, &name, &rinex).map_err(|error| {
        // Empty, it would only confuse.
        let _ = fs::remove_dir(&directory);
        match error {
            ServiceError::Refused(_) => SubmitError::NotSent(error),
            _ => SubmitError::Unclear(error),
        }
    })?;
    tell(&format!("submitted, with key {key}"));
    let path = directory.join(KEY_FILE);
    on(&path, fs::write(&path, format!("{key}\n")))?;
    complete(service, &directory, PAUSE, WAIT_MOST)
}

/// Fetches the results of the last submission, if they are not here, and
/// gives the path of the summary.
pub(crate) fn fetch(survey: &Survey, service: &Service) -> Result<PathBuf, SubmitError> {
    let directory =
        newest(survey)?.ok_or_else(|| SubmitError::NoSubmission(survey.submissions_path()))?;
    complete(service, &directory, PAUSE, WAIT_MOST)
}

/// The directory of the last submission made by this program: one with a
/// key.  Their names sort by time.
fn newest(survey: &Survey) -> Result<Option<PathBuf>, SubmitError> {
    let directory = survey.submissions_path();
    if !directory.exists() {
        return Ok(None);
    }
    let entries = on(
        &directory,
        fs::read_dir(&directory).and_then(Iterator::collect::<io::Result<Vec<_>>>),
    )?;
    Ok(entries
        .iter()
        .map(fs::DirEntry::path)
        .filter(|path| path.join(KEY_FILE).exists())
        .max())
}

/// Does what is left of a submission: waits for its archive and unpacks
/// it.
fn complete(
    service: &Service,
    directory: &Path,
    pause: Duration,
    most: Duration,
) -> Result<PathBuf, SubmitError> {
    let archive = directory.join(ARCHIVE_FILE);
    if !archive.exists() {
        let path = directory.join(KEY_FILE);
        let key =
            Key::parse(&on(&path, fs::read_to_string(&path))?).ok_or(SubmitError::NoKey(path))?;
        tell("waiting for the results");
        let bytes = wait(service, &key, pause, most)?;
        let partial = directory.join(PARTIAL_FILE);
        on(&partial, fs::write(&partial, bytes))?;
        on(&archive, fs::rename(&partial, &archive))?;
    }
    if summary(directory)?.is_none() {
        unpack(&archive, directory)?;
    }
    summary(directory)?.ok_or_else(|| SubmitError::NoSummary(directory.to_owned()))
}

/// Asks for the results until they are there.  A failure that may pass
/// is only told, as the service works on without us.
fn wait(
    service: &Service,
    key: &Key,
    pause: Duration,
    most: Duration,
) -> Result<Vec<u8>, SubmitError> {
    let end = Instant::now() + most;
    loop {
        match service.results(key) {
            Ok(Some(archive)) => return Ok(archive),
            Ok(None) => {}
            Err(error) if error.may_pass() => tell(&error.to_string()),
            Err(error) => return Err(SubmitError::Results(error)),
        }
        if Instant::now() + pause > end {
            return Err(SubmitError::Late);
        }
        sleep(pause);
    }
}

/// Unpacks an archive beside itself, over nothing that is there.
fn unpack(archive: &Path, directory: &Path) -> Result<(), SubmitError> {
    let failed = |reason| SubmitError::Unpack {
        archive: archive.to_owned(),
        reason,
    };
    let output = Command::new("unzip")
        .args(["-q", "-n"])
        .arg(archive)
        .arg("-d")
        .arg(directory)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| failed(error.to_string()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

/// The summary among the files of a directory.
fn summary(directory: &Path) -> Result<Option<PathBuf>, SubmitError> {
    let entries = on(
        directory,
        fs::read_dir(directory).and_then(Iterator::collect::<io::Result<Vec<_>>>),
    )?;
    Ok(entries.iter().map(fs::DirEntry::path).find(|path| {
        path.extension()
            .is_some_and(|extension| extension == SUMMARY_EXTENSION)
    }))
}

/// What is wrong with submitting these epochs at `now`, in UTC.  GPS
/// time is ahead of UTC, by seconds, which only makes this wait longer.
fn too_early(epochs: &[Epoch], now: DateTime) -> Option<String> {
    let last = epochs.last()?.time.civil();
    let (products, ready) = if needs_galileo(epochs) {
        ("Rapid", rapid_ready(last))
    } else {
        ("Ultra-rapid", ultra_rapid_ready(last))
    };
    (now < ready).then(|| {
        format!(
            "the {products} products it needs are out only at about {} UTC",
            ready.strftime("%Y-%m-%d %H:%M")
        )
    })
}

/// Whether Galileo has the second band, without which it adds little.
/// Only Rapid and Final products have it.
fn needs_galileo(epochs: &[Epoch]) -> bool {
    const FIRST_BAND: char = '1';
    epochs
        .iter()
        .flat_map(|epoch| &epoch.observations)
        .any(|seen| seen.satellite.system == System::Galileo && seen.code.band != FIRST_BAND)
}

fn rapid_ready(last: DateTime) -> DateTime {
    last.date().at(0, 0, 0, 0) + 1.day() + RAPID_HOURS.hours()
}

fn ultra_rapid_ready(last: DateTime) -> DateTime {
    last.date().at(last.hour(), 0, 0, 0) + 1.hour() + ULTRA_RAPID_MINUTES.minutes()
}

#[cfg(test)]
mod tests {
    use super::{ARCHIVE_FILE, KEY_FILE, SubmitError, complete, fetch, newest, submit, too_early};
    use crate::account::Account;
    use crate::log::{Epoch, GpsTime};
    use crate::service::Service;
    use crate::service::tests::{answer, done, serve};
    use crate::signal::identify;
    use crate::survey::Survey;
    use crate::track::Tracker;
    use crate::track::tests::measurement;
    use jiff::civil::date;
    use std::fs;
    use std::time::Duration;
    use tempfile::TempDir;
    use ublox_ubx::message::{
        SIGNAL_GALILEO_E1_C, SIGNAL_GALILEO_E5A_Q, SIGNAL_GPS_L2_CL, SYSTEM_GALILEO, SYSTEM_GPS,
    };

    const PAUSE: Duration = Duration::from_millis(1);
    const MOST: Duration = Duration::from_secs(5);

    /// A survey, with a submission by each name.
    fn survey(submissions: &[&str]) -> (TempDir, Survey) {
        let directory = tempfile::tempdir().unwrap();
        Survey::create(directory.path()).unwrap();
        let survey = Survey::open(directory.path()).unwrap();
        for name in submissions {
            let path = survey.submission_path(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join(KEY_FILE), "abc\n").unwrap();
        }
        (directory, survey)
    }

    #[test]
    fn waits_through_failures_that_may_pass() {
        let (_directory, survey) = survey(&["a"]);
        let path = survey.submission_path("a");
        fs::write(path.join("survey.sum"), "").unwrap();
        let (service, requests) = serve(vec![
            answer("200 OK", "Status: queued\r\n", ""),
            answer("503 Busy", "", ""),
            done("PK"),
        ]);
        let summary = complete(&service, &path, PAUSE, MOST).unwrap();
        assert_eq!(summary, path.join("survey.sum"));
        assert_eq!(fs::read(path.join(ARCHIVE_FILE)).unwrap(), b"PK");
        assert_eq!(requests.join().unwrap().len(), 3);
    }

    #[test]
    fn gives_up_in_time_and_on_an_error_that_stays() {
        let (_directory, survey) = survey(&["a"]);
        let path = survey.submission_path("a");
        let (service, _requests) = serve(vec![answer("200 OK", "", "")]);
        let late = complete(&service, &path, MOST, PAUSE);
        assert!(matches!(late, Err(SubmitError::Late)));
        let (service, _requests) = serve(vec![answer("404 Not Found", "", "")]);
        let gone = complete(&service, &path, PAUSE, MOST);
        assert!(matches!(gone, Err(SubmitError::Results(_))));
        assert!(!path.join(ARCHIVE_FILE).exists());
    }

    #[test]
    fn a_submission_not_fetched_stops_the_next() {
        let (_directory, survey) = survey(&["20260101T000000Z", "20260102T000000Z"]);
        let last = survey.submission_path("20260102T000000Z");
        assert_eq!(newest(&survey).unwrap(), Some(last.clone()));
        let account = Account {
            user_name: "someone".into(),
            email: None,
        };
        // Nothing listens there: it must not come to that.
        let service = Service::new("http://127.0.0.1:1");
        assert!(matches!(
            submit(&survey, &account, &service, true),
            Err(SubmitError::Pending(path)) if path == last
        ));
    }

    #[test]
    fn a_result_put_there_by_hand_is_no_submission() {
        let (directory, survey) = survey(&[]);
        fs::write(directory.path().join("csrs/survey.sum"), "").unwrap();
        assert!(matches!(
            fetch(&survey, &Service::new("http://127.0.0.1:1")),
            Err(SubmitError::NoSubmission(_))
        ));
    }

    #[test]
    fn says_when_the_products_are_not_out() {
        const NOON: f64 = 2.0 * 86_400.0 + 43_230.0;
        let epochs = |signals: &[(u8, u8)]| {
            let time = GpsTime::new(2451, NOON);
            let observations = signals
                .iter()
                .map(|&(system, signal)| {
                    let signal = identify(system, 5, signal).unwrap();
                    Tracker::default().observe(time, false, true, signal, &measurement(1000))
                })
                .collect();
            [Epoch { time, observations }]
        };
        let ultra = epochs(&[
            (SYSTEM_GPS, SIGNAL_GPS_L2_CL),
            (SYSTEM_GALILEO, SIGNAL_GALILEO_E1_C),
        ]);
        let early = too_early(&ultra, date(2026, 12, 29).at(14, 29, 59, 0)).unwrap();
        assert!(early.contains("Ultra-rapid") && early.contains("2026-12-29 14:30"));
        assert_eq!(too_early(&ultra, date(2026, 12, 29).at(14, 30, 0, 0)), None);
        let rapid = epochs(&[(SYSTEM_GALILEO, SIGNAL_GALILEO_E5A_Q)]);
        let early = too_early(&rapid, date(2026, 12, 30).at(17, 59, 0, 0)).unwrap();
        assert!(early.contains("Rapid") && early.contains("2026-12-30 18:00"));
        assert_eq!(too_early(&rapid, date(2026, 12, 30).at(18, 0, 0, 0)), None);
    }
}
