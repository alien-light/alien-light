//! The fade, which moves the colour shown towards the colour that the load asks for.
//!
//! The constants here become settings later.

use std::{collections::VecDeque, time::Duration};

use crate::{Climb, Colour, Load, colour_at, position};

/// The shortest time between two updates, which allows at most 5 a second.
///
/// Each update can wear a device, so this is a safety rule. Call [`Fade::update`] this often to
/// see every update as soon as it's due.
///
/// The limit is for one [`Fade`]. A second one, or a restart, sends its first update at once. So
/// the code that sends must keep its own limit for each device.
pub const UPDATE_GAP: Duration = Duration::from_millis(200);

/// How long the parts of a change take, which differ between a sweep and everything else.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    /// How long the fade from idle to full takes. A smaller change takes less, in proportion.
    whole_fade: Duration,
    /// How far back smoothing looks. The smoothed load is the median over this time.
    ///
    /// An average would have to be too slow for a real change before it hid a one-second spike.
    smoothing: Duration,
    /// The share of that time that has to agree before a fade under way goes somewhere else. At
    /// half, it follows the median.
    turn: f32,
}

/// The timing for one colour, and for a climb without a sweep.
pub(crate) const USUAL: Timing = Timing {
    whole_fade: Duration::from_secs(2),
    smoothing: Duration::from_millis(4_500),
    turn: 0.5,
};

/// The timing for a sweep.
pub(crate) const SWEEP: Timing = Timing {
    // Its path is longer than a climb's, so in the usual time the light would move too fast.
    whole_fade: Duration::from_secs(5),
    // Its fade is slower, so it has to start sooner to keep up with the load. A change shows once
    // it has lasted for more than 1.2 seconds, so a spike of two readings does too.
    smoothing: Duration::from_secs(2),
    // Its smoothing holds only two readings, so a load that alternates flips the median each time,
    // sooner than a fade can end. It would then send updates for as long as that went on.
    turn: AGREEMENT,
};

/// The most time that one update moves the colour by. After a long gap, such as sleep, the fade
/// goes on from where it was instead of flashing to its end.
const LONGEST_STEP: Duration = Duration::from_millis(400);

/// The share of [`Timing::smoothing`] that has to agree before a fade starts.
///
/// At half, a load that pulses evenly tips the median back and forth without end. At 0.6 of the
/// usual smoothing, a change has to last for 2.7 seconds, so a pulse of two readings doesn't show,
/// and idle to full settles about 4.6 seconds after the first full reading. A higher share ignores
/// longer pulses, and holds back a real change for as much longer.
const AGREEMENT: f32 = 0.6;

/// The smallest change that starts a fade, as a share of the line from idle to full. Reaching
/// either end always starts one.
const LEAST_CHANGE: f32 = 0.05;

/// Moves the colour shown towards the load's colour over time, and says when to send it.
///
/// It moves along the same line of colours that [`load_colour`](crate::load_colour) uses, so a
/// fade between idle and full always goes through busy.
#[derive(Clone, Debug, Default)]
pub struct Fade {
    smoothing: Smoothing,
    /// The smoothed load's position at the last call, which is where a fade is going.
    target: f32,
    /// Where the last update sits on the line of colours, or `None` before the first.
    shown: Option<f32>,
    /// Whether a fade has started and not yet ended.
    moving: bool,
    /// The time that `shown` has been worked out up to. It's never before the last update.
    moved_at: Duration,
}

impl Fade {
    /// The smoothed load that the last update was heading for, as a percentage of the way from
    /// idle to full.
    #[must_use]
    pub fn smoothed_percent(&self) -> f32 {
        self.target * 100.0
    }

    /// Returns the colour to send now, or `None` when there's nothing to send.
    ///
    /// `now` is the time since any fixed moment, such as the program's start. The first update
    /// is the load's own colour, because nothing is known to be showing yet. After that, updates
    /// follow the smoothed load, at least [`UPDATE_GAP`] apart. The last one of a fade is exactly
    /// the smoothed load's colour, and none follow it until that load has moved far enough to
    /// see, or to either end. A `now` that stands still or goes back asks for nothing until it
    /// catches up.
    #[must_use]
    pub fn update(&mut self, load: Load, now: Duration) -> Option<Colour> {
        let same = |a, b| colour_at(a) == colour_at(b);
        self.advance(load, now, USUAL, same).map(colour_at)
    }

