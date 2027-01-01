//! Sets up a u-blox F9 or M8 receiver to record from, in RAM only.

use std::io::{self, Read, Write};
use std::ops::RangeInclusive;
use std::thread::sleep;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use gps_types::units::Milliseconds;
use thiserror::Error;
use ublox_ubx::cfg::{CfgMsg, CfgRate, MeasurementRate, NavigationRate, TimeReference};
use ublox_ubx::frame::{Deframer, Encode, EncodeError, Frame, MessageId, poll};
use ublox_ubx::message::{
    CFG_MSG, CFG_RATE, CFG_VALGET, CFG_VALSET, MON_VER, Message, NAV_PVT, RXM_RAWX, RXM_SFRBX,
};
use ublox_ubx::mon::MonVer;
use ublox_ubx::val::{CfgValGetPoll, CfgValSet, ConfigItem, ConfigKey, Layer, Layers};

use crate::log::PAYLOAD_MOST;

/// The major protocol versions of the M8 generation, and the first with
/// the configuration items of the F9's.
const M8_PROTOCOLS: RangeInclusive<u32> = 15..=23;
const F9_PROTOCOL_FIRST: u32 = 27;

/// What a MON-VER extension starts with that gives the protocol version.
const PROTOCOL_NAME: &str = "PROTVER";

/// `UBX-SEC-UNIQID`, whose payload has the chip's serial number (TIM 2.25
/// interface description, 3.17.4).
const SEC_UNIQID: MessageId = MessageId::new(0x27, 0x03);

/// How long a receiver may take to answer.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// How long its raw data may take to start.
const RAW_TIME: Duration = Duration::from_secs(30);

/// The wait after a change of signals, which restarts the receiver's
/// tracking: 0.5 s at least (TIM 2.25 interface description, 5.9.19).
const SIGNAL_RESTART: Duration = Duration::from_secs(1);

/// The time between measurements.
const MEASUREMENT_RATE: MeasurementRate =
    MeasurementRate::new(Milliseconds(1000)).expect("an interval a receiver takes");

/// Measurements to a navigation solution.
const NAVIGATION_RATE: NavigationRate = NavigationRate::new(1).expect("a ratio a receiver takes");

/// Room for what one read may give.
const READ_MOST: usize = 1 << 16;

/// Room for any command sent here.
const COMMAND_MOST: usize = 512;

/// A generation of receivers set up in the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    M8,
    F9,
}

impl Generation {
    fn of(protocol: Option<u32>) -> Result<Self, ReceiverError> {
        match protocol {
            Some(major) if M8_PROTOCOLS.contains(&major) => Ok(Self::M8),
            Some(major) if major >= F9_PROTOCOL_FIRST => Ok(Self::F9),
            _ => Err(ReceiverError::Unsupported(protocol)),
        }
    }
}

/// Which receiver it is, to know it again: a device's name may come to
/// be another's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    protocol: Option<u32>,
    /// Its MON-VER strings, model and firmware among them.
    version: Vec<Vec<u8>>,
    /// Its SEC-UNIQID payload, if it answers that.
    chip: Option<Vec<u8>>,
}

/// What setting a receiver up did to its tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tracking {
    Kept,
    Restarted,
}

/// The two bands to record.  An F9T does one pair at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Bands {
    /// GPS L1 and L2C are what CSRS-PPP uses of it.
    #[value(name = "l1l2")]
    L1L2,
    /// The factory's.  Galileo E1 and E5a are what CSRS-PPP uses of it.
    #[value(name = "l1l5")]
    L1L5,
}

