//! Finds the LEDs that someone asked for among the devices OpenRGB lists.

use std::iter;

use alien_light_openrgb::{Device, Zone};
use anyhow::{Result, bail};

use crate::{
    devices::NONE_FOUND,
    run::{Problem, check, find, list_names, no_such_device},
    untrusted::clean,
};

/// How a mistake is worded for whoever asked: what didn't happen, and what to correct.
pub(crate) struct Asker {
    pub(crate) so: &'static str,
    pub(crate) and: &'static str,
    pub(crate) location: &'static str,
    pub(crate) leds: &'static str,
    /// How to choose the LED of a zone that has only one.
    pub(crate) only_led: &'static str,
}

/// Some LEDs of one device, as someone asked for them.
#[derive(Clone)]
pub(crate) struct Target {
    /// Who asked, which decides how a mistake is worded.
    pub(crate) asker: &'static Asker,
    /// The device's name.
    pub(crate) device: String,
    /// A piece of the device's location, which tells apart devices that share a name.
    pub(crate) location: Option<String>,
    /// The name of one of its zones.
    pub(crate) zone: String,
    pub(crate) leds: Leds,
}

/// The first and last LED, counted from 0 in the zone. The first is never after the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Leds {
    pub(crate) first: u32,
    pub(crate) last: u32,
}

impl Leds {
    /// Reads a range, such as `0-7`, or one number.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let (first, last) = text.split_once('-').unwrap_or((text, text));
        let (Ok(first), Ok(last)) = (first.parse(), last.parse()) else {
            return Err("use a range such as 0-7, or one number such as 3".to_owned());
        };
        if first > last {
            return Err(format!(
                "the range runs backwards, so use {last}-{first} instead"
            ));
        }
        Ok(Self { first, last })
    }
}

impl Target {
    /// Finds the one device that's meant.
    pub(crate) fn find<'a>(&self, found: &'a [Device]) -> Result<&'a Device> {
        if found.is_empty() {
            bail!(NONE_FOUND);
        }
        let named = find(found, &self.device);
        if named.is_empty() {
            let missing = no_such_device(&self.device, self.asker.so);
            bail!("{missing} {}", list_names(found, false));
        }
        let fitting = self.fitting(found);
        if let [device] = fitting[..] {
            return Ok(device);
        }
        let name = clean(&self.device);
        let Asker { so, location, .. } = self.asker;
        let count = fitting.len();
        let locations = named.iter().map(|device| clean(&device.location));
        let locations = locations.collect::<Vec<_>>().join("\n  ");
        match self.location.as_deref().map(clean) {
            None => bail!(
                "{count} devices are named {name}{so}. Choose one with {location} and a piece of \
                 its location. They're at:\n  {locations}"
            ),
            Some(piece) if fitting.is_empty() => bail!(
                "No device named {name} has {piece} in its location{so}. Use a piece of a \
                 location that's listed:\n  {locations}"
            ),
            Some(piece) => bail!(
                "{count} devices named {name} have {piece} in their location{so}. Use a \
                 piece that only one of these has:\n  {locations}"
            ),
        }
    }

    /// Finds every device that could be the one that's meant.
    pub(crate) fn fitting<'a>(&self, found: &'a [Device]) -> Vec<&'a Device> {
        let named = find(found, &self.device);
        let Some(piece) = &self.location else {
            return named;
        };
        // Go by what `alien-light devices` shows. A whole location comes first, because it can
        // also be a piece of another, as `/dev/hidraw1` is of `/dev/hidraw10`.
        let mut fitting = named.clone();
        fitting.retain(|device| clean(&device.location) == *piece);
        if fitting.is_empty() {
            fitting = named;
            fitting.retain(|device| clean(&device.location).contains(piece));
        }
        fitting
    }

    /// Finds where the first of the LEDs is among all of the device's, and checks that the device
    /// has them all and can take a colour for each.
    pub(crate) fn first_led(&self, device: &Device) -> Result<usize> {
        let name = clean(&device.name);
        let Asker {
            so,
            and,
            leds,
            only_led,
            ..
        } = self.asker;
        match check(device) {
            Ok(_) => {}
            Err(Problem::NoLeds) => bail!(
                "{name} has no LEDs{so}. Set how many it has in OpenRGB, or choose another \
                 device."
            ),
            Err(_) => bail!(
                "{name} has no mode that Alien Light can set each LED's colour in{so}. Choose \
                 another device."
            ),
        }
        let zones = &device.zones;
        let mut matching = zones.iter().enumerate();
        let mut matching = iter::from_fn(|| matching.find(|(_, zone)| zone.name == self.zone));
        let zone_name = clean(&self.zone);
        let Some((place, zone)) = matching.next() else {
            bail!(
                "{name} has no zone named {zone_name}{so}. Use a name exactly \
                 as it's listed. {}",
                list_zones(zones)
            );
        };
        if matching.next().is_some() {
            bail!(
                "{name} has more than one zone named {zone_name}{so}. Choose a \
                 zone with a name of its own. {}",
                list_zones(zones)
            );
        }
        let Some(end) = zone.led_count.checked_sub(1) else {
            bail!(
                "{zone_name} has no LEDs{so}. Set how many it has in OpenRGB, \
                 or choose another zone. {}",
                list_zones(zones)
            );
        };
        if self.leds.last > end {
            let (unit, fix) = if end == 0 {
                ("LED", (*only_led).to_owned())
            } else {
                ("LEDs", format!("{leds} with numbers from 0 to {end}"))
            };
            bail!("{zone_name} has {} {unit}{so}. Use {fix}.", zone.led_count);
        }
        // OpenRGB puts the zones' LEDs one after another, but counts only one LED of a zone whose
        // size is for effects alone. So where a zone starts is known only if the counts add up.
        let count = |zones: &[Zone]| -> u64 { zones.iter().map(|z| u64::from(z.led_count)).sum() };
        let total = count(zones);
        if total != u64::from(device.led_count) {
            bail!(
                "OpenRGB gives {name} {} LEDs, but its zones add up to {total}. So Alien Light \
                 can't tell which ones are in {zone_name}{and}. Check the size \
                 of each zone in OpenRGB, or choose another device.",
                device.led_count
            );
        }
        let before = count(zones.get(..place).unwrap_or_default());
        Ok(usize::try_from(
            before.saturating_add(self.leds.first.into()),
        )?)
    }
}

fn list_zones(zones: &[Zone]) -> String {
    if zones.is_empty() {
        return "OpenRGB gives it no zones, so choose another device.".to_owned();
    }
    let zones = zones.iter().map(|zone| clean(&zone.name));
    format!(
        "Its zones are:\n  {}",
        zones.collect::<Vec<_>>().join("\n  ")
    )
}
