//! `alien-light run --device`, which makes devices follow the load through OpenRGB.
//!
//! It changes only the devices named, and leaves them in the idle colour when it stops. Once it
//! has started, it carries on through a restart of OpenRGB, a changed list, and the PC sleeping.

use std::{
    io::{self, Write},
    iter, mem,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use alien_light::{Colour, Fade, IDLE, Load, UPDATE_GAP};
use alien_light_openrgb::{Client, Device, Error, ErrorKind};
use anyhow::{Context, Result, bail};

use crate::{
    devices::{NONE_FOUND, PATIENCE, explain},
    load::UPDATES_PER_READING,
    meter::Meter,
    untrusted::clean,
};

/// The shortest time between two tries at something that failed: connecting, setting the devices
/// up again, or changing a device that OpenRGB refused to change. Each write can wear a device, so
/// a fault that keeps repeating mustn't write any faster. The one exception is [`Run::leave_idle`],
/// which makes one last try sooner when the program stops.
const RETRY: Duration = Duration::from_secs(5);
/// How long OpenRGB's list has to stay the same before it's read. A rescan changes it many times.
pub(crate) const SETTLED: Duration = Duration::from_secs(1);
/// How long to wait to connect again, and for each reply until the list is read. It's shorter than
/// [`PATIENCE`] so that Ctrl+C still works soon. After a try that times out, the next ones use
/// [`PATIENCE`] for each reply until one works, so a slow OpenRGB still recovers. Ctrl+C ends
/// those early.
const QUICK: Duration = Duration::from_secs(1);
/// A pause takes about [`UPDATE_GAP`]. If the time of day moved by more than this, the PC was
/// probably asleep.
const ASLEEP: Duration = Duration::from_secs(2);
/// How long after waking to set the devices up a second time. A device can still be waking the
/// first time, and OpenRGB can load a profile of its own.
const AWAKE: Duration = Duration::from_secs(10);

/// Makes the named devices follow the load until someone stops the program, then prints how many
/// colour updates each one got.
pub(crate) fn run(port: u16, names: &[&String], mut out: impl Write) -> Result<io::Result<()>> {
    let mut client = Client::connect(port, PATIENCE).map_err(explain)?;
    let found = client.devices().map_err(explain)?;
    let chosen = choose(&found, names)?;
    let mut meter = Meter::start()?;
    let stop = stop_flag()?;

    let mut run = Run::new(client, &chosen, Terminal(Instant::now()), stop);
    let ended = run.until_stopped(iter::repeat_with(|| meter.read()));
    let printed = out
        .write_all(run.counts().as_bytes())
        .and_then(|()| out.flush());
    ended.map_err(explain)?;
    Ok(printed)
}

/// Returns a flag that's set when someone stops the program. It can be made only once.
pub(crate) fn stop_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    // On Linux, this also covers closing the terminal, and being asked to end. On Windows, it
    // covers Ctrl+C and Ctrl+Break. Closing the window there can end the program first.
    ctrlc::set_handler(move || stopping.store(true, Ordering::SeqCst))
        .context("Ctrl+C can't be handled, so nothing has changed. Start this again.")?;
    Ok(stop)
}

/// Why a named device can't follow the load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    Missing,
    NoLeds,
    NoMode,
    Refused,
}

/// Checks that a device can be used.
pub(crate) fn check(device: &Device) -> Result<&Device, Problem> {
    if device.led_count == 0 {
        Err(Problem::NoLeds)
    } else if device.takes_led_colours {
        Ok(device)
    } else {
        Err(Problem::NoMode)
    }
}

/// Finds every device with this name, in the order OpenRGB lists them.
pub(crate) fn find<'a>(found: &'a [Device], name: &str) -> Vec<&'a Device> {
    found.iter().filter(|each| each.name == name).collect()
}

/// Lists the names of the devices found, for the end of an error.
fn list_names(found: &[Device]) -> String {
    let names = found.iter().map(|device| clean(&device.name));
    format!(
        "OpenRGB has found:\n  {}",
        names.collect::<Vec<_>>().join("\n  ")
    )
}

/// What to say when no device has this name, where `so` says what that stopped, if anything.
pub(crate) fn no_such_device(found: &[Device], name: &str, so: &str) -> String {
    format!(
        "No device is named {}{so}. Use a name exactly as it's listed. {}",
        clean(name),
        list_names(found)
    )
}

/// Finds every device with each name, and checks that they can all be used.
fn choose(found: &[Device], names: &[&String]) -> Result<Vec<Device>> {
    if found.is_empty() {
        bail!(NONE_FOUND);
    }
    if names.is_empty() {
        bail!(
            "No device is named, so nothing has changed. Name each one to change with --device. {}",
            list_names(found)
        );
    }
    let mut chosen: Vec<Device> = Vec::new();
    for name in names {
        if chosen.iter().any(|other| other.name == **name) {
            continue;
        }
        let matching = find(found, name);
        if matching.is_empty() {
            bail!(no_such_device(found, name, ", so nothing has changed"));
        }
        let name = clean(name);
        let (which, it) = match matching.len() {
            1 => (name, "it"),
            count => (
                format!("One of the {count} devices named {name}"),
                "that name",
            ),
        };
        for device in matching {
            match check(device) {
                Ok(device) => chosen.push(device.clone()),
                Err(Problem::NoLeds) => bail!(
                    "{which} has no LEDs, so nothing has changed. Set how many it has in OpenRGB, \
                     or leave {it} out."
                ),
                Err(_) => bail!(
                    "{which} has no mode that Alien Light can set each LED's colour in, so nothing \
                     has changed. Leave {it} out."
                ),
            }
        }
    }
    Ok(chosen)
}