    /// Does what [`Fade::update`] does for LEDs that each have their own colour, and returns the
    /// position on the line of colours to give [`Climb::colours`] and [`colour_at`].
    ///
    /// An LED's colour moves faster than the whole load's. So a fade goes on until the whole
    /// load's colour and every LED's are exactly the smoothed load's.
    ///
    /// Give it the same climb each time, because a sweep has its own smoothing.
    #[must_use]
    pub fn update_climb(&mut self, load: Load, now: Duration, climb: &Climb) -> Option<f32> {
        let same = |a, b| colour_at(a) == colour_at(b) && climb.colours(a).eq(climb.colours(b));
        self.advance(load, now, climb.timing(), same)
    }

    /// Returns the position to show now, if it's time for an update. `same` says whether two
    /// positions look the same, which is what ends a fade.
    fn advance(
        &mut self,
        load: Load,
        now: Duration,
        timing: Timing,
        same: impl Fn(f32, f32) -> bool,
    ) -> Option<f32> {
        let window = timing.smoothing;
        self.smoothing.add(load, now, window);
        // Keep heading for the same place while it's still among the loads that agree.
        let least = self.smoothing.reached_by(1.0 - timing.turn, window);
        let most = self.smoothing.reached_by(timing.turn, window);
        let target = self.target.clamp(least, most);
        self.target = target;
        let Some(shown) = self.shown else {
            self.shown = Some(target);
            self.moved_at = now;
            return Some(target);
        };
        // Enough of the recent loads are at least `low`, and enough are at most `high`.
        let low = self.smoothing.reached_by(1.0 - AGREEMENT, window);
        let high = self.smoothing.reached_by(AGREEMENT, window);
        let far = low - shown >= LEAST_CHANGE || shown - high >= LEAST_CHANGE;
        let worth_it = self.moving || far || low >= 1.0 || high <= 0.0;
        if !worth_it || same(shown, target) {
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
        let step = elapsed
            .min(LONGEST_STEP)
            .div_duration_f32(timing.whole_fade);
        let next = target.clamp(shown - step, shown + step);
        self.shown = Some(next);
        self.moved_at = now;
        self.moving = !same(next, target);
        Some(next)
    }
}

/// The load's recent positions on the line of colours, which cover [`Timing::smoothing`] in all.
#[derive(Clone, Debug, Default)]
struct Smoothing {
    /// Each position with how long it lasted, oldest first.
    recent: VecDeque<(f32, Duration)>,
    /// Whether the last load had a GPU reading.
    had_gpu: bool,
    /// The latest time seen.
    seen: Duration,
}

impl Smoothing {
    /// Adds a load, and forgets the ones that no longer count, which are from before `window`.
    ///
    /// Each load stands for the time since the one before. So after a long gap, such as sleep,
    /// the new load covers it all, and the old ones are gone. The first load stands for the time
    /// before it too. A GPU that comes or goes changes what the position measures, so that
    /// starts again in the same way.
    fn add(&mut self, load: Load, now: Duration, window: Duration) {
        let position = position(load);
        if self.had_gpu != load.gpu.is_some() {
            self.recent.clear();
        }
        let mut lasted = now.saturating_sub(self.seen).min(window);
        if self.recent.is_empty() {
            lasted = window;
        }
        self.had_gpu = load.gpu.is_some();
        self.seen = self.seen.max(now);

        // Make room by forgetting the oldest time.
        let mut excess = lasted;
        while let Some((_, oldest)) = self.recent.front_mut() {
            if *oldest > excess {
                *oldest -= excess;
                break;
            }
            excess -= *oldest;
            self.recent.pop_front();
        }
        match self.recent.back_mut() {
            Some((last, time)) if *last == position => *time += lasted,
            _ if lasted.is_zero() => {}
            _ => self.recent.push_back((position, lasted)),
        }
    }

