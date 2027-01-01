//! Follows each signal's carrier phase from epoch to epoch, to find
//! where it was lost.

use std::collections::BTreeMap;

use gps_types::units::Milliseconds;
use ublox_ubx::rxm::Measurement;

use crate::log::GpsTime;
use crate::signal::{Code, Satellite, System};

/// The largest `cpStdev`, in its units of 0.004 cycles, of a phase worth
/// keeping.  RTKLIB's convbin has the same limit.
const PHASE_DEVIATION_MOST: u8 = 5;

/// Where `locktime` stops counting.
const LOCK_TIME_MOST: Milliseconds<i64> = Milliseconds(64_500);

/// One signal's measurements at one epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Observation {
    pub(crate) satellite: Satellite,
    pub(crate) code: Code,
    /// In meters.
    pub(crate) pseudorange: Option<f64>,
    /// In cycles.
    pub(crate) phase: Option<Phase>,
    /// In hertz, positive for an approaching satellite.
    pub(crate) doppler: f64,
    /// C/N0, in dB-Hz.
    pub(crate) strength: u8,
    /// A GLONASS satellite's frequency channel, -7 to 6.
    pub(crate) channel: Option<i8>,
}

/// A carrier phase good enough to use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Phase {
    pub(crate) cycles: f64,
    /// Lock may have been lost since this signal's last phase written:
    /// its count of whole cycles may have changed.
    pub(crate) slipped: bool,
}

/// What is remembered of a signal.
#[derive(Clone, Copy, Debug)]
struct State {
    /// When it was last measured.
    time: GpsTime,
    /// Its `locktime` then.
    lock: Milliseconds<i64>,
    half_cycle_subtracted: bool,
    /// A loss not yet reported on a phase.
    pending: bool,
}

/// Every signal's state.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    states: BTreeMap<(Satellite, Code), State>,
}

