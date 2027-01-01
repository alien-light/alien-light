use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    mem,
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    error::{Error, ErrorKind, Repr, is_timeout},
    fields::Fields,
};

const MAGIC: [u8; 4] = *b"ORGB";
const PROTOCOL_VERSION: u32 = 6;
const HEADER_SIZE: u32 = 16;
const NAME: &[u8] = b"Alien Light\0";

/// The most bytes OpenRGB can send in one listing, or while the client waits for one change,
/// counting headers and skipped messages.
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

/// The shortest time between two changes to one device.
///
/// Each change can wear a device, and some ignore one that comes too soon after the last. So this
/// is a safety rule, and it's here because every change goes through [`Connection::change`].
const CHANGE_GAP: Duration = Duration::from_millis(200);
/// How long to wait between two looks for a message, or for a request to stop waiting.
const LOOK_GAP: Duration = Duration::from_millis(50);

/// The only messages this client can send.
#[derive(Clone, Copy)]
enum Request {
    DeviceList = 0,
    DeviceDetails = 1,
    ProtocolVersion = 40,
    ClientName = 50,
    Rescan = 140,
    SetColours = 1050,
    ChooseLedMode = 1100,
}

/// The number of the message that says OpenRGB has dealt with a request.
const ACKNOWLEDGEMENT: u32 = 10;
/// The number of the message that says OpenRGB's list of devices changed.
const LIST_CHANGED: u32 = 100;

/// A message from OpenRGB.
struct Message {
    device: u32,
    kind: u32,
    payload: Vec<u8>,
}

/// What the client knows about OpenRGB's list of devices.
#[derive(Clone, Copy)]
struct List {
    /// Whether the IDs are no use, because the list hasn't been read since it last changed.
    stale: bool,
    /// Whether it has changed since the last call to [`Connection::take_list_change`].
    news: bool,
}

/// A connection to an OpenRGB that speaks version 6.
pub(crate) struct Connection {
    port: u16,
    stream: TcpStream,
    timeout: Duration,
    /// Ends the wait for a reply early, once it's set.
    stop: Option<Arc<AtomicBool>>,
    /// When the limits on a whole listing, or on one change, last started again.
    renewed: Instant,
    /// How many more bytes OpenRGB can send until they start again.
    allowance: u32,
    list: List,
    /// When OpenRGB answered the last change to each device in the list.
    changed_at: BTreeMap<u32, Instant>,
    /// When it answered the last change made with an older list. An ID there can be another device
    /// here, so this counts for every device.
    changed_before: Option<Instant>,
}

impl Connection {
    /// Connects to this computer, checks the version, and gives the client's name.
    ///
    /// `connecting` limits how long it waits to connect, and `timeout` how long for each reply.
    pub(crate) fn open(
        port: u16,
        connecting: Duration,
        timeout: Duration,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Self, Error> {
        // `connect_timeout` and `set_write_timeout` reject zero.
        let connecting = connecting.max(Duration::from_millis(1));
        let timeout = timeout.max(Duration::from_millis(1));
        let renewed = Instant::now();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, connecting).map_err(|source| {
            if is_timeout(&source) {
                Repr::Timeout
            } else {
                Repr::NotRunning { port, source }
            }
        })?;
        let mut connection = Self {
            port,
            stream,
            timeout,
            stop,
            renewed,
            allowance: MAX_LISTING,
            list: List {
                stale: true,
                news: false,
            },
            changed_at: BTreeMap::new(),
            changed_before: None,
        };
        connection.check_version()?;
        connection.send(Request::ClientName, 0, NAME)?;
        Ok(connection)
    }

    /// Closes this connection, and opens another that still knows when a device last changed.
    pub(crate) fn reopen(&mut self, connecting: Duration) -> Result<(), Error> {
        // It can be closed already. OpenRGB sees one client at a time either way.
        let _ = self.stream.shutdown(Shutdown::Both);
        let changed_before = self.last_change();
        *self = Self::open(self.port, connecting, self.timeout, self.stop.clone())?;
        self.changed_before = changed_before;
        Ok(())
    }

    /// Sets the limit for each reply from now on, and what ends the wait early.
    pub(crate) fn set_timeout(&mut self, timeout: Duration, stop: Option<Arc<AtomicBool>>) {
        self.timeout = timeout.max(Duration::from_millis(1));
        self.stop = stop;
    }

