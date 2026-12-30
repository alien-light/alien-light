//! Runs the built program, with a fake OpenRGB server where it needs one.

mod check;
mod climb;
mod complete;
mod failures;
mod identify;
mod listing;
mod load;
mod manual;
mod readings;
mod run;

use std::{
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use alien_light_openrgb_fake::{Device, FakeServer, Fault};

fn alien_light() -> Command {
    Command::new(env!("CARGO_BIN_EXE_alien-light"))
}

/// The command `alien-light devices`. It always names a port, so no test reaches a real OpenRGB.
fn devices(port: impl ToString, extra: &[&str]) -> Command {
    let mut command = alien_light();
    command
        .args(["devices", "--port", &port.to_string()])
        .args(extra);
    command
}

/// Runs the command against a fake server that lists `known`.
fn run(known: Vec<Device>, fault: Fault, extra: &[&str]) -> Output {
    let server = FakeServer::start(known, fault);
    devices(server.port(), extra).output().unwrap()
}

/// Longer than any test waits for the program. It's shorter than nextest's own limit, so a program
/// that never does what's expected fails with a reason.
const PATIENT: Duration = Duration::from_secs(15);

/// Waits for something that the program does, and fails if it ends or takes too long first.
#[track_caller]
fn wait_until(child: &mut Child, is_done: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_done() {
        assert_eq!(child.try_wait().unwrap(), None, "it should still run");
        assert!(started.elapsed() < PATIENT, "it should have acted by now");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Runs a command that should end by itself, and fails if it's still going much later.
#[track_caller]
fn ended(command: &mut Command) -> Output {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > PATIENT {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!("it should have ended by itself: {output:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// Checks that the command worked and gave no error, and returns what it printed.
#[track_caller]
fn printed(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{}: {errors}", output.status);
    assert_eq!(errors, "");
    String::from_utf8(output.stdout).unwrap()
}
