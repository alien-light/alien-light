//! A fake OpenRGB server, which keeps tests away from real lights.
//!
//! It listens on this computer, at a free port the system picks. It answers the seven
//! messages Alien Light sends as OpenRGB 1.1 does, and fails the test if it gets any other. It
//! records the two that change a device, and checks what's in them. It records each rescan too.

mod device;

use std::{
    collections::BTreeSet,
    io::{ErrorKind, Read, Write},
    mem::DropGuard,
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    panic,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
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
    /// It does nothing about this message, and never says so, but answers the ones after it.
    Ignored(u32),
    /// It acknowledges message `kind` for this device with a status that isn't success.
    Refused { device: u32, kind: u32, status: u32 },
}

/// A message that changes a device, which the fake server got.
#[derive(Clone, Debug)]
pub struct Change {
    /// The device's ID.
    pub device: u32,
    /// The red, green, and blue each LED got, or `None` for a choice of the per-LED mode.
    pub colours: Option<Vec<[u8; 3]>>,
    /// When it arrived.
    pub at: Instant,
}

impl Change {
    /// Returns the one colour every LED got, or `None` for a choice of the per-LED mode.
    ///
    /// # Panics
    ///
    /// Panics if the LEDs didn't all get the same colour.
    #[must_use]
    pub fn colour(&self) -> Option<[u8; 3]> {
        let colours = self.colours.as_ref()?;
        assert!(
            colours.iter().all(|colour| *colour == colours[0]),
            "every LED should get the same colour"
        );
        colours.first().copied()
    }
}

/// What the fake server lists and does, which a test can change while it runs.
#[derive(Debug)]
struct State {
    devices: Vec<Device>,
    fault: Fault,
    /// Whether it closes each connection at once, as if OpenRGB weren't there.
    away: bool,
    /// How many times a client has connected.
    connections: usize,
    /// The far end of the client's connection, so a test can send on it or close it.
    client: Option<TcpStream>,
    /// The devices whose per-LED mode was chosen since OpenRGB last started.
    chosen: BTreeSet<u32>,
    changes: Vec<Change>,
    /// When each request to detect the devices again arrived.
    rescans: Vec<Instant>,
}

