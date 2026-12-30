//! Works out each LED's colour from the load and how far along the load's path the LED is. The path
//! goes by height, or sweeps along the lowest LEDs, up, and back along the highest.

use crate::{Colour, Point, ROUNDING, colour_at};

/// How much of the path the change from idle to full is spread over, as a share of it.
const SOFTNESS: f32 = 0.5;

/// How far in height a part's LEDs can be from the lowest or highest LED, in millimetres, for the
/// part to be in that level of a sweep.
const LEVEL: f64 = 10.0;

/// The way a sweep runs along the lowest level. It runs back the opposite way along the highest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// To the right.
    X,
    /// To the left.
    MinusX,
    /// Away from the near side.
    Y,
    /// Towards the near side.
    MinusY,
}

impl Direction {
    /// How far a place is this way, which is negative on the other side of the corner.
    fn along(self, [x, y, _]: Point) -> f64 {
        match self {
            Self::X => x,
            Self::MinusX => -x,
            Self::Y => y,
            Self::MinusY => -y,
        }
    }
}

/// The first and last LED along the path, counted from 0 in a part. There's no last one if they're
/// all level, and it's `None` if no LED has a finite place.
pub type Ends = Option<(usize, Option<usize>)>;

/// Makes the load climb from the lowest LEDs to the highest, or sweep along each on the way.
#[derive(Clone, Debug)]
pub struct Climb {
    /// How far along the path each LED is, from 0 for the first to 1 for the last. It's `None` for
    /// an LED that shows the whole load's colour.
    shares: Vec<Option<f32>>,
    ends: Vec<Ends>,
}

impl Climb {
    /// Makes a climb by height, as [`Climb::of_parts`] does for one part without a sweep.
    #[must_use]
    pub fn new(places: &[Point]) -> Self {
        Self::of_parts(&[places], None)
    }

    /// Takes where every LED of each part is, because the first and the last along the path set the
    /// scale. The path goes by height, unless there's a direction to `sweep` in.
    ///
    /// If the path has no length, there's nothing to climb, so each LED shows the whole load's
    /// colour. So does an LED whose place on the path isn't finite.
    #[must_use]
    pub fn of_parts(parts: &[&[Point]], sweep: Option<Direction>) -> Self {
        let paths = match sweep {
            Some(direction) => swept(parts, direction),
            None => parts
                .iter()
                .map(|part| part.iter().map(|[_, _, z]| *z).collect())
                .collect(),
        };
        let all = paths.iter().flatten().copied();
        let scale = extremes(all.clone()).map(|((_, first), (_, last))| (first, last));
        let scale = scale.filter(|(first, last)| last - first > ROUNDING);
        let shares = all.map(|at| {
            let (first, last) = scale?;
            let share = ((at - first) / (last - first)) as f32;
            share.is_finite().then_some(share)
        });
        Self {
            shares: shares.collect(),
            ends: paths.iter().map(|path| ends(path)).collect(),
        }
    }

    /// Works out each LED's colour, in the order that [`Climb::of_parts`] took them.
    ///
    /// `position` is how far along the line of colours the whole load is, which
    /// [`Fade::update_climb`](crate::Fade::update_climb) returns.
    pub fn colours(&self, position: f32) -> impl Iterator<Item = Colour> {
        self.shares.iter().map(move |share| {
            colour_at(share.map_or(position, |share| {
                (position * (1.0 + SOFTNESS) - share) / SOFTNESS
            }))
        })
    }

    /// Returns the ends of each part, in the order that [`Climb::of_parts`] took them.
    #[must_use]
    pub fn ends(&self) -> &[Ends] {
        &self.ends
    }
}

/// Which stage of a sweep a part is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Lowest,
    Between,
    Highest,
}

