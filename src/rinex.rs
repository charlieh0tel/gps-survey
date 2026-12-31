//! Writes a RINEX 3.04 observation file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use thiserror::Error;

use crate::coordinates::EarthCentered;
use crate::log::{Epoch, GpsTime, INTERVAL, Log};
use crate::signal::{Code, Satellite, System};
use crate::survey::Settings;
use crate::track::{Observation, Phase};

const NANOSECONDS_PER_SECOND: f64 = 1e9;

/// A header line's columns before its label.
const CONTENT_WIDTH: usize = 60;

/// The columns of a header's text fields, and of its widest.
const NAME_WIDTH: usize = 20;
const AGENCY_WIDTH: usize = 40;
const ANTENNA_WIDTH: usize = 16;
const DOME_WIDTH: usize = 4;

/// The columns of an observation's value, and with its two flags.
const VALUE_WIDTH: usize = 14;
const FIELD_WIDTH: usize = VALUE_WIDTH + 2;

/// Pseudorange, phase, Doppler and strength.
const FIELDS_PER_SIGNAL: usize = 4;

/// The loss of lock indicator's bit 0: lock was lost, or may have been.
const LOCK_LOST: char = '1';

/// How many GLONASS satellites a header line holds.
const CHANNELS_PER_LINE: usize = 8;

/// Why a RINEX file cannot be written.
#[derive(Debug, Error)]
pub(crate) enum RinexError {
    #[error("the raw logs have no epoch to keep")]
    NoEpochs,
    #[error("the raw logs do not name the receiver: no MON-VER in them")]
    NoReceiver,
    #[error("no NAV-PVT in the raw logs: set approximate_position in survey.toml")]
    NoPosition,
    #[error("{0} is empty in survey.toml")]
    Empty(&'static str),
    #[error("{name} is not {most} or fewer printable ASCII characters: {value:?}")]
    Text {
        name: &'static str,
        most: usize,
        value: String,
    },
}

/// The file's header.
#[derive(Clone, Debug)]
pub(crate) struct Header {
    created: DateTime,
    settings: Settings,
    receiver: String,
    firmware: String,
    position: EarthCentered,
    first: GpsTime,
    last: GpsTime,
    /// Each system's signals, which fix the columns of its records.
    signals: BTreeMap<System, BTreeSet<Code>>,
    /// Each GLONASS satellite's frequency channel.
    channels: BTreeMap<Satellite, i8>,
}

impl Header {
    pub(crate) fn new(settings: &Settings, log: &Log) -> Result<Self, RinexError> {
        let (Some(first), Some(last)) = (log.epochs.first(), log.epochs.last()) else {
            return Err(RinexError::NoEpochs);
        };
        let receiver = log.receiver.as_ref().ok_or(RinexError::NoReceiver)?;
        let header = Self {
            created: TimeZone::UTC.to_datetime(Timestamp::now()),
            settings: settings.clone(),
            receiver: format!("U-BLOX {}", receiver.model),
            firmware: receiver.firmware.clone(),
            position: settings
                .approximate_position
                .or(log.position)
                .ok_or(RinexError::NoPosition)?,
            first: first.time,
            last: last.time,
            signals: signals(&log.epochs),
            channels: channels(&log.epochs),
        };
        header.check()?;
        Ok(header)
    }

    /// The year of the first epoch.
    pub(crate) fn year(&self) -> i16 {
        self.first.civil().year()
    }

