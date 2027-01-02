//! Runs the built program as a shell does when Tab is pressed.

use std::{
    net::{Ipv4Addr, TcpListener, TcpStream},
    time::{Duration, Instant},
};

use alien_light_openrgb_fake::{Device, FakeServer, Fault, sample_devices};

use crate::{alien_light, ended, printed};

const VARIABLE: &str = "ALIEN_LIGHT_COMPLETE";
/// About a second, with room for a busy test runner.
const PROMPT: Duration = Duration::from_secs(3);

/// What the program offers `shell` for the word at `index`, which is the last one if it's `None`.
///
/// A test that completes `--device` has to give a port, because the default could reach a real
/// OpenRGB.
fn offered_at(shell: &str, words: &[&str], index: Option<usize>) -> Vec<String> {
    let completes_device = words.iter().any(|word| word.starts_with("--device"));
    let gives_port = words.iter().any(|word| word.starts_with("--port"));
    assert!(
        gives_port || !completes_device,
        "give the fake server's port"
    );
    let mut command = alien_light();
    command.env(VARIABLE, shell).args(["--", "alien-light"]);
    command.args(words).env("_CLAP_IFS", "\n");
    // The scripts for fish and PowerShell don't say which word it is.
    if ["fish", "powershell"].contains(&shell) {
        assert_eq!(index, None, "{shell} completes the last word");
        command.env_remove("_CLAP_COMPLETE_INDEX");
    } else {
        let index = index.unwrap_or(words.len());
        command.env("_CLAP_COMPLETE_INDEX", index.to_string());
    }
    let text = printed(ended(&mut command));
    // fish and PowerShell get a description after a tab, and zsh after a colon.
    let values = text.lines().map(|line| {
        let end = if shell == "zsh" { ':' } else { '\t' };
        line.split(end).next().unwrap().to_owned()
    });
    values.collect()
}

pub(crate) fn offered(shell: &str, words: &[&str]) -> Vec<String> {
    offered_at(shell, words, None)
}

/// Devices with these names, and nothing else.
fn named(names: &[&str]) -> Vec<Device> {
    let devices = (0..).zip(names).map(|(id, name)| Device {
        id,
        name: (*name).to_owned(),
        ..Device::default()
    });
    devices.collect()
}

/// What `run --device` offers `shell` while a fake server lists devices with these names.
fn names_offered(shell: &str, names: &[&str]) -> Vec<String> {
    let server = FakeServer::start(named(names), Fault::None);
    let port = server.port().to_string();
    offered(shell, &["run", "--port", &port, "--device", ""])
}

#[test]
fn each_shell_gets_a_script_that_asks_the_program() {
    for shell in ["fish", "bash", "zsh", "powershell"] {
        let script = printed(ended(alien_light().env(VARIABLE, shell)));
        assert!(script.contains(VARIABLE), "{shell}: {script}");
        assert!(script.contains("alien-light"), "{shell}: {script}");
    }
}

#[test]
fn commands_and_options_are_offered_in_each_shell() {
    for shell in ["fish", "bash", "zsh", "powershell"] {
        assert_eq!(offered(shell, &["dev"]), ["devices"], "{shell}");
        assert_eq!(offered(shell, &["run", "--dr"]), ["--dry-run"], "{shell}");
        assert_eq!(offered(shell, &["run", "--sw"]), ["--sweep"], "{shell}");
        assert_eq!(offered(shell, &["run", "--wa"]), ["--wait"], "{shell}");
        let directions = offered(shell, &["run", "--sweep", ""]);
        assert_eq!(directions, ["x", "-x", "y", "-y"], "{shell}");
        let waits = offered(shell, &["run", "--wait", ""]);
        assert_eq!(waits, ["forever"], "{shell}");
    }
}

#[test]
fn the_patterns_of_a_simulated_load_are_offered_in_each_shell() {
    for shell in ["fish", "bash", "zsh", "powershell"] {
        let patterns = offered(shell, &["run", "--simulate-load", ""]);
        assert_eq!(patterns, ["rise", "jump", "blips"], "{shell}");
    }
}

