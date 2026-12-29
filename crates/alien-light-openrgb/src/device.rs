use crate::{
    error::{Error, Repr},
    fields::Fields,
};

/// A device that OpenRGB has found.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device {
    /// OpenRGB's ID for it, which stays the same until OpenRGB restarts.
    pub id: u32,
    /// Its name.
    pub name: String,
    /// Who made it.
    pub vendor: String,
    /// What it is.
    pub description: String,
    /// Where it's connected, such as `HID: /dev/hidraw9`, or empty if OpenRGB doesn't say.
    ///
    /// The text comes from OpenRGB untouched. It can change after the PC restarts, even when nothing
    /// has moved, and when a USB device moves to another port.
    pub location: String,
    /// The place in `modes` of the mode it's in, or `None` if OpenRGB gave one that isn't there.
    pub active_mode: Option<usize>,
    /// The names of its modes.
    pub modes: Vec<String>,
    /// Whether [`Client::choose_led_mode`](crate::Client::choose_led_mode) would put it in a mode
    /// that takes a colour for each LED, and that OpenRGB names Direct or Custom.
    pub takes_led_colours: bool,
    /// Its zones.
    pub zones: Vec<Zone>,
    /// How many LEDs it has.
    pub led_count: u16,
}

/// A part of a device, such as one ring of a fan.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Zone {
    /// Its name.
    pub name: String,
    /// How many LEDs it has.
    pub led_count: u32,
}

// The layout comes from `RGBController/RGBController.cpp` in OpenRGB at `release_1.1`, commit
// 8e16de27, and `takes_led_colours` follows `SetCustomMode` there. In that file,
// `GetModeDescriptionData` and `GetLEDDescriptionData` write `value` only below protocol 6, so
// nothing here reads one.
impl Device {
    /// Reads the details OpenRGB sent for the device `id`.
    pub(crate) fn read(id: u32, details: &[u8]) -> Result<Self, Error> {
        let mut fields = Fields::new(details);
        if usize::try_from(fields.u32()?) != Ok(details.len()) {
            return Err(Repr::Damaged("a device gives the wrong size").into());
        }
        fields.skip_u32s(1)?; // The type.
        let name = fields.text()?;
        let vendor = fields.text()?;
        let description = fields.text()?;
        fields.skip_text()?; // The firmware's version.
        fields.skip_text()?; // The serial number, which identifies a person's hardware.
        let location = fields.text()?;

        let mode_count = fields.u16()?;
        let active_mode = fields.i32()?;
        let modes = read_each(mode_count, || read_mode(&mut fields))?;
        let active_mode = usize::try_from(active_mode)
            .ok()
            .filter(|&place| place < modes.len());
        let takes_led_colours = takes_led_colours(&modes);
        let modes = modes.into_iter().map(|(name, _)| name).collect();
        let zone_count = fields.u16()?;
        let zones = read_each(zone_count, || Zone::read(&mut fields))?;

        let led_count = fields.u16()?;
        for _ in 0..led_count {
            fields.skip_text()?;
        }
        let colour_count = fields.u16()?;
        fields.skip_u32s(colour_count.into())?;
        for _ in 0..fields.u16()? {
            fields.skip_text()?; // An LED's other name.
        }
        fields.skip_u32s(1)?; // The flags.
        fields.skip_text()?; // The name the user gave it.
        let settings = usize::try_from(fields.u32()?).unwrap_or(usize::MAX);
        fields.bytes(settings)?;
        fields.finish()?;

        Ok(Self {
            id,
            name,
            vendor,
            description,
            location,
            active_mode,
            modes,
            takes_led_colours,
            zones,
            led_count,
        })
    }
}

impl Zone {
    fn read(fields: &mut Fields<'_>) -> Result<Self, Error> {
        let name = fields.text()?;
        fields.skip_u32s(3)?; // The type, and the fewest and most LEDs it can have.
        let led_count = fields.u32()?;
        skip_matrix(fields)?;
        for _ in 0..fields.u16()? {
            fields.skip_text()?; // A segment's name.
            fields.skip_u32s(3)?; // Its type, first LED, and number of LEDs.
            skip_matrix(fields)?;
            fields.skip_u32s(1)?; // Its flags.
        }
        fields.skip_u32s(2)?; // The flags, and the active mode.
        for _ in 0..fields.u16()? {
            read_mode(fields)?;
        }
        fields.skip_text()?; // The name the user gave it.
        Ok(Self { name, led_count })
    }
}

/// Reads `count` items. The list grows as they're read, so a false count reserves nothing.
fn read_each<T>(count: u16, mut read: impl FnMut() -> Result<T, Error>) -> Result<Vec<T>, Error> {
    let mut items = Vec::new();
    for _ in 0..count {
        items.push(read()?);
    }
    Ok(items)
}

/// Whether the mode OpenRGB would pick for a colour on each LED is one that takes them.
///
/// OpenRGB picks the first mode with the first of these names that has one. It passes over a mode
/// that takes no colours, but not one that treats them in its own way.
fn takes_led_colours(modes: &[(String, u32)]) -> bool {
    let picked = ["Direct", "Custom", "Static"].iter().find_map(|wanted| {
        modes.iter().find(|(name, colours)| {
            name == wanted && [COLOURS_PER_LED, COLOURS_MODE_SPECIFIC].contains(colours)
        })
    });
    picked.is_some_and(|(name, colours)| name != "Static" && *colours == COLOURS_PER_LED)
}

/// What a mode colours, from `RGBController/RGBControllerInterface.h`.
const COLOURS_PER_LED: u32 = 1;
const COLOURS_MODE_SPECIFIC: u32 = 2;

/// Reads a mode, and returns its name and what it colours.
fn read_mode(fields: &mut Fields<'_>) -> Result<(String, u32), Error> {
    let name = fields.text()?;
    // The flags, and the ranges and values of the speed, brightness, and direction.
    fields.skip_u32s(10)?;
    let colours = fields.u32()?;
    let colour_count = fields.u16()?;
    fields.skip_u32s(colour_count.into())?;
    Ok((name, colours))
}

/// Reads past a map of where a zone's LEDs are.
fn skip_matrix(fields: &mut Fields<'_>) -> Result<(), Error> {
    if fields.u16()? == 0 {
        return Ok(());
    }
    // The size field holds only 16 bits, so a big map's is wrong. Go by its height and width.
    let height = fields.u32()?;
    let width = fields.u32()?;
    fields.skip_u32s(height.saturating_mul(width))
}
