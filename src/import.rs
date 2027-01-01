//! Reads the summary, `.sum`, that CSRS-PPP returns.

use std::fmt::{self, Display, Formatter};
use std::num::{ParseFloatError, ParseIntError};

use jiff::ToSpan;
use jiff::civil::{DateTime, date};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::log::SECONDS_PER_HOUR;

const MINUTES_PER_DEGREE: f64 = 60.0;
const SECONDS_PER_DEGREE: f64 = 3600.0;

/// The century of the two-digit years in an epoch: the service began in
/// 2003.
const CENTURY: i16 = 2000;

/// The percentage of ambiguities fixed under which the result is a poor
/// one.  NRCan's tutorial calls 69 % sound.
const FIXED_LEAST: f64 = 50.0;

/// The 95 % interval in meters over which a coordinate falls short of the
/// aim, which is centimeters.
pub(crate) const SIGMA_MOST: f64 = 0.05;

/// The hours of data from which CSRS-PPP does its best.
const HOURS_WANTED: f64 = 23.9;

/// What the names of the frames satellites are broadcast in, and so
/// timing receivers want, start with: ITRF's, and the IGS's of it.
const FRAMES: [&str; 2] = ["ITRF", "IG"];

/// What `IAR` has for a percentage when no ambiguity was to be fixed.
const OFF: &str = "OFF";

/// A coordinate's correlation with itself, which ends its line.
const WHOLE: &str = "1.0000";

/// What an antenna without calibration has for its name.
const NOT_FOUND: &str = "NOT FOUND";

/// Why a summary could not be read.
#[derive(Debug, Error)]
pub(crate) enum ImportError {
    #[error("no {0} line in the summary")]
    Missing(&'static str),
    #[error("cannot read the summary's {name} line: {line:?}")]
    Malformed { name: &'static str, line: String },
    #[error("the position is in {0}, not ITRF: submit again with ITRF chosen")]
    Frame(String),
    #[error("the summary's data, {begin} to {end}, are not all in the survey's raw logs")]
    Data { begin: DateTime, end: DateTime },
    #[error("the summary is of marker {found:?}, and the survey's is {expected:?}")]
    Marker { found: String, expected: String },
}

/// A number's text was not one, or a field was not there.
#[derive(Debug)]
struct Unreadable;

impl From<ParseFloatError> for Unreadable {
    fn from(_: ParseFloatError) -> Self {
        Self
    }
}

impl From<ParseIntError> for Unreadable {
    fn from(_: ParseIntError) -> Self {
        Self
    }
}

/// How good the orbits and clocks used were.
/// The least come first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Products {
    Unknown,
    UltraRapid,
    Rapid,
    Final,
}

impl Products {
    /// The least of those used: data over midnight have two days'.
    fn least(summary: &str) -> Result<Self, ImportError> {
        ["SP3", "CLK"]
            .into_iter()
            .map(|name| {
                lines(summary, name)
                    .map(Self::of)
                    .min()
                    .ok_or(ImportError::Missing(name))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|kinds| kinds.into_iter().min().unwrap_or(Self::Unknown))
    }

    /// By the name of an orbit file, such as `EMR1DCBULT_...`.
    fn of(orbits: &str) -> Self {
        let solution = orbits.split('_').next().unwrap_or_default();
        [
            ("ULT", Self::UltraRapid),
            ("RAP", Self::Rapid),
            ("FIN", Self::Final),
        ]
        .into_iter()
        .find(|(ending, _)| solution.ends_with(ending))
        .map_or(Self::Unknown, |(_, products)| products)
    }
}

/// A value and the half width of its 95 % interval, both in the value's
/// unit but for an angle's interval, in meters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Estimate {
    pub(crate) value: f64,
    pub(crate) sigma_95_meters: f64,
}

/// A height above sea level, which means little without its model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SeaLevelHeight {
    pub(crate) meters: f64,
    /// Such as `CGVD2013`.
    pub(crate) datum: String,
    /// Such as `CGG2013a`.
    pub(crate) geoid_model: String,
}

