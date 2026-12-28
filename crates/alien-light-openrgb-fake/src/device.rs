//! The devices a fake server lists, and how OpenRGB 1.1 describes one.

use std::iter::repeat;

/// Fills each number that Alien Light reads past, so reading one by mistake shows.
const UNUSED: u32 = 0xa5a5_a5a5;

/// A device the fake server lists.
#[derive(Clone, Debug, Default)]
pub struct Device {
    /// The ID that stays the same when the list changes.
    pub id: u32,
    /// The device's name.
    pub name: String,
    /// Who made it.
    pub vendor: String,
    /// What it is.
    pub description: String,
    /// The serial number, which Alien Light must never show.
    pub serial: String,
    /// Where it's connected, which Alien Light must never show.
    pub location: String,
    /// The place in `modes` of the mode it's in.
    pub active_mode: i32,
    /// The names of its modes.
    pub modes: Vec<String>,
    /// What each mode in `modes` colours, in the same order: 1 is each LED, 2 is up to the mode,
    /// and 0 is nothing. A mode without one here gets a number that means nothing.
    pub colour_modes: Vec<u32>,
    /// Its zones.
    pub zones: Vec<Zone>,
    /// How many LEDs it has.
    pub leds: u16,
}

/// A part of a device.
#[derive(Clone, Debug, Default)]
pub struct Zone {
    /// The zone's name.
    pub name: String,
    /// How many LEDs it has.
    pub leds: u32,
    /// The height and width of its map of LEDs, if it has one.
    pub matrix: Option<(u32, u32)>,
    /// The names of its segments.
    pub segments: Vec<String>,
    /// The names of the modes that are its own.
    pub modes: Vec<String>,
}

/// Returns a fan hub with three zones, and a lamp with none.
#[must_use]
pub fn sample_devices() -> Vec<Device> {
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect();
    let hub = Device {
        id: 7,
        name: "Fan Hub".to_owned(),
        vendor: "Example Fans".to_owned(),
        description: "A hub for four fans".to_owned(),
        serial: "SERIAL-1234".to_owned(),
        location: "HID: /dev/hidraw9".to_owned(),
        active_mode: 1,
        modes: names(&["Direct", "Rainbow", "Off"]),
        colour_modes: vec![1, 0, 0],
        zones: vec![
            Zone {
                name: "Inner ring".to_owned(),
                leds: 8,
                segments: names(&["Top", "Bottom"]),
                ..Zone::default()
            },
            Zone {
                name: "Outer ring".to_owned(),
                leds: 12,
                matrix: Some((3, 4)),
                modes: names(&["Chase"]),
                ..Zone::default()
            },
            Zone {
                name: "Spare header".to_owned(),
                ..Zone::default()
            },
        ],
        leds: 20,
    };
    let lamp = Device {
        id: 12,
        name: "Desk Lamp".to_owned(),
        vendor: "Example Lamps".to_owned(),
        description: "A lamp".to_owned(),
        serial: "SERIAL-5678".to_owned(),
        location: "I2C: /dev/i2c-9".to_owned(),
        ..Device::default()
    };
    vec![hub, lamp]
}

/// Builds the payload that describes a device, starting with its own size.
///
/// # Panics
///
/// Panics if a text or a list is too long for its size to fit the protocol.
#[must_use]
pub fn describe(device: &Device) -> Vec<u8> {
    let mut out = Vec::new();
    numbers(&mut out, &[UNUSED]);
    text(&mut out, &device.name);
    text(&mut out, &device.vendor);
    text(&mut out, &device.description);
    text(&mut out, "Firmware 1.0");
    text(&mut out, &device.serial);
    text(&mut out, &device.location);
    count(&mut out, device.modes.len());
    out.extend(device.active_mode.to_le_bytes());
    let colour_modes = device.colour_modes.iter().copied();
    for (name, colours) in device.modes.iter().zip(colour_modes.chain(repeat(UNUSED))) {
        mode(&mut out, name, colours);
    }
    count(&mut out, device.zones.len());
    device.zones.iter().for_each(|part| zone(&mut out, part));
    out.extend(device.leds.to_le_bytes());
    for led in 0..device.leds {
        text(&mut out, &format!("LED {led}"));
    }
    out.extend(device.leds.to_le_bytes());
    for _ in 0..device.leds {
        numbers(&mut out, &[UNUSED]);
    }
    count(&mut out, 1);
    text(&mut out, "An LED's other name");
    numbers(&mut out, &[UNUSED]);
    text(&mut out, "The device's other name");
    numbers(&mut out, &[3]);
    out.extend(b"{}\0");

    let size = u32::try_from(out.len() + 4).expect("a test's device should be small");
    [size.to_le_bytes().as_slice(), &out].concat()
}

fn mode(out: &mut Vec<u8>, name: &str, colours: u32) {
    text(out, name);
    // The flags, and the ranges and values of the speed, brightness, and direction.
    numbers(out, &[UNUSED; 10]);
    numbers(out, &[colours]);
    count(out, 1);
    numbers(out, &[UNUSED]);
}

fn zone(out: &mut Vec<u8>, zone: &Zone) {
    text(out, &zone.name);
    // The type, and the fewest and most LEDs it can have.
    numbers(out, &[UNUSED; 3]);
    numbers(out, &[zone.leds]);
    matrix(out, zone.matrix);
    count(out, zone.segments.len());
    for segment in &zone.segments {
        text(out, segment);
        // The type, the first LED, and the number of LEDs.
        numbers(out, &[UNUSED; 3]);
        matrix(out, None);
        numbers(out, &[UNUSED]);
    }
    // The flags, and the active mode.
    numbers(out, &[UNUSED; 2]);
    count(out, zone.modes.len());
    zone.modes.iter().for_each(|name| mode(out, name, UNUSED));
    text(out, "The zone's other name");
}

fn matrix(out: &mut Vec<u8>, size: Option<(u32, u32)>) {
    let Some((height, width)) = size else {
        return count(out, 0);
    };
    let cells = height * width;
    // OpenRGB keeps only the low 16 bits of the size, so a big map's size is wrong.
    let bytes = (8 + cells * 4) & 0xffff;
    count(out, bytes as usize);
    numbers(out, &[height, width]);
    numbers(out, &vec![UNUSED; cells as usize]);
}

fn numbers(out: &mut Vec<u8>, numbers: &[u32]) {
    out.extend(numbers.iter().copied().flat_map(u32::to_le_bytes));
}

fn count(out: &mut Vec<u8>, count: usize) {
    let count = u16::try_from(count).expect("a test's list should be short");
    out.extend(count.to_le_bytes());
}

fn text(out: &mut Vec<u8>, text: &str) {
    count(out, text.len() + 1);
    out.extend(text.as_bytes());
    out.push(0);
}
