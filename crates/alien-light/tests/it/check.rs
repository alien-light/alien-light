//! What `alien-light check` says about a file, through a fake OpenRGB server.

use std::{
    fs,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{self, Output},
};

use alien_light_openrgb_fake::{FakeServer, Fault};

use crate::{alien_light, identify::list, printed};

/// Runs `alien-light check`. It always names a port, because the default could reach a real OpenRGB.
pub(crate) fn check_file(port: u16, file: &Path) -> Output {
    let mut command = alien_light();
    command.args(["check", "--port", &port.to_string()]);
    command.arg(file).output().unwrap()
}

/// Checks a file with this in it, where `test` keeps its name apart from other tests' files.
fn check(port: u16, test: &str, contents: impl AsRef<[u8]>) -> Output {
    in_file(test, contents, |file| check_file(port, file))
}

/// Runs with a file that has this in it, then removes it.
pub(crate) fn in_file<T>(
    test: &str,
    contents: impl AsRef<[u8]>,
    run: impl FnOnce(&Path) -> T,
) -> T {
    // Cargo's folder for these tests is inside the project, not one that every user can write to.
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let file = folder.join(format!("{}-{test}.toml", process::id()));
    fs::write(&file, contents).unwrap();
    let output = run(&file);
    fs::remove_file(&file).unwrap();
    output
}

#[track_caller]
pub(crate) fn error(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    errors.strip_prefix("Error: ").unwrap().to_owned()
}

/// Runs with a port that nothing can listen at, because the near end of a connection holds it.
pub(crate) fn with_openrgb_closed<T>(run: impl FnOnce(u16) -> T) -> T {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let held = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    run(held.local_addr().unwrap().port())
}

/// Runs with the port of an OpenRGB that has no devices, so a file is only checked by itself.
///
/// Windows takes about 2 seconds to report a closed port. So a test of many files uses this, and
/// leaves [`with_openrgb_closed`] to the few that check what's said about a closed port.
pub(crate) fn with_no_devices<T>(run: impl FnOnce(u16) -> T) -> T {
    let server = FakeServer::start(Vec::new(), Fault::None);
    run(server.port())
}

const NO_DEVICES: &str = "OpenRGB hasn't found any devices. Check that they're connected, then \
                          choose Rescan Devices in OpenRGB.\n";
const CLOSED: &str = "OpenRGB isn't running, or its server is off. Start OpenRGB, then choose Start \
                      Server on its SDK Server tab.\n";

const DEVICES: &str = "Hub @ USB 1: Ring 8, One 1, Spare 0 = 9
    RAM @ address 0x19: Stick 4 = 4
    RAM @ address 0x1a: Stick 4 = 4
    Twins @ USB 2: Fan 4, Fan 4 = 8
    Dark @ USB 3: Ring 0 = 0
    Odd @ USB 4: Strip 40, Ring 4 = 5
    a\u{1b}[2J @ USB 5: b\u{1b}[2J 1 = 1
    Static @ USB 6: Ring 4 = 4";

fn server() -> FakeServer {
    let mut known = list(DEVICES);
    known[7].modes = vec!["Static".to_owned()];
    FakeServer::start(known, Fault::None)
}

/// A part with these other fields.
pub(crate) fn part(name: &str, device: &str, zone: &str, rest: &str) -> String {
    format!("[[part]]\nname = '{name}'\ndevice = '{device}'\nzone = '{zone}'\n{rest}\n")
}

/// A part whose LEDs are at one point.
pub(crate) fn point(name: &str, device: &str, zone: &str, leds: &str) -> String {
    let rest = format!("leds = {leds}\npoint = [1, 1, 1]");
    part(name, device, zone, &rest)
}

/// A layout with these parts, that's 100 wide, 50 deep, and 200 high.
pub(crate) fn layout(parts: &[String]) -> String {
    format!("size = [100, 50, 200]\n{}", parts.concat())
}

#[test]
fn the_example_file_is_fine_with_and_without_openrgb() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example: PathBuf = [example, "../../docs/example-layout.toml".as_ref()]
        .iter()
        .collect();
    let known = "Example Fan Hub @ USB 1: Channel 1 8, Channel 2 8 = 16
        Example Memory @ /dev/i2c-1, address 0x19: Stick 12 = 12
        Example Memory @ /dev/i2c-1, address 0x1a: Stick 12 = 12
        Example Graphics Card @ PCI 1: Logo 4 = 4";
    let server = FakeServer::start(list(known), Fault::None);
    let text = printed(check_file(server.port(), &example));
    let fine = "The file is fine, and fits your devices. Parts: 5. LEDs: 44.\n";
    assert_eq!(text, fine);
    assert!(server.changes().is_empty(), "{:?}", server.changes());

    let output = with_openrgb_closed(|port| check_file(port, &example));
    let fine = "The file is fine by itself, but the devices weren't checked. Parts: 5. LEDs: 44.\n";
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, format!("{fine}{CLOSED}"));
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
}