/// The surveyed position, as written to `result.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Position {
    pub(crate) marker: String,
    /// The frame's realization, such as `IGc20`.
    pub(crate) frame: String,
    /// The date the coordinates are of, in GPS time.
    pub(crate) epoch: DateTime,
    /// North positive.
    pub(crate) latitude_degrees: Estimate,
    /// East positive.
    pub(crate) longitude_degrees: Estimate,
    /// Above the ellipsoid, GRS 80's: not above sea level.
    pub(crate) ellipsoidal_height_meters: Estimate,
    /// Earth-centered X, Y and Z.
    pub(crate) earth_centered_meters: [Estimate; 3],
    /// Not one to give a timing receiver without knowing which it wants.
    pub(crate) sea_level_height: Option<SeaLevelHeight>,
    /// The first and last epochs used, in GPS time.
    pub(crate) begin: DateTime,
    pub(crate) end: DateTime,
    /// The RINEX file submitted.
    pub(crate) rinex: String,
    /// CSRS-PPP's version.
    pub(crate) software: String,
    pub(crate) products: Products,
    /// The percentage of ambiguities fixed; none if CSRS-PPP was not to.
    pub(crate) fixed_percent: Option<f64>,
    /// As CSRS-PPP knows it; none if it does not.
    pub(crate) antenna: Option<String>,
    /// The letters of the systems used whose signals the antenna has no
    /// phase center offsets for.
    pub(crate) uncalibrated_systems: Vec<String>,
}

impl Position {
    /// Reads a summary, which must be of the survey's `marker`.
    pub(crate) fn parse(summary: &str, marker: &str) -> Result<Self, ImportError> {
        let found = find(summary, "MKR")?;
        if found != marker.trim() {
            return Err(ImportError::Marker {
                found: found.to_owned(),
                expected: marker.to_owned(),
            });
        }
        // After a change of epoch there are two, the last the total.
        let sigmas = find(summary, "POS CRD")?
            .split_whitespace()
            .filter(|column| column.starts_with("SIG"))
            .count();
        let length = |line: &str| cartesian(line, sigmas);
        let (frame, epoch, x) = read(summary, "POS   X", length)?;
        if !FRAMES.iter().any(|start| frame.starts_with(start)) {
            return Err(ImportError::Frame(frame));
        }
        let (.., y) = read(summary, "POS   Y", length)?;
        let (.., z) = read(summary, "POS   Z", length)?;
        let (.., height) = read(summary, "POS HGT", length)?;
        let antenna = find(summary, "ANT")?;
        let calibrated = |system: &str| {
            antenna != NOT_FOUND && lines(summary, "PCO").any(|offset| offset.starts_with(system))
        };
        Ok(Self {
            marker: found.to_owned(),
            frame,
            epoch,
            latitude_degrees: read(summary, "POS LAT", |line| angle(line, sigmas))?,
            longitude_degrees: read(summary, "POS LON", |line| angle(line, sigmas))?,
            ellipsoidal_height_meters: height,
            earth_centered_meters: [x, y, z],
            sea_level_height: lines(summary, "OHT").find_map(sea_level_height),
            begin: read(summary, "BEG", civil)?,
            end: read(summary, "END", civil)?,
            rinex: find(summary, "RNX")?.to_owned(),
            software: find(summary, "VER")?.to_owned(),
            products: Products::least(summary)?,
            fixed_percent: match find(summary, "IAR ALL") {
                Err(_) | Ok(OFF) => None,
                Ok(_) => Some(read(summary, "IAR ALL", |rest| {
                    number(rest.strip_suffix('%'))
                })?),
            },
            antenna: (antenna != NOT_FOUND).then(|| antenna.to_owned()),
            uncalibrated_systems: lines(summary, "OBS")
                .filter_map(|signals| signals.split_whitespace().next())
                .filter(|system| !calibrated(system))
                .map(str::to_owned)
                .collect(),
        })
    }

    /// Refuses a result of data from outside `first` to `last`, the
    /// survey's own.
    pub(crate) fn within(&self, first: DateTime, last: DateTime) -> Result<(), ImportError> {
        // The summary cuts its times to 0.01 s.
        let slack = 1.second();
        if self.begin < first - slack || self.end > last + slack {
            return Err(ImportError::Data {
                begin: self.begin,
                end: self.end,
            });
        }
        Ok(())
    }

