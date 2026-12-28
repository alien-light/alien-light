//! What the program prints about this computer's real load, whatever that is.

use std::{
    io::{BufRead, BufReader},
    process::Stdio,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::alien_light;

/// Checks that `colour` is `#` and six hex digits.
#[track_caller]
fn check_colour(colour: &str) {
    let digits = colour.strip_prefix('#').unwrap();
    assert_eq!(digits.len(), 6, "{colour}");
    u32::from_str_radix(digits, 16).unwrap();
}

#[test]
fn load_reads_this_computer() {
    let start = Instant::now();
    let output = alien_light().args(["load", "--json"]).output().unwrap();
    // The CPU's first reading is false, and the next one has to be this much later.
    assert!(start.elapsed() >= Duration::from_millis(200));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{errors}");
    let facts: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(facts["cpu_percent"].is_u64(), "{facts}");
    // Every PC that can run this uses more than half a percent, so 0 is wrong. Nearly full
    // rounds up to 100.
    let memory = facts["memory_percent"].as_u64().unwrap();
    assert!((1..=100).contains(&memory), "{facts}");
    check_colour(facts["colour"].as_str().unwrap());
    // A missing GPU is explained once. One that's there isn't mentioned.
    let explained = errors.matches("The GPU's load couldn't be read").count();
    assert_eq!(explained, usize::from(facts["gpu_percent"].is_null()));
}

#[test]
fn a_dry_run_starts_with_the_colour_now() {
    let mut command = alien_light();
    command.args(["run", "--dry-run"]).stdout(Stdio::piped());
    let mut child = command.stderr(Stdio::null()).spawn().unwrap();
    let mut line = String::new();
    let read = BufReader::new(child.stdout.take().unwrap()).read_line(&mut line);
    child.kill().unwrap();
    child.wait().unwrap();
    read.unwrap();
    let (colour, loads) = line.split_once("  ").unwrap();
    check_colour(colour);
    assert!(loads.starts_with("smoothed load ") && loads.contains("(latest: CPU "));
}

#[test]
fn run_without_dry_run_is_an_error() {
    let output = alien_light().arg("run").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let expected = "Error: Changing your devices isn't built yet, so nothing has changed. Add \
                    --dry-run to see the colours that would be sent.\n";
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
}
