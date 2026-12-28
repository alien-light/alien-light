//! What the program prints when OpenRGB behaves.

use std::{process::Stdio, time::Duration};

use alien_light_openrgb_fake::{Device, FakeServer, Fault, Zone, sample_devices};
use serde_json::{Value, json};

use crate::{devices, printed, run};

/// A name that tries to clear the screen, set the window's title, and reorder what follows.
const HOSTILE: &str = "\u{1b}[2J\u{9b}31m\u{1b}]0;x\u{7}a\r\nb\u{7f}\u{202e}c\u{2066}d\u{2028}é";

/// A device that uses the hostile name wherever a name goes.
fn hostile_device() -> Device {
    Device {
        name: HOSTILE.to_owned(),
        vendor: HOSTILE.to_owned(),
        description: HOSTILE.to_owned(),
        modes: vec![HOSTILE.to_owned()],
        zones: vec![Zone {
            name: HOSTILE.to_owned(),
            leds: 1,
            ..Zone::default()
        }],
        leds: 1,
        ..Device::default()
    }
}

#[test]
fn text_shows_each_device() {
    let expected = "\
Fan Hub
  Vendor:       Example Fans
  Description:  A hub for four fans
  LEDs:         20
  Zones:        Inner ring (8 LEDs)
                Outer ring (12 LEDs)
                Spare header (0 LEDs)
  Modes:        Direct
                Rainbow (active)
                Off

Desk Lamp
  Vendor:       Example Lamps
  Description:  A lamp
  LEDs:         0
  Zones:        none
  Modes:        none
";
    assert_eq!(printed(run(sample_devices(), Fault::None, &[])), expected);
}

#[test]
fn json_holds_the_same_facts() {
    let text = printed(run(sample_devices(), Fault::None, &["--json"]));
    let expected = json!({
        "devices": [
            {
                "name": "Fan Hub", "vendor": "Example Fans",
                "description": "A hub for four fans", "led_count": 20,
                "zones": [
                    { "name": "Inner ring", "led_count": 8 },
                    { "name": "Outer ring", "led_count": 12 },
                    { "name": "Spare header", "led_count": 0 },
                ],
                "modes": [
                    { "name": "Direct", "active": false },
                    { "name": "Rainbow", "active": true },
                    { "name": "Off", "active": false },
                ],
            },
            {
                "name": "Desk Lamp", "vendor": "Example Lamps",
                "description": "A lamp", "led_count": 0, "zones": [], "modes": [],
            },
        ],
    });
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
}

#[test]
fn a_hostile_name_cannot_reach_the_terminal() {
    let safe = "�[2J�31m�]0;x�a��b��c�d�é";
    let expected = format!(
        "{safe}\n  Vendor:       {safe}\n  Description:  {safe}\n  LEDs:         1\n  \
         Zones:        {safe} (1 LED)\n  Modes:        {safe} (active)\n"
    );
    let text = printed(run(vec![hostile_device()], Fault::None, &[]));
    assert_eq!(text, expected);
}

#[test]
fn json_keeps_a_hostile_name_but_escapes_it() {
    let text = printed(run(vec![hostile_device()], Fault::None, &["--json"]));
    let harmless = |c| matches!(c, '\n' | ' '..='~' | 'é');
    assert!(text.chars().all(harmless), "{text:?}");
    let list: Value = serde_json::from_str(&text).unwrap();
    for place in [
        "name",
        "vendor",
        "description",
        "zones/0/name",
        "modes/0/name",
    ] {
        let name = list.pointer(&format!("/devices/0/{place}")).unwrap();
        assert_eq!(name, HOSTILE, "{place}");
    }
}

#[test]
fn no_devices_is_not_an_error() {
    let text = printed(run(Vec::new(), Fault::None, &[]));
    assert_eq!(
        text,
        "OpenRGB hasn't found any devices. Check that they're connected, then choose Rescan \
         Devices in OpenRGB.\n"
    );
    let text = printed(run(Vec::new(), Fault::None, &["--json"]));
    assert_eq!(text, "{\n  \"devices\": []\n}\n");
}

#[test]
fn a_closed_pipe_ends_quietly() {
    for extra in [&[][..], &["--json"]] {
        // The wait leaves time to close the pipe before the program prints.
        let fault = Fault::Slow(Duration::from_millis(200));
        let server = FakeServer::start(sample_devices(), fault);
        let mut command = devices(server.port(), extra);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        drop(child.stdout.take());
        assert_eq!(printed(child.wait_with_output().unwrap()), "");
    }
}