    /// Half its 95 % intervals north, east and up, in meters.
    pub(crate) fn sigmas(&self) -> [f64; 3] {
        [
            self.latitude_degrees,
            self.longitude_degrees,
            self.ellipsoidal_height_meters,
        ]
        .map(|estimate| estimate.sigma_95_meters)
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        match self.fixed_percent {
            None => warnings.push("CSRS-PPP did not try to fix ambiguities".to_owned()),
            Some(percent) if percent < FIXED_LEAST => {
                warnings.push("few or no ambiguities fixed: record for longer".to_owned());
            }
            Some(_) => {}
        }
        let most = self.sigmas().into_iter().fold(0.0, f64::max);
        if most > SIGMA_MOST {
            warnings.push(format!("good to {most:.2} m only"));
        }
        let hours = self.end.duration_since(self.begin).as_secs_f64() / SECONDS_PER_HOUR;
        if hours < HOURS_WANTED {
            warnings.push(format!("from {hours:.1} h of data, not a day"));
        }
        if !(self.begin..=self.end).contains(&self.epoch) {
            warnings.push(
                "the coordinates are not of the date of the data: the ground has moved".to_owned(),
            );
        }
        if self.products != Products::Final {
            warnings.push(
                "not all from Final products: submit again three weeks after the data".to_owned(),
            );
        }
        if self.antenna.is_none() {
            warnings.push(
                "antenna not calibrated: the height is nearer its phase center's than its \
                 reference point's"
                    .to_owned(),
            );
        } else if !self.uncalibrated_systems.is_empty() {
            warnings.push(format!(
                "antenna not calibrated for system {}",
                self.uncalibrated_systems.join(", ")
            ));
        }
        warnings
    }
}

impl Display for Position {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let angle = |f: &mut Formatter<'_>, name, estimate: Estimate| {
            let Estimate {
                value,
                sigma_95_meters,
            } = estimate;
            writeln!(f, "{name:<12}{value:16.9} deg  +/- {sigma_95_meters:.3} m")
        };
        let length = |f: &mut Formatter<'_>, name, estimate: Estimate| {
            let Estimate {
                value,
                sigma_95_meters,
            } = estimate;
            writeln!(f, "{name:<12}{value:16.4} m    +/- {sigma_95_meters:.3} m")
        };
        writeln!(f, "marker      {}", self.marker)?;
        writeln!(f, "frame       {} at {} GPS time", self.frame, self.epoch)?;
        angle(f, "latitude", self.latitude_degrees)?;
        angle(f, "longitude", self.longitude_degrees)?;
        length(f, "height", self.ellipsoidal_height_meters)?;
        for (name, estimate) in ["X", "Y", "Z"].into_iter().zip(self.earth_centered_meters) {
            length(f, name, estimate)?;
        }
        if let Some(percent) = self.fixed_percent {
            writeln!(f, "ambiguities {percent:.1} % fixed")?;
        }
        writeln!(f, "data        {} to {}", self.begin, self.end)?;
        writeln!(f)?;
        writeln!(f, "The height is above the ellipsoid, not sea level.")?;
        writeln!(f, "Each +/- is a 95 % interval, as CSRS-PPP estimates it.")?;
        for warning in self.warnings() {
            writeln!(f, "warning: {warning}")?;
        }
        Ok(())
    }
}

/// The rest of each line that starts with `name`.
fn lines<'a>(summary: &'a str, name: &'static str) -> impl Iterator<Item = &'a str> {
    summary
        .lines()
        .filter_map(move |line| line.strip_prefix(name)?.strip_prefix(' '))
        .map(str::trim)
}

/// The rest of the first of them.
fn find<'a>(summary: &'a str, name: &'static str) -> Result<&'a str, ImportError> {
    lines(summary, name)
        .next()
        .ok_or(ImportError::Missing(name))
}

fn read<T>(
    summary: &str,
    name: &'static str,
    parse: impl Fn(&str) -> Result<T, Unreadable>,
) -> Result<T, ImportError> {
    let line = find(summary, name)?;
    parse(line).map_err(|Unreadable| ImportError::Malformed {
        name,
        line: line.to_owned(),
    })
}