    /// Checks that every text fits its columns, for a cut antenna name
    /// would be another antenna's.
    fn check(&self) -> Result<(), RinexError> {
        let Settings {
            marker,
            observer,
            agency,
            antenna,
            ..
        } = &self.settings;
        for (name, value) in [("marker", marker), ("antenna.type", &antenna.model)] {
            if value.trim().is_empty() {
                return Err(RinexError::Empty(name));
            }
        }
        for (name, most, value) in [
            ("marker", CONTENT_WIDTH, marker),
            ("observer", NAME_WIDTH, observer),
            ("agency", AGENCY_WIDTH, agency),
            ("antenna.type", ANTENNA_WIDTH, &antenna.model),
            ("antenna.dome", DOME_WIDTH, &antenna.dome),
            ("antenna.serial", NAME_WIDTH, &antenna.serial),
            ("the receiver's model", NAME_WIDTH, &self.receiver),
            ("the receiver's firmware", NAME_WIDTH, &self.firmware),
        ] {
            let printable = value.chars().all(|c| c == ' ' || c.is_ascii_graphic());
            if value.len() > most || !printable {
                return Err(RinexError::Text {
                    name,
                    most,
                    value: value.clone(),
                });
            }
        }
        Ok(())
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        let mut line = |content: &str, label: &str| {
            debug_assert!(content.len() <= CONTENT_WIDTH, "{content:?}");
            writeln!(out, "{content:<CONTENT_WIDTH$}{label}")
        };
        let Settings {
            marker,
            observer,
            agency,
            antenna,
            ..
        } = &self.settings;
        let EarthCentered { x, y, z } = self.position;

        line(
            &format!(
                "{:>9}{:11}{:<NAME_WIDTH$}{:<NAME_WIDTH$}",
                "3.04",
                "",
                "OBSERVATION DATA",
                self.system()
            ),
            "RINEX VERSION / TYPE",
        )?;
        line(
            &format!(
                "{:<NAME_WIDTH$}{:<NAME_WIDTH$}{} UTC",
                concat!("gps-survey ", env!("CARGO_PKG_VERSION")),
                "",
                self.created.strftime("%Y%m%d %H%M%S")
            ),
            "PGM / RUN BY / DATE",
        )?;
        line(marker, "MARKER NAME")?;
        line(
            &format!("{observer:<NAME_WIDTH$}{agency}"),
            "OBSERVER / AGENCY",
        )?;
        line(
            &format!(
                "{:<NAME_WIDTH$}{:<NAME_WIDTH$}{}",
                "", self.receiver, self.firmware
            ),
            "REC # / TYPE / VERS",
        )?;
        line(
            &format!(
                "{:<NAME_WIDTH$}{:<ANTENNA_WIDTH$}{:>DOME_WIDTH$}",
                antenna.serial, antenna.model, antenna.dome
            ),
            "ANT # / TYPE",
        )?;
        line(&format!("{x:14.4}{y:14.4}{z:14.4}"), "APPROX POSITION XYZ")?;
        line(
            &format!(
                "{:14.4}{:14.4}{:14.4}",
                antenna.height, antenna.east, antenna.north
            ),
            "ANTENNA: DELTA H/E/N",
        )?;
        for (system, codes) in &self.signals {
            let types: String = codes
                .iter()
                .map(|code| format!(" C{code} L{code} D{code} S{code}"))
                .collect();
            line(
                &format!(
                    "{}  {:3}{types}",
                    system.letter(),
                    FIELDS_PER_SIGNAL * codes.len()
                ),
                "SYS / # / OBS TYPES",
            )?;
        }
        line("DBHZ", "SIGNAL STRENGTH UNIT")?;
        line(&format!("{:10.3}", INTERVAL as f64), "INTERVAL")?;
        line(&observation_time(self.first), "TIME OF FIRST OBS")?;
        line(&observation_time(self.last), "TIME OF LAST OBS")?;
        for (system, codes) in &self.signals {
            for code in codes {
                let shift = if is_reference(*system, *code) {
                    ""
                } else {
                    "  0.00000"
                };
                line(
                    &format!("{} L{code}{shift}", system.letter()),
                    "SYS / PHASE SHIFT",
                )?;
            }
        }
        if !self.channels.is_empty() {
            let slots: Vec<_> = self
                .channels
                .iter()
                .map(|(satellite, channel)| format!("{satellite} {channel:2} "))
                .collect();
            for (index, slots) in slots.chunks(CHANNELS_PER_LINE).enumerate() {
                let count = if index == 0 {
                    format!("{:3} ", self.channels.len())
                } else {
                    String::from("    ")
                };
                line(&(count + &slots.concat()), "GLONASS SLOT / FRQ #")?;
            }
            // Blank: the receiver's biases are not known.
            line("", "GLONASS COD/PHS/BIS")?;
        }
        line("", "END OF HEADER")
    }

    fn system(&self) -> &'static str {
        let systems: Vec<_> = self.signals.keys().collect();
        match systems[..] {
            [System::Gps] => "G: GPS",
            [System::Glonass] => "R: GLONASS",
            [System::Galileo] => "E: Galileo",
            _ => "M: Mixed",
        }
    }
}

/// Writes a whole file at a path, over one that is there.
pub(crate) fn write_file(path: &Path, header: &Header, epochs: &[Epoch]) -> io::Result<()> {
    let mut out = BufWriter::new(File::create(path)?);
    write(&mut out, header, epochs)?;
    out.flush()
}

fn write(out: &mut impl Write, header: &Header, epochs: &[Epoch]) -> io::Result<()> {
    header.write(out)?;
    for epoch in epochs {
        write_epoch(out, header, epoch)?;
    }
    Ok(())
}

