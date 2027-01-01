//! The `alien-light` program, which shows what Alien Light can see from a terminal, makes the
//! devices you name or lay out follow the load, lights chosen LEDs so you can see where they are,
//! and checks a layout, which is a file that says where they are.
//!
//! The names it prints come from outside, so it treats them as untrusted.
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::mem_forget,
    clippy::panic,
    clippy::unwrap_used
)]

mod autostart;
mod check;
mod complete;
mod devices;
mod identify;
mod layout;
mod load;
mod lock;
mod meter;
mod notices;
mod notify;
mod readings;
mod run;
mod sleep;
mod target;
mod untrusted;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use alien_light::Direction;
use anyhow::{Context, Result, bail};
use clap::{
    Arg, ArgAction, ArgGroup, ArgMatches, Command, ValueHint,
    builder::{PossibleValuesParser, TypedValueParser},
    value_parser,
};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use notify::Notifier;
use readings::{PATTERNS, SimulatedLoad};
use target::{Leds, Target};

/// The port OpenRGB's server uses unless someone changes it.
const OPENRGB_PORT: &str = "6742";
/// What `--skill` prints, which tells an agent how to use the program.
const MANUAL: &str = include_str!("../SKILL.md");

/// The exit code of `check` for a file that's fine by itself, but wasn't compared with the devices.
const NOT_COMPARED: u8 = 3;
/// What `--wait` takes to wait with no end.
const FOREVER: &str = "forever";

fn main() -> Result<ExitCode> {
    complete::answer();
    let matches = cli().get_matches();
    if let Some(("check", arguments)) = matches.subcommand() {
        return check(arguments);
    }
    run_command(&matches).map(|()| ExitCode::SUCCESS)
}

fn check(arguments: &ArgMatches) -> Result<ExitCode> {
    let port = arguments
        .get_one("port")
        .context("--port should have a default")?;
    let file: &PathBuf = arguments
        .get_one("file")
        .context("the file should be required")?;
    let report = check::run(file, *port)?;
    printed(io::stdout().lock().write_all(report.text.as_bytes()))?;
    Ok(if report.compared {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(NOT_COMPARED)
    })
}

/// Runs any command but `check`, whose exit code can say more.
fn run_command(matches: &ArgMatches) -> Result<()> {
    let output = match matches.subcommand() {
        None if matches.get_flag("skill") => MANUAL.to_owned(),
        Some(("devices", arguments)) => {
            let port = arguments
                .get_one("port")
                .context("--port should have a default")?;
            devices::list(*port, arguments.get_flag("json"))?
        }
        Some(("load", arguments)) => load::once(arguments.get_flag("json"))?,
        Some(("run", arguments)) => {
            let out = io::stdout().lock();
            let layout = arguments.get_one::<PathBuf>("layout");
            let sweep = arguments.get_one("sweep").copied();
            let simulated = arguments.get_one::<SimulatedLoad>("simulate-load").cloned();
            if arguments.get_flag("dry-run") {
                let parts = layout
                    .map(|file| check::alone(file))
                    .transpose()?
                    .unwrap_or_default();
                return printed(load::dry_run(&parts, sweep, simulated, out)?);
            }
            let port = arguments
                .get_one("port")
                .context("--port should have a default")?;
            let wait = *arguments
                .get_one("wait")
                .context("--wait should have a default")?;
            let notifier = Notifier::new(arguments.get_flag("notify"))?;
            let follow = || {
                // It's held until this returns, which is after the lights turn blue.
                let _lock = lock::take(*port)?;
                if let Some(file) = layout {
                    return run::climb(*port, wait, notifier, file, sweep, simulated, out);
                }
                let names = arguments.get_many("device").unwrap_or_default();
                let names: Vec<&String> = names.collect();
                run::run(*port, wait, notifier, &names, simulated, out)
            };
            let ended = follow();
            if let Err(error) = &ended {
                notifier.show_last(&notices::stopped(error));
            }
            return printed(ended?);
        }
        Some(("autostart", arguments)) => match arguments.subcommand() {
            Some(("on", arguments)) => autostart::on(arguments)?,
            Some(("off", _)) => autostart::off()?,
            _ => autostart::status()?,
        },
        Some(("identify", arguments)) => {
            let port = arguments
                .get_one("port")
                .context("--port should have a default")?;
            let text = |name| arguments.get_one::<String>(name).cloned();
            let target = Target {
                asker: &identify::ASKER,
                device: text("device").context("--device should be required")?,
                location: text("location"),
                zone: text("zone").context("--zone should be required")?,
                leds: *arguments
                    .get_one("leds")
                    .context("--leds should be required")?,
            };
            // As for `run`, above.
            let _lock = lock::take(*port)?;
            return identify::run(*port, &target, io::stdout().lock());
        }
        _ => bail!("this command isn't built yet"),
    };
    let mut stdout = io::stdout().lock();
    printed(
        stdout
            .write_all(output.as_bytes())
            .and_then(|()| stdout.flush()),
    )
}