/// Works out how far along a sweep's path each LED is, in millimetres: along the lowest level, up,
/// then back along the highest.
fn swept(parts: &[&[Point]], direction: Direction) -> Vec<Vec<f64>> {
    let (low, high) = spread(parts.iter().copied().flatten().map(|[_, _, z]| *z));
    let stage = |part: &[Point]| {
        // Rounding mustn't decide whether an LED that's exactly at the limit counts.
        let is_near = |end: f64| {
            let mut heights = part.iter().map(|[_, _, z]| z);
            heights.all(|z| (z - end).abs() <= LEVEL + ROUNDING)
        };
        if is_near(low) {
            Stage::Lowest
        } else if is_near(high) {
            Stage::Highest
        } else {
            Stage::Between
        }
    };
    let level = |wanted| {
        let parts = parts.iter().copied().filter(|part| stage(part) == wanted);
        spread(parts.flatten().map(|place| direction.along(*place)))
    };
    let (start, turn) = level(Stage::Lowest);
    let (_, back) = level(Stage::Highest);
    let up = turn - start;
    let top = up + (high - low);
    let paths = parts.iter().map(|part| {
        let stage = stage(part);
        let path = part.iter().map(|place| match stage {
            Stage::Lowest => direction.along(*place) - start,
            Stage::Between => up + (place[2] - low),
            Stage::Highest => top + (back - direction.along(*place)),
        });
        path.collect()
    });
    paths.collect()
}

/// Finds a part's ends on the path. LEDs within [`ROUNDING`] of each other are level.
fn ends(path: &[f64]) -> Ends {
    let ((first, least), (last, most)) = extremes(path.iter().copied())?;
    Some((first, (most - least > ROUNDING).then_some(last)))
}

/// Returns the least and the greatest finite value, or zeros if there are none.
fn spread(values: impl Iterator<Item = f64> + Clone) -> (f64, f64) {
    extremes(values).map_or((0.0, 0.0), |((_, least), (_, greatest))| (least, greatest))
}

/// Finds the least and the greatest finite value, each with its place, if there are any.
fn extremes(values: impl Iterator<Item = f64> + Clone) -> Option<((usize, f64), (usize, f64))> {
    let values = values.enumerate().filter(|(_, value)| value.is_finite());
    let least = values.clone().min_by(|(_, a), (_, b)| a.total_cmp(b))?;
    let greatest = values.max_by(|(_, a), (_, b)| a.total_cmp(b))?;
    Some((least, greatest))
}

#[cfg(test)]
mod tests {
    use super::{Climb, Direction};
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

    const DIRECTIONS: [Direction; 4] = [
        Direction::X,
        Direction::MinusX,
        Direction::Y,
        Direction::MinusY,
    ];

    /// The place that's `along` the way a sweep runs, from 0 to 300 mm, at this height.
    fn on(direction: Direction, along: f64, z: f64) -> Point {
        match direction {
            Direction::X => [along, 7.0, z],
            Direction::MinusX => [300.0 - along, 7.0, z],
            Direction::Y => [7.0, along, z],
            Direction::MinusY => [7.0, 300.0 - along, z],
        }
    }

