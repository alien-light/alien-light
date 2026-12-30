//! The Alien Light engine, which works out the colour the lights show.
//!
//! It only does sums. The caller reads the hardware and the clock, and sends the colour to the
//! lights.

mod climb;
mod fade;
mod place;

use std::fmt;

pub use climb::{Climb, Direction, Ends};
pub use fade::{Fade, UPDATE_GAP};
pub use place::{Facing, Point, ROUNDING, Shape};

/// How hard the PC is working, with each load as a percentage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Load {
    /// The CPU's load.
    pub cpu: f32,
    /// The GPU's load, or `None` when there's no reading for it.
    pub gpu: Option<f32>,
    /// How much of the memory is in use.
    pub memory: f32,
}

/// A colour, in sRGB values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    /// The red channel.
    pub red: u8,
    /// The green channel.
    pub green: u8,
    /// The blue channel.
    pub blue: u8,
}

/// Writes the colour as hex, such as `#2a5cff`.
impl fmt::Display for Colour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)
    }
}

// The load colours in DESIGN.md.
/// The colour that shows an idle PC.
pub const IDLE: Colour = Colour {
    red: 0x2a,
    green: 0x5c,
    blue: 0xff,
};
const BUSY: Colour = Colour {
    red: 0xa0,
    green: 0x20,
    blue: 0xff,
};
const FULL: Colour = Colour {
    red: 0xff,
    green: 0x1f,
    blue: 0x3a,
};

/// The percentages between which a load moves the colour.
struct Range {
    idle: f32,
    full: f32,
}

const CPU: Range = Range {
    idle: 5.0,
    full: 95.0,
};
const GPU: Range = Range {
    idle: 5.0,
    full: 95.0,
};
const MEMORY: Range = Range {
    idle: 50.0,
    full: 95.0,
};

impl Range {
    /// Scales a load to 0 at or below the idle end, and to 1 at or above the full end.
    /// A load that isn't a number scales to 0.
    fn scale(&self, load: f32) -> f32 {
        if load.is_nan() {
            return 0.0;
        }
        ((load - self.idle) / (self.full - self.idle)).clamp(0.0, 1.0)
    }
}

/// Works out the colour that shows `load`.
///
/// Each load is scaled over its own range, and the highest one sets the colour. The colour runs
/// in a straight line from idle to busy, which is halfway, and then to full.
///
/// A load below 0 counts as 0, and one above 100 counts as 100. One that isn't a number counts
/// as idle, so the other loads set the colour.
#[must_use]
pub fn load_colour(load: Load) -> Colour {
    colour_at(position(load))
}

/// How far along the line of colours `load` sits, where 0 is idle, 0.5 is busy, and 1 is full.
fn position(load: Load) -> f32 {
    let gpu = load.gpu.map_or(0.0, |gpu| GPU.scale(gpu));
    CPU.scale(load.cpu).max(gpu).max(MEMORY.scale(load.memory))
}

/// Works out the colour at `position` on the line of colours that a load runs along, where 0 is
/// idle, 0.5 is busy, and 1 is full.
///
/// A position outside that counts as the nearest end, and one that isn't a number counts as idle.
#[must_use]
pub fn colour_at(position: f32) -> Colour {
    let position = if position.is_nan() {
        0.0
    } else {
        position.clamp(0.0, 1.0)
    };
    if position < 0.5 {
        mix(IDLE, BUSY, position * 2.0)
    } else {
        mix(BUSY, FULL, position * 2.0 - 1.0)
    }
}

/// The colour `position` of the way from `from` to `to`, where 0 is `from` and 1 is `to`.
fn mix(from: Colour, to: Colour, position: f32) -> Colour {
    let channel = |from: u8, to: u8| {
        let (from, to) = (f32::from(from), f32::from(to));
        // The result lies between two `u8` values, so the cast only drops the zero fraction.
        (from + (to - from) * position).round() as u8
    };
    Colour {
        red: channel(from.red, to.red),
        green: channel(from.green, to.green),
        blue: channel(from.blue, to.blue),
    }
}

#[cfg(test)]
mod tests {
    use super::{Colour, Load, colour_at, load_colour};

    // Written out again from DESIGN.md, so a wrong constant above fails a test.
    const IDLE: Colour = rgb(0x2a, 0x5c, 0xff);
    const BUSY: Colour = rgb(0xa0, 0x20, 0xff);
    const FULL: Colour = rgb(0xff, 0x1f, 0x3a);

