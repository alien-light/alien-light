//! The fade, which moves the colour shown towards the colour that the load asks for.

use std::time::Duration;

use crate::{Colour, Load, colour_at, position};

/// The shortest time between two updates, which allows at most 5 a second.
///
/// Each update can wear a device, so this is a safety rule. Call [`Fade::update`] this often to
/// see every update as soon as it's due.
pub const UPDATE_GAP: Duration = Duration::from_millis(200);

/// How long the fade from idle to full takes. A smaller change takes less, in proportion.
const WHOLE_FADE: Duration = Duration::from_secs(2);

/// The most time that one update moves the colour by. After a long gap, such as sleep, the fade
/// goes on from where it was instead of flashing to its end.
const LONGEST_STEP: Duration = Duration::from_millis(400);

/// Moves the colour shown towards the load's colour over time, and says when to send it.
///
/// It moves along the same line of colours that [`load_colour`](crate::load_colour) uses, so a
/// fade between idle and full always goes through busy.
#[derive(Clone, Debug, Default)]
pub struct Fade {
    /// Where the last update sits on the line of colours, or `None` before the first.
    shown: Option<f32>,
    /// Whether the colour shown was still short of the load's colour at the last call.
    moving: bool,
    /// The time that `shown` has been worked out up to. It's never before the last update.
    moved_at: Duration,
}

