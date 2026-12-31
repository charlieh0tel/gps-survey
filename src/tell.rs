//! Messages for the user of a command that runs on.

use std::io::{Write, stderr};

use jiff::Timestamp;

/// Tells the user, with the time: a recording is looked back on.
///
/// A terminal gone or a disk full must not end it, so a failure to tell
/// is let go.
pub(crate) fn tell(text: &str) {
    let time = Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ");
    let _ = writeln!(stderr(), "{time} {text}");
}
