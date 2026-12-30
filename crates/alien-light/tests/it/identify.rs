//! What `alien-light identify` does to the devices, through a fake OpenRGB server.

use std::process::{Command, Stdio};
#[cfg(unix)]
use std::{thread, time::Duration};

use alien_light_openrgb_fake::{Device, FakeServer, Fault, Zone, sample_devices};

use crate::alien_light;

/// The command `alien-light identify`. It always names the fake server's port, because the
/// program's own default could reach real devices.
fn identify(server: &FakeServer, arguments: &[&str]) -> Command {
    let mut command = alien_light();
    command.args(["identify", "--port", &server.port().to_string()]);
    command.args(arguments);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// Devices whose IDs count from 1, from lines such as `Hub @ USB 1: Ring 8, One 1 = 9`. That gives
/// a name, a location, the size of each zone, and how many LEDs the device has.
pub(crate) fn list(lines: &str) -> Vec<Device> {
    let device = |(id, line): (u32, &str)| {
        let (name, rest) = line.trim().split_once(" @ ").unwrap();
        let (location, rest) = rest.split_once(": ").unwrap();
        let (zones, leds) = rest.split_once(" = ").unwrap();
        let zones = zones.split(", ").map(|zone| {
            let (name, leds) = zone.rsplit_once(' ').unwrap();
            Zone {
                name: name.to_owned(),
                leds: leds.parse().unwrap(),
                ..Zone::default()
            }
        });
        Device {
            id,
            name: name.to_owned(),
            location: location.to_owned(),
            zones: zones.collect(),
            leds: leds.parse().unwrap(),
            ..sample_devices().remove(0)
        }
    };
    (1..).zip(lines.lines()).map(device).collect()
}

const DEVICES: &str = "Hub @ USB 1: Ring 8, One 1, Spare 0 = 9
    RAM @ address 0x19: Stick 4 = 4
    RAM @ address 0x1a: Stick 4 = 4
    Twins @ USB 2: Fan 4, Fan 4 = 8
    Dark @ USB 3: Ring 0 = 0
    Odd @ USB 4: Strip 40, Ring 4 = 5
    a\u{1b}[2J @ USB 5: b\u{1b}[2J 1 = 1
    Static @ USB 6: Ring 4 = 4";

/// The device, its location, the zone, and the LEDs, then the start and the end of the error, where
/// `/` is a line break.
const MISTAKES: &str = "hub||Ring|0|No device is named hub, so|a\u{fffd}[2J/  Static
    RAM||Stick|0|2 devices are named RAM, so|:/  address 0x19/  address 0x1a
    RAM|0x2|Stick|0|No device named RAM has 0x2 in its location, so|/  address 0x19/  address 0x1a
    RAM|0x1|Stick|0|2 devices named RAM have 0x1 in their|:/  address 0x19/  address 0x1a
    Hub|USB 2|Ring|0|No device named Hub has USB 2 in its location, so|listed:/  USB 1
    Hub||ring|0|Hub has no zone named ring, so|zones are:/  Ring/  One/  Spare
    Hub||Spare|0|Spare has no LEDs, so|zones are:/  Ring/  One/  Spare
    Hub||Ring|0-8|Ring has 8 LEDs, so|Use --leds with numbers from 0 to 7.
    Hub||One|1|One has 1 LED, so|Use --leds 0.
    Twins||Fan|0|Twins has more than one zone named Fan, so|zones are:/  Fan/  Fan
    Dark||Ring|0|Dark has no LEDs, so|or choose another device.
    Odd||Ring|0|OpenRGB gives Odd 5 LEDs, but its zones add up to 44.|or choose another device.
    a\u{1b}[2J||Ring|0|a\u{fffd}[2J has no zone named Ring, so|:/  b\u{fffd}[2J
    Static||Ring|0|Static has no mode that|Choose another device.";

#[test]
fn each_mistake_changes_nothing_and_says_what_to_use() {
    let mut known = list(DEVICES);
    known[7].modes = vec!["Static".to_owned()];
    let server = FakeServer::start(known, Fault::None);
    for mistake in MISTAKES.lines() {
        let fields: Vec<_> = mistake.trim_start().split('|').collect();
        let [device, location, zone, leds, start, end] = fields[..] else {
            panic!("{mistake}");
        };
        let mut arguments = vec!["--device", device, "--zone", zone, "--leds", leds];
        if !location.is_empty() {
            arguments.extend(["--location", location]);
        }
        let output = identify(&server, &arguments).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.starts_with(&format!("Error: {start}")), "{errors}");
        let end = format!("{}\n", end.replace('/', "\n"));
        assert!(errors.ends_with(&end), "{errors}");
        assert!(errors.contains("nothing has changed"), "{errors}");
        assert!(server.changes().is_empty(), "{errors}");
    }
}

#[test]
fn a_range_that_makes_no_sense_is_a_usage_error() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    for (leds, reason) in [
        ("7-0", "the range runs backwards, so use 0-7 instead"),
        ("all", "use a range such as 0-7, or one number such as 3"),
    ] {
        let hub = [
            "--device",
            "Fan Hub",
            "--zone",
            "Inner ring",
            "--leds",
            leds,
        ];
        let output = identify(&server, &hub).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains(reason), "{errors}");
    }
    assert_eq!(server.connections(), 0);
}

#[cfg(unix)]
#[test]
fn ctrl_c_and_the_other_ways_to_stop_leave_the_device_blue() {
    for signal in ["INT", "TERM", "HUP"] {
        let server = FakeServer::start(sample_devices(), Fault::None);
        let hub = [
            "--device",
            "Fan Hub",
            "--zone",
            "Outer ring",
            "--leds",
            "0-1",
        ];
        let child = identify(&server, &hub).spawn().unwrap();
        while server.changes().len() < 2 {
            thread::sleep(Duration::from_millis(10));
        }
        let output = crate::run::stop(child, signal);
        let text = "LEDs 0 to 1 of Outer ring on Fan Hub run from blue to red. Press Ctrl+C to \
                    stop.\n";
        assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "");

        let changes = server.changes();
        assert_eq!(changes.len(), 4, "{changes:?}");
        let mut lit = vec![[0; 3]; 20];
        lit[8..10].copy_from_slice(&[[0x2a, 0x5c, 0xff], [0xff, 0x1f, 0x3a]]);
        assert_eq!(changes[1].colours, Some(lit));
        for blue in &changes[2..] {
            assert_eq!(blue.colour(), Some([0x2a, 0x5c, 0xff]));
        }
    }
}
