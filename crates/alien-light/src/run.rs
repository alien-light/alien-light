//! `alien-light run`, which controls devices through OpenRGB. For now, their colours come from the
//! load. With `--device`, each one shows one colour. With `--layout`, the load climbs from the
//! lowest LEDs to the highest, and `--sweep` makes it run along both of those levels too.
//!
//! It changes only the devices named, and leaves them in the idle colour when it stops. Once it
//! has started, it carries on through a restart of OpenRGB, a changed list, and the PC sleeping.
//! After a sleep, it asks OpenRGB to detect its devices again, once.

use std::{
    collections::BTreeSet,
    error, fmt,
    io::{self, Write},
    mem,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use alien_light::{Climb, Colour, Direction, Fade, IDLE, Load, UPDATE_GAP, colour_at};
use alien_light_openrgb::{Client, Device, Error, ErrorKind};
use anyhow::{Context, Result, bail};

use crate::{
    check::against,
    devices::{NONE_FOUND, PATIENCE, advice, explain},
    layout::{self, Part},
    load::UPDATES_PER_READING,
    notices::{self, Notice, Overdue},
    notify::Notifier,
    readings::{self, SimulatedLoad},
    sleep::Stopwatch,
    target::Target,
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
/// How much longer the PC has to have slept than at the last look to count as a sleep. The time
/// it has slept is only known to about a second.
const ASLEEP: Duration = Duration::from_secs(2);
/// How long after waking to ask OpenRGB for a rescan, and then set the devices up a second time.
///
/// A device can lose more in a sleep than its mode and colours, and OpenRGB resets some only when
/// it detects them. By now USB devices have had time to wake, and OpenRGB has loaded any profile of
/// its own.
const AWAKE: Duration = Duration::from_secs(10);
/// The shortest time between two looks for a device while [`wait_until_ready`] waits.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// The most places to remember that belong to other devices with a follower's name. It's as many
/// devices as the client accepts in one list.
const MAX_OTHERS: usize = 1024;

/// Makes the named devices follow the load until someone stops the program, then prints how many
/// colour updates each one got. It's this PC's load, unless there's a simulated one. Without a
/// `wait`, it waits for the devices with no end. It shows some of its news with the `notifier` too.
pub(crate) fn run(
    port: u16,
    wait: Option<Duration>,
    notifier: Notifier,
    names: &[&String],
    simulated: Option<SimulatedLoad>,
    out: impl Write,
) -> Result<io::Result<()>> {
    // Without a name, there's nothing to wait for.
    let wait = names.first().map_or(Some(Duration::ZERO), |_| wait);
    follow(port, wait, notifier, simulated, out, |found, _| {
        Ok(Plan::named(&choose(found, names)?))
    })
}

/// Does what [`run`] does for the devices in a layout, where the load climbs their LEDs, or sweeps
/// through them. A mistake in the layout is an error, and then nothing is sent.
pub(crate) fn climb(
    port: u16,
    wait: Option<Duration>,
    notifier: Notifier,
    path: &Path,
    sweep: Option<Direction>,
    simulated: Option<SimulatedLoad>,
    out: impl Write,
) -> Result<io::Result<()>> {
    let layout = layout::read(path)?;
    follow(port, wait, notifier, simulated, out, |found, none| {
        let parts = against(layout.clone(), found, none)?;
        Plan::laid_out(parts, sweep, found)
    })
}

/// Follows the load with what `plan` makes of the devices OpenRGB has found, as
/// [`wait_until_ready`] does with its `check`.
fn follow(
    port: u16,
    wait: Option<Duration>,
    notifier: Notifier,
    simulated: Option<SimulatedLoad>,
    mut out: impl Write,
    plan: impl Fn(&[Device], &str) -> Result<Plan>,
) -> Result<io::Result<()>> {
    // Until the end of the wait, Ctrl+C isn't handled, so it ends the program at once.
    let mut outside = Terminal {
        watch: Stopwatch::start(),
        notifier,
    };
    let (client, found, plan) = wait_until_ready(port, wait, &mut outside, plan)?;
    let stop = stop_flag()?;
    let loads = readings::start(simulated)?;

    let mut run = Run::new(client, plan, &found, outside, stop);
    let ended = run.until_stopped(loads);
    let printed = out
        .write_all(run.counts().as_bytes())
        .and_then(|()| out.flush());
    ended.map_err(explain)?;
    Ok(printed)
}

/// Devices that OpenRGB doesn't list yet, when nothing else is wrong. It reads as `text`.
#[derive(Debug)]
pub(crate) struct Missing {
    devices: String,
    text: String,
}

impl Missing {
    /// Names each of `devices` once. The names have to be safe to print.
    pub(crate) fn new(devices: impl Iterator<Item = String>, text: String) -> Self {
        let devices: Vec<_> = devices.collect::<BTreeSet<_>>().into_iter().collect();
        let devices = devices.join("\n  ");
        Self { devices, text }
    }
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl error::Error for Missing {}

/// Connects and lists the devices, until `check` finds nothing missing or `limit` has passed, if
/// there is one. It changes nothing. `check` gets the devices, and why there are none, for when there aren't.
///
/// Only a [`Missing`] device and an OpenRGB that isn't there are worth waiting for. Once it's
/// waiting, OpenRGB can restart, so then a connection that fails or is slow is too. Without a
/// `limit`, that counts from the first look, because OpenRGB can still be starting at login.
fn wait_until_ready<T>(
    port: u16,
    limit: Option<Duration>,
    outside: &mut impl Outside,
    check: impl Fn(&[Device], &str) -> Result<T>,
) -> Result<(Client, Vec<Device>, T)> {
    let end = limit.map(|limit| outside.now().saturating_add(limit));
    let mut late = Overdue::new(notices::LATE);
    late.is_due(outside.now());
    let mut connected: Option<Client> = None;
    // The devices that it last said are missing, or nothing for OpenRGB itself.
    let mut said: Option<String> = None;
    loop {
        let client = connected.take();
        let client = client.map_or_else(|| Client::connect(port, PATIENCE), Ok);
        let listed = client.and_then(|mut client| Ok((client.devices()?, client)));
        let (error, missing) = match listed {
            Ok((found, client)) => match check(&found, NONE_FOUND) {
                Ok(checked) => {
                    // This goes by what it was last waiting for.
                    match said.as_deref() {
                        None => {}
                        Some("") => outside.say("Alien Light connected to OpenRGB."),
                        Some(_) => outside.say("OpenRGB has found every device."),
                    }
                    return Ok((client, found, checked));
                }
                Err(error) => {
                    connected = Some(client);
                    let missing = error.downcast::<Missing>()?;
                    let devices = missing.devices.clone();
                    (missing.into(), devices)
                }
            },
            Err(error) => {
                match error.kind() {
                    ErrorKind::NotRunning => {}
                    ErrorKind::Disconnected | ErrorKind::Timeout
                        if said.is_some() || end.is_none() => {}
                    _ => return Err(explain(error)),
                }
                // A mistake that shows without OpenRGB ends this now.
                if let Err(other) = check(&[], advice(&error)) {
                    other.downcast::<Missing>()?;
                }
                (explain(error), String::new())
            }
        };
        let looked = outside.now();
        let left = end.map(|end| end.saturating_sub(looked));
        if left.is_some_and(|left| left.is_zero()) {
            return Err(error);
        }
        if said.as_ref() != Some(&missing) {
            outside.say(&waiting_for(&missing, left));
            said = Some(missing.clone());
        }
        // When the time is up, it looks once more, even without news of a change.
        let next = looked.saturating_add(LOOK_AGAIN);
        let mut changed = connected.is_none();
        while end.is_none_or(|end| outside.now() < end) && !(changed && outside.now() >= next) {
            if late.is_due(outside.now()) {
                outside.notify(&notices::still_waiting(&missing));
            }
            if let Err(error) = outside.pause(connected.as_mut()) {
                changed = true;
                // Anything else means the connection is no use, so the next look makes another.
                if error.kind() != ErrorKind::ListChanged {
                    connected = None;
                }
            }
        }
    }
}

/// Says what `run` is waiting for, which is OpenRGB itself if no device is `missing`.
fn waiting_for(missing: &str, left: Option<Duration>) -> String {
    let limit = left.map_or_else(String::new, |left| {
        let seconds = left.as_secs_f32().ceil();
        let unit = if seconds > 1.0 { "seconds" } else { "second" };
        format!(" up to {seconds} {unit}")
    });
    let what = if missing.is_empty() {
        ". Check that it's running and its server is on. ".to_owned()
    } else {
        format!(" to find:\n  {missing}\n")
    };
    format!("Alien Light is waiting{limit} for OpenRGB{what}Press Ctrl+C to stop.")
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
    /// It's there, and the layout's LEDs aren't.
    Unfit,
    /// Its parts could mean another device too.
    Unclear,
    /// Its parts mean different devices.
    Split,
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

/// Names a device, with its location or a piece of it if that's given.
pub(crate) fn name_at(name: &str, location: Option<&str>) -> String {
    let name = clean(name);
    location.map_or(name.clone(), |at| format!("{name} ({})", clean(at)))
}

/// Lists the names of the devices found, for the end of an error, and their locations if
/// `by_location`.
pub(crate) fn list_names(found: &[Device], by_location: bool) -> String {
    let names = found.iter().map(|device| {
        let location = by_location.then_some(&*device.location);
        name_at(&device.name, location)
    });
    format!(
        "OpenRGB has found:\n  {}",
        names.collect::<Vec<_>>().join("\n  ")
    )
}

/// What to say when no device has this name, where `so` says what that stopped, if anything. A
/// list of the names comes after it.
pub(crate) fn no_such_device(name: &str, so: &str) -> String {
    format!(
        "No device is named {}{so}. Use a name exactly as it's listed.",
        clean(name)
    )
}

/// Finds every device with each name, and checks that they can all be used. The error is
/// [`Missing`] if missing devices are all that's wrong.
fn choose(found: &[Device], names: &[&String]) -> Result<Vec<Device>> {
    if found.is_empty() {
        let names = names.iter().map(|name| clean(name));
        bail!(Missing::new(names, NONE_FOUND.to_owned()));
    }
    if names.is_empty() {
        bail!(
            "No device is named, so nothing has changed. Name each one to change with --device. {}",
            list_names(found, false)
        );
    }
    let mut chosen: Vec<Device> = Vec::new();
    let mut missing = Vec::new();
    for name in names {
        if chosen.iter().any(|other| other.name == **name) {
            continue;
        }
        let matching = find(found, name);
        if matching.is_empty() {
            let name = clean(name);
            if !missing.contains(&name) {
                missing.push(name);
            }
            continue;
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
    if !missing.is_empty() {
        let text = no_such_device(&missing.join(" or "), ", so nothing has changed");
        let text = format!("{text} {}", list_names(found, false));
        bail!(Missing::new(missing.into_iter(), text));
    }
    Ok(chosen)
}

/// The colour as OpenRGB's client takes it.
pub(crate) fn channels(colour: Colour) -> [u8; 3] {
    [colour.red, colour.green, colour.blue]
}

/// The time, and the terminal. The tests stand in for them.
trait Outside {
    /// The time since any fixed moment. It can stand still while the PC sleeps.
    fn now(&self) -> Duration;
    /// How long the PC has slept since any fixed moment, or `None` if that can't be read.
    fn asleep(&self) -> Option<Duration>;
    /// How long a normal try to recover waits for each reply.
    fn quick(&self) -> Duration {
        QUICK
    }
    /// Waits for [`UPDATE_GAP`], through the client if it's connected.
    fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error>;
    fn say(&mut self, news: &str);
    /// Shows a desktop notification, if they're wanted. It never waits for it.
    fn notify(&mut self, notice: &Notice);
}

/// The real time since the start, standard error, and the desktop.
struct Terminal {
    watch: Stopwatch,
    notifier: Notifier,
}

impl Outside for Terminal {
    fn now(&self) -> Duration {
        self.watch.elapsed()
    }

    fn asleep(&self) -> Option<Duration> {
        self.watch.asleep()
    }

    fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error> {
        let from = self.now();
        let paused = if let Some(client) = client {
            client.wait(UPDATE_GAP)
        } else {
            thread::sleep(UPDATE_GAP);
            Ok(())
        };
        self.watch.note_pause(from, UPDATE_GAP);
        paused
    }

    /// The devices still follow the load if standard error is closed.
    fn say(&mut self, news: &str) {
        let _ = writeln!(io::stderr(), "{news}");
    }

    fn notify(&mut self, notice: &Notice) {
        self.notifier.show(notice);
    }
}

/// What follows the load.
struct Plan {
    followers: Vec<Follower>,
    /// How the load climbs the LEDs of every part, whether or not its device is there now.
    climb: Climb,
}

impl Plan {
    /// Makes each of these devices show one colour.
    fn named(chosen: &[Device]) -> Self {
        let followers = chosen.iter().map(|device| Follower::new(&device.name));
        Self {
            followers: followers.collect(),
            climb: Climb::new(&[]),
        }
    }

    /// Makes the load climb these parts, or sweep through them, with one follower for each device
    /// they're on.
    fn laid_out(parts: Vec<Part>, sweep: Option<Direction>, found: &[Device]) -> Result<Self> {
        if parts.is_empty() {
            bail!(
                "The layout has no parts, so nothing has changed. Add a `[[part]]` for some LEDs."
            );
        }
        let mut followers: Vec<Follower> = Vec::new();
        let places: Vec<_> = parts.iter().map(|part| &*part.places).collect();
        let climb = Climb::of_parts(&places, sweep);
        let mut leds = 0_usize;
        for part in parts {
            let device = part.target.find(found)?;
            let first = (part.target, leds);
            let mut known = followers.iter_mut();
            let known =
                known.find(|each| each.name == device.name && each.location == device.location);
            if let Some(follower) = known {
                follower.parts.push(first);
            } else {
                followers.push(Follower {
                    parts: vec![first],
                    location: device.location.clone(),
                    ..Follower::new(&device.name)
                });
            }
            leds = leds.saturating_add(part.places.len());
        }
        Ok(Self { followers, climb })
    }
}

/// A named device that follows the load.
#[derive(Default)]
struct Follower {
    name: String,
    /// Its parts in the layout, each with the place of its first LED in [`Run::climb`]. There are
    /// none without a layout.
    parts: Vec<(Target, usize)>,
    /// Where a layout's device was last found.
    location: String,
    /// The locations of other devices with its name that were listed beside it. It's never taken to
    /// have moved to one, even if its parts would fit there.
    others: BTreeSet<String>,
    /// The place in [`Run::climb`] of each of the device's LEDs, or `None` for an LED that shows the
    /// whole load's colour. It stays the same while the device is away.
    leds: Vec<Option<usize>>,
    /// The latest colour of each of those LEDs.
    colours: Vec<[u8; 3]>,
    /// Whether the device is there but its LEDs don't fit the layout, so it can only be left blue.
    unfit: bool,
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
    climb: Climb,
    /// How far along the line of colours the whole load is.
    position: f32,
    /// Whether it's leaving the devices blue, whatever the load is.
    leaving: bool,
    link: Link,
    /// The worst state of the link that's been said, until every device is set up again.
    said: Link,
    /// Whether OpenRGB has been lost for long enough to show it on the desktop.
    lost: Overdue,
    /// When the list last changed.
    changed_at: Duration,
    /// Whether a try to connect or to read the list timed out, and none has worked since.
    slow: bool,
    /// When it can next connect.
    connect_at: Duration,
    /// When it can next read a changed list, after it last sent a device's mode. A refused mode
    /// doesn't count, because [`Follower::retry_at`] already holds that device back.
    set_up_at: Duration,
    /// When to ask for the rescan after waking. It stays due while OpenRGB is away, because it may
    /// be the same OpenRGB that comes back. A sleep before then moves it.
    awake_at: Option<Duration>,
    /// How long the PC had slept when that could last be read.
    asleep: Option<Duration>,
}

impl<O: Outside> Run<O> {
    fn new(
        client: Client,
        plan: Plan,
        found: &[Device],
        outside: O,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let mut run = Self {
            client,
            stop,
            followers: plan.followers,
            climb: plan.climb,
            position: 0.0,
            leaving: false,
            link: Link::Ready,
            said: Link::Ready,
            lost: Overdue::new(notices::LOST),
            changed_at: Duration::ZERO,
            slow: false,
            connect_at: Duration::ZERO,
            set_up_at: Duration::ZERO,
            awake_at: None,
            asleep: outside.asleep(),
            outside,
        };
        run.match_up(found);
        run
    }

    /// Gives each follower its device in OpenRGB's list, and the colours for that device's LEDs.
    fn match_up(&mut self, found: &[Device]) {
        if self.followers.iter().any(|each| !each.parts.is_empty()) {
            self.match_parts(found);
        } else {
            self.match_names(found);
        }
        let (climbed, whole) = self.shades();
        for follower in &mut self.followers {
            follower.colours = follower.paint(&climbed, whole);
        }
    }

    /// Finds each device in a layout by its parts' targets, so what's known about it stays with it.
    fn match_parts(&mut self, found: &[Device]) {
        let matches = self.followers.iter_mut().map(|each| each.find(found));
        let matches: Vec<_> = matches.collect();
        let usable = matches.iter().map(|device| {
            let device = (*device)?;
            let same = matches.iter().flatten().filter(|each| each.id == device.id);
            // Two that moved to one place can't be told apart.
            if same.count() > 1 {
                return Err(Problem::Unclear);
            }
            check(device)
        });
        let usable: Vec<_> = usable.collect();
        for (follower, device) in self.followers.iter_mut().zip(&usable) {
            if let Ok(device) = device {
                follower.location.clone_from(&device.location);
            }
        }
        self.label_parts();
        for (follower, device) in self.followers.iter_mut().zip(usable) {
            let leds = device.and_then(|device| follower.place(device).ok_or(Problem::Unfit));
            follower.device = device.ok().cloned();
            follower.unfit = device.is_ok() && leds.is_err();
            match leds {
                Ok(leds) => follower.leds = leds,
                Err(problem) => follower.leave_out(problem, &mut self.outside),
            }
        }
    }

    /// Labels each device in a layout. If two would get the same label, they all get their whole
    /// locations.
    fn label_parts(&mut self) {
        let labels = self.followers.iter().map(Follower::short_label);
        let labels: Vec<_> = labels.collect();
        let clash = labels.iter().collect::<BTreeSet<_>>().len() < labels.len();
        for (follower, label) in self.followers.iter_mut().zip(labels) {
            follower.label = if clash {
                follower.label_with(&follower.location)
            } else {
                label
            };
        }
    }

    /// Finds the devices with each name, and adds a follower for each new one.
    ///
    /// Devices that share a name are told apart only by their order in the list. A place there can
    /// mean a different device after a rescan, which is fine, because they all get the same colour.
    /// But what holds a device back, or says it still has to be left blue, could then be about any
    /// of them, so it counts for each one with the name. So the report of devices that couldn't be
    /// set to blue can name one that was never changed, but never leaves out one that was.
    fn match_names(&mut self, found: &[Device]) {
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
                match device {
                    Ok(device) => follower.leds = vec![None; device.led_count.into()],
                    Err(problem) => follower.leave_out(problem, &mut self.outside),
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
                let now = self.outside.now();
                if let Some(position) = fade.update_climb(load, now, &self.climb) {
                    self.show(position);
                }
                let updated = self.update();
                self.recover(updated)?;
                self.pause()?;
            }
        }
        Ok(())
    }

    /// Works out the colour of each LED in the climb, and the whole load's.
    fn shades(&self) -> (Vec<[u8; 3]>, [u8; 3]) {
        let climbed = self.climb.colours(self.position).map(channels);
        (climbed.collect(), channels(colour_at(self.position)))
    }

    /// Makes the colours for `position` the ones that each device should have. A device whose own
    /// colours stay the same isn't touched, so its repeat isn't either.
    fn show(&mut self, position: f32) {
        self.position = position;
        let (climbed, whole) = self.shades();
        for follower in &mut self.followers {
            let colours = follower.paint(&climbed, whole);
            // Without LEDs, it has never been usable, so there's nothing to compare.
            if colours != follower.colours || colours.is_empty() {
                follower.colours = colours;
                follower.current = false;
                follower.repeat_failed = false;
            }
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
            follower.update(&mut self.client, self.leaving, set_up_at, &mut self.outside)?;
        }
        if mem::replace(&mut self.said, Link::Ready) == Link::Lost {
            self.outside.say("OpenRGB is back.");
            if self.lost.end() {
                let left_out = self.followers.iter().filter(|each| each.problem.is_some());
                let left_out: Vec<_> = left_out.map(|each| &*each.label).collect();
                self.notify(&notices::back(&left_out));
            }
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
                "OpenRGB's devices changed. Checking them again.".to_owned()
            }
            kind => {
                // A change that timed out, while the link was ready, had all of `PATIENCE`.
                self.slow |= kind == ErrorKind::Timeout && self.link != Link::Ready;
                self.link = Link::Lost;
                let why = if kind == ErrorKind::Disconnected {
                    // The client's own text names OpenRGB again.
                    "the connection closed early".to_owned()
                } else {
                    error.to_string()
                };
                format!(
                    "Alien Light lost OpenRGB: {why}. Check its server is running. Reconnecting \
                     automatically."
                )
            }
        };
        if self.link > self.said {
            self.said = self.link;
            self.outside.say(&news);
        }
        // This runs after each failed try to connect, so an OpenRGB that's back never counts as lost.
        if self.link == Link::Lost && self.lost.is_due(self.outside.now()) {
            self.notify(&notices::gone());
        }
        self.forget_devices();
        Ok(())
    }

    /// Shows a desktop notification, unless the program is stopping.
    fn notify(&mut self, notice: &Notice) {
        if !self.stop.load(Ordering::SeqCst) {
            self.outside.notify(notice);
        }
    }

    /// Forgets the devices, so nothing is sent to them until the list is read again.
    fn forget_devices(&mut self) {
        for follower in &mut self.followers {
            follower.reset();
            follower.device = None;
        }
    }

    /// Waits for the next turn. If the PC slept, the devices are due to be set up again now, and
    /// again after the rescan that's due after [`AWAKE`]. That's never asked for once someone has
    /// stopped the program.
    fn pause(&mut self) -> Result<(), Error> {
        let client = (self.link != Link::Lost).then_some(&mut self.client);
        let paused = self.outside.pause(client);
        let now = self.outside.now();
        let asleep = self.outside.asleep().or(self.asleep);
        let last = mem::replace(&mut self.asleep, asleep);
        let slept = asleep.zip(last).map(|(now, last)| now.saturating_sub(last));
        if slept.is_some_and(|time| time > ASLEEP) {
            self.awake_at = Some(now.saturating_add(AWAKE));
            self.followers.iter_mut().for_each(Follower::reset);
        }
        self.recover(paused)?;
        let due = self.awake_at.is_some_and(|at| at <= now);
        if due && self.link != Link::Lost && !self.stop.load(Ordering::SeqCst) {
            return self.rescan();
        }
        Ok(())
    }

    /// Asks OpenRGB to detect its devices again, and never asks twice for one sleep once that's
    /// sent. It then waits for the list to settle as if that had changed, so the devices are set up
    /// again whether OpenRGB does it, refuses, or doesn't answer. If someone stops the program
    /// before it's sent, nothing changes.
    fn rescan(&mut self) -> Result<(), Error> {
        let before = self.client.last_change();
        let asked = self.client.rescan(&self.stop);
        if self.client.last_change() == before {
            return self.recover(asked);
        }
        self.awake_at = None;
        self.outside
            .say("The PC woke up. Rescanning for devices, as some lights need it after sleep.");
        if asked.is_ok() {
            self.link = Link::Changed;
            self.changed_at = self.outside.now();
            // The line above has said why the list changes.
            self.said = self.said.max(Link::Changed);
            self.forget_devices();
        }
        self.recover(asked)
    }

    /// Sends the idle colour twice to each device that was changed. If the list has just changed,
    /// it waits for that to settle, but it doesn't wait for OpenRGB to come back. If a device it
    /// has to leave blue isn't listed, it waits as long for that, because OpenRGB can be part-way
    /// through a rescan. A list that's still changing at the end is read as it is.
    fn leave_idle(&mut self) -> Result<(), Error> {
        self.leaving = true;
        for each in &mut self.followers {
            each.repeat_failed = false;
        }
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
            if self.outside.now() >= end {
                self.changed_at = Duration::ZERO;
            }
            let updated = self.update();
            for each in &mut self.followers {
                each.changed &= !each.current;
                // Each device gets its first blue before any gets its second, in `repeat_idle`.
                each.repeat_at = each.repeat_at.map(|_| Duration::MAX);
            }
            self.recover(updated)?;
            let missing = |each: &Follower| each.changed && each.device.is_none();
            let settled = self.link == Link::Ready && !self.followers.iter().any(missing);
            if settled || self.outside.now() >= end {
                break;
            }
            self.pause()?;
            // Nothing is sent here, so a device that refused its blue isn't sent it over and over.
            while self.link == Link::Ready && self.outside.now() < end {
                self.pause()?;
            }
            if self.link == Link::Ready {
                break;
            }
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
            let left = left.join("\n  ");
            let news = format!("{why} devices couldn't be set to blue:\n  {left}");
            self.outside.say(&news);
        }
        if self.link == Link::Ready {
            self.repeat_idle();
        }
        Ok(())
    }

    /// Sends the idle colour once more to each device that has just accepted it. The client keeps
    /// the two apart, so this doesn't wait for [`REPEAT_AFTER`]. After a list change, it can send
    /// the mode again too, before the colour.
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
            let sent = each.update(&mut self.client, self.leaving, set_up_at, &mut self.outside);
            // The connection is lost, or the IDs are out of date.
            if sent.is_err() {
                return;
            }
        }
    }

    /// Says how many colour updates each device got.
    fn counts(&self) -> String {
        let counts = self.followers.iter().map(|each| each.updates.to_string());
        let width = counts.map(|count| count.len()).max().unwrap_or_default();
        let line = |each: &Follower| format!("  {:>width$}  {}\n", each.updates, each.label);
        let lines: String = self.followers.iter().map(line).collect();
        format!("Colour updates sent:\n{lines}")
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

    /// Finds the one device that all of its parts mean, in the latest list.
    fn find<'a>(&mut self, found: &'a [Device]) -> Result<&'a Device, Problem> {
        let named = find(found, &self.name).into_iter();
        let (here, others): (Vec<_>, Vec<_>) =
            named.partition(|each| each.location == self.location);
        if !here.is_empty() {
            let room = MAX_OTHERS.saturating_sub(self.others.len());
            let others = others.iter().map(|each| each.location.clone());
            self.others.extend(others.take(room));
        }
        let mut meant: Option<&Device> = None;
        for (target, _) in &self.parts {
            let device = match target.fitting(found)[..] {
                [] => return Err(Problem::Missing),
                [device] => device,
                _ => return Err(Problem::Unclear),
            };
            if meant.is_some_and(|other| other.id != device.id) {
                return Err(Problem::Split);
            }
            meant = Some(device);
        }
        let device = meant.ok_or(Problem::Missing)?;
        if !self.others.contains(&device.location) {
            Ok(device)
        } else if here.is_empty() {
            Err(Problem::Missing)
        } else {
            Err(Problem::Unclear)
        }
    }

    /// Its name, with the layout's first piece of its location if other devices share the name.
    fn short_label(&self) -> String {
        if self.others.is_empty() {
            return clean(&self.name);
        }
        let mut pieces = self
            .parts
            .iter()
            .filter_map(|(part, _)| part.location.as_ref());
        self.label_with(pieces.next().unwrap_or(&self.location))
    }

    fn label_with(&self, location: &str) -> String {
        name_at(&self.name, Some(location))
    }

    /// Works out what each of the device's LEDs shows, or returns `None` if a part doesn't fit it.
    fn place(&self, device: &Device) -> Option<Vec<Option<usize>>> {
        let mut leds = vec![None; device.led_count.into()];
        for (target, place) in &self.parts {
            let first = target.first_led(device).ok()?;
            let part = (*place..).zip(target.leds.first..=target.leds.last);
            for (led, (place, _)) in leds.iter_mut().skip(first).zip(part) {
                *led = Some(place);
            }
        }
        Some(leds)
    }

    /// Picks each LED's colour from `climbed`, or `whole` if it's in no part.
    fn paint(&self, climbed: &[[u8; 3]], whole: [u8; 3]) -> Vec<[u8; 3]> {
        let climbed = |led: &Option<usize>| led.and_then(|place| climbed.get(place)).copied();
        let colours = self.leds.iter().map(climbed);
        colours.map(|colour| colour.unwrap_or(whole)).collect()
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
        let label = &self.label;
        let why = match problem {
            Problem::Missing => {
                let news = "has gone missing from OpenRGB. Waiting for it to come back.";
                return outside.say(&format!("{label} {news}"));
            }
            Problem::Refused => {
                let news =
                    format!("OpenRGB refused to change {label}. Trying again every 5 seconds.");
                return outside.say(&news);
            }
            Problem::NoLeds => "it has no LEDs now",
            Problem::NoMode => "it has no mode now that takes a colour for each LED",
            Problem::Unfit => "the layout's LEDs for it can't all be found on it now",
            Problem::Unclear => "it can't be told apart from another device now",
            Problem::Split => "its parts in the layout point to different devices now",
        };
        outside.say(&format!(
            "Can't light {label}: {why}. Checking again when OpenRGB's devices change."
        ));
    }

    /// Gives the device its mode and its colours, if it can be changed and doesn't have them, or if
    /// their repeat is due. If the program is `leaving`, every LED gets the idle colour instead.
    fn update(
        &mut self,
        client: &mut Client,
        leaving: bool,
        set_up_at: &mut Duration,
        outside: &mut impl Outside,
    ) -> Result<(), Error> {
        let Some(device) = &self.device else {
            return Ok(());
        };
        if self.unfit && !leaving {
            return Ok(());
        }
        let now = outside.now();
        let repeating = self.current;
        if (repeating && self.repeat_at.is_none_or(|at| now < at)) || now < self.retry_at {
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
        let sent = sent.and_then(|()| {
            if leaving {
                client.set_colour(device, channels(IDLE))
            } else {
                client.set_led_colours(device, &self.colours)
            }
        });
        // A repeat that was never sent, such as when the list had changed, is still owed.
        self.repeat_failed |= repeating && sent.is_err() && client.last_change() != before;
        match sent {
            Ok(()) => {
                self.current = true;
                self.updates = self.updates.saturating_add(1);
                if !repeating && !self.repeat_failed {
                    self.repeat_at = Some(outside.now().saturating_add(REPEAT_AFTER));
                }
                if self.problem.take().is_some() && !self.unfit {
                    let label = &self.label;
                    outside.say(&format!("{label} is back."));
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
        time::{Duration, Instant},
    };

    use alien_light::{Direction, Load, UPDATE_GAP};
    use alien_light_openrgb::{Client, Error, ErrorKind};
    use alien_light_openrgb_fake::{
        Change, Device, FakeServer, Fault, Zone, message, sample_devices,
    };

    use super::{Link, Outside, PATIENCE, Plan, QUICK, Run, Terminal, choose, wait_until_ready};
    use crate::{
        identify::ASKER,
        layout::Part,
        notices::Notice,
        notify::Notifier,
        sleep::Stopwatch,
        target::{Leds, Target},
    };

    const IDLE: Option<[u8; 3]> = Some([0x2a, 0x5c, 0xff]);
    const BUSY: Option<[u8; 3]> = Some([0xa0, 0x20, 0xff]);
    const FULL: Option<[u8; 3]> = Some([0xff, 0x1f, 0x3a]);
    const CONNECTED: &str = "Alien Light connected to OpenRGB.";
    const FOUND: &str = "OpenRGB has found every device.";
    const ASKED: &str =
        "The PC woke up. Rescanning for devices, as some lights need it after sleep.";

    /// Something that happens at a made-up millisecond.
    type Event = (u64, fn(&mut Stage));
    /// The made-up millisecond a change was sent at, its device's ID, and its colour, or `None`
    /// for the mode.
    type Sent = (u64, u32, Option<[u8; 3]>);

    /// Made-up time, in which a pause takes no real time.
    struct Stage {
        server: FakeServer,
        now: Duration,
        asleep: Option<Duration>,
        quick: Duration,
        stop: Arc<AtomicBool>,
        events: Vec<Event>,
        sent: Vec<Sent>,
        said: Vec<String>,
        /// When it asked for each notification, and its title and text.
        notified: Vec<(u64, String)>,
        /// What shows them, which is nothing unless a test sets its notifier.
        terminal: Terminal,
        /// When it said that it's asking for a rescan.
        rescans: Vec<u64>,
        /// Whether the last pause was given a client to wait through.
        connected: bool,
        /// Whether a device's LEDs can differ. `sent` then has only the first one's colour.
        by_layout: bool,
    }

    impl Stage {
        fn new(server: FakeServer, events: &[Event], by_layout: bool) -> Self {
            Self {
                server,
                now: Duration::ZERO,
                asleep: Some(Duration::from_hours(1)),
                quick: QUICK,
                stop: Arc::default(),
                events: events.to_vec(),
                sent: Vec::new(),
                said: Vec::new(),
                notified: Vec::new(),
                terminal: Terminal {
                    watch: Stopwatch::start(),
                    notifier: Notifier(None),
                },
                rescans: Vec::new(),
                connected: false,
                by_layout,
            }
        }

        fn milliseconds(&self) -> u64 {
            self.now.as_millis().try_into().unwrap()
        }

        /// Notes the changes sent since the last call, as sent now.
        fn note(&mut self) {
            let (now, known) = (self.milliseconds(), self.sent.len());
            let new = self.server.changes().into_iter().skip(known);
            let by_layout = self.by_layout;
            self.sent.extend(new.map(|change| {
                let colour = if by_layout {
                    change.colours.as_ref().map(|colours| colours[0])
                } else {
                    change.colour()
                };
                (now, change.device, colour)
            }));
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

        fn asleep(&self) -> Option<Duration> {
            self.asleep
        }

        fn quick(&self) -> Duration {
            self.quick
        }

        fn pause(&mut self, client: Option<&mut Client>) -> Result<(), Error> {
            self.note();
            self.connected = client.is_some();
            self.now = self.now.saturating_add(UPDATE_GAP);
            let arriving = self.play_events();
            client.map_or(Ok(()), |client| client.wait(arriving))
        }

        fn notify(&mut self, notice: &Notice) {
            let said = format!("{}: {}", notice.title, notice.text);
            self.notified.push((self.milliseconds(), said));
            let started = Instant::now();
            self.terminal.notify(notice);
            let took = started.elapsed();
            assert!(
                took < Duration::from_secs(1),
                "it held up the colours: {took:?}"
            );
        }

        fn say(&mut self, news: &str) {
            self.said.push(news.to_owned());
            if news != ASKED {
                return;
            }
            self.rescans.push(self.milliseconds());
            // Nothing in `run` waits for the answer, so this does, or made-up time would outrun it.
            let started = Instant::now();
            while self.server.rescans().len() < self.rescans.len() {
                assert!(started.elapsed() < PATIENCE, "it said so, but sent nothing");
                thread::yield_now();
            }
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
        let names = names.map(str::to_owned);
        let plan = |found: &[_]| Plan::named(&choose(found, &names.each_ref()).unwrap());
        play_plan(list(known), plan, loads, fault, events, false)
    }

    fn play_plan(
        known: Vec<Device>,
        plan: impl FnOnce(&[alien_light_openrgb::Device]) -> Plan,
        loads: &[f32],
        fault: Fault,
        events: &[Event],
        by_layout: bool,
    ) -> (Result<(), ErrorKind>, Stage, String) {
        let server = FakeServer::start(known, fault);
        let mut client = Client::connect(server.port(), Duration::from_secs(10)).unwrap();
        let found = client.devices().unwrap();
        let plan = plan(&found);
        let mut stage = Stage::new(server, events, by_layout);
        thread::sleep(stage.play_events());
        let stop = Arc::clone(&stage.stop);
        let mut run = Run::new(client, plan, &found, stage, stop);
        let loads = loads.iter().map(|&cpu| Load {
            cpu,
            gpu: None,
            memory: 0.0,
        });
        let ended = run.until_stopped(loads);
        run.outside.note();
        let rescans = run.outside.server.rescans().len();
        assert_eq!(rescans, run.outside.rescans.len(), "it says so each time");
        let counts = run.counts();
        (ended.map_err(|error| error.kind()), run.outside, counts)
    }

    /// Waits up to 30 made-up seconds for the devices One and Two to join `known`. Returns the
    /// error, if there is one, and what happened.
    fn wait_for(known: Vec<Device>, events: &[Event]) -> (Option<String>, Stage) {
        let server = FakeServer::start(known, Fault::None);
        wait_on(server, Some(Duration::from_secs(30)), events)
    }

    /// Does what [`wait_for`] does, for as long as `limit`.
    fn wait_on(
        server: FakeServer,
        limit: Option<Duration>,
        events: &[Event],
    ) -> (Option<String>, Stage) {
        let mut stage = Stage::new(server, events, false);
        let names = ["One", "Two"].map(str::to_owned);
        let ready = wait_until_ready(stage.server.port(), limit, &mut stage, |found, _| {
            choose(found, &names.each_ref())
        });
        // This closes the connection, which the server waits for.
        let error = ready.map(drop).err().map(|error| error.to_string());
        let changes = stage.server.changes();
        assert!(changes.is_empty(), "{changes:?}");
        (error, stage)
    }

    #[test]
    fn a_wait_ends_when_the_last_device_turns_up() {
        let one: Event = (3_000, |stage| stage.server.set_devices(list(&[(1, "One")])));
        let both: Event = (9_000, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        });
        let (error, stage) = wait_for(Vec::new(), &[one, both]);
        assert_eq!(error, None);
        let ended = stage.milliseconds();
        assert!((9_000..=10_000).contains(&ended), "{ended}");
        let says = |seconds, names| {
            format!(
                "Alien Light is waiting up to {seconds} seconds for OpenRGB to find:\n  {names}\n\
                 Press Ctrl+C to stop."
            )
        };
        let waits = [says(30, "One\n  Two"), says(27, "Two")];
        assert_eq!(stage.said, [&waits[..], &[FOUND.to_owned()]].concat());
    }

    #[test]
    fn a_wait_that_runs_out_names_what_is_missing() {
        // News of the same list isn't worth saying again.
        let same: Event = (5_000, |stage| {
            stage.server.set_devices(list(&[(3, "Other")]));
        });
        let (error, stage) = wait_for(list(&[(3, "Other")]), &[same]);
        let expected = "No device is named One or Two, so nothing has changed. Use a name exactly \
                        as it's listed. OpenRGB has found:\n  Other";
        assert_eq!(error.as_deref(), Some(expected));
        assert_eq!(stage.milliseconds(), 30_000);
        assert_eq!(stage.said.len(), 1, "{:?}", stage.said);
    }

    #[test]
    fn a_wait_goes_on_through_a_restart_and_asks_about_once_a_second() {
        let away: Event = (2_000, |stage| stage.server.go_away());
        let back: Event = (12_000, |stage| {
            stage.server.come_back(list(&[(1, "One"), (2, "Two")]));
        });
        let (error, stage) = wait_for(list(&[(1, "One")]), &[away, back]);
        assert_eq!(error, None);
        let ended = stage.milliseconds();
        assert!((12_000..=13_000).contains(&ended), "{ended}");
        let connections = stage.server.connections();
        assert!((8..=12).contains(&connections), "{connections}");
        assert!(
            stage.said[1].contains("Check that it's running"),
            "{:?}",
            stage.said
        );
        assert_eq!(stage.said[2..], [CONNECTED]);
    }

    #[test]
    fn a_wait_for_openrgb_and_then_a_device_ends_with_the_device() {
        // OpenRGB closes the connection until 3 seconds, and finds Two at 6.
        let server = FakeServer::start(list(&[(1, "One")]), Fault::Raw(0, Vec::new()));
        let mend: Event = (3_000, |stage| stage.server.set_fault(Fault::None));
        let both: Event = (6_000, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        });
        let (_, stage) = wait_on(server, None, &[mend, both]);
        assert!(stage.said[0].contains("for OpenRGB. "), "{:?}", stage.said);
        assert!(stage.said[1].contains("find:\n  Two"), "{:?}", stage.said);
        assert_eq!(stage.said[2..], [FOUND]);
    }

    #[test]
    fn a_start_that_never_waits_says_nothing() {
        let (error, stage) = wait_for(list(&[(1, "One"), (2, "Two")]), &[]);
        assert_eq!(error, None);
        assert!(stage.said.is_empty(), "{:?}", stage.said);
    }

    #[test]
    fn a_problem_that_waiting_cannot_fix_ends_at_once() {
        let mut known = list(&[(2, "Two")]);
        known[0].leds = 0;
        for limit in [Some(Duration::from_secs(30)), None] {
            let server = FakeServer::start(known.clone(), Fault::None);
            let (error, stage) = wait_on(server, limit, &[]);
            let error = error.unwrap();
            assert!(error.starts_with("Two has no LEDs"), "{error}");
            assert_eq!((stage.milliseconds(), stage.said.len()), (0, 0));
        }
    }

    #[test]
    fn a_wait_with_no_end_lasts_for_hours_and_names_no_time() {
        let hours: Event = (7_200_000, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        });
        let server = FakeServer::start(Vec::new(), Fault::None);
        let (error, stage) = wait_on(server, None, &[hours]);
        assert_eq!(error, None);
        let ended = stage.milliseconds();
        assert!((7_200_000..=7_201_000).contains(&ended), "{ended}");
        let expected =
            "Alien Light is waiting for OpenRGB to find:\n  One\n  Two\nPress Ctrl+C to stop.";
        assert_eq!(stage.said, [expected, FOUND]);
        let late = "Waiting for devices: OpenRGB hasn't found: One, Two.";
        assert_eq!(stage.notified, [(60_000, late.to_owned())]);
    }

    #[test]
    fn only_a_wait_with_no_end_forgives_a_first_look_that_openrgb_cuts_off() {
        let mend: Event = (3_000, |stage| stage.server.set_fault(Fault::None));
        for (limit, expected) in [(Some(Duration::from_secs(30)), 0), (None, 3_000)] {
            // OpenRGB closes the connection when it's asked for its list.
            let closes = Fault::Raw(0, Vec::new());
            let server = FakeServer::start(list(&[(1, "One"), (2, "Two")]), closes);
            let (error, stage) = wait_on(server, limit, &[mend]);
            assert_eq!(error.is_some(), limit.is_some(), "{error:?}");
            assert_eq!(stage.milliseconds(), expected, "{:?}", stage.said);
            // This waits for OpenRGB itself, and never for a device.
            let connected = limit.is_none().then_some(CONNECTED);
            assert_eq!(stage.said.get(1).map(String::as_str), connected);
        }
    }

    fn back(stage: &mut Stage) {
        stage.server.come_back(list(&[(1, "One"), (2, "Two")]));
    }

    #[test]
    fn a_start_shows_what_is_missing_only_after_60_seconds() {
        let away = "Waiting for OpenRGB: Alien Light will control your lights once its server is \
                    on.";
        for (at, expected) in [(59_800, None), (60_000, None), (60_200, Some(away))] {
            let server = FakeServer::start(Vec::new(), Fault::None);
            let events: [Event; 2] = [(0, |stage| stage.server.go_away()), (at, back)];
            let (error, stage) = wait_on(server, None, &events);
            assert_eq!(error, None);
            let notified: Vec<_> = stage.notified.iter().map(|each| &*each.1).collect();
            assert_eq!(notified, Vec::from_iter(expected), "{at}");
        }
        // The error that ends it says what's missing, so this doesn't too.
        let server = FakeServer::start(Vec::new(), Fault::None);
        let (error, stage) = wait_on(server, Some(Duration::from_secs(60)), &[]);
        assert!(error.is_some());
        assert_eq!(stage.notified, []);
    }

    const GONE: &str = "OpenRGB isn't responding: Start or restart its server, and Alien Light \
                        will control your lights again.";
    const BACK: &str = "OpenRGB is back: Alien Light is controlling your lights again.";

    #[test]
    fn only_a_loss_of_30_seconds_is_shown_and_then_its_end_is_too() {
        let away: fn(&mut Stage) = |stage| stage.server.go_away();
        let shown = |events: &[Event]| {
            let (_, stage, _) = play(&[50.0; 150], Fault::None, events);
            stage.notified
        };
        let gone = |at| (at, GONE.to_owned());
        let returned = |at| (at, BACK.to_owned());
        // It's lost at 3 seconds, and tries again every 5.
        assert_eq!(shown(&[(3_000, away), (32_800, back)]), []);
        assert_eq!(shown(&[(3_000, away), (33_000, back)]), []);
        let long = [(3_000, away), (33_200, back)];
        assert_eq!(shown(&long), [gone(33_000), returned(39_000)]);
        // Each loss counts from its own start, and is shown once however long it is. A changed list
        // isn't a loss.
        let changed: fn(&mut Stage) = |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
        };
        let two = [
            (3_000, away),
            (28_800, back),
            (35_000, changed),
            (40_000, away),
        ];
        assert_eq!(shown(&two), [gone(70_000)]);
        let both = [long.as_slice(), &[(50_000, away), (130_000, back)]].concat();
        let expected = [
            gone(33_000),
            returned(39_000),
            gone(80_000),
            returned(131_000),
        ];
        assert_eq!(shown(&both), expected);
    }

    #[test]
    fn a_return_without_every_device_names_the_ones_it_waits_for() {
        let one: fn(&mut Stage) = |stage| stage.server.come_back(list(&[(1, "One")]));
        let neither: fn(&mut Stage) = |stage| stage.server.come_back(list(&[(3, "Other")]));
        let refused: fn(&mut Stage) = |stage| {
            back(stage);
            stage.server.set_fault(Fault::Refused {
                device: 1,
                kind: 1050,
                status: 5,
            });
        };
        for (returns, waits_for) in [(one, "Two"), (neither, "One, Two"), (refused, "One")] {
            let events: [Event; 2] = [(3_000, |stage| stage.server.go_away()), (35_000, returns)];
            let (_, stage, _) = play(&[50.0; 45], Fault::None, &events);
            let text = format!("OpenRGB is back: Alien Light is still waiting for: {waits_for}.");
            assert_eq!(stage.notified, [(33_000, GONE.to_owned()), (39_000, text)]);
        }
    }

    #[test]
    fn stopping_shows_nothing_even_as_openrgb_comes_back() {
        // It connects again at 38 seconds, and is stopped before the list settles.
        let stop: Event = (38_400, |stage| stage.stop.store(true, Ordering::SeqCst));
        let events: [Event; 3] = [
            (3_000, |stage| stage.server.go_away()),
            (35_000, back),
            stop,
        ];
        let (_, stage, _) = play(&[50.0; 60], Fault::None, &events);
        assert_eq!(stage.said.last().unwrap(), "OpenRGB is back.");
        assert_eq!(stage.notified, [(33_000, GONE.to_owned())]);
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_or_missing_notifier_does_not_hold_up_the_colours() {
        let hung: Event = (0, |stage| {
            let program = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/hung-notify-send.sh");
            stage.terminal.notifier = Notifier(Some(program));
        });
        let missing: Event = (0, |stage| {
            stage.terminal.notifier = Notifier(Some("no-such"))
        });
        let away: Event = (3_000, |stage| stage.server.go_away());
        for (notifier, hangs) in [(hung, true), (missing, false)] {
            let started = Instant::now();
            let (_, stage, _) = play(&[50.0; 45], Fault::None, &[notifier, away, (35_000, back)]);
            let sent: Vec<_> = colours_to(&stage, 1).iter().map(|sent| sent.0).collect();
            assert_eq!(sent, [0, 1_000, 39_000, 40_000, 45_000, 45_000]);
            // It's given up on, so hung ones can't pile up, and nothing is left, even as a zombie.
            let children = ["--ppid", &std::process::id().to_string(), "-o", "comm="];
            let children = || std::process::Command::new("ps").args(children).output();
            while children().unwrap().stdout != b"ps\n" {
                assert!(started.elapsed() < PATIENCE * 2, "it's still there");
            }
            let took = started.elapsed();
            assert!(!hangs || took >= crate::notify::LIMIT, "{took:?}");
        }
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
        assert_eq!(counts, "Colour updates sent:\n  4  One\n  4  Two\n");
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
        let two = colours_to(&stage, 2);
        assert!(
            two.iter().any(|sent| (1_001..6_000).contains(&sent.0)),
            "{two:?}"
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
        assert_eq!(counts, "Colour updates sent:\n  7  One\n  7  Two\n");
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
        assert!(
            changed.starts_with("OpenRGB's devices changed"),
            "{changed}"
        );
        let closed = "Alien Light lost OpenRGB: the connection closed early. Check its server is \
                      running. Reconnecting automatically.";
        assert_eq!(lost, closed);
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
            let last = "OpenRGB is away, so these devices couldn't be set to blue:\n  One\n  Two";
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
        // Its second waits until the time is up, because Two could still turn up.
        assert_eq!(stage.sent[8..], [(8_400, 4, IDLE)]);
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
        let changed = "OpenRGB's devices changed. Checking them again.";
        let missing = "Two has gone missing from OpenRGB. Waiting for it to come back.";
        let back = "Two is back.";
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
        assert!(
            stage.said[0].starts_with("OpenRGB's devices changed"),
            "{:?}",
            stage.said
        );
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
            (refused(1050, 5), "refused to change One", true),
            (refused(1100, 5), "refused to change One", true),
            (refused(1050, 4), "devices changed", false),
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
            assert!(
                counts.starts_with("Colour updates sent:\n  0  One\n"),
                "{counts}"
            );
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
        let left = "OpenRGB is away, so these devices couldn't be set to blue:\n  One";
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
    fn waking_sets_the_devices_up_at_once_and_after_one_rescan_10_seconds_later() {
        let (_, stage, _) = play(&[50.0; 40], Fault::None, &[(6_000, sleep)]);
        // Each time, both devices get their mode and colour, and then the repeat a second later.
        // The list's news takes a turn to arrive, and then the list has to settle.
        let turns = [(0, [1, 2]), (6_000, [1, 2]), (17_200, [4, 5])];
        for (sent, (at, ids)) in stage.sent.chunks(6).zip(turns) {
            assert_eq!(set_ups(&sent[..4]), ids.map(|id| (at, id, BUSY)));
            assert_eq!(sent[4..], ids.map(|id| (at + 1_000, id, BUSY)));
        }
        assert_eq!(stage.sent[18..], [4, 5, 4, 5].map(|id| (40_000, id, IDLE)));
        assert_eq!(
            (stage.rescans, stage.said),
            (vec![16_000], vec![ASKED.to_owned()])
        );
        assert_eq!(stage.server.connections(), 1);
    }

    /// Makes the PC sleep.
    fn sleep(stage: &mut Stage) {
        stage.asleep = stage
            .asleep
            .map(|time| time.saturating_add(Duration::from_hours(8)));
    }

    #[test]
    fn each_sleep_gets_its_own_rescan_unless_the_next_comes_first() {
        for (sleeps, rescans) in [
            // The rescans are far enough apart for a loss to be shown, and neither is one.
            ([6_000, 40_000], &[16_000, 50_000][..]),
            ([6_000, 9_000], &[19_000]),
        ] {
            let events = sleeps.map(|at| (at, sleep as fn(&mut Stage)));
            let (_, stage, _) = play(&[50.0; 60], Fault::None, &events);
            assert_eq!(stage.rescans, rescans, "{sleeps:?}");
            assert_eq!(stage.notified, [], "{sleeps:?}");
        }
    }

    #[test]
    fn the_devices_are_set_up_again_even_if_openrgb_does_not_rescan() {
        let refused = Fault::Refused {
            device: 0,
            kind: 140,
            status: 5,
        };
        for fault in [refused, Fault::Ignored(140)] {
            let (_, stage, _) = play(&[50.0; 40], fault.clone(), &[(6_000, sleep)]);
            // No news of a change comes, so only the list's own second holds it back.
            let again = [1, 2].map(|id| (17_000, id, BUSY));
            assert_eq!(set_ups(&stage.sent[12..16]), again, "{fault:?}");
            let repeats = [1, 2].map(|id| (18_000, id, BUSY));
            assert_eq!(stage.sent[16..18], repeats, "{fault:?}");
            let once = (vec![16_000], vec![ASKED.to_owned()]);
            assert_eq!((stage.rescans, stage.said), once, "{fault:?}");
        }
    }

    #[test]
    fn a_connection_lost_to_a_rescan_does_not_bring_another() {
        let quick: Event = (0, |stage| stage.quick = Duration::from_millis(100));
        for fault in [Fault::Silent(140), Fault::Raw(140, Vec::new())] {
            let (_, stage, _) = play(&[50.0; 40], fault.clone(), &[quick, (6_000, sleep)]);
            assert_eq!(stage.rescans, [16_000], "{fault:?}");
            assert_eq!(stage.server.connections(), 2, "{fault:?}");
            let again = set_ups(&stage.sent[12..16]);
            assert_eq!([again[0].1, again[1].1], [4, 5], "{fault:?}");
            assert!(again[0].0 < 20_000, "{fault:?}: {again:?}");
        }
    }

    #[test]
    fn a_rescan_that_is_due_while_openrgb_is_away_waits_for_it() {
        let away: Event = (8_000, |stage| stage.server.go_away());
        let back: Event = (20_500, |stage| {
            stage.server.come_back(list(&[(1, "One"), (2, "Two")]));
        });
        let events = [(6_000, sleep as fn(&mut Stage)), away, back];
        let (_, stage, _) = play(&[50.0; 40], Fault::None, &events);
        // It tries again every 5 seconds from when it lost OpenRGB, and asks in the same turn.
        assert_eq!(stage.rescans, [23_200], "{:?}", stage.said);
        let again = [3, 4].map(|id| (24_400, id, BUSY));
        assert_eq!(set_ups(&stage.sent[12..16]), again);
        assert_eq!(stage.said[1..], [ASKED, "OpenRGB is back."]);
    }

    #[test]
    fn stopping_during_a_rescan_leaves_the_devices_blue_in_the_usual_time() {
        fn find(stage: &mut Stage) {
            let known = list(&[(4, "One"), (5, "Two"), (6, "Other")]);
            stage.server.set_devices(known);
        }
        let stop: fn(&mut Stage) = |stage| stage.stop.store(true, Ordering::SeqCst);
        // It's asked at 12 seconds. The list then never stays the same for a second.
        let finds = [12_800, 13_600, 14_400, 15_200].map(|at| (at, find as fn(&mut Stage)));
        let slept: Event = (2_000, sleep);
        for (at, last) in [(12_200, 13_400), (13_400, 14_600)] {
            let events = [[slept, (at, stop)].as_slice(), &finds].concat();
            let (_, stage, _) = play(&[50.0; 30], Fault::None, &events);
            let blue = [4, 5].map(|id| (last, id, IDLE));
            assert_eq!(set_ups(&stage.sent[12..16]), blue, "{at}");
            assert_eq!(stage.sent[16..], blue, "{at}");
            assert_eq!(stage.said, [ASKED], "{at}");
        }

        // The list has been empty for so long that it was read, and no device is there to stop.
        let empty: Event = (12_200, |stage| stage.server.set_devices(Vec::new()));
        let early: Event = (13_400, stop);
        let events = [slept, empty, early, (14_000, find)];
        let (_, stage, _) = play(&[50.0; 30], Fault::None, &events);
        let blue = [4, 5].map(|id| (14_600, id, IDLE));
        assert_eq!(set_ups(&stage.sent[12..16]), blue, "{:?}", stage.said);

        // One that comes due while it waits for a changed list isn't asked for.
        let change: Event = (11_400, |stage| {
            stage.server.set_devices(list(&[(1, "One"), (2, "Two")]));
            stage.stop.store(true, Ordering::SeqCst);
        });
        let (_, stage, _) = play(&[50.0; 30], Fault::None, &[slept, change]);
        // Its blue is sent after the rescan would have been.
        assert_eq!((stage.sent[12].0, stage.rescans), (12_400, vec![]));
    }

    #[test]
    fn no_rescan_is_asked_for_once_ctrl_c_is_pressed() {
        // It's pressed in the same pause that the rescan falls due.
        let stop: Event = (12_000, |stage| stage.stop.store(true, Ordering::SeqCst));
        let (ended, stage, _) = play(&[50.0; 30], Fault::None, &[(2_000, sleep), stop]);
        assert_eq!(stage.rescans, [0; 0]);
        // So the devices keep their IDs, and get both blues at once.
        assert_eq!(stage.sent[12..], [1, 2, 1, 2].map(|id| (12_000, id, IDLE)));
        assert_eq!((ended, stage.said), (Ok(()), vec![]));

        // It's pressed just after `pause` has looked, so the client is the one that notices.
        let mut run = start();
        run.show(0.5);
        run.update().unwrap();
        run.stop.store(true, Ordering::SeqCst);
        run.rescan().unwrap();
        assert_eq!(run.outside.server.rescans().len(), 0);
        run.leave_idle().unwrap();
        run.outside.note();
        assert_eq!(run.outside.sent[2..], [(0, 1, IDLE); 2]);
        assert_eq!(run.outside.said, [""; 0]);
    }

    #[test]
    fn only_the_last_blue_gets_the_short_time_limit() {
        let stop_slowly = |stage: &mut Stage| {
            stage.quick = Duration::from_millis(100);
            let slow = Fault::Slow(Duration::from_millis(500));
            stage.server.set_fault(slow);
            stage.stop.store(true, Ordering::SeqCst);
        };
        let (ended, stage, _) = play(&[50.0; 20], Fault::None, &[(2_000, stop_slowly)]);
        assert_eq!(ended, Ok(()));
        // Each gets its first blue. The second to One takes too long, so Two's is never sent.
        let blues = stage.sent[stage.sent.len() - 3..].iter();
        let blues: Vec<_> = blues.map(|&(_, id, colour)| (id, colour)).collect();
        assert_eq!(blues, [1, 2, 1].map(|id| (id, IDLE)));
        assert_eq!(stage.said, [""; 0]);
    }

    /// A run that follows One, before its first turn.
    fn start() -> Run<Stage> {
        let server = FakeServer::start(list(&[(1, "One")]), Fault::None);
        let mut client = Client::connect(server.port(), Duration::from_secs(10)).unwrap();
        let found = client.devices().unwrap();
        let stage = Stage::new(server, &[], false);
        Run::new(client, Plan::named(&found), &found, stage, Arc::default())
    }

    #[test]
    fn only_more_than_2_seconds_of_sleep_counts() {
        let mut run = start();
        let start = run.outside.asleep.unwrap();
        // It's rounded, so it can move this far by itself. A reading that fails isn't a sleep, and
        // nor is the next one that works.
        for asleep in [Some(start + super::ASLEEP), None, Some(start)] {
            run.outside.asleep = asleep;
            run.pause().unwrap();
            assert_eq!(run.awake_at, None, "{asleep:?}");
        }
        run.outside.asleep = Some(start + Duration::from_secs(3));
        run.pause().unwrap();
        assert_eq!(run.awake_at, Some(run.outside.now + super::AWAKE));
    }

    #[test]
    fn a_pause_does_not_wait_through_a_lost_connection() {
        // A closed connection ends a wait at once, so the program would never rest.
        let mut run = start();
        for (link, connected) in [(Link::Ready, true), (Link::Lost, false)] {
            run.link = link;
            run.pause().unwrap();
            assert_eq!(run.outside.connected, connected, "{link:?}");
        }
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
        assert_eq!(counts, "Colour updates sent:\n  4  One\n  4  Two\n");

        let leave = |stage: &mut Stage| stage.server.go_away();
        let (ended, stage, counts) = play(&[50.0; 4], Fault::None, &[(2_000, leave)]);
        assert_eq!(ended, Ok(()));
        assert_eq!((stage.now.as_secs(), stage.sent.len()), (4, 6));
        let last = "OpenRGB is away, so these devices couldn't be set to blue:\n  One\n  Two";
        assert_eq!(stage.said.last().unwrap(), last);
        assert_eq!(counts, "Colour updates sent:\n  2  One\n  2  Two\n");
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
        let expected = "Colour updates sent:\n  4  RAM (1 of 2)\n  4  RAM (2 of 2)\n";
        assert_eq!(counts, expected);
        assert!(stage.said.is_empty(), "{:?}", stage.said);

        let leave: Event = (2_000, |stage| stage.server.go_away());
        let (stage, _) = play_to_ram(&PAIR, &[50.0; 3], Fault::None, &[leave]);
        let left = "OpenRGB is away, so these devices couldn't be set to blue:\n  RAM (1 of 2)\n  \
                    RAM (2 of 2)";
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
        let changed = "OpenRGB's devices changed. Checking them again.";
        let missing = "RAM (2 of 2) has gone missing from OpenRGB. Waiting for it to come back.";
        let back = "RAM (2 of 3) is back.";
        assert_eq!(stage.said, [changed, missing, changed, changed, back]);
        let expected =
            "Colour updates sent:\n  10  RAM (1 of 3)\n   6  RAM (2 of 3)\n   4  RAM (3 of 3)\n";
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
        assert!(counts.contains(" 0  RAM (1 of 2)\n"), "{counts}");
        let refused = "OpenRGB refused to change RAM (1 of 2). Trying again every 5 seconds.";
        assert_eq!(stage.said[0], refused);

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
        let left = "These devices couldn't be set to blue:\n  RAM (2 of 2)";
        assert_eq!(stage.said.last().unwrap(), left);
    }

    /// The low device's location, the high one's, and that of one that's in no layout.
    const LOW: &str = "bus 1, 0x19";
    const HIGH: &str = "bus 2, 0x1a";
    const OTHER: &str = "bus 2, 0x1ab";

    /// A device named RAM with this many LEDs in one zone.
    fn ram(id: u32, location: &str, leds: u16) -> Device {
        Device {
            id,
            name: "RAM".to_owned(),
            location: location.to_owned(),
            zones: vec![Zone {
                name: "Stick".to_owned(),
                leds: leds.into(),
                ..Zone::default()
            }],
            leds,
            ..sample_devices().remove(0)
        }
    }

    /// One LED of the device that has this piece in its location, at this height.
    fn part(piece: &str, led: u32, height: f64) -> Part {
        Part {
            number: 1,
            label: String::new(),
            target: Target {
                asker: &ASKER,
                device: "RAM".to_owned(),
                location: Some(piece.to_owned()),
                zone: "Stick".to_owned(),
                leds: Leds::parse(&led.to_string()).unwrap(),
            },
            places: vec![[0.0, 0.0, height]],
        }
    }

    /// Plays loads to a layout with two LEDs low down on one device and two high up on another. At
    /// half load, the low two are red, the high two are blue, and an LED in no part is purple.
    fn play_layout(
        known: &[Device],
        loads: &[f32],
        fault: Fault,
        events: &[Event],
    ) -> (Stage, String) {
        // The high device's piece is its whole location, which is also a piece of the other one's.
        let parts = vec![
            part("0x19", 0, 0.0),
            part(HIGH, 0, 300.0),
            part("bus 1", 1, 100.0),
            part(HIGH, 1, 400.0),
        ];
        let plan = |found: &[_]| Plan::laid_out(parts, None, found).unwrap();
        let (ended, stage, counts) = play_plan(known.to_vec(), plan, loads, fault, events, true);
        assert_eq!(ended, Ok(()));
        // Nothing goes to a device that the layout doesn't name, which is the third in each list.
        // A rescan gives the three the next IDs.
        let mut ids = stage.sent.iter().map(|sent| sent.1);
        assert!(ids.all(|id| id % 3 != 0), "{:?}", stage.sent);
        (stage, counts)
    }

    fn pair() -> [Device; 3] {
        [ram(1, LOW, 2), ram(2, HIGH, 2), ram(3, OTHER, 2)]
    }

    /// The same devices, where the first two have each other's IDs and places.
    fn swapped() -> Vec<Device> {
        vec![ram(1, HIGH, 2), ram(3, OTHER, 2), ram(2, LOW, 2)]
    }

    /// The colours of all the LEDs that were sent to one device, and when.
    fn leds_to(stage: &Stage, id: u32) -> Vec<(u64, Vec<Option<[u8; 3]>>)> {
        let sent = stage.sent.iter().zip(stage.server.changes());
        let sent = sent.filter(|(_, change)| change.device == id);
        let sent = sent.filter_map(|(sent, change)| Some((sent.0, change.colours?)));
        sent.map(|(at, colours)| (at, colours.into_iter().map(Some).collect()))
            .collect()
    }

    fn times_to(stage: &Stage, id: u32) -> Vec<u64> {
        leds_to(stage, id).iter().map(|sent| sent.0).collect()
    }

    #[test]
    fn a_layout_sends_each_device_one_set_of_colours_and_nothing_to_others() {
        let known = [ram(1, LOW, 3), ram(2, HIGH, 2), ram(3, OTHER, 2)];
        let (stage, counts) = play_layout(&known, &[50.0; 3], Fault::None, &[]);
        let low = |at| (at, vec![FULL, FULL, BUSY]);
        let high = |at| (at, vec![IDLE; 2]);
        let blue = (3_000, vec![IDLE; 3]);
        let expected = [low(0), low(1_000), blue.clone(), blue];
        assert_eq!(leds_to(&stage, 1), expected);
        let expected = [high(0), high(1_000), high(3_000), high(3_000)];
        assert_eq!(leds_to(&stage, 2), expected);
        let expected = "Colour updates sent:\n  4  RAM (0x19)\n  4  RAM (bus 2, 0x1a)\n";
        assert_eq!(counts, expected);
        assert!(stage.said.is_empty(), "{:?}", stage.said);
    }

    #[test]
    fn stopping_waits_for_a_missing_device_without_repeating_a_refused_blue() {
        let lose_two: Event = (2_000, |stage| {
            stage.server.set_devices(list(&[(1, "One")]));
        });
        let stop: Event = (5_000, |stage| {
            stage.server.set_fault(refuse(1050));
            stage.stop.store(true, Ordering::SeqCst);
        });
        let (_, stage, _) = play(&[50.0; 10], Fault::None, &[lose_two, stop]);
        assert_eq!(stage.milliseconds(), 6_200);
        let blue: Vec<_> = stage.sent.iter().filter(|sent| sent.2 == IDLE).collect();
        assert_eq!(blue, [&(5_000, 1, IDLE)]);
        let left = "These devices couldn't be set to blue:\n  One\n  Two";
        assert_eq!(stage.said.last().unwrap(), left);
    }

    #[test]
    fn a_layout_gets_a_rescan_after_a_sleep_too() {
        let (stage, _) = play_layout(&pair(), &[50.0; 40], Fault::None, &[(6_000, sleep)]);
        assert_eq!(stage.rescans, [16_000]);
        // The low device is red and the high one blue, whatever their new IDs are.
        for (id, colour) in [(4, FULL), (5, IDLE)] {
            let sent = leds_to(&stage, id);
            let expected = [17_200, 18_200].map(|at| (at, vec![colour; 2]));
            assert_eq!(sent[..2], expected, "{id}");
        }
    }

    #[test]
    fn a_part_lights_its_own_leds_in_the_zone_it_names() {
        let mut known = ram(1, LOW, 5);
        let zone = |name: &str, leds| Zone {
            name: name.to_owned(),
            leds,
            ..Zone::default()
        };
        known.zones = vec![zone("Ring", 2), zone("Bar", 3)];
        // Two LEDs each, in another order than the device has them.
        let place = |zone: &str, leds: &str, heights: [f64; 2]| {
            let mut part = part("0x19", 0, 0.0);
            part.target.zone = zone.to_owned();
            part.target.leds = Leds::parse(leds).unwrap();
            part.places = heights.map(|z| [0.0, 0.0, z]).to_vec();
            part
        };
        let parts = vec![
            place("Bar", "1-2", [0.0, 200.0]),
            place("Ring", "0-1", [400.0, 0.0]),
        ];
        let plan = |found: &[_]| Plan::laid_out(parts, None, found).unwrap();
        let (_, stage, _) = play_plan(vec![known], plan, &[50.0], Fault::None, &[], true);
        // The bar's first LED is in no part, so it shows the whole load's colour.
        let expected = vec![IDLE, FULL, BUSY, FULL, BUSY];
        assert_eq!(leds_to(&stage, 1)[0], (0, expected));
    }

    #[test]
    fn a_sweep_sends_each_leds_colour_along_the_path() {
        // The low device's LEDs are 100 mm apart, and so are the high one's, 200 mm further up.
        let ends = [("0x19", 0.0), (HIGH, 200.0)];
        let place = |led, piece, z| Part {
            places: vec![[f64::from(led) * 100.0, 0.0, z]],
            ..part(piece, led, z)
        };
        let parts = || ends.map(|(piece, z)| [place(0, piece, z), place(1, piece, z)]);
        let known = [ram(1, LOW, 3), ram(2, HIGH, 2), ram(3, OTHER, 2)];
        // They're at 0, 0.25, 0.75, and 1 along the path. At a quarter of the load, that puts the
        // low two at 0.75 and 0.25 along the line of colours.
        let (first, second) = ([0xd0, 0x20, 0x9d], [0x65, 0x3e, 0xff]);
        for (direction, low) in [
            (Direction::X, [first, second]),
            (Direction::MinusX, [second, first]),
        ] {
            let parts = parts().into_iter().flatten().collect();
            let plan = |found: &[_]| Plan::laid_out(parts, Some(direction), found).unwrap();
            let (_, stage, _) = play_plan(known.to_vec(), plan, &[27.5], Fault::None, &[], true);
            // An LED in no part shows the whole load's colour, which is also at 0.25.
            let expected = [low[0], low[1], second].map(Some).to_vec();
            assert_eq!(leds_to(&stage, 1)[0], (0, expected));
            assert_eq!(leds_to(&stage, 2)[0], (0, vec![IDLE; 2]));
            assert_eq!(leds_to(&stage, 3), []);
        }
    }

    #[test]
    fn a_rise_and_fall_keeps_to_the_limit_and_repeats_each_devices_settled_colours() {
        let loads = [[0.0; 3].as_slice(), &[95.0; 9], &[0.0; 12]].concat();
        let (stage, _) = play_layout(&pair(), &loads, Fault::None, &[]);
        let mut settled = Vec::new();
        for id in [1, 2] {
            let mut sent = leds_to(&stage, id);
            let blue = (24_000, vec![IDLE; 2]);
            assert_eq!(sent.split_off(sent.len() - 2), [blue.clone(), blue]);
            assert!(
                sent.windows(2).all(|two| two[1].0 - two[0].0 >= 200),
                "{sent:?}"
            );
            // Only a repeat is the same as the one before. It comes a second later, even while the
            // other device's colours still change.
            let repeats = sent.windows(2).filter(|two| two[0].1 == two[1].1);
            let repeats: Vec<_> = repeats.collect();
            assert!(
                repeats.iter().all(|two| two[1].0 - two[0].0 == 1_000),
                "{repeats:?}"
            );
            let colours = repeats.iter().map(|two| two[0].1.clone());
            let expected = [IDLE, FULL, IDLE].map(|colour| vec![colour; 2]);
            assert_eq!(colours.collect::<Vec<_>>(), expected);
            assert_eq!(sent.last().unwrap().1, [IDLE; 2]);
            assert!(sent.len() > 12, "{sent:?}");
            settled.push(repeats.iter().map(|two| two[0].0).collect::<Vec<_>>());

            let mut changes = stage.server.changes();
            changes.retain(|change| change.device == id);
            let gaps = changes.windows(2).map(|two| two[1].at - two[0].at);
            let least = gaps.min().unwrap();
            assert!(least >= Duration::from_millis(200), "{least:?}");
        }
        // The low device is red first, and the high one is blue first.
        assert!(settled[0][1] + 800 <= settled[1][1], "{settled:?}");
        assert!(settled[1][2] + 800 <= settled[0][2], "{settled:?}");
    }

    #[test]
    fn an_update_that_leaves_a_device_the_same_does_not_clear_its_failed_repeat() {
        let refused: Event = (500, |stage| stage.server.set_fault(refuse(1050)));
        let mend: Event = (1_200, |stage| stage.server.set_fault(Fault::None));
        let rescan: Event = (9_000, |stage| stage.server.set_devices(swapped()));
        let loads = [[0.0; 2].as_slice(), &[50.0; 11]].concat();
        let (stage, _) = play_layout(&swapped(), &loads, Fault::None, &[refused, mend, rescan]);
        // Only the low device's colours change after the first second.
        assert!(times_to(&stage, 2).len() > 8, "{:?}", stage.sent);
        assert_eq!(times_to(&stage, 1), [0, 1_000, 10_000, 13_000, 13_000]);
    }

    #[test]
    fn devices_that_share_a_name_keep_their_own_colours_after_a_swap_and_a_restart() {
        // Each takes the other's ID and place, and then a restart swaps them back.
        let swap: Event = (3_000, |stage| stage.server.set_devices(swapped()));
        let leave: Event = (7_000, |stage| stage.server.go_away());
        let back: Event = (8_000, |stage| stage.server.come_back(pair().to_vec()));
        let events = [swap, leave, back];
        let (stage, _) = play_layout(&pair(), &[50.0; 16], Fault::None, &events);
        let sent = |id| {
            let mut sent = leds_to(&stage, id);
            sent.retain(|sent| sent.0 < 16_000);
            sent
        };
        let turns = |colours: [_; 3]| {
            let turns = [0, 5_000, 13_000].into_iter().zip(colours);
            let turns = turns.flat_map(|(at, colour)| [at, at + 1_000].map(|at| (at, colour)));
            let turns = turns.map(|(at, colour)| (at, vec![colour; 2]));
            turns.collect::<Vec<_>>()
        };
        assert_eq!(sent(1), turns([FULL, IDLE, FULL]));
        assert_eq!(sent(2), turns([IDLE, FULL, IDLE]));
    }

    #[test]
    fn what_is_known_about_one_device_does_not_spread_to_the_other() {
        // The low device's mode is refused, and the list swaps the two.
        let swap: Event = (6_000, |stage| {
            let [low, high, other] = pair();
            stage.server.set_devices(vec![high, low, other]);
        });
        let leave: Event = (12_000, |stage| stage.server.go_away());
        let (stage, _) = play_layout(&pair(), &[50.0; 12], refuse(1100), &[swap, leave]);
        let low = stage.sent.iter().filter(|sent| sent.1 == 1);
        let low: Vec<_> = low.copied().collect();
        assert_eq!(low, [0, 5_000, 10_000].map(|at| (at, 1, None)));
        assert_eq!(times_to(&stage, 2), [0, 1_000, 7_000, 8_000]);
        let left =
            "OpenRGB is away, so these devices couldn't be set to blue:\n  RAM (bus 2, 0x1a)";
        assert_eq!(stage.said.last().unwrap(), left);
    }

    /// Lists these devices instead of the low one, beside the other two.
    fn instead(stage: &Stage, low: Vec<Device>) {
        let [_, high, other] = pair();
        stage.server.set_devices([low, vec![high, other]].concat());
    }

    /// Checks that the low device is left out after `event` until it's back, and that `news` says
    /// so. Stopping before then leaves it blue only if it's `sure` which device it is.
    #[track_caller]
    fn check_left_out(event: fn(&mut Stage), news: &str, sure: bool) {
        // It comes back with one more LED, which shows the whole load's colour.
        let back: Event = (7_000, |stage| instead(stage, vec![ram(1, LOW, 3)]));
        let events = [(2_000, event), back];
        let (stage, _) = play_layout(&pair(), &[50.0; 14], Fault::None, &events);
        let changed = "OpenRGB's devices changed. Checking them again.";
        let follows = "RAM (0x19) is back.";
        assert_eq!(stage.said, [changed, news, changed, follows]);
        assert_eq!(times_to(&stage, 1)[..2], [0, 1_000]);
        let returned = (10_000, vec![FULL, FULL, BUSY]);
        assert_eq!(leds_to(&stage, 1)[2], returned);
        // The rest go on, and the scale is still the whole layout's.
        let high = [0, 1_000, 5_000, 6_000, 10_000, 11_000].map(|at| (at, vec![IDLE; 2]));
        assert_eq!(leds_to(&stage, 2)[..6], high);

        let (stage, _) = play_layout(&pair(), &[50.0; 7], Fault::None, &[(2_000, event)]);
        let blue = [(7_000, IDLE.unwrap()); 2];
        let expected = if sure { &blue[..] } else { &[] };
        assert_eq!(colours_to(&stage, 1)[2..], *expected);
        let left = "These devices couldn't be set to blue:\n  RAM (0x19)";
        assert_eq!(stage.said.last().unwrap() == left, !sure);
    }

    #[test]
    fn a_device_that_is_gone_is_left_out() {
        let gone = |stage: &mut Stage| instead(stage, Vec::new());
        let news = "RAM (0x19) has gone missing from OpenRGB. Waiting for it to come back.";
        check_left_out(gone, news, false);
    }

    const UNFIT: &str = "Can't light RAM (0x19): the layout's LEDs for it can't all be found on it \
                         now. Checking again when OpenRGB's devices change.";

    #[test]
    fn a_device_with_too_few_leds_is_left_out_and_still_left_blue() {
        let short = |stage: &mut Stage| instead(stage, vec![ram(1, LOW, 1)]);
        check_left_out(short, UNFIT, true);
    }

    #[test]
    fn a_device_without_the_zone_is_left_out_and_still_left_blue() {
        let renamed = |stage: &mut Stage| {
            let mut low = ram(1, LOW, 2);
            low.zones[0].name = "Bar".to_owned();
            instead(stage, vec![low]);
        };
        check_left_out(renamed, UNFIT, true);
    }

    #[test]
    fn a_device_that_cannot_be_told_apart_is_left_out() {
        let twin = |stage: &mut Stage| {
            instead(stage, vec![ram(1, LOW, 2), ram(4, "bus 1, 0x19b", 2)]);
        };
        let news = "Can't light RAM (0x19): it can't be told apart from another device now. \
                    Checking again when OpenRGB's devices change.";
        check_left_out(twin, news, false);
    }

    #[test]
    fn a_device_whose_parts_point_to_different_ones_is_left_out() {
        let split = |stage: &mut Stage| {
            let devices = vec![ram(1, "bus 3, 0x19", 2), ram(4, "bus 1, 0x20", 2)];
            instead(stage, devices);
        };
        let news = "Can't light RAM (0x19): its parts in the layout point to different devices \
                    now. Checking again when OpenRGB's devices change.";
        check_left_out(split, news, false);
    }

    #[test]
    fn a_device_is_never_taken_to_be_one_that_was_listed_beside_it() {
        // Without the high device, its piece fits only the other one, which nothing may change.
        let gone: Event = (2_000, |stage| {
            let devices = vec![ram(1, LOW, 2), ram(3, OTHER, 2)];
            stage.server.set_devices(devices);
        });
        let (stage, _) = play_layout(&pair(), &[50.0; 7], Fault::None, &[gone]);
        let missing = "RAM (bus 2, 0x1a) has gone missing from OpenRGB.";
        assert!(stage.said[1].starts_with(missing), "{:?}", stage.said);
        let left = "These devices couldn't be set to blue:\n  RAM (bus 2, 0x1a)";
        assert_eq!(stage.said.last().unwrap(), left);

        // Both move to where their pieces fit one device, so neither gets it.
        let merge: Event = (2_000, |stage| {
            let place = format!("bus 1, 0x19, {HIGH}");
            stage.server.set_devices(vec![ram(4, &place, 2)]);
        });
        let (stage, _) = play_layout(&pair(), &[50.0; 7], Fault::None, &[merge]);
        assert_eq!(leds_to(&stage, 4), []);
        let unclear = stage.said.iter().filter(|said| said.contains("told apart"));
        assert_eq!(unclear.count(), 2, "{:?}", stage.said);
    }

    #[test]
    fn a_label_uses_the_layouts_piece_of_a_location_unless_it_is_not_enough() {
        let labels = |parts: Vec<Part>, known: Vec<Device>, events: &[Event]| {
            let plan = |found: &[_]| Plan::laid_out(parts, None, found).unwrap();
            let (_, stage, counts) = play_plan(known, plan, &[50.0; 3], Fault::None, events, true);
            let labels = counts.lines().skip(1).map(|line| line[5..].to_owned());
            (stage, labels.collect::<Vec<_>>())
        };
        let nameless = |led| {
            let mut part = part("", led, 0.0);
            part.target.location = None;
            part
        };
        // A second device with the name turns up, and only the location tells them apart.
        let twin: Event = (1_200, |stage| {
            let devices = vec![ram(1, LOW, 2), ram(2, HIGH, 2)];
            stage.server.set_devices(devices);
        });
        for (second, label) in [
            (part("0x19", 1, 9.0), "RAM (0x19)"),
            (nameless(1), "RAM (bus 1, 0x19)"),
        ] {
            let parts = vec![nameless(0), second];
            let (stage, found) = labels(parts, vec![ram(1, LOW, 2)], &[twin]);
            assert_eq!(found, [label], "{:?}", stage.said);
        }

        // Another device's whole name is what the first one's label would be.
        let mut known = pair().to_vec();
        known[2].name = "RAM (0x19)".to_owned();
        let mut other = nameless(0);
        other.target.device = "RAM (0x19)".to_owned();
        let (_, found) = labels(vec![part("0x19", 0, 9.0), other], known, &[]);
        assert_eq!(found, ["RAM (bus 1, 0x19)", "RAM (0x19) (bus 2, 0x1ab)"]);
    }
}
