//! The signals CSRS-PPP takes, and their names in UBX and in RINEX.

use std::fmt::{Display, Formatter, Result};

use gps_types::units::SatelliteId;
use ublox_ubx::gnss::Signal;

/// The highest satellite number RINEX has for each system.
const GPS_SATELLITES: u8 = 32;
const GLONASS_SATELLITES: u8 = 32;
const GALILEO_SATELLITES: u8 = 36;

/// A satellite system, in the order RINEX lists them here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum System {
    Gps,
    Glonass,
    Galileo,
}

impl System {
    pub(crate) const fn letter(self) -> char {
        match self {
            Self::Gps => 'G',
            Self::Glonass => 'R',
            Self::Galileo => 'E',
        }
    }

    /// How many satellites it has, to refuse a number standing for an
    /// unidentified one: UBX gives such a GLONASS satellite 255.
    const fn satellites(self) -> u8 {
        match self {
            Self::Gps => GPS_SATELLITES,
            Self::Glonass => GLONASS_SATELLITES,
            Self::Galileo => GALILEO_SATELLITES,
        }
    }
}

/// A satellite of a system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Satellite {
    pub(crate) system: System,
    pub(crate) number: u8,
}

impl Display for Satellite {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}{:02}", self.system.letter(), self.number)
    }
}

/// A signal's band and attribute as RINEX 3 writes them, such as `2L`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Code {
    pub(crate) band: char,
    pub(crate) attribute: char,
}

impl Display for Code {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}{}", self.band, self.attribute)
    }
}

/// Names a UBX measurement's satellite and signal; `None` for one that
/// CSRS-PPP does not take.
///
/// What it takes is NRCan's list of signals for v5.
pub(crate) const fn identify(
    SatelliteId(number): SatelliteId,
    signal: Signal,
) -> Option<(Satellite, Code)> {
    let (system, band, attribute) = match signal {
        Signal::GpsL1Ca => (System::Gps, '1', 'C'),
        Signal::GpsL2Cl => (System::Gps, '2', 'L'),
        Signal::GpsL2Cm => (System::Gps, '2', 'S'),
        Signal::GlonassL1Of => (System::Glonass, '1', 'C'),
        Signal::GlonassL2Of => (System::Glonass, '2', 'C'),
        Signal::GalileoE1C => (System::Galileo, '1', 'C'),
        Signal::GalileoE5aQ => (System::Galileo, '5', 'Q'),
        _ => return None,
    };
    if number == 0 || number > system.satellites() {
        return None;
    }
    Some((Satellite { system, number }, Code { band, attribute }))
}

#[cfg(test)]
mod tests {
    use super::identify;
    use gps_types::units::SatelliteId;
    use ublox_ubx::gnss::Signal;

    fn name(number: u8, signal: Signal) -> Option<String> {
        identify(SatelliteId(number), signal).map(|(satellite, code)| format!("{satellite} {code}"))
    }

    #[test]
    fn names_the_signals_csrs_ppp_takes() {
        assert_eq!(name(5, Signal::GpsL1Ca).as_deref(), Some("G05 1C"));
        assert_eq!(name(32, Signal::GpsL2Cl).as_deref(), Some("G32 2L"));
        assert_eq!(name(2, Signal::GalileoE5aQ).as_deref(), Some("E02 5Q"));
        assert_eq!(name(24, Signal::GlonassL2Of).as_deref(), Some("R24 2C"));
    }

    #[test]
    fn refuses_the_others() {
        assert_eq!(name(5, Signal::GpsL5Q), None);
        assert_eq!(name(2, Signal::GalileoE5bQ), None);
        assert_eq!(name(5, Signal::BeiDouB1iD1), None);
        assert_eq!(name(255, Signal::GlonassL1Of), None, "unidentified");
        assert_eq!(name(0, Signal::GpsL1Ca), None);
    }
}
