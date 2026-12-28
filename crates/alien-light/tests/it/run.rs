//! What `alien-light run` does to the devices, through a fake OpenRGB server.

use std::process::{Command, Output, Stdio};
#[cfg(unix)]
use std::{thread, time::Duration};

use alien_light_openrgb_fake::{Change, Device, FakeServer, Fault, message, sample_devices};

use crate::alien_light;

const IDLE: Option<[u8; 3]> = Some([0x2a, 0x5c, 0xff]);

/// The command `alien-light run`. It always names the fake server's port, because the program's
/// own default could reach real devices.
fn run(server: &FakeServer, names: &[&str]) -> Command {
    let mut command = alien_light();
    command.args(["run", "--port", &server.port().to_string()]);
    for name in names {
        command.args(["--device", name]);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// A device like the sample hub, with one LED mode.
fn device(id: u32, name: &str, mode: (&str, u32), leds: u16) -> Device {
    Device {
        id,
        name: name.to_owned(),
        modes: vec![mode.0.to_owned()],
        colour_modes: vec![mode.1],
        leds,
        ..Device::default()
    }
}

/// Runs the program until it stops by itself, and returns what it did.
fn finished(known: Vec<Device>, fault: Fault, names: &[&str]) -> (Output, Vec<Change>) {
    let server = FakeServer::start(known, fault);
    let output = run(&server, names).output().unwrap();
    (output, server.changes())
}

#[test]
fn a_wrong_name_changes_nothing_and_says_why() {
    let direct = ("Direct", 1);
    let known = vec![
        device(1, "Good", direct, 3),
        device(2, "RAM", direct, 3),
        device(3, "RAM", direct, 3),
        device(4, "Dark", direct, 0),
        device(5, "Whole", ("Direct", 2), 3),
        device(6, "Static", ("Static", 1), 3),
        device(7, "a\u{1b}[2J", direct, 3),
    ];
    let found =
        "OpenRGB has found:\n  Good\n  RAM\n  RAM\n  Dark\n  Whole\n  Static\n  a\u{fffd}[2J";
    let no_mode = "has no mode that Alien Light can set each LED's colour in";
    for (names, reason) in [
        (&[][..], "No device is named"),
        (&[], found),
        (&["Good", "good"], "No device is named good"),
        (&["Good", "good"], found),
        (&["Good", "RAM"], "2 devices are named RAM"),
        (&["Good", "Dark"], "Dark has no LEDs"),
        (&["Good", "Whole"], no_mode),
        (&["Good", "Static"], no_mode),
    ] {
        let (output, changes) = finished(known.clone(), Fault::None, names);
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains(reason), "{names:?}: {errors}");
        assert!(errors.contains("nothing has changed"), "{errors}");
        assert!(!errors.contains('\u{1b}'), "{errors:?}");
        assert!(changes.is_empty(), "{names:?}: {changes:?}");
    }
    let (output, _) = finished(Vec::new(), Fault::None, &["Good"]);
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(
        errors.contains("OpenRGB hasn't found any devices"),
        "{errors}"
    );
}

#[test]
fn a_list_that_changes_before_the_first_colour_changes_nothing() {
    let changed = Fault::Unasked(1, message(0, 100, &[]));
    let (output, changes) = finished(sample_devices(), changed, &["Fan Hub"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn a_dry_run_cannot_name_a_device() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let output = run(&server, &["Fan Hub"]).arg("--dry-run").output();
    assert_eq!(output.unwrap().status.code(), Some(2));
    assert!(server.changes().is_empty());
}

#[test]
fn a_failure_says_what_to_do_and_leaves_what_it_can_blue() {
    let known = ["One", "Two", "Other"].iter().zip(1..);
    let known: Vec<_> = known
        .map(|(name, id)| device(id, name, ("Direct", 1), 3))
        .collect();
    let refused = |status| Fault::Refused {
        device: 1,
        kind: 1050,
        status,
    };
    // The first colour reaches One, then Two. A refused change isn't counted.
    for (fault, advice, counts, blue) in [
        (
            Fault::Unasked(1050, message(0, 100, &[])),
            "OpenRGB's list of devices changed, so Alien Light has stopped.",
            [2, 2],
            &[1, 2][..],
        ),
        (refused(4), "A device is gone from OpenRGB", [0, 1], &[1, 2]),
        (refused(5), "OpenRGB refused a change", [0, 1], &[1, 2]),
        (
            Fault::Raw(1050, Vec::new()),
            "OpenRGB went away",
            [0, 0],
            &[],
        ),
    ] {
        let (output, changes) = finished(known.clone(), fault, &["One", "Two"]);
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains(advice), "{errors}");
        let [one, two] = counts.map(|count| match count {
            1 => "1 colour update".to_owned(),
            count => format!("{count} colour updates"),
        });
        let expected = format!("One: {one}\nTwo: {two}\n");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);

        assert!(changes.iter().all(|change| change.device != 3));
        let last = changes.len() - blue.len();
        let last: Vec<_> = changes[last..]
            .iter()
            .map(|c| (c.device, c.colour))
            .collect();
        let expected: Vec<_> = blue.iter().map(|&id| (id, IDLE)).collect();
        assert_eq!(last, expected, "{advice}");
    }
}

/// Uses the `kill` program, because the standard library can't send these signals yet.
#[cfg(unix)]
#[test]
fn ctrl_c_and_the_other_ways_to_stop_leave_the_devices_blue() {
    for signal in ["INT", "TERM", "HUP"] {
        let server = FakeServer::start(sample_devices(), Fault::None);
        // Naming a device twice counts once.
        let child = run(&server, &["Fan Hub", "Fan Hub"]).spawn().unwrap();
        while server.changes().len() < 2 {
            thread::sleep(Duration::from_millis(10));
        }
        let mut kill = Command::new("kill");
        let sent = kill.args(["-s", signal, &child.id().to_string()]).status();
        assert!(sent.unwrap().success());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{signal}: {:?}", output.status);

        let changes = server.changes();
        assert_eq!(changes[0].colour, None);
        assert_eq!(changes.last().unwrap().colour, IDLE);
        // Every change after the choice of a mode is a colour. This PC's load decides how many.
        let expected = format!("Fan Hub: {} colour updates\n", changes.len() - 1);
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
        for pair in changes.windows(2) {
            assert!(pair[1].at - pair[0].at >= Duration::from_millis(200));
        }
    }
}
