//! Records a receiver for a set time, through failures of its port.

use std::fs::{File, remove_file};
use std::io::{self, Write, stderr};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use thiserror::Error;
use ublox_ubx::frame::Deframer;
use ublox_ubx::message::Message;

use crate::log::{PAYLOAD_MOST, SECONDS_PER_HOUR};
use crate::receiver::{Bands, Identity, Receiver, ReceiverError, Tracking};
use crate::survey::Survey;

/// A USB port ignores its speed, but must be given one.
const BAUD: u32 = 115_200;

const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// A receiver without raw data for this long has failed, whatever else it
/// sends: it measures every second.
const SILENCE_MOST: Duration = Duration::from_secs(10);

/// Without satellites for this long, the antenna is worth a look.
const BLIND_MOST: Duration = Duration::from_secs(60);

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
    #[error("no raw data from the receiver for {} s", SILENCE_MOST.as_secs())]
    Silent,
    #[error("the receiver was lost before the time was up")]
    Lost,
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
    let (mut receiver, identity) = start(survey, device, bands, None)?;
    loop {
        let mut watch = Watch::new(Instant::now());
        let outcome = record(&mut receiver, &mut watch, end);
        let epochs = watch.epochs;
        match outcome {
            Ok(()) => {
                tell(&format!("done, {epochs} epochs in this log"));
                return Ok(());
            }
            Err(error) => tell(&format!("stopped, {epochs} epochs in this log: {error}")),
        }
        // Closes the port, which must be free to be opened again.
        drop(receiver);
        receiver = loop {
            sleep(RETRY);
            if Instant::now() >= end {
                return Err(CaptureError::Lost);
            }
            match start(survey, device, bands, Some(&identity)) {
                Ok((receiver, _)) => break receiver,
                Err(error) => tell(&format!("cannot restart: {error}")),
            }
        };
    }
}

type Recording = Receiver<Box<dyn serialport::SerialPort>, File>;

/// Begins a log.  Only `expected`, if given, is recorded: anything else
/// on the port is left as it is.
fn start(
    survey: &Survey,
    device: &Path,
    bands: Option<Bands>,
    expected: Option<&Identity>,
) -> Result<(Recording, Identity), CaptureError> {
    let name = device.display().to_string();
    let port = serialport::new(&name, BAUD)
        .timeout(READ_TIMEOUT)
        .open()
        .map_err(|error| CaptureError::Port(name, error))?;
    let mut receiver = Receiver::new(port, Vec::new());
    let identity = receiver.identify()?;
    if expected.is_some_and(|expected| *expected != identity) {
        return Err(ReceiverError::Another.into());
    }
    let time = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
    let path = survey.raw_log_path(&time);
    let failed = |error| CaptureError::File(path.display().to_string(), error);
    let file = File::create_new(&path).map_err(failed)?;
    let mut receiver = receiver.log_to(file).map_err(|error| {
        // A full disk would else gather an empty log at every try.
        let _ = remove_file(&path);
        failed(error)
    })?;
    let tracking = receiver.configure(&identity, bands)?;
    tell(&format!(
        "recording to {}; signals {}",
        path.display(),
        match tracking {
            Tracking::Restarted => "changed",
            Tracking::Kept => "as they were",
        }
    ));
    Ok((receiver, identity))
}

fn record(receiver: &mut Recording, watch: &mut Watch, end: Instant) -> Result<(), CaptureError> {
    while Instant::now() < end {
        let bytes = receiver.pump().map_err(ReceiverError::from)?;
        match watch.see(bytes, Instant::now())? {
            Some(Change::Blind) => tell("no satellites: is the antenna connected and powered?"),
            Some(Change::Sighted) => tell("satellites again"),
            None => {}
        }
    }
    Ok(())
}

/// What a receiver's raw data has come to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Blind,
    Sighted,
}