#[test]
fn an_openrgb_that_cannot_list_devices_leaves_them_unchecked() {
    let file = layout(&[point("a", "Hub", "Ring", "[0, 7]")]);
    for (known, fault, advice) in [
        ("", Fault::None, "OpenRGB hasn't found any devices."),
        (DEVICES, Fault::Version(5), "This OpenRGB is too old."),
    ] {
        let server = FakeServer::start(list(known), fault);
        let output = check(server.port(), "unchecked", &file);
        assert_eq!(output.status.code(), Some(3));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("weren't checked"), "{text}");
        assert!(text.contains(advice), "{text}");
    }
}

/// The fields after the zone, then the start and the end of the error.
const SHAPES: [(&str, &str, &str); 21] = [
    ("", "missing field `leds`", ". Correct that field."),
    (
        "leds = [0, 1]\npiont = [1, 1, 1]",
        "unknown field `piont`, expected one of `name`, `device`,",
        "`point`. Correct that field.",
    ),
    (
        "leds = [0, 1]\nline = { form = [1, 1, 1], to = [2, 2, 2] }",
        "unknown field `form`, expected `from` or `to`",
        "in `line`. Correct that field.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, 9, 9], radius = 1, facing = 'up', start = 0, clockwise = true }",
        "unknown variant `up`, expected one of `x`, `-x`, `y`, `-y`, `z`, `-z`",
        "in `ring.facing`. Correct that field.",
    ),
    (
        "leds = [0, 1]\npoint = [1, 1]",
        "invalid length 2, expected an array of length 3",
        "in `point`. Correct that field.",
    ),
    (
        "leds = [0, 1]",
        "it has no shape.",
        "Add a `line`, a `ring`, or a `point`.",
    ),
    (
        "leds = [0, 1]\npoint = [1, 1, 1]\nline = { from = [1, 1, 1], to = [2, 2, 2] }",
        "it has more than one shape.",
        "Keep only one `line`, `ring`, or `point`.",
    ),
    (
        "leds = [0, 1]\npoint = [1, nan, 1]",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [0, 1]\nline = { from = [1, 1, 1], to = [1, 1, -inf] }",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, 9, 9], radius = 1, facing = 'x', start = inf, clockwise = true }",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, 9, 9], radius = 0, facing = 'x', start = 0, clockwise = true }",
        "its `radius` is 0.",
        "Use a number above 0.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, 9, 9], radius = -5, facing = 'x', start = 0, clockwise = true }",
        "its `radius` is -5.",
        "Use a number above 0.",
    ),
    (
        "leds = [0, 1]\nline = { from = [inf, 1, 1], to = [1, 1, 1] }",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, inf, 9], radius = 1, facing = 'x', start = 0, clockwise = true }",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [0, 1]\nring = { centre = [9, 9, 9], radius = inf, facing = 'x', start = 0, clockwise = true }",
        "a number in its shape isn't finite.",
        "Replace each `inf` and `nan`.",
    ),
    (
        "leds = [7, 0]\npoint = [1, 1, 1]",
        "its `leds` run backwards. Use `leds = [0, 7]`,",
        "and turn its shape round instead.",
    ),
    (
        "leds = [-1, 7]\npoint = [1, 1, 1]",
        "its `leds` are -1 to 7, and no zone has those.",
        "Count them from 0 in the zone.",
    ),
    (
        "leds = [0, 10000]\npoint = [1, 1, 1]",
        "it takes the file over 10000 LEDs, the most it can have.",
        "Check its `leds`, or take some parts out.",
    ),
    (
        // The top LED is the third, and only it is too high.
        "leds = [4, 7]\nring = { centre = [50, 25, 195], radius = 10, facing = '-y', start = 180, clockwise = true }",
        "LED 6 is at [50, 25, 205], outside the layout.",
        "between [0, 0, 0] and the layout's size, [100, 50, 200].",
    ),
    (
        "leds = [0, 7]\nline = { from = [1, 1, 1], to = [1, -0.5, 1] }",
        "LED 5 is at [1, -0.07, 1], outside the layout.",
        "between [0, 0, 0] and the layout's size, [100, 50, 200].",
    ),
    (
        "leds = [4294967295, 4294967295]\npoint = [1, 1, 201]",
        "LED 4294967295 is at [1, 1, 201], outside the layout.",
        "between [0, 0, 0] and the layout's size, [100, 50, 200].",
    ),
];