/// The time, and the terminal. The tests stand in for them.
trait Outside {
    /// The time since any fixed moment. It can stand still while the PC sleeps.
    fn now(&self) -> Duration;
    /// The time of day, which moves on while the PC sleeps.
    fn clock(&self) -> SystemTime;
    /// How long a normal try to recover waits for each reply.
    fn quick(&self) -> Duration {
        QUICK
    }
    /// Waits for [`UPDATE_GAP`], through the client if it's connected.
    fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error>;
    fn say(&mut self, news: &str);
}

/// The real time since the start, and standard error.
struct Terminal(Instant);

impl Outside for Terminal {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn clock(&self) -> SystemTime {
        SystemTime::now()
    }

    fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error> {
        let Some(client) = client else {
            thread::sleep(UPDATE_GAP);
            return Ok(());
        };
        client.wait(UPDATE_GAP)
    }

    /// The devices still follow the load if standard error is closed.
    fn say(&mut self, news: &str) {
        let _ = writeln!(io::stderr(), "{news}");
    }
}

/// A named device that follows the load.
#[derive(Default)]
struct Follower {
    name: String,
    /// What to call it in what's printed, which tells apart devices that share a name.
    label: String,
    /// The device in the latest list, or `None` if the list is out of date or it can't be used.
    device: Option<Device>,
    /// Whether it's in its per-LED mode, so it can take a colour.
    ready: bool,
    /// Whether it has the latest colour.
    current: bool,
    /// Whether it may have been put in its per-LED mode, and still has to be left blue.
    changed: bool,
    /// Why it's left out, once that's been said.
    problem: Option<Problem>,
    /// When it can be changed again, after OpenRGB refused a change.
    retry_at: Duration,
    /// How many colour updates OpenRGB has accepted for it.
    updates: u64,
}

/// Whether the devices can be changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Link {
    Ready,
    /// OpenRGB's list has to be read again first.
    Changed,
    /// OpenRGB has to be connected to first.
    Lost,
}

struct Run<O> {
    client: Client,
    /// Set when someone stops the program.
    stop: Arc<AtomicBool>,
    outside: O,
    followers: Vec<Follower>,
    colour: Colour,
    link: Link,
    /// The worst state of the link that's been said, until every device is set up again.
    said: Link,
    /// When the list last changed.
    changed_at: Duration,
    /// Whether a try to connect or to read the list timed out, and none has worked since.
    slow: bool,
    /// When it can next connect.
    connect_at: Duration,
    /// When it can next read a changed list, after it last sent a device's mode. A refused mode
    /// doesn't count, because [`Follower::retry_at`] already holds that device back.
    set_up_at: Duration,
    /// When to set them up a second time after waking.
    awake_at: Option<Duration>,
    /// When the last pause ended, and the time of day then.
    paused_at: (Duration, SystemTime),
}

impl<O: Outside> Run<O> {
    fn new(client: Client, devices: &[Device], outside: O, stop: Arc<AtomicBool>) -> Self {
        let followers = devices.iter().map(|device| Follower::new(&device.name));
        let mut run = Self {
            client,
            stop,
            followers: followers.collect(),
            colour: IDLE,
            link: Link::Ready,
            said: Link::Ready,
            changed_at: Duration::ZERO,
            slow: false,
            connect_at: Duration::ZERO,
            set_up_at: Duration::ZERO,
            awake_at: None,
            paused_at: (outside.now(), outside.clock()),
            outside,
        };
        run.match_up(devices);
        run
    }

    /// Gives each follower its device in OpenRGB's list, and adds one for each new device that has
    /// a follower's name.
    ///
    /// Devices that share a name are told apart only by their order in the list. A place there can
    /// mean a different device after a rescan, which is fine, because they all get the same colour.
    /// But what holds a device back, or says it still has to be left blue, could then be about any
    /// of them, so it counts for each one with the name. So the report of devices that couldn't be
    /// set to blue can name one that was never changed, but never leaves out one that was.
    fn match_up(&mut self, found: &[Device]) {
        let mut old = mem::take(&mut self.followers);
        while let Some(first) = old.first() {
            let name = first.name.clone();
            let mut group: Vec<_> = old.extract_if(.., |each| each.name == name).collect();
            let devices = find(found, &name);
            let count = group.len().max(devices.len());
            let retry_at = group.iter().map(|each| each.retry_at).max();
            let changed = group.iter().any(|each| each.changed);
            let current = group.iter().all(|each| each.current);
            group.resize_with(count, || Follower::new(&name));
            let mut devices = devices.into_iter();
            for (place, follower) in (1_usize..).zip(&mut group) {
                if count > 1 {
                    follower.label = format!("{} ({place} of {count})", clean(&name));
                }
                follower.retry_at = retry_at.unwrap_or_default();
                follower.changed = changed;
                follower.current = current;
                let device = devices.next().ok_or(Problem::Missing).and_then(check);
                follower.device = device.ok().cloned();
                if let Err(problem) = device {
                    follower.leave_out(problem, &mut self.outside);
                }
            }
            self.followers.append(&mut group);
        }
    }

    /// Follows `loads` until someone stops the program, then sends the idle colour to each device
    /// that can be reached. The only error is an OpenRGB that comes back too old.
    fn until_stopped(&mut self, loads: impl Iterator<Item = Load>) -> Result<(), Error> {
        self.follow(loads)?;
        self.leave_idle()
    }

    fn follow(&mut self, loads: impl Iterator<Item = Load>) -> Result<(), Error> {
        let mut fade = Fade::default();
        for load in loads {
            for _ in 0..UPDATES_PER_READING {
                if self.stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if let Some(colour) = fade.update(load, self.outside.now()) {
                    self.show(colour);
                }
                let updated = self.update();
                self.recover(updated)?;
                self.pause()?;
            }
        }
        Ok(())
    }

