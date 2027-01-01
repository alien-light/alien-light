//! What `alien-light run` does to the devices, through a fake OpenRGB server.

use std::{
    net::{Ipv4Addr, TcpListener},
    process::{Child, Command, Output, Stdio},
};
#[cfg(unix)]
use std::{
    thread,
    time::{Duration, Instant},
};

use alien_light_openrgb_fake::{Change, Device, FakeServer, Fault, sample_devices};

#[cfg(unix)]
use crate::ends;
use crate::{
    alien_light,
    check::{in_file, layout, point},
    ended, first_lines, wait_until, wait_until_says,
};

#[cfg(unix)]
const IDLE: Option<[u8; 3]> = Some([0x2a, 0x5c, 0xff]);

/// The command `alien-light run`. It always names the fake server's port, because the program's
/// own default could reach real devices.
pub(crate) fn run(server: &FakeServer, names: &[&str]) -> Command {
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
    let mut command = run(&server, names);
    if !names.is_empty() {
        command.args(["--wait", "0"]);
    }
    let output = ended(&mut command);
    (output, server.changes())
}

#[test]
fn a_wrong_name_changes_nothing_and_says_why() {
    let direct = ("Direct", 1);
    let known = vec![
        device(1, "Good", direct, 3),
        device(2, "RAM", direct, 3),
        device(3, "RAM", direct, 0),
        device(4, "Dark", direct, 0),
        device(5, "Whole", ("Direct", 2), 3),
        device(6, "Static", ("Static", 1), 3),
        device(7, "a\u{1b}[2J", direct, 3),
        device(8, "Fan", direct, 3),
        device(9, "Fan", ("Static", 1), 3),
    ];
    let found = "OpenRGB has found:\n  Good\n  RAM\n  RAM\n  Dark\n  Whole\n  Static\n  \
                 a\u{fffd}[2J\n  Fan\n  Fan";
    let no_mode = "has no mode that Alien Light can set each LED's colour in";
    for (names, reason) in [
        (&[][..], "No device is named"),
        (&[], found),
        (&["Good", "good"], "No device is named good"),
        (&["Good", "good"], found),
        (
            &["Good", "RAM"],
            "One of the 2 devices named RAM has no LEDs",
        ),
        (
            &["Good", "Fan"],
            "One of the 2 devices named Fan has no mode",
        ),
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
    // Without a name, it ends at once too, because there's nothing to wait for.
    for names in [&["Good"][..], &[]] {
        let (output, _) = finished(Vec::new(), Fault::None, names);
        let errors = String::from_utf8(output.stderr).unwrap();
        let start = "Error: OpenRGB hasn't found any devices";
        assert!(errors.starts_with(start), "{errors}");
    }
}

/// Starts the program, and returns it once it says it's waiting, with what it said.
fn waiting(mut command: Command) -> (Child, String) {
    let mut child = command.spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let is_waiting = |said: &str| said.contains("Press Ctrl+C");
    let (said, stderr) = wait_until_says(&mut child, stderr, is_waiting);
    // It can still say something, so its standard error has to stay open.
    child.stderr = Some(stderr);
    (child, said)
}

/// Waits for the first colour, then ends the program.
fn follows(server: &FakeServer, mut child: Child) {
    wait_until(&mut child, || server.changes().len() >= 2);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_run_that_starts_before_openrgb_works_once_it_is_there() {
    // It's below the ports that a system hands out, so no other test gets it before the server.
    let is_free = |port: &u16| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok();
    let port = (20_000..30_000).find(is_free).unwrap();
    let mut command = alien_light();
    command.args(["run", "--port", &port.to_string(), "--device", "Fan Hub"]);
    command.stderr(Stdio::piped());
    let (child, said) = waiting(command);
    // The time to find the port closed counts, and Windows takes about 2 seconds.
    let left = said.split(' ').find_map(|word| word.parse::<u8>().ok());
    let left = left.unwrap();
    assert!((1..=30).contains(&left), "{said}");
    let unit = if left == 1 { "second" } else { "seconds" };
    let expected = format!(
        "Alien Light is waiting up to {left} {unit} for OpenRGB. Check that it's running and its \
         server is on. Press Ctrl+C to stop.\n"
    );
    assert_eq!(said, expected);
    let server = FakeServer::start_at(port, sample_devices(), Fault::None);
    follows(&server, child);
}

#[test]
fn a_layout_waits_for_its_device_and_sends_nothing_before() {
    let server = FakeServer::start(vec![device(9, "Other", ("Direct", 1), 3)], Fault::None);
    let file = layout(&[
        point("a", "Fan Hub", "Inner ring", "[0, 3]"),
        point("b", "Fan Hub", "Inner ring", "[4, 7]"),
    ]);
    in_file("wait", file, |file| {
        let mut command = run(&server, &[]);
        command.arg("--layout").arg(file);
        let (child, said) = waiting(command);
        assert!(said.contains("to find:\n  Fan Hub\nPress"), "{said}");
        assert!(server.changes().is_empty(), "{:?}", server.changes());
        server.set_devices(sample_devices());
        follows(&server, child);
    });
}

#[cfg(unix)]
#[test]
fn ctrl_c_ends_a_wait_with_nothing_sent() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (child, _) = waiting(run(&server, &["Fan Hub", "Later"]));
    let started = Instant::now();
    let mut kill = Command::new("kill");
    let sent = kill.args(["-s", "INT", &child.id().to_string()]).status();
    let sent = sent.unwrap();
    assert!(sent.success(), "{sent}");
    ends(child, "have ended at once");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn a_wrong_wait_is_refused() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    for (names, extra) in [
        (&["Fan Hub"][..], &["--wait", "601"][..]),
        (&["Fan Hub"], &["--wait", "1.5"]),
        (&["Fan Hub"], &["--wait", "ever"]),
        (&[], &["--wait", "5"]),
        (&[], &["--wait", "5", "--dry-run", "--layout", "none"]),
    ] {
        let output = ended(run(&server, names).args(extra));
        assert_eq!(output.status.code(), Some(2), "{extra:?}");
    }
    assert_eq!(server.connections(), 0);
}

#[cfg(windows)]
#[test]
fn notifications_are_refused_on_windows_with_nothing_sent() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let output = ended(run(&server, &["Fan Hub"]).arg("--notify"));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("doesn't work on Windows yet"), "{errors}");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_dry_run_cannot_name_a_device() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let output = ended(run(&server, &["Fan Hub"]).arg("--dry-run"));
    assert_eq!(output.status.code(), Some(2));
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn no_command_asks_for_a_rescan_when_it_starts() {
    let file = layout(&[point("a", "Fan Hub", "Inner ring", "[0, 3]")]);
    in_file("rescan", file, |file| {
        let file = file.to_str().unwrap();
        for (line, follows_load) in [
            ("devices", false),
            ("check FILE", false),
            ("run --dry-run", false),
            ("run --dry-run --layout FILE", false),
            ("run --device NAME", true),
            ("run --layout FILE", true),
            ("identify --device NAME --zone ZONE --leds 0", true),
        ] {
            let server = FakeServer::start(sample_devices(), Fault::None);
            let mut command = alien_light();
            command.args(line.split(' ').map(|word| match word {
                "FILE" => file,
                "NAME" => "Fan Hub",
                "ZONE" => "Inner ring",
                word => word,
            }));
            command.args(["--port", &server.port().to_string()]);
            if follows_load {
                follows(&server, command.spawn().unwrap());
            } else {
                first_lines(&mut command, 1);
            }
            assert_eq!(server.rescans(), [], "{line}");
        }
    });
}

