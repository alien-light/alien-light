//! That only one copy of the program changes the lights through each port of OpenRGB.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use alien_light_openrgb_fake::{FakeServer, Fault, sample_devices};

use crate::{
    alien_light,
    check::{in_file, layout, point},
    complete::offered,
    ended, first_lines, printed,
    readings::NOTE,
    wait_until,
};

/// The variable that names the folder for lock files.
pub(crate) const FOLDER: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "XDG_RUNTIME_DIR"
};

// These simulate the load, because reading the real one can say that there's no GPU.
const RUN: &str = "run|--device|Fan Hub|--simulate-load|50";
const DRY_RUN: &str = "run|--dry-run|--simulate-load|50";
/// It waits for a device that never comes, so it never changes anything.
const WAITS: &str = "run|--device|Later";
const IDENTIFY: &str = "identify|--device|Fan Hub|--zone|Inner ring|--leds|0";

/// Makes a folder inside Cargo's for these tests. On Linux, `_mode` says who can write to it.
pub(crate) fn folder(name: &str, _mode: u32) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&folder).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(_mode)).unwrap();
    folder
}

fn lock_file(server: &FakeServer) -> PathBuf {
    folder("locks", 0o700).join(format!("alien-light-{}.lock", server.port()))
}

/// The program with these arguments and the fake server's port, because its own default could
/// reach real devices.
fn copy(server: &FakeServer, arguments: &str) -> Command {
    let mut command = alien_light();
    command.args(arguments.split('|'));
    command.args(["--port", &server.port().to_string()]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// Starts a copy, and waits until it has lit the lights.
#[track_caller]
fn lit(server: &FakeServer, command: &mut Command) -> Child {
    let before = server.changes().len();
    let mut child = command.spawn().unwrap();
    wait_until(&mut child, || server.changes().len() >= before + 2);
    child
}

/// Checks that another copy ends with an error, and never connects.
#[track_caller]
fn refused(server: &FakeServer, arguments: &str) {
    let output = ended(&mut copy(server, arguments));
    let expected = format!(
        "Error: Another copy of Alien Light is already running on port {}. To stop it, press \
         Ctrl+C where it's running, or run `alien-light autostart off` if it starts at login.\n",
        server.port()
    );
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(server.connections(), 1, "{arguments}");
}

/// Ends it outright, and returns what it said on standard error.
fn kill(mut child: Child) -> String {
    child.kill().unwrap();
    String::from_utf8(child.wait_with_output().unwrap().stderr).unwrap()
}

#[test]
fn a_second_copy_on_the_same_port_is_refused_and_sends_nothing() {
    for first in [RUN, WAITS, IDENTIFY] {
        let server = FakeServer::start(sample_devices(), Fault::None);
        let mut child = copy(&server, first).spawn().unwrap();
        wait_until(&mut child, || server.connections() == 1);
        refused(&server, RUN);
        refused(&server, IDENTIFY);
        kill(child);
    }
}

#[test]
fn a_copy_on_another_port_works() {
    let [one, other] = [(); 2].map(|()| FakeServer::start(sample_devices(), Fault::None));
    let first = lit(&one, &mut copy(&one, RUN));
    kill(lit(&other, &mut copy(&other, IDENTIFY)));
    kill(first);
}

#[test]
fn a_command_that_changes_nothing_works_beside_a_run() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let child = lit(&server, &mut copy(&server, RUN));
    assert_eq!(first_lines(&mut copy(&server, DRY_RUN), 1).1, NOTE);
    kill(child);

    // The fake server answers one client at a time, so now this test holds the lock instead.
    let held = File::options().write(true).open(lock_file(&server));
    let held = held.unwrap();
    held.try_lock().unwrap();
    // Nothing else is connected, so one that connected before it was refused would show.
    refused(&server, RUN);
    refused(&server, IDENTIFY);
    let file = layout(&[point("a", "Fan Hub", "Inner ring", "[0, 3]")]);
    in_file("one-copy", file, |file| {
        let file = file.to_str().unwrap();
        printed(ended(&mut copy(&server, "devices")));
        printed(ended(&mut copy(&server, &format!("check|{file}"))));
        let dry_run = format!("{DRY_RUN}|--layout|{file}");
        assert_eq!(first_lines(&mut copy(&server, &dry_run), 1).1, NOTE);
    });
    // These have no port. Without a folder, they'd say so if they tried to take a lock.
    for argument in ["load", "--skill"] {
        let output = ended(alien_light().env(FOLDER, "").arg(argument));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{errors}");
        // `load` reads the real load, so it can still say that there's no GPU.
        assert!(!errors.contains("another copy"), "{errors}");
    }
    let port = server.port().to_string();
    let names = offered("fish", &["run", "--port", &port, "--device", ""]);
    assert_eq!(names, ["Fan Hub", "Desk Lamp"]);
}

#[test]
fn a_killed_copy_leaves_nothing_in_the_way() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    // An earlier run of the tests could have had the same port.
    let _ = fs::remove_file(lock_file(&server));
    kill(lit(&server, &mut copy(&server, RUN)));
    kill(lit(&server, &mut copy(&server, IDENTIFY)));
    // One that ends by itself leaves the file too, because deleting it could let two copies in.
    ended(copy(&server, WAITS).args(["--wait", "0"]));
    let file = fs::metadata(lock_file(&server)).unwrap();
    assert_eq!(file.len(), 0);
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::MetadataExt::mode(&file) & 0o7777, 0o1600);
}

