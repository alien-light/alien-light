use std::io;

/// Why the devices couldn't be listed.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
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
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Repr {
    #[error("couldn't connect to port {port}")]
    NotRunning { port: u16, source: io::Error },
    #[error("OpenRGB speaks version {version} of its protocol, and version 6 is needed")]
    TooOld { version: u32 },
    #[error("OpenRGB took too long to answer")]
    Timeout,
    #[error("the connection to OpenRGB closed early")]
    Disconnected { source: io::Error },
    #[error("OpenRGB's reply is damaged: {0}")]
    Damaged(&'static str),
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
