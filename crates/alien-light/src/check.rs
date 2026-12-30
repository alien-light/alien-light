//! `alien-light check`, which says what's wrong with a layout. It only reads from OpenRGB.

use std::{fmt::Write, path::Path, ptr};

use alien_light_openrgb::Device;
use anyhow::{Result, bail};

use crate::{
    devices::{NONE_FOUND, PATIENCE, advice},
    layout::{self, Layout, Mistake, Part},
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

/// Compares a layout with the devices in `found`, and returns its parts. A mistake is an error.
pub(crate) fn against(layout: Layout, found: &[Device]) -> Result<Vec<Part>> {
    without_mistakes(layout, Some(found), None)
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
    for part in &parts {
        let device = part.target.find(found.unwrap_or_default());
        let problem = match &device {
            // Without a list, every device would look wrong.
            _ if found.is_none() => None,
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
    // The sort is stable, so each part's mistakes stay in order.
    mistakes.sort_by_key(|mistake| mistake.number);
    if !mistakes.is_empty() {
        bail!(list(&mistakes, unchecked)?);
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
