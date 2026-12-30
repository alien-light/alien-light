//! What `alien-light run --simulate-load` sends and says, whatever this computer's load is.

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use alien_light_openrgb_fake::{FakeServer, Fault, sample_devices};

use crate::{
    alien_light,
    check::{in_file, layout, part},
};

const NOTE: &str = "Alien Light is following a simulated load, not this PC's. To follow this PC's, \
                    leave out `--simulate-load`.\n";
const BLUE: [u8; 3] = [0x2a, 0x5c, 0xff];
const PURPLE: [u8; 3] = [0xa0, 0x20, 0xff];
const RED: [u8; 3] = [0xff, 0x1f, 0x3a];

/// The command `alien-light run`. It always names the fake server's port, because the program's
/// own default could reach real devices.
fn run(server: &FakeServer, extra: &[&str]) -> Command {
    let mut command = alien_light();
    command.args(["run", "--port", &server.port().to_string()]);
    command.args(extra).stderr(Stdio::piped());
    command
}

/// The first colours that the fan hub's LEDs get, and what the program said by then.
fn first_colours(extra: &[&str]) -> (Vec<[u8; 3]>, String) {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut child = run(&server, extra).spawn().unwrap();
    let colours = loop {
        if let Some(colours) = server.changes().into_iter().find_map(|each| each.colours) {
            break colours;
        }
        if child.try_wait().unwrap().is_some() {
            let errors = child.wait_with_output().unwrap().stderr;
            panic!("it sent no colour: {}", String::from_utf8_lossy(&errors));
        }
        thread::sleep(Duration::from_millis(10));
    };
    child.kill().unwrap();
    let errors = child.wait_with_output().unwrap().stderr;
    (colours, String::from_utf8(errors).unwrap())
}

#[test]
fn a_sweep_reaches_the_devices_in_its_direction() {
    // These are level, so without a sweep they'd all be purple.
    let line = "leds = [0, 7]\nline = { from = [1, 1, 1], to = [90, 1, 1] }";
    let file = layout(&[part("ring", "Fan Hub", "Inner ring", line)]);
    in_file("readings-sweep", file, |file| {
        let file = file.to_str().unwrap();
        let (colours, _) =
            first_colours(&["--layout", file, "--sweep", "-x", "--simulate-load", "50"]);
        assert_eq!([colours[0], colours[7]], [BLUE, RED]);
        // The LEDs in no part show the whole load, which is exactly halfway.
        assert_eq!(colours[8..], [PURPLE; 12]);
    });
}

#[test]
fn no_load_is_blue_and_a_full_one_is_red() {
    for (load, colour) in [("0", BLUE), ("100", RED)] {
        let (colours, errors) = first_colours(&["--device", "Fan Hub", "--simulate-load", load]);
        assert_eq!(colours, [colour; 20], "{load}");
        assert_eq!(errors, NOTE);
    }
}

#[test]
fn nothing_is_said_about_a_simulated_load_without_one() {
    let (_, errors) = first_colours(&["--device", "Fan Hub"]);
    assert!(!errors.contains("simulated"), "{errors}");
}

#[test]
fn a_dry_run_follows_a_simulated_load_and_says_so() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut command = run(&server, &["--dry-run", "--simulate-load", "50"]);
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = lines.next().unwrap().unwrap();
    child.kill().unwrap();
    let errors = child.wait_with_output().unwrap().stderr;
    let expected = "#a020ff  smoothed load 50% of the way to full (simulated: 50%)";
    assert_eq!(line, expected);
    assert_eq!(String::from_utf8(errors).unwrap(), NOTE);
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_wrong_command_with_a_simulated_load_says_only_what_is_wrong() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let values = "use a whole number from 0 to 100, `rise`, `jump`, or `blips`";
    for (extra, code, reason) in [
        (&["--simulate-load", "50"][..], 1, "No device is named"),
        (
            &["--simulate-load=5", "--dry-run", "--layout", "none"],
            1,
            "none",
        ),
        (&["--simulate-load", "101"], 2, values),
        (&["--simulate-load", "-1"], 2, values),
        (&["--simulate-load="], 2, values),
        (&["--simulate-load", "--dry-run"], 2, values),
    ] {
        let output = run(&server, extra).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(code), "{extra:?}: {errors}");
        assert!(errors.contains(reason), "{extra:?}: {errors}");
        assert!(!errors.contains("simulated"), "{extra:?}: {errors}");
    }
    // Only the first one gets as far as looking for devices.
    assert_eq!(server.connections(), 1);
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}
