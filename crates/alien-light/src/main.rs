//! The `alien-light` program, which shows what Alien Light can see from a terminal.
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

mod devices;
mod untrusted;

use std::io::{self, Write};

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, Command, value_parser};

/// The port OpenRGB's server uses unless someone changes it.
const OPENRGB_PORT: &str = "6742";

fn main() -> Result<()> {
    let output = match cli().get_matches().subcommand() {
        Some(("devices", arguments)) => {
            let port = arguments
                .get_one("port")
                .context("--port should have a default")?;
            devices::list(*port, arguments.get_flag("json"))?
        }
        _ => bail!("this command isn't built yet"),
    };
    print(&output)
}

fn cli() -> Command {
    let port = Arg::new("port")
        .long("port")
        .value_name("PORT")
        .value_parser(value_parser!(u16).range(1..))
        .default_value(OPENRGB_PORT)
        .help("The port of OpenRGB's server on this computer");
    let json = Arg::new("json")
        .long("json")
        .action(ArgAction::SetTrue)
        .help("Print JSON, for a script or an agent");
    let devices = Command::new("devices")
        .about("List the lights OpenRGB has found, without changing them")
        .args([port, json]);
    Command::new("alien-light")
        .about("Makes a PC's lighting follow what the PC is doing")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(devices)
}

/// Prints `output`. A reader that closes the pipe early, as `head` does, has seen enough, so
/// that isn't an error.
fn print(output: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(error).context("The output couldn't be written. Check where it's going.")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::cli;

    #[test]
    fn the_port_is_openrgbs_unless_one_is_given() {
        cli().debug_assert();
        for (extra, expected) in [(&[][..], 6742), (&["--port", "7000"], 7000)] {
            let arguments = [&["alien-light", "devices"], extra].concat();
            let matches = cli().try_get_matches_from(arguments).unwrap();
            let (_, devices) = matches.subcommand().unwrap();
            assert_eq!(devices.get_one::<u16>("port"), Some(&expected));
        }
    }
}
