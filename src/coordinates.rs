//! Positions on the Earth.

use serde::Deserialize;

/// The ellipsoid of WGS 84.
const SEMI_MAJOR_AXIS: f64 = 6_378_137.0;
const FLATTENING: f64 = 1.0 / 298.257_223_563;
const ECCENTRICITY_SQUARED: f64 = FLATTENING * (2.0 - FLATTENING);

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

impl EarthCentered {
    /// The same point by latitude, longitude and height.  Not for one near
    /// the Earth's center.
    pub(crate) fn geodetic(self) -> Geodetic {
        /// Each pass cuts the error to about a hundredth: this many leave
        /// only rounding.
        const PASSES: usize = 10;
        let across = self.x.hypot(self.y);
        let start = self.z.atan2(across * (1.0 - ECCENTRICITY_SQUARED));
        let latitude = (0..PASSES).fold(start, |latitude, _| {
            let sine = latitude.sin();
            (self.z + ECCENTRICITY_SQUARED * radius(latitude) * sine).atan2(across)
        });
        let (sine, cosine) = latitude.sin_cos();
        Geodetic {
            latitude,
            longitude: self.y.atan2(self.x),
            height: across * cosine + self.z * sine
                - SEMI_MAJOR_AXIS * (1.0 - ECCENTRICITY_SQUARED * sine * sine).sqrt(),
        }
    }
}

/// A point by its place on the WGS 84 ellipsoid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Geodetic {
    /// In radians, north positive.
    pub(crate) latitude: f64,
    /// In radians, east positive.
    pub(crate) longitude: f64,
    /// In meters, above the ellipsoid.
    pub(crate) height: f64,
}

impl Geodetic {
    pub(crate) fn earth_centered(self) -> EarthCentered {
        let radius = radius(self.latitude);
        let across = (radius + self.height) * self.latitude.cos();
        EarthCentered {
            x: across * self.longitude.cos(),
            y: across * self.longitude.sin(),
            z: (radius * (1.0 - ECCENTRICITY_SQUARED) + self.height) * self.latitude.sin(),
        }
    }

    /// How far north, east and up of here a point is, in meters, by the
    /// axes here.
    pub(crate) fn local(self, point: EarthCentered) -> [f64; 3] {
        let here = self.earth_centered();
        let [x, y, z] = [point.x - here.x, point.y - here.y, point.z - here.z];
        let (sine, cosine) = self.latitude.sin_cos();
        let (east_sine, east_cosine) = self.longitude.sin_cos();
        let outward = x * east_cosine + y * east_sine;
        [
            z * cosine - outward * sine,
            y * east_cosine - x * east_sine,
            outward * cosine + z * sine,
        ]
    }
}

/// The ellipsoid's radius of curvature, east and west, in meters.
fn radius(latitude: f64) -> f64 {
    SEMI_MAJOR_AXIS / (1.0 - ECCENTRICITY_SQUARED * latitude.sin().powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::{EarthCentered, Geodetic};

    #[test]
    fn there_and_back_is_the_same_point() {
        for (latitude, longitude, height) in [
            (45.0_f64, -75.0_f64, 60.0),
            (-89.99, 179.9, 2800.0),
            (0.0, 0.0, -30.0),
        ] {
            let point = Geodetic {
                latitude: latitude.to_radians(),
                longitude: longitude.to_radians(),
                height,
            };
            let back = point.earth_centered().geodetic();
            assert!((back.latitude - point.latitude).abs() < 1e-14);
            assert!((back.longitude - point.longitude).abs() < 1e-14);
            assert!((back.height - height).abs() < 1e-6);
        }
    }

    #[test]
    fn local_axes_are_north_east_and_up() {
        let here = Geodetic {
            latitude: 0.0,
            longitude: std::f64::consts::FRAC_PI_2,
            height: 0.0,
        };
        let EarthCentered { x, y, z } = here.earth_centered();
        let there = EarthCentered::from([x - 2.0, y + 3.0, z + 1.0]);
        for (got, wanted) in here.local(there).into_iter().zip([1.0, 2.0, 3.0]) {
            assert!((got - wanted).abs() < 1e-6, "{got} is not {wanted}");
        }
    }
}