    /// Checks how far along a path of `length` each LED is, in millimetres, for parts that are
    /// given by how far each LED is along the way the sweep runs, and its height.
    #[track_caller]
    fn check(parts: &[&[(f64, f64)]], length: f64, expected: &[f64]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|at| Some((at / length) as f32))
            .collect();
        for direction in DIRECTIONS {
            let place = |(along, z): &(f64, f64)| on(direction, *along, *z);
            let parts = parts.iter().map(|part| part.iter().map(place).collect());
            let parts: Vec<Vec<_>> = parts.collect();
            let parts: Vec<_> = parts.iter().map(Vec::as_slice).collect();
            let found = Climb::of_parts(&parts, Some(direction)).shares;
            assert_eq!(found, expected, "{direction:?}");
        }
    }

    #[test]
    fn a_sweep_matches_places_worked_out_by_hand_both_ways_along_an_axis() {
        // Along 100 mm at the bottom, up 200, then back along 50. That's 350.
        let low = [[0.0, 0.0, 0.0], [25.0, 9.0, 0.0], [100.0, 4.0, 0.0]];
        let upright = [[60.0, 0.0, 0.0], [60.0, 0.0, 80.0]];
        let high = [[20.0, 0.0, 200.0], [70.0, 5.0, 200.0]];
        for (direction, expected) in [
            (
                Direction::X,
                [0.0, 25.0, 100.0, 100.0, 180.0, 350.0, 300.0_f64],
            ),
            (
                Direction::MinusX,
                [100.0, 75.0, 0.0, 100.0, 180.0, 300.0, 350.0],
            ),
        ] {
            let climb = Climb::of_parts(&[&low, &upright, &high], Some(direction));
            let expected = expected.map(|at| Some((at / 350.0) as f32));
            assert_eq!(climb.shares, expected, "{direction:?}");
        }
    }

    #[test]
    fn only_a_whole_part_near_the_lowest_or_highest_led_is_in_that_level() {
        let parts: [&[(f64, f64)]; 7] = [
            &[(0.0, 0.0), (100.0, 0.0)],
            &[(50.0, 9.0)],
            &[(50.0, 11.0)],
            // An upright part from the lowest height goes by height, even for its first two LEDs.
            &[(50.0, 0.0), (50.0, 5.0), (50.0, 50.0)],
            &[(70.0, 189.0)],
            &[(40.0, 191.0)],
            &[(100.0, 200.0)],
        ];
        // Along 100 mm, up 200, and back along 60.
        let expected = [
            0.0, 100.0, 50.0, 111.0, 100.0, 105.0, 150.0, 289.0, 360.0, 300.0,
        ];
        check(&parts, 360.0, &expected);
    }

    #[test]
    fn a_sweep_leaves_out_a_stage_that_has_no_length() {
        // Both parts fit both levels, so they're in the lowest, and height doesn't count.
        check(
            &[&[(0.0, 0.0), (40.0, 0.0)], &[(100.0, 8.0)]],
            100.0,
            &[0.0, 40.0, 100.0],
        );
        // No part is in the lowest level, and then none is in the highest.
        let upright: &[(f64, f64)] = &[(9.0, 0.0), (9.0, 100.0)];
        check(
            &[upright, &[(30.0, 100.0), (80.0, 100.0)]],
            150.0,
            &[0.0, 100.0, 150.0, 100.0],
        );
        check(
            &[upright, &[(30.0, 0.0), (80.0, 0.0)]],
            150.0,
            &[50.0, 150.0, 0.0, 50.0],
        );
        // Neither level has any spread.
        check(
            &[&[(5.0, 0.0)], &[(9.0, 50.0)], &[(70.0, 100.0)]],
            100.0,
            &[0.0, 50.0, 100.0],
        );
    }

    #[test]
    fn a_sweep_without_a_length_or_a_finite_place_shows_the_whole_loads_colour() {
        let whole = [None, Some(0.0), Some(1.0), None];
        let one_place: [&[Point]; 3] = [&[[5.0; 3]; 2], &[[5.0; 3]], &[]];
        for direction in DIRECTIONS {
            for parts in [&[][..], &one_place] {
                let climb = Climb::of_parts(parts, Some(direction));
                assert!(climb.shares.iter().all(Option::is_none), "{climb:?}");
            }
            let nan = [f64::NAN, f64::NAN, 0.0];
            let (start, end) = (on(direction, 0.0, 0.0), on(direction, 90.0, 0.0));
            let climb = Climb::of_parts(
                &[&[nan, start, end], &[[0.0, 0.0, f64::INFINITY]]],
                Some(direction),
            );
            assert_eq!(climb.shares, whole);
            assert_eq!(climb.colours(0.3).next(), Some(colour_at(0.3)));
        }
    }

    #[test]
    fn no_led_is_further_along_than_one_before_it_on_the_path() {
        for direction in DIRECTIONS {
            // Places that don't divide evenly, in the order that the path reaches them.
            let place = |along: f64, z| on(direction, along / 7.0, z);
            let low: Vec<_> = (0..=90).map(|step| place(step.into(), 0.1)).collect();
            let upright = (0..=90).map(|step| place(500.0, 0.1 + f64::from(step) / 0.7));
            let upright: Vec<_> = upright.collect();
            let top = upright[90][2];
            let high = (0..=90).rev().map(|step| place(step.into(), top));
            let high: Vec<_> = high.collect();
            let climb = Climb::of_parts(&[&low, &upright, &high], Some(direction));
            for step in 0..=1_000 {
                let found: Vec<_> = climb.colours(step as f32 / 1_000.0).collect();
                let ordered = found.is_sorted_by(|before, after| {
                    before.red >= after.red
                        && before.green <= after.green
                        && before.blue <= after.blue
                });
                assert!(ordered, "{direction:?} {step}: {found:?}");
                let same = |colour| found.iter().all(|each| *each == colour);
                assert_eq!(same(IDLE), step == 0, "{direction:?} {step}");
                assert_eq!(same(FULL), step == 1_000, "{direction:?} {step}");
            }
        }
    }
}