    const fn rgb(red: u8, green: u8, blue: u8) -> Colour {
        Colour { red, green, blue }
    }

    /// Nothing is running.
    const REST: Load = Load {
        cpu: 0.0,
        gpu: Some(0.0),
        memory: 0.0,
    };

    #[track_caller]
    fn check(load: Load, expected: Colour) {
        assert_eq!(load_colour(load), expected, "{load:?}");
    }

    /// Checks each load on its own, with the other two at rest.
    #[track_caller]
    fn check_each(cpu: f32, gpu: f32, memory: f32, expected: Colour) {
        check(Load { cpu, ..REST }, expected);
        check(
            Load {
                gpu: Some(gpu),
                ..REST
            },
            expected,
        );
        check(Load { memory, ..REST }, expected);
    }

    #[test]
    fn a_colour_is_written_as_hex() {
        assert_eq!(rgb(0x0a, 0, 0xff).to_string(), "#0a00ff");
    }

    #[test]
    fn at_or_below_idle_is_the_idle_colour() {
        check_each(0.0, 0.0, 0.0, IDLE);
        check_each(5.0, 5.0, 50.0, IDLE);
    }

    #[test]
    fn halfway_is_the_busy_colour() {
        check_each(50.0, 50.0, 72.5, BUSY);
    }

    #[test]
    fn at_or_above_full_is_the_full_colour() {
        check_each(95.0, 95.0, 95.0, FULL);
        check_each(100.0, 100.0, 100.0, FULL);
    }

    #[test]
    fn between_two_colours_runs_in_a_straight_line() {
        // A quarter and three quarters of the way, so each channel is halfway between two
        // colours, rounded to the nearest value.
        check_each(27.5, 27.5, 61.25, rgb(0x65, 0x3e, 0xff));
        check_each(72.5, 72.5, 83.75, rgb(0xd0, 0x20, 0x9d));
    }

    #[test]
    fn the_highest_scaled_load_wins_over_a_higher_percentage() {
        // Memory at 61.25% is only a quarter of the way through its own range.
        let load = Load {
            cpu: 50.0,
            gpu: Some(27.5),
            memory: 61.25,
        };
        check(load, BUSY);
        check(
            Load {
                cpu: 27.5,
                gpu: Some(50.0),
                ..load
            },
            BUSY,
        );
        check(
            Load {
                cpu: 27.5,
                memory: 72.5,
                ..load
            },
            BUSY,
        );
    }

    #[test]
    fn a_missing_gpu_leaves_the_other_two_to_set_the_colour() {
        let load = Load { gpu: None, ..REST };
        check(load, IDLE);
        check(Load { cpu: 50.0, ..load }, BUSY);
        check(
            Load {
                memory: 72.5,
                ..load
            },
            BUSY,
        );
        check(
            Load {
                cpu: 95.0,
                memory: 72.5,
                ..load
            },
            FULL,
        );
    }

    #[test]
    fn a_load_outside_0_to_100_counts_as_the_nearest_end() {
        check_each(-1.0, -1.0, -1.0, IDLE);
        check_each(f32::MIN, f32::MIN, f32::MIN, IDLE);
        check_each(
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            IDLE,
        );
        check_each(101.0, 101.0, 101.0, FULL);
        check_each(f32::MAX, f32::MAX, f32::MAX, FULL);
        check_each(f32::INFINITY, f32::INFINITY, f32::INFINITY, FULL);
    }

    #[test]
    fn a_position_off_the_line_counts_as_the_nearest_end() {
        for (position, expected) in [
            (0.0, IDLE),
            (0.5, BUSY),
            (1.0, FULL),
            (-1.0, IDLE),
            (2.0, FULL),
            (f32::INFINITY, FULL),
            (f32::NAN, IDLE),
        ] {
            assert_eq!(colour_at(position), expected, "{position}");
        }
    }

    #[test]
    fn a_load_that_is_not_a_number_counts_as_idle() {
        let load = Load {
            cpu: f32::NAN,
            gpu: Some(f32::NAN),
            memory: f32::NAN,
        };
        check(load, IDLE);
        check(Load { gpu: None, ..load }, IDLE);
        check_each(f32::NAN, f32::NAN, f32::NAN, IDLE);
        check(Load { cpu: 50.0, ..load }, BUSY);
        check(
            Load {
                gpu: Some(50.0),
                ..load
            },
            BUSY,
        );
        check(
            Load {
                memory: 72.5,
                ..load
            },
            BUSY,
        );
    }
}
