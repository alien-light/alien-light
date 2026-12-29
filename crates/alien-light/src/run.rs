//! `alien-light run --device`, which makes devices follow the load through OpenRGB.
//!
//! It changes only the devices named, and leaves them in the idle colour when it stops.

use std::{
    io::{self, Write},
    iter,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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

/// Makes the named devices follow the load until someone stops the program, then prints how many
/// colour updates each one got.
pub(crate) fn run(port: u16, names: &[&String], mut out: impl Write) -> Result<io::Result<()>> {
    let mut client = Client::connect(port, PATIENCE).map_err(explain)?;
    let found = client.devices().map_err(explain)?;
    let chosen = choose(&found, names)?;
    let mut meter = Meter::start()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    // On Linux, this also covers closing the terminal, and being asked to end. On Windows, it
    // covers Ctrl+C and Ctrl+Break. Closing the window there can end the program first.
    ctrlc::set_handler(move || stopping.store(true, Ordering::SeqCst))
        .context("Ctrl+C can't be handled, so nothing has changed. Start this again.")?;
    // The list can have changed since the names were checked.
    client.wait(Duration::ZERO).map_err(explain)?;

    let mut run = Run::new(client, chosen);
    let start = Instant::now();
    let loads = iter::repeat_with(|| meter.read());
    let ended = run.until_stopped(loads, &stop, UPDATE_GAP, || start.elapsed());
    let printed = out
        .write_all(run.counts().as_bytes())
        .and_then(|()| out.flush());
    ended.map_err(explain)?;
    Ok(printed)
}

/// Finds the device with each name, and checks that every one can be used.
fn choose<'a>(found: &'a [Device], names: &[&String]) -> Result<Vec<&'a Device>> {
    if found.is_empty() {
        bail!(NONE_FOUND);
    }
    let list = || {
        let names = found.iter().map(|device| clean(&device.name));
        format!(
            "OpenRGB has found:\n  {}",
            names.collect::<Vec<_>>().join("\n  ")
        )
    };
    if names.is_empty() {
        bail!(
            "No device is named, so nothing has changed. Name each one to change with --device. {}",
            list()
        );
    }
    let mut chosen: Vec<&Device> = Vec::new();
    for name in names {
        let matching: Vec<_> = found.iter().filter(|each| each.name == **name).collect();
        let name = clean(name);
        let device = match *matching.as_slice() {
            [device] => device,
            [] => bail!(
                "No device is named {name}, so nothing has changed. Use a name exactly as it's \
                 listed. {}",
                list()
            ),
            _ => bail!(
                "{} devices are named {name}, so nothing has changed. Alien Light can't tell them \
                 apart yet, so leave that name out.",
                matching.len()
            ),
        };
        if device.led_count == 0 {
            bail!(
                "{name} has no LEDs, so nothing has changed. Set how many it has in OpenRGB, or \
                 leave it out."
            );
        }
        if !device.takes_led_colours {
            bail!(
                "{name} has no mode that Alien Light can set each LED's colour in, so nothing has \
                 changed. Leave it out."
            );
        }
        if chosen.iter().all(|other| other.id != device.id) {
            chosen.push(device);
        }
    }
    Ok(chosen)
}

/// A device that follows the load.
struct Follower<'a> {
    device: &'a Device,
    /// Whether it's in its per-LED mode, so it can take a colour.
    ready: bool,
    /// How many colour updates OpenRGB has accepted for it.
    updates: u64,
}

struct Run<'a> {
    client: Client,
    followers: Vec<Follower<'a>>,
}

impl<'a> Run<'a> {
    fn new(client: Client, devices: Vec<&'a Device>) -> Self {
        let follower = |device| Follower {
            device,
            ready: false,
            updates: 0,
        };
        let followers = devices.into_iter().map(follower).collect();
        Self { client, followers }
    }

    /// Follows `loads` until `stop` is set or something fails, then sends the idle colour to each
    /// device that can still be reached.
    fn until_stopped(
        &mut self,
        loads: impl Iterator<Item = Load>,
        stop: &AtomicBool,
        pause: Duration,
        now: impl FnMut() -> Duration,
    ) -> Result<(), Error> {
        let followed = self.follow(loads, stop, pause, now);
        if followed.as_ref().is_err_and(|error| !is_connected(error)) {
            return followed;
        }
        followed.and(self.leave_idle())
    }

