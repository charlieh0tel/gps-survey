//! A survey's directory and its `survey.toml`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::coordinates::EarthCentered;

const SETTINGS_FILE: &str = "survey.toml";
const RAW_DIRECTORY: &str = "raw";
const CSRS_DIRECTORY: &str = "csrs";
const RAW_EXTENSION: &str = "ubx";
const RESULT_FILE: &str = "result.json";
const BASELINE_FILE: &str = "baseline.json";
const BASELINE_DIRECTORY: &str = "baseline";
const RINEX_STEM: &str = "survey";
const YEARS_PER_CENTURY: i16 = 100;

const TEMPLATE: &str = r#"# The survey's name in the RINEX file.
marker = ""

# Free text, for people.
notes = ""

# Your name and organization, if you want them in the RINEX file.
observer = ""
agency = ""

# Earth-centered X, Y and Z in meters.  Only needed when the raw log has
# no NAV-PVT messages to take it from.
# approximate_position = [0.0, 0.0, 0.0]

[antenna]
# The exact IGS name, or CSRS-PPP applies no phase center correction:
# https://geodesy.noaa.gov/ANTCAL/
type = ""
dome = "NONE"
serial = ""
# From the marker to the antenna reference point, in meters.  All zero
# makes the result the antenna reference point's own position.
height = 0.0
east = 0.0
north = 0.0
# For `baseline` from this survey: how far up from the position CSRS-PPP
# gives the antenna's L1 phase center is, in meters.  For a calibrated
# antenna, that center's height above the antenna reference point.
# l1_phase_center_up = 0.0
"#;

/// What went wrong with a survey directory.
#[derive(Debug, Error)]
pub(crate) enum SurveyError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", path.display())]
    Settings {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{} exists already", .0.display())]
    Exists(PathBuf),
    #[error("no .{RAW_EXTENSION} files in {}", .0.display())]
    NoLogs(PathBuf),
}

/// `survey.toml`: what the raw log cannot tell.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) marker: String,
    /// For people: read by nothing, but a known field.
    #[serde(default, rename = "notes")]
    pub(crate) _notes: String,
    #[serde(default)]
    pub(crate) observer: String,
    #[serde(default)]
    pub(crate) agency: String,
    pub(crate) approximate_position: Option<EarthCentered>,
    pub(crate) antenna: Antenna,
}

/// The antenna surveyed.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Antenna {
    /// Its IGS name.
    #[serde(rename = "type")]
    pub(crate) model: String,
    /// Its radome's IGS name, `NONE` for none.
    pub(crate) dome: String,
    #[serde(default)]
    pub(crate) serial: String,
    /// Up from the marker to the antenna reference point, in meters.
    pub(crate) height: f64,
    /// East, in meters.
    #[serde(default)]
    pub(crate) east: f64,
    /// North, in meters.
    #[serde(default)]
    pub(crate) north: f64,
    /// Up from the position CSRS-PPP gives to the L1 phase center, in
    /// meters.
    pub(crate) l1_phase_center_up: Option<f64>,
}

/// A survey's directory, its settings read.
#[derive(Debug)]
pub(crate) struct Survey {
    directory: PathBuf,
    pub(crate) settings: Settings,
}

impl Survey {
    /// Makes a new survey directory and returns its settings file.
    pub(crate) fn create(directory: &Path) -> Result<PathBuf, SurveyError> {
        let settings = directory.join(SETTINGS_FILE);
        if settings.exists() {
            return Err(SurveyError::Exists(settings));
        }
        for path in [
            directory.join(RAW_DIRECTORY),
            directory.join(CSRS_DIRECTORY),
        ] {
            fs::create_dir_all(&path).map_err(|source| SurveyError::Io { path, source })?;
        }
        fs::write(&settings, TEMPLATE).map_err(|source| SurveyError::Io {
            path: settings.clone(),
            source,
        })?;
        Ok(settings)
    }

    pub(crate) fn open(directory: &Path) -> Result<Self, SurveyError> {
        let path = directory.join(SETTINGS_FILE);
        let text = fs::read_to_string(&path).map_err(|source| SurveyError::Io {
            path: path.clone(),
            source,
        })?;
        let settings = toml::from_str(&text).map_err(|source| SurveyError::Settings {
            path,
            source: Box::new(source),
        })?;
        Ok(Self {
            directory: directory.to_owned(),
            settings,
        })
    }

