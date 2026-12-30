//! `alien-light identify`, which lights chosen LEDs so a person can see where they are.
//!
//! It checks everything before it changes the device, and leaves the device in the idle colour.

use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use alien_light::{IDLE, UPDATE_GAP, colour_at};
use alien_light_openrgb::{Client, Device, Error, ErrorKind};
use anyhow::{Context, Result};

use crate::{
    devices::{PATIENCE, explain},
    run::{QUICK, SETTLED, channels, check, find, stop_flag},
    target::{Asker, Leds, Target},
    untrusted::clean,
};

/// How many more times to try to leave the device blue while OpenRGB's list keeps changing.
const TRIES: usize = 3;

/// Words a mistake for someone at the command line.
pub(crate) const ASKER: Asker = Asker {
    so: ", so nothing has changed",
    and: ", and nothing has changed",
    location: "--location",
    leds: "--leds",
    only_led: "--leds 0",
};

/// Lights the LEDs until someone stops the program, then leaves the device blue.
pub(crate) fn run(port: u16, target: &Target, out: impl Write) -> Result<()> {
    let mut client = Client::connect(port, PATIENCE).map_err(explain)?;
    let found = client.devices().map_err(explain)?;
    let device = target.find(&found)?;
    let colours = target.colours(device)?;
    let stop = stop_flag()?;
    light(&mut client, target, device, &colours, &stop, out)
}

impl Target {
    /// Finds the device in a newer list, or `None` if it can't be told for sure, or can't be
    /// changed now.
    ///
    /// It's the one with the same name and location. One that moved counts only if the name alone
    /// was enough to choose it, and still is. Otherwise, it could be one that was ruled out.
    fn find_again<'a>(&self, found: &'a [Device], shown: &Device) -> Option<&'a Device> {
        let named = find(found, &self.device);
        let mut same = named.clone();
        same.retain(|device| device.location == shown.location);
        let device = match (&same[..], &named[..]) {
            ([device], _) => device,
            ([], [device]) if self.location.is_none() => device,
            _ => return None,
        };
        check(device).ok()
    }

    /// Works out a colour for each of the device's LEDs, in order: from blue to red for the ones
    /// to light, and dark for the rest.
    fn colours(&self, device: &Device) -> Result<Vec<[u8; 3]>> {
        let first = self.first_led(device)?;
        // The number of steps from the first to the last, which is 0 for a single LED.
        let steps = u16::try_from(self.leds.last.saturating_sub(self.leds.first))?;
        let mut colours = vec![[0; 3]; device.led_count.into()];
        for (colour, step) in colours.iter_mut().skip(first).zip(0..=steps) {
            *colour = channels(colour_at(f32::from(step) / f32::from(steps.max(1))));
        }
        Ok(colours)
    }
}

/// Sends the colours once, and waits for `stop`. Once the device may have changed, it's left blue
/// however this ends.
fn light(
    client: &mut Client,
    target: &Target,
    device: &Device,
    colours: &[[u8; 3]],
    stop: &AtomicBool,
    mut out: impl Write,
) -> Result<()> {
    let name = clean(&device.name);
    let chosen = client.choose_led_mode(device);
    if let Err(error) = &chosen {
        // A mode that was sent and not answered may still have reached the device.
        let refused = matches!(error.kind(), ErrorKind::Refused | ErrorKind::DeviceGone);
        if refused || client.last_change().is_none() {
            return chosen.with_context(|| {
                format!(
                    "{name} couldn't be changed, so nothing has changed. Check that OpenRGB is \
                     running and lists it, then try again."
                )
            });
        }
    }
    let ended = chosen
        .and_then(|()| client.set_led_colours(device, colours))
        .and_then(|()| {
            let Leds { first, last } = target.leds;
            let which = if first == last {
                format!("LED {first} of {} on {name} is blue", clean(&target.zone))
            } else {
                format!(
                    "LEDs {first} to {last} of {} on {name} run from blue to red",
                    clean(&target.zone)
                )
            };
            // The LEDs stay lit if nothing is reading this.
            let _ = writeln!(out, "{which}. Press Ctrl+C to stop.");
            wait(client, stop)
        });
    if let Err(left) = leave_blue(client, target, device) {
        return Err(match ended {
            Ok(()) => left,
            Err(ended) => left.context(format!("The LEDs couldn't stay lit: {ended}")),
        });
    }
    ended.with_context(|| {
        format!("The LEDs couldn't stay lit, so {name} is blue again. Try this again.")
    })
}

