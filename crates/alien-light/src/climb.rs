//! Works out each LED's colour from the load and how high the LED is.

use crate::{Colour, Point, colour_at};

/// How much of the height the change from idle to full is spread over, as a share of it.
const SOFTNESS: f32 = 0.5;

/// The most that rounding can move an LED by, in millimetres. LEDs this close are level.
const ROUNDING: f64 = 0.001;

/// Makes the load climb from the lowest LEDs to the highest.
#[derive(Clone, Debug)]
pub struct Climb {
    /// How high each LED is, from 0 for the lowest to 1 for the highest. It's `None` for an LED
    /// that shows the whole load's colour.
    heights: Vec<Option<f32>>,
}

impl Climb {
    /// Takes where every LED is, because the lowest and the highest set the scale.
    ///
    /// If they're all level, there's nothing to climb, so each one shows the whole load's colour.
    /// So does an LED whose height isn't finite.
    #[must_use]
    pub fn new(places: &[Point]) -> Self {
        let height = |index: usize| places[index][2];
        let scale = match ends(places) {
            Some((lowest, Some(highest))) => Some((height(lowest), height(highest))),
            _ => None,
        };
        let heights = places.iter().map(|[_, _, z]| {
            let (low, high) = scale?;
            let share = ((z - low) / (high - low)) as f32;
            share.is_finite().then_some(share)
        });
        Self {
            heights: heights.collect(),
        }
    }

    /// Works out each LED's colour, in the order that [`Climb::new`] took them.
    ///
    /// `position` is how far along the line of colours the whole load is, which
    /// [`Fade::update_climb`](crate::Fade::update_climb) returns.
    pub fn colours(&self, position: f32) -> impl Iterator<Item = Colour> {
        self.heights.iter().map(move |height| {
            colour_at(height.map_or(position, |height| {
                (position * (1.0 + SOFTNESS) - height) / SOFTNESS
            }))
        })
    }
}

/// Finds which of `places` is the lowest, and which is the highest unless they're all level.
///
/// Returns `None` if no place has a finite height.
#[must_use]
pub fn ends(places: &[Point]) -> Option<(usize, Option<usize>)> {
    let heights = places.iter().map(|[_, _, z]| *z).enumerate();
    let heights = heights.filter(|(_, z)| z.is_finite());
    let (lowest, low) = heights.clone().min_by(|(_, a), (_, b)| a.total_cmp(b))?;
    let (highest, high) = heights.max_by(|(_, a), (_, b)| a.total_cmp(b))?;
    Some((lowest, (high - low > ROUNDING).then_some(highest)))
}

#[cfg(test)]
mod tests {
    use super::{Climb, ends};
    use crate::{BUSY, Colour, FULL, IDLE, Point, Shape, colour_at};

    fn at(heights: &[f64]) -> Vec<Point> {
        heights.iter().map(|z| [7.0, 9.0, *z]).collect()
    }

    fn colours(places: &[Point], position: f32) -> Vec<Colour> {
        Climb::new(places).colours(position).collect()
    }

    #[test]
    fn colours_match_ones_worked_out_by_hand() {
        // From 100 to 300 mm, these are at 0, 0.25, 0.375, 0.5, 0.625, 0.75, and 1.
        let places = at(&[100.0, 150.0, 175.0, 200.0, 225.0, 250.0, 300.0]);
        // At half load, a height h is at (0.75 - h) / 0.5: 1.5, 1, 0.75, 0.5, 0.25, 0, and -0.5.
        let (redder, bluer) = ("#d0209d", "#653eff");
        let found = colours(&places, 0.5);
        let found: Vec<_> = found.iter().map(ToString::to_string).collect();
        let [full, busy, idle] = [FULL, BUSY, IDLE].map(|colour| colour.to_string());
        assert_eq!(found, [&full, &full, redder, &busy, bluer, &idle, &idle]);
        // At a quarter, the lowest is at 0.375 / 0.5 = 0.75, and the next at 0.125 / 0.5 = 0.25.
        let found = colours(&places, 0.25);
        assert_eq!(found[0].to_string(), redder);
        assert_eq!(found[1].to_string(), bluer);
        assert_eq!(found[2..], [IDLE; 5]);
    }

    #[test]
    fn no_led_is_further_along_than_one_below_it() {
        // Heights that don't divide evenly, given from the highest to the lowest.
        let places = at(&(0..=333)
            .rev()
            .map(|z| f64::from(z) / 7.0)
            .collect::<Vec<_>>());
        for step in 0..=1_000 {
            let found = colours(&places, step as f32 / 1_000.0);
            // Along the line, red only rises, and green and blue only fall.
            let ordered = found.is_sorted_by(|above, below| {
                above.red <= below.red && above.green >= below.green && above.blue >= below.blue
            });
            assert!(ordered, "{step}: {found:?}");
            let same = |colour| found.iter().all(|each| *each == colour);
            assert_eq!(same(IDLE), step == 0, "{step}");
            assert_eq!(same(FULL), step == 1_000, "{step}");
        }
    }

    #[test]
    fn level_leds_show_the_whole_loads_colour() {
        // Rounding puts some of this level line's LEDs a hair above the others.
        let (from, to) = ([0.0, 0.0, 0.1], [9.0, 0.0, 0.1]);
        let line: Vec<_> = Shape::Line { from, to }.positions(50).collect();
        assert!(line.iter().any(|place| place[2] != line[0][2]));
        for places in [line, at(&[3.0]), at(&[f64::NAN, f64::INFINITY])] {
            for position in [0.0, 0.3, 1.0] {
                let expected = vec![colour_at(position); places.len()];
                assert_eq!(colours(&places, position), expected, "{places:?}");
            }
        }
        assert_eq!(colours(&[], 0.3), []);
    }

    #[test]
    fn the_ends_are_the_lowest_and_highest_leds() {
        assert_eq!(ends(&at(&[5.0, 1.0, 9.0, 3.0])), Some((1, Some(2))));
        assert_eq!(ends(&at(&[5.0])), Some((0, None)));
        assert_eq!(ends(&[]), None);
    }
}
