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
pub(crate) const QUICK: Duration = Duration::from_secs(1);
/// How long after a device accepts a colour to send it once more, if no newer one was sent.
///
/// OpenRGB answers before it writes to the device, so a write that fails goes unseen. While the
/// colour changes, the next one puts that right, but the last one has nothing after it. A second is
/// longer than the gaps in a fade, so only a settled colour is repeated, and soon enough that a
/// wrong one doesn't show for long.
const REPEAT_AFTER: Duration = Duration::from_secs(1);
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
    /// When to send the latest colour once more, or `None` if that's been tried or isn't due.
    repeat_at: Option<Duration>,
    /// Whether a repeat of the latest colour was sent and failed. That colour then gets no more
    /// repeats, however often the device is set up again. Only a new colour clears this, because a
    /// failure for one device sets them all up again, so two could take turns to fail for ever.
    repeat_failed: bool,
    /// When it can be changed again, after OpenRGB refused a change.
    retry_at: Duration,
    /// How many colour updates OpenRGB has accepted for it, repeats included.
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
            let repeat_failed = group.iter().any(|each| each.repeat_failed);
            group.resize_with(count, || Follower::new(&name));
            let mut devices = devices.into_iter();
            for (place, follower) in (1_usize..).zip(&mut group) {
                if count > 1 {
                    follower.label = format!("{} ({place} of {count})", clean(&name));
                }
                follower.retry_at = retry_at.unwrap_or_default();
                follower.changed = changed;
                follower.current = current;
                follower.repeat_failed = repeat_failed;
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
            follower.repeat_failed = false;
        }
    }

    /// Does the next thing that's due: connects, reads the list, or changes the devices that don't
    /// have the latest colour or are due its repeat.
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

    /// Sends the idle colour twice to each device that was changed. If the list has just changed,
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
                // Each device gets its first blue before any gets its second, in `repeat_idle`.
                each.repeat_at = each.repeat_at.map(|_| Duration::MAX);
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
        if self.link == Link::Ready {
            self.repeat_idle();
        }
        Ok(())
    }

    /// Sends the idle colour once more to each device that has just accepted it. The client keeps
    /// the two apart, so this doesn't wait for [`REPEAT_AFTER`].
    ///
    /// Nobody is told about a failure here, because OpenRGB has already accepted the blue, and it's
    /// most likely showing.
    fn repeat_idle(&mut self) {
        self.client.set_timeout(self.outside.quick(), None);
        for each in &mut self.followers {
            if each.repeat_at.is_none() {
                continue;
            }
            each.repeat_at = Some(Duration::ZERO);
            let set_up_at = &mut self.set_up_at;
            let sent = each.update(&mut self.client, self.colour, set_up_at, &mut self.outside);
            // The connection is lost, or the IDs are out of date.
            if sent.is_err() {
                return;
            }
        }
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

    /// Gives the device its mode and the colour, if it can be changed and doesn't have them, or if
    /// the colour's repeat is due.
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
        let now = outside.now();
        let repeating = self.current;
        if repeating && self.repeat_at.is_none_or(|at| now < at) || now < self.retry_at {
            return Ok(());
        }
        // Cleared before it's sent, so there's never a second repeat, whatever happens to this one.
        self.repeat_at = None;
        let before = client.last_change();
        let mut sent = Ok(());
        if !self.ready {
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
        // A repeat that was never sent, such as when the list had changed, is still owed.
        self.repeat_failed |= repeating && sent.is_err() && client.last_change() != before;
        match sent {
            Ok(()) => {
                self.current = true;
                self.updates = self.updates.saturating_add(1);
                if !repeating && !self.repeat_failed {
                    self.repeat_at = Some(outside.now().saturating_add(REPEAT_AFTER));
                }
                if self.problem.take().is_some() {
                    let label = &self.label;
                    outside.say(&format!("{label} follows the load again."));
                }
            }
            Err(error) if error.kind() == ErrorKind::Refused => {
                self.retry_at = outside.now().saturating_add(RETRY);
                // After a refused repeat, it isn't left out, because it has accepted this colour.
                if !repeating {
                    self.leave_out(Problem::Refused, outside);
                }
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

    /// The colours sent to one device, and when.
    fn colours_to(stage: &Stage, id: u32) -> Vec<(u64, [u8; 3])> {
        let sent = stage.sent.iter().filter(|sent| sent.1 == id);
        sent.filter_map(|sent| Some((sent.0, sent.2?))).collect()
    }

    #[test]
    fn a_steady_colour_is_sent_once_more_and_then_nothing_is() {
        // The first colour, its repeat, then nothing for a minute, then idle twice at the end.
        let (ended, stage, counts) = play(&[50.0; 60], Fault::None, &[]);
        assert_eq!(ended, Ok(()));
        assert_eq!(set_ups(&stage.sent[..4]), [(0, 1, BUSY), (0, 2, BUSY)]);
        assert_eq!(stage.sent[4..6], [(1_000, 1, BUSY), (1_000, 2, BUSY)]);
        assert_eq!(stage.sent[6..], [1, 2, 1, 2].map(|id| (60_000, id, IDLE)));
        assert_eq!(counts, "One: 4 colour updates\nTwo: 4 colour updates\n");
        assert!(stage.said.is_empty(), "{:?}", stage.said);
    }

    #[test]
    fn a_fade_is_repeated_only_once_it_ends() {
        let loads = [[0.0; 3].as_slice(), &[95.0; 12]].concat();
        let (_, stage, _) = play(&loads, Fault::None, &[]);
        let sent = colours_to(&stage, 1);
        let repeats = sent.windows(2).filter(|pair| pair[0].1 == pair[1].1);
        let repeats: Vec<_> = repeats.map(|pair| (pair[0].0, pair[1].0)).collect();
        let full = sent.iter().find(|sent| Some(sent.1) == FULL).unwrap().0;
        assert!(sent.len() > 10, "{sent:?}");
        // Idle settles, then full does, and then the program stops.
        let expected = [(0, 1_000), (full, full + 1_000), (15_000, 15_000)];
        assert_eq!(repeats, expected, "{sent:?}");
    }

    #[test]
    fn a_refused_repeat_is_not_sent_again_and_holds_the_next_colour_back() {
        let refused: Event = (500, |stage| stage.server.set_fault(refuse(1050)));
        let (_, stage, _) = play(&[50.0; 20], Fault::None, &[refused]);
        let times = |stage: &Stage| {
            let sent = colours_to(stage, 1).into_iter().map(|sent| sent.0);
            sent.collect::<Vec<_>>()
        };
        assert_eq!(times(&stage), [0, 1_000, 20_000]);
        // Nobody is told, because the device has accepted this colour already.
        let mend: Event = (1_200, |stage| stage.server.set_fault(Fault::None));
        let (_, stage, _) = play(&[50.0; 9], Fault::None, &[refused, mend]);
        assert!(stage.said.is_empty(), "{:?}", stage.said);

        // The fade starts before 5 seconds have passed since the repeat was refused.
        let loads = [[50.0].as_slice(), &[95.0; 14]].concat();
        let (_, stage, _) = play(&loads, Fault::None, &[refused]);
        assert!(
            colours_to(&stage, 2)
                .iter()
                .any(|sent| (1_001..6_000).contains(&sent.0))
        );
        assert_eq!(times(&stage), [0, 1_000, 6_000, 11_000, 15_000]);
    }

    #[test]
    fn a_repeat_that_fails_is_not_repeated_after_the_devices_are_set_up_again() {
        let gone = |stage: &mut Stage| {
            stage.server.set_fault(Fault::Refused {
                device: 1,
                kind: 1050,
                status: 4,
            });
        };
        let closes = |stage: &mut Stage| stage.server.set_fault(Fault::Raw(1050, Vec::new()));
        let mend: Event = (1_200, |stage| stage.server.set_fault(Fault::None));
        let rescan: Event = (20_000, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        });
        for break_it in [gone as fn(&mut Stage), closes] {
            let events = [(500, break_it), mend, rescan];
            let (_, stage, _) = play(&[50.0; 30], Fault::None, &events);
            let times = |id| {
                let sent = colours_to(&stage, id).into_iter().map(|sent| sent.0);
                sent.collect::<Vec<_>>()
            };
            // One's repeat fails at 1 second, before Two's is sent. So only Two is still owed one.
            // One gets none after the rescan either, because the colour is still the same.
            assert_eq!(times(1), [0, 1_000, 5_000, 21_000, 30_000, 30_000]);
            assert_eq!(times(2), [0, 5_000, 6_000, 21_000, 22_000, 30_000, 30_000]);
        }

        // A new colour that's reached before the devices are set up again gets its own repeat.
        let events = [(500, gone as fn(&mut Stage)), mend];
        let loads = [[50.0].as_slice(), &[95.0; 9]].concat();
        let (_, stage, _) = play(&loads, Fault::None, &events);
        let full: Vec<_> = stage.sent.iter().filter(|sent| sent.2 == FULL).collect();
        let expected = [(5_000, 1), (5_000, 2), (6_000, 1), (6_000, 2)];
        assert_eq!(full, expected.map(|(at, id)| (at, id, FULL)).each_ref());

        // The list changes just after One's repeat, so Two's isn't sent, and is still owed.
        let changes = |stage: &mut Stage| {
            let changed = message(0, 100, &[]);
            stage.server.set_fault(Fault::Unasked(1050, changed));
        };
        let events = [(500, changes as fn(&mut Stage)), mend];
        let (_, stage, _) = play(&[50.0; 9], Fault::None, &events);
        let two: Vec<_> = colours_to(&stage, 2).iter().map(|sent| sent.0).collect();
        assert_eq!(two, [0, 5_000, 6_000, 9_000, 9_000]);

        // The place that failed is now the other device's, so neither gets a repeat.
        let swap: Event = (1_200, |stage| {
            stage.server.set_fault(Fault::None);
            stage.server.set_devices(list(&[(2, "RAM"), (1, "RAM")]));
        });
        let events = [(500, gone as fn(&mut Stage)), swap];
        let (stage, _) = play_to_ram(&PAIR, &[50.0; 10], Fault::None, &events);
        let set_ups = set_ups(&stage.sent[5..9]);
        assert_eq!(set_ups, [(5_000, 2, BUSY), (5_000, 1, BUSY)]);
        assert_eq!(stage.sent[9].0, 10_000, "{:?}", stage.sent);
    }

    #[test]
    fn repeats_that_fail_for_each_device_in_turn_come_to_an_end() {
        // Each set-up works, and the next repeat closes the connection, whichever device it's for.
        let closes: fn(&mut Stage) = |stage| {
            stage.server.set_fault(Fault::Raw(1050, Vec::new()));
        };
        let mend: fn(&mut Stage) = |stage| stage.server.set_fault(Fault::None);
        let turns = (0..5).map(|turn| turn * 5_000);
        let events: Vec<Event> = turns
            .flat_map(|at| [(at + 500, closes), (at + 1_200, mend)])
            .collect();
        let (_, stage, _) = play(&[50.0; 30], Fault::None, &events);
        let times = |id| {
            let sent = colours_to(&stage, id).into_iter().map(|sent| sent.0);
            sent.collect::<Vec<_>>()
        };
        assert_eq!(times(1), [0, 1_000, 5_000, 10_000, 30_000, 30_000]);
        assert_eq!(times(2), [0, 5_000, 6_000, 10_000, 30_000, 30_000]);
    }

    #[test]
    fn a_refused_repeat_is_not_sent_again_after_a_rescan() {
        let refused: Event = (500, |stage| stage.server.set_fault(refuse(1050)));
        let mend: Event = (1_200, |stage| stage.server.set_fault(Fault::None));
        let rescan: Event = (9_000, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        });
        let (_, stage, _) = play(&[50.0; 20], Fault::None, &[refused, mend, rescan]);
        let one: Vec<_> = colours_to(&stage, 1).iter().map(|sent| sent.0).collect();
        assert_eq!(one, [0, 1_000, 10_000, 20_000, 20_000]);
    }

    #[test]
    fn a_repeat_never_goes_to_an_old_id() {
        // One's old ID is another device's before its repeat is due.
        let change: Event = (800, |stage| {
            let devices = list(&[(1, "Other"), (4, "One"), (2, "Two")]);
            stage.server.set_devices(devices);
        });
        let (_, stage, _) = play(&[50.0; 10], Fault::None, &[change]);
        assert_eq!(colours_to(&stage, 1).len(), 1, "{:?}", stage.sent);
        let one: Vec<_> = colours_to(&stage, 4).iter().map(|sent| sent.0).collect();
        assert_eq!(one, [5_000, 6_000, 10_000, 10_000]);
    }

    #[test]
    fn a_second_blue_that_fails_is_not_reported() {
        // OpenRGB takes the first blue, and then its list changes or it sends nonsense.
        let changes: fn(&mut Stage) = |stage| {
            let changed = message(0, 100, &[]);
            stage.server.set_fault(Fault::Unasked(1050, changed));
        };
        let nonsense: fn(&mut Stage) = |stage| {
            stage.server.set_fault(Fault::Unasked(1050, vec![0; 16]));
        };
        for event in [changes, nonsense] {
            let events = [(2_000, event)];
            let (stage, _) = play_to_ram(&[(1, "RAM")], &[50.0; 2], Fault::None, &events);
            assert_eq!(stage.sent[3..], [(2_000, 1, IDLE)]);
            assert!(stage.said.is_empty(), "{:?}", stage.said);
        }
    }

    #[test]
    fn each_device_gets_its_first_blue_before_any_gets_its_second() {
        // Two's first blue is refused by a list that changes, so it takes another second.
        let moves: Event = (2_000, |stage| {
            let changed = message(0, 100, &[]);
            stage.server.set_fault(Fault::Unasked(1050, changed));
        });
        let mend: Event = (2_200, |stage| stage.server.set_fault(Fault::None));
        let (_, stage, _) = play(&[50.0; 2], Fault::None, &[moves, mend]);
        let blue = stage.sent.iter().filter(|sent| sent.2 == IDLE);
        let blue: Vec<_> = blue.map(|sent| (sent.0, sent.1)).collect();
        assert_eq!(blue, [(2_000, 1), (3_200, 2), (3_200, 1), (3_200, 2)]);
        assert_eq!(stage.said.len(), 1, "{:?}", stage.said);
    }

    #[test]
    fn a_fade_reaches_the_device_and_keeps_to_the_limit() {
        let (_, stage, counts) = play(&[0.0, 27.5, 27.5, 27.5, 27.5], Fault::None, &[]);
        let mut changes = stage.server.changes();
        changes.retain(|change| change.device == 1);
        let colours: Vec<_> = changes.iter().filter_map(Change::colour).collect();
        let idle = [0x2a, 0x5c, 0xff];
        let fade = [[0x42, 0x50, 0xff], [0x59, 0x44, 0xff], [0x65, 0x3e, 0xff]];
        assert_eq!(colours, [&[idle; 2][..], &fade, &[idle; 2]].concat());
        assert_eq!(counts, "One: 7 colour updates\nTwo: 7 colour updates\n");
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
        assert_eq!(stage.sent[4..6], [(1_000, 1, IDLE), (1_000, 2, IDLE)]);
        let back = set_ups(&stage.sent[6..10]);
        assert_eq!(back, [(14_000, 2, FULL), (14_000, 3, FULL)]);
        assert_eq!(stage.sent[10..12], [(15_000, 2, FULL), (15_000, 3, FULL)]);
        assert_eq!(stage.sent[12..], [2, 3, 2, 3].map(|id| (16_000, id, IDLE)));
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
        // The two devices' modes, colours, and repeats.
        assert_eq!(stage.sent.len(), 6);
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
        assert_eq!(set_ups(&stage.sent[6..8]), [(6_200, 4, BUSY)]);
        assert_eq!(stage.sent[8..], [(7_200, 4, BUSY)]);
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
        assert_eq!(set_ups(&stage.sent[6..8]), [(8_200, 4, IDLE)]);
        assert_eq!(stage.sent[8..], [(8_200, 4, IDLE)]);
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
        assert_eq!(set_ups(&stage.sent[6..8]), [(8_600, 4, BUSY)]);
        assert_eq!(stage.sent[8..9], [(9_600, 4, BUSY)]);
        let both = set_ups(&stage.sent[9..13]);
        assert_eq!(both, [(14_000, 4, BUSY), (14_000, 5, BUSY)]);
        assert_eq!(stage.sent[13..15], [(15_000, 4, BUSY), (15_000, 5, BUSY)]);
        assert_eq!(stage.sent[15..], [4, 5, 4, 5].map(|id| (16_000, id, IDLE)));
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
        assert_eq!(stage.sent[6..9], [6, 1, 2].map(|id| (2_200, id, BUSY)));
        let blue = [6, 1, 2, 6, 1, 2].map(|id| (6_000, id, IDLE));
        assert_eq!(stage.sent[9..], blue);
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
            // Its mode, its colour, and the repeat.
            assert_eq!(two.len(), if two_follows { 3 } else { 0 }, "{fault:?}");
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
        assert_eq!(two[2], (1_000, 2, BUSY));
        assert_eq!(set_ups(&two[3..5]), [(9_000, 4, BUSY)]);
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
        // Each time, both devices get their mode and colour, and then the repeat a second later.
        for (sent, at) in stage.sent.chunks(6).zip([0, 6_000, 16_000]) {
            assert_eq!(set_ups(&sent[..4]), [(at, 1, BUSY), (at, 2, BUSY)]);
            assert_eq!(sent[4..], [(at + 1_000, 1, BUSY), (at + 1_000, 2, BUSY)]);
        }
        assert_eq!(stage.sent[18..], [1, 2, 1, 2].map(|id| (30_000, id, IDLE)));
    }

    #[test]
    fn stopping_reads_a_changed_list_but_does_not_wait_for_openrgb() {
        let move_one = |stage: &mut Stage| {
            let devices = list(&[(1, "Other"), (2, "Two"), (7, "One")]);
            stage.server.set_devices(devices);
        };
        let (_, stage, counts) = play(&[50.0; 2], Fault::None, &[(2_000, move_one)]);
        assert_eq!(
            set_ups(&stage.sent[6..10]),
            [(3_000, 7, IDLE), (3_000, 2, IDLE)]
        );
        assert_eq!(stage.sent[10..], [(3_000, 7, IDLE), (3_000, 2, IDLE)]);
        assert_eq!(counts, "One: 4 colour updates\nTwo: 4 colour updates\n");

        let leave = |stage: &mut Stage| stage.server.go_away();
        let (ended, stage, counts) = play(&[50.0; 4], Fault::None, &[(2_000, leave)]);
        assert_eq!(ended, Ok(()));
        assert_eq!((stage.now.as_secs(), stage.sent.len()), (4, 6));
        let last = "OpenRGB is away, so these devices couldn't be set to blue: One, Two.";
        assert_eq!(stage.said.last().unwrap(), last);
        assert_eq!(counts, "One: 2 colour updates\nTwo: 2 colour updates\n");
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
        assert_eq!(stage.sent[4..6], [(1_000, 1, BUSY), (1_000, 2, BUSY)]);
        assert_eq!(stage.sent[6..], [1, 2, 1, 2].map(|id| (3_000, id, IDLE)));
        let expected = "RAM (1 of 2): 4 colour updates\nRAM (2 of 2): 4 colour updates\n";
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
        for (sent, at) in stage.sent[6..12].chunks(3).zip([7_000, 14_000]) {
            assert_eq!(set_ups(&sent[..2]), [(at, 2, BUSY)]);
            assert_eq!(sent[2], (at + 1_000, 2, BUSY));
        }
        let all = set_ups(&stage.sent[12..18]);
        assert_eq!(all, [5, 4, 6].map(|id| (21_000, id, BUSY)));
        let repeats = [5, 4, 6].map(|id| (22_000, id, BUSY));
        assert_eq!(stage.sent[18..21], repeats);
        let blue = [5, 4, 6, 5, 4, 6].map(|id| (23_000, id, IDLE));
        assert_eq!(stage.sent[21..], blue);
        let changed = "OpenRGB's list of devices changed, so Alien Light is reading it again.";
        let missing = "RAM (2 of 2) is left out, because OpenRGB no longer lists it. Alien Light \
                       looks for it again when OpenRGB's list changes.";
        let back = "RAM (2 of 3) follows the load again.";
        assert_eq!(stage.said, [changed, missing, changed, changed, back]);
        let expected = "RAM (1 of 3): 10 colour updates\nRAM (2 of 3): 6 colour updates\n\
                        RAM (3 of 3): 4 colour updates\n";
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
        assert_eq!(set_ups(&stage.sent[3..7]), blue);
        assert_eq!(stage.sent[7..], blue);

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
