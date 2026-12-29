//! Records a receiver for a set time, through failures of its port.

use std::fs::File;
use std::io;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use thiserror::Error;

use crate::log::SECONDS_PER_HOUR;
use crate::receiver::{Bands, Receiver, ReceiverError, Tracking};
use crate::survey::Survey;

/// A USB port ignores its speed, but must be given one.
const BAUD: u32 = 115_200;

const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// A receiver silent this long has failed: it sends every second.
const SILENCE_MOST: Duration = Duration::from_secs(10);

const RETRY: Duration = Duration::from_secs(10);

const HOURS_PER_DAY: f64 = 24.0;
const DAYS_MOST: f64 = 31.0;
const HOURS_MOST: f64 = HOURS_PER_DAY * DAYS_MOST;

/// How long to record unless told: CSRS-PPP does best on a whole day.
pub(crate) const HOURS_USUAL: f64 = HOURS_PER_DAY;

/// Why a recording stopped.
#[derive(Debug, Error)]
pub(crate) enum CaptureError {
    #[error("{0}: {1}")]
    Port(String, serialport::Error),
    #[error("{0}: {1}")]
    File(String, io::Error),
    #[error(transparent)]
    Receiver(#[from] ReceiverError),
    #[error("nothing from the receiver for {} s", SILENCE_MOST.as_secs())]
    Silent,
}

pub(crate) fn parse_hours(text: &str) -> Result<f64, String> {
    text.parse()
        .ok()
        .filter(|hours| *hours > 0.0 && *hours <= HOURS_MOST)
        .ok_or_else(|| format!("not a number of hours up to {HOURS_MOST}"))
}

/// Records for `hours`.  A failure to start is returned; after a start,
/// each failure is told and a new file begun, until the time is up.
pub(crate) fn run(
    survey: &Survey,
    device: &Path,
    bands: Option<Bands>,
    hours: f64,
) -> Result<(), CaptureError> {
    let end = Instant::now() + Duration::from_secs_f64(hours * SECONDS_PER_HOUR);
    let mut receiver = start(survey, device, bands)?;
    loop {
        match record(&mut receiver, end) {
            Ok(()) => {
                tell("done");
                return Ok(());
            }
            Err(error) => tell(&format!("stopped: {error}")),
        }
        // Closes the port, which must be free to be opened again.
        drop(receiver);
        receiver = loop {
            sleep(RETRY);
            if Instant::now() >= end {
                tell("done, with the receiver lost");
                return Ok(());
            }
            match start(survey, device, bands) {
                Ok(receiver) => break receiver,
                Err(error) => tell(&format!("cannot restart: {error}")),
            }
        };
    }
}

type Recording = Receiver<Box<dyn serialport::SerialPort>, File>;

fn start(survey: &Survey, device: &Path, bands: Option<Bands>) -> Result<Recording, CaptureError> {
    let name = device.display().to_string();
    let port = serialport::new(&name, BAUD)
        .timeout(READ_TIMEOUT)
        .open()
        .map_err(|error| CaptureError::Port(name, error))?;
    let time = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
    let path = survey.raw_log_path(&time);
    let file = File::create_new(&path)
        .map_err(|error| CaptureError::File(path.display().to_string(), error))?;
    let mut receiver = Receiver::new(port, file);
    let tracking = receiver.configure(bands)?;
    tell(&format!(
        "recording to {}; signals {}",
        path.display(),
        match tracking {
            Tracking::Restarted => "changed",
            Tracking::Kept => "as they were",
        }
    ));
    Ok(receiver)
}

fn record(receiver: &mut Recording, end: Instant) -> Result<(), CaptureError> {
    let mut heard = Instant::now();
    while Instant::now() < end {
        if !receiver.pump().map_err(ReceiverError::from)?.is_empty() {
            heard = Instant::now();
        } else if heard.elapsed() > SILENCE_MOST {
            return Err(CaptureError::Silent);
        }
    }
    Ok(())
}

/// Tells the user, with the time: a recording is looked back on.
fn tell(text: &str) {
    eprintln!("{} {text}", Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ"));
}

#[cfg(test)]
mod tests {
    use super::parse_hours;

    #[test]
    fn hours_are_a_sane_time() {
        assert_eq!(parse_hours("0.5"), Ok(0.5));
        for wrong in ["0", "-1", "nan", "inf", "1000", "day"] {
            assert!(parse_hours(wrong).is_err(), "{wrong}");
        }
    }
}
