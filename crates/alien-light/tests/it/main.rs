//! Runs the built program, with a fake OpenRGB server where it needs one.

#[cfg(unix)]
mod autostart;
mod check;
mod climb;
mod complete;
mod failures;
mod identify;
mod listing;
mod load;
mod manual;
#[cfg(unix)]
mod notify;
mod one_copy;
mod readings;
mod run;

use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use alien_light_openrgb_fake::{Device, FakeServer, Fault};

/// The program. Its lock files go in a folder for these tests, never the user's own.
fn alien_light() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_alien-light"));
    command.env(one_copy::FOLDER, one_copy::folder("locks", 0o700));
    command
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
    ended(&mut devices(server.port(), extra))
}

/// Longer than any test waits for the program. It's shorter than nextest's own limit, so a program
/// that never does what's expected fails with a reason.
const PATIENT: Duration = Duration::from_secs(15);

/// Ends the program, and fails with what it said, and what's left of its standard error.
#[track_caller]
fn give_up(child: &mut Child, expected: &str, said: &str) -> ! {
    child.kill().unwrap();
    let status = child.wait().unwrap();
    let mut errors = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        stderr.read_to_string(&mut errors).unwrap();
    }
    panic!("it should {expected}: {status}: {said}{errors}");
}

/// Waits for something that the program does, and fails if it ends or takes too long first.
#[track_caller]
fn wait_until(child: &mut Child, is_done: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_done() {
        if child.try_wait().unwrap().is_some() {
            give_up(child, "still run", "");
        }
        if started.elapsed() > PATIENT {
            give_up(child, "have acted by now", "");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Reads whole lines from one of the program's pipes until `is_enough` accepts all of them, and
/// fails if it ends or takes too long first. This returns the pipe too, because a program can fail
/// once nothing holds the other end.
#[track_caller]
fn wait_until_says<P: Read + Send + 'static>(
    child: &mut Child,
    pipe: P,
    is_enough: impl Fn(&str) -> bool + Send + 'static,
) -> (String, P) {
    // A read has no time limit, so another thread does it.
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut pipe = BufReader::new(pipe);
        let mut said = String::new();
        while !is_enough(&said) && pipe.read_line(&mut said).unwrap() > 0 {}
        let heard = (is_enough(&said), said, pipe.into_inner());
        let _ = sender.send(heard);
    });
    let heard = receiver.recv_timeout(PATIENT);
    let (is_enough, said, pipe) = heard.unwrap_or_else(|_| {
        // This ends the read too.
        child.kill().unwrap();
        receiver.recv().unwrap()
    });
    if !is_enough {
        give_up(child, "have said more by now", &said);
    }
    (said, pipe)
}

/// Runs a command that prints until it's stopped, and returns its first lines and its standard
/// error.
#[track_caller]
fn first_lines(command: &mut Command, count: usize) -> (Vec<String>, String) {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let is_enough = move |said: &str| said.lines().count() >= count;
    let (said, _stdout) = wait_until_says(&mut child, stdout, is_enough);
    child.kill().unwrap();
    let errors = child.wait_with_output().unwrap().stderr;
    let lines = said.lines().map(str::to_owned).collect();
    (lines, String::from_utf8(errors).unwrap())
}

/// Runs a command that should end by itself, and fails if it's still going much later.
#[track_caller]
fn ended(command: &mut Command) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    ends(command.spawn().unwrap(), "have ended by itself")
}

/// Waits for the program to end, and fails with what it said if it's still going much later.
#[track_caller]
fn ends(mut child: Child, expected: &str) -> Output {
    // The program can't end while a pipe is full, so other threads read both as it runs.
    fn read(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            // A test can have closed it already.
            if let Some(mut pipe) = pipe {
                pipe.read_to_end(&mut bytes).unwrap();
            }
            bytes
        })
    }
    let started = Instant::now();
    let stdout = read(child.stdout.take());
    let stderr = read(child.stderr.take());
    let mut has_ended = false;
    while !has_ended && started.elapsed() < PATIENT {
        thread::sleep(Duration::from_millis(10));
        has_ended = child.try_wait().unwrap().is_some();
    }
    child.kill().unwrap();
    let output = Output {
        status: child.wait().unwrap(),
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    };
    let [said, errors] = [&output.stdout, &output.stderr].map(|each| String::from_utf8_lossy(each));
    assert!(has_ended, "it should {expected}: {said}{errors}");
    output
}

/// Checks that the command worked and gave no error, and returns what it printed.
#[track_caller]
fn printed(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{}: {errors}", output.status);
    assert_eq!(errors, "");
    String::from_utf8(output.stdout).unwrap()
}