/// Holds the state, even after a failed check, whose panic the server passes on when it's dropped.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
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
    state: Arc<Mutex<State>>,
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
        Self::start_at(0, devices, fault)
    }

    /// Does what [`FakeServer::start`] does at this port, for a client that's already looking
    /// there. The system picks one for 0.
    ///
    /// # Panics
    ///
    /// Panics if the port isn't free, and for the same reasons as [`FakeServer::start`].
    #[must_use]
    pub fn start_at(port: u16, devices: Vec<Device>, fault: Fault) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        let listener = listener.expect("the port should be free");
        let listener = Arc::new(listener);
        let port = listener
            .local_addr()
            .expect("the port should be known")
            .port();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let accepting = Arc::clone(&listener);
        let state = Arc::new(Mutex::new(State {
            devices,
            fault,
            away: false,
            connections: 0,
            client: None,
            chosen: BTreeSet::new(),
            changes: Vec::new(),
            rescans: Vec::new(),
        }));
        let shared = Arc::clone(&state);
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let (stream, _) = accepting.accept().expect("the client should connect");
                serve(stream, &shared);
            }
        });
        Self {
            port,
            _listener: listener,
            stopping,
            state,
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
        lock(&self.state).changes.clone()
    }

    /// Returns when each request to detect the devices again arrived, even if it was refused. By
    /// then, the answer has been sent.
    #[must_use]
    pub fn rescans(&self) -> Vec<Instant> {
        lock(&self.state).rescans.clone()
    }

    /// Returns how many times a client has connected, even if it was turned away.
    #[must_use]
    pub fn connections(&self) -> usize {
        lock(&self.state).connections
    }

    /// Does this wrong from now on.
    pub fn set_fault(&self, fault: Fault) {
        lock(&self.state).fault = fault;
    }

    /// Changes the list, and tells the client that it changed.
    pub fn set_devices(&self, devices: Vec<Device>) {
        let mut state = lock(&self.state);
        state.devices = devices;
        tell(&mut state, &message(0, 100, &[]));
    }

    /// Stops as OpenRGB does when someone closes it: it says the list changed, then closes the
    /// connection. Until [`FakeServer::come_back`], it closes each new one at once.
    pub fn go_away(&self) {
        self.set_devices(Vec::new());
        let mut state = lock(&self.state);
        state.away = true;
        if let Some(client) = state.client.take() {
            let _ = client.shutdown(Shutdown::Both);
        }
    }

    /// Starts again with these devices, none of which is in its per-LED mode.
    pub fn come_back(&self, devices: Vec<Device>) {
        let mut state = lock(&self.state);
        state.devices = devices;
        state.chosen.clear();
        state.away = false;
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

/// Sends bytes to the client, if there is one. It can close at any time, so a failure to send
/// isn't a fault.
fn tell(state: &mut State, bytes: &[u8]) {
    if let Some(client) = &mut state.client {
        let _ = client.write_all(bytes);
    }
}

/// Answers one client until it closes its connection.
fn serve(mut stream: TcpStream, shared: &Mutex<State>) {
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("the time limit should be valid");
    // Otherwise, news that nobody asked for can wait for the client to acknowledge an answer.
    stream
        .set_nodelay(true)
        .expect("the delay should be optional");
    {
        let mut state = lock(shared);
        state.connections += 1;
        if state.away {
            return;
        }
        state.client = stream.try_clone().ok();
    }
    // Closes this copy too, even if a check fails. Otherwise the client would wait for ever.
    let _close = DropGuard::new(shared, |shared| lock(shared).client = None);
    let mut answering = true;
    while let Some((device, kind, payload)) = receive(&mut stream) {
        let mut state = lock(shared);
        let mut answer = answer(device, kind, &payload, &mut state);
        if !answering {
            continue;
        }
        match state.fault.clone() {
            Fault::Silent(silent) if silent == kind => {
                answering = false;
                continue;
            }
            Fault::Ignored(ignored) if ignored == kind => continue,
            Fault::Slow(wait) => thread::sleep(wait),
            Fault::Raw(raw, bytes) if raw == kind => {
                answering = false;
                answer = bytes;
            }
            Fault::Dropped(dropped) if dropped == kind => answer = message(0, 100, &[]),
            Fault::Unasked(after, bytes) if after == kind => answer.extend(bytes),
            _ => {}
        }
        tell(&mut state, &answer);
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
fn answer(device: u32, kind: u32, payload: &[u8], state: &mut State) -> Vec<u8> {
    let version = match state.fault {
        Fault::Version(version) => version,
        _ => PROTOCOL_VERSION,
    };
    let mut found = 0;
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
            let count = u32::try_from(state.devices.len()).expect("a test has few devices");
            let ids = state.devices.iter().map(|device| device.id);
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
            let gone = matches!(state.fault, Fault::Vanished(id) if id == device);
            state
                .devices
                .iter()
                .find(|known| known.id == device && !gone)
                .map(|known| message(device, 1, &describe(known)))
                .unwrap_or_default()
        }
        140 => {
            assert!(payload.is_empty(), "the request for a rescan has no data");
            state.rescans.push(Instant::now());
            match state.fault {
                Fault::Refused { kind: 140, .. } | Fault::Ignored(140) => Vec::new(),
                _ => {
                    found = detect(&mut state.devices);
                    message(0, 100, &[])
                }
            }
        }
        1050 | 1100 => change(device, kind, payload, state),
        _ => panic!("the fake server got message {kind}, which isn't one of the seven it allows"),
    };
    if version >= 6 {
        // OpenRGB 1.1 reports success even when it's asked for the details of a device that's gone.
        let status = match state.fault {
            Fault::Refused {
                device: refused,
                kind: at,
                status,
            } if (refused, at) == (device, kind) => status,
            _ => 0,
        };
        let acknowledged = [kind.to_le_bytes(), status.to_le_bytes()].concat();
        answer.extend(message(device, 10, &acknowledged));
    }
    // OpenRGB empties its list before it answers a rescan, then says so for each device it finds.
    answer.extend(message(0, 100, &[]).repeat(found));
    answer
}

/// Finds every device again, and returns how many there are. Each gets an ID that no device has
/// had, as OpenRGB gives them, so it isn't in its per-LED mode.
fn detect(devices: &mut [Device]) -> usize {
    let last = devices.iter().map(|device| device.id).max();
    for (id, device) in (last.unwrap_or_default() + 1..).zip(devices.iter_mut()) {
        device.id = id;
    }
    devices.len()
}

/// Checks and records a message that changes a device, and returns what OpenRGB tells every client
/// about the change.
fn change(device: u32, kind: u32, payload: &[u8], state: &mut State) -> Vec<u8> {
    let at = Instant::now();
    let known = state.devices.iter().find(|known| known.id == device);
    let known = known.expect("a change should be for a device in the list");
    let (colours, news) = if kind == 1100 {
        assert!(payload.is_empty(), "the choice of a mode has no data");
        state.chosen.insert(device);
        (None, describe(known))
    } else {
        assert!(
            state.chosen.contains(&device),
            "the per-LED mode should be chosen before a colour is sent"
        );
        (Some(led_colours(payload, known.leds)), payload.to_vec())
    };
    state.changes.push(Change {
        device,
        colours,
        at,
    });
    message(device, 1150, &news)
}

/// Checks a payload that sets each LED's colour, and returns the colours in order.
fn led_colours(payload: &[u8], leds: u16) -> Vec<[u8; 3]> {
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
    let each = colours.chunks(4).map(|colour| {
        assert_eq!(colour[3], 0, "a colour should end with a zero byte");
        [colour[0], colour[1], colour[2]]
    });
    each.collect()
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