/// The options that say which lights follow which load, which `run` and `autostart on` share.
fn lights_options() -> [Arg; 5] {
    let device = Arg::new("device")
        .long("device")
        .value_name("NAME")
        .action(ArgAction::Append)
        .help(
            "Change every device that has this name, written exactly as in `alien-light devices`. \
             Repeat it for more names",
        );
    let layout = Arg::new("layout")
        .long("layout")
        .value_name("FILE")
        .conflicts_with("device")
        .value_parser(value_parser!(PathBuf))
        // For the reason that `check` has below.
        .value_hint(ValueHint::Other)
        .help(
            "Change the devices in this layout, so the load climbs from its lowest LEDs to its \
             highest",
        );
    let sweep = Arg::new("sweep")
        .long("sweep")
        .value_name("DIRECTION")
        // These are spelled as a ring's `facing` is in a layout. Without this, `-x` would be taken for an option.
        .allow_hyphen_values(true)
        .requires("layout")
        // Clap drops what an option requires if something else given conflicts with that.
        .conflicts_with("device")
        .value_parser(
            PossibleValuesParser::new(["x", "-x", "y", "-y"]).try_map(|given| match &*given {
                "x" => Ok(Direction::X),
                "-x" => Ok(Direction::MinusX),
                "y" => Ok(Direction::Y),
                "-y" => Ok(Direction::MinusY),
                _ => Err("this direction isn't built yet"),
            }),
        )
        .help(
            "Make the load run this way along the layout's lowest LEDs, climb, and run back along \
             the highest",
        );
    let simulated = Arg::new("simulate-load")
        .long("simulate-load")
        .value_name("WHAT")
        // Without this, `-5` would be taken for an option, and the error wouldn't say what to use.
        .allow_hyphen_values(true)
        .value_parser(SimulatedLoad::parse)
        .add(ArgValueCandidates::new(|| {
            PATTERNS.map(CompletionCandidate::new).into()
        }))
        .help(
            "Follow a simulated load instead of this PC's, to try things out: a whole number from \
             0 to 100, `rise`, `jump`, or `blips`",
        );
    [device, layout, sweep, simulated, port()]
}

fn port() -> Arg {
    Arg::new("port")
        .long("port")
        .value_name("PORT")
        .value_parser(value_parser!(u16).range(1..))
        .default_value(OPENRGB_PORT)
        .help("The port of OpenRGB's server on this computer")
}

