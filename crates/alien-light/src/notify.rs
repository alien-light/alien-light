//! Shows desktop notifications with `notify-send`, which comes with libnotify on Linux.
//!
//! This module owns the platform difference in that, which is that Windows has none yet. Nothing is
//! printed when one can't be shown, because the same news is already on standard error.

use std::{
    process::{Command, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};

use crate::notices::Notice;

/// The program that shows them, which is looked for on the `PATH`.
const PROGRAM: &str = "notify-send";
/// How long the program gets before it's ended, so hung ones never pile up.
pub(crate) const LIMIT: Duration = Duration::from_secs(3);
/// The most characters of a text to show.
const MAX_LENGTH: usize = 400;

/// The program that shows notifications, or `None` if they aren't wanted.
#[derive(Clone, Copy)]
pub(crate) struct Notifier(pub(crate) Option<&'static str>);

impl Notifier {
    /// It's an error if they're `wanted` and this platform has none.
    pub(crate) fn new(wanted: bool) -> Result<Self> {
        if cfg!(windows) && wanted {
            bail!(
                "`--notify` doesn't work on Windows yet, so nothing has changed. Leave it out, and \
                 run this again."
            );
        }
        Ok(Self(wanted.then_some(PROGRAM)))
    }

    /// Starts to show `notice` if that's wanted, and returns at once. A thread of its own runs the
    /// program and waits for it, so a slow one holds nothing up, and one that has ended doesn't
    /// stay as a zombie.
    pub(crate) fn show(self, notice: &Notice) -> Option<JoinHandle<()>> {
        let mut command = Command::new(self.0?);
        // Without this, the desktop labels it "Notify Send".
        command.arg("--app-name=Alien Light");
        // After `--`, nothing is read as an option.
        command.args(["--", notice.title, &plain(&notice.text)]);
        command.stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let run = move || {
            let Ok(mut child) = command.spawn() else {
                return;
            };
            let started = Instant::now();
            while matches!(child.try_wait(), Ok(None)) && started.elapsed() < LIMIT {
                thread::sleep(Duration::from_millis(20));
            }
            // These do nothing to one that has ended.
            let _ = child.kill();
            let _ = child.wait();
        };
        thread::Builder::new().spawn(run).ok()
    }

    /// Shows `notice`, and waits for that for up to [`LIMIT`], because systemd can end what a
    /// service started as soon as the service itself ends.
    pub(crate) fn show_last(self, notice: &Notice) {
        if let Some(showing) = self.show(notice) {
            let _ = showing.join();
        }
    }
}

/// Shortens `text`, and writes it so that it's shown as it is.
///
/// `notify-send` expands backslash escapes in the body, and the desktop can read what's left as
/// markup.
fn plain(text: &str) -> String {
    let mut short: String = text.chars().take(MAX_LENGTH).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
        .replace('\\', r"\\")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn a_text_is_cut_at_400_characters_before_it_is_escaped() {
        let whole = "é".repeat(399) + "<";
        assert_eq!(plain(&whole), "é".repeat(399) + "&lt;");
        assert_eq!(plain(&(whole.clone() + "b")), plain(&whole) + "…");
    }
}