/// A line of the frame, the epoch, and a length: a priori, estimated,
/// their difference, and the 95 % interval, the last of `sigmas`.
fn cartesian(line: &str, sigmas: usize) -> Result<(String, DateTime, Estimate), Unreadable> {
    let mut fields = line.split_whitespace();
    let frame = fields.next().ok_or(Unreadable)?.to_owned();
    let time = epoch(fields.next().ok_or(Unreadable)?)?;
    let _a_priori = fields.next().ok_or(Unreadable)?;
    let value = number(fields.next())?;
    let _difference = fields.next().ok_or(Unreadable)?;
    let sigma_95_meters = sigma(&mut fields, sigmas)?;
    Ok((
        frame,
        time,
        Estimate {
            value,
            sigma_95_meters,
        },
    ))
}

/// The same of an angle, which is degrees, minutes and seconds.
fn angle(line: &str, sigmas: usize) -> Result<Estimate, Unreadable> {
    let mut fields = line.split_whitespace();
    let _frame = fields.next().ok_or(Unreadable)?;
    let _epoch = fields.next().ok_or(Unreadable)?;
    let _a_priori_degrees = fields.next().ok_or(Unreadable)?;
    let _a_priori_minutes = fields.next().ok_or(Unreadable)?;
    let _a_priori_seconds = fields.next().ok_or(Unreadable)?;
    let degrees = fields.next().ok_or(Unreadable)?;
    let minutes = number(fields.next())?;
    let seconds = number(fields.next())?;
    let _difference = fields.next().ok_or(Unreadable)?;
    let sigma_95_meters = sigma(&mut fields, sigmas)?;
    // The sign is the text's: -0 degrees has one that a number may lose.
    let sign = if degrees.starts_with('-') { -1.0 } else { 1.0 };
    let magnitude = degrees.trim_start_matches('-').parse::<f64>()?
        + minutes / MINUTES_PER_DEGREE
        + seconds / SECONDS_PER_DEGREE;
    Ok(Estimate {
        value: sign * magnitude,
        sigma_95_meters,
    })
}

/// The last of a line's `count` intervals, of a line that is whole.
fn sigma<'a>(fields: &mut impl Iterator<Item = &'a str>, count: usize) -> Result<f64, Unreadable> {
    let last = count.checked_sub(1).ok_or(Unreadable)?;
    let sigma = number(fields.nth(last))?;
    if sigma > 0.0 && fields.last() == Some(WHOLE) {
        Ok(sigma)
    } else {
        Err(Unreadable)
    }
}

/// A sea level height's datum, model and value; none of the heading.
fn sea_level_height(line: &str) -> Option<SeaLevelHeight> {
    let mut fields = line.split_whitespace();
    let datum = fields.next()?.to_owned();
    let geoid_model = fields.next()?.to_owned();
    let meters = number(fields.next()).ok()?;
    Some(SeaLevelHeight {
        meters,
        datum,
        geoid_model,
    })
}

/// A date and time, such as `2026-12-29 18:03:29.99`.
fn civil(text: &str) -> Result<DateTime, Unreadable> {
    text.parse().map_err(|_| Unreadable)
}

fn number(field: Option<&str>) -> Result<f64, Unreadable> {
    let number: f64 = field.ok_or(Unreadable)?.parse()?;
    if number.is_finite() {
        Ok(number)
    } else {
        Err(Unreadable)
    }
}

