//! Averages the receiver's own fixes: a position without CSRS-PPP, good to
//! meters.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};

use thiserror::Error;

use crate::check::HOURS_WANTED;
use crate::coordinates::{EarthCentered, Geodetic};
use crate::log::{Fix, SECONDS_PER_HOUR};

/// The lengths in hours of the blocks the fixes are cut into.  Fixes a
/// second apart share their errors, so their number says little; the means
/// of blocks as long as those errors last differ by chance.  How long that
/// is varies, so each length is tried and the widest interval taken.
const BLOCK_HOURS: [i64; 4] = [1, 2, 3, 4];

/// The fewest blocks to take an interval from.
const BLOCKS_LEAST: usize = 6;

/// The share of the fullest block's fixes that a block must have.
const FILL_LEAST: f64 = 0.5;

/// Student's t for 95 % intervals, for 1 degree of freedom and up.  The
/// last serves for any more: it is at most 4 % wide.
const STUDENT_95: [f64; 30] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
    2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
    2.052, 2.048, 2.045, 2.042,
];

/// What prevents an average.
#[derive(Debug, Error)]
pub(crate) enum AverageError {
    #[error("the logs have no 3D fixes: they need NAV-PVT, not in position hold")]
    NoFixes,
    #[error("only {hours:.1} h of fixes: too few for an interval, which takes {BLOCKS_LEAST} h")]
    Short { hours: f64 },
}

/// The mean of the fixes, and how far chance may have moved it.
#[derive(Debug)]
pub(crate) struct Average {
    position: EarthCentered,
    fixes: usize,
    hours: f64,
    /// Half the 95 % intervals north, east and up, in meters.
    intervals: [f64; 3],
    /// The fixes' standard deviations north, east and up, in meters.
    scatter: [f64; 3],
}

impl Average {
    pub(crate) fn new(fixes: &[Fix]) -> Result<Self, AverageError> {
        let [first, .., last] = fixes else {
            return Err(AverageError::NoFixes);
        };
        let hours = last.time.seconds_since(first.time) / SECONDS_PER_HOUR;
        let here = first.position.geodetic();
        let offsets: Vec<_> = fixes
            .iter()
            .map(|fix| (fix.time.seconds_since(first.time), here.local(fix.position)))
            .collect();
        let intervals = BLOCK_HOURS
            .iter()
            .filter_map(|hours| interval(&block_means(&offsets, *hours)))
            .reduce(|widest, next| each(|axis| widest[axis].max(next[axis])))
            .ok_or(AverageError::Short { hours })?;
        let all: Vec<_> = offsets.iter().map(|(_, offset)| *offset).collect();
        let count = fixes.len() as f64;
        let mean = |of: fn(EarthCentered) -> f64| {
            let start = of(first.position);
            let sum: f64 = fixes.iter().map(|fix| of(fix.position) - start).sum();
            start + sum / count
        };
        Ok(Self {
            position: EarthCentered {
                x: mean(|position| position.x),
                y: mean(|position| position.y),
                z: mean(|position| position.z),
            },
            fixes: fixes.len(),
            hours,
            intervals,
            scatter: deviation(&all),
        })
    }
}

/// An array of what `of` gives for north, east and up.
fn each(of: impl FnMut(usize) -> f64) -> [f64; 3] {
    [0, 1, 2].map(of)
}

fn mean(offsets: &[[f64; 3]]) -> [f64; 3] {
    each(|axis| offsets.iter().map(|offset| offset[axis]).sum::<f64>() / offsets.len() as f64)
}

/// The sample standard deviations.
fn deviation(offsets: &[[f64; 3]]) -> [f64; 3] {
    let mean = mean(offsets);
    each(|axis| {
        let squares: f64 = offsets
            .iter()
            .map(|offset| (offset[axis] - mean[axis]).powi(2))
            .sum();
        (squares / (offsets.len() - 1) as f64).sqrt()
    })
}

/// The mean offset of each block of `hours`, but for those mostly empty.
/// Each offset comes with its seconds since the first.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a recording's seconds are few"
)]
fn block_means(offsets: &[(f64, [f64; 3])], hours: i64) -> Vec<[f64; 3]> {
    let length = hours as f64 * SECONDS_PER_HOUR;
    let mut blocks = BTreeMap::<i64, Vec<[f64; 3]>>::new();
    for (seconds, offset) in offsets {
        let block = (seconds / length).floor() as i64;
        blocks.entry(block).or_default().push(*offset);
    }
    let fullest = blocks.values().map(Vec::len).max().unwrap_or_default();
    blocks
        .values()
        .filter(|block| block.len() as f64 >= FILL_LEAST * fullest as f64)
        .map(|block| mean(block))
        .collect()
}

/// Half the 95 % intervals of the mean of independent blocks, if there are
/// enough of them.
fn interval(blocks: &[[f64; 3]]) -> Option<[f64; 3]> {
    if blocks.len() < BLOCKS_LEAST {
        return None;
    }
    let freedom = (blocks.len() - 1).min(STUDENT_95.len());
    let factor = STUDENT_95[freedom - 1] / (blocks.len() as f64).sqrt();
    let deviation = deviation(blocks);
    Some(each(|axis| factor * deviation[axis]))
}

