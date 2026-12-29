//! The signals CSRS-PPP takes, and their names in UBX and in RINEX.

use std::fmt::{Display, Formatter, Result};

use ublox_ubx::message::{SYSTEM_GALILEO, SYSTEM_GLONASS, SYSTEM_GPS};

/// `sigId` of each signal taken: F9 TIM 2.25 interface description, table
/// 4 (pp. 16-17); GLONASS, which that firmware lacks, from TIM 2.20's.
pub(crate) const GPS_L1_CA: u8 = 0;
pub(crate) const GPS_L2_CL: u8 = 3;
const GPS_L2_CM: u8 = 4;
pub(crate) const GLONASS_L1_OF: u8 = 0;
const GLONASS_L2_OF: u8 = 2;
const GALILEO_E1_C: u8 = 0;
const GALILEO_E5A_Q: u8 = 4;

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
pub(crate) const fn identify(system: u8, number: u8, signal: u8) -> Option<(Satellite, Code)> {
    let (system, band, attribute) = match (system, signal) {
        (SYSTEM_GPS, GPS_L1_CA) => (System::Gps, '1', 'C'),
        (SYSTEM_GPS, GPS_L2_CL) => (System::Gps, '2', 'L'),
        (SYSTEM_GPS, GPS_L2_CM) => (System::Gps, '2', 'S'),
        (SYSTEM_GLONASS, GLONASS_L1_OF) => (System::Glonass, '1', 'C'),
        (SYSTEM_GLONASS, GLONASS_L2_OF) => (System::Glonass, '2', 'C'),
        (SYSTEM_GALILEO, GALILEO_E1_C) => (System::Galileo, '1', 'C'),
        (SYSTEM_GALILEO, GALILEO_E5A_Q) => (System::Galileo, '5', 'Q'),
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
    use ublox_ubx::message::{SYSTEM_BEIDOU, SYSTEM_GALILEO, SYSTEM_GLONASS, SYSTEM_GPS};

    fn name(system: u8, number: u8, signal: u8) -> Option<String> {
        identify(system, number, signal).map(|(satellite, code)| format!("{satellite} {code}"))
    }

    #[test]
    fn names_the_signals_csrs_ppp_takes() {
        assert_eq!(name(SYSTEM_GPS, 5, 0).as_deref(), Some("G05 1C"));
        assert_eq!(name(SYSTEM_GPS, 32, 3).as_deref(), Some("G32 2L"));
        assert_eq!(name(SYSTEM_GALILEO, 2, 4).as_deref(), Some("E02 5Q"));
        assert_eq!(name(SYSTEM_GLONASS, 24, 2).as_deref(), Some("R24 2C"));
    }

    #[test]
    fn refuses_the_others() {
        assert_eq!(name(SYSTEM_GPS, 5, 7), None, "GPS L5 Q");
        assert_eq!(name(SYSTEM_GALILEO, 2, 6), None, "Galileo E5b Q");
        assert_eq!(name(SYSTEM_BEIDOU, 5, 0), None);
        assert_eq!(name(SYSTEM_GLONASS, 255, 0), None, "unidentified");
        assert_eq!(name(SYSTEM_GPS, 0, 0), None);
    }
}
