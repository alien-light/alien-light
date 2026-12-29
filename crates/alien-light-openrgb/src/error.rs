use std::{error, fmt, io};

/// Why the devices couldn't be listed or changed.
#[derive(Debug)]
pub struct Error(Box<Repr>);

/// What went wrong, for a caller that says what to do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Nothing accepts connections at the port.
    NotRunning,
    /// OpenRGB is older than 1.0.
    TooOld,
    /// OpenRGB took too long to connect or to reply.
    Timeout,
    /// The connection closed before the reply was complete.
    Disconnected,
    /// A reply breaks OpenRGB's protocol, or the replies add up to too much.
    Damaged,
    /// OpenRGB refused a change. The connection still works.
    Refused,
    /// The device is no longer in OpenRGB. The connection still works.
    DeviceGone,
    /// OpenRGB's list of devices changed after it was read. The connection still works.
    ListChanged,
    /// The caller gave more or fewer colours than the device has LEDs. The connection still works.
    WrongCount,
}

#[derive(Debug)]
pub(crate) enum Repr {
    NotRunning { port: u16, source: io::Error },
    TooOld { version: u32 },
    Timeout,
    Disconnected { source: io::Error },
    Damaged(&'static str),
    Refused { status: u32 },
    DeviceGone,
    ListChanged,
    WrongCount { leds: u16, colours: usize },
}

impl Error {
    /// Returns what went wrong.
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match *self.0 {
            Repr::NotRunning { .. } => ErrorKind::NotRunning,
            Repr::TooOld { .. } => ErrorKind::TooOld,
            Repr::Timeout => ErrorKind::Timeout,
            Repr::Disconnected { .. } => ErrorKind::Disconnected,
            Repr::Damaged(_) => ErrorKind::Damaged,
            Repr::Refused { .. } => ErrorKind::Refused,
            Repr::DeviceGone => ErrorKind::DeviceGone,
            Repr::ListChanged => ErrorKind::ListChanged,
            Repr::WrongCount { .. } => ErrorKind::WrongCount,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Repr::NotRunning { port, .. } => write!(f, "couldn't connect to port {port}"),
            Repr::TooOld { version } => write!(
                f,
                "OpenRGB speaks version {version} of its protocol, and version 6 is needed"
            ),
            Repr::Timeout => f.write_str("OpenRGB took too long to answer"),
            Repr::Disconnected { .. } => f.write_str("the connection to OpenRGB closed early"),
            Repr::Damaged(how) => write!(f, "OpenRGB's reply is damaged: {how}"),
            Repr::Refused { status } => {
                write!(f, "OpenRGB refused a change, with status {status}")
            }
            Repr::DeviceGone => f.write_str("the device is gone from OpenRGB"),
            Repr::ListChanged => f.write_str("OpenRGB's list of devices changed"),
            Repr::WrongCount { leds, colours } => write!(
                f,
                "the device has {leds} LEDs, but {colours} colours were given"
            ),
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match &*self.0 {
            Repr::NotRunning { source, .. } | Repr::Disconnected { source } => Some(source),
            Repr::TooOld { .. }
            | Repr::Timeout
            | Repr::Damaged(_)
            | Repr::Refused { .. }
            | Repr::DeviceGone
            | Repr::ListChanged
            | Repr::WrongCount { .. } => None,
        }
    }
}

impl From<Repr> for Error {
    fn from(repr: Repr) -> Self {
        Self(Box::new(repr))
    }
}

/// Reports a failure on an open connection.
impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        if is_timeout(&source) {
            Repr::Timeout.into()
        } else {
            Repr::Disconnected { source }.into()
        }
    }
}

/// Whether a time limit ran out, which Linux and Windows report differently.
pub(crate) fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}
