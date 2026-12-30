//! `alien-light check`, which says what's wrong with a layout. It only reads from OpenRGB.

use std::{fmt::Write, path::Path, ptr};

use alien_light_openrgb::Device;
use anyhow::{Result, bail};

use crate::{
    devices::{NONE_FOUND, PATIENCE, advice},
    layout::{self, Layout, Mistake, Part},
    run::{Missing, find, list_names, name_at, no_such_device},
    target::Target,
    untrusted::clean,
};

/// How many mistakes to show at once.
const SHOWN: usize = 20;

/// What `check` found out about a file without mistakes.
pub(crate) struct Report {
    pub(crate) text: String,
    /// Whether the file was compared with the devices.
    pub(crate) compared: bool,
}

/// Reads a file's parts without OpenRGB. A mistake that shows without it is an error.
pub(crate) fn alone(path: &Path) -> Result<Vec<Part>> {
    without_mistakes(layout::read(path)?, None, None)
}

/// Compares a layout with the devices in `found`, and returns its parts. A mistake is an error,
/// which is [`Missing`] if missing devices are all that's wrong. `none` says why `found` is empty,
/// if it is.
pub(crate) fn against(layout: Layout, found: &[Device], none: &str) -> Result<Vec<Part>> {
    if !found.is_empty() {
        return without_mistakes(layout, Some(found), None);
    }
    let parts = without_mistakes(layout, None, Some(none))?;
    // Without a part, there's no device to wait for.
    if !parts.is_empty() {
        bail!(Missing::new(parts.iter().map(device_name), none.to_owned()));
    }
    Ok(parts)
}

/// Names the device that a part needs, with the layout's piece of its location.
fn device_name(part: &Part) -> String {
    name_at(&part.target.device, part.target.location.as_deref())
}

