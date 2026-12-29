//! A fake OpenRGB server, which keeps tests away from real lights.
//!
//! It listens on this computer, at a free port the system picks. It answers the six messages
//! Alien Light sends as OpenRGB 1.1 does, and fails the test if it gets any other. It records the
//! two that change a device, and checks what's in them.

mod device;

use std::{
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    panic,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub use device::{Device, Zone, describe, sample_devices};

const PROTOCOL_VERSION: u32 = 6;

/// How long a client can say nothing before its test fails.
const PATIENCE: Duration = Duration::from_secs(20);

/// What the fake server does wrong, by the number of the message it does it for.
#[derive(Clone, Debug)]
pub enum Fault {
    /// It behaves as OpenRGB 1.1 does.
    None,
    /// It speaks this version of the protocol, and so doesn't acknowledge messages before 6.
    Version(u32),
    /// The device with this ID is in the list, and gone when its details are asked for.
    Vanished(u32),
    /// It never answers this message, or any after it.
    Silent(u32),
    /// It waits this long before each answer.
    Slow(Duration),
    /// It answers this message with these bytes, then closes its side of the connection.
    Raw(u32, Vec<u8>),
    /// It sends these bytes, which nobody asked for, after each answer to this message.
    Unasked(u32, Vec<u8>),
    /// The list changes before it deals with this message, so it says that and nothing else.
    Dropped(u32),
    /// It acknowledges message `kind` for this device with a status that isn't success.
    Refused { device: u32, kind: u32, status: u32 },
}

/// A message that changes a device, which the fake server got.
#[derive(Clone, Copy, Debug)]
pub struct Change {
    /// The device's ID.
    pub device: u32,
    /// The red, green, and blue every LED got, or `None` for a choice of the per-LED mode.
    pub colour: Option<[u8; 3]>,
    /// How many LEDs it gave a colour.
    pub leds: usize,
    /// When it arrived.
    pub at: Instant,
}

/// A running fake server, which stops when it's dropped.
///
/// Close the client's connection before then, because dropping this waits for the client.
#[derive(Debug)]
pub struct FakeServer {
    port: u16,
    /// Keeps the port open until the thread has ended, even if it panicked. On Windows, a refused
    /// connection takes about two seconds.
    _listener: Arc<TcpListener>,
    stopping: Arc<AtomicBool>,
    changes: Arc<Mutex<Vec<Change>>>,
    thread: Option<JoinHandle<()>>,
}

impl FakeServer {
    /// Starts a server that lists `devices`.
    ///
    /// # Panics
    ///
    /// Panics if the system has no free port. Dropping the server panics if a client sent it a
    /// message it doesn't allow.
    #[must_use]
    pub fn start(devices: Vec<Device>, fault: Fault) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port should be free");
        let listener = Arc::new(listener);
        let port = listener
            .local_addr()
            .expect("the port should be known")
            .port();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let accepting = Arc::clone(&listener);
        let changes = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&changes);
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let (stream, _) = accepting.accept().expect("the client should connect");
                serve(stream, &devices, &fault, &record);
            }
        });
        Self {
            port,
            _listener: listener,
            stopping,
            changes,
            thread: Some(thread),
        }
    }

    /// Returns the port it listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns each message that changes a device, in the order they arrived.
    #[must_use]
    pub fn changes(&self) -> Vec<Change> {
        let changes = self.changes.lock();
        changes.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        // Wakes the thread if it's waiting for a client. If the thread has already ended,
        // `_listener` still holds the port open, so this isn't refused.
        drop(TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)));
        if let Some(thread) = self.thread.take()
            && let Err(reason) = thread.join()
            && !thread::panicking()
        {
            panic::resume_unwind(reason);
        }
    }
}

/// Answers one client until it closes its connection.
fn serve(mut stream: TcpStream, devices: &[Device], fault: &Fault, changes: &Mutex<Vec<Change>>) {
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("the time limit should be valid");
    let version = match fault {
        Fault::Version(version) => *version,
        _ => PROTOCOL_VERSION,
    };
    let mut answering = true;
    while let Some((device, kind, payload)) = receive(&mut stream) {
        let mut answer = answer(device, kind, &payload, version, devices, fault, changes);
        if !answering {
            continue;
        }
        match fault {
            Fault::Silent(silent) if *silent == kind => {
                answering = false;
                continue;
            }
            Fault::Slow(wait) => thread::sleep(*wait),
            Fault::Raw(raw, bytes) if *raw == kind => {
                answering = false;
                answer.clone_from(bytes);
            }
            Fault::Dropped(dropped) if *dropped == kind => answer = message(0, 100, &[]),
            Fault::Unasked(after, bytes) if *after == kind => answer.extend(bytes),
            _ => {}
        }
        // The client can close at any time, so a failure to send isn't a fault.
        let _ = stream.write_all(&answer);
        if !answering {
            let _ = stream.shutdown(Shutdown::Write);
        }
    }
}

/// Reads one message as its device ID, number, and payload, or `None` once the client has closed.
fn receive(stream: &mut TcpStream) -> Option<(u32, u32, Vec<u8>)> {
    let mut header = [0; 16];
    if let Err(error) = stream.read_exact(&mut header) {
        let closed = matches!(
            error.kind(),
            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
        );
        assert!(closed, "the client left its connection open: {error}");
        return None;
    }
    assert_eq!(&header[..4], b"ORGB", "a message should start with ORGB");
    let word = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|byte| header[at + byte]));
    let (device, kind, size) = (word(4), word(8), word(12));
    // The longest is a size, a count, and a colour for each LED, and the count has 16 bits.
    let longest = 4 + 2 + 4 * u32::from(u16::MAX);
    assert!(
        size <= longest,
        "Alien Light's messages have at most {longest} bytes, but this one has {size}"
    );
    let mut payload = vec![0; size as usize];
    stream
        .read_exact(&mut payload)
        .expect("the client should send the whole message");
    Some((device, kind, payload))
}

