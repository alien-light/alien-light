//! Decides what `alien-light run --notify` shows on the desktop, and when. It goes by the times it's
//! given, and shows nothing itself.

use std::time::Duration;

use crate::untrusted::clean;

/// How long after the start to show that OpenRGB or a device is missing.
pub(crate) const LATE: Duration = Duration::from_secs(60);
/// How long OpenRGB has to be lost to show that.
pub(crate) const LOST: Duration = Duration::from_secs(30);

pub(crate) const GONE: &str = "OpenRGB has been gone for 30 seconds, so the lights aren't following \
                               the load. Check that it's running and its server is on.";
pub(crate) const BACK: &str = "OpenRGB is back, and the lights are following the load again.";

/// Something that's shown once if it goes on for too long.
pub(crate) struct Overdue {
    limit: Duration,
    /// When it started, if it's going on.
    since: Option<Duration>,
    shown: bool,
}

impl Overdue {
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            limit,
            since: None,
            shown: false,
        }
    }

    /// Notes that it's going on, and returns whether to show that now. The first call starts it.
    pub(crate) fn is_due(&mut self, now: Duration) -> bool {
        let since = *self.since.get_or_insert(now);
        let is_due = !self.shown && now.saturating_sub(since) >= self.limit;
        self.shown |= is_due;
        is_due
    }

    /// Notes that it's over, and returns whether it was shown.
    pub(crate) fn end(&mut self) -> bool {
        let shown = self.shown;
        *self = Self::new(self.limit);
        shown
    }
}

/// Says what the start is waiting for, which is OpenRGB itself if no device is `missing`. Their
/// names are on lines of their own.
pub(crate) fn still_waiting(missing: &str) -> String {
    if missing.is_empty() {
        return "Still waiting for OpenRGB. Check that it's running and its server is on."
            .to_owned();
    }
    let names: Vec<_> = missing.lines().map(str::trim).collect();
    format!("Still waiting for OpenRGB to find: {}.", names.join(", "))
}

/// Says why `run` ended. The error keeps its own line breaks. Any other unsafe character in it is
/// replaced, because it can quote a device or a file.
pub(crate) fn stopped(error: &anyhow::Error) -> String {
    let error = error.to_string();
    let lines = error.lines().filter(|line| !line.trim().is_empty());
    let lines: Vec<_> = lines.map(clean).collect();
    format!("Alien Light has stopped. {}", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{LATE, LOST, Overdue, stopped};

    #[test]
    fn each_is_due_once_and_not_a_moment_early() {
        for (limit, milliseconds) in [(LATE, 60_000), (LOST, 30_000)] {
            let mut overdue = Overdue::new(limit);
            let times = [0, milliseconds - 1, milliseconds, milliseconds * 2];
            let due = times.map(|at| overdue.is_due(Duration::from_millis(7 + at)));
            assert_eq!(due, [false, false, true, false], "{limit:?}");
        }
    }

    #[test]
    fn an_error_keeps_only_its_line_breaks() {
        let text = stopped(&anyhow::anyhow!("a\u{1b}b\n\nc"));
        assert_eq!(text, "Alien Light has stopped. a\u{fffd}b\nc");
    }
}
