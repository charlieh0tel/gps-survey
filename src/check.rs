//! Judges whether a recording is worth submitting.

use std::collections::BTreeMap;
use std::fmt::{Display, Formatter, Result};

use crate::log::{Epoch, Log, SECONDS_PER_HOUR};
use crate::signal::{Code, Satellite, System};

/// NRCan gives a few centimeters at an hour, and its best from a day.
const HOURS_LEAST: f64 = 1.0;
const HOURS_WANTED: f64 = 23.9;

/// CSRS-PPP fixes ambiguities only with this many satellites at once.
const DUAL_LEAST: usize = 4;

/// The share of the span that may be missing.
const MISSING_MOST: f64 = 0.01;

/// Times further apart than this many of the usual interval have a gap
/// between them.
const GAP: f64 = 1.5;

/// One signal's quality, over all of a system's satellites.
#[derive(Clone, Copy, Debug, Default)]
struct Quality {
    observations: usize,
    phases: usize,
    slips: usize,
    /// Every C/N0 added, in dB-Hz.
    strength: usize,
}

/// What the logs hold, and what is wrong with it.
#[derive(Debug)]
pub(crate) struct Report {
    receiver: Option<String>,
    hours: f64,
    epochs: usize,
    kept: usize,
    gaps: usize,
    missing_seconds: f64,
    bad_frames: usize,
    unsettled: usize,
    disordered: usize,
    clock_resets: usize,
    signals: BTreeMap<(System, Code), Quality>,
    /// For each system with two bands, the fewest and the median of
    /// satellites with phase on both at an epoch.
    dual: BTreeMap<System, (usize, usize)>,
}

impl Report {
    pub(crate) fn new(log: &Log) -> Self {
        let mut steps: Vec<_> = log
            .times
            .windows(2)
            .map(|pair| pair[1].seconds_since(pair[0]))
            .collect();
        steps.sort_by(f64::total_cmp);
        let usual = steps.get(steps.len() / 2).copied().unwrap_or_default();
        let gaps = steps.iter().filter(|step| **step > GAP * usual);
        let span = match log.times[..] {
            [first, .., last] => last.seconds_since(first),
            _ => 0.0,
        };
        Self {
            receiver: log
                .receiver
                .as_ref()
                .map(|receiver| format!("{} {}", receiver.model, receiver.firmware)),
            hours: span / SECONDS_PER_HOUR,
            epochs: log.times.len(),
            kept: log.epochs.len(),
            gaps: gaps.clone().count(),
            missing_seconds: gaps.fold(0.0, |missing, step| missing + step - usual),
            bad_frames: log.bad_frames,
            unsettled: log.unsettled,
            disordered: log.disordered,
            clock_resets: log.clock_resets,
            signals: qualities(&log.epochs),
            dual: dual(&log.epochs),
        }
    }

    /// What is wrong, if anything.
    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.hours < HOURS_LEAST {
            problems.push(String::from("under an hour: good for a trial only"));
        } else if self.hours < HOURS_WANTED {
            problems.push(String::from("under a day: a longer recording is better"));
        }
        if self.missing_seconds > MISSING_MOST * self.hours * SECONDS_PER_HOUR {
            problems.push(format!("{:.0} s missing in gaps", self.missing_seconds));
        }
        if self.receiver.is_none() {
            problems.push(String::from("no MON-VER to name the receiver"));
        }
        if self.bad_frames > 0 {
            problems.push(format!("{} damaged frames", self.bad_frames));
        }
        if self.disordered > 0 {
            problems.push(format!("{} epochs out of order", self.disordered));
        }
        let fixable = self
            .dual
            .iter()
            .any(|(system, (_, median))| *system != System::Glonass && *median >= DUAL_LEAST);
        if !fixable {
            problems.push(format!(
                "too few GPS or Galileo satellites on two bands for CSRS-PPP \
                 to fix ambiguities ({DUAL_LEAST} at once)"
            ));
        }
        problems
    }
}

impl Display for Report {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let receiver = self.receiver.as_deref().unwrap_or("unknown");
        writeln!(f, "receiver      {receiver}")?;
        writeln!(f, "span          {:.2} h", self.hours)?;
        writeln!(f, "epochs        {}, {} kept", self.epochs, self.kept)?;
        writeln!(
            f,
            "gaps          {}, {:.0} s",
            self.gaps, self.missing_seconds
        )?;
        writeln!(f, "unsettled     {} epochs left out", self.unsettled)?;
        writeln!(f, "clock resets  {}", self.clock_resets)?;
        writeln!(f)?;
        writeln!(f, "signal  observations  phases  slips  mean C/N0")?;
        for ((system, code), quality) in &self.signals {
            writeln!(
                f,
                "{} {code}    {:12}  {:6}  {:5}  {:9}",
                system.letter(),
                quality.observations,
                quality.phases,
                quality.slips,
                quality.strength / quality.observations
            )?;
        }
        for (system, (fewest, median)) in &self.dual {
            writeln!(
                f,
                "{} satellites with phase on two bands: median {median}, fewest {fewest}",
                system.letter()
            )?;
        }
        writeln!(f)?;
        let problems = self.problems();
        for problem in &problems {
            writeln!(f, "warning: {problem}")?;
        }
        if problems.is_empty() {
            writeln!(f, "good to submit")?;
        }
        Ok(())
    }
}