#[test]
fn another_programs_variable_changes_nothing() {
    let output = ended(alien_light().env("COMPLETE", "fish").arg("--skill"));
    assert_eq!(printed(output), include_str!("../../SKILL.md"));
}

#[test]
fn device_names_are_offered_and_nothing_is_changed() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let port = server.port().to_string();
    let words = ["run", "--port", &port, "--device", ""];
    assert_eq!(offered("fish", &words), ["Fan Hub", "Desk Lamp"]);
    let words = ["autostart", "on", "--port", &port, "--device", ""];
    assert_eq!(offered("fish", &words), ["Fan Hub", "Desk Lamp"]);
    let equals = format!("--port={port}");
    assert_eq!(
        offered("fish", &["run", &equals, "--device="]),
        ["--device=Fan Hub", "--device=Desk Lamp"]
    );
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn identify_offers_names_before_its_other_options_are_given() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let port = server.port().to_string();
    let words = ["identify", "--port", &port, "--device", ""];
    for more in [&[][..], &["--zone", "Inner ring", "--leds", "0-7"]] {
        let words = [&words[..1], more, &words[1..]].concat();
        assert_eq!(offered("fish", &words), ["Fan Hub", "Desk Lamp"]);
    }
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn a_port_after_the_cursor_counts() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let port = server.port().to_string();
    let words = ["run", "--device", "", "--port", &port];
    assert_eq!(offered_at("zsh", &words, Some(3)), ["Fan Hub", "Desk Lamp"]);
}

#[test]
fn a_shared_name_is_offered_once() {
    assert_eq!(
        names_offered("fish", &["RAM", "Hub", "RAM"]),
        ["RAM", "Hub"]
    );
}

#[test]
fn a_name_already_given_is_left_out_however_it_is_quoted() {
    let server = FakeServer::start(named(&["Fan Hub", "Si's Lamp", "RAM"]), Fault::None);
    let port = server.port().to_string();
    for given in ["Fan Hub", "'Fan Hub'", "\"Fan Hub\"", "Fan\\ Hub"] {
        for shell in ["fish", "zsh"] {
            let words = [
                "run",
                "--port",
                &port,
                "--device",
                given,
                "--device",
                r"'Si'\''s Lamp'",
                "--device",
                "",
            ];
            assert_eq!(offered(shell, &words), ["RAM"], "{shell}: {given}");
        }
    }
}

#[test]
fn a_shell_that_does_not_match_the_names_gets_only_those_that_do() {
    let server = FakeServer::start(named(&["Hub", "Lamp"]), Fault::None);
    let port = server.port().to_string();
    for shell in ["bash", "powershell"] {
        let words = ["run", "--port", &port, "--device", "L"];
        assert_eq!(offered(shell, &words), ["Lamp"], "{shell}");
    }
}

#[test]
fn an_option_that_bash_split_at_its_equals_sign_counts() {
    let server = FakeServer::start(named(&["Hub", "Lamp"]), Fault::None);
    let port = server.port().to_string();
    let all = ["Hub", "Lamp"];
    // The words, the place of the one Tab was pressed in, and what's offered. bash replaces only
    // that word, so a name comes without `--device=`.
    let cases: [(&[&str], usize, &[&str]); 6] = [
        // The script passes these words after `--device=` too, with an empty one for the `=`.
        (&["run", "--port", "=", &port, "--device", ""], 6, &all),
        (
            &["run", "--port", "=", &port, "--device", "L"],
            6,
            &["Lamp"],
        ),
        (
            &["run", "--port", "=", &port, "--device", "=", "L"],
            7,
            &["Lamp"],
        ),
        (
            &[
                "run", "--port", &port, "--device", "=", "Hub", "--device", "=", "",
            ],
            9,
            &["Lamp"],
        ),
        (
            &["run", "--device", "=", "L", "--port", "=", &port],
            4,
            &["Lamp"],
        ),
        (
            &[
                "run", "--device", "", "--device", "=", "'Hub'", "--port", "=", &port,
            ],
            3,
            &["Lamp"],
        ),
    ];
    for (words, index, expected) in cases {
        let offered = offered_at("bash", words, Some(index));
        assert_eq!(offered, expected, "{words:?}");
    }
}

