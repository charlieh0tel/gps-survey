//! Measures an antenna from another nearby, by the GPS L1 carrier phase
//! both recorded at the same time.  RTKLIB solves it.
//!
//! What the antennas share cancels: the errors of the ionosphere, orbits
//! and satellite clocks.  So one on a single band comes within
//! centimeters, by way of one that CSRS-PPP placed from two.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{fs, thread};

use jiff::civil::DateTime;
use serde::Serialize;
use thiserror::Error;

use crate::coordinates::{EarthCentered, Geodetic};
use crate::import::{Estimate, Position, Products, SIGMA_MOST};
use crate::log::{GpsTime, INTERVAL, Log, LogError, SECONDS_PER_HOUR};
use crate::rinex::{self, RinexError};
use crate::statistics::{each, interval};
use crate::survey::{Survey, SurveyError};

/// About how long each piece is that is solved alone, in hours, and the
/// fewest that say how well they agree.
const PIECE_HOURS: f64 = 4.0;
const PIECES_LEAST: usize = 3;

/// How far a piece may be from the whole in meters, north, east or up.  A
/// wave is 0.19 m: a count of them that is wrong shows.
const DISAGREEMENT_MOST: f64 = 0.05;

/// How far apart the antennas may be in meters for the ionosphere's error
/// to cancel.
const DISTANCE_MOST: f64 = 1000.0;

/// The share of the times both recorded that RTKLIB must have paired.
/// Some versions pair only times within 5 ms, and receivers are further
/// apart.
const PAIRED_LEAST: f64 = 0.5;

/// Seconds between paired times.  Where the reference has a gap, RTKLIB
/// goes on with its last one.
const AGE_MOST: f64 = 1.0;

/// The lowest satellites used, in degrees.
const ELEVATION_LEAST: &str = "15";

/// How many times better than the next the best whole numbers of waves
/// must fit to be taken: RTKLIB's own default.
const RATIO_LEAST: &str = "3";

/// `rnx2rtkp`'s mode for an antenna that does not move.
const STATIC_MODE: &str = "3";

const SOLVER: &str = "rnx2rtkp";
const CONVERTER: &str = "convbin";

const ROVER_FILE: &str = "survey.obs";
const REFERENCE_FILE: &str = "reference.obs";
const SOLUTION_FILE: &str = "solution.pos";
const ORBITS_EXTENSION: &str = "nav";

/// What prevents a baseline.
#[derive(Debug, Error)]
pub(crate) enum BaselineError {
    #[error(transparent)]
    Survey(#[from] SurveyError),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Rinex(#[from] RinexError),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("cannot run RTKLIB's {program}: {source}: install RTKLIB or give --rtklib")]
    Program {
        program: &'static str,
        source: io::Error,
    },
    #[error("{}: {source}", path.display())]
    Result {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error(
        "the reference's own position is not good enough: it must be CSRS-PPP's from two bands, \
         within {SIGMA_MOST} m"
    )]
    Reference,
    #[error("{CONVERTER} found no satellite orbits in {}", .0.display())]
    NoOrbits(PathBuf),
    #[error("only {hours:.1} h recorded by both: it takes {:.0} h", least_hours())]
    Short { hours: f64 },
    #[error(
        "RTKLIB paired only {paired} of the {common} times both recorded: some of its versions \
         pair only those within 5 ms, 2.4.3 b34 does not"
    )]
    Unpaired { paired: usize, common: usize },
    #[error("the whole numbers of waves could not be fixed")]
    NotFixed,
    #[error("only {fixed} of {pieces} pieces could be fixed")]
    PiecesNotFixed { fixed: usize, pieces: usize },
    #[error("a piece is {most:.3} m from the whole: the result is not to be trusted")]
    Disagreement { most: f64 },
    #[error("the antennas are {0:.0} m apart, over {DISTANCE_MOST:.0} m: too far for one band")]
    Far(f64),
}