impl Bands {
    fn items(self) -> Vec<ConfigItem> {
        let l2 = self == Self::L1L2;
        [
            (ConfigKey::SIGNAL_GPS_ENA, true),
            (ConfigKey::SIGNAL_GPS_L1CA_ENA, true),
            (ConfigKey::SIGNAL_GPS_L2C_ENA, l2),
            // CSRS-PPP does not take GPS L5, and the factory has it off.
            (ConfigKey::SIGNAL_GPS_L5_ENA, false),
            (ConfigKey::SIGNAL_GAL_ENA, true),
            (ConfigKey::SIGNAL_GAL_E1_ENA, true),
            (ConfigKey::SIGNAL_GAL_E5A_ENA, !l2),
            (ConfigKey::SIGNAL_GAL_E5B_ENA, l2),
            (ConfigKey::SIGNAL_BDS_ENA, true),
            (ConfigKey::SIGNAL_BDS_B1_ENA, true),
            (ConfigKey::SIGNAL_BDS_B1C_ENA, !l2),
            (ConfigKey::SIGNAL_BDS_B2_ENA, l2),
            (ConfigKey::SIGNAL_BDS_B2A_ENA, !l2),
            (ConfigKey::SIGNAL_QZSS_ENA, true),
            (ConfigKey::SIGNAL_QZSS_L1CA_ENA, true),
            (ConfigKey::SIGNAL_QZSS_L2C_ENA, l2),
            (ConfigKey::SIGNAL_QZSS_L5_ENA, !l2),
        ]
        .map(|(key, on)| item(key, u64::from(on)))
        .to_vec()
    }
}

/// What the receiver is to send, over USB, once a second.
fn output_items() -> Vec<ConfigItem> {
    [
        (ConfigKey::RATE_MEAS, u64::from(MEASUREMENT_RATE.get().0)),
        (ConfigKey::RATE_NAV, u64::from(NAVIGATION_RATE.get())),
        (ConfigKey::MSGOUT_UBX_RXM_RAWX_USB, 1),
        (ConfigKey::MSGOUT_UBX_RXM_SFRBX_USB, 1),
        (ConfigKey::MSGOUT_UBX_NAV_PVT_USB, 1),
        (ConfigKey::USBOUTPROT_UBX, 1),
        (ConfigKey::USBOUTPROT_NMEA, 0),
    ]
    .map(|(key, value)| item(key, value))
    .to_vec()
}

const fn item(key: ConfigKey, value: u64) -> ConfigItem {
    ConfigItem { key, value }
}