fn cli() -> Command {
    let json = Arg::new("json")
        .long("json")
        .action(ArgAction::SetTrue)
        .help("Print JSON, for a script or an agent");
    let devices = Command::new("devices")
        .about("List the devices OpenRGB has found, without changing them")
        .args([port(), json.clone()]);
    let load = Command::new("load")
        .about("Show how hard the PC is working, and the colour that gives")
        .arg(json);
    let dry_run = Arg::new("dry-run")
        .long("dry-run")
        .action(ArgAction::SetTrue)
        .conflicts_with("device")
        .help("Print each colour that would be sent, and send nothing");
    let wait = Arg::new("wait")
        .long("wait")
        .value_name("SECONDS")
        .value_parser(parse_wait)
        .add(ArgValueCandidates::new(|| {
            vec![CompletionCandidate::new(FOREVER)]
        }))
        .default_value("30")
        .requires("lights")
        .conflicts_with("dry-run")
        .help(
            "How long to wait at the start for OpenRGB and the devices: from 0 to 600 seconds, or \
             `forever`",
        );
    let notify = Arg::new("notify")
        .long("notify")
        .action(ArgAction::SetTrue)
        .requires("lights")
        .conflicts_with("dry-run")
        .help(
            "Also show a desktop notification if OpenRGB or a device is still missing after a \
             minute, if OpenRGB is lost for 30 seconds, or if an error ends this. It needs \
             `notify-send`, so it's only for Linux",
        );
    let lights = ArgGroup::new("lights").args(["device", "layout"]);
    let run = Command::new("run")
        .about("Make the devices you name, or the ones in a layout, follow the load until you press Ctrl+C")
        .args(lights_options())
        .args([wait, notify, dry_run])
        .group(lights.clone());
    let on = Command::new("on")
        .about("Start `run` with these options now, and each time you log in")
        .args(lights_options())
        .group(lights.required(true));
    let off = Command::new("off").about("Stop it, and don't start it at login any more");
    let status = Command::new("status").about("Say whether it's on and running, and how");
    let autostart = Command::new("autostart")
        .about("Make the lights follow the load after each login, with no terminal open")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommands([on, off, status]);
    let one_device = Arg::new("device")
        .long("device")
        .value_name("NAME")
        .required(true)
        .help("The device's name, written exactly as in `alien-light devices`");
    let location = Arg::new("location")
        .long("location")
        .value_name("TEXT")
        .help(
            "Any piece of the device's location that no other device with its name has, such as \
             `address 0x19`. It's needed only when devices share a name",
        );
    let zone = Arg::new("zone")
        .long("zone")
        .value_name("ZONE")
        .required(true)
        .help("The zone's name, written exactly as in `alien-light devices`");
    let leds = Arg::new("leds")
        .long("leds")
        .value_name("RANGE")
        .required(true)
        .value_parser(Leds::parse)
        .help("The LEDs to light, counted from 0 in the zone, such as `0-7` or `3`");
    let identify = Command::new("identify")
        .about("Light only the LEDs you choose, from blue to red, until you press Ctrl+C")
        .args([one_device, location, zone, leds, port()]);
    let file = Arg::new("file")
        .value_name("FILE")
        .required(true)
        .value_parser(value_parser!(PathBuf))
        // Tab in bash and PowerShell would insert a file's name without quoting it.
        .value_hint(ValueHint::Other)
        .help("The layout, which is a TOML file that says where the LEDs are");
    let check = Command::new("check")
        .about("Say what's wrong with a layout of where the LEDs are, without changing any device")
        .args([file, port()]);
    let skill = Arg::new("skill")
        .long("skill")
        .action(ArgAction::SetTrue)
        .help("Print a manual for agents, in Markdown");
    // `subcommand_required` would reject `--skill` by itself. Without arguments, it's still the
    // help that shows.
    Command::new("alien-light")
        .about("Makes a PC's lighting follow what the PC is doing")
        .arg(skill)
        .args_conflicts_with_subcommands(true)
        .arg_required_else_help(true)
        .subcommands([devices, load, run, autostart, identify, check])
}

/// Reads what `--wait` was given, which is `None` for a wait with no end.
fn parse_wait(given: &str) -> Result<Option<Duration>, &'static str> {
    match given.parse::<u16>() {
        _ if given == FOREVER => Ok(None),
        Ok(seconds @ 0..=600) => Ok(Some(Duration::from_secs(seconds.into()))),
        _ => Err("use a whole number of seconds from 0 to 600, or `forever`"),
    }
}