/// Watches that raw data keeps coming, and with satellites in it.
#[derive(Debug)]
struct Watch {
    deframer: Deframer<PAYLOAD_MOST>,
    /// When raw data last came.
    raw: Instant,
    /// When raw data last had a satellite.
    sighted: Instant,
    /// Whether the want of satellites has been told.
    blind: bool,
    /// The epochs of raw data that had a satellite.
    epochs: u64,
}

impl Watch {
    fn new(now: Instant) -> Self {
        Self {
            deframer: Deframer::new(),
            raw: now,
            sighted: now,
            blind: false,
            epochs: 0,
        }
    }

    /// Takes what was read, perhaps nothing, up to `now`.
    fn see(&mut self, bytes: &[u8], now: Instant) -> Result<Option<Change>, CaptureError> {
        for byte in bytes {
            if let Some(Ok(frame)) = self.deframer.push(*byte)
                && let Some(Message::RxmRawx(raw)) = Message::parse(frame)
            {
                self.raw = now;
                if raw.header.measurements > 0 {
                    self.sighted = now;
                    self.epochs += 1;
                }
            }
        }
        if now.duration_since(self.raw) > SILENCE_MOST {
            return Err(CaptureError::Silent);
        }
        let blind =
            now.duration_since(self.sighted) > BLIND_MOST || (self.blind && self.sighted != now);
        let change = match (self.blind, blind) {
            (false, true) => Some(Change::Blind),
            (true, false) => Some(Change::Sighted),
            _ => None,
        };
        self.blind = blind;
        Ok(change)
    }
}

/// Tells the user, with the time: a recording is looked back on.
///
/// A terminal gone or a disk full must not end it, so a failure to tell
/// is let go.
fn tell(text: &str) {
    let time = Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ");
    let _ = writeln!(stderr(), "{time} {text}");
}

#[cfg(test)]
mod tests {
    use super::{BLIND_MOST, CaptureError, Change, SILENCE_MOST, Watch, parse_hours};
    use std::time::{Duration, Instant};
    use ublox_ubx::frame::encode;
    use ublox_ubx::message::{NAV_PVT, RXM_RAWX};

    const SECOND: Duration = Duration::from_secs(1);

    /// A frame of raw data on so many satellites.
    fn raw(satellites: u8) -> Vec<u8> {
        let mut payload = vec![0; 16 + 32 * usize::from(satellites)];
        payload[11] = satellites;
        frame(RXM_RAWX, &payload)
    }

    fn frame(id: ublox_ubx::frame::MessageId, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0; payload.len() + 8];
        encode(id, payload, &mut frame).unwrap();
        frame
    }

    #[test]
    fn other_messages_do_not_hide_the_loss_of_raw_data() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        assert_eq!(watch.see(&raw(5), start + SECOND).unwrap(), None);
        let fix = frame(NAV_PVT, &[0; 92]);
        let last = start + SECOND + SILENCE_MOST;
        assert_eq!(watch.see(&fix, last).unwrap(), None);
        assert!(matches!(
            watch.see(&fix, last + SECOND),
            Err(CaptureError::Silent)
        ));
        assert_eq!(watch.epochs, 1);
    }

    #[test]
    fn the_loss_of_satellites_is_told_once_and_their_return() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        let blind = u32::try_from(BLIND_MOST.as_secs()).unwrap() + 1;
        for second in 1..blind {
            let change = watch.see(&raw(0), start + SECOND * second).unwrap();
            assert_eq!(change, None);
        }
        let mut see = |satellites, second| {
            watch
                .see(&raw(satellites), start + SECOND * (blind + second))
                .unwrap()
        };
        assert_eq!(see(0, 0), Some(Change::Blind));
        assert_eq!(see(0, 1), None);
        assert_eq!(see(4, 2), Some(Change::Sighted));
        assert_eq!(see(4, 3), None);
        assert_eq!(watch.epochs, 2);
    }

    #[test]
    fn hours_are_a_sane_time() {
        assert_eq!(parse_hours("0.5"), Ok(0.5));
        for wrong in ["0", "-1", "nan", "inf", "1000", "day"] {
            assert!(parse_hours(wrong).is_err(), "{wrong}");
        }
    }
}
