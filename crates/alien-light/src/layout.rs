//! Reads a layout, which is a file that says where the LEDs in a space are.
//!
//! People share these files, so nothing in one is trusted. Its size and its number of parts are
//! checked before the work that grows with them.

use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use alien_light::{Facing, Point, Shape};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::{
    target::{Asker, Leds, Target},
    untrusted::clean,
};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_PARTS: usize = 500;
/// The most LEDs that all the parts can have together.
const MAX_LEDS: u16 = 10_000;
/// The most characters that a name or a location can have, and that a message quotes from the TOML
/// reader. A location on Windows can be long.
const MAX_TEXT: usize = 500;

/// How far outside the layout a position can be, in millimetres, to leave room for rounding.
const ROUNDING: f64 = 0.001;

/// Words a mistake for someone who's writing a file.
const ASKER: Asker = Asker {
    so: "",
    and: "",
    location: "`location`",
    leds: "`leds`",
    only_led: "`leds = [0, 0]`",
};

/// The file as TOML has it. A part is read later, so an error can name it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLayout {
    /// A list of any length, because the TOML reader drops what's left over from a fixed one here.
    size: Vec<f64>,
    part: Vec<toml::Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPart {
    #[serde(rename = "name")]
    _name: String,
    device: String,
    location: Option<String>,
    zone: String,
    leds: [i64; 2],
    line: Option<Line>,
    ring: Option<Ring>,
    point: Option<Point>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    from: Point,
    to: Point,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ring {
    centre: Point,
    radius: f64,
    #[serde(with = "Side")]
    facing: Facing,
    start: f64,
    clockwise: bool,
}

/// The name in a file for each [`Facing`].
#[derive(Deserialize)]
#[serde(remote = "Facing")]
enum Side {
    #[serde(rename = "x")]
    X,
    #[serde(rename = "-x")]
    MinusX,
    #[serde(rename = "y")]
    Y,
    #[serde(rename = "-y")]
    MinusY,
    #[serde(rename = "z")]
    Z,
    #[serde(rename = "-z")]
    MinusZ,
}

/// What a file says, and what's wrong with it.
pub(crate) struct Layout {
    /// The parts whose LEDs are known, even if something else about them is wrong.
    pub(crate) parts: Vec<Part>,
    pub(crate) mistakes: Vec<Mistake>,
}

pub(crate) struct Part {
    /// Its place in the file, counted from 1.
    pub(crate) number: usize,
    /// What to call it in a message, which is safe to print.
    pub(crate) label: String,
    pub(crate) target: Target,
    /// Where each of its LEDs is, or nothing if its shape has a mistake.
    pub(crate) places: Vec<Point>,
}

pub(crate) struct Mistake {
    /// The part's place in the file, or 0 for the layout itself.
    pub(crate) number: usize,
    pub(crate) text: String,
}

/// Reads a file, and finds the mistakes that show without OpenRGB.
///
/// Returns an error if the file can't be read, isn't a layout at all, or is over a limit.
pub(crate) fn read(path: &Path) -> Result<Layout> {
    let RawLayout { size, part: tables } = parse(&load(path)?)?;
    if tables.len() > MAX_PARTS {
        bail!(
            "The file has {} parts, and the most it can have is {MAX_PARTS}. Take some out.",
            tables.len()
        );
    }
    let mut layout = Layout {
        parts: Vec::new(),
        mistakes: Vec::new(),
    };
    let size = Point::try_from(size).ok();
    let size = size.filter(|size| size.iter().all(|side| side.is_finite() && *side > 0.0));
    if size.is_none() {
        layout.mistakes.push(Mistake {
            number: 0,
            text: "The layout's `size` needs three finite numbers above 0. Correct it, so the \
                   positions can be checked too."
                .to_owned(),
        });
    }
    let mut left = MAX_LEDS;
    for (number, table) in (1..).zip(tables) {
        // Every message about a part copies its label, so check how long the text is first.
        let long = too_long(&table);
        let label = if long.iter().any(|(field, _)| *field == "name") {
            format!("Part {number}")
        } else {
            let name = table.get("name").and_then(toml::Value::as_str);
            format!("Part {number}, {}", clean(name.unwrap_or_default()))
        };
        let mut mistake = |text| {
            let text = format!("{label}: {text}");
            layout.mistakes.push(Mistake { number, text });
        };
        if !long.is_empty() {
            for (field, count) in long {
                mistake(format!(
                    "its `{field}` has {count} characters, and the most it can have is {MAX_TEXT}. \
                     Shorten it."
                ));
            }
            continue;
        }
        let raw: RawPart = match table.try_into() {
            Ok(raw) => raw,
            Err(error) => {
                mistake(format!(
                    "{}. Correct that field.",
                    one_line(&error.to_string())
                ));
                continue;
            }
        };
        let shape = shape(raw.line, raw.ring, raw.point);
        let shape = shape.map_err(&mut mistake).ok();
        let (leds, count) = match leds(raw.leds, &mut left) {
            Ok(leds) => leds,
            Err(problem) => {
                mistake(problem);
                continue;
            }
        };
        let places = shape.map(|shape| shape.positions(count).collect());
        let places: Vec<Point> = places.unwrap_or_default();
        if let Some(size) = size
            && let Some(problem) = outside(&places, size, leds)
        {
            mistake(problem);
        }
        let target = Target {
            asker: &ASKER,
            device: raw.device,
            location: raw.location,
            zone: raw.zone,
            leds,
        };
        layout.parts.push(Part {
            number,
            label,
            target,
            places,
        });
    }
    Ok(layout)
}

/// Finds each field of a part whose text is over the limit, and how many characters it has.
fn too_long(table: &toml::Table) -> Vec<(&'static str, usize)> {
    let fields = ["name", "device", "zone", "location"].into_iter();
    let counts = fields.filter_map(|field| Some((field, table.get(field)?.as_str()?)));
    let counts = counts.map(|(field, text)| (field, text.chars().count()));
    counts.filter(|(_, count)| *count > MAX_TEXT).collect()
}

/// Reads the file's text, and stops at the limit.
fn load(path: &Path) -> Result<String> {
    let load = || -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let file = fs::File::open(path)?;
        file.take(MAX_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = load().with_context(|| {
        format!(
            "{} couldn't be read. Check its name, and that it's a file you can open.",
            clean(&path.display().to_string())
        )
    })?;
    if bytes.len() as u64 > MAX_BYTES {
        bail!(
            "The file is bigger than {} KiB, the most it can be. Take out some parts or comments.",
            MAX_BYTES / 1024
        );
    }
    String::from_utf8(bytes)
        .ok()
        .context("The file isn't UTF-8 text. Check that it's a layout, and save it as UTF-8.")
}

fn parse(text: &str) -> Result<RawLayout> {
    toml::from_str(text).map_err(|error: toml::de::Error| {
        // A field that's missing from the whole file has no place in it.
        let start = error.span().filter(|span| span.end > 0);
        let before = start.and_then(|span| text.get(..span.start));
        let place = before.map_or_else(
            || "The file".to_owned(),
            |before| format!("Line {}", before.split('\n').count()),
        );
        // The error's own text quotes the file, so use only its message.
        anyhow!(
            "{place} has a mistake: {}. Correct it, then check the file again. It needs a `size`, \
             and `[[part]]` above each part.",
            one_line(error.message())
        )
    })
}

/// Puts what the TOML reader said on one line, cuts it short, and makes it safe to print, because
/// it can hold text of any length from the file.
fn one_line(message: &str) -> String {
    let message = message.trim();
    let end = message.char_indices().nth(MAX_TEXT).map(|(end, _)| end);
    let cut = end.and_then(|end| message.get(..end));
    let text = clean(&cut.unwrap_or(message).replace('\n', " "));
    if cut.is_some() {
        format!("{text}…")
    } else {
        text
    }
}

/// Checks that there's one shape, and that its numbers make sense.
fn shape(line: Option<Line>, ring: Option<Ring>, point: Option<Point>) -> Result<Shape, String> {
    let shape = match (line, ring, point) {
        (Some(Line { from, to }), None, None) => Shape::Line { from, to },
        (None, Some(ring), None) => Shape::Ring {
            centre: ring.centre,
            radius: ring.radius,
            facing: ring.facing,
            start: ring.start,
            clockwise: ring.clockwise,
        },
        (None, None, Some(place)) => Shape::Point(place),
        (None, None, None) => {
            return Err("it has no shape. Add a `line`, a `ring`, or a `point`.".to_owned());
        }
        _ => {
            return Err(
                "it has more than one shape. Keep only one `line`, `ring`, or `point`.".to_owned(),
            );
        }
    };
    let is_finite = |point: Point| point.into_iter().all(f64::is_finite);
    let finite = match shape {
        Shape::Line { from, to } => is_finite(from) && is_finite(to),
        Shape::Ring {
            centre,
            radius,
            start,
            ..
        } => is_finite(centre) && radius.is_finite() && start.is_finite(),
        Shape::Point(place) => is_finite(place),
    };
    if !finite {
        return Err("a number in its shape isn't finite. Replace each `inf` and `nan`.".to_owned());
    }
    if let Shape::Ring { radius, .. } = shape
        && radius <= 0.0
    {
        return Err(format!("its `radius` is {radius}. Use a number above 0."));
    }
    Ok(shape)
}

/// Checks a part's LEDs, and counts them. `left` is how many more the file can have.
fn leds([first, last]: [i64; 2], left: &mut u16) -> Result<(Leds, u16), String> {
    let (Ok(first), Ok(last)) = (u32::try_from(first), u32::try_from(last)) else {
        return Err(format!(
            "its `leds` are {first} to {last}, and no zone has those. Count them from 0 in the zone."
        ));
    };
    let Some(steps) = last.checked_sub(first) else {
        return Err(format!(
            "its `leds` run backwards. Use `leds = [{last}, {first}]`, and turn its shape round \
             instead."
        ));
    };
    let count = u16::try_from(steps.saturating_add(1)).ok();
    let Some((count, rest)) = count.and_then(|count| Some((count, left.checked_sub(count)?)))
    else {
        return Err(format!(
            "it takes the file over {MAX_LEDS} LEDs, the most it can have. Check its `leds`, or \
             take some parts out."
        ));
    };
    *left = rest;
    Ok((Leds { first, last }, count))
}

/// Says which LED is the first that isn't in the layout, if any.
fn outside(places: &[Point], size: Point, leds: Leds) -> Option<String> {
    let is_outside = |place: &Point| {
        let mut sides = place.iter().zip(size);
        !sides.all(|(at, side)| (-ROUNDING..=side + ROUNDING).contains(at))
    };
    let mut places = (0..).zip(places);
    let (step, place) = places.find(|(_, place)| is_outside(place))?;
    let led = leds.first.saturating_add(step);
    let [x, y, z] = place.map(|at| (at * 100.0).round() / 100.0);
    let [width, depth, height] = size;
    Some(format!(
        "LED {led} is at [{x}, {y}, {z}], outside the layout. Keep each position between [0, 0, 0] \
         and the layout's size, [{width}, {depth}, {height}]."
    ))
}