#[test]
fn each_mistake_in_a_part_names_it_without_openrgb() {
    with_no_devices(|port| {
        for (fields, start, end) in SHAPES {
            let first = point("fine", "Hub", "One", "[0, 0]");
            let file = layout(&[first, part("top fan", "Hub", "Ring", fields)]);
            let text = error(check(port, "shapes", file));
            let start = format!("The file has a mistake:\n\nPart 2, top fan: {start}");
            assert!(text.starts_with(&start), "{text}");
            let end = format!("{end}\n\nThe devices weren't checked. {NO_DEVICES}");
            assert!(text.ends_with(&end), "{text}");
        }
    });
}

/// The device, its location, the zone, and the LEDs, then the start and the end of the error, where
/// `/` is a line break.
const TARGETS: &str = "hub||Ring|0, 0|No device is named hub. Use a name|\u{fffd}[2J/  Static
    RAM||Stick|0, 0|2 devices are named RAM. Choose one with `location` and a|:/  address 0x19/  address 0x1a
    RAM|0x2|Stick|0, 0|No device named RAM has 0x2 in its location. Use|\u{fffd}[2J (USB 5)/  Static (USB 6)
    RAM|0x1|Stick|0, 0|2 devices named RAM have 0x1 in their location. Use|:/  address 0x19/  address 0x1a
    Hub||ring|0, 0|Hub has no zone named ring. Use a name|zones are:/  Ring/  One/  Spare
    Hub||Spare|0, 0|Spare has no LEDs. Set how|zones are:/  Ring/  One/  Spare
    Hub||Ring|0, 8|Ring has 8 LEDs.|Use `leds` with numbers from 0 to 7.
    Hub||One|1, 1|One has 1 LED.|Use `leds = [0, 0]`.
    Twins||Fan|0, 0|Twins has more than one zone named Fan. Choose|zones are:/  Fan/  Fan
    Dark||Ring|0, 0|Dark has no LEDs. Set how|or choose another device.
    Odd||Ring|0, 0|OpenRGB gives Odd 5 LEDs, but its zones add up to 44.|or choose another device.
    Static||Ring|0, 0|Static has no mode that|Choose another device.";

#[test]
fn each_part_that_does_not_fit_the_devices_is_named_and_nothing_is_sent() {
    let server = server();
    for mistake in TARGETS.lines() {
        let fields: Vec<_> = mistake.trim_start().split('|').collect();
        let [device, location, zone, leds, start, end] = fields[..] else {
            panic!("{mistake}");
        };
        let mut rest = format!("leds = [{leds}]\npoint = [1, 1, 1]");
        if !location.is_empty() {
            rest.push_str(&format!("\nlocation = '{location}'"));
        }
        let file = layout(&[part("top fan", device, zone, &rest)]);
        let text = error(check(server.port(), "targets", file));
        let start = format!("The file has a mistake:\n\nPart 1, top fan: {start}");
        assert!(text.starts_with(&start), "{text}");
        let end = format!("{}\n", end.replace('/', "\n"));
        assert!(text.ends_with(&end), "{text}");
        assert!(!text.contains("nothing has changed"), "{text}");
    }
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn an_led_in_two_parts_names_both() {
    let stick = |name, location: &str, leds| {
        let rest = format!("location = '{location}'\nleds = {leds}\npoint = [1, 1, 1]");
        part(name, "RAM", "Stick", &rest)
    };
    let server = server();
    let same = [
        point("a", "Hub", "Ring", "[0, 4]"),
        point("b", "Hub", "Ring", "[3, 7]"),
    ];
    let expected = "The file has a mistake:\n\nPart 2, b: LEDs 3 to 4 of Ring are also in Part 1, \
                    a. Keep each LED in only one part.\n";
    assert_eq!(
        error(check(server.port(), "clash", layout(&same))),
        expected
    );
    // Without OpenRGB, the same names are enough to tell.
    let text = with_openrgb_closed(|port| error(check(port, "clash", layout(&same))));
    let expected = format!("{expected}\nThe devices weren't checked. {CLOSED}");
    assert_eq!(text, expected);

    // Two pieces of one location are the same device, and only OpenRGB can tell.
    let pieces = [
        stick("a", "0x19", "[0, 1]"),
        stick("b", "address 0x19", "[1, 2]"),
    ];
    let text = error(check(server.port(), "clash", layout(&pieces)));
    let expected = "Part 2, b: LED 1 of Stick is also in Part 1, a.";
    assert!(text.contains(expected), "{text}");

    let apart = [
        stick("a", "0x19", "[0, 1]"),
        stick("b", "0x1a", "[0, 1]"),
        stick("c", "0x19", "[2, 3]"),
        point("d", "Hub", "Ring", "[0, 0]"),
        point("e", "Hub", "One", "[0, 0]"),
    ];
    printed(check(server.port(), "clash", layout(&apart)));
    assert!(server.changes().is_empty(), "{:?}", server.changes());
}

#[test]
fn every_mistake_is_listed_in_the_order_of_the_file() {
    let server = server();
    let file = layout(&[
        point("a", "Hub", "ring", "[0, 0]"),
        part("b", "Hub", "Ring", "leds = [0, 9]\npoint = [1, 1, 201]"),
        part("c", "Hub", "Ring", "leds = [0, 0]"),
    ]);
    let text = error(check(server.port(), "order", file));
    let mistakes: Vec<_> = text.split("\n\n").collect();
    let starts = [
        "The file has 5 mistakes:",
        "Part 1, a: Hub has no zone named ring.",
        "Part 2, b: LED 0 is at [1, 1, 201], outside the layout.",
        "Part 2, b: Ring has 8 LEDs.",
        "Part 3, c: it has no shape.",
        "Part 3, c: LED 0 of Ring is also in Part 2, b.",
    ];
    assert_eq!(mistakes.len(), starts.len(), "{text}");
    for (mistake, start) in mistakes.iter().zip(starts) {
        assert!(mistake.starts_with(start), "{text}");
    }

    // Only the first 20 are shown.
    let parts = vec![part("a", "Hub", "Ring", ""); 23];
    let text = error(check(server.port(), "order", layout(&parts)));
    assert!(text.starts_with("The file has 23 mistakes:"), "{text}");
    assert_eq!(text.matches("missing field").count(), 20);
    let end = "Correct these to see the rest. More mistakes: 3.\n";
    assert!(text.ends_with(end), "{text}");
}

#[test]
fn a_missing_device_is_one_mistake_that_names_its_parts() {
    let server = FakeServer::start(
        list("Hub @ USB 1: Ring 8 = 8\n RAM @ a: Stick 4 = 4"),
        Fault::None,
    );
    let stick = |name, location| {
        let rest = format!("location = '{location}'\nleds = [0, 0]\npoint = [1, 1, 1]");
        part(name, "RAM", "Stick", &rest)
    };
    let lamp = |led: usize| {
        point(
            &format!("lamp {led}"),
            "Lamp",
            "Z",
            &format!("[{led}, {led}]"),
        )
    };
    let mut parts: Vec<_> = (0..25).map(lamp).collect();
    parts.push(point("ring", "Hub", "ring", "[0, 0]"));
    parts.extend([stick("low", "b"), stick("high", "c")]);
    let text = error(check(server.port(), "missing", layout(&parts)));
    let lamps: String = (0..25)
        .map(|led| format!("\n  Part {}, lamp {led}", led + 1))
        .collect();
    let expected = format!(
        "The file has 4 mistakes:\n\nNo device is named Lamp. Use a name exactly as it's listed. \
         These parts need it:{lamps}\n\nPart 26, ring: Hub has no zone named ring. Use a name \
         exactly as it's listed. Its zones are:\n  Ring\n\nPart 27, low: No device named RAM has b \
         in its location. Use a piece of a location that's listed.\n\nPart 28, high: No device \
         named RAM has c in its location. Use a piece of a location that's listed.\n\nOpenRGB has \
         found:\n  Hub (USB 1)\n  RAM (a)\n"
    );
    assert_eq!(text, expected);
}

#[test]
fn a_file_over_a_limit_is_refused_before_openrgb_is_asked() {
    let server = server();
    let refused = |contents: &str, expected: &str| {
        let text = error(check(server.port(), "limits", contents));
        assert_eq!(text, format!("{expected}\n"));
        assert_eq!(server.connections(), 0);
    };
    let fine = layout(&[point("a", "Hub", "Ring", "[0, 7]")]);
    let room = 256 * 1024 - fine.len() - 1;
    let filled = |extra| format!("{fine}#{}", "a".repeat(room + extra));
    refused(
        &filled(1),
        "The file is bigger than 256 KiB, the most it can be. Take out some parts or comments.",
    );
    refused(
        &layout(&vec!["[[part]]\n".to_owned(); 501]),
        "The file has 501 parts, and the most it can have is 500. Take some out.",
    );
    printed(check(server.port(), "limits", filled(0)));

    // Rounding puts one of these LEDs a hair past the side, which still counts as inside.
    let line = "leds = [0, 5]\nline = { from = [0.1, 1, 1], to = [0.1, 1, 9] }";
    let edge = part("a", "Hub", "Ring", line);
    printed(check(
        server.port(),
        "limits",
        format!("size = [0.1, 9, 9]\n{edge}"),
    ));

    // The LEDs of every part count towards the limit.
    let long = [
        point("a", "Hub", "Ring", "[0, 5999]"),
        point("b", "Hub", "One", "[0, 4000]"),
    ];
    let text = error(check(server.port(), "limits", layout(&long)));
    assert!(text.contains("Part 2, b: it takes the file over"), "{text}");
}

#[test]
fn a_file_that_makes_no_sense_says_where_and_prints_nothing_unsafe() {
    let deep = format!("a = {}", "[".repeat(100_000));
    for (contents, start) in [
        (
            "size = [1, 1, 1",
            "Line 1 has a mistake: unclosed array, expected `]`.",
        ),
        (
            "\n[[parts]]",
            "Line 2 has a mistake: unknown field `parts`,",
        ),
        (
            "size = [1, 1, 1]\n[part]",
            "Line 2 has a mistake: invalid type: map,",
        ),
        ("part = []", "The file has a mistake: missing field `size`."),
        (
            &deep,
            "Line 1 has a mistake: cannot recurse further; max recursion",
        ),
        (
            "\"\\u001b[2J\\n\\u202e\" = 1",
            "Line 1 has a mistake: unknown field `\u{fffd}[2J \u{fffd}`,",
        ),
    ] {
        let text = with_no_devices(|port| error(check(port, "sense", contents)));
        assert!(text.starts_with(start), "{text}");
        assert!(
            text.contains("Correct it, then check the file again."),
            "{text}"
        );
    }
    with_no_devices(|port| {
        let text = error(check(port, "sense", b"\xff\xfe"));
        assert!(text.starts_with("The file isn't UTF-8 text."), "{text}");
        let text = error(check_file(port, Path::new("no-such\u{1b}.toml")));
        let start = "no-such\u{fffd}.toml couldn't be read. Check its name,";
        assert!(text.starts_with(start), "{text}");
        // The names in a part are cleaned too, and a layout has to have a size.
        let bad = "size = [1, 0, nan]\n[[part]]\nname = \"a\\u001b[2J\"\n\"\\u001b\" = 1";
        let text = error(check(port, "sense", bad));
        assert!(
            text.contains("The layout's `size` needs three finite numbers above 0."),
            "{text}"
        );
        let named = "Part 1, a\u{fffd}[2J: unknown field `\u{fffd}`";
        assert!(text.contains(named), "{text}");
    });
}

#[test]
fn a_list_with_too_many_or_too_few_numbers_is_a_mistake() {
    let fine = point("a", "Hub", "Ring", "[0, 7]");
    let ring = "radius = 1, facing = 'x', start = 0, clockwise = true }";
    with_no_devices(|port| {
        for size in [
            "[100, 50, 200, 1]",
            "[100,5, 50, 200]",
            "[100, 50]",
            "[]",
            "[inf, 50, 200]",
            "[100, 0, 200]",
            "[100, 50, -200]",
        ] {
            let text = error(check(port, "count", format!("size = {size}\n{fine}")));
            let start = "The file has a mistake:\n\nThe layout's `size` needs three finite numbers";
            assert!(text.starts_with(start), "{size}: {text}");
        }
        for (fields, place) in [
            ("leds = [0, 1, 2]\npoint = [1, 1, 1]".to_owned(), "leds"),
            ("leds = [0, 1]\npoint = [1, 1, 1, 1]".to_owned(), "point"),
            (
                "leds = [0, 1]\nline = { from = [1, 1, 1, 1], to = [1, 1, 1] }".to_owned(),
                "line.from",
            ),
            (
                "leds = [0, 1]\nline = { from = [1, 1, 1], to = [1, 1, 1, 1] }".to_owned(),
                "line.to",
            ),
            (
                format!("leds = [0, 1]\nring = {{ centre = [9, 9, 9, 9], {ring}"),
                "ring.centre",
            ),
        ] {
            let text = error(check(
                port,
                "count",
                layout(&[part("a", "Hub", "Ring", &fields)]),
            ));
            let start = "The file has a mistake:\n\nPart 1, a: invalid length";
            assert!(text.starts_with(start), "{text}");
            assert!(text.contains(&format!("in `{place}`. Correct")), "{text}");
        }
    });
}

#[test]
fn text_that_is_too_long_is_a_mistake_that_does_not_print_it() {
    let fields = |long: &str, text: &str| {
        let fields = ["name", "device", "zone", "location"].map(|field| {
            let text = if field == long { text } else { "Short" };
            format!("{field} = '{text}'\n")
        });
        let rest = "leds = [0, 0]\npoint = [1, 1, 1]\n";
        layout(&[format!("[[part]]\n{}{rest}", fields.concat())])
    };
    with_no_devices(|port| {
        for field in ["name", "device", "zone", "location"] {
            // Two bytes each, because the limit counts characters.
            let output = check(port, "text", fields(field, &"é".repeat(500)));
            assert_eq!(output.status.code(), Some(3), "{field}");

            let text = error(check(port, "text", fields(field, &"é".repeat(501))));
            let part = if field == "name" {
                "Part 1"
            } else {
                "Part 1, Short"
            };
            let start = format!(
                "The file has a mistake:\n\n{part}: its `{field}` has 501 characters, and the most \
                 it can have is 500. Shorten it.\n\nThe devices weren't checked."
            );
            assert!(text.starts_with(&start), "{text}");
            assert!(!text.contains('é'), "{text}");
        }
    });
}

#[test]
fn a_long_name_is_not_copied_for_each_part_that_shares_its_leds() {
    let mut parts = vec![point("a", "H", "R", "[0, 0]"); 500];
    parts[0] = point(&"n".repeat(200_000), "H", "R", "[0, 0]");
    let text = with_no_devices(|port| error(check(port, "copies", layout(&parts))));
    let start = "The file has 499 mistakes:\n\nPart 1: its `name` has 200000 characters,";
    assert!(text.starts_with(start), "{}", text.len());
    assert!(
        text.contains("Part 3, a: LED 0 of R is also in Part 2, a."),
        "{}",
        text.len()
    );
    assert!(text.len() < 5_000, "{}", text.len());
}

#[test]
fn what_the_toml_reader_quotes_is_cut_short() {
    let long = "n".repeat(100_000);
    let in_part = |rest: &str| layout(&[part("a", "Hub", "Ring", rest)]);
    with_no_devices(|port| {
        for (contents, start) in [
            (format!("{long} = 1"), "Line 1 has a mistake: unknown"),
            (format!("size = '{long}'"), "Line 1 has a mistake: invalid"),
            (in_part(&format!("{long} = 1")), "The file has a mistake:"),
            (
                in_part(&format!("leds = '{long}'")),
                "The file has a mistake:",
            ),
        ] {
            let text = error(check(port, "quotes", contents));
            assert!(text.starts_with(start), "{}", text.len());
            assert!(text.contains("nnn…. Correct"), "{}", text.len());
            assert!(text.len() < 1_000, "{}", text.len());
        }
    });
}