/// Waits until someone stops the program. A changed list doesn't end it, because nothing more is
/// sent until then.
fn wait(client: &mut Client, stop: &AtomicBool) -> Result<(), Error> {
    while !stop.load(Ordering::SeqCst) {
        match client.wait(UPDATE_GAP) {
            Err(error) if error.kind() == ErrorKind::ListChanged => {}
            waited => waited?,
        }
    }
    Ok(())
}

/// Sets the whole device to the idle colour, and finds it again first if OpenRGB's list changed.
fn leave_blue(client: &mut Client, target: &Target, shown: &Device) -> Result<()> {
    let sent = send_blue(client, shown);
    let mut left = sent.map_err(anyhow::Error::new);
    for _ in 0..TRIES {
        let error = left.as_ref().err().and_then(|each| each.downcast_ref());
        let kind = error.map(Error::kind);
        if !matches!(kind, Some(ErrorKind::ListChanged | ErrorKind::DeviceGone)) {
            break;
        }
        left = find_and_leave_blue(client, target, shown);
    }
    left.with_context(|| {
        format!(
            "{} couldn't be left blue. Check that OpenRGB is running and lists it, then set its \
             colour there.",
            clean(&shown.name)
        )
    })
}

fn find_and_leave_blue(client: &mut Client, target: &Target, shown: &Device) -> Result<()> {
    // This takes the news that has already come, so the longer wait tells whether there's more.
    // Any other failure comes up again there.
    let _ = client.wait(Duration::ZERO);
    client.wait(SETTLED)?;
    let found = client.devices()?;
    let device = target.find_again(&found, shown).context(
        "OpenRGB no longer lists it in the same place, or no longer lets its LEDs be set",
    )?;
    client.choose_led_mode(device)?;
    send_blue(client, device)?;
    Ok(())
}