/// The least that [`PIECES_LEAST`] pieces are rounded up from.
fn least_hours() -> f64 {
    (PIECES_LEAST as f64 - 0.5) * PIECE_HOURS
}

/// An operation on a path, its failure naming it.
fn on<T>(path: &Path, result: io::Result<T>) -> Result<T, BaselineError> {
    result.map_err(|source| BaselineError::Io {
        path: path.to_owned(),
        source,
    })
}

/// RTKLIB's programs.
#[derive(Debug)]
pub(crate) struct Rtklib {
    /// Where they are, if not in `PATH`.
    directory: Option<PathBuf>,
}

impl Rtklib {
    pub(crate) const fn new(directory: Option<PathBuf>) -> Self {
        Self { directory }
    }

    /// Runs one of them, and gives what it printed.
    fn run(
        &self,
        program: &'static str,
        arguments: impl IntoIterator<Item = OsString>,
    ) -> Result<String, BaselineError> {
        let path = self
            .directory
            .as_ref()
            .map_or_else(|| program.into(), |directory| directory.join(program));
        let output = Command::new(path)
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .map_err(|source| BaselineError::Program { program, source })?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Takes the satellites' broadcast orbits out of a raw log.
    fn orbits(&self, log: &Path, directory: &Path) -> Result<PathBuf, BaselineError> {
        let path = directory
            .join(log.file_name().unwrap_or_default())
            .with_extension(ORBITS_EXTENSION);
        // One left from before must not pass for this one's.
        if path.exists() {
            on(&path, fs::remove_file(&path))?;
        }
        self.run(
            CONVERTER,
            [
                "-r".into(),
                "ubx".into(),
                "-v".into(),
                "3.04".into(),
                "-n".into(),
                path.clone().into(),
                log.into(),
            ],
        )?;
        if path.exists() {
            Ok(path)
        } else {
            Err(BaselineError::NoOrbits(log.to_owned()))
        }
    }
}

/// What `rnx2rtkp` is to solve, but for when.
#[derive(Debug)]
struct Problem {
    /// The reference's L1 phase center.
    reference: EarthCentered,
    /// The RINEX files: the survey's, the reference's, then the orbits.
    files: Vec<PathBuf>,
}

impl Problem {
    fn arguments(&self, from: GpsTime, to: GpsTime) -> Vec<OsString> {
        let EarthCentered { x, y, z } = self.reference;
        let time = |time: GpsTime| {
            let time = time.civil();
            [time.strftime("%Y/%m/%d"), time.strftime("%H:%M:%S")].map(|part| part.to_string())
        };
        let ([from_date, from_time], [to_date, to_time]) = (time(from), time(to));
        let options = [
            ("-p", vec![STATIC_MODE.to_owned()]),
            ("-f", vec!["1".to_owned()]),
            ("-sys", vec!["G".to_owned()]),
            ("-m", vec![ELEVATION_LEAST.to_owned()]),
            ("-v", vec![RATIO_LEAST.to_owned()]),
            ("-ti", vec![INTERVAL.to_string()]),
            ("-ts", vec![from_date, from_time]),
            ("-te", vec![to_date, to_time]),
            ("-r", [x, y, z].map(|axis| format!("{axis:.4}")).to_vec()),
            // Earth-centered axes, and times as dates.
            ("-e", vec![]),
            ("-t", vec![]),
        ];
        options
            .into_iter()
            .flat_map(|(name, values)| std::iter::once(name.to_owned()).chain(values))
            .map(OsString::from)
            .chain(self.files.iter().map(OsString::from))
            .collect()
    }
}

/// How `rnx2rtkp` ended: each time it takes in adds to those before.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Solution {
    position: EarthCentered,
    /// The whole numbers of waves were found.
    fixed: bool,
    /// How many times were paired with one of the reference.
    paired: usize,
}

impl Solution {
    /// Reads what `rnx2rtkp` prints; `None` if it solved nothing.
    fn read(printed: &str) -> Option<Self> {
        let rows: Vec<_> = printed.lines().filter_map(row).collect();
        let &(position, fixed) = rows.last()?;
        Some(Self {
            position,
            fixed,
            paired: rows.len(),
        })
    }
}