/// Sends a signal, and returns what the program did about it. This uses the `kill` program, because
/// the standard library can't send these signals yet.
#[cfg(unix)]
#[track_caller]
pub(crate) fn stop(child: Child, signal: &str) -> Output {
    let mut kill = Command::new("kill");
    let sent = kill.args(["-s", signal, &child.id().to_string()]).status();
    let sent = sent.unwrap();
    assert!(sent.success(), "{sent}");
    let output = ends(child, &format!("have stopped after the signal {signal}"));
    assert!(output.status.success(), "{signal}: {:?}", output.status);
    output
}

#[cfg(unix)]
#[test]
fn ctrl_c_and_the_other_ways_to_stop_leave_the_devices_blue() {
    for signal in ["INT", "TERM", "HUP"] {
        let server = FakeServer::start(sample_devices(), Fault::None);
        // Naming a device twice counts once.
        let mut child = run(&server, &["Fan Hub", "Fan Hub"]).spawn().unwrap();
        wait_until(&mut child, || server.changes().len() >= 2);
        let output = stop(child, signal);

        let changes = server.changes();
        assert_eq!(changes[0].colour(), None);
        let blue = changes[changes.len() - 2..].iter().map(Change::colour);
        assert_eq!(blue.collect::<Vec<_>>(), [IDLE; 2]);
        // Every change after the choice of a mode is a colour. This PC's load decides how many.
        let expected = format!("Colour updates sent:\n  {}  Fan Hub\n", changes.len() - 1);
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
        for pair in changes.windows(2) {
            let gap = pair[1].at - pair[0].at;
            assert!(gap >= Duration::from_millis(200), "{gap:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn stopping_the_program_for_a_while_is_not_a_sleep() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut command = run(&server, &["Fan Hub"]);
    let mut child = command.args(["--simulate-load", "50"]).spawn().unwrap();
    // Its mode, its colour, and the repeat. Nothing more is due after that.
    wait_until(&mut child, || server.changes().len() >= 3);
    let pid = child.id().to_string();
    for (signal, wait) in [("STOP", 3_500), ("CONT", 1_000)] {
        let sent = Command::new("kill").args(["-s", signal, &pid]).status();
        assert!(sent.unwrap().success(), "{signal}");
        thread::sleep(Duration::from_millis(wait));
    }
    // A sleep would have set it up again at once.
    let changes = server.changes();
    stop(child, "INT");
    assert_eq!(changes.len(), 3, "{changes:?}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_works_while_openrgb_is_away() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut child = run(&server, &["Fan Hub"]).spawn().unwrap();
    wait_until(&mut child, || server.changes().len() >= 2);
    server.go_away();
    // It has started to wait once it has been turned away.
    wait_until(&mut child, || server.connections() >= 2);
    let updates = server.changes().len() - 1;
    let started = Instant::now();
    let output = stop(child, "INT");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );

    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(errors.matches("Alien Light lost OpenRGB").count(), 1);
    let left = "OpenRGB is away, so these devices couldn't be set to blue:\n  Fan Hub\n";
    assert!(errors.ends_with(left), "{errors}");
    let counts = String::from_utf8(output.stdout).unwrap();
    let expected = format!("Colour updates sent:\n  {updates}  Fan Hub\n");
    assert_eq!(counts, expected);
    assert_eq!(server.changes().len(), updates + 1);
}
