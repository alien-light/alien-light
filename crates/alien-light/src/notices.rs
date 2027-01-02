//! Decides what `alien-light run --notify` shows on the desktop, and when. It goes by the times it's
//! given, and shows nothing itself.

use std::time::Duration;

use crate::untrusted::clean_lines;

/// How long after the start to show that OpenRGB or a device is missing.
pub(crate) const LATE: Duration = Duration::from_secs(60);
/// How long OpenRGB has to be lost to show that.
pub(crate) const LOST: Duration = Duration::from_secs(30);

/// What one notification says. Only the text can quote a device or a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) title: &'static str,
    pub(crate) text: String,
}

impl Notice {
    fn new(title: &'static str, text: impl Into<String>) -> Self {
        let text = text.into();
        Self { title, text }
    }
}

pub(crate) fn gone() -> Notice {
    let text = "Start or restart its server, and Alien Light will control your lights again.";
    Notice::new("OpenRGB isn't responding", text)
}

/// Says that OpenRGB is back, and names the devices that are still `left_out`, if there are any.
pub(crate) fn back(left_out: &[&str]) -> Notice {
    let text = if left_out.is_empty() {
        "Alien Light is controlling your lights again.".to_owned()
    } else {
        format!("Alien Light is still waiting for: {}.", left_out.join(", "))
    };
    Notice::new("OpenRGB is back", text)
}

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
pub(crate) fn still_waiting(missing: &str) -> Notice {
    if missing.is_empty() {
        let text = "Alien Light will control your lights once its server is on.";
        return Notice::new("Waiting for OpenRGB", text);
    }
    let names: Vec<_> = missing.lines().map(str::trim).collect();
    let text = format!("OpenRGB hasn't found: {}.", names.join(", "));
    Notice::new("Waiting for devices", text)
}

/// Says why `run` ended. The error keeps its own line breaks. Any other unsafe character in it is
/// replaced, because it can quote a device or a file.
pub(crate) fn stopped(error: &anyhow::Error) -> Notice {
    let text = clean_lines(&error.to_string());
    Notice::new("Alien Light has stopped", text)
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
        let notice = stopped(&anyhow::anyhow!("a\u{1b}b\n\nc"));
        assert_eq!(notice.title, "Alien Light has stopped");
        assert_eq!(notice.text, "a\u{fffd}b\nc");
    }
}
