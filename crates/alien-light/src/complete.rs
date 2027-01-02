//! Completes the command line when someone presses Tab.
//!
//! A shell runs what's on its command line, and device names come from outside. So a name is
//! offered only to a shell that inserts it safely.

use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::Duration,
};

use clap::Command;
use clap_complete::{
    CompleteEnv,
    engine::{self, ArgValueCompleter},
    env::{Bash, Elvish, EnvCompleter, Fish, Powershell, Shells, Zsh},
};

use crate::{cli, untrusted::clean};

/// The variable a shell sets to ask for completions. It's the program's own, because another
/// program's set-up could export clap's default, `COMPLETE`.
const VARIABLE: &str = "ALIEN_LIGHT_COMPLETE";

/// How long Tab can wait for the whole list of devices.
const PATIENCE: Duration = Duration::from_millis(800);

/// Answers a shell that asks for completions, and then exits. Otherwise, it does nothing.
pub(crate) fn answer() {
    // `CompleteEnv` removes the variable before it asks for the names.
    let shell = env::var_os(VARIABLE).unwrap_or_default();
    // fish escapes a candidate as it inserts it, apart from a leading `~`, and so does zsh. The
    // scripts for bash and PowerShell insert it as it is. Every script sets one of these exact
    // names, so anything else gets only the plain names.
    let quotes = shell == "fish" || shell == "zsh";
    let splits = shell == "bash";
    CompleteEnv::with_factory(|| with_names(quotes, splits))
        .var(VARIABLE)
        .shells(Shells(&[&JoinedBash, &Elvish, &Fish, &Powershell, &Zsh]))
        .complete();
}

/// `clap_complete`'s bash, but for an option that bash split from its value.
struct JoinedBash;

impl EnvCompleter for JoinedBash {
    fn name(&self) -> &'static str {
        Bash.name()
    }

    fn is(&self, name: &str) -> bool {
        Bash.is(name)
    }

    fn write_registration(
        &self,
        var: &str,
        name: &str,
        bin: &str,
        completer: &str,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        Bash.write_registration(var, name, bin, completer, out)
    }

    /// Does what `clap_complete`'s does, which can't be given another index than the script's.
    fn write_complete(
        &self,
        command: &mut Command,
        words: Vec<OsString>,
        folder: Option<&Path>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let (words, index) = joined(words, index().unwrap_or_default());
        let separator = env::var("_CLAP_IFS").unwrap_or_else(|_| "\n".to_owned());
        let candidates = engine::complete(command, words, index, folder)?;
        let values = candidates
            .iter()
            .map(|each| each.get_value().to_string_lossy());
        out.write_all(values.collect::<Vec<_>>().join(&*separator).as_bytes())
    }
}

/// Which word Tab was pressed in, if the shell says. bash and zsh do.
fn index() -> Option<usize> {
    env::var("_CLAP_COMPLETE_INDEX").ok()?.parse().ok()
}

/// Drops each `=` that bash made a word of its own, and moves `index` to match.
///
/// bash splits `--port=7000` into `--port`, `=`, and `7000`. Without the `=`, that means the same.
/// bash replaces only the part after the `=`, so a candidate can't start with `--device=` either.
fn joined(words: Vec<OsString>, index: usize) -> (Vec<OsString>, usize) {
    let mut kept: Vec<OsString> = Vec::with_capacity(words.len());
    let mut moved = index;
    for (place, word) in words.into_iter().enumerate() {
        let follows_option = kept
            .last()
            .is_some_and(|last| last.to_string_lossy().starts_with("--"));
        if place != index && word == "=" && follows_option {
            if place < index {
                moved = moved.saturating_sub(1);
            }
        } else {
            kept.push(word);
        }
    }
    (kept, moved)
}

/// The command line, with the device names that Tab offers after each `--device`.
fn with_names(quotes: bool, splits: bool) -> Command {
    let names = ArgValueCompleter::new(move |typed: &OsStr| {
        let names = names(quotes, splits).unwrap_or_default().into_iter();
        // fish and zsh match what's typed themselves. It reaches here still quoted, so matching it
        // here would lose names.
        let matching = names
            .filter(|name| quotes || typed.to_str().is_some_and(|typed| name.starts_with(typed)));
        matching.map(Into::into).collect()
    });
    let offer = |command: Command| command.mut_arg("device", |device| device.add(names.clone()));
    cli()
        .mut_subcommand("run", offer)
        .mut_subcommand("identify", offer)
        .mut_subcommand("autostart", |command| command.mut_subcommand("on", offer))
}

/// The names to offer, each once, or `None` if they can't be read in time or the command line is
/// wrong. It only reads from OpenRGB.
fn names(quotes: bool, splits: bool) -> Option<Vec<String>> {
    let (port, given) = typed(splits)?;
    let mut offered = BTreeSet::new();
    let (sender, receiver) = mpsc::channel();
    // OpenRGB can be slow at each step, so the limit is on all of them together. The thread ends
    // with the program.
    let list = move || sender.send(alien_light_openrgb::devices(port, PATIENCE));
    thread::Builder::new().spawn(list).ok()?;
    let devices = receiver.recv_timeout(PATIENCE).ok()?.ok()?;
    let names = devices.into_iter().map(|device| device.name);
    Some(
        names
            .filter(|name| {
                is_safe(name, quotes)
                    && !given.contains(&unquoted(name))
                    && offered.insert(name.clone())
            })
            .collect(),
    )
}

/// Whether a shell can insert `name` as one argument that means only itself.
fn is_safe(name: &str, quotes: bool) -> bool {
    let is_plain = |character: char| character.is_ascii_alphanumeric() || "-_.".contains(character);
    // A line break or a tab would end the candidate, and a leading `-` makes it an option. fish
    // doesn't escape a leading `~`, so `~root` would become a folder.
    !name.starts_with(['-', '~']) && clean(name) == name && (quotes || name.chars().all(is_plain))
}

/// The port to ask, and the names already given, from the command line the shell passed.
fn typed(splits: bool) -> Option<(u16, BTreeSet<String>)> {
    let words = env::args_os().skip_while(|word| word != "--").skip(1);
    let words: Vec<_> = words.collect();
    // For a shell that doesn't say which word Tab was pressed in, it's the last.
    let index = index().unwrap_or(words.len().saturating_sub(1));
    let (words, index) = if splits {
        joined(words, index)
    } else {
        (words, index)
    };
    let words = words.iter().map(|word| unquoted(&word.to_string_lossy()));
    let mut words: Vec<_> = words.collect();
    // Blank that word, so it doesn't count as given. zsh leaves out an empty last word.
    if index == words.len() {
        words.push(String::new());
    }
    let word = words.get_mut(index)?;
    *word = if word.starts_with("--device=") {
        "--device=".to_owned()
    } else {
        String::new()
    };
    // Someone can press Tab before they've typed the other options that `identify` needs.
    let cli = cli().mut_subcommand("identify", |identify| {
        identify.mut_args(|option| option.required(false))
    });
    let matches = cli.try_get_matches_from(words).ok()?;
    let (_, command) = matches.subcommand()?;
    // `autostart` has commands of its own.
    let command = command.subcommand().map_or(command, |(_, inner)| inner);
    let given = command.try_get_many::<String>("device").ok()?;
    let given = given.unwrap_or_default().cloned().collect();
    Some((*command.get_one("port")?, given))
}

/// Drops the quotes and backslashes, because some shells pass each word as it was typed. This is
/// only for finding the names already given. Two that differ in nothing else count as one there.
fn unquoted(word: &str) -> String {
    word.replace(['\'', '"', '\\'], "")
}
