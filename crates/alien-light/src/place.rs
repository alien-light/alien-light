//! Works out where each LED of a part is, in any space.

/// A position in a layout, or the layout's size, in millimetres.
///
/// The axes go by where someone chose to stand: x runs from left to right, y away from them, and z
/// up, from the corner that's lowest, furthest left, and nearest them.
pub type Point = [f64; 3];

/// The most that rounding can move an LED by, in millimetres. A position can be this far outside its
/// layout, and LEDs this close in height are level.
pub const ROUNDING: f64 = 0.001;

/// How a part's LEDs are laid out, from the first to the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Evenly along a straight line, with an LED at each end.
    Line {
        /// Where the first LED is.
        from: Point,
        /// Where the last LED is.
        to: Point,
    },
    /// Evenly round a circle, so the last LED is one step short of the first.
    Ring {
        /// The middle of the circle.
        centre: Point,
        /// How far each LED is from the middle.
        radius: f64,
        /// The side the ring is seen from, which `start` and `clockwise` go by.
        facing: Facing,
        /// The first LED's angle in degrees, clockwise from the top of the ring. On a ring
        /// that lies flat, 0 is towards x.
        start: f64,
        /// Whether the LEDs run clockwise.
        clockwise: bool,
    },
    /// All in one place.
    Point(Point),
}

/// The axis that points from a ring to whoever looks at it, which is the side it's seen from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    /// From the right.
    X,
    /// From the left.
    MinusX,
    /// From the far side.
    Y,
    /// From the near side.
    MinusY,
    /// From above, so the ring lies flat.
    Z,
    /// From below, so the ring lies flat.
    MinusZ,
}

impl Facing {
    /// Which ways 0 and 90 degrees are from the middle of the ring.
    fn directions(self) -> (Point, Point) {
        const UP: Point = [0.0, 0.0, 1.0];
        const X: Point = [1.0, 0.0, 0.0];
        match self {
            Self::X => (UP, [0.0, 1.0, 0.0]),
            Self::MinusX => (UP, [0.0, -1.0, 0.0]),
            Self::Y => (UP, [-1.0, 0.0, 0.0]),
            Self::MinusY => (UP, X),
            Self::Z => (X, [0.0, -1.0, 0.0]),
            Self::MinusZ => (X, [0.0, 1.0, 0.0]),
        }
    }
}

impl Shape {
    /// Works out where each of `count` LEDs is, in order. A line with one LED has it at `from`.
    ///
    /// Rounding can move an LED by a tiny part of a millimetre. A number in the shape that isn't
    /// finite gives positions that aren't either.
    pub fn positions(self, count: u16) -> impl Iterator<Item = Point> {
        (0..count).map(move |led| self.position(f64::from(led), f64::from(count)))
    }

    fn position(self, led: f64, count: f64) -> Point {
        match self {
            Self::Line { from, to } => {
                let along = led / (count - 1.0).max(1.0);
                add(from, 1.0 - along, to, along, [0.0; 3])
            }
            Self::Ring {
                centre,
                radius,
                facing,
                start,
                clockwise,
            } => {
                let turn = 360.0 * led / count;
                let turn = if clockwise { turn } else { -turn };
                let (sin, cos) = (start % 360.0 + turn).to_radians().sin_cos();
                let (top, right) = facing.directions();
                add(top, radius * cos, right, radius * sin, centre)
            }
            Self::Point(place) => place,
        }
    }
}

/// Adds `a` times `by_a`, `b` times `by_b`, and `to`.
fn add(a: Point, by_a: f64, b: Point, by_b: f64, to: Point) -> Point {
    let [ax, ay, az] = a;
    let [bx, by, bz] = b;
    let [x, y, z] = to;
    [
        ax * by_a + bx * by_b + x,
        ay * by_a + by * by_b + y,
        az * by_a + bz * by_b + z,
    ]
}