#[cfg(unix)]
#[test]
fn the_lock_lasts_until_the_lights_are_blue() {
    for first in [RUN, IDENTIFY] {
        let server = FakeServer::start(sample_devices(), Fault::None);
        let mut child = lit(&server, &mut copy(&server, first));
        // The program sends blue twice, and waits this long for each answer.
        server.set_fault(Fault::Slow(std::time::Duration::from_millis(900)));
        let sent = Command::new("kill").arg(child.id().to_string()).status();
        assert!(sent.unwrap().success());
        // `identify` has already made one LED blue, so this looks at all of them.
        wait_until(&mut child, || {
            let colours = server.changes().pop().and_then(|change| change.colours);
            colours.is_some_and(|leds| leds.iter().all(|led| *led == [0x2a, 0x5c, 0xff]))
        });
        refused(&server, IDENTIFY);
        kill(child);
    }
}

#[test]
fn without_a_usable_folder_it_says_so_in_one_line_and_lights_the_leds() {
    let unset = format!("the folder that {FOLDER} names: it isn't set to a full path");
    let shared = format!("the folder that {FOLDER} names: other users can write to it");
    let mut cases = vec![
        // This is the same as no variable.
        (PathBuf::new(), unset.as_str()),
        (PathBuf::from("target"), &unset),
        (folder("no-locks", 0o700).join("missing"), "(os error "),
    ];
    if cfg!(unix) {
        cases.push((folder("shared", 0o1777), &shared));
    }
    for (folder, reason) in cases {
        for arguments in [RUN, IDENTIFY] {
            let server = FakeServer::start(sample_devices(), Fault::None);
            let errors = kill(lit(&server, copy(&server, arguments).env(FOLDER, &folder)));
            let errors = errors.replace(NOTE, "");
            assert!(errors.starts_with("Alien Light can't tell"), "{errors}");
            assert!(errors.contains(reason), "{errors}");
            assert_eq!(errors.lines().count(), 1, "{errors}");
        }
    }
}

#[test]
fn with_an_unusable_lock_file_it_names_the_file_and_lights_the_leds() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let folder = folder("unusable", 0o700);
    let file = folder.join(format!("alien-light-{}.lock", server.port()));
    // Nobody can open a folder as a file, but root can open a file whatever its mode is.
    fs::create_dir_all(&file).unwrap();
    let errors = kill(lit(&server, copy(&server, IDENTIFY).env(FOLDER, &folder)));
    let expected = format!(
        "Alien Light can't tell whether another copy is running, so check that none is. It can't \
         use its lock file, {}: ",
        file.display()
    );
    assert!(errors.starts_with(&expected), "{errors}");
    assert!(errors.contains("(os error "), "{errors}");
    assert_eq!(errors.lines().count(), 1, "{errors}");
}