/// Sends the idle colour twice, because OpenRGB accepts a change before it writes it to the device,
/// so a write that fails goes unseen. The client keeps the two apart.
fn send_blue(client: &mut Client, device: &Device) -> Result<(), Error> {
    client.set_colour(device, channels(IDLE))?;
    // Nobody is told if only the second fails, because OpenRGB has already accepted the blue, and
    // it's most likely showing. Nothing is sent after this, so the shorter wait affects only it.
    client.set_timeout(QUICK, None);
    let _ = client.set_colour(device, channels(IDLE));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use alien_light_openrgb::Client;
    use alien_light_openrgb_fake::{Change, Device, FakeServer, Fault, message, sample_devices};

    use super::{ASKER, Leds, PATIENCE, QUICK, Target, light, send_blue};

    // From DESIGN.md, and halfway between each two of them.
    const IDLE: [u8; 3] = [0x2a, 0x5c, 0xff];
    const TO_BUSY: [u8; 3] = [0x65, 0x3e, 0xff];
    const BUSY: [u8; 3] = [0xa0, 0x20, 0xff];
    const TO_FULL: [u8; 3] = [0xd0, 0x20, 0x9d];
    const FULL: [u8; 3] = [0xff, 0x1f, 0x3a];
    const DARK: [u8; 3] = [0; 3];

    const FIRST: &str = "I2C: /dev/i2c-1, address 0x19";
    const SECOND: &str = "I2C: /dev/i2c-1, address 0x1a";

    /// Devices like the sample hub, with these IDs, names, and locations.
    fn list(devices: &[(u32, &str, &str)]) -> Vec<Device> {
        let device = |&(id, name, location): &(u32, &str, &str)| Device {
            id,
            name: name.to_owned(),
            location: location.to_owned(),
            ..sample_devices().remove(0)
        };
        devices.iter().map(device).collect()
    }

    fn target(device: &str, location: Option<&str>, zone: &str, leds: &str) -> Target {
        Target {
            asker: &ASKER,
            device: device.to_owned(),
            location: location.map(str::to_owned),
            zone: zone.to_owned(),
            leds: Leds::parse(leds).unwrap(),
        }
    }

    /// Lights the LEDs, makes `event` happen, and stops. Returns the changes, and what's wrong.
    fn play(
        known: Vec<Device>,
        fault: Fault,
        target: &Target,
        event: fn(&FakeServer),
    ) -> (Vec<Change>, String) {
        let server = FakeServer::start(known, fault);
        let mut client = Client::connect(server.port(), Duration::from_secs(10)).unwrap();
        let stop = AtomicBool::new(false);
        let ended = thread::scope(|scope| {
            let lighting = scope.spawn(|| {
                let found = client.devices().unwrap();
                let device = target.find(&found).unwrap();
                let colours = target.colours(device).unwrap();
                light(&mut client, target, device, &colours, &stop, Vec::new())
            });
            while server.changes().len() < 2 && !lighting.is_finished() {
                thread::sleep(Duration::from_millis(10));
            }
            event(&server);
            // Long enough for the news to arrive, and for anything sent by mistake.
            thread::sleep(Duration::from_millis(500));
            stop.store(true, Ordering::SeqCst);
            lighting.join().unwrap()
        });
        drop(client);
        let error = ended.err().map(|error| format!("{error:#}"));
        (server.changes(), error.unwrap_or_default())
    }

    /// Each change's device, and its one colour or `None` for the mode.
    fn sent(changes: &[Change]) -> Vec<(u32, Option<[u8; 3]>)> {
        let sent = changes.iter().map(|each| (each.device, each.colour()));
        sent.collect()
    }

    #[test]
    fn only_the_leds_asked_for_are_lit_from_blue_to_red() {
        let ring = [IDLE, TO_BUSY, BUSY, TO_FULL, FULL];
        // The inner ring has the first 8 of the 20 LEDs, and the outer ring the rest.
        for (zone, leds, first, lit) in [
            ("Inner ring", "0-4", 0, &ring[..]),
            ("Outer ring", "7-11", 15, &ring),
            ("Outer ring", "3", 11, &[IDLE]),
            ("Inner ring", "6-7", 6, &[IDLE, FULL]),
        ] {
            let known = list(&[(1, "Other", FIRST), (7, "Hub", FIRST), (9, "Last", FIRST)]);
            let target = target("Hub", None, zone, leds);
            let (changes, error) = play(known, Fault::None, &target, |_| {});
            assert_eq!(error, "");
            let mut expected = vec![DARK; 20];
            expected[first..first + lit.len()].copy_from_slice(lit);
            let [mode, colours, blue, again] = changes.as_slice() else {
                panic!("{changes:?}");
            };
            assert!(
                changes.iter().all(|change| change.device == 7),
                "{changes:?}"
            );
            assert_eq!(mode.colours, None);
            assert_eq!(colours.colours, Some(expected), "{zone} {leds}");
            assert_eq!(blue.colours, Some(vec![IDLE; 20]));
            assert_eq!(again.colours, blue.colours);
            for (before, after) in [(mode, colours), (blue, again)] {
                let gap = after.at - before.at;
                assert!(gap >= Duration::from_millis(200), "{gap:?}");
            }
        }
    }

    #[test]
    fn a_piece_of_the_location_picks_one_of_two_devices_with_one_name() {
        let hidraw = ["HID: /dev/hidraw1", "HID: /dev/hidraw10"];
        for (locations, piece, expected) in [
            ([FIRST, SECOND], "address 0x19", 1),
            ([FIRST, SECOND], "0x1a", 2),
            // A whole location counts, though it's also a piece of the other one.
            (hidraw, hidraw[0], 1),
            (hidraw, "hidraw10", 2),
            // A location is matched as it's shown, which can't hold a control character.
            (["a\u{1b}1", "a\u{1b}12"], "a\u{fffd}1", 1),
            (["a\u{1b}1", "a\u{1b}2"], "\u{fffd}2", 2),
        ] {
            let known = list(&[(1, "RAM", locations[0]), (2, "RAM", locations[1])]);
            let target = target("RAM", Some(piece), "Inner ring", "0");
            let (changes, error) = play(known, Fault::None, &target, |_| {});
            assert_eq!((changes.len(), error.as_str()), (4, ""));
            assert!(
                changes.iter().all(|change| change.device == expected),
                "{changes:?}"
            );
        }
    }

    #[test]
    fn a_changed_list_is_read_again_before_the_device_is_left_blue() {
        // The IDs swap, so the old one is now the other device's.
        let swap: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(2, "RAM", FIRST), (1, "RAM", SECOND)]));
        };
        let both = [(1, "RAM", FIRST), (2, "RAM", SECOND)];
        // It had no namesake when it was lit.
        let alone = [(1, "RAM", FIRST)];
        // It's the only one with its name, and moves.
        let moves: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(1, "Other", FIRST), (2, "RAM", SECOND)]));
        };
        for (known, piece, event) in [
            (&both[..], Some("0x19"), swap),
            (&alone, None, swap),
            (&alone, None, moves),
        ] {
            let target = target("RAM", piece, "Inner ring", "0-7");
            let (changes, error) = play(list(known), Fault::None, &target, event);
            assert_eq!(error, "");
            assert!(
                changes[..2].iter().all(|change| change.device == 1),
                "{changes:?}"
            );
            let blue = (2, Some(IDLE));
            assert_eq!(sent(&changes[2..]), [(2, None), blue, blue]);
        }
    }

    #[test]
    fn a_list_that_keeps_changing_is_read_three_times_to_leave_the_device_blue() {
        // The list changes again each time the mode is chosen, so the blue is never sent.
        let keeps_changing: fn(&FakeServer) = |server| {
            server.set_fault(Fault::Unasked(1100, message(0, 100, &[])));
            server.set_devices(list(&[(2, "RAM", FIRST)]));
        };
        let target = target("RAM", None, "Inner ring", "0-7");
        let known = list(&[(1, "RAM", FIRST)]);
        let (changes, error) = play(known, Fault::None, &target, keeps_changing);
        assert_eq!(sent(&changes[2..]), [(2, None); 3]);
        assert!(error.starts_with("RAM couldn't be left blue"), "{error}");
    }

    #[test]
    fn a_device_that_cannot_be_left_blue_is_reported() {
        let left = "RAM couldn't be left blue. Check that OpenRGB is running and lists it, then \
                    set its colour there.: ";
        let gone: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(1, "RAM", SECOND), (3, "Other", FIRST)]));
        };
        let known = [(1, "RAM", FIRST), (2, "RAM", SECOND)];
        let closed = "the connection to OpenRGB closed early";
        // The closed connection also ends the wait, so both are told.
        let unlit = format!("The LEDs couldn't stay lit: {closed}: ");
        for (event, first, why) in [
            (gone, "", "OpenRGB no longer lists it"),
            (FakeServer::go_away, &unlit, closed),
        ] {
            let target = target("RAM", Some("0x19"), "Inner ring", "0-7");
            let (changes, error) = play(list(&known), Fault::None, &target, event);
            assert!(error.starts_with(&format!("{first}{left}{why}")), "{error}");
            assert_eq!(changes.len(), 2, "{changes:?}");
        }
    }

    #[test]
    fn a_device_that_may_not_be_the_lit_one_is_left_alone() {
        let hidraw = ["HID: /dev/hidraw1", "HID: /dev/hidraw10"];
        let mice = [(1, "Mouse", hidraw[0]), (2, "Mouse", hidraw[1])];
        let rams = [(1, "RAM", FIRST), (2, "RAM", SECOND)];
        // The lit one's whole location is a piece of the other's.
        let second_mouse_stays: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(2, "Mouse", "HID: /dev/hidraw10")]));
        };
        // The other one, or the lit one, now fits the piece that was asked for.
        let one_ram_moves: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(2, "RAM", "I2C: /dev/i2c-2, address 0x19")]));
        };
        // Either could be the one that had the name to itself.
        let two_rams_elsewhere: fn(&FakeServer) = |server| {
            server.set_devices(list(&[(1, "RAM", SECOND), (2, "RAM", "")]));
        };
        for (known, piece, event) in [
            (&mice[..], Some(hidraw[0]), second_mouse_stays),
            (&rams, Some("0x19"), one_ram_moves),
            (&rams[..1], None, two_rams_elsewhere),
        ] {
            let target = target(known[0].1, piece, "Inner ring", "0-7");
            let (changes, error) = play(list(known), Fault::None, &target, event);
            assert_eq!(changes.len(), 2, "{changes:?}");
            assert!(error.contains("couldn't be left blue"), "{error}");
        }
    }

    #[test]
    fn a_refused_change_is_reported_and_nothing_stays_lit() {
        let refused_with = |kind, status| Fault::Refused {
            device: 1,
            kind,
            status,
        };
        let refused = |kind| refused_with(kind, 5);
        let hub = || list(&[(1, "Hub", FIRST)]);
        let target = target("Hub", None, "Inner ring", "0-7");
        // The mode is refused, the device is gone, or the list changes before the mode is sent.
        let changed = Fault::Unasked(1, message(0, 100, &[]));
        for (fault, tries) in [(refused(1100), 1), (refused_with(1100, 4), 1), (changed, 0)] {
            let (changes, error) = play(hub(), fault, &target, |_| {});
            let start = "Hub couldn't be changed, so nothing has changed";
            assert!(error.starts_with(start), "{error}");
            assert_eq!(sent(&changes), vec![(1, None); tries]);
        }

        // The mode is never answered, so it may have reached the device.
        let (_, error) = play(hub(), Fault::Raw(1100, Vec::new()), &target, |_| {});
        assert!(error.contains("Hub couldn't be left blue"), "{error}");

        // The colours are refused, and then the server takes the blue.
        let (changes, error) = play(hub(), refused(1050), &target, |server| {
            server.set_fault(Fault::None);
        });
        assert!(
            error.starts_with("The LEDs couldn't stay lit, so Hub is blue again"),
            "{error}"
        );
        assert_eq!(sent(&changes[2..]), [(1, Some(IDLE)); 2]);

        // The colours are refused, and so is the blue.
        let (changes, error) = play(hub(), refused(1050), &target, |_| {});
        let refusal = "OpenRGB refused a change, with status 5";
        let both = format!("The LEDs couldn't stay lit: {refusal}: Hub couldn't be left blue.");
        assert!(error.starts_with(&both), "{error}");
        assert!(error.ends_with(refusal), "{error}");
        assert_eq!(changes.len(), 3, "{changes:?}");
    }

    #[test]
    fn a_second_blue_that_fails_is_not_reported() {
        // OpenRGB takes the first blue, and then its list changes.
        let changes: fn(&FakeServer) = |server| {
            server.set_fault(Fault::Unasked(1050, message(0, 100, &[])));
        };
        let target = target("Hub", None, "Inner ring", "0-7");
        let known = list(&[(1, "Hub", FIRST)]);
        let (changes, error) = play(known, Fault::None, &target, changes);
        assert_eq!(error, "");
        assert_eq!(sent(&changes[2..]), [(1, Some(IDLE))]);
    }

    /// Leaves a device blue with a slow server that answers only the first of the two blues, and
    /// returns how long that takes. It's `None` if the second blue arrived before the server went
    /// silent, which can happen on a busy PC.
    fn time_with_no_last_answer() -> Option<Duration> {
        let server = FakeServer::start(list(&[(1, "Hub", FIRST)]), Fault::None);
        let mut client = Client::connect(server.port(), PATIENCE).unwrap();
        let hub = client.devices().unwrap().remove(0);
        client.choose_led_mode(&hub).unwrap();
        // This is longer than `QUICK`, so the first blue fails if it gets the short limit too.
        server.set_fault(Fault::Slow(Duration::from_millis(1_500)));
        thread::scope(|scope| {
            let leaving = scope.spawn(|| {
                let started = Instant::now();
                let left = send_blue(&mut client, &hub);
                (left.map_err(|error| error.kind()), started.elapsed())
            });
            while server.changes().len() < 2 && !leaving.is_finished() {
                thread::sleep(Duration::from_millis(1));
            }
            // The client waits 200 ms between the two, so the second has most likely not arrived.
            server.set_fault(Fault::Silent(1050));
            let is_in_time = server.changes().len() == 2;
            let (left, took) = leaving.join().unwrap();
            assert_eq!(left, Ok(()));
            assert_eq!(sent(&server.changes()[1..]), [(1, Some(IDLE)); 2]);
            is_in_time.then_some(took)
        })
    }

    #[test]
    fn the_last_blue_gets_only_the_short_time_limit() {
        let took = (0..10).find_map(|_| time_with_no_last_answer());
        let took = took.expect("the server should go silent before the last blue in 1 of 10 tries");
        // The slow answer takes 1.5 seconds, and then the last blue gets all of `QUICK`.
        let expected = QUICK * 5 / 2..QUICK * 5;
        assert!(expected.contains(&took), "{took:?}");
    }

    #[test]
    fn a_range_is_one_number_or_two_in_order() {
        let leds = |first, last| Ok(Leds { first, last });
        assert_eq!(Leds::parse("0-7"), leds(0, 7));
        assert_eq!(Leds::parse("3"), leds(3, 3));
        assert_eq!(Leds::parse("3-3"), leds(3, 3));
        for wrong in [
            "",
            "-",
            "0-",
            "-7",
            "0-7-9",
            "a",
            "0..7",
            "1,2",
            "4294967296",
        ] {
            let error = Leds::parse(wrong).unwrap_err();
            assert!(error.starts_with("use a range such as 0-7"), "{wrong}");
        }
        let error = Leds::parse("7-0").unwrap_err();
        assert_eq!(error, "the range runs backwards, so use 0-7 instead");
    }
}
