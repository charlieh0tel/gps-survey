//! Reads a receiver's raw UBX logs.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use jiff::ToSpan;
use jiff::civil::{Date, DateTime, date};
use thiserror::Error;
use ublox_ubx::frame::Deframer;
use ublox_ubx::message::Message;
use ublox_ubx::mon::MonVer;
use ublox_ubx::nav::NavPvt;
use ublox_ubx::rxm::RxmRawx;

use crate::signal::identify;
use crate::track::{Observation, Tracker};

/// Seconds between the epochs kept.  CSRS-PPP uses static data at this
/// interval, whatever it is sent.
pub(crate) const INTERVAL: i64 = 30;

/// Room for an RXM-RAWX of 255 measurements.
pub(crate) const PAYLOAD_MOST: usize = 8192;

const CHUNK: usize = 1 << 16;

const NANOSECONDS_PER_SECOND: i64 = 1_000_000_000;
const NANOSECONDS_PER_MILLISECOND: i64 = 1_000_000;
pub(crate) const SECONDS_PER_HOUR: f64 = 3600.0;
const SECONDS_PER_WEEK: i64 = 604_800;

/// Nanoseconds of GPS time since its start, 1980-01-06.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GpsTime(i64);

impl GpsTime {
    /// The date GPS time counts from.
    const START: Date = date(1980, 1, 6);

    #[expect(
        clippy::cast_possible_truncation,
        reason = "a time of week in nanoseconds is under 2^50"
    )]
    pub(crate) fn new(week: u16, time_of_week: f64) -> Self {
        let within = (time_of_week * NANOSECONDS_PER_SECOND as f64).round() as i64;
        Self(i64::from(week) * SECONDS_PER_WEEK * NANOSECONDS_PER_SECOND + within)
    }

    const fn milliseconds(self) -> i64 {
        self.0 / NANOSECONDS_PER_MILLISECOND
    }

    /// The nearest whole second.
    const fn nearest_second(self) -> i64 {
        (self.0 + NANOSECONDS_PER_SECOND / 2) / NANOSECONDS_PER_SECOND
    }

    pub(crate) fn seconds_since(self, earlier: Self) -> f64 {
        (self.0 - earlier.0) as f64 / NANOSECONDS_PER_SECOND as f64
    }

    /// The calendar date and time, still of GPS time.
    pub(crate) fn civil(self) -> DateTime {
        Self::START.at(0, 0, 0, 0) + self.0.nanoseconds()
    }
}

/// What went wrong with a raw log.
#[derive(Debug, Error)]
pub(crate) enum LogError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("the logs are of two receivers: {0:?} and {1:?}")]
    Receivers(Box<Receiver>, Box<Receiver>),
}

/// The receiver, as its MON-VER tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Receiver {
    /// Such as `ZED-F9T-20B`; empty if it does not say.
    pub(crate) model: String,
    /// Such as `TIM 2.25`.
    pub(crate) firmware: String,
}

impl Receiver {
    fn new(version: &MonVer<'_>) -> Self {
        let extension = |name: &str| {
            version.extensions().find_map(|extension| {
                String::from_utf8_lossy(extension)
                    .strip_prefix(name)
                    .map(str::to_owned)
            })
        };
        Self {
            model: extension("MOD=").unwrap_or_default(),
            firmware: extension("FWVER=")
                .unwrap_or_else(|| String::from_utf8_lossy(version.software).into_owned()),
        }
    }
}

/// One of the epochs kept.
#[derive(Clone, Debug)]
pub(crate) struct Epoch {
    pub(crate) time: GpsTime,
    pub(crate) observations: Vec<Observation>,
}

/// What the raw logs hold, for the report and the RINEX file.
#[derive(Debug, Default)]
pub(crate) struct Log {
    pub(crate) receiver: Option<Receiver>,
    /// The receiver's last good fix: earth-centered, in meters.
    pub(crate) position: Option<[f64; 3]>,
    /// Every epoch's time, kept or not.
    pub(crate) times: Vec<GpsTime>,
    /// The epochs nearest each multiple of [`INTERVAL`].
    pub(crate) epochs: Vec<Epoch>,
    /// Frames that failed their checks.
    pub(crate) bad_frames: usize,
    /// Epochs left out because the receiver did not yet know the time.
    pub(crate) unsettled: usize,
    /// Epochs left out for not being later than the one before.
    pub(crate) disordered: usize,
    /// Epochs at which the receiver reset its clock.
    pub(crate) clock_resets: usize,
}

impl Log {
    /// Reads logs, in their order, as one.
    pub(crate) fn read(paths: &[PathBuf]) -> Result<Self, LogError> {
        let mut reader = Reader::default();
        for path in paths {
            reader.read_file(path)?;
        }
        Ok(reader.log)
    }
}