impl Fade {
    /// Returns the colour to send now, or `None` when there's nothing to send.
    ///
    /// `now` is the time since any fixed moment, such as the program's start. The first update
    /// is the load's own colour, because nothing is known to be showing yet. After that, updates
    /// are at least [`UPDATE_GAP`] apart, the last one of a fade is exactly the load's colour,
    /// and none follow it until the load's colour changes. A `now` that stands still or goes
    /// back asks for nothing until it catches up.
    #[must_use]
    pub fn update(&mut self, load: Load, now: Duration) -> Option<Colour> {
        let target = position(load);
        let Some(shown) = self.shown else {
            self.shown = Some(target);
            self.moved_at = now;
            return Some(colour_at(target));
        };
        if colour_at(shown) == colour_at(target) {
            self.moving = false;
            return None;
        }
        if !self.moving {
            // The time spent steady isn't part of the fade that starts here.
            self.moving = true;
            self.moved_at = self.moved_at.max(now);
        }
        let elapsed = now.saturating_sub(self.moved_at);
        if elapsed < UPDATE_GAP {
            return None;
        }
        let step = elapsed.min(LONGEST_STEP).div_duration_f32(WHOLE_FADE);
        let next = target.clamp(shown - step, shown + step);
        self.shown = Some(next);
        self.moved_at = now;
        Some(colour_at(next))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::Fade;
    use crate::{BUSY, Colour, FULL, IDLE, Load, load_colour};

    /// An update, and the millisecond it came at.
    type Update = (u64, Colour);

    fn cpu(cpu: f32) -> Load {
        Load {
            cpu,
            gpu: None,
            memory: 0.0,
        }
    }

    /// A fade that already shows the idle colour, sent at 0 ms.
    fn idle() -> Fade {
        let mut fade = Fade::default();
        assert_eq!(fade.update(cpu(0.0), Duration::ZERO), Some(IDLE));
        fade
    }

    /// Calls the fade with one load at each of `times`, and collects the updates it asks for.
    fn play(fade: &mut Fade, load: Load, times: impl Iterator<Item = u64>) -> Vec<Update> {
        times
            .filter_map(|time| Some((time, fade.update(load, Duration::from_millis(time))?)))
            .collect()
    }

    /// Checks that the colours move only towards full, each by at most a tenth of the way.
    #[track_caller]
    fn check_rises(colours: &[Colour]) {
        for pair in colours.windows(2) {
            let [from, to] = pair else { unreachable!() };
            assert_ne!(from, to);
            assert!(from.red <= to.red && from.green >= to.green && from.blue >= to.blue);
            // Blue changes the fastest: by 0xff - 0x3a over half of the way.
            assert!(from.blue - to.blue <= 40, "{from} jumps to {to}");
        }
    }

    #[test]
    fn the_first_update_is_the_colour_of_the_load() {
        let mut fade = Fade::default();
        let now = Duration::from_secs(9);
        assert_eq!(fade.update(cpu(95.0), now), Some(FULL));
    }

    #[test]
    fn idle_to_full_takes_two_seconds_through_busy() {
        let mut fade = idle();
        let updates = play(&mut fade, cpu(100.0), (1_000..9_000).step_by(200));
        let mut colours = vec![IDLE];
        colours.extend(updates.iter().map(|(_, colour)| colour));
        check_rises(&colours);
        assert!(colours.contains(&BUSY), "{updates:?}");
        assert_eq!(updates.last(), Some(&(3_000, FULL)), "{updates:?}");
    }

    #[test]
    fn every_fade_ends_on_the_exact_colour_then_stops() {
        let mut fade = idle();
        let mut start = 1_000;
        for percent in [95.0, 7.0, 50.0, 51.0, 33.3, 88.8, 5.0] {
            let load = cpu(percent);
            let updates = play(&mut fade, load, (start..start + 2_300).step_by(7));
            assert_eq!(updates.last().unwrap().1, load_colour(load), "{percent}%");
            start += 2_300;
            // An hour of the same load asks for nothing more.
            let steady = play(&mut fade, load, (start..start + 3_600_000).step_by(1_000));
            assert_eq!(steady, [], "{percent}%");
            start += 3_600_000;
        }
    }

    #[test]
    fn updates_are_never_closer_than_a_fifth_of_a_second() {
        let mut fade = idle();
        let mut times = vec![0];
        // The load changes at awkward moments, and the caller asks every millisecond.
        for (turn, start) in (1..30_000).step_by(130).enumerate() {
            let load = cpu([100.0, 40.0, 0.0, 70.0, 70.0, 0.0, 0.0][turn % 7]);
            let updates = play(&mut fade, load, start..start + 130);
            times.extend(updates.iter().map(|(time, _)| time));
        }
        assert!(times.len() > 50, "{times:?}");
        assert!(times.is_sorted_by(|a, b| b - a >= 200), "{times:?}");
    }

    #[test]
    fn a_new_target_carries_on_from_the_colour_shown() {
        let mut fade = idle();
        let mut rise = play(&mut fade, cpu(100.0), 0..1_100);
        // Turn back just before an update is due, when the fade is furthest from what it sent.
        let mut fall = play(&mut fade, cpu(0.0), 1_199..4_000);
        assert_eq!(fall.last().unwrap().1, IDLE);
        fall.reverse();
        fall.push(rise.pop().unwrap());
        check_rises(&fall.iter().map(|(_, colour)| *colour).collect::<Vec<_>>());
    }

    #[test]
    fn a_long_gap_is_not_a_jump() {
        const NIGHT: u64 = 8 * 60 * 60 * 1_000;
        // Asleep part-way through a fade.
        let mut fade = idle();
        play(&mut fade, cpu(100.0), 0..500);
        let woken = fade.update(cpu(100.0), Duration::from_millis(NIGHT));
        assert!(woken.is_some_and(|colour| colour.blue == 0xff), "{woken:?}");
        let rest = play(&mut fade, cpu(100.0), NIGHT..NIGHT + 2_000);
        assert_eq!(rest.last().unwrap().1, FULL);

        // Asleep while steady, and busy on waking.
        let mut fade = idle();
        let updates = play(&mut fade, cpu(100.0), NIGHT..NIGHT + 300);
        assert_eq!(updates.len(), 1);
        assert!(updates[0].1.blue == 0xff, "{updates:?}");
    }

    #[test]
    fn a_time_that_stops_or_goes_back_asks_for_nothing() {
        let mut fade = idle();
        let shown = play(&mut fade, cpu(100.0), 1_000..1_500);
        let mut colours = vec![shown.last().unwrap().1];
        assert_eq!(play(&mut fade, cpu(100.0), [1_500; 99].into_iter()), []);
        // The load settles and rises again while the time is behind.
        assert_eq!(play(&mut fade, cpu(0.0), 0..10), []);
        assert_eq!(play(&mut fade, cpu(100.0), 0..1_500), []);
        let rest = play(&mut fade, cpu(100.0), 1_500..4_000);
        colours.extend(rest.iter().map(|(_, colour)| colour));
        check_rises(&colours);
        assert_eq!(colours.last(), Some(&FULL));
    }
}
