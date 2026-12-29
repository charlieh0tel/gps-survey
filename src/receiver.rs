//! Sets up a u-blox F9 receiver to record from, in RAM only.

use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use thiserror::Error;
use ublox_ubx::frame::{Deframer, Encode, EncodeError, MessageId, poll};
use ublox_ubx::message::{CFG_VALGET, CFG_VALSET, MON_VER, Message};
use ublox_ubx::val::{CfgValGetPoll, CfgValSet, ConfigItem, ConfigKey, Layer, Layers};

use crate::log::PAYLOAD_MOST;

/// How long a receiver may take to answer.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// The wait after a change of signals, which restarts the receiver's
/// tracking: 0.5 s at least (TIM 2.25 interface description, 5.9.19).
const SIGNAL_RESTART: Duration = Duration::from_secs(1);

/// Milliseconds between measurements.
const MEASUREMENT_INTERVAL: u64 = 1000;

/// Room for what one read may give.
const READ_MOST: usize = 1 << 16;

/// Room for any command sent here.
const COMMAND_MOST: usize = 512;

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
        (ConfigKey::RATE_MEAS, MEASUREMENT_INTERVAL),
        (ConfigKey::RATE_NAV, 1),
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
    #[error("the receiver did not answer {0}")]
    NoAnswer(&'static str),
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

    /// Asks for the version, which puts it in the log, and sets the
    /// signals and the messages.  Settings already right are left alone,
    /// so tracking is not restarted for nothing.  Says whether it was.
    pub(crate) fn configure(&mut self, bands: Bands) -> Result<bool, ReceiverError> {
        let mut command = [0; COMMAND_MOST];
        let length = poll(MON_VER, &mut command).map_err(ReceiverError::Encode)?;
        self.port.write_all(&command[..length])?;
        self.answer("MON-VER", |message| {
            matches!(message, Message::MonVer(_)).then_some(())
        })?;
        let restarted = self.set(&bands.items(), SIGNAL_RESTART)?;
        self.set(&output_items(), Duration::ZERO)?;
        Ok(restarted)
    }

    /// Sets what differs, and checks that it took.
    fn set(&mut self, items: &[ConfigItem], wait: Duration) -> Result<bool, ReceiverError> {
        let wrong = self.differing(items)?;
        if wrong.is_empty() {
            return Ok(false);
        }
        self.send(&CfgValSet {
            layers: Layers::RAM,
            transaction: None,
            items: &wrong,
        })?;
        let accepted = self.answer("CFG-VALSET", |message| acknowledgment(message, CFG_VALSET))?;
        if !accepted {
            return Err(ReceiverError::Refused("CFG-VALSET"));
        }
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
            .answer("CFG-VALGET", |message| match message {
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
        wanted: impl Fn(&Message<'_>) -> Option<T>,
    ) -> Result<T, ReceiverError> {
        let mut deframer = Deframer::<PAYLOAD_MOST>::new();
        let start = Instant::now();
        while start.elapsed() < ANSWER_TIME {
            for byte in self.pump()? {
                if let Some(Ok(frame)) = deframer.push(*byte)
                    && let Some(message) = Message::parse(frame)
                    && let Some(answer) = wanted(&message)
                {
                    return Ok(answer);
                }
            }
        }
        Err(ReceiverError::NoAnswer(name))
    }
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
    use super::{Bands, Receiver, ReceiverError};
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{self, Read, Write};
    use ublox_ubx::frame::encode;
    use ublox_ubx::message::{ACK_ACK, ACK_NAK, CFG_VALGET, MON_VER};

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
        settings: BTreeMap<u32, Vec<u8>>,
        sets: usize,
        out: VecDeque<u8>,
    }

    impl Fake {
        fn new(manner: Manner) -> Self {
            Self {
                manner,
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

    fn width(key: u32) -> usize {
        if key >> 28 == 3 { 2 } else { 1 }
    }

    impl Write for Fake {
        fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
            let payload = &frame[6..frame.len() - 2];
            match (frame[2], frame[3]) {
                (0x0a, 0x04) => self.reply(MON_VER, &[0; 40]),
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
            if self.out.is_empty() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.out.read(out)
        }
    }

    #[test]
    fn sets_only_what_differs_and_logs_it_all() {
        let mut receiver = Receiver::new(Fake::new(Manner::Obeys), Vec::new());
        assert!(receiver.configure(Bands::L1L2).unwrap());
        assert_eq!(receiver.port.sets, 2);
        assert_eq!(receiver.port.settings[&0x1031_0003], [1], "GPS L2C");
        assert!(
            !receiver.port.settings.contains_key(&0x1031_0009),
            "E5a is off"
        );
        assert!(receiver.log.starts_with(&[0xb5, 0x62, 0x0a, 0x04]));

        assert!(!receiver.configure(Bands::L1L2).unwrap());
        assert_eq!(receiver.port.sets, 2, "nothing to set");

        assert!(receiver.configure(Bands::L1L5).unwrap());
        assert_eq!(receiver.port.settings[&0x1031_0003], [0]);
        assert_eq!(receiver.port.settings[&0x1031_0009], [1]);
    }

    #[test]
    fn a_refusal_and_a_setting_not_taken_are_errors() {
        let configure =
            |manner| Receiver::new(Fake::new(manner), Vec::new()).configure(Bands::L1L2);
        assert!(matches!(
            configure(Manner::Refuses),
            Err(ReceiverError::Refused("CFG-VALSET"))
        ));
        assert!(matches!(
            configure(Manner::Pretends),
            Err(ReceiverError::Unchanged(keys)) if keys.contains(&0x1031_0003)
        ));
    }
}