    /// The lowest position that covers `share` of the `window`, counting up from the lowest load. At
    /// 0.5, that's the median.
    fn reached_by(&self, share: f32, window: Duration) -> f32 {
        let mut sorted: Vec<_> = self.recent.iter().copied().collect();
        sorted.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        let mut covered = Duration::ZERO;
        let reached = sorted.iter().find(|(_, time)| {
            covered += *time;
            covered >= window.mul_f32(share)
        });
        reached
            .or(sorted.last())
            .map_or(0.0, |(position, _)| *position)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::Fade;
    use crate::{
        BUSY, Climb, Colour, Direction, FULL, IDLE, Load, colour_at, load_colour, position,
    };

    /// An update, and the millisecond it came at.
    type Update = (u64, Colour);

    fn cpu(cpu: f32) -> Load {
        Load {
            cpu,
            gpu: None,
            memory: 0.0,
        }
    }

    fn gpu(gpu: f32) -> Load {
        Load {
            gpu: Some(gpu),
            ..cpu(0.0)
        }
    }

    /// Plays each reading for a second, as the program does, and collects the updates.
    fn replay(fade: &mut Fade, start: u64, loads: &[Load]) -> Vec<Update> {
        let seconds = (start..).step_by(1_000).zip(loads);
        seconds
            .flat_map(|(at, load)| play(fade, *load, (at..at + 1_000).step_by(200)))
            .collect()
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
            let rises = from.red <= to.red && from.green >= to.green && from.blue >= to.blue;
            assert!(rises, "{from} goes back to {to}");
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
        assert_eq!(play(&mut fade, cpu(0.0), (0..1_000).step_by(200)), []);
        let updates = play(&mut fade, cpu(100.0), (1_000..9_000).step_by(200));
        let mut colours = vec![IDLE];
        colours.extend(updates.iter().map(|(_, colour)| colour));
        check_rises(&colours);
        assert!(colours.contains(&BUSY), "{updates:?}");
        // Smoothing holds it back for 2.6 seconds first.
        assert_eq!(updates[0].0, 3_800, "{updates:?}");
        assert_eq!(updates.last(), Some(&(5_600, FULL)), "{updates:?}");
    }

    #[test]
    fn every_fade_ends_on_the_exact_colour_then_stops() {
        let mut fade = idle();
        let mut start = 1_000;
        for percent in [95.0, 7.0, 50.0, 60.0, 33.3, 88.8, 5.0] {
            let load = cpu(percent);
            let updates = play(&mut fade, load, (start..start + 5_000).step_by(7));
            assert_eq!(updates.last().unwrap().1, load_colour(load), "{percent}%");
            start += 5_000;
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
        for (turn, start) in (1..200_000).step_by(3_130).enumerate() {
            let load = cpu([100.0, 40.0, 0.0, 70.0, 70.0, 0.0, 0.0][turn % 7]);
            let updates = play(&mut fade, load, start..start + 3_130);
            times.extend(updates.iter().map(|(time, _)| time));
        }
        assert!(times.len() > 50, "{times:?}");
        assert!(times.is_sorted_by(|a, b| b - a >= 200), "{times:?}");
    }

    #[test]
    fn a_new_target_carries_on_from_the_colour_shown() {
        let mut fade = Fade::default();
        assert_eq!(play(&mut fade, gpu(0.0), 0..1), [(0, IDLE)]);
        let mut rise = play(&mut fade, gpu(100.0), 1..3_400);
        // Lose the GPU, which turns the fade back at once. Do it just before an update is due,
        // when the fade is furthest from what it sent.
        let turn = rise.last().unwrap().0 + 199;
        let mut fall = play(&mut fade, cpu(0.0), turn..turn + 5_000);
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
        assert_eq!(play(&mut fade, cpu(100.0), 0..3_200).len(), 2);
        let woken = fade.update(cpu(100.0), Duration::from_millis(NIGHT));
        assert!(woken.is_some_and(|colour| colour.blue == 0xff), "{woken:?}");
        let rest = play(&mut fade, cpu(100.0), NIGHT..NIGHT + 2_000);
        assert_eq!(rest.last().unwrap().1, FULL);

        // Asleep while steady, and busy on waking. The readings from before don't count.
        let mut fade = idle();
        let updates = play(&mut fade, cpu(100.0), NIGHT..NIGHT + 300);
        assert_eq!(updates.len(), 1);
        assert!(updates[0].1.blue == 0xff, "{updates:?}");
    }

    #[test]
    fn a_time_that_stops_or_goes_back_asks_for_nothing() {
        let mut fade = idle();
        let shown = play(&mut fade, cpu(100.0), 1_000..3_200);
        let mut colours = vec![shown.last().unwrap().1];
        assert_eq!(play(&mut fade, cpu(100.0), [3_200; 99].into_iter()), []);
        // The load settles and rises again while the time is behind.
        assert_eq!(play(&mut fade, cpu(0.0), 0..10), []);
        assert_eq!(play(&mut fade, cpu(100.0), 0..3_200), []);
        let rest = play(&mut fade, cpu(100.0), 3_200..7_000);
        colours.extend(rest.iter().map(|(_, colour)| colour));
        check_rises(&colours);
        assert_eq!(colours.last(), Some(&FULL));
    }

    #[test]
    fn a_time_that_goes_back_does_not_bring_an_update_or_a_load_forward() {
        let mut fade = Fade::default();
        assert_eq!(play(&mut fade, cpu(0.0), 1_000..1_001), [(1_000, IDLE)]);
        // A GPU that turns up starts a fade at once, but still 200 ms after the last update.
        assert_eq!(play(&mut fade, gpu(100.0), 0..1_200), []);

        // Going over the same second again doesn't make a load last any longer.
        let mut fade = idle();
        play(&mut fade, cpu(0.0), 1..10_000);
        let again = [9_000, 10_000].into_iter().cycle().take(20);
        play(&mut fade, cpu(100.0), again);
        assert_eq!(fade.smoothed_percent(), 0.0);
    }

    #[test]
    fn a_wavering_load_with_a_spike_sends_next_to_nothing() {
        // Like a game's GPU load, one reading a second, which sent 39 updates before smoothing.
        let game = [
            44, 42, 45, 41, 46, 43, 47, 44, 41, 45, 43, 46, 42, 44, 47, 43, 41, 45, 44, 46, 42, 72,
            58, 43, 45, 41, 44, 47, 42, 46, 43, 45, 44, 41, 47, 43, 46, 42, 44, 45, 43, 47, 41, 44,
            46,
        ];
        let updates = replay(&mut Fade::default(), 0, &game.map(|load| gpu(load as f32)));
        assert!(updates.len() <= 3, "{updates:?}");
    }

    #[test]
    fn a_spike_or_a_dip_of_two_readings_sends_nothing() {
        for (usual, odd) in [(44.0, 100.0), (90.0, 0.0)] {
            let loads = [usual, usual, odd, odd, usual, usual, usual].map(gpu);
            let updates = replay(&mut Fade::default(), 0, &loads);
            assert_eq!(updates, [(0, load_colour(gpu(usual)))]);
        }
    }

    /// Pulses between 10% and 90%, and returns the updates in a minute once that has settled.
    /// A reading comes every 5 calls, which are `gap` milliseconds apart.
    fn pulse(period: u64, high: u64, gap: u64) -> Vec<Update> {
        let mut fade = Fade::default();
        let mut updates = Vec::new();
        for at in (0..80_000).step_by(gap as usize * 5) {
            let load = gpu(if at % period < high { 90.0 } else { 10.0 });
            updates.extend(play(
                &mut fade,
                load,
                (at..at + gap * 5).step_by(gap as usize),
            ));
        }
        updates.retain(|(time, _)| (20_000..80_000).contains(time));
        updates
    }

    #[test]
    fn a_load_that_pulses_quickly_settles() {
        for period in (2_000..=4_000).step_by(500) {
            // Even pulses, then uneven ones, with readings that drift off the second.
            for high in [period / 4, period / 2, period * 3 / 4] {
                // One whole fade is 9 updates here. When readings drift further off the second,
                // they slip past the pulse, and now and then see three of its highs in a row.
                // That looks just like a real load of 3 seconds, so it may show.
                for (gap, most) in [(200, 9), (201, 9), (203, 36)] {
                    let sent = pulse(period, high, gap).len();
                    assert!(sent <= most, "{high} of {period}, {gap}: {sent}");
                }
            }
        }
    }

    #[test]
    fn a_load_that_pulses_slowly_is_followed_all_the_way() {
        let updates = pulse(10_000, 5_000, 200);
        for load in [gpu(10.0), gpu(90.0)] {
            let reached = updates
                .iter()
                .filter(|(_, colour)| *colour == load_colour(load));
            // Once in each of the 6 pulses, so no fade turns back part-way.
            assert_eq!(reached.count(), 6, "{updates:?}");
        }
    }

    #[test]
    fn the_smoothed_load_is_where_the_fade_is_going() {
        let mut fade = Fade::default();
        replay(&mut fade, 0, &[cpu(5.0), cpu(5.0), cpu(50.0)]);
        assert_eq!(fade.smoothed_percent(), 0.0);
        replay(&mut fade, 3_000, &[cpu(50.0), cpu(50.0)]);
        assert_eq!(fade.smoothed_percent(), 50.0);
    }

    #[test]
    fn a_small_change_waits_until_it_adds_up() {
        let mut fade = Fade::default();
        // 4 points of load are 4.4% of the line of colours, and 5 are 5.6%.
        assert_eq!(replay(&mut fade, 0, &[cpu(50.0); 9]).len(), 1);
        assert_eq!(replay(&mut fade, 9_000, &[cpu(54.0); 9]), []);
        assert_eq!(replay(&mut fade, 18_000, &[cpu(46.0); 9]), []);
        let updates = replay(&mut fade, 27_000, &[cpu(55.0); 9]);
        assert_eq!(updates.last().unwrap().1, load_colour(cpu(55.0)));

        // A drift of a tenth of a point each second never leaves the colour far behind.
        for step in 0..350 {
            let load = cpu(55.0 + step as f32 / 10.0);
            replay(&mut fade, 36_000 + step * 1_000, &[load]);
            let out = position(load) - fade.shown.unwrap();
            assert!(out.abs() < 0.06, "{load:?} is {out} out");
        }
    }

    #[test]
    fn fully_idle_and_fully_busy_always_count() {
        for (near, end, colour) in [(7.0, 5.0, IDLE), (93.0, 95.0, FULL)] {
            let mut fade = Fade::default();
            replay(&mut fade, 0, &[cpu(near); 9]);
            let updates = replay(&mut fade, 9_000, &[cpu(end); 9]);
            assert_eq!(updates.last().unwrap().1, colour);
            assert_eq!(replay(&mut fade, 18_000, &[cpu(near); 9]), []);
        }
    }

    #[test]
    fn a_gpu_that_comes_or_goes_takes_its_old_readings_with_it() {
        for (before, after) in [(gpu(90.0), cpu(20.0)), (cpu(20.0), gpu(90.0))] {
            let mut fade = Fade::default();
            replay(&mut fade, 0, &[before; 9]);
            let updates = replay(&mut fade, 9_000, &[after; 3]);
            // The fade starts at once, with no wait for the smoothing.
            assert_eq!(updates[0].0, 9_200);
            assert_eq!(updates.last().unwrap().1, load_colour(after));
        }
    }

    #[test]
    fn only_a_climb_goes_on_until_every_led_is_exact() {
        let climb = Climb::new(&[0.0, 30.0, 90.0].map(|z| [0.0, 0.0, z]));
        for (from, to, end) in [(0.0, 100.0, FULL), (100.0, 0.0, IDLE)] {
            let (mut whole, mut each) = (Fade::default(), Fade::default());
            // Nine steps of 0.111 leave the whole load's colour exact. An LED is still one short.
            let updates = play(&mut whole, cpu(from), 0..1).len()
                + play(&mut whole, cpu(to), (222..12_000).step_by(222)).len();
            let climbed = (0..12_000).step_by(222).filter_map(|time| {
                let load = cpu(if time == 0 { from } else { to });
                let position = each.update_climb(load, Duration::from_millis(time), &climb)?;
                Some(climb.colours(position).collect::<Vec<_>>())
            });
            let climbed: Vec<_> = climbed.collect();
            assert_eq!((updates, whole.shown.map(colour_at)), (10, Some(end)));
            assert_ne!(climbed[9], [end; 3]);
            assert_eq!(climbed[10..], [[end; 3]], "{from} to {to}");
        }
    }

    /// Plays each reading for 5 calls, `gap` milliseconds apart, to a climb or to a sweep along x.
    /// Collects when each update came and its LEDs' colours.
    fn replay_climb(
        sweep: Option<Direction>,
        gap: usize,
        loads: &[f32],
    ) -> Vec<(usize, Vec<Colour>)> {
        // A line along x, then one LED above it, so a sweep has a different path from a climb.
        let parts: [&[_]; 2] = [&[[0.0; 3], [90.0, 0.0, 0.0]], &[[0.0, 0.0, 60.0]]];
        let climb = Climb::of_parts(&parts, sweep);
        let mut fade = Fade::default();
        let updates = (0..loads.len() * 5).filter_map(|call| {
            let now = Duration::from_millis((call * gap) as u64);
            let position = fade.update_climb(cpu(loads[call / 5]), now, &climb)?;
            Some((call * gap, climb.colours(position).collect()))
        });
        updates.collect()
    }

    #[test]
    fn a_sweep_starts_sooner_and_takes_five_seconds_and_both_end_exact() {
        // The jump comes at 1 second. Smoothing holds it back until it has lasted for more than
        // 2.7 seconds, or 1.2 in a sweep, and the first step of the fade is one update later.
        for (sweep, first, last) in [(None, 3_800, 5_600), (Some(Direction::X), 2_400, 7_200)] {
            for (from, to, end) in [(0.0, 100.0, FULL), (100.0, 0.0, IDLE)] {
                let updates = replay_climb(sweep, 200, &[&[from][..], &[to; 19]].concat());
                assert_eq!(updates[1].0, first, "{sweep:?}, {from} to {to}");
                assert_eq!(updates.last(), Some(&(last, vec![end; 3])), "{sweep:?}");
            }
        }
    }

    #[test]
    fn a_spike_shows_in_a_sweep_only_from_two_readings() {
        let spike = |count| [&[0.0; 5][..], &vec![100.0; count], &[0.0; 15]].concat();
        let blue = vec![IDLE; 3];
        for (sweep, count) in [(None, 2), (Some(Direction::X), 1)] {
            let updates = replay_climb(sweep, 200, &spike(count));
            assert_eq!(updates, [(0, blue.clone())], "{sweep:?}, {count}");
        }
        let updates = replay_climb(Some(Direction::X), 200, &spike(2));
        assert!(
            updates.iter().any(|(_, colours)| *colours != blue),
            "{updates:?}"
        );
        assert_eq!(updates.last().unwrap().1, blue, "{updates:?}");
    }

    #[test]
    fn a_sweep_settles_while_a_load_goes_up_and_down_too_quickly_to_follow() {
        // Each starts with two high readings, which start a fade. The last one then holds low for
        // two, so it goes back to blue and stays there.
        for (pulse, end) in [
            (&[0.0, 100.0][..], FULL),
            (&[0.0, 100.0, 100.0], FULL),
            (&[0.0, 0.0, 100.0], IDLE),
        ] {
            let loads = [&[0.0, 100.0, 100.0], &*pulse.repeat(30)].concat();
            for gap in 200..=203 {
                let updates = replay_climb(Some(Direction::X), gap, &loads);
                let (last, colours) = updates.last().unwrap();
                assert!(*last < 12_000, "{pulse:?}, {gap}: still going at {last}");
                assert_eq!(*colours, [end; 3], "{pulse:?}, {gap}");
            }
        }
    }
}