    /// Makes `colour` the one that each device should have.
    fn show(&mut self, colour: Colour) {
        self.colour = colour;
        for follower in &mut self.followers {
            follower.current = false;
        }
    }

    /// Does the next thing that's due: connects, reads the list, or changes the devices that don't
    /// have the latest colour.
    fn update(&mut self) -> Result<(), Error> {
        let now = self.outside.now();
        let quick = self.outside.quick();
        if self.slow {
            let stop = Arc::clone(&self.stop);
            self.client.set_timeout(PATIENCE, Some(stop));
        } else {
            self.client.set_timeout(quick, None);
        }
        match self.link {
            Link::Lost if now >= self.connect_at => {
                self.connect_at = now.saturating_add(RETRY);
                self.client.reconnect(quick)?;
                self.link = Link::Changed;
                self.changed_at = self.outside.now();
                return Ok(());
            }
            Link::Changed if now >= self.set_up_at.max(self.changed_at.saturating_add(SETTLED)) => {
                let found = self.client.devices()?;
                self.slow = false;
                self.match_up(&found);
                self.link = Link::Ready;
            }
            Link::Lost | Link::Changed => return Ok(()),
            Link::Ready => {}
        }
        self.client.set_timeout(PATIENCE, None);
        for follower in &mut self.followers {
            let set_up_at = &mut self.set_up_at;
            follower.update(&mut self.client, self.colour, set_up_at, &mut self.outside)?;
        }
        if mem::replace(&mut self.said, Link::Ready) == Link::Lost {
            self.outside.say("OpenRGB is back.");
        }
        Ok(())
    }

    /// Notes what a failure means for the link, and forgets the devices, whose IDs may be old.
    fn recover(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        let Err(error) = result else {
            return Ok(());
        };
        let news = match error.kind() {
            ErrorKind::TooOld => return Err(error),
            ErrorKind::ListChanged | ErrorKind::DeviceGone => {
                self.link = Link::Changed;
                self.changed_at = self.outside.now();
                "OpenRGB's list of devices changed, so Alien Light is reading it again.".to_owned()
            }
            kind => {
                // A change that timed out, while the link was ready, had all of `PATIENCE`.
                self.slow |= kind == ErrorKind::Timeout && self.link != Link::Ready;
                self.link = Link::Lost;
                format!(
                    "Alien Light lost OpenRGB: {error}. Check that OpenRGB is running and its \
                     server is on, and Alien Light connects by itself."
                )
            }
        };
        if self.link > self.said {
            self.said = self.link;
            self.outside.say(&news);
        }
        for follower in &mut self.followers {
            follower.reset();
            follower.device = None;
        }
        Ok(())
    }

    /// Waits for the next turn. If the PC slept, the devices are due to be set up again now, and
    /// again after [`AWAKE`].
    ///
    /// The time spent working since the last pause doesn't count as sleep, because a slow answer
    /// would set the devices up again each time. That time leaves out sleep on Linux and includes
    /// it on Windows, so only there can sleep that starts outside a pause go unnoticed.
    fn pause(&mut self) -> Result<(), Error> {
        let worked = self.outside.now().saturating_sub(self.paused_at.0);
        let client = (self.link != Link::Lost).then_some(&mut self.client);
        let paused = self.outside.pause(client);
        let (now, clock) = (self.outside.now(), self.outside.clock());
        let last = mem::replace(&mut self.paused_at, (now, clock)).1;
        let slept = clock
            .duration_since(last)
            .is_ok_and(|time| time > worked.saturating_add(ASLEEP));
        if slept {
            self.awake_at = Some(now.saturating_add(AWAKE));
        }
        if slept || self.awake_at.take_if(|at| *at <= now).is_some() {
            self.followers.iter_mut().for_each(Follower::reset);
        }
        self.recover(paused)
    }

    /// Sends the idle colour once to each device that was changed. If the list has just changed,
    /// it waits for that to settle, but it doesn't wait for OpenRGB to come back.
    fn leave_idle(&mut self) -> Result<(), Error> {
        self.show(IDLE);
        // `stop` is set, so it would end a long try at once. A quick one still gets its second.
        self.slow = false;
        self.set_up_at = Duration::ZERO;
        let start = self.outside.now();
        let end = start.saturating_add(SETTLED).saturating_add(UPDATE_GAP);
        while self.link != Link::Lost {
            for each in &mut self.followers {
                // One that has nothing to undo counts as blue already, so it's sent nothing.
                each.current = !each.changed;
                each.retry_at = Duration::ZERO;
            }
            let updated = self.update();
            for each in &mut self.followers {
                each.changed &= !each.current;
            }
            self.recover(updated)?;
            if self.link == Link::Ready || self.outside.now() >= end {
                break;
            }
            self.pause()?;
        }
        let left = self.followers.iter().filter(|each| each.changed);
        let left: Vec<_> = left.map(|each| each.label.as_str()).collect();
        if !left.is_empty() {
            let away = self.link == Link::Lost;
            let why = if away {
                "OpenRGB is away, so these"
            } else {
                "These"
            };
            let left = left.join(", ");
            let news = format!("{why} devices couldn't be set to blue: {left}.");
            self.outside.say(&news);
        }
        Ok(())
    }

    /// Says how many colour updates each device got.
    fn counts(&self) -> String {
        let line = |follower: &Follower| {
            let unit = if follower.updates == 1 {
                "update"
            } else {
                "updates"
            };
            let label = &follower.label;
            format!("{label}: {} colour {unit}\n", follower.updates)
        };
        self.followers.iter().map(line).collect()
    }
}

