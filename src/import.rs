//! Reads the summary, `.sum`, that CSRS-PPP returns.

use std::fmt::{self, Display, Formatter};
use std::num::{ParseFloatError, ParseIntError};

use jiff::ToSpan;
use jiff::civil::{DateTime, date};
use serde::Serialize;
use thiserror::Error;

const MINUTES_PER_DEGREE: f64 = 60.0;
const SECONDS_PER_DEGREE: f64 = 3600.0;

/// The century of the two-digit years in an epoch: the service began in
/// 2003.
const CENTURY: i16 = 2000;

/// The percentage of ambiguities fixed under which the result is a poor
/// one.  NRCan's tutorial calls 69 % sound.
const FIXED_LEAST: f64 = 50.0;

/// What an antenna without calibration has for its name.
const NOT_FOUND: &str = "NOT FOUND";

/// Why a summary could not be read.
#[derive(Debug, Error)]
pub(crate) enum ImportError {
    #[error("no {0} line in the summary")]
    Missing(&'static str),
    #[error("cannot read the summary's {name} line: {line:?}")]
    Malformed { name: &'static str, line: String },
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Products {
    UltraRapid,
    Rapid,
    Final,
    Unknown,
}

impl Products {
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
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(crate) struct Estimate {
    pub(crate) value: f64,
    pub(crate) sigma_95_meters: f64,
}

/// The surveyed position, as written to `result.json`.
#[derive(Clone, Debug, PartialEq, Serialize)]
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
    pub(crate) products: Products,
    /// The percentage of ambiguities fixed.
    pub(crate) fixed_percent: f64,
    /// Whether the antenna's phase center was corrected for.
    pub(crate) antenna_calibrated: bool,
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
        let (frame, epoch, x) = read(summary, "POS   X", cartesian)?;
        let (.., y) = read(summary, "POS   Y", cartesian)?;
        let (.., z) = read(summary, "POS   Z", cartesian)?;
        let (.., height) = read(summary, "POS HGT", cartesian)?;
        Ok(Self {
            marker: found.to_owned(),
            frame,
            epoch,
            latitude_degrees: read(summary, "POS LAT", angle)?,
            longitude_degrees: read(summary, "POS LON", angle)?,
            ellipsoidal_height_meters: height,
            earth_centered_meters: [x, y, z],
            products: Products::of(find(summary, "SP3")?),
            fixed_percent: read(summary, "IAR ALL", |rest| {
                Ok(rest.trim_end_matches('%').parse()?)
            })?,
            antenna_calibrated: find(summary, "ANT")? != NOT_FOUND,
        })
    }

    fn warnings(&self) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        if self.fixed_percent < FIXED_LEAST {
            warnings.push("few or no ambiguities fixed: record for longer");
        }
        if self.products != Products::Final {
            warnings.push("not from Final products: submit again three weeks after the data");
        }
        if !self.antenna_calibrated {
            warnings.push(
                "antenna not calibrated: the height is nearer its phase center's than its \
                 reference point's",
            );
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
        writeln!(f, "ambiguities {:.1} % fixed", self.fixed_percent)?;
        writeln!(f)?;
        writeln!(f, "The height is above the ellipsoid, not sea level.")?;
        writeln!(f, "Each +/- is a 95 % interval, as CSRS-PPP estimates it.")?;
        for warning in self.warnings() {
            writeln!(f, "warning: {warning}")?;
        }
        Ok(())
    }
}

/// The rest of the first line that starts with `name`.
fn find<'a>(summary: &'a str, name: &'static str) -> Result<&'a str, ImportError> {
    summary
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .map(str::trim)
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
/// their difference, and the 95 % interval.
fn cartesian(line: &str) -> Result<(String, DateTime, Estimate), Unreadable> {
    let mut fields = line.split_whitespace();
    let frame = fields.next().ok_or(Unreadable)?.to_owned();
    let time = epoch(fields.next().ok_or(Unreadable)?)?;
    let _a_priori = fields.next().ok_or(Unreadable)?;
    let value = number(fields.next())?;
    let _difference = fields.next().ok_or(Unreadable)?;
    let sigma_95_meters = number(fields.next())?;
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
fn angle(line: &str) -> Result<Estimate, Unreadable> {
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
    let sigma_95_meters = number(fields.next())?;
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
mod tests {
    use super::{ImportError, Position, Products};

    /// In the form of a real summary, of a place that is no one's.
    const SUMMARY: &str = "\
MKR ROOF
MOD STATIC
SP3 EMR1DCBULT_20263621900_01D_05M_ORB.SP3
ANT NOT FOUND
IAR GPS 97.25%
IAR ALL 97.25%
POS CRD  SYST        EPOCH          A_PRIORI         ESTIMATED       DIFF SIGMA(95%) CORRELATIONS
POS   X IGc20 26:363:66630      6378000.0000      6378001.2500     1.2500     0.0110  1.0000
POS   Y IGc20 26:363:66630       -46000.0000       -46001.5000    -1.5000     0.0120  0.3536  1.0000
POS   Z IGc20 26:363:66630        55000.0000        55002.0000     2.0000     0.0130 -0.5946 -0.8518  1.0000
POS LAT IGc20 26:363:66630     0 29 50.00000     0 30 36.00000     0.6247     0.0040  1.0000
POS LON IGc20 26:363:66630    -0 24 50.00000    -0 24 36.00000    -0.7193     0.0050  0.8349  1.0000
POS HGT IGc20 26:363:66630           26.6694           14.0005   -12.6689     0.0150 -0.8205 -0.6568  1.0000
";

    #[test]
    fn reads_a_summary() {
        let position = Position::parse(SUMMARY, "ROOF").unwrap();
        assert_eq!(position.frame, "IGc20");
        assert_eq!(position.epoch.to_string(), "2026-12-29T18:30:30");
        assert!((position.latitude_degrees.value - 0.51).abs() < 1e-12);
        assert!((position.longitude_degrees.value + 0.41).abs() < 1e-12);
        assert_eq!(position.longitude_degrees.sigma_95_meters, 0.005);
        assert_eq!(position.ellipsoidal_height_meters.value, 14.0005);
        let xyz = position.earth_centered_meters.map(|axis| axis.value);
        assert_eq!(xyz, [6_378_001.25, -46_001.5, 55_002.0]);
        assert_eq!(position.products, Products::UltraRapid);
        assert_eq!(position.fixed_percent, 97.25);
        assert!(!position.antenna_calibrated);
        assert_eq!(position.warnings().len(), 2);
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
            ("14.0005", "*******"),
            ("14.0005", "nan"),
            ("26:363", "26-363"),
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
}
