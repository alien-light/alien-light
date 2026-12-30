//! What `alien-light run --layout` prints, what it does to the devices, and that a dry run never
//! connects to OpenRGB.

use std::{
    ffi::OsStr,
    hint,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[cfg(unix)]
use alien_light_openrgb_fake::Change;
use alien_light_openrgb_fake::{FakeServer, Fault, sample_devices};

#[cfg(unix)]
use crate::run::stop;

use crate::{
    alien_light,
    check::{check_file, error, in_file, layout, part, point, with_openrgb_closed},
    identify::list,
};

/// The command `alien-light run --layout`. It always names the fake server's port, so a mistake
/// here can't reach a real OpenRGB, and shows as a connection.
fn run(server: &FakeServer, file: &Path, extra: &[&str]) -> Command {
    let mut command = alien_light();
    command.args(["run", "--port", &server.port().to_string(), "--layout"]);
    command.arg(file).args(extra);
    command
}

#[test]
fn a_dry_run_with_a_layout_starts_with_every_part_and_never_connects() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let line = "leds = [0, 7]\nline = { from = [1, 1, 9], to = [1, 1, 1] }";
    let file = layout(&[
        point("low", "Hub", "Ring", "[0, 1]"),
        part("strip", "Hub", "Strip", line),
        // The escape is TOML's, so the name has the character itself.
        point("x", "Hub", "One", "[0, 0]").replace("'x'", r#""a\u001b[2J""#),
    ]);
    let lines: Vec<String> = in_file("climb", file, |file| {
        let mut command = run(&server, file, &["--dry-run"]);
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let lines = lines.take(4).collect::<Result<_, _>>();
        child.kill().unwrap();
        child.wait().unwrap();
        lines.unwrap()
    });
    assert!(lines[0].contains("  smoothed load "), "{lines:?}");
    // This computer's load decides the colours.
    let labels = ["  Part 1, low", "  Part 2, strip", "  Part 3, a\u{fffd}[2J"];
    for (line, (label, colours)) in lines[1..].iter().zip(labels.iter().zip([1, 2, 1])) {
        assert!(line.starts_with("  #") && line.ends_with(label), "{line}");
        assert_eq!(line.matches('#').count(), colours, "{line}");
    }
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_layout_cannot_go_with_a_device() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let file = Path::new("unread.toml");
    for (extra, reason) in [
        (&["--device", "Fan Hub"][..], "cannot be used with"),
        (&["--device", "Fan Hub", "--dry-run"], "cannot be used with"),
    ] {
        let output = run(&server, file, extra).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{errors}");
        assert!(errors.contains(reason), "{errors}");
        assert!(output.stdout.is_empty());
    }
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_dry_run_sweeps_in_the_direction_given() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    // These are level, so only a sweep along y tells the ends apart.
    let line = "leds = [0, 7]\nline = { from = [1, 1, 1], to = [1, 40, 1] }";
    let file = layout(&[part("strip", "Hub", "Strip", line)]);
    let lines: Vec<String> = in_file("climb-sweep", file, |file| {
        let mut command = run(&server, file, &["--dry-run", "--sweep", "-y"]);
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let lines = lines.take(2).collect::<Result<_, _>>();
        child.kill().unwrap();
        child.wait().unwrap();
        lines.unwrap()
    });
    assert_eq!(lines[1].matches('#').count(), 2, "{lines:?}");
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_sweep_reaches_the_devices() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let line = "leds = [0, 7]\nline = { from = [1, 1, 1], to = [1, 40, 1] }";
    let file = layout(&[part("ring", "Fan Hub", "Inner ring", line)]);
    // This PC's load decides the colours. An idle one shows blue and a full one red, with or
    // without a sweep, so only a load in between can tell. This keeps a quarter of the CPU busy.
    let (idle, full) = ([0x2a, 0x5c, 0xff], [0xff, 0x1f, 0x3a]);
    let threads = thread::available_parallelism().unwrap().get().div_ceil(4);
    let done = AtomicBool::new(false);
    let work = || {
        while !done.load(Ordering::Relaxed) {
            hint::spin_loop();
        }
    };
    let (found, stopped) = in_file("climb-real-sweep", file, |file| {
        let mut child = run(&server, file, &["--sweep", "-y"]).spawn().unwrap();
        let found = thread::scope(|scope| {
            (0..threads).for_each(|_| drop(scope.spawn(work)));
            // LED 8 is in no part, so it shows the whole load's colour.
            let found = (0..400).find_map(|_| {
                thread::sleep(Duration::from_millis(50));
                let mut sent = server.changes().into_iter().filter_map(|each| each.colours);
                sent.find(|colours| ![idle, full].contains(&colours[8]))
            });
            done.store(true, Ordering::Relaxed);
            found
        });
        let stopped = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        (found, stopped)
    });
    assert_eq!(stopped, None, "it should run until it's stopped");
    // The part is level, so a climb gives its ends the same colour.
    match found {
        Some(colours) => assert_ne!(colours[0], colours[7], "{colours:?}"),
        None => {
            let changes = server.changes();
            let is_sent = changes.iter().any(|each| each.colours.is_some());
            assert!(is_sent, "it should send colours: {changes:?}");
            eprintln!("the load stayed idle or full, so this couldn't check the sweep");
        }
    }
}

#[test]
fn a_wrong_sweep_sends_nothing_and_says_why() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let port = server.port().to_string();
    let file = ["--layout", "unread.toml"];
    let hub = ["--device", "Fan Hub"];
    let directions = "[possible values: x, -x, y, -y]";
    for (with, sweep, reason) in [
        (&file[..], &["--sweep", "z"][..], directions),
        (&file, &["--sweep", "-z"], directions),
        (&file, &["--sweep=X"], directions),
        (&file, &["--sweep="], directions),
        (&file, &["--sweep", "--dry-run"], directions),
        (&[], &["--sweep", "x"], "--layout <FILE>"),
        (&[], &["--sweep", "-x", "--dry-run"], "--layout <FILE>"),
        (&hub, &["--sweep", "x"], "cannot be used with"),
    ] {
        let arguments = [&["run", "--port", &port], with, sweep].concat();
        let output = alien_light().args(arguments).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{sweep:?}: {errors}");
        assert!(errors.contains(reason), "{sweep:?}: {errors}");
        assert!(output.stdout.is_empty());
    }
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_mistake_stops_a_dry_run_and_reads_as_it_does_in_a_check() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let outside = "leds = [0, 9]\npoint = [1, 1, 201]";
    let clash = point("a", "Hub", "Ring", "[0, 4]");
    let mistakes = [
        layout(&[clash.clone(), clash.clone()]),
        layout(&[
            clash,
            part("b", "Hub", "Ring", outside),
            part("c", "Hub", "Ring", ""),
        ]),
        layout(&vec![part("a", "Hub", "Ring", ""); 23]),
        "size".to_owned(),
    ];
    for contents in mistakes {
        in_file("climb-mistakes", contents, |file| {
            let found = error(run(&server, file, &["--dry-run"]).output().unwrap());
            let checked = with_openrgb_closed(|port| error(check_file(port, file)));
            // Only `check` has devices to say something about.
            let (expected, _) = checked
                .split_once("\n\nThe devices")
                .unwrap_or((&checked, ""));
            assert_eq!(found.trim_end(), expected.trim_end());
        });
    }
    assert_eq!(server.connections(), 0);
}

