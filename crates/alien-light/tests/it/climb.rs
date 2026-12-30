//! What `alien-light run --layout` prints, and that it never connects to OpenRGB.

use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

use alien_light_openrgb_fake::{FakeServer, Fault, sample_devices};

use crate::{
    alien_light,
    check::{check_file, error, in_file, layout, part, point, with_openrgb_closed},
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
fn a_layout_works_only_with_a_dry_run_and_without_a_device() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let file = Path::new("unread.toml");
    for (extra, reason) in [
        (&[][..], "only the dry run works with a layout so far"),
        (&["--device", "Fan Hub"], "cannot be used with"),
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
