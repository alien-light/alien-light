//! `alien-light autostart`, which makes `alien-light run` start at each login, as a systemd user
//! service.
//!
//! This module owns the service's file, every call to systemd, and the platform difference in that,
//! which is that Windows isn't supported yet. It changes only a service that it wrote.

use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{self, Path, PathBuf},
    process::{self, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::ArgMatches;

use crate::{
    check, lights_options, lock,
    untrusted::{clean, clean_lines},
};

const SERVICE: &str = "alien-light.service";
/// What desktops start in systemd once they're ready. The service starts and stops with it.
const DESKTOP: &str = "graphical-session.target";
/// The first line of each file that this writes. A file without it is someone else's.
const MARKER: &str =
    "# Written by `alien-light autostart on`. `alien-light autostart off` removes it.\n";
/// How long a command gets. Stopping the service includes turning the lights blue.
const LIMIT: Duration = Duration::from_secs(30);
/// The most bytes to read of the service's file, or of what a command prints.
const MOST: u64 = 64 * 1024;
/// How long the service gets to fail before this looks at whether it's running.
const SETTLED: Duration = Duration::from_secs(3);

/// Turns it on with the options given, and starts it. If it's already on, this replaces its options.
pub(crate) fn on(arguments: &ArgMatches) -> Result<String> {
    let service = Service::find()?;
    if let Some(layout) = arguments.get_one::<PathBuf>("layout") {
        check::alone(layout)?;
    }
    let port = *arguments
        .get_one("port")
        .context("--port should have a default")?;
    let text = unit(&command(&env::current_exe()?, arguments, port)?)?;
    // The service holds the lock itself if it's running on this port. Its file can't say so, because
    // that can have newer options than the process. Otherwise, this lets go of the lock at once.
    let process = Path::new("/proc").join(service.id.to_string());
    let running = fs::read_to_string(process.join("cmdline")).unwrap_or_default();
    let is_ours = running.contains(&format!("\0--port={port}\0"));
    if !is_ours && lock::take(port).is_err() {
        bail!(
            "Another copy of Alien Light is already running on port {port}, and autostart didn't \
             start it. Nothing has changed. Press Ctrl+C where it's running, then run this again."
        );
    }
    replace(&service.path, &text).with_context(|| {
        format!(
            "{} couldn't be written, so nothing has changed",
            service.path.display()
        )
    })?;
    // Each start counts towards the limit on restarts, even one that a person asks for. It's an
    // error if there's nothing to reset.
    let _ = systemctl(&["reset-failed", SERVICE]);
    let started = systemctl(&["daemon-reload"])
        .and_then(|_| systemctl(&["enable", SERVICE]))
        .and_then(|_| systemctl(&["restart", SERVICE]));
    if let Err(error) = started {
        let state = state_now(service.id);
        bail!("{error}\nThe new options are saved. {state}");
    }
    // This doesn't say that it works before it has had time to fail.
    thread::sleep(SETTLED);
    let service = match Service::find() {
        Ok(service) => service,
        // What's around the cause says that nothing has changed, which isn't true by now.
        Err(error) => bail!(
            "{}\nThe new options are saved. Run `alien-light autostart status` to see whether \
             autostart is on now.",
            error.root_cause()
        ),
    };
    let state = service.state();
    if !service.is_on || service.id == 0 {
        bail!("{state} `alien-light autostart status` shows its last messages.");
    }
    // Some desktops never start this target, and so never start the service.
    let desktop = systemctl(&["show", "--property=ActiveState", DESKTOP]);
    let login = if desktop.is_ok_and(|state| state.trim() == "ActiveState=inactive") {
        "But it may not start at login, because this desktop doesn't tell systemd when it's ready. \
         See https://github.com/alien-light/alien-light#start-at-login for what to do."
    } else {
        "It starts each time you log in."
    };
    let description = describe(&text);
    Ok(format!(
        "{state} {login}\n{description}To turn it off, run `alien-light \
         autostart off`.\n"
    ))
}

/// Stops the service, and removes it.
pub(crate) fn off() -> Result<String> {
    let service = Service::find()?;
    if service.file.is_none() && service.id == 0 {
        return Ok("Autostart is already off.\n".to_owned());
    }
    let stopped = systemctl(&["stop", SERVICE]).and_then(|_| {
        if service.file.is_some() {
            systemctl(&["disable", SERVICE])?;
            fs::remove_file(&service.path).context("The service's file couldn't be removed")?;
        }
        systemctl(&["daemon-reload"])
    });
    if let Err(error) = stopped {
        bail!("{error:#}\n{}", state_now(service.id));
    }
    // systemd remembers a service that failed. It's an error if this one didn't.
    let _ = systemctl(&["reset-failed", SERVICE]);
    Ok("Autostart is off. Alien Light has stopped, and won't start at login.\n".to_owned())
}

/// Says whether it's on and running, with which options, and its last messages.
pub(crate) fn status() -> Result<String> {
    let service = Service::find()?;
    let state = service.state();
    let Some(file) = service.file else {
        return Ok(state + "\n");
    };
    let arguments = "--user --quiet --no-pager --no-hostname --lines=10 --unit";
    let arguments: Vec<_> = arguments.split(' ').chain([SERVICE]).collect();
    let messages = ask("journalctl", &arguments, LIMIT).unwrap_or_else(|error| error.to_string());
    Ok(state + "\n" + &describe(&file) + "Last messages:\n" + &messages + "\n")
}

/// What's known about the service.
struct Service {
    path: PathBuf,
    /// What its file says, if there is one.
    file: Option<String>,
    /// Whether it starts at login.
    is_on: bool,
    /// Its process ID, or 0 if it isn't running.
    id: u32,
}

impl Service {
    /// It's an error if this can't work here, or if the service isn't one that this wrote.
    fn find() -> Result<Self> {
        if cfg!(windows) {
            bail!("`alien-light autostart` doesn't work on Windows yet, so nothing has changed.");
        }
        if env::var_os("SUDO_UID").is_some() {
            bail!("Run this without `sudo`, because the lights follow your own login.");
        }
        let names = "--property=FragmentPath,MainPID,UnitFileState";
        let known = systemctl(&["show", names, SERVICE]).context(
            "`alien-light autostart` needs systemd to be running for your login, and it didn't \
             answer. Nothing has changed.",
        )?;
        let config = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.filter(|folder| folder.is_absolute());
        let config = config.or_else(|| Some(env::home_dir()?.join(".config")));
        let config = config.context("HOME isn't set, so there's nowhere for the service's file")?;
        let path = config.join("systemd").join("user").join(SERVICE);
        let file = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            // A link, or anything else that isn't a file, is never read.
            Ok(found) if !found.is_file() => Some(String::new()),
            _ => {
                let text = File::open(&path).and_then(|file| io::read_to_string(file.take(MOST)));
                Some(text.context("The service's file can't be read, so nothing has changed")?)
            }
        };
        // systemd leaves out what it doesn't know.
        let value = |name| known.lines().find_map(|line| line.strip_prefix(name));
        // It also looks in other folders, such as one that a package installs to.
        let used = Path::new(value("FragmentPath=").unwrap_or_default());
        let expected = path.canonicalize().ok();
        let is_other = used.canonicalize().is_ok_and(|used| Some(used) != expected);
        let is_ours = file.iter().all(|file| file.starts_with(MARKER));
        if !is_ours || is_other {
            let theirs = if is_ours { used } else { &path };
            bail!(
                "Alien Light didn't write {}, so nothing has changed. Move it away if you want \
                 autostart to use that name.",
                theirs.display()
            );
        }
        let id = value("MainPID=").and_then(|id| id.parse().ok());
        Ok(Self {
            is_on: file.is_some() && value("UnitFileState=") == Some("enabled"),
            id: id.unwrap_or(0),
            path,
            file,
        })
    }

    fn state(&self) -> String {
        let login = match self.file {
            _ if self.is_on => "Autostart is on",
            Some(_) => "Autostart's file is there, but systemd hasn't turned it on",
            None => "Autostart is off",
        };
        let running = if self.id > 0 { "is" } else { "isn't" };
        format!("{login}, and its service {running} running.")
    }
}