#[test]
fn a_mistake_or_a_missing_device_sends_nothing_and_reads_as_it_does_elsewhere() {
    let known = list("Hub @ USB 1: Ring 8 = 8\n RAM @ a: Stick 4 = 4\n RAM @ b: Stick 4 = 4");
    let server = FakeServer::start(known, Fault::None);
    let good = point("good", "Hub", "Ring", "[0, 3]");
    let mistakes = [
        layout(&[good.clone(), point("b", "Hub", "Ring", "[4, 8]")]),
        layout(&[good.clone(), point("b", "RAM", "Stick", "[0, 3]")]),
        layout(&[
            good.clone(),
            point("b", "Lamp", "Ring", "[0, 3]"),
            good.clone(),
        ]),
        layout(&[good.clone(), part("b", "Hub", "Ring", "")]),
    ];
    for contents in mistakes {
        in_file("climb-real-mistakes", contents, |file| {
            let found = error(run(&server, file, &[]).output().unwrap());
            assert_eq!(found, error(check_file(server.port(), file)));
        });
    }
    let nothing = "size = [1, 1, 1]\npart = []";
    in_file("climb-no-parts", nothing, |file| {
        let found = error(run(&server, file, &[]).output().unwrap());
        assert!(found.starts_with("The layout has no parts, so nothing has changed."));
    });
    assert!(server.changes().is_empty());

    let empty = FakeServer::start(Vec::new(), Fault::None);
    in_file("climb-no-devices", layout(&[good]), |file| {
        let start = |port: u16, devices: [&OsStr; 2]| {
            let mut command = alien_light();
            command.args(["run", "--port", &port.to_string()]);
            error(command.args(devices).output().unwrap())
        };
        let same = |port| {
            let by_name = start(port, ["--device".as_ref(), "Hub".as_ref()]);
            assert_eq!(start(port, ["--layout".as_ref(), file.as_ref()]), by_name);
        };
        same(empty.port());
        with_openrgb_closed(same);
    });
}

#[cfg(unix)]
#[test]
fn a_layout_changes_its_devices_until_ctrl_c_leaves_them_blue() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let line = "leds = [0, 7]\nline = { from = [1, 1, 9], to = [1, 1, 1] }";
    let file = layout(&[part("ring", "Fan Hub", "Inner ring", line)]);
    let output = in_file("climb-real", file, |file| {
        let mut command = run(&server, file, &[]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        while server.changes().len() < 2 {
            thread::sleep(Duration::from_millis(10));
        }
        stop(child, "INT")
    });
    let changes = server.changes();
    let blue = changes[changes.len() - 2..].iter().map(Change::colour);
    assert_eq!(blue.collect::<Vec<_>>(), [Some([0x2a, 0x5c, 0xff]); 2]);
    let expected = format!("Colour updates sent:\n  {}  Fan Hub\n", changes.len() - 1);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}