impl Tracker {
    /// Takes a signal's measurement at an epoch.
    /// Every epoch must be given, so that a loss between two kept ones
    /// is seen; `kept` says this one's phase is to be written, and so
    /// carries any loss since the last.
    pub(crate) fn observe(
        &mut self,
        time: GpsTime,
        clock_reset: bool,
        kept: bool,
        (satellite, code): (Satellite, Code),
        measurement: &Measurement,
    ) -> Observation {
        let lock = Milliseconds(i64::from(measurement.lock_time.0));
        let before = self.states.get(&(satellite, code));
        let lost = before.is_none_or(|before| {
            let since = time.milliseconds_since(before.time);
            lock < before.lock
                || lock < since
                // The count stops at its most, so after longer than that
                // it cannot say that lock was held; nor can a time gone
                // back.
                || !(Milliseconds(0)..=LOCK_TIME_MOST).contains(&since)
                || before.half_cycle_subtracted != measurement.half_cycle_subtracted
                || before.pending
        });
        let usable = measurement.carrier_phase_valid
            && measurement.half_cycle_valid
            && measurement.carrier_phase_deviation.get() <= PHASE_DEVIATION_MOST;
        // A reset steps phase and code alike by whole milliseconds, whole
        // cycles of every carrier here but a GLONASS channel's.
        let stepped = clock_reset && satellite.system == System::Glonass;
        let slipped = lost || stepped || !measurement.half_cycle_valid;
        self.states.insert(
            (satellite, code),
            State {
                time,
                lock,
                half_cycle_subtracted: measurement.half_cycle_subtracted,
                pending: slipped && !(usable && kept),
            },
        );
        Observation {
            satellite,
            code,
            pseudorange: measurement
                .pseudorange_valid
                .then(|| f64::from_bits(measurement.pseudorange.bits)),
            phase: usable.then(|| Phase {
                cycles: f64::from_bits(measurement.carrier_phase.bits),
                slipped,
            }),
            doppler: f64::from(f32::from_bits(measurement.doppler.bits)),
            strength: measurement.signal.0,
            channel: measurement.glonass_slot(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::Tracker;
    use crate::log::GpsTime;
    use crate::signal::identify;
    use gps_types::codec::Coded;
    use gps_types::units::{DecibelHertz, Milliseconds, SatelliteId};
    use ublox_ubx::gnss::{Signal, System};
    use ublox_ubx::rxm::{
        CarrierPhaseDeviation, DopplerDeviation, Measurement, PseudorangeDeviation,
    };
    use ublox_ubx::units::{F32Bits, F64Bits};

    const SATELLITE: SatelliteId = SatelliteId(5);

    /// A time so many milliseconds into a week.
    fn at(milliseconds: u32) -> GpsTime {
        GpsTime::new(2451, f64::from(milliseconds) / 1000.0)
    }

    /// A good GPS L1 C/A measurement of satellite 5.
    pub(crate) fn measurement(lock: u16) -> Measurement {
        Measurement {
            pseudorange: F64Bits::from_bits(21_707_706.836_f64.to_bits()),
            carrier_phase: F64Bits::from_bits(114_074_768.368_f64.to_bits()),
            doppler: F32Bits::from_bits((-860.941_f32).to_bits()),
            system: Coded::Known(System::Gps),
            id: SATELLITE,
            signal_id: Signal::GpsL1Ca.value(),
            frequency: 0,
            lock_time: Milliseconds(lock),
            signal: DecibelHertz(45),
            pseudorange_deviation: PseudorangeDeviation::new(4).unwrap(),
            carrier_phase_deviation: CarrierPhaseDeviation::new(1).unwrap(),
            doppler_deviation: DopplerDeviation::new(6).unwrap(),
            pseudorange_valid: true,
            carrier_phase_valid: true,
            half_cycle_valid: true,
            half_cycle_subtracted: false,
        }
    }

    /// Feeds one signal an epoch a second, all kept but as `kept` says,
    /// and gives each phase's `slipped`.
    fn slips(epochs: &[(Measurement, bool)]) -> Vec<Option<bool>> {
        let mut tracker = Tracker::default();
        let signal = identify(SATELLITE, Signal::GpsL1Ca).unwrap();
        (0..)
            .step_by(1000)
            .zip(epochs)
            .map(|(time, (measurement, kept))| {
                tracker
                    .observe(at(time), false, *kept, signal, measurement)
                    .phase
                    .map(|phase| phase.slipped)
            })
            .collect()
    }

    #[test]
    fn steady_lock_slips_only_at_its_start() {
        let epochs = [0, 1000, 2000, 64_500, 64_500].map(|lock| (measurement(lock), true));
        assert_eq!(
            slips(&epochs),
            [
                Some(true),
                Some(false),
                Some(false),
                Some(false),
                Some(false)
            ]
        );
    }

    #[test]
    fn a_loss_in_a_dropped_epoch_reaches_the_next_kept() {
        let epochs = [
            (measurement(5000), true),
            (measurement(200), false),
            (measurement(1200), false),
            (measurement(2200), true),
            (measurement(3200), true),
        ];
        let slips = slips(&epochs);
        assert_eq!(slips[3], Some(true));
        assert_eq!(slips[4], Some(false));
    }

    #[test]
    fn a_noisy_phase_is_dropped_but_not_a_slip() {
        let noisy = Measurement {
            carrier_phase_deviation: CarrierPhaseDeviation::new(6).unwrap(),
            ..measurement(6000)
        };
        let epochs = [
            (measurement(5000), true),
            (noisy, true),
            (measurement(7000), true),
        ];
        assert_eq!(slips(&epochs), [Some(true), None, Some(false)]);
    }

    #[test]
    fn an_unresolved_half_cycle_is_dropped_and_then_a_slip() {
        let unresolved = Measurement {
            half_cycle_valid: false,
            ..measurement(6000)
        };
        let epochs = [
            (measurement(5000), true),
            (unresolved, true),
            (measurement(7000), true),
        ];
        assert_eq!(slips(&epochs), [Some(true), None, Some(true)]);
    }

    #[test]
    fn a_change_of_half_cycle_is_a_slip() {
        let subtracted = Measurement {
            half_cycle_subtracted: true,
            ..measurement(6000)
        };
        let epochs = [(measurement(5000), true), (subtracted, true)];
        assert_eq!(slips(&epochs), [Some(true), Some(true)]);
    }

    #[test]
    fn a_reacquired_signal_is_a_slip_even_with_a_longer_lock() {
        let mut tracker = Tracker::default();
        let signal = identify(SATELLITE, Signal::GpsL1Ca).unwrap();
        tracker.observe(at(0), false, true, signal, &measurement(1000));
        let after = tracker.observe(at(20_000), false, true, signal, &measurement(5000));
        assert!(after.phase.unwrap().slipped);
    }

    #[test]
    fn a_gap_longer_than_the_lock_count_is_a_slip() {
        let slipped_after = |gap| {
            let mut tracker = Tracker::default();
            let signal = identify(SATELLITE, Signal::GpsL1Ca).unwrap();
            tracker.observe(at(0), false, true, signal, &measurement(64_500));
            let after = tracker.observe(at(gap), false, true, signal, &measurement(64_500));
            after.phase.unwrap().slipped
        };
        assert!(!slipped_after(64_500));
        assert!(slipped_after(64_501));
        assert!(slipped_after(130_000));
    }

    #[test]
    fn a_clock_reset_is_a_slip_of_glonass_alone() {
        for (signal, slipped) in [(Signal::GpsL1Ca, false), (Signal::GlonassL1Of, true)] {
            let mut tracker = Tracker::default();
            let signal = identify(SATELLITE, signal).unwrap();
            tracker.observe(at(0), false, true, signal, &measurement(5000));
            let after = tracker.observe(at(1000), true, true, signal, &measurement(6000));
            assert_eq!(after.phase.unwrap().slipped, slipped);
        }
    }
}