/// The position in a line of `rnx2rtkp`'s and whether it is fixed; `None`
/// for a heading, or a time without one of the reference.
fn row(line: &str) -> Option<(EarthCentered, bool)> {
    const FIXED: &str = "1";
    if line.starts_with('%') {
        return None;
    }
    let fields: Vec<_> = line.split_whitespace().collect();
    // The date, time, X, Y, Z, quality, satellites, six deviations, the
    // age and the ratio.
    let [_, _, x, y, z, quality, _, _, _, _, _, _, _, age, _] = fields[..] else {
        return None;
    };
    let number = |text: &str| text.parse::<f64>().ok();
    (number(age)?.abs() <= AGE_MOST).then_some(())?;
    let position = EarthCentered::from([number(x)?, number(y)?, number(z)?]);
    Some((position, quality == FIXED))
}

/// What the antenna was measured from.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Reference {
    marker: String,
    products: Products,
    /// Up from its `result.json` to its L1 phase center, as given in its
    /// `survey.toml`.
    l1_phase_center_up_meters: Option<f64>,
}

/// The survey's position by way of the reference, as written to
/// `baseline.json`.  It is that of the antenna's L1 phase center.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Baseline {
    marker: String,
    /// Which point of the antenna it is.
    point: &'static str,
    /// The reference's frame and its date, in GPS time.
    frame: String,
    epoch: DateTime,
    latitude_degrees: Estimate,
    longitude_degrees: Estimate,
    /// Above the ellipsoid: not above sea level.
    ellipsoidal_height_meters: Estimate,
    /// Earth-centered X, Y and Z.
    earth_centered_meters: [f64; 3],
    /// From the reference's L1 phase center: north, east and up.
    offset_meters: [f64; 3],
    /// Half the offset's 95 % intervals, from the pieces.
    offset_sigma_95_meters: [f64; 3],
    /// The furthest any piece is from the whole: north, east and up.
    disagreement_meters: [f64; 3],
    /// The pieces fixed, and how many there were.
    pieces_fixed: usize,
    pieces: usize,
    /// The first and last times both recorded, in GPS time.
    begin: DateTime,
    end: DateTime,
    reference: Reference,
}

impl Baseline {
    pub(crate) fn measure(
        survey: &Survey,
        from: &Survey,
        rtklib: &Rtklib,
    ) -> Result<Self, BaselineError> {
        let result = read_result(from)?;
        let center = phase_center(&result, from.settings.antenna.l1_phase_center_up);
        let (rover_logs, reference_logs) = (survey.raw_logs()?, from.raw_logs()?);
        let (rover, reference) = (Log::read(&rover_logs)?, Log::read(&reference_logs)?);
        let common = Common::new(&rover, &reference)?;

        let directory = survey.baseline_directory();
        on(&directory, fs::create_dir_all(&directory))?;
        let observations = |survey: &Survey, log: &Log, name| {
            let path = directory.join(name);
            let header = rinex::Header::new(&survey.settings, log)?;
            on(&path, rinex::write_file(&path, &header, &log.epochs))?;
            Ok::<_, BaselineError>(path)
        };
        let mut files = vec![
            observations(survey, &rover, ROVER_FILE)?,
            observations(from, &reference, REFERENCE_FILE)?,
        ];
        for log in &reference_logs {
            files.push(rtklib.orbits(log, &directory)?);
        }
        let problem = Problem {
            reference: center.earth_centered(),
            files,
        };

        let solve = |from, to| rtklib.run(SOLVER, problem.arguments(from, to));
        let printed = solve(common.first, common.last)?;
        let path = directory.join(SOLUTION_FILE);
        on(&path, fs::write(&path, &printed))?;
        let whole = Solution::read(&printed);
        let pieces = at_once(&common.pieces(), |&(from, to)| {
            Ok(Solution::read(&solve(from, to)?))
        })?;
        Self::judge(survey, from, &result, center, &common, whole, &pieces)
    }