/// An epoch as `YY:DDD:SSSSS`: year, day of the year, second of the day.
fn epoch(text: &str) -> Result<DateTime, Unreadable> {
    let mut fields = text.split(':');
    let mut field = || Ok::<i64, Unreadable>(fields.next().ok_or(Unreadable)?.parse()?);
    let (year, day, second) = (field()?, field()?, field()?);
    let year = i16::try_from(year).map_err(|_| Unreadable)?;
    let day = i32::try_from(day).map_err(|_| Unreadable)?;
    date(CENTURY + year, 1, 1)
        .at(0, 0, 0, 0)
        .checked_add((day - 1).days().seconds(second))
        .map_err(|_| Unreadable)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{ImportError, Position, Products};
    use jiff::ToSpan;

    /// In the form of a real summary, of a place that is no one's.
    pub(crate) const SUMMARY: &str = "\
VER 5.15.5 (2026-08-06)
RNX survey.26O
MKR ROOF
MOD STATIC
BEG 2026-12-29 06:30:29.99
END 2026-12-30 06:29:59.99
OBS E C1C C5Q L1C L5Q
OBS G C1C C2L L1C L2L
SP3 EMR0MGBFIN_20263630000_01D_05M_ORB.SP3
SP3 EMR0MGBFIN_20263640000_01D_05M_ORB.SP3
CLK EMR0MGBFIN_20263630000_01D_30S_CLK.CLK
CLK EMR0MGBFIN_20263640000_01D_30S_CLK.CLK
ANT NOV702          NONE
PCO E01   0.001 -0.001  0.092
PCO G01   0.001 -0.001  0.092
IAR GPS 97.25%
IAR ALL 97.25%
POS CRD  SYST        EPOCH          A_PRIORI         ESTIMATED       DIFF SIGMA(95%) CORRELATIONS
POS   X IGc20 26:363:66630      6378000.0000      6378001.2500     1.2500     0.0110  1.0000
POS   Y IGc20 26:363:66630       -46000.0000       -46001.5000    -1.5000     0.0120  0.1000  1.0000
POS   Z IGc20 26:363:66630        55000.0000        55002.0000     2.0000     0.0130  0.2000  0.3000  1.0000
POS LAT IGc20 26:363:66630     0 29 50.00000     0 30 36.00000     0.5000     0.0040  1.0000
POS LON IGc20 26:363:66630    -0 24 50.00000    -0 24 36.00000     0.2500     0.0050  0.4000  1.0000
POS HGT IGc20 26:363:66630            9.0000           10.2500     1.2500     0.0150  0.5000  0.6000  1.0000
OHT     SYST    MODEL             HEIGHT
OHT CGVD2013 CGG2013a            30.5000
GHT -20.2500
";

    #[test]
    fn reads_a_summary() {
        let position = Position::parse(SUMMARY, "ROOF").unwrap();
        assert_eq!(position.frame, "IGc20");
        assert_eq!(position.epoch.to_string(), "2026-12-29T18:30:30");
        assert!((position.latitude_degrees.value - 0.51).abs() < 1e-12);
        assert!((position.longitude_degrees.value + 0.41).abs() < 1e-12);
        assert_eq!(position.longitude_degrees.sigma_95_meters, 0.005);
        assert_eq!(position.ellipsoidal_height_meters.value, 10.25);
        let xyz = position.earth_centered_meters.map(|axis| axis.value);
        assert_eq!(xyz, [6_378_001.25, -46_001.5, 55_002.0]);
        assert_eq!(position.products, Products::Final);
        assert_eq!(position.fixed_percent, Some(97.25));
        assert_eq!(position.antenna.as_deref(), Some("NOV702          NONE"));
        assert_eq!(position.end.to_string(), "2026-12-30T06:29:59.99");
        let above_sea = position.sea_level_height.as_ref().unwrap();
        assert_eq!((above_sea.meters, &*above_sea.datum), (30.5, "CGVD2013"));
        assert_eq!(position.warnings(), Vec::<String>::new());
    }

    #[test]
    fn refuses_another_survey_and_a_damaged_summary() {
        assert!(matches!(
            Position::parse(SUMMARY, "SHED"),
            Err(ImportError::Marker { .. })
        ));
        assert!(matches!(
            Position::parse(&SUMMARY.replace("POS HGT", "POS XXX"), "ROOF"),
            Err(ImportError::Missing("POS HGT"))
        ));
        for (from, to) in [
            ("10.2500", "*******"),
            ("10.2500", "nan"),
            ("26:363", "26-363"),
            ("97.25%", "nan%"),
        ] {
            assert!(matches!(
                Position::parse(&SUMMARY.replace(from, to), "ROOF"),
                Err(ImportError::Malformed { .. })
            ));
        }
    }

    #[test]
    fn names_the_products() {
        assert_eq!(Products::of("EMR1DCBRAP_2026_ORB.SP3"), Products::Rapid);
        assert_eq!(Products::of("EMR1DCBFIN_2026_ORB.SP3"), Products::Final);
        assert_eq!(Products::of("x"), Products::Unknown);
    }

    /// The warnings of the summary with one thing in it changed.
    fn warnings(from: &str, to: &str) -> Vec<String> {
        assert!(SUMMARY.contains(from), "{from}");
        Position::parse(&SUMMARY.replace(from, to), "ROOF")
            .unwrap()
            .warnings()
    }

    #[test]
    fn warns_of_what_weakens_a_result() {
        for (from, to, warning) in [
            (
                "SP3 EMR0MGBFIN_20263640",
                "SP3 EMR0DCBULT_20263640",
                "Final",
            ),
            (
                "CLK EMR0MGBFIN_20263640",
                "CLK EMR0DCBRAP_20263640",
                "Final",
            ),
            ("IAR ALL 97.25%", "IAR ALL OFF", "did not try"),
            ("IAR ALL 97.25%\n", "", "did not try"),
            ("IAR ALL 97.25%", "IAR ALL 0.00%", "few or no"),
            (
                "ANT NOV702          NONE",
                "ANT NOT FOUND",
                "not calibrated:",
            ),
            ("PCO E01", "PCO R01", "for system E"),
            ("0.0150", "0.4000", "0.40 m only"),
            ("BEG 2026-12-29 06", "BEG 2026-12-29 18", "from 12.0 h"),
            ("26:363:66630", "10:001:00000", "ground has moved"),
        ] {
            let warnings = warnings(from, to);
            assert_eq!(warnings.len(), 1, "{to}: {warnings:?}");
            assert!(warnings[0].contains(warning), "{to}: {warnings:?}");
        }
    }

    #[test]
    fn takes_more_than_a_day_as_enough() {
        let none = Vec::<String>::new();
        assert_eq!(
            warnings("END 2026-12-30 06:29", "END 2026-12-30 06:45"),
            none
        );
        assert_eq!(
            warnings("END 2026-12-30 06:29", "END 2027-01-02 06:29"),
            none
        );
    }

    #[test]
    fn refuses_another_frame() {
        assert!(matches!(
            Position::parse(&SUMMARY.replace("IGc20", "NAD83"), "ROOF"),
            Err(ImportError::Frame(frame)) if frame == "NAD83"
        ));
    }

    #[test]
    fn takes_the_total_of_two_intervals() {
        let summary = SUMMARY
            .replace("SIGMA(95%)", "SIG_PPP(95%) SIG_TOT(95%)")
            .replace("0.0150", "0.0150 0.0310")
            .replace("0.0110", "0.0110 0.0320")
            .replace("0.0120", "0.0120 0.0330")
            .replace("0.0130", "0.0130 0.0340")
            .replace("0.0040", "0.0040 0.0350")
            .replace("0.0050", "0.0050 0.0360");
        let position = Position::parse(&summary, "ROOF").unwrap();
        assert_eq!(position.ellipsoidal_height_meters.sigma_95_meters, 0.031);
        assert_eq!(position.latitude_degrees.sigma_95_meters, 0.035);
    }

    #[test]
    fn refuses_a_line_cut_short() {
        for end in ["0.0150", "0.01", "0.0"] {
            let cut = SUMMARY.find("0.0150").unwrap() + end.len();
            assert!(matches!(
                Position::parse(&SUMMARY[..cut], "ROOF"),
                Err(ImportError::Malformed {
                    name: "POS HGT",
                    ..
                })
            ));
        }
    }

    #[test]
    fn refuses_data_that_are_not_the_surveys() {
        let position = Position::parse(SUMMARY, "ROOF").unwrap();
        let [first, last] =
            ["2026-12-29T06:30:00", "2026-12-30T06:30:00"].map(|time| time.parse().unwrap());
        assert!(position.within(first, last).is_ok());
        assert!(position.within(first + 1.hour(), last).is_err());
        assert!(position.within(first, last - 1.hour()).is_err());
    }
}