    /// When OpenRGB answered the last change to any device, or the client gave up on an answer. A
    /// rescan counts from when it was sent.
    pub(crate) fn last_change(&self) -> Option<Instant> {
        self.changed_at
            .values()
            .copied()
            .max()
            .max(self.changed_before)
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

    /// Starts the limits on time and size again. They're for one listing or one change, so a
    /// connection can stay open for days.
    pub(crate) fn renew(&mut self) {
        self.renewed = Instant::now();
        self.allowance = MAX_LISTING;
    }

    /// Asks for the IDs of the devices.
    pub(crate) fn device_ids(&mut self) -> Result<Vec<u32>, Error> {
        let list = self
            .ask(Request::DeviceList, 0, &[])?
            .0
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
        self.changed_before = self.last_change();
        self.changed_at.clear();
        Ok(ids)
    }

    /// Asks for one device's details, or returns `None` if the device is gone.
    pub(crate) fn device_details(&mut self, id: u32) -> Result<Option<Vec<u8>>, Error> {
        // The status is success even for a device that's gone.
        Ok(self.ask(Request::DeviceDetails, id, &[])?.0)
    }

    /// Whether the list of devices has changed since it was read, and since the last call.
    pub(crate) fn take_list_change(&mut self) -> bool {
        mem::take(&mut self.list.news)
    }

    /// Puts a device in the mode OpenRGB picks for a colour on each LED.
    pub(crate) fn choose_led_mode(&mut self, device: u32) -> Result<(), Error> {
        self.change(Request::ChooseLedMode, device, &[])
    }

    /// Sets each LED's colour, as red, green, and blue.
    pub(crate) fn set_colours(&mut self, device: u32, colours: &[[u8; 3]]) -> Result<(), Error> {
        let mut payload = vec![0; 4]; // The size, which counts itself.
        let count = u16::try_from(colours.len()).unwrap_or(u16::MAX);
        payload.extend(count.to_le_bytes());
        payload.extend(
            colours
                .iter()
                .flat_map(|&[red, green, blue]| [red, green, blue, 0]),
        );
        let size = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        if let Some(first) = payload.first_chunk_mut() {
            *first = size.to_le_bytes();
        }
        self.change(Request::SetColours, device, &payload)
    }

    /// Sends a change to a device, once [`CHANGE_GAP`] has passed since the last one to it. It
    /// sends nothing if the list has changed by then, because the ID can be another device's.
    ///
    /// The gap starts when OpenRGB answers a change. If it started when the change was sent, a slow
    /// OpenRGB could accept two closer together. The answer means OpenRGB has accepted the change,
    /// not that the device has it, and OpenRGB never says when it does. So a device that's still
    /// busy with a slow write can get the next change as soon as that write ends.
    fn change(&mut self, request: Request, device: u32, payload: &[u8]) -> Result<(), Error> {
        let last = self.changed_at.get(&device).copied();
        let gap = last
            .max(self.changed_before)
            .map_or(Duration::ZERO, |last| {
                CHANGE_GAP.saturating_sub(last.elapsed())
            });
        // Even without a gap, this reads whatever has already arrived.
        self.read_for(gap)?;
        if self.list.stale {
            return Err(Repr::ListChanged.into());
        }
        self.renew();
        let answer = self.ask(request, device, payload);
        self.changed_at.insert(device, Instant::now());
        match answer {
            Ok((_, 0)) => Ok(()),
            Ok((_, 4)) => Err(Repr::DeviceGone.into()),
            Ok((_, status)) => Err(Repr::Refused { status }.into()),
            // OpenRGB drops the changes that are waiting when its list changes.
            Err(error) if self.list.stale && error.kind() == ErrorKind::Timeout => {
                Err(Repr::ListChanged.into())
            }
            Err(error) => Err(error),
        }
    }

    /// Asks OpenRGB to detect its devices again, once [`CHANGE_GAP`] has passed since the last
    /// change to any of them, because detecting a device can write to it.
    ///
    /// This doesn't wait for the answer. OpenRGB answers once it has let go of every device, which
    /// can be slow, and that says nothing about what it finds. The IDs are no use from then on.
    ///
    /// It looks at `stop` after the gap, and sends nothing if that's set. `stop` doesn't end the
    /// gap early, because that could leave a message half-read.
    pub(crate) fn rescan(&mut self, stop: &AtomicBool) -> Result<(), Error> {
        let gap = self.last_change().map_or(Duration::ZERO, |last| {
            CHANGE_GAP.saturating_sub(last.elapsed())
        });
        self.read_for(gap)?;
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let sent = self.send(Request::Rescan, 0, &[]);
        self.changed_before = Some(Instant::now());
        self.list.stale = true;
        sent
    }

    /// Reads what OpenRGB sends for at least `time`, so it never has to wait for this client.
    pub(crate) fn read_for(&mut self, time: Duration) -> Result<(), Error> {
        let started = Instant::now();
        loop {
            let waiting = self.has_message()?;
            if waiting {
                self.renew();
                read_message(&mut self.replies())?;
            }
            // Read everything that's waiting, but not for ever if OpenRGB never pauses.
            let elapsed = started.elapsed();
            if (!waiting && elapsed >= time) || elapsed >= time.saturating_add(self.timeout) {
                return Ok(());
            }
            if !waiting {
                thread::sleep(time.saturating_sub(elapsed).min(LOOK_GAP));
            }
        }
    }

    /// Whether any part of a message has arrived. This doesn't wait for one, because a short time
    /// limit on a read could end part-way through it.
    fn has_message(&mut self) -> Result<bool, Error> {
        self.stream.set_nonblocking(true)?;
        let peeked = self.stream.peek(&mut [0]);
        self.stream.set_nonblocking(false)?;
        match peeked {
            Ok(0) => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
            Err(error) if is_timeout(&error) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Sends a request, and returns the payload of its reply, and the status OpenRGB gives.
    ///
    /// OpenRGB acknowledges each request after any reply to it. So an acknowledgement on its own
    /// means there's no reply to wait for.
    fn ask(
        &mut self,
        request: Request,
        device: u32,
        payload: &[u8],
    ) -> Result<(Option<Vec<u8>>, u32), Error> {
        self.send(request, device, payload)?;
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
                let status = fields.u32()?;
                fields.finish()?;
                if acknowledged == request as u32 {
                    return Ok((reply, status));
                }
            }
        }
    }

    fn send(&mut self, request: Request, device: u32, payload: &[u8]) -> Result<(), Error> {
        let size = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let header = [device, request as u32, size].map(u32::to_le_bytes);
        let message = [&MAGIC, header.as_flattened(), payload].concat();
        self.stream.set_write_timeout(Some(self.timeout))?;
        Ok(self.stream.write_all(&message)?)
    }

    /// Starts the time limit for one reply, which ends early if the one since [`Self::renew`] does.
    fn replies(&mut self) -> Replies<'_> {
        let listing = self.timeout.saturating_mul(MAX_WAITS);
        Replies {
            stream: &self.stream,
            stop: self.stop.as_deref(),
            started: Instant::now(),
            timeout: self
                .timeout
                .min(listing.saturating_sub(self.renewed.elapsed())),
            allowance: &mut self.allowance,
            list: &mut self.list,
        }
    }
}