fn qualities(epochs: &[Epoch]) -> BTreeMap<(System, Code), Quality> {
    let mut qualities = BTreeMap::<_, Quality>::new();
    for seen in epochs.iter().flat_map(|epoch| &epoch.observations) {
        let quality = qualities
            .entry((seen.satellite.system, seen.code))
            .or_default();
        quality.observations += 1;
        quality.phases += usize::from(seen.phase.is_some());
        quality.slips += usize::from(seen.phase.is_some_and(|phase| phase.slipped));
        quality.strength += usize::from(seen.strength);
    }
    qualities
}

fn dual(epochs: &[Epoch]) -> BTreeMap<System, (usize, usize)> {
    let mut counts = BTreeMap::<System, Vec<usize>>::new();
    for system in [System::Gps, System::Glonass, System::Galileo] {
        let mut both: Vec<_> = epochs
            .iter()
            .map(|epoch| satellites_on_two_bands(epoch, system))
            .collect();
        both.sort_unstable();
        if both.last().is_some_and(|most| *most > 0) {
            counts.insert(system, both);
        }
    }
    counts
        .into_iter()
        .map(|(system, both)| (system, (both[0], both[both.len() / 2])))
        .collect()
}

fn satellites_on_two_bands(epoch: &Epoch, system: System) -> usize {
    let mut bands = BTreeMap::<Satellite, Vec<char>>::new();
    for seen in &epoch.observations {
        if seen.satellite.system == system && seen.phase.is_some() {
            let bands = bands.entry(seen.satellite).or_default();
            if !bands.contains(&seen.code.band) {
                bands.push(seen.code.band);
            }
        }
    }
    bands.values().filter(|bands| bands.len() > 1).count()
}

#[cfg(test)]
mod tests {
    use super::Report;
    use crate::log::{Epoch, GpsTime, Log, Receiver};
    use crate::signal::identify;
    use crate::track::{Observation, Phase};
    use ublox_ubx::message::SYSTEM_GPS;
    use ublox_ubx::message::{SIGNAL_GPS_L1_CA, SIGNAL_GPS_L2_CL};

    /// A log of a 30 s epoch each, from GPS satellites 1 to `count` on
    /// L1 and L2C, without the epochs `missing` names.
    fn log(epochs: u32, count: u8, missing: std::ops::Range<u32>) -> Log {
        let epochs: Vec<_> = (0..epochs)
            .filter(|index| !missing.contains(index))
            .map(|index| Epoch {
                time: GpsTime::new(2451, f64::from(index) * 30.0),
                observations: (1..=count)
                    .flat_map(|number| {
                        [SIGNAL_GPS_L1_CA, SIGNAL_GPS_L2_CL].map(|signal| (number, signal))
                    })
                    .map(|(number, signal)| {
                        let (satellite, code) = identify(SYSTEM_GPS, number, signal).unwrap();
                        Observation {
                            satellite,
                            code,
                            pseudorange: Some(2.2e7),
                            phase: Some(Phase {
                                cycles: 1.1e8,
                                slipped: false,
                            }),
                            doppler: 0.0,
                            strength: 45,
                            channel: None,
                        }
                    })
                    .collect(),
            })
            .collect();
        Log {
            receiver: Some(Receiver {
                model: "ZED-F9T-20B".into(),
                firmware: "TIM 2.25".into(),
            }),
            times: epochs.iter().map(|epoch| epoch.time).collect(),
            epochs,
            ..Log::default()
        }
    }

    #[test]
    fn a_full_day_is_good() {
        let report = Report::new(&log(2880, 6, 0..0));
        assert_eq!(report.problems(), Vec::<String>::new());
        assert!(report.to_string().contains("gaps          0, 0 s\n"));
        assert!(report.to_string().ends_with("good to submit\n"));
    }

    #[test]
    fn says_what_is_wrong() {
        let report = Report::new(&log(2880, 3, 100..200));
        assert_eq!((report.gaps, report.missing_seconds), (1, 3000.0));
        let problems = report.problems();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("3000 s missing"));
        assert!(problems[1].contains("too few"));
    }

    #[test]
    fn an_empty_log_is_reported_not_a_panic() {
        assert!(!Report::new(&Log::default()).problems().is_empty());
    }
}
