use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use crate::{
    error::{Error, Repr, is_timeout},
    fields::Fields,
};

const MAGIC: [u8; 4] = *b"ORGB";
const PROTOCOL_VERSION: u32 = 6;
const HEADER_SIZE: u32 = 16;
const NAME: &[u8] = b"Alien Light\0";

/// The most bytes OpenRGB can send in one listing, counting headers and skipped messages.
///
/// It's also the most OpenRGB allows in one message, so no message needs a limit of its own. A
/// device takes a few kilobytes, so this fits hundreds of them. It leaves room for the messages
/// OpenRGB sends unasked, such as 4 bytes for each LED whenever an effect changes the colours.
/// What the client keeps is at most a few times what it reads, so this limits that too.
const MAX_LISTING: u32 = 8 * 1024 * 1024;
/// More devices than any PC has.
const MAX_DEVICES: u32 = 1024;
/// How many times the limit for one reply a whole listing can take. OpenRGB answers from memory,
/// so only a false or stuck one needs longer.
const MAX_WAITS: u32 = 10;

/// The only messages this client can send.
#[derive(Clone, Copy)]
enum Request {
    DeviceList = 0,
    DeviceDetails = 1,
    ProtocolVersion = 40,
    ClientName = 50,
}

/// The number of the message that says OpenRGB has dealt with a request.
const ACKNOWLEDGEMENT: u32 = 10;

/// A message from OpenRGB.
struct Message {
    device: u32,
    kind: u32,
    payload: Vec<u8>,
}

/// A connection to an OpenRGB that speaks version 6.
pub(crate) struct Connection {
    stream: TcpStream,
    timeout: Duration,
    opened: Instant,
    /// How many more bytes OpenRGB can send.
    allowance: u32,
}

impl Connection {
    /// Connects to this computer, checks the version, and gives the client's name.
    pub(crate) fn open(port: u16, timeout: Duration) -> Result<Self, Error> {
        // `connect_timeout` and `set_write_timeout` reject zero.
        let timeout = timeout.max(Duration::from_millis(1));
        let opened = Instant::now();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, timeout).map_err(|source| {
            if is_timeout(&source) {
                Repr::Timeout
            } else {
                Repr::NotRunning { port, source }
            }
        })?;
        stream.set_write_timeout(Some(timeout))?;
        let mut connection = Self {
            stream,
            timeout,
            opened,
            allowance: MAX_LISTING,
        };
        connection.check_version()?;
        connection.send(Request::ClientName, 0, NAME)?;
        Ok(connection)
    }

    fn check_version(&mut self) -> Result<(), Error> {
        let request = Request::ProtocolVersion;
        self.send(request, 0, &PROTOCOL_VERSION.to_le_bytes())?;
        let mut replies = self.replies();
        // An older OpenRGB doesn't acknowledge a message, so stop at the reply itself.
        let reply = loop {
            let message = read_message(&mut replies)?;
            if message.kind == request as u32 {
                break message;
            }
        };
        let mut fields = Fields::new(&reply.payload);
        let version = fields.u32()?;
        fields.finish()?;
        if version < PROTOCOL_VERSION {
            return Err(Repr::TooOld { version }.into());
        }
        Ok(())
    }

    /// Asks for the IDs of the devices.
    pub(crate) fn device_ids(&mut self) -> Result<Vec<u32>, Error> {
        let list = self
            .ask(Request::DeviceList, 0)?
            .ok_or(Repr::Damaged("the device list is missing"))?;
        let mut fields = Fields::new(&list);
        let count = fields.u32()?;
        if count > MAX_DEVICES {
            return Err(Repr::Damaged("it lists too many devices").into());
        }
        let mut ids = Vec::new();
        for _ in 0..count {
            ids.push(fields.u32()?);
        }
        fields.finish()?;
        Ok(ids)
    }

    /// Asks for one device's details, or returns `None` if the device is gone.
    pub(crate) fn device_details(&mut self, id: u32) -> Result<Option<Vec<u8>>, Error> {
        self.ask(Request::DeviceDetails, id)
    }

    /// Sends a request, and returns the payload of its reply.
    ///
    /// OpenRGB acknowledges each request after any reply to it. So an acknowledgement on its own
    /// means there's no reply to wait for.
    fn ask(&mut self, request: Request, device: u32) -> Result<Option<Vec<u8>>, Error> {
        self.send(request, device, &[])?;
        let mut replies = self.replies();
        let mut reply = None;
        loop {
            let message = read_message(&mut replies)?;
            if message.device != device {
                continue;
            }
            if message.kind == request as u32 {
                reply = Some(message.payload);
            } else if message.kind == ACKNOWLEDGEMENT {
                let mut fields = Fields::new(&message.payload);
                let acknowledged = fields.u32()?;
                fields.skip_u32s(1)?; // The status, which is success even for a missing device.
                fields.finish()?;
                if acknowledged == request as u32 {
                    return Ok(reply);
                }
            }
        }
    }

    fn send(&mut self, request: Request, device: u32, payload: &[u8]) -> Result<(), Error> {
        let size = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let header = [device, request as u32, size].map(u32::to_le_bytes);
        let message = [&MAGIC, header.as_flattened(), payload].concat();
        Ok(self.stream.write_all(&message)?)
    }

    /// Starts the time limit for one reply, which ends early if the whole listing's does.
    fn replies(&mut self) -> Replies<'_> {
        let listing = self.timeout.saturating_mul(MAX_WAITS);
        Replies {
            stream: &self.stream,
            started: Instant::now(),
            timeout: self
                .timeout
                .min(listing.saturating_sub(self.opened.elapsed())),
            allowance: &mut self.allowance,
        }
    }
}

/// Reads from a stream until a time limit, however slowly the bytes arrive.
struct Replies<'a> {
    stream: &'a TcpStream,
    started: Instant,
    timeout: Duration,
    allowance: &'a mut u32,
}

impl Read for Replies<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.timeout.saturating_sub(self.started.elapsed());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buffer)
    }
}

fn read_message(replies: &mut Replies<'_>) -> Result<Message, Error> {
    let mut header = [0; HEADER_SIZE as usize];
    replies.read_exact(&mut header)?;
    let mut fields = Fields::new(&header);
    if fields.bytes(MAGIC.len())? != MAGIC {
        return Err(Repr::Damaged("it isn't an OpenRGB message").into());
    }
    let device = fields.u32()?;
    let kind = fields.u32()?;
    let size = fields.u32()?;
    // Take the whole message off the allowance before reading its payload.
    *replies.allowance = replies
        .allowance
        .checked_sub(HEADER_SIZE.saturating_add(size))
        .ok_or(Repr::Damaged("it's too big"))?;
    let mut payload = Vec::new();
    read_payload(replies, size, &mut payload)?;
    Ok(Message {
        device,
        kind,
        payload,
    })
}

/// Reads `size` bytes into `payload`, which grows only as they arrive.
fn read_payload(stream: &mut impl Read, size: u32, payload: &mut Vec<u8>) -> Result<(), Error> {
    let read = stream.take(size.into()).read_to_end(payload)?;
    if u32::try_from(read) != Ok(size) {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MAX_LISTING, read_payload};

    #[test]
    fn a_claimed_huge_size_reserves_only_what_arrives() {
        let mut payload = Vec::new();
        let result = read_payload(&mut [1, 2, 3].as_slice(), MAX_LISTING, &mut payload);
        assert!(result.is_err());
        assert_eq!(payload, [1, 2, 3]);
        assert!(payload.capacity() < 1024, "{}", payload.capacity());
    }
}