/// Says what state things are in after something failed. Before that, the service's process was
/// `old`, or 0.
fn state_now(old: u32) -> String {
    let Ok(service) = Service::find() else {
        return "It can't be read whether autostart is on now.".to_owned();
    };
    let used = match service.id {
        0 => "",
        id if id == old => " It still uses the options it had before.",
        _ => " It uses the new options.",
    };
    service.state() + used
}

/// Writes a whole new file, and then puts it in place of the old one, so there's never half of one.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    // Each copy of the program writes its own file, so two at once can't mix theirs up. systemd
    // ignores one with this ending, so one left from a crash does no harm. It stays until a copy
    // with the same process ID replaces it, or someone removes it.
    let new = path.with_extension(format!("service.{}.new", process::id()));
    let _ = fs::remove_file(&new);
    let mut file = File::create_new(&new)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// The command that the service runs, with full paths, because it starts in another folder.
fn command(program: &Path, arguments: &ArgMatches, port: u16) -> Result<Vec<String>> {
    // Linux names a program that's been deleted or replaced, but it isn't there.
    if !program.is_file() {
        bail!("This program's file has moved or been replaced. Run this again, with the new one.");
    }
    let text = |path: &Path| {
        path.to_str().map(str::to_owned).context(
            "A path or a name isn't UTF-8 text, so systemd can't use it. Nothing has changed. \
             Rename it, and run this again.",
        )
    };
    let program = text(program)?;
    if program.contains(['"', '\'', '\\']) {
        bail!(
            "systemd can't start a program with a quote or a backslash in its path, which is {}. \
             Nothing has changed. Move the program, and run this again.",
            clean(&program)
        );
    }
    let mut words = vec![program];
    words.extend(["run", "--wait=forever", "--notify"].map(str::to_owned));
    for option in lights_options() {
        let name = option.get_id().as_str();
        for value in arguments.get_raw(name).unwrap_or_default() {
            let value = match name {
                "layout" => path::absolute(value)?,
                // `on` looks for the port in this form, so `06742` is saved as `6742`.
                "port" => port.to_string().into(),
                _ => value.into(),
            };
            // Joined by `=`, a value that starts with `-` can't be taken for an option.
            words.push(format!("--{name}={}", text(&value)?));
        }
    }
    Ok(words)
}