    /// Sends each colour of the fade as it's due. Between them, `pause` is how long to wait, and
    /// `now` gives the time.
    fn follow(
        &mut self,
        loads: impl Iterator<Item = Load>,
        stop: &AtomicBool,
        pause: Duration,
        mut now: impl FnMut() -> Duration,
    ) -> Result<(), Error> {
        for follower in &mut self.followers {
            self.client.choose_led_mode(follower.device)?;
            follower.ready = true;
        }
        let mut fade = Fade::default();
        for load in loads {
            for _ in 0..UPDATES_PER_READING {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if let Some(colour) = fade.update(load, now()) {
                    for follower in &mut self.followers {
                        follower.send(&mut self.client, colour)?;
                    }
                }
                self.client.wait(pause)?;
            }
        }
        Ok(())
    }

    /// Sends the idle colour to each device, even after one that's gone, and returns the first
    /// error.
    fn leave_idle(&mut self) -> Result<(), Error> {
        let mut result = Ok(());
        for follower in self.followers.iter_mut().filter(|each| each.ready) {
            let sent = follower.send(&mut self.client, IDLE);
            let lost = sent.as_ref().is_err_and(|error| !is_connected(error));
            result = result.and(sent);
            if lost {
                break;
            }
        }
        result
    }

    /// Says how many colour updates each device got.
    fn counts(&self) -> String {
        let line = |follower: &Follower<'_>| {
            let unit = if follower.updates == 1 {
                "update"
            } else {
                "updates"
            };
            let name = clean(&follower.device.name);
            format!("{name}: {} colour {unit}\n", follower.updates)
        };
        self.followers.iter().map(line).collect()
    }
}

impl Follower<'_> {
    fn send(&mut self, client: &mut Client, colour: Colour) -> Result<(), Error> {
        client.set_colour(self.device, [colour.red, colour.green, colour.blue])?;
        self.updates = self.updates.saturating_add(1);
        Ok(())
    }
}

/// Whether the connection still works after `error`, so other devices can still be changed.
fn is_connected(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Refused | ErrorKind::DeviceGone | ErrorKind::ListChanged
    )
}

#[cfg(test)]
mod tests {
    use std::{sync::atomic::AtomicBool, time::Duration};

    use alien_light::Load;
    use alien_light_openrgb::Client;
    use alien_light_openrgb_fake::{Change, Device, FakeServer, Fault, sample_devices};

    use super::{Run, choose};

    /// Plays each load for a second of made-up time to the hub, beside a device nobody named, and
    /// returns the colour updates and the counts.
    fn play(loads: &[f32]) -> (Vec<Change>, String) {
        let mut known = sample_devices();
        known[1] = Device {
            id: 9,
            name: "Other".to_owned(),
            ..known[0].clone()
        };
        let server = FakeServer::start(known, Fault::None);
        let mut client = Client::connect(server.port(), Duration::from_secs(10)).unwrap();
        let found = client.devices().unwrap();
        let mut run = Run::new(client, choose(&found, &[&"Fan Hub".to_owned()]).unwrap());
        let loads = loads.iter().map(|&cpu| Load {
            cpu,
            gpu: None,
            memory: 0.0,
        });
        let mut time = Duration::ZERO;
        let now = || {
            time = time.saturating_add(Duration::from_millis(200));
            time
        };
        // No pause, so only the client's own limit can hold an update back.
        run.until_stopped(loads, &AtomicBool::new(false), Duration::ZERO, now)
            .unwrap();
        let mut changes = server.changes();
        assert!(changes.iter().all(|change| change.device == 7));
        assert_eq!(changes.remove(0).colour, None);
        (changes, run.counts())
    }

    #[test]
    fn a_steady_colour_sends_nothing_more() {
        // The first colour, then nothing for a minute, then idle at the end.
        let (changes, counts) = play(&[50.0; 60]);
        let colours: Vec<_> = changes
            .iter()
            .map(|change| change.colour.unwrap())
            .collect();
        assert_eq!(colours, [[0xa0, 0x20, 0xff], [0x2a, 0x5c, 0xff]]);
        assert_eq!(counts, "Fan Hub: 2 colour updates\n");
    }

    #[test]
    fn a_fade_reaches_the_device_and_keeps_to_the_limit() {
        let (changes, counts) = play(&[0.0, 27.5, 27.5, 27.5, 27.5]);
        let colours: Vec<_> = changes
            .iter()
            .map(|change| change.colour.unwrap())
            .collect();
        let idle = [0x2a, 0x5c, 0xff];
        let fade = [[0x42, 0x50, 0xff], [0x59, 0x44, 0xff], [0x65, 0x3e, 0xff]];
        assert_eq!(colours, [&[idle][..], &fade, &[idle]].concat());
        assert_eq!(counts, "Fan Hub: 5 colour updates\n");
        for pair in changes.windows(2) {
            let gap = pair[1].at - pair[0].at;
            assert!(gap >= Duration::from_millis(200), "{gap:?}");
        }
    }
}