/// Checks one message, and returns what OpenRGB sends back.
fn answer(
    device: u32,
    kind: u32,
    payload: &[u8],
    version: u32,
    devices: &[Device],
    fault: &Fault,
    changes: &Mutex<Vec<Change>>,
) -> Vec<u8> {
    let mut answer = match kind {
        40 => {
            assert_eq!(
                payload,
                PROTOCOL_VERSION.to_le_bytes(),
                "it should ask for version 6"
            );
            let mut answer = message(0, 40, &version.to_le_bytes());
            if version >= 6 {
                answer.extend(message(0, 51, b"Fake\0"));
            }
            answer
        }
        50 => {
            assert_eq!(
                payload, b"Alien Light\0",
                "the client gave a client name other than Alien Light"
            );
            Vec::new()
        }
        0 => {
            assert!(payload.is_empty(), "the request for the list has no data");
            let count = u32::try_from(devices.len()).expect("a test has few devices");
            let ids = devices.iter().map(|device| device.id);
            let list: Vec<u8> = [count]
                .into_iter()
                .chain(ids)
                .flat_map(u32::to_le_bytes)
                .collect();
            // OpenRGB says the list changed whenever it does, even just before a reply.
            [message(0, 100, &[]), message(0, 0, &list)].concat()
        }
        1 => {
            assert!(payload.is_empty(), "the request for a device has no data");
            let gone = matches!(fault, Fault::Vanished(id) if *id == device);
            devices
                .iter()
                .find(|known| known.id == device && !gone)
                .map(|known| message(device, 1, &describe(known)))
                .unwrap_or_default()
        }
        1050 | 1100 => change(device, kind, payload, devices, changes),
        _ => panic!("the fake server got message {kind}, which isn't one of the six it allows"),
    };
    if version >= 6 {
        // OpenRGB 1.1 reports success even when it's asked for the details of a device that's gone.
        let status = match fault {
            Fault::Refused {
                device: refused,
                kind: at,
                status,
            } if (*refused, *at) == (device, kind) => *status,
            _ => 0,
        };
        let acknowledged = [kind.to_le_bytes(), status.to_le_bytes()].concat();
        answer.extend(message(device, 10, &acknowledged));
    }
    answer
}

/// Checks and records a message that changes a device, and returns what OpenRGB tells every client
/// about the change.
fn change(
    device: u32,
    kind: u32,
    payload: &[u8],
    devices: &[Device],
    changes: &Mutex<Vec<Change>>,
) -> Vec<u8> {
    let at = Instant::now();
    let mut changes = changes.lock().expect("no test should have failed yet");
    let known = devices.iter().find(|known| known.id == device);
    let known = known.expect("a change should be for a device in the list");
    let (colour, news) = if kind == 1100 {
        assert!(payload.is_empty(), "the choice of a mode has no data");
        (None, describe(known))
    } else {
        let mut modes = changes.iter().filter(|change| change.colour.is_none());
        assert!(
            modes.any(|change| change.device == device),
            "the per-LED mode should be chosen before a colour is sent"
        );
        (Some(one_colour(payload, known.leds)), payload.to_vec())
    };
    let leds = payload.len().saturating_sub(6) / 4;
    changes.push(Change {
        device,
        colour,
        leds,
        at,
    });
    message(device, 1150, &news)
}

/// Checks a payload that sets every LED to the same colour, and returns that colour.
fn one_colour(payload: &[u8], leds: u16) -> [u8; 3] {
    let size = u32::try_from(payload.len()).expect("the payload should be small");
    assert!(
        size >= 10,
        "the colours should have a size, a count, and one colour"
    );
    let (head, colours) = payload.split_at(6);
    assert_eq!(
        head[..4],
        size.to_le_bytes(),
        "the size should be the payload's"
    );
    assert_eq!(
        head[4..],
        leds.to_le_bytes(),
        "each LED should get a colour"
    );
    assert_eq!(
        colours.len(),
        usize::from(leds) * 4,
        "each colour has 4 bytes"
    );
    let first = &colours[..4];
    assert!(
        colours.chunks(4).all(|colour| colour == first),
        "every LED should get the same colour"
    );
    assert_eq!(first[3], 0, "a colour should end with a zero byte");
    [first[0], first[1], first[2]]
}

/// Builds a message from its device ID, number, and payload.
///
/// # Panics
///
/// Panics if the payload is 4 GiB or more.
#[must_use]
pub fn message(device: u32, kind: u32, payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len()).expect("a test's payload should be small");
    let header = [device, kind, size].map(u32::to_le_bytes).concat();
    [b"ORGB", header.as_slice(), payload].concat()
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, TcpStream},
        sync::atomic::Ordering,
        thread,
    };

    use super::{FakeServer, Fault};

    #[test]
    fn the_port_stays_open_after_the_thread_ends() {
        let server = FakeServer::start(Vec::new(), Fault::None);
        let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, server.port()));
        server.stopping.store(true, Ordering::SeqCst);
        // The thread has either seen `stopping` already, or serves this client and then sees it.
        drop(connect());
        while !server.thread.as_ref().unwrap().is_finished() {
            thread::yield_now();
        }
        connect().expect("the connection should not be refused");
    }
}
