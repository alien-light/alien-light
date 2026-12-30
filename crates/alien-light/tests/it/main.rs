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

use std::process::{Command, Output};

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

/// Checks that the command worked and gave no error, and returns what it printed.
#[track_caller]
fn printed(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{}: {errors}", output.status);
    assert_eq!(errors, "");
    String::from_utf8(output.stdout).unwrap()
}
