//! Positions on the Earth.

use serde::Deserialize;

/// A point in earth-centered, earth-fixed axes, in meters.  Read from
/// `survey.toml` as an array of X, Y and Z.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(from = "[f64; 3]")]
pub(crate) struct EarthCentered {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) z: f64,
}

impl From<[f64; 3]> for EarthCentered {
    fn from([x, y, z]: [f64; 3]) -> Self {
        Self { x, y, z }
    }
}