impl Display for Average {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Geodetic {
            latitude,
            longitude,
            height,
        } = self.position.geodetic();
        let [north, east, up] = self.intervals;
        writeln!(f, "fixes       {} over {:.1} h", self.fixes, self.hours)?;
        writeln!(
            f,
            "latitude    {:16.8} deg  +/- {north:.2} m",
            latitude.to_degrees()
        )?;
        writeln!(
            f,
            "longitude   {:16.8} deg  +/- {east:.2} m",
            longitude.to_degrees()
        )?;
        writeln!(f, "height      {height:16.2} m    +/- {up:.2} m")?;
        let EarthCentered { x, y, z } = self.position;
        for (name, value) in [("X", x), ("Y", y), ("Z", z)] {
            writeln!(f, "{name:<12}{value:16.2} m")?;
        }
        let [north, east, up] = self.scatter;
        writeln!(
            f,
            "scatter     {north:.2} north, {east:.2} east, {up:.2} up, in m, of single fixes"
        )?;
        writeln!(f)?;
        writeln!(f, "The height is above the ellipsoid, not sea level.")?;
        writeln!(
            f,
            "Each +/- is a 95 % interval for chance alone.  Errors that last all day, of\n\
             the ionosphere, orbits and reflections, are not in it and can be meters.\n\
             For better, submit the survey to CSRS-PPP."
        )?;
        if self.hours < HOURS_WANTED {
            writeln!(
                f,
                "warning: under a day: the ionosphere's daily cycle does not average out"
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Average, AverageError};
    use crate::coordinates::Geodetic;
    use crate::log::{Fix, GpsTime};

    /// The seconds between the fixes made here.
    const STEP: u32 = 60;
    const FIXES_PER_HOUR: u32 = 3600 / STEP;

    /// Fixes whose height in meters is what `height` gives for the hour.
    fn fixes(hours: u32, height: impl Fn(u32) -> f64) -> Vec<Fix> {
        (0..hours * FIXES_PER_HOUR)
            .map(|index| Fix {
                time: GpsTime::new(2451, f64::from(index * STEP)),
                position: Geodetic {
                    latitude: 0.8,
                    longitude: -1.3,
                    height: height(index / FIXES_PER_HOUR),
                }
                .earth_centered(),
            })
            .collect()
    }

    #[test]
    fn the_mean_is_that_of_the_fixes() {
        let average = Average::new(&fixes(8, |hour| f64::from(hour % 2) * 2.0)).unwrap();
        let height = average.position.geodetic().height;
        assert!((height - 1.0).abs() < 1e-6, "{height}");
        let [north, east, _] = average.intervals;
        assert!(north < 1e-6 && east < 1e-6);
    }

    #[test]
    fn an_interval_is_that_of_the_blocks_not_the_fixes() {
        // Eight hours, half 1 m up and half 1 m down: a standard deviation
        // of sqrt(8 / 7) m, and t of 2.365 for 7 degrees of freedom.
        let average = Average::new(&fixes(8, |hour| f64::from(hour % 2) * 2.0 - 1.0)).unwrap();
        let wanted = 2.365 * (8.0_f64 / 7.0).sqrt() / 8.0_f64.sqrt();
        let [_, _, up] = average.intervals;
        assert!((up - wanted).abs() < 1e-6, "{up} is not {wanted}");
    }

    #[test]
    fn an_error_that_lasts_widens_the_interval() {
        // Twelve hours by turns of two hours: blocks of one hour take pairs
        // for independent, blocks of two do not.
        let average = Average::new(&fixes(12, |hour| f64::from(hour / 2 % 2) * 2.0 - 1.0)).unwrap();
        let wanted = 2.571 * (6.0_f64 / 5.0).sqrt() / 6.0_f64.sqrt();
        let [_, _, up] = average.intervals;
        assert!((up - wanted).abs() < 1e-6, "{up} is not {wanted}");
    }

    #[test]
    fn a_block_mostly_missing_is_left_out() {
        let mut fixes = fixes(8, |hour| if hour == 7 { 100.0 } else { 0.0 });
        fixes.truncate((7 * FIXES_PER_HOUR + 2) as usize);
        let [_, _, up] = Average::new(&fixes).unwrap().intervals;
        assert!(up < 1e-6, "{up}");
    }

    #[test]
    fn less_than_a_day_is_warned_of() {
        let warned = |hours| {
            let average = Average::new(&fixes(hours, |_| 0.0)).unwrap();
            average.to_string().contains("warning: under a day")
        };
        assert!(warned(12));
        assert!(!warned(24));
    }

    #[test]
    fn too_little_is_refused() {
        assert!(matches!(Average::new(&[]), Err(AverageError::NoFixes)));
        assert!(matches!(
            Average::new(&fixes(5, |_| 0.0)),
            Err(AverageError::Short { .. })
        ));
    }
}
