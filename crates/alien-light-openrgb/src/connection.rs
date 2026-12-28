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
const NAME: &[u8] = b"Alien Light\0";

/// The largest payload OpenRGB allows, in bytes.
const MAX_PAYLOAD: u32 = 8 * 1024 * 1024;
/// More devices than any PC has. It limits how long a false list can keep the client busy.
const MAX_DEVICES: u32 = 1024;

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
}

impl Connection {
    /// Connects to this computer, checks the version, and gives the client's name.
    pub(crate) fn open(port: u16, timeout: Duration) -> Result<Self, Error> {
        // `connect_timeout` and `set_write_timeout` reject zero.
        let timeout = timeout.max(Duration::from_millis(1));
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, timeout).map_err(|source| {
            if is_timeout(&source) {
                Repr::Timeout
            } else {
                Repr::NotRunning { port, source }
            }
        })?;
        stream.set_write_timeout(Some(timeout))?;
        let mut connection = Self { stream, timeout };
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

    /// Starts the time limit for one reply.
    fn replies(&self) -> Replies<'_> {
        Replies {
            stream: &self.stream,
            started: Instant::now(),
            timeout: self.timeout,
        }
    }
}

/// Reads from a stream until a time limit, however slowly the bytes arrive.
struct Replies<'a> {
    stream: &'a TcpStream,
    started: Instant,
    timeout: Duration,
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

fn read_message(stream: &mut impl Read) -> Result<Message, Error> {
    let mut header = [0; 16];
    stream.read_exact(&mut header)?;
    let mut fields = Fields::new(&header);
    if fields.bytes(MAGIC.len())? != MAGIC {
        return Err(Repr::Damaged("it isn't an OpenRGB message").into());
    }
    let device = fields.u32()?;
    let kind = fields.u32()?;
    let size = fields.u32()?;
    if size > MAX_PAYLOAD {
        return Err(Repr::Damaged("it's too big").into());
    }
    let mut payload = Vec::new();
    read_payload(stream, size, &mut payload)?;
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
    use super::{MAX_PAYLOAD, read_payload};

    #[test]
    fn a_claimed_huge_size_reserves_only_what_arrives() {
        let mut payload = Vec::new();
        let result = read_payload(&mut [1, 2, 3].as_slice(), MAX_PAYLOAD, &mut payload);
        assert!(result.is_err());
        assert_eq!(payload, [1, 2, 3]);
        assert!(payload.capacity() < 1024, "{}", payload.capacity());
    }
}
