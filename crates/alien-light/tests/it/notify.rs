//! What `alien-light run --notify` asks `notify-send` to show. A stand-in takes its place, so nothing
//! reaches the real desktop.

use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    time::Instant,
};

use alien_light_openrgb_fake::{Device, FakeServer, Fault, sample_devices};

use crate::{
    check::{in_file, layout, point},
    ended,
    one_copy::folder,
    run::run,
    wait_until,
};

/// A `notify-send` that adds its process ID and its arguments to a file, and then does `more`.
struct StandIn {
    folder: PathBuf,
    shown: PathBuf,
}

impl StandIn {
    fn new(name: &str, more: &str) -> Self {
        let folder = folder(&format!("notify-{name}"), 0o700);
        let shown = folder.join("shown");
        let _ = fs::remove_file(&shown);
        let program = folder.join("notify-send");
        // It uses only what's built into the shell, because nothing else is on its `PATH`.
        let script = format!("#!/bin/sh\nprintf '%s\\n' $$ \"$@\" >> \"$SHOWN\"\n{more}\n");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        Self { folder, shown }
    }

    /// `alien-light run --notify` for these devices, where only the stand-in can be found.
    fn run(&self, server: &FakeServer, names: &[&str]) -> Command {
        let mut command = self.quiet(server, names);
        command.arg("--notify");
        command
    }

    /// Does what [`StandIn::run`] does, without `--notify`.
    fn quiet(&self, server: &FakeServer, names: &[&str]) -> Command {
        let mut command = run(server, names);
        command.env("PATH", &self.folder).env("SHOWN", &self.shown);
        command.env_remove("DBUS_SESSION_BUS_ADDRESS");
        command
    }

    /// The process ID and the arguments, or nothing if it never ran.
    fn shown(&self) -> Option<(String, String)> {
        let shown = fs::read_to_string(&self.shown).ok()?;
        let (id, arguments) = shown.split_once('\n').unwrap();
        Some((id.to_owned(), arguments.to_owned()))
    }
}

#[test]
fn an_error_is_shown_once_as_plain_text_and_printed_as_before() {
    let stand_in = StandIn::new("error", "");
    let name = "-u <b>A&B</b> \\x41\\n\nend".to_owned();
    let hub = sample_devices().remove(0);
    let server = FakeServer::start(vec![Device { name, ..hub }], Fault::None);
    let output = ended(stand_in.run(&server, &["None"]).args(["--wait", "0"]));
    let quiet = ended(stand_in.quiet(&server, &["None"]).args(["--wait", "0"]));
    assert_eq!(output, quiet);
    let (_, shown) = stand_in.shown().unwrap();
    let expected = "--app-name=Alien Light\n--\nAlien Light has stopped\nNo device is named \
                    None, so nothing has changed. Use a name exactly as it's listed. OpenRGB has found:\n  \
                    -u &lt;b&gt;A&amp;B&lt;/b&gt; \\\\x41\\\\n\u{fffd}end\n";
    assert_eq!(shown, expected);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn a_mistake_or_another_copy_is_shown_and_a_wrong_argument_or_a_stop_is_not() {
    let stand_in = StandIn::new("which", "");
    let server = FakeServer::start(sample_devices(), Fault::None);
    let overlap = [("a", "[0, 3]"), ("b", "[3, 7]")];
    let parts = overlap.map(|(name, leds)| point(name, "Fan Hub", "Inner ring", leds));
    in_file("mistake", layout(&parts), |file| {
        let mut command = stand_in.run(&server, &[]);
        command.args(["--wait", "forever", "--layout"]).arg(file);
        assert_eq!(ended(&mut command).status.code(), Some(1));
    });
    let (_, shown) = stand_in.shown().unwrap();
    assert!(shown.contains("\nAlien Light has stopped\n"), "{shown}");
    fs::remove_file(&stand_in.shown).unwrap();

    let mut first = stand_in.run(&server, &["Fan Hub"]).spawn().unwrap();
    wait_until(&mut first, || server.changes().len() >= 2);
    ended(&mut stand_in.run(&server, &["Fan Hub"]));
    let (_, shown) = stand_in.shown().unwrap();
    assert!(shown.contains("Another copy of Alien Light"), "{shown}");
    fs::remove_file(&stand_in.shown).unwrap();

    crate::run::stop(first, "TERM");
    for extra in [&[][..], &["--dry-run", "--layout", "none"]] {
        let output = ended(stand_in.run(&server, &[]).args(extra));
        assert_eq!(output.status.code(), Some(2), "{extra:?}");
    }
    assert_eq!(stand_in.shown(), None);
}

#[test]
fn a_hung_or_missing_notify_send_changes_no_error_and_is_not_left_behind() {
    let server = FakeServer::start(Vec::new(), Fault::None);
    // A process that's stopped hangs until it's killed.
    let hung = StandIn::new("hung", "kill -STOP $$");
    let quiet = ended(hung.quiet(&server, &["One"]).args(["--wait", "0"]));
    let started = Instant::now();
    let output = ended(hung.run(&server, &["One"]).args(["--wait", "0"]));
    assert!(started.elapsed().as_secs() < 8, "{:?}", started.elapsed());
    assert_eq!(output, quiet);
    let (id, _) = hung.shown().unwrap();
    let found = Command::new("kill").args(["-0", &id]).output().unwrap();
    assert!(!found.status.success(), "{id} is still there");

    let missing = StandIn::new("missing", "");
    fs::remove_file(missing.folder.join("notify-send")).unwrap();
    let output = ended(missing.run(&server, &["One"]).args(["--wait", "0"]));
    assert_eq!(output, quiet);
}
