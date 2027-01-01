//! Tells how long the PC has slept.
//!
//! This module owns every platform difference in that. It never goes by the time of day, because
//! that also moves when someone sets the clock.

use std::time::{Duration, Instant};

use sysinfo::System;

/// Measures the time since it was made, and how much the PC has slept.
pub(crate) struct Stopwatch {
    start: Instant,
    /// How much longer than they were meant to the pauses have taken.
    overslept: Duration,
}

impl Stopwatch {
    pub(crate) fn start() -> Self {
        Self {
            start: Instant::now(),
            overslept: Duration::ZERO,
        }
    }

    /// The time since the start. It leaves out sleep on Linux, and includes it on Windows.
    pub(crate) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// How long the PC has slept since a fixed moment, to about a second, or `None` if that
    /// can't be read. Only the difference between two of these means anything.
    ///
    /// On Linux, the PC's uptime includes sleep, and [`Instant`] doesn't. So a program that was
    /// stopped for a while doesn't count. On Windows, everything that safe code can read includes
    /// sleep, so a pause that takes too long counts, whether the PC slept, the program was
    /// suspended, or a message from OpenRGB arrived slowly. Sleep that starts outside a pause goes
    /// unnoticed there.
    pub(crate) fn asleep(&self) -> Option<Duration> {
        if cfg!(windows) {
            return Some(self.overslept);
        }
        let uptime = Duration::from_secs(System::uptime().ok()?);
        Some(uptime.saturating_sub(self.elapsed()))
    }

    /// Notes a pause that started at `from`, and was meant to last for `meant`.
    pub(crate) fn note_pause(&mut self, from: Duration, meant: Duration) {
        let took = self.elapsed().saturating_sub(from);
        self.overslept = self.overslept.saturating_add(took.saturating_sub(meant));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::Stopwatch;

    #[test]
    #[cfg(not(windows))]
    fn a_long_pause_alone_is_not_sleep() {
        let mut watch = Stopwatch::start();
        let before = watch.asleep().unwrap();
        // The start is the fixed moment here, so this is about how long the PC has been up.
        assert!(before > Duration::ZERO, "{before:?}");
        std::thread::sleep(Duration::from_millis(2_500));
        watch.note_pause(Duration::ZERO, Duration::ZERO);
        let more = watch.asleep().unwrap().saturating_sub(before);
        assert!(more <= Duration::from_secs(1), "{more:?}");
    }

    #[test]
    #[cfg(windows)]
    fn only_the_time_a_pause_was_not_meant_to_take_is_sleep() {
        let mut watch = Stopwatch::start();
        std::thread::sleep(Duration::from_millis(300));
        watch.note_pause(Duration::ZERO, Duration::from_secs(60));
        assert_eq!(watch.asleep(), Some(Duration::ZERO));
        watch.note_pause(Duration::ZERO, Duration::from_millis(100));
        let asleep = watch.asleep().unwrap();
        assert!(asleep >= Duration::from_millis(200), "{asleep:?}");
    }
}
