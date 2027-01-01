//! Reads a receiver's raw UBX logs.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use gps_types::codec::Coded;
use gps_types::units::Milliseconds;
use jiff::ToSpan;
use jiff::civil::{Date, DateTime, date};
use thiserror::Error;
use ublox_ubx::frame::{Deframer, Frame, FrameError};
use ublox_ubx::gnss::Signal;
use ublox_ubx::message::Message;
use ublox_ubx::mon::MonVer;
use ublox_ubx::nav::{FixType, NavPvt};
use ublox_ubx::rxm::RxmRawx;

use crate::coordinates::{EarthCentered, Geodetic};
use crate::signal::identify;
use crate::track::{Observation, Tracker};

/// Seconds between the epochs kept.  CSRS-PPP uses static data at this
/// interval, whatever it is sent.
pub(crate) const INTERVAL: i64 = 30;

/// Room for an RXM-RAWX of 255 measurements.
pub(crate) const PAYLOAD_MOST: usize = 8192;

/// Seconds ahead of the epoch after it at which an epoch's time is false.
const FALSE_LEAP: f64 = 60.0;

const CHUNK: usize = 1 << 16;

const NANOSECONDS_PER_SECOND: i64 = 1_000_000_000;
const NANOSECONDS_PER_MILLISECOND: i64 = 1_000_000;
pub(crate) const SECONDS_PER_HOUR: f64 = 3600.0;
const SECONDS_PER_WEEK: i64 = 604_800;

/// The step of RINEX's times, 0.1 us: rounded to it here, a time is
/// never written as 60 seconds.
const NANOSECONDS_PER_STEP: i64 = 100;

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
        const STEPS_PER_SECOND: i64 = NANOSECONDS_PER_SECOND / NANOSECONDS_PER_STEP;
        let steps = (time_of_week * STEPS_PER_SECOND as f64).round() as i64;
        let within = steps * NANOSECONDS_PER_STEP;
        Self(i64::from(week) * SECONDS_PER_WEEK * NANOSECONDS_PER_SECOND + within)
    }

    /// How long after `earlier` this is, each cut to its millisecond.
    pub(crate) const fn milliseconds_since(self, earlier: Self) -> Milliseconds<i64> {
        Milliseconds(self.0 / NANOSECONDS_PER_MILLISECOND - earlier.0 / NANOSECONDS_PER_MILLISECOND)
    }

    /// The nearest whole second.
    pub(crate) const fn nearest_second(self) -> i64 {
        (self.0 + NANOSECONDS_PER_SECOND / 2) / NANOSECONDS_PER_SECOND
    }

    pub(crate) fn seconds_since(self, earlier: Self) -> f64 {
        (self.0 - earlier.0) as f64 / NANOSECONDS_PER_SECOND as f64
    }

    /// The time so many seconds later, to the nanosecond.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a recording's seconds are few"
    )]
    pub(crate) fn plus_seconds(self, seconds: f64) -> Self {
        Self(self.0 + (seconds * NANOSECONDS_PER_SECOND as f64) as i64)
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

/// One of the receiver's own 3D fixes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fix {
    /// That of the last epoch: right to a second.
    pub(crate) time: GpsTime,
    pub(crate) position: EarthCentered,
}

/// What the raw logs hold, for the report and the RINEX file.
#[derive(Debug, Default)]
pub(crate) struct Log {
    pub(crate) receiver: Option<Receiver>,
    /// The receiver's last good fix.
    pub(crate) position: Option<EarthCentered>,
    /// Every good 3D fix made since the receiver knew the time.  One in
    /// position hold makes none.
    pub(crate) fixes: Vec<Fix>,
    /// Every epoch's time, kept or not.
    pub(crate) times: Vec<GpsTime>,
    /// The first epoch within half a second of each multiple of
    /// [`INTERVAL`]: the only one, at a measurement a second.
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
    /// Reads logs as one, in the order of their first epochs: their names
    /// have the host's time, which may have been set back.
    pub(crate) fn read(paths: &[PathBuf]) -> Result<Self, LogError> {
        let mut starts = paths
            .iter()
            .map(|path| Ok((first_time(path)?, path)))
            .collect::<Result<Vec<_>, LogError>>()?;
        starts.sort();
        let mut reader = Reader::default();
        for (_, path) in starts {
            reader.read_file(path)?;
        }
        Ok(reader.log)
    }
}