#[cfg(test)]
mod tests {
    use super::{Facing, Point, Shape};

    /// Compares positions that were worked out by hand, to a millionth of a millimetre.
    #[track_caller]
    fn check(shape: Shape, expected: &[Point]) {
        let count = u16::try_from(expected.len()).unwrap();
        let found: Vec<_> = shape.positions(count).collect();
        let pairs = found.iter().flatten().zip(expected.iter().flatten());
        let mut pairs = pairs.map(|(a, b)| (a - b).abs());
        assert!(
            pairs.all(|gap| gap < 1e-6),
            "{shape:?}\n{found:?}\n{expected:?}"
        );
        assert_eq!(found.len(), expected.len());
    }

    /// A ring with its middle at 100, 50, 200, and a radius of 10.
    fn ring(facing: Facing, start: f64, clockwise: bool) -> Shape {
        Shape::Ring {
            centre: [100.0, 50.0, 200.0],
            radius: 10.0,
            facing,
            start,
            clockwise,
        }
    }

    const TOP: Point = [100.0, 50.0, 210.0];
    const BOTTOM: Point = [100.0, 50.0, 190.0];
    const RIGHT: Point = [110.0, 50.0, 200.0];
    const LEFT: Point = [90.0, 50.0, 200.0];
    const NEAR: Point = [100.0, 40.0, 200.0];
    const FAR: Point = [100.0, 60.0, 200.0];

    #[test]
    fn a_line_spreads_its_leds_evenly_from_end_to_end_in_any_direction() {
        let (low, high) = ([10.0, 20.0, 30.0], [40.0, 20.0, 90.0]);
        let between = [[20.0, 20.0, 50.0], [30.0, 20.0, 70.0]];
        let up = Shape::Line {
            from: low,
            to: high,
        };
        check(up, &[low, between[0], between[1], high]);
        let down = Shape::Line {
            from: high,
            to: low,
        };
        check(down, &[high, between[1], between[0], low]);
        check(down, &[high]);
    }

    #[test]
    fn an_upright_ring_starts_at_the_top_and_runs_clockwise_from_each_side() {
        for (facing, three, nine) in [
            (Facing::X, FAR, NEAR),
            (Facing::MinusX, NEAR, FAR),
            (Facing::MinusY, RIGHT, LEFT),
            (Facing::Y, LEFT, RIGHT),
        ] {
            check(ring(facing, 0.0, true), &[TOP, three, BOTTOM, nine]);
            check(ring(facing, 90.0, true), &[three, BOTTOM, nine, TOP]);
        }
    }

    #[test]
    fn a_flat_ring_starts_towards_x() {
        let above = [RIGHT, NEAR, LEFT, FAR];
        check(ring(Facing::Z, 0.0, true), &above);
        let below = [RIGHT, FAR, LEFT, NEAR];
        check(ring(Facing::MinusZ, 0.0, true), &below);
    }

    #[test]
    fn a_ring_can_start_anywhere_and_run_either_way() {
        let from_the_bottom = [BOTTOM, LEFT, TOP, RIGHT];
        check(ring(Facing::MinusY, 180.0, true), &from_the_bottom);
        check(ring(Facing::MinusY, -540.0, true), &from_the_bottom);
        let anticlockwise = [TOP, LEFT, BOTTOM, RIGHT];
        check(ring(Facing::MinusY, 0.0, false), &anticlockwise);
        // At 1, 5, and 9 o'clock. The sine of 30 degrees is a half, and its cosine is 0.8660254.
        let thirds = [
            [105.0, 50.0, 208.660254],
            [105.0, 50.0, 191.339746],
            [90.0, 50.0, 200.0],
        ];
        check(ring(Facing::MinusY, 30.0, true), &thirds);
    }

    #[test]
    fn a_point_puts_every_led_in_one_place() {
        check(Shape::Point(TOP), &[TOP, TOP, TOP]);
    }
}