/// The service's file, for this command. Its first comments are the command, for `status` to read.
fn unit(words: &[String]) -> Result<String> {
    // systemd allows no control characters in a command, and a line break would start a new setting.
    if let Some(word) = words.iter().find(|word| word.contains(char::is_control)) {
        bail!(
            "{} has a line break or another control character in it, so systemd can't use it. \
             Nothing has changed.",
            clean(word)
        );
    }
    // Inside double quotes, only these mean something else. The `:` keeps `$` as it is. No word has
    // a line break, so one can stand for the end of each until they're escaped.
    let command = words.join("\n").replace('\\', r"\\").replace('"', "\\\"");
    let command = command.replace('%', "%%").replace('\n', "\" \"");
    let notes = words.join("\n# ");
    Ok(format!(
        "{MARKER}\
         # {notes}\n\
         [Unit]\n\
         Description=Alien Light, which controls the lights\n\
         PartOf={DESKTOP}\n\
         After={DESKTOP}\n\
         StartLimitIntervalSec=60\n\
         StartLimitBurst=3\n\
         \n\
         [Service]\n\
         Type=exec\n\
         ExecStart=\":{command}\"\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         # `run` has already said what's wrong when it exits with one of these.\n\
         RestartPreventExitStatus=1 2\n\
         \n\
         [Install]\n\
         WantedBy={DESKTOP}\n"
    ))
}

/// Lists the program and the options that [`unit`] noted in a file, and says if the program or the
/// layout is gone.
fn describe(file: &str) -> String {
    let words = file.lines().skip(1);
    let mut words = words.map_while(|line| line.strip_prefix("# "));
    let program = words.next().unwrap_or_default();
    let mut text = format!("Program: {}\nOptions:\n", clean(program));
    let mut is_layout_gone = false;
    for option in words {
        text += &format!("  {}\n", clean(option));
        let layout = option.strip_prefix("--layout=").map(Path::new);
        is_layout_gone |= layout.is_some_and(|layout| !layout.is_file());
    }
    if !Path::new(program).is_file() {
        text += "The program isn't there any more. Run `alien-light autostart on` again from where \
                 it is now.\n";
    }
    if is_layout_gone {
        text += "The layout isn't there any more. Put it back, or run `alien-light autostart on` \
                 with another one.\n";
    }
    text
}

fn systemctl(arguments: &[&str]) -> Result<String> {
    ask("systemctl", &[&["--user"], arguments].concat(), LIMIT)
}

/// Runs a command, and returns what it printed, which is safe to print again. It's an error if it
/// fails, or is still going after `limit`, and then it's ended.
fn ask(name: &str, arguments: &[&str], limit: Duration) -> Result<String> {
    let mut command = Command::new(name);
    let (output, input) = io::pipe()?;
    command.args(arguments).stdin(Stdio::null());
    command.stdout(input.try_clone()?).stderr(input);
    let spawned = command.spawn();
    // This lets go of this program's own ends of the pipe, so reading it can end.
    drop(command);
    let mut child = match spawned {
        Err(error) if error.kind() == io::ErrorKind::NotFound => bail!("`{name}` isn't here."),
        spawned => spawned.with_context(|| format!("`{name}` couldn't start"))?,
    };
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = output.take(MOST).read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let Ok(bytes) = receiver.recv_timeout(limit) else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("`{name}` took longer than {} seconds.", limit.as_secs());
    };
    let text = clean_lines(&String::from_utf8_lossy(&bytes));
    if !child.wait()?.success() {
        bail!("`{name} {}` failed: {text}", arguments.join(" "));
    }
    Ok(text)
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    use super::ask;

    #[test]
    fn a_command_that_hangs_is_ended() {
        let started = Instant::now();
        let error = ask("sleep", &["20"], Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.to_string(), "`sleep` took longer than 1 seconds.");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(10), "{took:?}");
    }
}
