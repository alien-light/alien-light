//! `alien-light devices`, which lists the devices OpenRGB has found.

use std::time::Duration;

use alien_light_openrgb::{Device, Error, ErrorKind};
use anyhow::Result;
use serde_json::{Value, json};

use crate::untrusted::{clean, escape_json};

/// How long to wait to connect, and then for each reply.
///
/// Windows tries a closed port for about 2 seconds before it reports that nothing listens there.
/// A shorter limit would call a missing OpenRGB slow.
pub(crate) const PATIENCE: Duration = Duration::from_secs(5);

/// What to say when OpenRGB's list is empty.
pub(crate) const NONE_FOUND: &str = "OpenRGB hasn't found any devices. Check that they're \
                                     connected, then choose Rescan Devices in OpenRGB.";

/// Lists the devices as text, or as JSON.
pub(crate) fn list(port: u16, as_json: bool) -> Result<String> {
    let devices = alien_light_openrgb::devices(port, PATIENCE).map_err(explain)?;
    if as_json {
        let list = json!({ "devices": devices.iter().map(to_json).collect::<Vec<_>>() });
        return Ok(escape_json(&format!("{list:#}\n")));
    }
    if devices.is_empty() {
        return Ok(format!("{NONE_FOUND}\n"));
    }
    Ok(devices.iter().map(to_text).collect::<Vec<_>>().join("\n"))
}

/// Puts what to do before what went wrong.
pub(crate) fn explain(error: Error) -> anyhow::Error {
    let advice = advice(&error);
    anyhow::Error::new(error).context(advice)
}

/// Says what happened, then what to do.
fn advice(error: &Error) -> &'static str {
    match error.kind() {
        ErrorKind::NotRunning => {
            "OpenRGB isn't running, or its server is off. Start OpenRGB, then choose Start Server \
             on its SDK Server tab."
        }
        ErrorKind::TooOld => "This OpenRGB is too old. Update it to 1.0 or later.",
        ErrorKind::Timeout => {
            "OpenRGB is too slow to answer. Restart it, and check that it's 1.0 or later."
        }
        ErrorKind::Disconnected => {
            "OpenRGB went away part-way through. Check that it's still running, then try again."
        }
        ErrorKind::Damaged => {
            "The reply is damaged. Check that the port is OpenRGB's, restart OpenRGB, then try \
             again."
        }
        ErrorKind::Refused => {
            "OpenRGB refused a change to a device, so Alien Light has stopped. Restart OpenRGB, \
             then start this again."
        }
        ErrorKind::DeviceGone => {
            "A device is gone from OpenRGB, so Alien Light has stopped. Check that it's connected, \
             then start this again."
        }
        ErrorKind::ListChanged => {
            "OpenRGB's list of devices changed, so Alien Light has stopped. Check the names with \
             `alien-light devices`, then start this again."
        }
        _ => "The devices couldn't be listed. Restart OpenRGB, then try again.",
    }
}

/// Describes a device for an agent. The field names are an interface, so don't change them.
fn to_json(device: &Device) -> Value {
    let zones = device.zones.iter();
    let modes = device.modes.iter().enumerate();
    json!({
        "name": device.name,
        "vendor": device.vendor,
        "description": device.description,
        "led_count": device.led_count,
        "zones": zones
            .map(|zone| json!({ "name": zone.name, "led_count": zone.led_count }))
            .collect::<Vec<_>>(),
        "modes": modes
            .map(|(place, name)| json!({ "name": name, "active": is_active(device, place) }))
            .collect::<Vec<_>>(),
    })
}

/// Describes a device for a person, with one zone or mode on each line.
fn to_text(device: &Device) -> String {
    let zones = device.zones.iter().map(|zone| {
        let unit = if zone.led_count == 1 { "LED" } else { "LEDs" };
        format!("{} ({} {unit})", clean(&zone.name), zone.led_count)
    });
    let modes = device.modes.iter().enumerate().map(|(place, name)| {
        let mark = if is_active(device, place) {
            " (active)"
        } else {
            ""
        };
        format!("{}{mark}", clean(name))
    });
    format!(
        "{}\n  Vendor:       {}\n  Description:  {}\n  LEDs:         {}\n  Zones:        {}\n  \
         Modes:        {}\n",
        clean(&device.name),
        clean(&device.vendor),
        clean(&device.description),
        device.led_count,
        column(zones),
        column(modes),
    )
}

fn is_active(device: &Device, place: usize) -> bool {
    device.active_mode == Some(place)
}

/// Puts each item on its own line, under the first.
fn column(items: impl Iterator<Item = String>) -> String {
    let items: Vec<_> = items.collect();
    if items.is_empty() {
        return "none".to_owned();
    }
    items.join("\n                ")
}