/// Why a receiver could not be set up.
#[derive(Debug, Error)]
pub(crate) enum ReceiverError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("cannot encode a command: {0:?}")]
    Encode(EncodeError),
    #[error("the receiver's protocol version is not one known here: {0:?}")]
    Unsupported(Option<u32>),
    #[error("this receiver has two bands to choose from: give --bands")]
    BandsNeeded,
    #[error("this receiver has only L1: leave --bands out")]
    OneBand,
    #[error("the receiver did not answer {0}")]
    NoAnswer(&'static str),
    #[error("another receiver than the one first recorded is on this port")]
    Another,
    #[error("the receiver refused {0}")]
    Refused(&'static str),
    #[error("the receiver's settings did not change: {0:x?}")]
    Unchanged(Vec<u32>),
}

/// A receiver's port, every byte read from it copied to a log.
#[derive(Debug)]
pub(crate) struct Receiver<P, L> {
    port: P,
    log: L,
    buffer: Vec<u8>,
}

impl<P: Read + Write, L: Write> Receiver<P, L> {
    pub(crate) fn new(port: P, log: L) -> Self {
        Self {
            port,
            log,
            buffer: vec![0; READ_MOST],
        }
    }

    /// Reads what has come, logs it, and gives it; nothing if none came
    /// before the port's timeout.
    pub(crate) fn pump(&mut self) -> io::Result<&[u8]> {
        let length = match self.port.read(&mut self.buffer) {
            Ok(length) => length,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                0
            }
            Err(error) => return Err(error),
        };
        self.log.write_all(&self.buffer[..length])?;
        Ok(&self.buffer[..length])
    }

    /// Asks which receiver it is, which changes nothing in it, and puts
    /// its version in the log.
    pub(crate) fn identify(&mut self) -> Result<Identity, ReceiverError> {
        self.poll(MON_VER)?;
        let (protocol, version) = self.answer("MON-VER", ANSWER_TIME, |message| match message {
            Message::MonVer(version) => {
                let strings = [version.software, version.hardware]
                    .into_iter()
                    .chain(version.extensions())
                    .map(<[u8]>::to_vec)
                    .collect();
                Some((protocol(version), strings))
            }
            _ => None,
        })?;
        self.poll(SEC_UNIQID)?;
        let chip = match self.frame("SEC-UNIQID", ANSWER_TIME, |frame| {
            (frame.id() == SEC_UNIQID).then(|| frame.payload().to_vec())
        }) {
            Ok(chip) => Some(chip),
            Err(ReceiverError::NoAnswer(_)) => None,
            Err(error) => return Err(error),
        };
        Ok(Identity {
            protocol,
            version,
            chip,
        })
    }

    /// Sets the receiver up as its generation needs, and waits for its
    /// raw data.
    pub(crate) fn configure(
        &mut self,
        identity: &Identity,
        bands: Option<Bands>,
    ) -> Result<Tracking, ReceiverError> {
        let tracking = match (Generation::of(identity.protocol)?, bands) {
            (Generation::F9, Some(bands)) => self.configure_f9(bands)?,
            (Generation::M8, None) => self.configure_m8()?,
            (Generation::F9, None) => return Err(ReceiverError::BandsNeeded),
            (Generation::M8, Some(_)) => return Err(ReceiverError::OneBand),
        };
        self.answer("with RXM-RAWX", RAW_TIME, |message| {
            matches!(message, Message::RxmRawx(_)).then_some(())
        })?;
        Ok(tracking)
    }

    /// Settings already right are left alone, so tracking is not
    /// restarted for nothing.
    fn configure_f9(&mut self, bands: Bands) -> Result<Tracking, ReceiverError> {
        let restarted = self.set(&bands.items(), SIGNAL_RESTART)?;
        self.set(&output_items(), Duration::ZERO)?;
        Ok(if restarted {
            Tracking::Restarted
        } else {
            Tracking::Kept
        })
    }

    /// Leaves the satellite systems as they are: to turn Galileo on, an
    /// M8 must be saved to and reset (M8 protocol specification,
    /// 32.10.13, p. 208).
    fn configure_m8(&mut self) -> Result<Tracking, ReceiverError> {
        self.command(
            "CFG-RATE",
            CFG_RATE,
            &CfgRate {
                measurement_rate: MEASUREMENT_RATE,
                navigation_rate: NAVIGATION_RATE,
                time_reference: TimeReference::Gps,
            },
        )?;
        for message in [RXM_RAWX, RXM_SFRBX, NAV_PVT] {
            self.command("CFG-MSG", CFG_MSG, &CfgMsg { message, rate: 1 })?;
        }
        Ok(Tracking::Kept)
    }

    /// Sends a command and waits for it to be acknowledged.
    fn command(
        &mut self,
        name: &'static str,
        id: MessageId,
        message: &impl Encode,
    ) -> Result<(), ReceiverError> {
        self.send(message)?;
        if self.answer(name, ANSWER_TIME, |message| acknowledgment(message, id))? {
            Ok(())
        } else {
            Err(ReceiverError::Refused(name))
        }
    }

    /// Sets what differs, and checks that it took.
    fn set(&mut self, items: &[ConfigItem], wait: Duration) -> Result<bool, ReceiverError> {
        let wrong = self.differing(items)?;
        if wrong.is_empty() {
            return Ok(false);
        }
        self.command(
            "CFG-VALSET",
            CFG_VALSET,
            &CfgValSet {
                layers: Layers::RAM,
                transaction: None,
                items: &wrong,
            },
        )?;
        sleep(wait);
        let wrong = self.differing(items)?;
        if wrong.is_empty() {
            Ok(true)
        } else {
            Err(ReceiverError::Unchanged(
                wrong.iter().map(|item| item.key.0).collect(),
            ))
        }
    }

    /// The items the receiver now has another value of.
    fn differing(&mut self, items: &[ConfigItem]) -> Result<Vec<ConfigItem>, ReceiverError> {
        let keys: Vec<_> = items.iter().map(|item| item.key).collect();
        self.send(&CfgValGetPoll {
            layer: Layer::Ram,
            position: 0,
            keys: &keys,
        })?;
        let now = self
            .answer("CFG-VALGET", ANSWER_TIME, |message| match message {
                Message::CfgValGet(values) => Some(Some(values.items().collect::<Vec<_>>())),
                _ => (acknowledgment(message, CFG_VALGET) == Some(false)).then_some(None),
            })?
            .ok_or(ReceiverError::Refused("CFG-VALGET"))?;
        Ok(items
            .iter()
            .filter(|item| !now.contains(item))
            .copied()
            .collect())
    }

    fn poll(&mut self, id: MessageId) -> Result<(), ReceiverError> {
        let mut command = [0; COMMAND_MOST];
        let length = poll(id, &mut command).map_err(ReceiverError::Encode)?;
        Ok(self.port.write_all(&command[..length])?)
    }

    fn send(&mut self, message: &impl Encode) -> Result<(), ReceiverError> {
        let mut command = [0; COMMAND_MOST];
        let length = message
            .encode(&mut command)
            .map_err(ReceiverError::Encode)?;
        Ok(self.port.write_all(&command[..length])?)
    }

    /// Reads until a message `wanted` takes.
    fn answer<T>(
        &mut self,
        name: &'static str,
        time: Duration,
        wanted: impl Fn(&Message<'_>) -> Option<T>,
    ) -> Result<T, ReceiverError> {
        self.frame(name, time, |frame| wanted(&Message::parse(frame)?))
    }

    /// Reads until a frame `wanted` takes.
    fn frame<T>(
        &mut self,
        name: &'static str,
        time: Duration,
        wanted: impl Fn(Frame<'_>) -> Option<T>,
    ) -> Result<T, ReceiverError> {
        let mut deframer = Deframer::<PAYLOAD_MOST>::new();
        let start = Instant::now();
        while start.elapsed() < time {
            for byte in self.pump()? {
                if let Some(Ok(frame)) = deframer.push(*byte)
                    && let Some(answer) = wanted(frame)
                {
                    return Ok(answer);
                }
            }
        }
        Err(ReceiverError::NoAnswer(name))
    }
}

impl<P> Receiver<P, Vec<u8>> {
    /// Moves the log to where it is kept.
    pub(crate) fn log_to<L: Write>(self, mut log: L) -> io::Result<Receiver<P, L>> {
        log.write_all(&self.log)?;
        Ok(Receiver {
            port: self.port,
            log,
            buffer: self.buffer,
        })
    }
}

/// A receiver's major protocol version.
fn protocol(version: &MonVer<'_>) -> Option<u32> {
    version.extensions().find_map(|extension| {
        str::from_utf8(extension)
            .ok()?
            .strip_prefix(PROTOCOL_NAME)?
            .trim_start_matches(['=', ' '])
            .split('.')
            .next()?
            .parse()
            .ok()
    })
}

/// Whether a message acknowledges a command, or refuses it.
fn acknowledgment(message: &Message<'_>, command: MessageId) -> Option<bool> {
    match message {
        Message::AckAck(ack) if ack.message == command => Some(true),
        Message::AckNak(ack) if ack.message == command => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Bands, Receiver, ReceiverError, SEC_UNIQID, Tracking};
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{self, Read, Write};
    use ublox_ubx::frame::encode;
    use ublox_ubx::message::{ACK_ACK, ACK_NAK, CFG_VALGET, MON_VER, RXM_RAWX};

    const F9: &str = "PROTVER=29.25";
    const M8: &str = "PROTVER=22.00";

    /// What a fake receiver does with a CFG-VALSET.
    #[derive(Clone, Copy, PartialEq)]
    enum Manner {
        Obeys,
        Refuses,
        Pretends,
    }

    /// A receiver with settings, all zero until set.  Its keys here have
    /// values of one or two bytes.
    struct Fake {
        manner: Manner,
        protocol: &'static str,
        /// What tells it from others like it.
        chip: Option<u8>,
        /// The messages a CFG-MSG has turned on, class and ID.
        messages: Vec<[u8; 2]>,
        settings: BTreeMap<u32, Vec<u8>>,
        sets: usize,
        out: VecDeque<u8>,
    }

    impl Fake {
        fn new(protocol: &'static str, manner: Manner) -> Self {
            Self {
                manner,
                protocol,
                chip: Some(1),
                messages: Vec::new(),
                settings: BTreeMap::new(),
                sets: 0,
                out: VecDeque::new(),
            }
        }

        fn reply(&mut self, id: ublox_ubx::frame::MessageId, payload: &[u8]) {
            let mut frame = vec![0; payload.len() + 8];
            let length = encode(id, payload, &mut frame).unwrap();
            self.out.extend(&frame[..length]);
        }
    }

    fn configure(
        receiver: &mut Receiver<Fake, Vec<u8>>,
        bands: Option<Bands>,
    ) -> Result<Tracking, ReceiverError> {
        let identity = receiver.identify()?;
        receiver.configure(&identity, bands)
    }

    fn width(key: u32) -> usize {
        if key >> 28 == 3 { 2 } else { 1 }
    }

    impl Write for Fake {
        fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
            let payload = &frame[6..frame.len() - 2];
            match (frame[2], frame[3]) {
                (0x0a, 0x04) => {
                    let mut version = [0; 70];
                    version[40..40 + self.protocol.len()].copy_from_slice(self.protocol.as_bytes());
                    self.reply(MON_VER, &version);
                }
                (0x27, 0x03) => {
                    if let Some(chip) = self.chip {
                        self.reply(SEC_UNIQID, &[1, 0, 0, 0, chip]);
                    }
                }
                (0x06, id @ (0x01 | 0x08)) => {
                    assert_eq!(self.protocol, M8, "an F9 takes no such command");
                    if let [class, message, 1] = *payload {
                        self.messages.push([class, message]);
                    }
                    let answer = if self.manner == Manner::Refuses {
                        ACK_NAK
                    } else {
                        ACK_ACK
                    };
                    self.reply(answer, &[0x06, id]);
                }
                (0x06, 0x8a) => {
                    assert_eq!(payload[..4], [0, 1, 0, 0], "RAM only");
                    self.sets += 1;
                    let mut rest = &payload[4..];
                    while let Some((key, after)) = rest.split_first_chunk() {
                        let key = u32::from_le_bytes(*key);
                        let (value, after) = after.split_at(width(key));
                        if self.manner == Manner::Obeys {
                            self.settings.insert(key, value.to_vec());
                        }
                        rest = after;
                    }
                    let answer = if self.manner == Manner::Refuses {
                        ACK_NAK
                    } else {
                        ACK_ACK
                    };
                    self.reply(answer, &[0x06, 0x8a]);
                }
                (0x06, 0x8b) => {
                    let mut answer = vec![1, 0, 0, 0];
                    for key in payload[4..].chunks(4) {
                        let key = u32::from_le_bytes(key.try_into().unwrap());
                        answer.extend(key.to_le_bytes());
                        let unset = vec![0; width(key)];
                        answer.extend(self.settings.get(&key).unwrap_or(&unset));
                    }
                    self.reply(CFG_VALGET, &answer);
                    self.reply(ACK_ACK, &[0x06, 0x8b]);
                }
                other => panic!("unexpected command {other:x?}"),
            }
            Ok(frame.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for Fake {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let raw = self.messages.contains(&[0x02, 0x15])
                || self.settings.get(&0x2091_02a7) == Some(&vec![1]);
            if self.out.is_empty() && raw {
                self.reply(RXM_RAWX, &[0; 16]);
            }
            if self.out.is_empty() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.out.read(out)
        }
    }

    #[test]
    fn sets_only_what_differs_and_logs_it_all() {
        let mut receiver = Receiver::new(Fake::new(F9, Manner::Obeys), Vec::new());
        assert_eq!(
            configure(&mut receiver, Some(Bands::L1L2)).unwrap(),
            Tracking::Restarted
        );
        assert_eq!(receiver.port.sets, 2);
        assert_eq!(receiver.port.settings[&0x1031_0003], [1], "GPS L2C");
        assert!(
            !receiver.port.settings.contains_key(&0x1031_0009),
            "E5a is off"
        );
        assert!(receiver.log.starts_with(&[0xb5, 0x62, 0x0a, 0x04]));

        assert_eq!(
            configure(&mut receiver, Some(Bands::L1L2)).unwrap(),
            Tracking::Kept
        );
        assert_eq!(receiver.port.sets, 2, "nothing to set");

        configure(&mut receiver, Some(Bands::L1L5)).unwrap();
        assert_eq!(receiver.port.settings[&0x1031_0003], [0]);
        assert_eq!(receiver.port.settings[&0x1031_0009], [1]);
    }

    #[test]
    fn a_refusal_and_a_setting_not_taken_are_errors() {
        let configure = |manner| {
            configure(
                &mut Receiver::new(Fake::new(F9, manner), Vec::new()),
                Some(Bands::L1L2),
            )
        };
        assert!(matches!(
            configure(Manner::Refuses),
            Err(ReceiverError::Refused("CFG-VALSET"))
        ));
        assert!(matches!(
            configure(Manner::Pretends),
            Err(ReceiverError::Unchanged(keys)) if keys.contains(&0x1031_0003)
        ));
    }

    #[test]
    fn an_m8_is_told_only_its_rate_and_messages() {
        let mut receiver = Receiver::new(Fake::new(M8, Manner::Obeys), Vec::new());
        assert_eq!(configure(&mut receiver, None).unwrap(), Tracking::Kept);
        assert_eq!(
            receiver.port.messages,
            [[0x02, 0x15], [0x02, 0x13], [0x01, 0x07]]
        );
        assert_eq!(receiver.port.sets, 0);
        assert!(matches!(
            configure(
                &mut Receiver::new(Fake::new(M8, Manner::Refuses), Vec::new()),
                None
            ),
            Err(ReceiverError::Refused("CFG-RATE"))
        ));
    }

    #[test]
    fn bands_are_for_a_receiver_with_two() {
        let configure = |protocol, bands| {
            configure(
                &mut Receiver::new(Fake::new(protocol, Manner::Obeys), Vec::new()),
                bands,
            )
        };
        assert!(matches!(
            configure(F9, None),
            Err(ReceiverError::BandsNeeded)
        ));
        assert!(matches!(
            configure(M8, Some(Bands::L1L2)),
            Err(ReceiverError::OneBand)
        ));
        assert!(matches!(
            configure("PROTVER 14.00", None),
            Err(ReceiverError::Unsupported(Some(14)))
        ));
        assert!(matches!(
            configure("", None),
            Err(ReceiverError::Unsupported(None))
        ));
    }

    #[test]
    fn a_receiver_is_known_again_and_told_from_its_like() {
        let identity = |protocol, chip| {
            let mut fake = Fake::new(protocol, Manner::Obeys);
            fake.chip = chip;
            let mut receiver = Receiver::new(fake, Vec::new());
            let identity = receiver.identify().unwrap();
            assert_eq!(receiver.port.sets, 0);
            assert!(receiver.port.messages.is_empty(), "nothing was set");
            identity
        };
        assert_eq!(identity(F9, Some(1)), identity(F9, Some(1)));
        assert_ne!(identity(F9, Some(1)), identity(F9, Some(2)));
        assert_ne!(identity(F9, Some(1)), identity(M8, Some(1)));
        assert_eq!(identity(F9, None).chip, None);
    }

    #[test]
    fn the_log_moves_with_what_it_has() {
        let mut receiver = Receiver::new(Fake::new(F9, Manner::Obeys), Vec::new());
        receiver.identify().unwrap();
        let before = receiver.log.clone();
        assert!(before.starts_with(&[0xb5, 0x62, 0x0a, 0x04]));
        assert_eq!(receiver.log_to(Vec::new()).unwrap().log, before);
    }
}
