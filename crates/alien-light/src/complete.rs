//! Completes the command line when someone presses Tab.
//!
//! A shell runs what's on its command line, and device names come from outside. So a name is
//! offered only to a shell that inserts it safely.

use std::{collections::BTreeSet, env, ffi::OsStr, sync::mpsc, thread, time::Duration};

use clap::Command;
use clap_complete::{CompleteEnv, engine::ArgValueCompleter};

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
    // fish escapes a candidate as it inserts it, apart from a leading `~`, and so does zsh. The scripts for
    // bash and PowerShell insert it as it is. Every script sets one of these exact names, so
    // anything else gets only the plain names.
    let quotes = shell == "fish" || shell == "zsh";
    CompleteEnv::with_factory(|| with_names(quotes))
        .var(VARIABLE)
        .complete();
}

/// The command line, with the device names that Tab offers after `run --device`.
fn with_names(quotes: bool) -> Command {
    let names = ArgValueCompleter::new(move |typed: &OsStr| {
        let names = names(quotes).unwrap_or_default().into_iter();
        // fish and zsh match what's typed themselves. It reaches here still quoted, so matching it
        // here would lose names.
        let matching = names
            .filter(|name| quotes || typed.to_str().is_some_and(|typed| name.starts_with(typed)));
        matching.map(Into::into).collect()
    });
    cli().mut_subcommand("run", |run| {
        run.mut_arg("device", |device| device.add(names))
    })
}

/// The names to offer, each once, or `None` if they can't be read in time or the command line is
/// wrong. It only reads from OpenRGB.
fn names(quotes: bool) -> Option<Vec<String>> {
    let (port, given) = typed()?;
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
fn typed() -> Option<(u16, BTreeSet<String>)> {
    let words = env::args_os().skip_while(|word| word != "--").skip(1);
    let mut words: Vec<_> = words
        .map(|word| unquoted(&word.to_string_lossy()))
        .collect();
    // bash and zsh say which word Tab was pressed in. For the others, it's the last. Blank it, so
    // it doesn't count as given. zsh leaves out an empty last word.
    let index = env::var("_CLAP_COMPLETE_INDEX").ok();
    let index = index.and_then(|index| index.parse().ok());
    let index = index.unwrap_or(words.len().saturating_sub(1));
    if index == words.len() {
        words.push(String::new());
    }
    let word = words.get_mut(index)?;
    *word = if word.starts_with("--device=") {
        "--device=".to_owned()
    } else {
        String::new()
    };
    let matches = cli().try_get_matches_from(words).ok()?;
    let run = matches.subcommand_matches("run")?;
    let given = run.get_many::<String>("device").unwrap_or_default();
    Some((*run.get_one("port")?, given.cloned().collect()))
}

/// Drops the quotes and backslashes, because some shells pass each word as it was typed. This is
/// only for finding the names already given. Two that differ in nothing else count as one there.
fn unquoted(word: &str) -> String {
    word.replace(['\'', '"', '\\'], "")
}