    /// Makes the result, if the whole and the pieces bear each other out.
    fn judge(
        survey: &Survey,
        from: &Survey,
        result: &Position,
        center: Geodetic,
        common: &Common,
        whole: Option<Solution>,
        pieces: &[Option<Solution>],
    ) -> Result<Self, BaselineError> {
        let paired = whole.map_or(0, |whole| whole.paired);
        if (paired as f64) < PAIRED_LEAST * common.times as f64 {
            return Err(BaselineError::Unpaired {
                paired,
                common: common.times,
            });
        }
        let whole = whole
            .filter(|whole| whole.fixed)
            .ok_or(BaselineError::NotFixed)?;
        let offset = center.local(whole.position);
        let distance = offset.map(|axis| axis * axis).iter().sum::<f64>().sqrt();
        if distance > DISTANCE_MOST {
            return Err(BaselineError::Far(distance));
        }
        let fixed: Vec<_> = pieces
            .iter()
            .flatten()
            .filter(|piece| piece.fixed)
            .map(|piece| center.local(piece.position))
            .collect();
        let too_few = BaselineError::PiecesNotFixed {
            fixed: fixed.len(),
            pieces: pieces.len(),
        };
        if fixed.len() < PIECES_LEAST || fixed.len() * 2 < pieces.len() {
            return Err(too_few);
        }
        let disagreement = each(|axis| {
            fixed
                .iter()
                .map(|piece| (piece[axis] - offset[axis]).abs())
                .fold(0.0, f64::max)
        });
        let most = disagreement.into_iter().fold(0.0, f64::max);
        if most > DISAGREEMENT_MOST {
            return Err(BaselineError::Disagreement { most });
        }
        let sigma = interval(&fixed).ok_or(too_few)?;
        let reference_sigma = result.sigmas();
        let total = each(|axis| sigma[axis].hypot(reference_sigma[axis]));
        let estimate = |value, axis: usize| Estimate {
            value,
            sigma_95_meters: total[axis],
        };
        let Geodetic {
            latitude,
            longitude,
            height,
        } = whole.position.geodetic();
        let EarthCentered { x, y, z } = whole.position;
        Ok(Self {
            marker: survey.settings.marker.clone(),
            point: "L1 phase center",
            frame: result.frame.clone(),
            epoch: result.epoch,
            latitude_degrees: estimate(latitude.to_degrees(), 0),
            longitude_degrees: estimate(longitude.to_degrees(), 1),
            ellipsoidal_height_meters: estimate(height, 2),
            earth_centered_meters: [x, y, z],
            offset_meters: offset,
            offset_sigma_95_meters: sigma,
            disagreement_meters: disagreement,
            pieces_fixed: fixed.len(),
            pieces: pieces.len(),
            begin: common.first.civil(),
            end: common.last.civil(),
            reference: Reference {
                marker: result.marker.clone(),
                products: result.products,
                l1_phase_center_up_meters: from.settings.antenna.l1_phase_center_up,
            },
        })
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.reference.l1_phase_center_up_meters.is_none() {
            warnings.push(
                "l1_phase_center_up is not set in the reference's survey.toml: taken as 0, so \
                 the height may be off by centimeters"
                    .to_owned(),
            );
        }
        if self.pieces_fixed < self.pieces {
            warnings.push(format!(
                "{} of {} pieces could not be fixed",
                self.pieces - self.pieces_fixed,
                self.pieces
            ));
        }
        if self.reference.products != Products::Final {
            warnings.push("the reference is not from Final products".to_owned());
        }
        warnings
    }
}

/// The reference's `result.json`, if good enough to measure from.
fn read_result(survey: &Survey) -> Result<Position, BaselineError> {
    let path = survey.result_path();
    let text = on(&path, fs::read_to_string(&path))?;
    let result: Position =
        serde_json::from_str(&text).map_err(|source| BaselineError::Result { path, source })?;
    let good = result.sigmas().iter().all(|sigma| *sigma <= SIGMA_MOST);
    if result.fixed_percent.is_some() && good {
        Ok(result)
    } else {
        Err(BaselineError::Reference)
    }
}