/// Checks that printing worked. A reader that closes the pipe early, as `head` does, has seen
/// enough, so that isn't an error.
fn printed(result: io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(error).context("The output couldn't be written. Check where it's going.")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, time::Duration};

    use alien_light::Direction::{MinusX, MinusY, X, Y};

    use super::{MANUAL, cli};

    /// Clap adds `help` and `--help` itself, so they don't count here.
    #[test]
    fn the_manual_and_the_readme_match_the_command_line() {
        let program = cli();
        let mut known = BTreeSet::new();
        for command in program.get_subcommands().chain([&program]) {
            let name = command.get_name();
            known.insert(name.to_owned());
            let options = command.get_arguments().filter_map(|each| each.get_long());
            known.extend(options.map(|option| format!("{name} --{option}")));
            for inner in command.get_subcommands().filter(|_| name == "autostart") {
                known.insert(format!("{name} {}", inner.get_name()));
            }
        }
        for (text, is_manual) in [(MANUAL, true), (include_str!("../../../README.md"), false)] {
            let mut named = BTreeSet::new();
            for code in text.split(['`', '\n']).map(str::trim_end) {
                if code.starts_with("--") && code != "---" {
                    let is_known = known.iter().any(|each| each.ends_with(&format!(" {code}")));
                    assert!(is_known, "{code}");
                } else if code.starts_with("alien-light ") {
                    // A quoted name counts as one word.
                    let parts = code.split('\'').enumerate();
                    let parts = parts.map(|(at, part)| if at % 2 == 1 { "Name" } else { part });
                    let code: String = parts.collect();
                    let words = code.split_whitespace();
                    let matches = cli().try_get_matches_from(words.clone()).unwrap();
                    let name = matches.subcommand_name().unwrap_or("alien-light");
                    named.insert(name.to_owned());
                    named.extend(words.clone().nth(2).map(|inner| format!("{name} {inner}")));
                    let options = words.filter(|word| word.starts_with("--"));
                    named.extend(options.map(|option| format!("{name} {option}")));
                }
            }
            // The README names each subcommand, and leaves some options to the manual.
            let mut missing = known.difference(&named);
            assert_eq!(missing.find(|each| is_manual || !each.contains(' ')), None);
        }
    }

    #[test]
    fn the_port_is_openrgbs_unless_one_is_given() {
        for (extra, expected) in [(&[][..], 6742), (&["--port", "7000"], 7000)] {
            let arguments = [&["alien-light", "devices"], extra].concat();
            let matches = cli().try_get_matches_from(arguments).unwrap();
            let (_, devices) = matches.subcommand().unwrap();
            assert_eq!(devices.get_one::<u16>("port"), Some(&expected));
        }
    }

    #[test]
    fn the_wait_is_30_seconds_unless_one_is_given() {
        for (extra, seconds) in [
            (&[][..], Some(30)),
            (&["--wait", "0"], Some(0)),
            (&["--wait", "600"], Some(600)),
            (&["--wait", "forever"], None),
        ] {
            let arguments = [&["alien-light", "run", "--device", "Hub"], extra].concat();
            let matches = cli().try_get_matches_from(arguments).unwrap();
            let (_, run) = matches.subcommand().unwrap();
            assert_eq!(run.get_one("wait"), Some(&seconds.map(Duration::from_secs)));
        }
    }

    #[test]
    fn each_sweep_is_its_own_direction_after_a_space_or_an_equals_sign() {
        let directions = [("x", X), ("-x", MinusX), ("y", Y), ("-y", MinusY)];
        for (given, expected) in directions {
            for sweep in [format!("--sweep {given}"), format!("--sweep={given}")] {
                let line = format!("alien-light run --layout pc.toml {sweep}");
                let matches = cli().try_get_matches_from(line.split(' ')).unwrap();
                let (_, run) = matches.subcommand().unwrap();
                assert_eq!(run.get_one("sweep"), Some(&expected), "{sweep}");
            }
        }
    }
}