/// Reads logs one after another.
#[derive(Debug, Default)]
struct Reader {
    log: Log,
    tracker: Tracker,
}

impl Reader {
    fn read_file(&mut self, path: &Path) -> Result<(), LogError> {
        let failed = |source| LogError::Io {
            path: path.to_owned(),
            source,
        };
        let mut file = BufReader::with_capacity(CHUNK, File::open(path).map_err(failed)?);
        self.read_stream(&mut file, failed)
    }

    fn read_stream(
        &mut self,
        stream: &mut impl Read,
        failed: impl Fn(io::Error) -> LogError,
    ) -> Result<(), LogError> {
        let mut deframer = Deframer::<PAYLOAD_MOST>::new();
        let mut chunk = vec![0; CHUNK];
        loop {
            let length = stream.read(&mut chunk).map_err(&failed)?;
            if length == 0 {
                return Ok(());
            }
            for byte in &chunk[..length] {
                match deframer.push(*byte) {
                    Some(Ok(frame)) => {
                        if let Some(message) = Message::parse(frame) {
                            self.take(&message)?;
                        }
                    }
                    Some(Err(_)) => self.log.bad_frames += 1,
                    None => {}
                }
            }
        }
    }

    fn take(&mut self, message: &Message<'_>) -> Result<(), LogError> {
        match message {
            Message::RxmRawx(raw) => self.take_epoch(raw),
            Message::NavPvt(fix) if fix.fix_ok && !fix.position_invalid => {
                self.log.position = Some(earth_centered(fix));
            }
            Message::MonVer(version) => {
                let receiver = Receiver::new(version);
                match self.log.receiver.take() {
                    Some(before) if before != receiver => {
                        return Err(LogError::Receivers(Box::new(before), Box::new(receiver)));
                    }
                    _ => self.log.receiver = Some(receiver),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn take_epoch(&mut self, raw: &RxmRawx<'_>) {
        // After a start or a change of signals an F9T counts from week 0,
        // then guesses.  Its time is right once it has the leap seconds.
        if !raw.header.leap_seconds_known {
            self.log.unsettled += 1;
            return;
        }
        let time = GpsTime::new(
            raw.header.week,
            f64::from_bits(raw.header.receiver_time_of_week.0),
        );
        if self.log.times.last().is_some_and(|last| time <= *last) {
            self.log.disordered += 1;
            return;
        }
        self.log.times.push(time);
        self.log.clock_resets += usize::from(raw.header.clock_reset);
        let second = time.nearest_second();
        let kept = second % INTERVAL == 0
            && self
                .log
                .epochs
                .last()
                .is_none_or(|epoch| epoch.time.nearest_second() != second);
        let mut observations: Vec<_> = raw
            .measurements()
            .filter_map(|measurement| {
                let signal = identify(measurement.system, measurement.id, measurement.signal_id)?;
                Some(self.tracker.observe(
                    time.milliseconds(),
                    raw.header.clock_reset,
                    kept,
                    signal,
                    &measurement,
                ))
            })
            .collect();
        if kept {
            observations.sort_by_key(|observation| (observation.satellite, observation.code));
            self.log.epochs.push(Epoch { time, observations });
        }
    }
}

/// A fix's position in WGS 84's earth-centered axes, in meters.
fn earth_centered(fix: &NavPvt) -> [f64; 3] {
    const SEMI_MAJOR_AXIS: f64 = 6_378_137.0;
    const FLATTENING: f64 = 1.0 / 298.257_223_563;
    const ECCENTRICITY_SQUARED: f64 = FLATTENING * (2.0 - FLATTENING);
    const DEGREES: f64 = 1e-7;
    const METERS: f64 = 1e-3;

    let latitude = (f64::from(fix.latitude.0) * DEGREES).to_radians();
    let longitude = (f64::from(fix.longitude.0) * DEGREES).to_radians();
    let height = f64::from(fix.height.0) * METERS;
    let radius = SEMI_MAJOR_AXIS / (1.0 - ECCENTRICITY_SQUARED * latitude.sin().powi(2)).sqrt();
    let across = (radius + height) * latitude.cos();
    [
        across * longitude.cos(),
        across * longitude.sin(),
        (radius * (1.0 - ECCENTRICITY_SQUARED) + height) * latitude.sin(),
    ]
}

#[cfg(test)]
mod tests {
    use super::{GpsTime, Log, LogError, Reader};
    use std::path::PathBuf;
    use ublox_ubx::frame::MessageId;
    use ublox_ubx::frame::encode;
    use ublox_ubx::message::{MON_VER, NAV_PVT, RXM_RAWX};

    fn frame(id: MessageId, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0; payload.len() + 8];
        let length = encode(id, payload, &mut out).unwrap();
        out.truncate(length);
        out
    }

    /// An RXM-RAWX with one GPS L1 C/A measurement, all flags good.
    fn raw(time_of_week: f64, lock: u16) -> Vec<u8> {
        let mut payload = vec![0; 48];
        payload[..8].copy_from_slice(&time_of_week.to_le_bytes());
        payload[8..10].copy_from_slice(&2450_u16.to_le_bytes());
        payload[11] = 1;
        payload[12] = 1;
        payload[13] = 1;
        payload[16..24].copy_from_slice(&2.2e7_f64.to_le_bytes());
        payload[24..32].copy_from_slice(&1.1e8_f64.to_le_bytes());
        payload[37] = 5;
        payload[40..42].copy_from_slice(&lock.to_le_bytes());
        payload[42] = 45;
        payload[46] = 0b0111;
        frame(RXM_RAWX, &payload)
    }

    fn version(model: &str) -> Vec<u8> {
        let mut payload = vec![0; 100];
        payload[..3].copy_from_slice(b"EXT");
        payload[40..54].copy_from_slice(b"FWVER=TIM 2.25");
        let model = format!("MOD={model}");
        payload[70..70 + model.len()].copy_from_slice(model.as_bytes());
        frame(MON_VER, &payload)
    }

    fn read(bytes: &[u8]) -> Result<Log, LogError> {
        let mut reader = Reader::default();
        reader.read_stream(&mut &bytes[..], |source| LogError::Io {
            path: PathBuf::new(),
            source,
        })?;
        Ok(reader.log)
    }

    #[test]
    fn gps_time_is_a_calendar_date() {
        // The trial recording's first 30 s epoch.
        let time = GpsTime::new(2451, 2.0 * 86_400.0 + 65_009.993);
        assert_eq!(time.civil().to_string(), "2026-12-29T18:03:29.993");
    }

    #[test]
    fn keeps_the_epoch_nearest_each_half_minute() {
        // The receiver's epochs come 7 ms early, across a half minute.
        let bytes: Vec<u8> = (25_u16..=95)
            .flat_map(|second| raw(f64::from(second) - 0.007, second * 100))
            .collect();
        let log = read(&bytes).unwrap();
        assert_eq!(log.times.len(), 71);
        let seconds: Vec<_> = log
            .epochs
            .iter()
            .map(|epoch| epoch.time.nearest_second() % 604_800)
            .collect();
        assert_eq!(seconds, [30, 60, 90]);
    }

    #[test]
    fn damage_is_counted_and_read_past() {
        let mut damaged = raw(31.0, 1000);
        damaged[20] ^= 1;
        let bytes = [raw(30.0, 0), damaged, raw(60.0, 30_000)].concat();
        let log = read(&bytes).unwrap();
        assert_eq!((log.bad_frames, log.epochs.len()), (1, 2));
    }

    #[test]
    fn an_epoch_not_later_is_left_out() {
        let log = read(&[raw(60.0, 0), raw(60.0, 0), raw(30.0, 0)].concat()).unwrap();
        assert_eq!((log.epochs.len(), log.disordered), (1, 2));
    }

    #[test]
    fn an_epoch_before_the_time_is_known_is_left_out() {
        let mut early = raw(30.0, 0);
        early.truncate(early.len() - 2);
        early[6 + 12] = 0;
        let early = frame(RXM_RAWX, &early[6..]);
        let log = read(&[early, raw(60.0, 0)].concat()).unwrap();
        assert_eq!((log.unsettled, log.times.len()), (1, 1));
    }

    #[test]
    fn names_the_receiver_and_refuses_a_second() {
        let one = version("ZED-F9T-20B");
        let log = read(&[one.clone(), one.clone()].concat()).unwrap();
        let receiver = log.receiver.unwrap();
        assert_eq!(receiver.model, "ZED-F9T-20B");
        assert_eq!(receiver.firmware, "TIM 2.25");
        assert!(matches!(
            read(&[one, version("NEO-M8T-0")].concat()),
            Err(LogError::Receivers(..))
        ));
    }

    #[test]
    fn a_good_fix_gives_an_earth_centered_position() {
        let mut payload = vec![0; 92];
        payload[20] = 3;
        payload[21] = 1;
        payload[24..28].copy_from_slice(&900_000_000_i32.to_le_bytes());
        payload[32..36].copy_from_slice(&1000_i32.to_le_bytes());
        let [x, y, z] = read(&frame(NAV_PVT, &payload)).unwrap().position.unwrap();
        assert!(x.abs() < 1e-6 && (y - 6_378_138.0).abs() < 1e-6 && z.abs() < 1e-6);
        payload[21] = 0;
        assert!(read(&frame(NAV_PVT, &payload)).unwrap().position.is_none());
    }
}