/// Reads from a stream until a time limit, however slowly the bytes arrive.
struct Replies<'a> {
    stream: &'a TcpStream,
    stop: Option<&'a AtomicBool>,
    started: Instant,
    timeout: Duration,
    allowance: &'a mut u32,
    list: &'a mut List,
}

impl Read for Replies<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let left = self.timeout.saturating_sub(self.started.elapsed());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // Wait a little at a time only if something can end the wait. What has already
            // arrived is still read, even once `stop` is set.
            let wait = self.stop.map_or(left, |_| left.min(LOOK_GAP));
            self.stream.set_read_timeout(Some(wait))?;
            match self.stream.read(buffer) {
                Err(error) if is_timeout(&error) => {
                    if self.stop.is_some_and(|stop| stop.load(Ordering::SeqCst)) {
                        return Err(error);
                    }
                }
                read => return read,
            }
        }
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
    // The list includes any change before it.
    if kind == Request::DeviceList as u32 || kind == LIST_CHANGED {
        let changed = kind == LIST_CHANGED;
        *replies.list = List {
            stale: changed,
            news: changed,
        };
    }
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
    use super::{ErrorKind, MAX_LISTING, read_payload};

    #[test]
    fn a_claimed_huge_size_reserves_only_what_arrives() {
        let mut payload = Vec::new();
        let result = read_payload(&mut [1, 2, 3].as_slice(), MAX_LISTING, &mut payload);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Disconnected);
        assert_eq!(payload, [1, 2, 3]);
        assert!(payload.capacity() < 1024, "{}", payload.capacity());
    }
}