/// Gives `take` each frame of a file, or its damage, until it returns
/// false.
fn frames(
    path: &Path,
    take: impl FnMut(Result<Frame<'_>, FrameError>) -> Result<bool, LogError>,
) -> Result<(), LogError> {
    let failed = |source| LogError::Io {
        path: path.to_owned(),
        source,
    };
    let mut file = BufReader::with_capacity(CHUNK, File::open(path).map_err(failed)?);
    frames_of(&mut file, failed, take)
}

fn frames_of(
    stream: &mut impl Read,
    failed: impl Fn(io::Error) -> LogError,
    mut take: impl FnMut(Result<Frame<'_>, FrameError>) -> Result<bool, LogError>,
) -> Result<(), LogError> {
    let mut deframer = Deframer::<PAYLOAD_MOST>::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        let length = stream.read(&mut chunk).map_err(&failed)?;
        if length == 0 {
            return Ok(());
        }
        for byte in &chunk[..length] {
            if let Some(frame) = deframer.push(*byte)
                && !take(frame)?
            {
                return Ok(());
            }
        }
    }
}

/// An epoch's time, if the receiver knows it.  After a start or a change
/// of signals an F9T counts from week 0, then guesses.  Its time is right
/// once it has the leap seconds.
fn settled_time(raw: &RxmRawx<'_>) -> Option<GpsTime> {
    raw.header.leap_seconds_known.then(|| {
        GpsTime::new(
            raw.header.week.0,
            f64::from_bits(raw.header.receiver_time_of_week.bits),
        )
    })
}

/// A log's first epoch whose time is known.
fn first_time(path: &Path) -> Result<Option<GpsTime>, LogError> {
    let mut first = None;
    frames(path, |frame| {
        if let Ok(frame) = frame
            && let Some(Message::RxmRawx(raw)) = Message::parse(frame)
        {
            first = settled_time(&raw);
        }
        Ok(first.is_none())
    })?;
    Ok(first)
}

/// Reads logs one after another.
#[derive(Debug, Default)]
struct Reader {
    log: Log,
    tracker: Tracker,
    /// The last epoch's time, if the receiver knew it.
    now: Option<GpsTime>,
}

impl Reader {
    fn read_file(&mut self, path: &Path) -> Result<(), LogError> {
        frames(path, |frame| {
            self.take_frame(frame)?;
            Ok(true)
        })
    }

    fn take_frame(&mut self, frame: Result<Frame<'_>, FrameError>) -> Result<(), LogError> {
        match frame {
            Ok(frame) => Message::parse(frame).map_or(Ok(()), |message| self.take(&message)),
            Err(_) => {
                self.log.bad_frames += 1;
                Ok(())
            }
        }
    }

    fn take(&mut self, message: &Message<'_>) -> Result<(), LogError> {
        match message {
            Message::RxmRawx(raw) => self.take_epoch(raw),
            Message::NavPvt(fix) if fix.fix_ok && !fix.position_invalid => {
                let position = geodetic(fix).earth_centered();
                self.log.position = Some(position);
                if fix.fix_type == Coded::Known(FixType::ThreeD)
                    && let Some(time) = self.now
                {
                    self.log.fixes.push(Fix { time, position });
                }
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

    /// Takes back the last epoch if its time was false: far ahead of both
    /// the one before it and `time`, the next.  Else all that followed
    /// would seem out of order.
    fn forget_false_time(&mut self, time: GpsTime) {
        if let [.., before, last] = self.log.times[..]
            && before < time
            && last.seconds_since(time) > FALSE_LEAP
        {
            self.log.times.pop();
            self.log.epochs.pop_if(|epoch| epoch.time == last);
            self.log.disordered += 1;
        }
    }

    fn take_epoch(&mut self, raw: &RxmRawx<'_>) {
        self.now = settled_time(raw);
        let Some(time) = self.now else {
            self.log.unsettled += 1;
            return;
        };
        self.forget_false_time(time);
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
                // Not `RxmRawx::signal_kind`: it names none of an M8's,
                // whose `sigId` is reserved.  That is 0, which is right
                // for the L1 signals that are all an M8 has.
                let signal = Signal::new(measurement.system.known()?, measurement.signal_id)?;
                let signal = identify(measurement.id, signal)?;
                Some(
                    self.tracker
                        .observe(time, raw.header.clock_reset, kept, signal, &measurement),
                )
            })
            .collect();
        if kept {
            observations.sort_by_key(|observation| (observation.satellite, observation.code));
            self.log.epochs.push(Epoch { time, observations });
        }
    }
}

/// A fix's position.
fn geodetic(fix: &NavPvt) -> Geodetic {
    const DEGREES: f64 = 1e-7;
    const METERS: f64 = 1e-3;
    Geodetic {
        latitude: (f64::from(fix.latitude.0) * DEGREES).to_radians(),
        longitude: (f64::from(fix.longitude.0) * DEGREES).to_radians(),
        height: f64::from(fix.height.0) * METERS,
    }
}

#[cfg(test)]
mod tests {
    use super::{GpsTime, Log, LogError, Reader, frames_of};
    use crate::coordinates::EarthCentered;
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
        let failed = |source| LogError::Io {
            path: PathBuf::new(),
            source,
        };
        frames_of(&mut &bytes[..], failed, |frame| {
            reader.take_frame(frame)?;
            Ok(true)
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
        let EarthCentered { x, y, z } = read(&frame(NAV_PVT, &payload)).unwrap().position.unwrap();
        assert!(x.abs() < 1e-6 && (y - 6_378_138.0).abs() < 1e-6 && z.abs() < 1e-6);
        payload[21] = 0;
        assert!(read(&frame(NAV_PVT, &payload)).unwrap().position.is_none());
    }

    #[test]
    fn only_a_3d_fix_at_a_known_time_is_kept_to_average() {
        const TIME_ONLY: u8 = 5;
        let fix = |kind| {
            let mut payload = vec![0; 92];
            payload[20] = kind;
            payload[21] = 1;
            frame(NAV_PVT, &payload)
        };
        let log = read(&[fix(3), raw(30.0, 0), fix(3), fix(TIME_ONLY)].concat()).unwrap();
        assert_eq!(log.fixes.len(), 1);
        assert_eq!(log.fixes[0].time, log.times[0]);
    }

    #[test]
    fn one_false_time_does_not_lose_what_follows() {
        let epochs = [30.0, 60.0, 86_490.0, 90.0, 120.0].map(|time| raw(time, 0));
        let log = read(&epochs.concat()).unwrap();
        let seconds: Vec<_> = log
            .epochs
            .iter()
            .map(|epoch| epoch.time.nearest_second() % 604_800)
            .collect();
        assert_eq!(seconds, [30, 60, 90, 120]);
        assert_eq!((log.times.len(), log.disordered), (4, 1));
    }

    #[test]
    fn a_time_just_under_a_minute_is_not_sixty_seconds() {
        let time = GpsTime::new(2451, 119.999_999_96);
        assert_eq!(time.civil().second(), 0);
    }

    #[test]
    fn logs_are_read_in_the_order_of_their_times() {
        let directory = tempfile::tempdir().unwrap();
        let paths = [("a.ubx", 60.0), ("b.ubx", 30.0)].map(|(name, time)| {
            let path = directory.path().join(name);
            std::fs::write(&path, raw(time, 0)).unwrap();
            path
        });
        let log = Log::read(&paths).unwrap();
        assert_eq!((log.epochs.len(), log.disordered), (2, 0));
    }
}