impl Follower {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            label: clean(name),
            ..Self::default()
        }
    }

    /// Forgets what the device was last sent, so it gets its mode and colour again.
    fn reset(&mut self) {
        self.ready = false;
        self.current = false;
    }

    /// Says why the device is left out, unless that's already been said.
    fn leave_out(&mut self, problem: Problem, outside: &mut impl Outside) {
        if self.problem.replace(problem) == Some(problem) {
            return;
        }
        let why = match problem {
            Problem::Missing => "OpenRGB no longer lists it",
            Problem::NoLeds => "it has no LEDs now",
            Problem::NoMode => "it has no mode now that takes a colour for each LED",
            Problem::Refused => "OpenRGB refused to change it",
        };
        let next = if problem == Problem::Refused {
            "tries again every 5 seconds"
        } else {
            "looks for it again when OpenRGB's list changes"
        };
        let label = &self.label;
        outside.say(&format!(
            "{label} is left out, because {why}. Alien Light {next}."
        ));
    }

    /// Gives the device its mode and the colour, if it can be changed and doesn't have them.
    fn update(
        &mut self,
        client: &mut Client,
        colour: Colour,
        set_up_at: &mut Duration,
        outside: &mut impl Outside,
    ) -> Result<(), Error> {
        let Some(device) = &self.device else {
            return Ok(());
        };
        if self.current || outside.now() < self.retry_at {
            return Ok(());
        }
        let mut sent = Ok(());
        if !self.ready {
            let before = client.last_change();
            sent = client.choose_led_mode(device);
            self.ready = sent.is_ok();
            // A mode that was sent and not answered may still have reached the device.
            let failed = sent.as_ref().err().map(Error::kind);
            if client.last_change() != before && failed != Some(ErrorKind::Refused) {
                *set_up_at = outside.now().saturating_add(RETRY);
                self.changed |= failed != Some(ErrorKind::DeviceGone);
            }
        }
        let sent =
            sent.and_then(|()| client.set_colour(device, [colour.red, colour.green, colour.blue]));
        match sent {
            Ok(()) => {
                self.current = true;
                self.updates = self.updates.saturating_add(1);
                if self.problem.take().is_some() {
                    let label = &self.label;
                    outside.say(&format!("{label} follows the load again."));
                }
            }
            Err(error) if error.kind() == ErrorKind::Refused => {
                self.retry_at = outside.now().saturating_add(RETRY);
                self.leave_out(Problem::Refused, outside);
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant, SystemTime},
    };

    use alien_light::{Load, UPDATE_GAP};
    use alien_light_openrgb::{Client, Error, ErrorKind};
    use alien_light_openrgb_fake::{Change, Device, FakeServer, Fault, message, sample_devices};

    use super::{Outside, PATIENCE, QUICK, Run, choose};

    const IDLE: Option<[u8; 3]> = Some([0x2a, 0x5c, 0xff]);
    const BUSY: Option<[u8; 3]> = Some([0xa0, 0x20, 0xff]);
    const FULL: Option<[u8; 3]> = Some([0xff, 0x1f, 0x3a]);

    /// Something that happens at a made-up millisecond.
    type Event = (u64, fn(&mut Stage));
    /// The made-up millisecond a change was sent at, its device's ID, and its colour, or `None`
    /// for the mode.
    type Sent = (u64, u32, Option<[u8; 3]>);

    /// Made-up time, in which a pause takes no real time.
    struct Stage {
        server: FakeServer,
        now: Duration,
        clock: SystemTime,
        quick: Duration,
        stop: Arc<AtomicBool>,
        events: Vec<Event>,
        sent: Vec<Sent>,
        said: Vec<String>,
    }

    impl Stage {
        fn milliseconds(&self) -> u64 {
            self.now.as_millis().try_into().unwrap()
        }

        /// Notes the changes sent since the last call, as sent now.
        fn note(&mut self) {
            let (now, known) = (self.milliseconds(), self.sent.len());
            let new = self.server.changes().into_iter().skip(known);
            self.sent
                .extend(new.map(|change| (now, change.device, change.colour())));
        }

        /// Makes the events that are due happen, and returns how long their news takes to arrive.
        fn play_events(&mut self) -> Duration {
            let now = self.milliseconds();
            let due: Vec<_> = self.events.extract_if(.., |(at, _)| *at <= now).collect();
            due.iter().for_each(|(_, event)| event(self));
            Duration::from_millis(if due.is_empty() { 0 } else { 20 })
        }
    }

    impl Outside for Stage {
        fn now(&self) -> Duration {
            self.now
        }

        fn clock(&self) -> SystemTime {
            self.clock
        }

        fn quick(&self) -> Duration {
            self.quick
        }

        fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error> {
            self.note();
            self.now = self.now.saturating_add(UPDATE_GAP);
            self.clock = self.clock.checked_add(UPDATE_GAP).unwrap();
            let arriving = self.play_events();
            client.map_or(Ok(()), |client| client.wait(arriving))
        }

        fn say(&mut self, news: &str) {
            self.said.push(news.to_owned());
        }
    }

    /// Devices like the sample hub, with these IDs and names.
    fn list(devices: &[(u32, &str)]) -> Vec<Device> {
        let device = |&(id, name): &(u32, &str)| Device {
            id,
            name: name.to_owned(),
            ..sample_devices().remove(0)
        };
        devices.iter().map(device).collect()
    }

    /// Plays each load for a second of made-up time to the devices One and Two, beside one that
    /// nobody named. Returns how it ended, what happened, and the counts.
    fn play(
        loads: &[f32],
        fault: Fault,
        events: &[Event],
    ) -> (Result<(), ErrorKind>, Stage, String) {
        let known = [(1, "One"), (2, "Two"), (3, "Other")];
        play_to(&known, ["One", "Two"], loads, fault, events)
    }

    /// Does what [`play`] does, to the devices named RAM in `known`.
    fn play_to_ram(
        known: &[(u32, &str)],
        loads: &[f32],
        fault: Fault,
        events: &[Event],
    ) -> (Stage, String) {
        // Naming them twice counts once.
        let (ended, stage, counts) = play_to(known, ["RAM", "RAM"], loads, fault, events);
        assert_eq!(ended, Ok(()));
        (stage, counts)
    }

    fn play_to(
        known: &[(u32, &str)],
        names: [&str; 2],
        loads: &[f32],
        fault: Fault,
        events: &[Event],
    ) -> (Result<(), ErrorKind>, Stage, String) {
        let server = FakeServer::start(list(known), fault);
        let mut client = Client::connect(server.port(), Duration::from_secs(10)).unwrap();
        let found = client.devices().unwrap();
        let names = names.map(str::to_owned);
        let chosen = choose(&found, &names.each_ref()).unwrap();
        let mut stage = Stage {
            server,
            now: Duration::ZERO,
            clock: SystemTime::now(),
            quick: QUICK,
            stop: Arc::default(),
            events: events.to_vec(),
            sent: Vec::new(),
            said: Vec::new(),
        };
        thread::sleep(stage.play_events());
        let stop = Arc::clone(&stage.stop);
        let mut run = Run::new(client, &chosen, stage, stop);
        let loads = loads.iter().map(|&cpu| Load {
            cpu,
            gpu: None,
            memory: 0.0,
        });
        let ended = run.until_stopped(loads);
        run.outside.note();
        let counts = run.counts();
        (ended.map_err(|error| error.kind()), run.outside, counts)
    }

    /// Each time in `sent` that a device got its mode, and then its colour in the same turn.
    #[track_caller]
    fn set_ups(sent: &[Sent]) -> Vec<Sent> {
        let pairs = sent.chunks(2).map(|pair| {
            assert_eq!((pair[0].0, pair[0].1), (pair[1].0, pair[1].1), "{sent:?}");
            assert_eq!(pair[0].2, None, "{sent:?}");
            pair[1]
        });
        pairs.collect()
    }

    #[test]
    fn a_steady_colour_sends_nothing_more() {
        // The first colour, then nothing for a minute, then idle at the end.
        let (ended, stage, counts) = play(&[50.0; 60], Fault::None, &[]);
        assert_eq!(ended, Ok(()));
        assert_eq!(set_ups(&stage.sent[..4]), [(0, 1, BUSY), (0, 2, BUSY)]);
        assert_eq!(stage.sent[4..], [(60_000, 1, IDLE), (60_000, 2, IDLE)]);
        assert_eq!(counts, "One: 2 colour updates\nTwo: 2 colour updates\n");
        assert!(stage.said.is_empty(), "{:?}", stage.said);
    }

    #[test]
    fn a_fade_reaches_the_device_and_keeps_to_the_limit() {
        let (_, stage, counts) = play(&[0.0, 27.5, 27.5, 27.5, 27.5], Fault::None, &[]);
        let mut changes = stage.server.changes();
        changes.retain(|change| change.device == 1);
        let colours: Vec<_> = changes.iter().filter_map(Change::colour).collect();
        let idle = [0x2a, 0x5c, 0xff];
        let fade = [[0x42, 0x50, 0xff], [0x59, 0x44, 0xff], [0x65, 0x3e, 0xff]];
        assert_eq!(colours, [&[idle][..], &fade, &[idle]].concat());
        assert_eq!(counts, "One: 5 colour updates\nTwo: 5 colour updates\n");
        for pair in changes.windows(2) {
            let gap = pair[1].at - pair[0].at;
            assert!(gap >= Duration::from_millis(200), "{gap:?}");
        }
    }

    #[test]
    fn a_restart_gives_the_devices_their_mode_and_the_current_colour() {
        // The load rises while OpenRGB is away. Afterwards, One's old ID is another device's.
        let loads = [[0.0; 3].as_slice(), &[95.0; 13]].concat();
        let (ended, stage, _) = play(
            &loads,
            Fault::None,
            &[
                // Closing OpenRGB empties its list first.
                (2_800, |stage| stage.server.set_devices(Vec::new())),
                (3_000, |stage| stage.server.go_away()),
                (9_000, |stage| {
                    let devices = list(&[(1, "Other"), (2, "One"), (3, "Two")]);
                    stage.server.come_back(devices);
                }),
            ],
        );
        assert_eq!(ended, Ok(()));
        assert_eq!(set_ups(&stage.sent[..4]), [(0, 1, IDLE), (0, 2, IDLE)]);
        // It connects at 3, 8, and 13 seconds, and waits a second for the list to settle.
        assert_eq!(stage.server.connections(), 4);
        let back = set_ups(&stage.sent[4..8]);
        assert_eq!(back, [(14_000, 2, FULL), (14_000, 3, FULL)]);
        assert_eq!(stage.sent[8..], [(16_000, 2, IDLE), (16_000, 3, IDLE)]);
        let [changed, lost, back] = stage.said.as_slice() else {
            panic!("{:?}", stage.said);
        };
        assert!(changed.starts_with("OpenRGB's list of devices changed"));
        assert!(lost.starts_with("Alien Light lost OpenRGB"), "{lost}");
        assert_eq!(back, "OpenRGB is back.");
    }

    #[test]
    fn an_openrgb_that_comes_back_too_old_ends_the_run() {
        let update = |stage: &mut Stage| {
            stage.server.go_away();
            stage.server.set_fault(Fault::Version(5));
            stage.server.come_back(Vec::new());
        };
        let (ended, stage, _) = play(&[50.0; 9], Fault::None, &[(2_000, update)]);
        assert_eq!(ended, Err(ErrorKind::TooOld));
        assert_eq!(stage.sent.len(), 4);
    }

    #[test]
    fn a_slow_openrgb_gets_more_time_after_a_try_that_times_out() {
        let started = Instant::now();
        let slow = |stage: &mut Stage| {
            stage.quick = Duration::from_millis(100);
            stage.server.set_fault(Fault::Slow(stage.quick * 3 / 2));
            stage.server.set_devices(list(&[(4, "One")]));
        };
        // One try has worked by now, so the next is quick again, and stopping doesn't wait long.
        let silent = |stage: &mut Stage| {
            stage.server.set_fault(Fault::Silent(0));
            stage.server.set_devices(list(&[(4, "One")]));
        };
        let events: [Event; 2] = [(2_000, slow), (8_000, silent)];
        let (_, stage, _) = play(&[50.0; 10], Fault::None, &events);
        // The try at 5 seconds times out. The next connects at once, and the list has to settle.
        assert_eq!(set_ups(&stage.sent[4..]), [(6_200, 4, BUSY)]);
        assert_eq!(stage.server.connections(), 2);
        assert!(started.elapsed() < PATIENCE, "{:?}", started.elapsed());
    }

    #[test]
    fn stopping_is_quick_while_a_slow_openrgb_is_given_more_time() {
        fn hang(stage: &mut Stage, kind: u32) {
            stage.quick = Duration::from_millis(100);
            stage.server.go_away();
            stage.server.set_fault(Fault::Silent(kind));
            stage.server.come_back(list(&[(1, "One"), (2, "Two")]));
        }
        let no_version = |stage: &mut Stage| hang(stage, 40);
        let no_list = |stage: &mut Stage| hang(stage, 0);
        // Sets the flag while the next try waits, which takes real time.
        let stop_soon = |stage: &mut Stage| {
            let stop = Arc::clone(&stage.stop);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                stop.store(true, Ordering::SeqCst);
            });
        };
        // A quick try times out first. The longer one then waits for the version at 7 seconds, or
        // for the list at 8, once that has settled.
        let cases: [([Event; 2], u64); 2] = [
            ([(2_000, no_version), (6_800, stop_soon)], 7_200),
            ([(2_000, no_list), (7_800, stop_soon)], 8_200),
        ];
        for (events, end) in cases {
            let started = Instant::now();
            let (ended, stage, _) = play(&[50.0; 20], Fault::None, &events);
            assert!(started.elapsed() < PATIENCE / 2, "{:?}", started.elapsed());
            assert_eq!((ended, stage.milliseconds()), (Ok(()), end));
            let last = "OpenRGB is away, so these devices couldn't be set to blue: One, Two.";
            assert_eq!(stage.said.last().unwrap(), last);
        }

        // Stopping while the list settles still leaves a device blue, if OpenRGB answers in time.
        let stop_now = |stage: &mut Stage| {
            stage.quick = QUICK;
            stage
                .server
                .set_fault(Fault::Slow(Duration::from_millis(100)));
            stage.server.set_devices(list(&[(4, "One")]));
            stage.stop.store(true, Ordering::SeqCst);
        };
        let events: [Event; 2] = [(2_000, no_list), (7_200, stop_now)];
        let (_, stage, _) = play(&[50.0; 20], Fault::None, &events);
        assert_eq!(set_ups(&stage.sent[4..]), [(8_200, 4, IDLE)]);
    }

    #[test]
    fn a_burst_of_list_changes_causes_one_set_of_changes() {
        // One has a new ID, its old one is another device's, and Two is missing for a while.
        let without_two: fn(&mut Stage) = |stage| {
            let devices = list(&[(1, "Other"), (4, "One")]);
            stage.server.set_devices(devices);
        };
        let with_two = |stage: &mut Stage| {
            let devices = list(&[(1, "Other"), (4, "One"), (5, "Two")]);
            stage.server.set_devices(devices);
        };
        let (_, stage, _) = play(
            &[50.0; 16],
            Fault::None,
            &[
                (6_000, without_two),
                (6_800, without_two),
                (7_600, without_two),
                (13_000, with_two),
            ],
        );
        let set_ups = set_ups(&stage.sent[..10]);
        assert_eq!(set_ups[2..3], [(8_600, 4, BUSY)]);
        assert_eq!(set_ups[3..], [(14_000, 4, BUSY), (14_000, 5, BUSY)]);
        assert_eq!(stage.sent[10..], [(16_000, 4, IDLE), (16_000, 5, IDLE)]);
        let changed = "OpenRGB's list of devices changed, so Alien Light is reading it again.";
        let missing = "Two is left out, because OpenRGB no longer lists it. Alien Light looks for \
                       it again when OpenRGB's list changes.";
        let back = "Two follows the load again.";
        assert_eq!(stage.said, [changed, missing, changed, back]);
    }

    #[test]
    fn a_list_that_changes_before_the_first_colour_is_read_again_first() {
        let change = |stage: &mut Stage| {
            // Two now shares its name, so both that have it are followed.
            let devices = list(&[(1, "Two"), (2, "Two"), (6, "One")]);
            stage.server.set_devices(devices);
        };
        let (_, stage, _) = play(&[50.0; 6], Fault::None, &[(0, change)]);
        assert!(stage.said[0].starts_with("OpenRGB's list of devices changed"));
        assert_eq!(stage.said.len(), 1, "{:?}", stage.said);
        // Nothing was sent before the news, so only the list's own second holds it back. That
        // starts at 200 ms, when the pause reports the news that the first change ran into.
        let first = [6, 1, 2].map(|id| (1_200, id, BUSY));
        assert_eq!(set_ups(&stage.sent[..6]), first);
        assert_eq!(stage.sent[6..], [6, 1, 2].map(|id| (6_000, id, IDLE)));
    }

    #[test]
    fn a_fault_that_keeps_repeating_is_told_once_and_tried_every_5_seconds() {
        let refused = |kind, status| Fault::Refused {
            device: 1,
            kind,
            status,
        };
        let changed = message(0, 100, &[]);
        for (fault, news, two_follows) in [
            (refused(1050, 5), "refused to change it", true),
            (refused(1100, 5), "refused to change it", true),
            (refused(1050, 4), "list of devices changed", false),
            // The list changes after One's mode is chosen, so nothing goes to Two.
            (Fault::Unasked(1100, changed), "devices changed", false),
            (Fault::Raw(1050, Vec::new()), "lost OpenRGB", false),
        ] {
            let (ended, stage, counts) = play(&[50.0; 12], fault.clone(), &[]);
            assert_eq!(ended, Ok(()));
            let sent = stage.sent.iter().filter(|sent| sent.0 < 12_000);
            let (one, two): (Vec<&Sent>, Vec<&Sent>) = sent.partition(|sent| sent.1 == 1);
            for is_mode in [true, false] {
                let same = one.iter().filter(|sent| sent.2.is_none() == is_mode);
                let times: Vec<_> = same.map(|sent| sent.0).collect();
                let apart = times.windows(2).all(|pair| pair[1] - pair[0] >= 5_000);
                assert!(apart, "{fault:?}: {times:?}");
            }
            assert!(one.last().unwrap().0 >= 10_000, "{fault:?}: {one:?}");
            assert_eq!(two.len(), if two_follows { 2 } else { 0 }, "{fault:?}");
            assert!(counts.starts_with("One: 0 colour updates\n"), "{counts}");
            let told = stage.said.iter().filter(|said| said.contains(news));
            assert_eq!(told.count(), 1, "{fault:?}: {:?}", stage.said);
        }
    }

    #[test]
    fn a_refused_device_does_not_hold_the_others_back() {
        let refused = Fault::Refused {
            device: 1,
            kind: 1100,
            status: 5,
        };
        let change = |stage: &mut Stage| {
            let devices = list(&[(1, "One"), (4, "Two")]);
            stage.server.set_devices(devices);
        };
        let (_, stage, _) = play(&[50.0; 12], refused, &[(8_000, change)]);
        let (one, two): (Vec<Sent>, Vec<Sent>) = stage.sent.iter().partition(|sent| sent.1 == 1);
        assert_eq!(one, [0, 5_000, 10_000].map(|at| (at, 1, None)));
        assert_eq!(set_ups(&two[2..4]), [(9_000, 4, BUSY)]);
    }

    #[test]
    fn only_a_device_that_may_have_changed_is_reported_as_not_blue() {
        let refused = |status| Fault::Refused {
            device: 1,
            kind: 1100,
            status,
        };
        let leave: Event = (0, |stage| stage.server.go_away());
        let left = "OpenRGB is away, so these devices couldn't be set to blue: One.";
        for (fault, events, expected) in [
            // One's mode is sent and never answered. Two's isn't sent.
            (Fault::Raw(1100, Vec::new()), &[][..], Some(left)),
            (Fault::None, &[leave], None),
            (refused(5), &[], None),
            (refused(4), &[], None),
        ] {
            let (_, stage, _) = play(&[50.0], fault.clone(), events);
            let mut said = stage.said.iter().map(String::as_str);
            let said = said.find(|said| said.contains("set to blue"));
            assert_eq!(said, expected, "{fault:?}");
        }
    }

    #[test]
    fn waking_sets_the_devices_up_at_once_and_10_seconds_later() {
        let (_, stage, _) = play(
            &[50.0; 30],
            Fault::None,
            &[
                // A clock that's put back isn't sleep.
                (3_000, |stage| stage.clock -= Duration::from_hours(1)),
                (6_000, |stage| stage.clock += Duration::from_hours(8)),
            ],
        );
        let set_ups = set_ups(&stage.sent[..12]);
        let one: Vec<_> = set_ups.iter().filter(|sent| sent.1 == 1).collect();
        assert_eq!(one, [&(0, 1, BUSY), &(6_000, 1, BUSY), &(16_000, 1, BUSY)]);
        assert_eq!(stage.sent[12..], [(30_000, 1, IDLE), (30_000, 2, IDLE)]);
    }

    #[test]
    fn stopping_reads_a_changed_list_but_does_not_wait_for_openrgb() {
        let move_one = |stage: &mut Stage| {
            let devices = list(&[(1, "Other"), (2, "Two"), (7, "One")]);
            stage.server.set_devices(devices);
        };
        let (_, stage, counts) = play(&[50.0; 2], Fault::None, &[(2_000, move_one)]);
        assert_eq!(
            set_ups(&stage.sent[4..]),
            [(3_000, 7, IDLE), (3_000, 2, IDLE)]
        );
        assert_eq!(counts, "One: 2 colour updates\nTwo: 2 colour updates\n");

        let leave = |stage: &mut Stage| stage.server.go_away();
        let (ended, stage, counts) = play(&[50.0; 4], Fault::None, &[(2_000, leave)]);
        assert_eq!(ended, Ok(()));
        assert_eq!((stage.now.as_secs(), stage.sent.len()), (4, 4));
        let last = "OpenRGB is away, so these devices couldn't be set to blue: One, Two.";
        assert_eq!(stage.said.last().unwrap(), last);
        assert_eq!(counts, "One: 1 colour update\nTwo: 1 colour update\n");
    }

    const PAIR: [(u32, &str); 3] = [(1, "RAM"), (2, "RAM"), (3, "Other")];

    /// Refuses this message for device 1.
    fn refuse(kind: u32) -> Fault {
        Fault::Refused {
            device: 1,
            kind,
            status: 5,
        }
    }

    #[test]
    fn devices_that_share_a_name_all_follow_the_load() {
        let (stage, counts) = play_to_ram(&PAIR, &[50.0; 3], Fault::None, &[]);
        assert_eq!(set_ups(&stage.sent[..4]), [(0, 1, BUSY), (0, 2, BUSY)]);
        assert_eq!(stage.sent[4..], [(3_000, 1, IDLE), (3_000, 2, IDLE)]);
        let expected = "RAM (1 of 2): 2 colour updates\nRAM (2 of 2): 2 colour updates\n";
        assert_eq!(counts, expected);
        assert!(stage.said.is_empty(), "{:?}", stage.said);

        let leave: Event = (2_000, |stage| stage.server.go_away());
        let (stage, _) = play_to_ram(&PAIR, &[50.0; 3], Fault::None, &[leave]);
        let left = "OpenRGB is away, so these devices couldn't be set to blue: RAM (1 of 2), \
                    RAM (2 of 2).";
        assert_eq!(stage.said.last().unwrap(), left);
    }

    #[test]
    fn a_shared_name_is_looked_for_again_after_each_list_change() {
        let one: fn(&mut Stage) = |stage| stage.server.set_devices(list(&[(2, "RAM")]));
        let three = |stage: &mut Stage| {
            let devices = list(&[(5, "RAM"), (4, "RAM"), (3, "Other"), (6, "RAM")]);
            stage.server.set_devices(devices);
        };
        let events: [Event; 3] = [(6_000, one), (13_000, one), (20_000, three)];
        let (stage, counts) = play_to_ram(&PAIR, &[50.0; 23], Fault::None, &events);
        let set_ups = set_ups(&stage.sent[4..14]);
        assert_eq!(set_ups[..2], [(7_000, 2, BUSY), (14_000, 2, BUSY)]);
        assert_eq!(set_ups[2..], [5, 4, 6].map(|id| (21_000, id, BUSY)));
        assert_eq!(stage.sent[14..], [5, 4, 6].map(|id| (23_000, id, IDLE)));
        let changed = "OpenRGB's list of devices changed, so Alien Light is reading it again.";
        let missing = "RAM (2 of 2) is left out, because OpenRGB no longer lists it. Alien Light \
                       looks for it again when OpenRGB's list changes.";
        let back = "RAM (2 of 3) follows the load again.";
        assert_eq!(stage.said, [changed, missing, changed, changed, back]);
        let expected = "RAM (1 of 3): 5 colour updates\nRAM (2 of 3): 3 colour updates\n\
                        RAM (3 of 3): 2 colour updates\n";
        assert_eq!(counts, expected);
    }

    #[test]
    fn a_refusal_holds_back_only_the_device_it_is_for() {
        let sent_to = |stage: &Stage, id| {
            let sent = stage.sent.iter().filter(|sent| sent.1 == id);
            sent.copied().collect::<Vec<_>>()
        };
        let loads = [[0.0].as_slice(), &[95.0; 11]].concat();
        let (normal, _) = play_to_ram(&PAIR, &loads, Fault::None, &[]);
        let (stage, counts) = play_to_ram(&PAIR, &loads, refuse(1050), &[]);
        assert!(sent_to(&normal, 2).len() > 3, "{:?}", normal.sent);
        assert_eq!(sent_to(&stage, 2), sent_to(&normal, 2));
        assert!(counts.starts_with("RAM (1 of 2): 0 colour updates\nRAM (2 of 2): "));
        let left_out = "RAM (1 of 2) is left out, because OpenRGB refused to change it.";
        assert!(stage.said[0].starts_with(left_out), "{:?}", stage.said);

        // Its place in the list changes, and it still isn't tried any sooner.
        let swap: Event = (6_000, |stage| {
            stage.server.set_devices(list(&[(2, "RAM"), (1, "RAM")]));
        });
        let (stage, _) = play_to_ram(&PAIR, &[50.0; 12], refuse(1100), &[swap]);
        let mut tries = sent_to(&stage, 1);
        // The last try, as the program stops, can come sooner.
        tries.retain(|sent| sent.0 < 12_000);
        assert_eq!(tries, [0, 5_000, 10_000].map(|at| (at, 1, None)));
    }

    #[test]
    fn stopping_leaves_a_device_blue_when_its_place_in_the_list_changes() {
        let push_down: Event = (2_000, |stage| {
            stage.server.set_devices(list(&[(4, "RAM"), (1, "RAM")]));
        });
        let known = [(1, "RAM")];
        let (stage, _) = play_to_ram(&known, &[50.0; 2], Fault::None, &[push_down]);
        let blue = [(3_000, 4, IDLE), (3_000, 1, IDLE)];
        assert_eq!(set_ups(&stage.sent[2..]), blue);

        // Only 2 was changed, and it's now where 1 was.
        let swap: Event = (2_000, |stage| {
            stage.server.set_devices(list(&[(2, "RAM"), (1, "RAM")]));
        });
        let (stage, _) = play_to_ram(&PAIR, &[50.0; 2], refuse(1100), &[swap]);
        assert!(stage.sent.contains(&(3_000, 2, IDLE)), "{:?}", stage.sent);

        // The one that was changed is now second, and can't be changed back.
        let push_down: Event = (2_000, |stage| {
            stage.server.set_fault(refuse(1100));
            stage.server.set_devices(list(&[(4, "RAM"), (1, "RAM")]));
        });
        let (stage, _) = play_to_ram(&known, &[50.0; 2], Fault::None, &[push_down]);
        let left = "These devices couldn't be set to blue: RAM (2 of 2).";
        assert_eq!(stage.said.last().unwrap(), left);
    }
}