    /// The raw logs, by name, which the time in it makes by time.
    pub(crate) fn raw_logs(&self) -> Result<Vec<PathBuf>, SurveyError> {
        let directory = self.directory.join(RAW_DIRECTORY);
        let failed = |source| SurveyError::Io {
            path: directory.clone(),
            source,
        };
        let entries = fs::read_dir(&directory)
            .map_err(failed)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(failed)?;
        let mut logs: Vec<_> = entries
            .into_iter()
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == RAW_EXTENSION)
            })
            .collect();
        logs.sort();
        if logs.is_empty() {
            return Err(SurveyError::NoLogs(directory));
        }
        Ok(logs)
    }

    /// Where to put a raw log started at `start`, a UTC time as names
    /// have it.
    pub(crate) fn raw_log_path(&self, start: &str) -> PathBuf {
        self.directory
            .join(RAW_DIRECTORY)
            .join(start)
            .with_extension(RAW_EXTENSION)
    }

    /// Where the results of submissions go.
    pub(crate) fn submissions_path(&self) -> PathBuf {
        self.directory.join(CSRS_DIRECTORY)
    }

    /// Where the results of one made at `time` go, a UTC time as names
    /// have it.
    pub(crate) fn submission_path(&self, time: &str) -> PathBuf {
        self.submissions_path().join(time)
    }

    pub(crate) fn result_path(&self) -> PathBuf {
        self.directory.join(RESULT_FILE)
    }

    /// Where the position by way of another survey goes.
    pub(crate) fn baseline_path(&self) -> PathBuf {
        self.directory.join(BASELINE_FILE)
    }

    /// Where RTKLIB's files for it go.
    pub(crate) fn baseline_directory(&self) -> PathBuf {
        self.directory.join(BASELINE_DIRECTORY)
    }

    /// Where to put the RINEX file of data from `year`.  CSRS-PPP refuses
    /// an observation file not named `.yyO`.
    pub(crate) fn rinex_path(&self, year: i16) -> PathBuf {
        let year = year % YEARS_PER_CENTURY;
        self.directory.join(format!("{RINEX_STEM}.{year:02}O"))
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, Survey, SurveyError, TEMPLATE};
    use std::fs;
    use std::path::Path;

    #[test]
    fn the_template_is_read_back() {
        let settings: Settings = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(settings.antenna.dome, "NONE");
        assert!(settings.approximate_position.is_none());
    }

    #[test]
    fn a_misspelled_setting_is_refused() {
        assert!(toml::from_str::<Settings>(&format!("{TEMPLATE}heigth = 1.0\n")).is_err());
    }

    #[test]
    fn a_new_survey_opens_and_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        Survey::create(directory.path()).unwrap();
        let survey = Survey::open(directory.path()).unwrap();
        assert!(matches!(survey.raw_logs(), Err(SurveyError::NoLogs(_))));
        assert!(matches!(
            Survey::create(directory.path()),
            Err(SurveyError::Exists(_))
        ));
    }

    #[test]
    fn the_rinex_file_is_named_for_its_year() {
        let survey = Survey {
            directory: "roof".into(),
            settings: Settings::default(),
        };
        for (year, path) in [(2026, "roof/survey.26O"), (2101, "roof/survey.01O")] {
            assert_eq!(survey.rinex_path(year), Path::new(path));
        }
    }

    #[test]
    fn logs_come_in_order_and_other_files_do_not() {
        let directory = tempfile::tempdir().unwrap();
        Survey::create(directory.path()).unwrap();
        for name in ["b.ubx", "a.ubx", "run.log"] {
            fs::write(directory.path().join("raw").join(name), "").unwrap();
        }
        let logs = Survey::open(directory.path()).unwrap().raw_logs().unwrap();
        let names: Vec<_> = logs.iter().map(|path| path.file_name().unwrap()).collect();
        assert_eq!(names, ["a.ubx", "b.ubx"]);
    }
}