fn write_epoch(out: &mut impl Write, header: &Header, epoch: &Epoch) -> io::Result<()> {
    let satellites: BTreeSet<_> = usable(epoch).map(|seen| seen.satellite).collect();
    if satellites.is_empty() {
        return Ok(());
    }
    let time = epoch.time.civil();
    writeln!(
        out,
        "> {} {:02}{:11.7}  0{:3}",
        time.strftime("%Y %m %d %H"),
        time.minute(),
        seconds(time),
        satellites.len()
    )?;
    for satellite in satellites {
        let columns: String = header.signals[&satellite.system]
            .iter()
            .map(|code| {
                usable(epoch)
                    .find(|seen| seen.satellite == satellite && seen.code == *code)
                    .map_or_else(|| " ".repeat(FIELDS_PER_SIGNAL * FIELD_WIDTH), columns)
            })
            .collect();
        writeln!(out, "{}", format!("{satellite}{columns}").trim_end())?;
    }
    Ok(())
}

/// An epoch's observations that have anything to measure with.
fn usable(epoch: &Epoch) -> impl Iterator<Item = &Observation> {
    epoch
        .observations
        .iter()
        .filter(|seen| seen.pseudorange.is_some() || seen.phase.is_some())
}

/// A signal's pseudorange, phase, Doppler and strength.
fn columns(seen: &Observation) -> String {
    let field = |value: Option<f64>, lost: bool| {
        let value = value.map_or_else(
            || " ".repeat(VALUE_WIDTH),
            |value| format!("{value:VALUE_WIDTH$.3}"),
        );
        format!("{value}{} ", if lost { LOCK_LOST } else { ' ' })
    };
    [
        field(seen.pseudorange, false),
        field(
            seen.phase.map(|phase| phase.cycles),
            seen.phase.is_some_and(|Phase { slipped, .. }| slipped),
        ),
        field(Some(seen.doppler), false),
        field(Some(f64::from(seen.strength)), false),
    ]
    .concat()
}

fn signals(epochs: &[Epoch]) -> BTreeMap<System, BTreeSet<Code>> {
    let mut signals = BTreeMap::<_, BTreeSet<_>>::new();
    for seen in epochs.iter().flat_map(usable) {
        signals
            .entry(seen.satellite.system)
            .or_default()
            .insert(seen.code);
    }
    signals
}

fn channels(epochs: &[Epoch]) -> BTreeMap<Satellite, i8> {
    epochs
        .iter()
        .flat_map(usable)
        .filter_map(|seen| Some((seen.satellite, seen.channel?)))
        .collect()
}

/// Whether a signal is one whose phase the others of its band align to,
/// which takes no shift.
fn is_reference(system: System, code: Code) -> bool {
    matches!(
        (system, code.band, code.attribute),
        (System::Gps, '1', 'C') | (System::Glonass, _, 'C')
    )
}

fn seconds(time: DateTime) -> f64 {
    f64::from(time.second()) + f64::from(time.subsec_nanosecond()) / NANOSECONDS_PER_SECOND
}

fn observation_time(time: GpsTime) -> String {
    let time = time.civil();
    format!(
        "{:6}{:6}{:6}{:6}{:6}{:13.7}     GPS",
        time.year(),
        time.month(),
        time.day(),
        time.hour(),
        time.minute(),
        seconds(time)
    )
}

#[cfg(test)]
mod tests {
    use super::{Header, RinexError, write};
    use crate::log::{Epoch, GpsTime, Log, Receiver};
    use crate::signal::identify;
    use crate::survey::{Antenna, Settings};
    use crate::track::{Observation, Phase};
    use jiff::civil::date;
    use ublox_ubx::message::{SIGNAL_GLONASS_L1_OF, SIGNAL_GPS_L1_CA, SIGNAL_GPS_L2_CL};
    use ublox_ubx::message::{SYSTEM_GLONASS, SYSTEM_GPS};

    fn seen(system: u8, number: u8, signal: u8, phase: Option<Phase>) -> Observation {
        let (satellite, code) = identify(system, number, signal).unwrap();
        Observation {
            satellite,
            code,
            pseudorange: Some(21_707_706.836),
            phase,
            doppler: -860.941,
            strength: 45,
            channel: (system == SYSTEM_GLONASS).then_some(-4),
        }
    }

    fn settings() -> Settings {
        Settings {
            marker: "ROOF".into(),
            approximate_position: Some([-2_694_045.123_4, -4_263_000.5, 3_896_000.25].into()),
            antenna: Antenna {
                model: "AOAD/M_T".into(),
                dome: "NONE".into(),
                height: 1.5,
                ..Antenna::default()
            },
            ..Settings::default()
        }
    }