#[test]
fn an_equals_sign_that_is_a_value_stays_in_the_other_shells() {
    let server = FakeServer::start(named(&["=", "Hub"]), Fault::None);
    let port = server.port().to_string();
    let words = ["run", "--port", &port, "--device", "=", "--device", ""];
    for shell in ["fish", "zsh"] {
        assert_eq!(offered(shell, &words), ["Hub"], "{shell}");
    }
}

#[test]
fn only_a_shell_that_quotes_a_name_is_offered_one_that_needs_it() {
    let risky = [
        "Fan Hub", "$(id)", "`id`", "a;id", "a&id", "a|id", "a>b", "it's", "a\"b", "a\\b", "*",
        "a~b", "#a", "{a,b}", "a,b", "@a", "a=b", "é",
    ];
    let names: Vec<_> = risky.into_iter().chain(["Hub-1_a.b"]).collect();
    assert_eq!(names_offered("fish", &names), names);
    assert_eq!(names_offered("zsh", &names).len(), names.len());
    for shell in ["bash", "powershell", "elvish"] {
        assert_eq!(names_offered(shell, &names), ["Hub-1_a.b"], "{shell}");
    }
}

#[test]
fn a_name_no_shell_can_insert_safely_is_never_offered() {
    let unsafe_names = [
        "a\nid",
        "a\rid",
        "a\tb",
        "\u{b}",
        "\u{1b}[2J",
        "\u{202e}a",
        "\u{2028}",
        "",
        " ",
        "--dry-run",
        "~",
        "~root",
        "-a",
    ];
    for shell in ["fish", "bash", "zsh", "powershell"] {
        let offered = names_offered(shell, &unsafe_names);
        assert_eq!(offered, [""; 0], "{shell}");
    }
}

#[test]
fn a_command_line_that_cannot_run_is_offered_no_names() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let port = server.port().to_string();
    for wrong in [
        &["--port", "x"][..],
        &["--port", "0"],
        &["--port", &port, "--dry-run"],
    ] {
        let words = [&["run"], wrong, &["--device", ""]].concat();
        assert_eq!(offered("fish", &words), [""; 0], "{wrong:?}");
    }
    assert_eq!(server.connections(), 0);
}

/// Checks that Tab offers nothing at `port`, prints nothing, and is quick.
#[track_caller]
fn check_nothing_soon(port: u16) {
    let started = Instant::now();
    let words = ["run", "--port", &port.to_string(), "--device", ""];
    assert_eq!(offered("fish", &words), [""; 0]);
    assert!(started.elapsed() < PROMPT, "{:?}", started.elapsed());
}

#[test]
fn a_closed_port_offers_nothing() {
    // The near end of a connection holds its port, and nothing can listen there.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let held = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    check_nothing_soon(held.local_addr().unwrap().port());
}

#[test]
fn a_slow_or_broken_server_offers_nothing_soon() {
    for fault in [
        Fault::Silent(40),
        Fault::Silent(1),
        // Each answer is quick enough, but not all of them together.
        Fault::Slow(Duration::from_millis(400)),
        Fault::Raw(0, b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()),
        Fault::Version(5),
    ] {
        let server = FakeServer::start(sample_devices(), fault);
        check_nothing_soon(server.port());
    }
}

#[test]
fn a_file_name_is_not_offered_because_some_shells_would_not_quote_it() {
    for shell in ["fish", "bash", "zsh", "powershell"] {
        for words in [&["check", "Car"][..], &["run", "--layout", "Car"]] {
            let offered = offered(shell, words);
            assert!(offered.is_empty(), "{shell}: {offered:?}");
        }
    }
}