/// Returns the parts if there are no mistakes in the file, between its parts, or against the
/// devices in `found`. `unchecked` says why there are none, for the error.
fn without_mistakes(
    layout: Layout,
    found: Option<&[Device]>,
    unchecked: Option<&str>,
) -> Result<Vec<Part>> {
    let Layout {
        parts,
        mut mistakes,
    } = layout;
    let mut checked: Vec<(&Part, Option<&Device>)> = Vec::new();
    // Each reason that a device is missing, with the parts it's for.
    let mut missing: Vec<(String, Vec<&Part>)> = Vec::new();
    for part in &parts {
        let device = part.target.find(found.unwrap_or_default());
        let reason = found.and_then(|found| why_missing(&part.target, found));
        let is_missing = reason.is_some();
        if let Some(reason) = reason {
            match missing.iter_mut().find(|(known, _)| *known == reason) {
                Some((_, needed_by)) => needed_by.push(part),
                None => missing.push((reason, vec![part])),
            }
        }
        let problem = match &device {
            // Without a list, every device would look wrong.
            _ if found.is_none() || is_missing => None,
            Ok(device) => part
                .target
                .first_led(device)
                .err()
                .map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        let device = device.ok();
        let clash = checked
            .iter()
            .find_map(|&(other, theirs)| clash(part, device, other, theirs));
        mistakes.extend(problem.into_iter().chain(clash).map(|text| Mistake {
            number: part.number,
            text: format!("{}: {text}", part.label),
        }));
        checked.push((part, device));
    }
    mistakes.extend(missing.iter().filter_map(|(reason, needed_by)| {
        let text = match needed_by[..] {
            [part] => format!("{}: {reason}", part.label),
            _ => {
                let labels: Vec<_> = needed_by.iter().map(|part| &*part.label).collect();
                format!("{reason} These parts need it:\n  {}", labels.join("\n  "))
            }
        };
        let number = needed_by.first()?.number;
        Some(Mistake { number, text })
    }));
    // The sort is stable, so each part's mistakes stay in order.
    mistakes.sort_by_key(|mistake| mistake.number);
    if !mistakes.is_empty() {
        let mut text = list(&mistakes, unchecked)?;
        if let Some(found) = found
            && !missing.is_empty()
        {
            // A name is enough, unless a device with the right name has another location.
            let mut parts = missing.iter().flat_map(|(_, needed_by)| needed_by);
            let by_location = parts.any(|part| !find(found, &part.target.device).is_empty());
            write!(text, "\n\n{}", list_names(found, by_location))?;
        }
        if mistakes.len() == missing.len() {
            let parts = missing.iter().flat_map(|(_, needed_by)| needed_by);
            bail!(Missing::new(parts.map(|part| device_name(part)), text));
        }
        bail!(text);
    }
    Ok(parts)
}

/// Checks a file, and compares it with the devices if OpenRGB lists any. A mistake is an error.
pub(crate) fn run(path: &Path, port: u16) -> Result<Report> {
    let layout = layout::read(path)?;
    let (found, unchecked) = match alien_light_openrgb::devices(port, PATIENCE) {
        Ok(found) if found.is_empty() => (None, Some(NONE_FOUND)),
        Ok(found) => (Some(found), None),
        Err(error) => (None, Some(advice(&error))),
    };
    let parts = without_mistakes(layout, found.as_deref(), unchecked)?;
    let leds = parts.iter().map(|part| {
        let leds = part.target.leds;
        u64::from(leds.last.saturating_sub(leds.first)).saturating_add(1)
    });
    let counts = format!("Parts: {}. LEDs: {}.", parts.len(), leds.sum::<u64>());
    Ok(Report {
        text: match unchecked {
            None => format!("The file is fine, and fits your devices. {counts}\n"),
            Some(advice) => format!(
                "The file is fine by itself, but the devices weren't checked. {counts}\n{advice}\n"
            ),
        },
        compared: unchecked.is_none(),
    })
}

/// Says why no device could be the one that's meant, or returns `None` if one could. A list of the
/// devices comes at the end of the error.
fn why_missing(target: &Target, found: &[Device]) -> Option<String> {
    if !target.fitting(found).is_empty() {
        return None;
    }
    let piece = target.location.as_deref().map(clean);
    Some(match piece {
        Some(piece) if !find(found, &target.device).is_empty() => format!(
            "No device named {} has {piece} in its location. Use a piece of a location that's \
             listed.",
            clean(&target.device)
        ),
        _ => no_such_device(&target.device, target.asker.so),
    })
}

/// Says which LEDs a part shares with an earlier one, if any.
fn clash(
    part: &Part,
    device: Option<&Device>,
    other: &Part,
    theirs: Option<&Device>,
) -> Option<String> {
    let (ours, others) = (&part.target, &other.target);
    let same_device = match (device, theirs) {
        // Two pieces of one location can name the same device.
        (Some(device), Some(theirs)) => ptr::eq(device, theirs),
        _ => ours.device == others.device && ours.location == others.location,
    };
    let first = ours.leds.first.max(others.leds.first);
    let last = ours.leds.last.min(others.leds.last);
    if !same_device || ours.zone != others.zone || first > last {
        return None;
    }
    let which = if first == last {
        format!("LED {first} of {} is", clean(&ours.zone))
    } else {
        format!("LEDs {first} to {last} of {} are", clean(&ours.zone))
    };
    Some(format!(
        "{which} also in {}. Keep each LED in only one part.",
        other.label
    ))
}

/// Lists the mistakes, and says if the devices weren't checked.
fn list(mistakes: &[Mistake], unchecked: Option<&str>) -> Result<String> {
    let mut text = match mistakes.len() {
        1 => "The file has a mistake:".to_owned(),
        count => format!("The file has {count} mistakes:"),
    };
    for mistake in mistakes.iter().take(SHOWN) {
        write!(text, "\n\n{}", mistake.text)?;
    }
    let more = mistakes.len().saturating_sub(SHOWN);
    if more > 0 {
        write!(
            text,
            "\n\nCorrect these to see the rest. More mistakes: {more}."
        )?;
    }
    if let Some(advice) = unchecked {
        write!(text, "\n\nThe devices weren't checked. {advice}")?;
    }
    Ok(text)
}