    fn log() -> Log {
        let phase = |slipped| {
            Some(Phase {
                cycles: 114_074_768.368,
                slipped,
            })
        };
        Log {
            receiver: Some(Receiver {
                model: "ZED-F9T-20B".into(),
                firmware: "TIM 2.25".into(),
            }),
            epochs: vec![
                Epoch {
                    time: GpsTime::new(2451, 172_799.993),
                    observations: vec![
                        seen(SYSTEM_GPS, 5, SIGNAL_GPS_L1_CA, phase(true)),
                        seen(SYSTEM_GPS, 5, SIGNAL_GPS_L2_CL, phase(false)),
                        seen(SYSTEM_GPS, 7, SIGNAL_GPS_L2_CL, None),
                    ],
                },
                Epoch {
                    time: GpsTime::new(2451, 172_830.0),
                    observations: vec![seen(SYSTEM_GLONASS, 4, SIGNAL_GLONASS_L1_OF, phase(false))],
                },
            ],
            ..Log::default()
        }
    }

    #[test]
    fn writes_the_whole_file() {
        let log = log();
        let mut header = Header::new(&settings(), &log).unwrap();
        header.created = date(2026, 12, 30).at(1, 2, 3, 0);
        let mut out = Vec::new();
        write(&mut out, &header, &log.epochs).unwrap();
        let program = format!("gps-survey {}", env!("CARGO_PKG_VERSION"));
        let expected = format!(
            "\
\x20    3.04           OBSERVATION DATA    M: Mixed            RINEX VERSION / TYPE
{program:<40}20261230 010203 UTC PGM / RUN BY / DATE
ROOF                                                        MARKER NAME
                                                            OBSERVER / AGENCY
                    U-BLOX ZED-F9T-20B  TIM 2.25            REC # / TYPE / VERS
                    AOAD/M_T        NONE                    ANT # / TYPE
 -2694045.1234 -4263000.5000  3896000.2500                  APPROX POSITION XYZ
        1.5000        0.0000        0.0000                  ANTENNA: DELTA H/E/N
G    8 C1C L1C D1C S1C C2L L2L D2L S2L                      SYS / # / OBS TYPES
R    4 C1C L1C D1C S1C                                      SYS / # / OBS TYPES
DBHZ                                                        SIGNAL STRENGTH UNIT
    30.000                                                  INTERVAL
  2026    12    28    23    59   59.9930000     GPS         TIME OF FIRST OBS
  2026    12    29     0     0   30.0000000     GPS         TIME OF LAST OBS
G L1C                                                       SYS / PHASE SHIFT
G L2L  0.00000                                              SYS / PHASE SHIFT
R L1C                                                       SYS / PHASE SHIFT
  1 R04 -4                                                  GLONASS SLOT / FRQ #
                                                            GLONASS COD/PHS/BIS
                                                            END OF HEADER
> 2026 12 28 23 59 59.9930000  0  2
G05  21707706.836   114074768.3681       -860.941          45.000    21707706.836   114074768.368        -860.941          45.000
G07                                                                  21707706.836                        -860.941          45.000
> 2026 12 29 00 00 30.0000000  0  1
R04  21707706.836   114074768.368        -860.941          45.000
"
        );
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    #[test]
    fn refuses_what_would_make_a_wrong_header() {
        let refused = |change: fn(&mut Settings, &mut Log)| {
            let (mut settings, mut log) = (settings(), log());
            change(&mut settings, &mut log);
            Header::new(&settings, &log).unwrap_err()
        };
        assert!(matches!(
            refused(|settings, _| settings.antenna.model = "SEVENTEEN LETTERS".into()),
            RinexError::Text {
                name: "antenna.type",
                ..
            }
        ));
        assert!(matches!(
            refused(|settings, _| settings.marker = "Dach\u{fc}".into()),
            RinexError::Text { name: "marker", .. }
        ));
        assert!(matches!(
            refused(|settings, _| settings.antenna.model.clear()),
            RinexError::Empty("antenna.type")
        ));
        assert!(matches!(
            refused(|settings, _| settings.approximate_position = None),
            RinexError::NoPosition
        ));
        assert!(matches!(
            refused(|_, log| log.receiver = None),
            RinexError::NoReceiver
        ));
        assert!(matches!(
            refused(|_, log| log.epochs.clear()),
            RinexError::NoEpochs
        ));
    }
}