/// The L1 phase center of the reference's antenna.
fn phase_center(result: &Position, up: Option<f64>) -> Geodetic {
    let position = EarthCentered::from(result.earth_centered_meters.map(|axis| axis.value));
    let here = position.geodetic();
    Geodetic {
        height: here.height + up.unwrap_or_default(),
        ..here
    }
}

/// The times both surveys recorded.
#[derive(Clone, Copy, Debug)]
struct Common {
    first: GpsTime,
    last: GpsTime,
    times: usize,
}

impl Common {
    fn new(rover: &Log, reference: &Log) -> Result<Self, BaselineError> {
        let theirs: BTreeSet<_> = reference
            .epochs
            .iter()
            .map(|epoch| epoch.time.nearest_second())
            .collect();
        let times: Vec<_> = rover
            .epochs
            .iter()
            .map(|epoch| epoch.time)
            .filter(|time| theirs.contains(&time.nearest_second()))
            .collect();
        let [first, .., last] = times[..] else {
            return Err(BaselineError::Short { hours: 0.0 });
        };
        let common = Self {
            first,
            last,
            times: times.len(),
        };
        if common.pieces().len() < PIECES_LEAST {
            return Err(BaselineError::Short {
                hours: common.hours(),
            });
        }
        Ok(common)
    }

    fn hours(self) -> f64 {
        self.last.seconds_since(self.first) / SECONDS_PER_HOUR
    }

    /// Equal pieces of about [`PIECE_HOURS`].
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a recording's hours are few"
    )]
    fn pieces(self) -> Vec<(GpsTime, GpsTime)> {
        let count = (self.hours() / PIECE_HOURS).round() as i32;
        let length = self.last.seconds_since(self.first) / f64::from(count);
        let edge = |index: i32| self.first.plus_seconds(f64::from(index) * length);
        (0..count)
            .map(|index| (edge(index), edge(index + 1)))
            .collect()
    }
}

/// Does `work` on every item, as many at once as there are processors.
fn at_once<T: Sync, R: Send>(
    items: &[T],
    work: impl Fn(&T) -> Result<R, BaselineError> + Sync,
) -> Result<Vec<R>, BaselineError> {
    let most = thread::available_parallelism().map_or(1, NonZero::get);
    let mut results = Vec::with_capacity(items.len());
    for batch in items.chunks(most) {
        let done = thread::scope(|scope| {
            let threads: Vec<_> = batch
                .iter()
                .map(|item| scope.spawn(|| work(item)))
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().expect("the work does not panic"))
                .collect::<Result<Vec<_>, _>>()
        })?;
        results.extend(done);
    }
    Ok(results)
}

impl Display for Baseline {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "marker      {}, {}", self.marker, self.point)?;
        writeln!(f, "frame       {} at {} GPS time", self.frame, self.epoch)?;
        for (name, estimate) in [
            ("latitude", self.latitude_degrees),
            ("longitude", self.longitude_degrees),
        ] {
            writeln!(
                f,
                "{name:<12}{:16.9} deg  +/- {:.3} m",
                estimate.value, estimate.sigma_95_meters
            )?;
        }
        let height = self.ellipsoidal_height_meters;
        writeln!(
            f,
            "{:<12}{:16.4} m    +/- {:.3} m",
            "height", height.value, height.sigma_95_meters
        )?;
        for (name, value) in ["X", "Y", "Z"].into_iter().zip(self.earth_centered_meters) {
            writeln!(f, "{name:<12}{value:16.4} m")?;
        }
        writeln!(f, "data        {} to {}", self.begin, self.end)?;
        writeln!(f)?;
        writeln!(
            f,
            "from {}   offset   +/-     pieces within",
            self.reference.marker
        )?;
        for (axis, name) in ["north", "east", "up"].into_iter().enumerate() {
            writeln!(
                f,
                "{name:<8}{:10.4}  {:.4}  {:.4} m",
                self.offset_meters[axis],
                self.offset_sigma_95_meters[axis],
                self.disagreement_meters[axis]
            )?;
        }
        writeln!(f)?;
        writeln!(f, "The height is above the ellipsoid, not sea level.")?;
        writeln!(
            f,
            "Each +/- is a 95 % interval for chance alone.  Errors that last all day, of\n\
             reflections and the antennas' phase centers, are not in it."
        )?;
        for warning in self.warnings() {
            writeln!(f, "warning: {warning}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Baseline, BaselineError, Common, Rtklib, Solution, at_once, phase_center};
    use crate::coordinates::{EarthCentered, Geodetic};
    use crate::import::{Position, tests::SUMMARY};
    use crate::log::{Epoch, GpsTime, Log};
    use crate::survey::Survey;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    /// A time so many hours into a week.
    fn at(hours: f64) -> GpsTime {
        GpsTime::new(2451, hours * 3600.0)
    }

    /// A log with an epoch every half hour from one hour to another.
    fn log(from: u32, to: u32) -> Log {
        Log {
            epochs: (from * 2..=to * 2)
                .map(|half| Epoch {
                    time: at(f64::from(half) / 2.0),
                    observations: Vec::new(),
                })
                .collect(),
            ..Log::default()
        }
    }

    fn survey() -> (TempDir, Survey) {
        let directory = tempfile::tempdir().unwrap();
        Survey::create(directory.path()).unwrap();
        let survey = Survey::open(directory.path()).unwrap();
        (directory, survey)
    }

    /// The point so far up of the reference.
    fn up(center: Geodetic, meters: f64) -> EarthCentered {
        Geodetic {
            height: center.height + meters,
            ..center
        }
        .earth_centered()
    }

    /// The judgment of a whole at 1 m up and pieces so far up, `None` for
    /// one not fixed, over times of which so many were paired.
    fn judge(pieces: &[Option<f64>], paired: usize) -> Result<Baseline, BaselineError> {
        let (_directory, survey) = survey();
        let result = Position::parse(SUMMARY, "ROOF").unwrap();
        let center = phase_center(&result, None);
        let solution = |meters: Option<f64>| Solution {
            position: up(center, meters.unwrap_or(9.0)),
            fixed: meters.is_some(),
            paired,
        };
        let common = Common::new(&log(0, 24), &log(0, 24)).unwrap();
        let pieces: Vec<_> = pieces.iter().map(|piece| Some(solution(*piece))).collect();
        let whole = Some(solution(Some(1.0)));
        Baseline::judge(&survey, &survey, &result, center, &common, whole, &pieces)
    }

    #[test]
    fn reads_the_last_time_that_was_paired() {
        const PRINTED: &str = "\
%  GPST                      x-ecef(m)      y-ecef(m)      z-ecef(m)   Q  ns   sdx(m)   sdy(m)   sdz(m)  sdxy(m)  sdyz(m)  sdzx(m) age(s)  ratio
2026/12/30 20:14:00.000   6378001.0000    -46001.0000     55002.0000   2   9   0.0006   0.0006   0.0004   0.0003  -0.0004  -0.0003  -0.01   2.2
2026/12/30 20:14:30.000   6378001.5000    -46001.5000     55002.5000   1   9   0.0006   0.0006   0.0004   0.0003  -0.0004  -0.0003   0.00   29.2
2026/12/30 20:15:00.000   6378009.0000    -46009.0000     55009.0000   2   9   0.0006   0.0006   0.0004   0.0003  -0.0004  -0.0003  30.00   29.2
";
        let wanted = Solution {
            position: [6_378_001.5, -46_001.5, 55_002.5].into(),
            fixed: true,
            paired: 2,
        };
        assert_eq!(Solution::read(PRINTED), Some(wanted));
        assert_eq!(Solution::read(PRINTED.lines().next().unwrap()), None);
        assert_eq!(Solution::read(""), None);
    }

    #[test]
    fn pieces_that_agree_give_a_position_and_its_interval() {
        let pieces = [0.99, 1.01, 0.99, 1.01, 0.99, 1.01].map(Some);
        let baseline = judge(&pieces, 49).unwrap();
        let [north, east, up] = baseline.offset_meters;
        assert!(north.abs() < 1e-6 && east.abs() < 1e-6);
        assert!((up - 1.0).abs() < 1e-6);
        assert!((baseline.disagreement_meters[2] - 0.01).abs() < 1e-6);
        // A deviation of 0.01 sqrt(6 / 5) m, and t of 2.571.
        let wanted = 2.571 * 0.01 / 5.0_f64.sqrt();
        assert!((baseline.offset_sigma_95_meters[2] - wanted).abs() < 1e-6);
        // The reference's own is 0.015 m.
        let total = baseline.ellipsoidal_height_meters.sigma_95_meters;
        assert!((total - wanted.hypot(0.015)).abs() < 1e-6);
        assert!(
            baseline
                .to_string()
                .contains("l1_phase_center_up is not set")
        );
    }

    #[test]
    fn what_is_not_borne_out_is_refused() {
        let good = [Some(1.0); 6];
        assert!(matches!(
            judge(&good, 20),
            Err(BaselineError::Unpaired {
                paired: 20,
                common: 49
            })
        ));
        let mut one_off = good;
        one_off[3] = Some(1.19);
        assert!(matches!(
            judge(&one_off, 49),
            Err(BaselineError::Disagreement { .. })
        ));
        let mostly_not = [Some(1.0), Some(1.0), Some(1.0), None, None, None, None];
        assert!(matches!(
            judge(&mostly_not, 49),
            Err(BaselineError::PiecesNotFixed {
                fixed: 3,
                pieces: 7
            })
        ));
        assert_eq!(judge(&mostly_not[..6], 49).unwrap().pieces_fixed, 3);
    }

    #[test]
    fn only_what_both_recorded_counts() {
        let common = Common::new(&log(0, 30), &log(10, 40)).unwrap();
        assert_eq!((common.first, common.last), (at(10.0), at(30.0)));
        assert_eq!(common.times, 41);
        let pieces = common.pieces();
        assert_eq!(pieces.len(), 5);
        assert_eq!(pieces[1], (at(14.0), at(18.0)));
        for (from, to) in [(25, 40), (31, 40)] {
            assert!(matches!(
                Common::new(&log(0, 30), &log(from, to)),
                Err(BaselineError::Short { .. })
            ));
        }
    }

    #[test]
    fn a_reference_of_one_band_is_refused() {
        let (directory, survey) = survey();
        let write = |position: &Position| {
            let text = serde_json::to_string(position).unwrap();
            fs::write(directory.path().join("result.json"), text).unwrap();
        };
        let good = Position::parse(SUMMARY, "ROOF").unwrap();
        write(&good);
        let read = super::read_result(&survey).unwrap();
        assert_eq!(read.earth_centered_meters, good.earth_centered_meters);
        assert_eq!((read.epoch, read.products), (good.epoch, good.products));
        write(&Position {
            fixed_percent: None,
            ..good
        });
        assert!(matches!(
            super::read_result(&survey),
            Err(BaselineError::Reference)
        ));
    }

    #[test]
    fn says_when_rtklib_is_missing() {
        let rtklib = Rtklib::new(Some("/nonexistent".into()));
        let missing = rtklib.orbits(Path::new("a.ubx"), Path::new("/nonexistent"));
        assert!(matches!(missing, Err(BaselineError::Program { .. })));
    }

    #[test]
    fn work_done_at_once_keeps_its_order() {
        let items: Vec<u32> = (0..100).collect();
        assert_eq!(at_once(&items, |item| Ok(*item)).unwrap(), items);
    }
}
