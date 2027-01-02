//! What `alien-light autostart` writes, and what it asks systemd to do. Stand-ins take the place of
//! `systemctl` and `journalctl`, and its folders are temporary, so nothing reaches the real systemd.

use std::{
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::ErrorKind,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt, fs::symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::{
    alien_light,
    check::{layout, point},
    ended,
    one_copy::folder,
    printed,
};

/// Notes its arguments, and keeps whether the service is enabled and its process ID in files. It
/// uses only what's built into the shell, because nothing else is on its `PATH`.
const SYSTEMCTL: &str = r#"#!/bin/sh
cd "$STATE" || exit 9
echo "$*" >> log
read -r id < id
read -r enabled < enabled
[ "$2" = "$FAILS" ] || [ -e gone ] && { printf 'No \033 bus\n' >&2; exit 1; }
if [ "$3 $4" = '--property=ActiveState graphical-session.target' ]; then
    echo "ActiveState=$DESKTOP"
    [ "$DESKTOP" ]
    exit
fi
case $2 in
    show) printf '%s\n' "MainPID=$id" "FragmentPath=$FRAGMENT" "UnitFileState=$enabled" ;;
    enable) echo enabled > enabled ;;
    disable) echo disabled > enabled ;;
    stop) echo 0 > id ;;
    restart)
        echo $((id + 1)) > id
        [ "$FAILS" = late ] && exit 1
        [ "$FAILS" = after ] && : > gone
        if [ "$FAILS" = soon ]; then (/bin/sleep 1; echo 0 > id) > /dev/null 2>&1 & fi ;;
esac
"#;
const JOURNALCTL: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" 'It \u{1b}said this.'\n";
const SHOW: &str = "--user show --property=FragmentPath,MainPID,UnitFileState alien-light.service";

/// A home folder of its own, with the stand-ins.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let home = folder(&format!("autostart-{name}"), 0o700);
        fs::remove_dir_all(&home).unwrap();
        let home = Self(folder(&format!("autostart-{name}"), 0o700));
        fs::create_dir(home.0.join("bin")).unwrap();
        for (name, script) in [("systemctl", SYSTEMCTL), ("journalctl", JOURNALCTL)] {
            let program = home.0.join("bin").join(name);
            fs::write(&program, script).unwrap();
            fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        }
        home.set("id", "0\n");
        home.set("enabled", "\n");
        home.set("log", "");
        home.set("pc.toml", &layout(&[point("a", "Fan", "Ring", "[0, 3]")]));
        home
    }

    fn set(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }

    fn get(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }

    fn service(&self) -> PathBuf {
        self.0.join("config/systemd/user/alien-light.service")
    }

    /// `alien-light autostart` with these arguments, where only the stand-ins can be found.
    fn autostart(&self, arguments: &[&str]) -> Command {
        self.with(alien_light(), arguments)
    }

    fn with(&self, mut command: Command, arguments: &[&str]) -> Command {
        command.arg("autostart").args(arguments);
        command.current_dir(&self.0).env("PATH", self.0.join("bin"));
        command.env("HOME", &self.0).env("STATE", &self.0);
        command.env("XDG_CONFIG_HOME", self.0.join("config"));
        command.env("XDG_RUNTIME_DIR", &self.0);
        command.env("DESKTOP", "active");
        command.env_remove("DBUS_SESSION_BUS_ADDRESS");
        command.env_remove("SUDO_UID");
        command
    }

    /// What it prints with these arguments, when it works.
    #[track_caller]
    fn says(&self, arguments: &[&str]) -> String {
        printed(ended(&mut self.autostart(arguments)))
    }

    /// Its error with these arguments, when it fails with this variable set.
    #[track_caller]
    fn fails(&self, arguments: &[&str], variable: (&str, &str)) -> String {
        failed(ended(self.autostart(arguments).envs([variable])))
    }

    /// What systemd was asked to do since the last look, apart from showing its state.
    fn asked(&self) -> Vec<String> {
        let log = self.get("log");
        self.set("log", "");
        let asked = log.lines().filter(|line| !line.starts_with("--user show "));
        let asked = asked.map(|line| line.strip_prefix("--user ").unwrap());
        let asked = asked.map(|line| line.replace("alien-light.service", "it"));
        asked.collect()
    }
}

const ON: [&str; 4] = [
    "reset-failed it",
    "daemon-reload",
    "enable it",
    "restart it",
];

/// Checks that it failed, and returns its error.
#[track_caller]
fn failed(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert_eq!(output.stdout, b"", "{errors}");
    errors
}

#[test]
fn on_status_and_off_work_together_and_leave_nothing_behind() {
    let home = Home::new("whole");
    let program = env!("CARGO_BIN_EXE_alien-light");
    let here = home.0.display();
    fs::rename(home.0.join("pc.toml"), home.0.join("a \"b\" 5% $HOME \\")).unwrap();
    let shown = format!(
        "Autostart is on, and its service is running.{{}}\nProgram: {program}\nOptions:\n  run\n  \
         --wait=forever\n  --notify\n  --layout={here}/a \"b\" 5% $HOME \\\n  --sweep=-x\n  \
         --port=6742\n"
    );
    let said = home.says(&["on", "--layout", "a \"b\" 5% $HOME \\", "--sweep", "-x"]);
    let end = "To turn it off, run `alien-light autostart off`.\n";
    let on = shown.replace("{}", " It starts each time you log in.");
    assert_eq!(said, on + end);
    assert_eq!(home.asked(), ON);
    let expected = format!(
        r#"# Written by `alien-light autostart on`. `alien-light autostart off` removes it.
# {program}
# run
# --wait=forever
# --notify
# --layout={here}/a "b" 5% $HOME \
# --sweep=-x
# --port=6742
[Unit]
Description=Alien Light, which controls the lights
PartOf=graphical-session.target
After=graphical-session.target
StartLimitIntervalSec=60
StartLimitBurst=3

[Service]
Type=exec
ExecStart=":{program}" "run" "--wait=forever" "--notify" "--layout={here}/a \"b\" 5%% $HOME \\" "--sweep=-x" "--port=6742"
Restart=on-failure
RestartSec=5
# `run` has already said what's wrong when it exits with one of these.
RestartPreventExitStatus=1 2

[Install]
WantedBy=graphical-session.target
"#
    );
    assert_eq!(fs::read_to_string(home.service()).unwrap(), expected);

    // Each command still knows a file that has the description it had before.
    let old = expected.replace("controls the lights", "makes the lights follow the load");
    fs::write(home.service(), &old).unwrap();
    let messages = "Last messages:\n--user --quiet --no-pager --no-hostname --lines=10 --unit \
                    alien-light.service\nIt \u{fffd}said this.\n";
    assert_eq!(home.says(&["status"]), shown.replace("{}", "") + messages);
    assert_eq!(home.asked(), [""; 0]);

    // A service that's running on this port holds its lock, and that's no reason to refuse.
    let mut run = Command::new("/bin/sh");
    run.args(["-c", "read x", "sh", "--port=7001"]);
    let run = run.stdin(Stdio::piped()).spawn().unwrap();
    home.set("id", &format!("{}\n", run.id()));
    let lock = File::create(home.0.join("alien-light-7001.lock")).unwrap();
    lock.try_lock().unwrap();
    let again = ["on", "--device=-a '%$\\", "--device=;", "--port", "07001"];
    home.says(&again);
    // This lets it read to the end, and so finish.
    run.wait_with_output().unwrap();
    assert_eq!(home.asked(), ON);
    let text = fs::read_to_string(home.service()).unwrap();
    let line = r#" "--notify" "--device=-a '%%$\\" "--device=;" "--port=7001""#;
    assert!(text.contains(&format!("{line}\n")), "{text}");
    assert!(!text.contains("--layout"), "{text}");

    // Now the file has this port, but the process that's running doesn't.
    let errors = home.fails(&again, ("FAILS", ""));
    assert!(errors.contains("running on port 7001"), "{errors}");
    assert_eq!(home.asked(), [""; 0]);

    fs::write(home.service(), &old).unwrap();
    let off = "Autostart is off. Alien Light has stopped, and won't start at login.\n";
    assert_eq!(home.says(&["off"]), off);
    let steps = ["stop it", "disable it", "daemon-reload", "reset-failed it"];
    assert_eq!(home.asked(), steps);
    // This works only for an empty folder.
    fs::remove_dir(home.service().parent().unwrap()).unwrap();

    assert_eq!(home.says(&["off"]), "Autostart is already off.\n");
    let off = "Autostart is off, and its service isn't running.\n";
    assert_eq!(home.says(&["status"]), off);
    assert_eq!(home.asked(), [""; 0]);
}

#[test]
fn a_mistake_changes_nothing() {
    let home = Home::new("mistakes");
    home.set("wrong.toml", "size = [0, 1, 1]");
    let lock = File::create(home.0.join("alien-light-7002.lock")).unwrap();
    lock.try_lock().unwrap();
    let other = "already running on port 7002, and autostart didn't start it. Nothing has changed.";
    for (arguments, expected) in [
        (["on", "--layout=wrong.toml"], "The file has a mistake:"),
        (["on", "--device=a\nb"], "a\u{fffd}b has a line break"),
        (["on", "--device=a"], other),
    ] {
        let mut command = home.autostart(&arguments);
        let errors = failed(ended(command.args(["--port", "7002"])));
        assert!(errors.contains(expected), "{errors}");
    }
    let bytes = OsStr::from_bytes(b"\xff.toml");
    fs::copy(home.0.join("pc.toml"), home.0.join(bytes)).unwrap();
    let errors = failed(ended(home.autostart(&["on", "--layout"]).arg(bytes)));
    assert!(errors.contains("isn't UTF-8 text"), "{errors}");
    for name in ["a\"b", "a'b", "a\\b"] {
        let program = linked(&home, name);
        let on = ["on", "--device", "a"];
        let errors = failed(ended(&mut home.with(Command::new(program), &on)));
        assert!(errors.contains("with a quote or a backslash"), "{errors}");
    }
    let errors = home.fails(&["off"], ("SUDO_UID", "1000"));
    assert!(errors.contains("without `sudo`"), "{errors}");
    for option in ["--dry-run", "--notify", "--wait=5"] {
        let output = ended(&mut home.autostart(&["on", "--layout=pc.toml", option]));
        assert_eq!(output.status.code(), Some(2), "{option}");
    }
    assert_eq!(ended(&mut home.autostart(&["on"])).status.code(), Some(2));
    assert_eq!(home.asked(), [""; 0]);
    assert!(!home.0.join("config").exists());
}

/// Puts the program in a folder with this name too. It's a link, because Linux can refuse to run a
/// copy that was just written.
fn linked(home: &Home, name: &str) -> PathBuf {
    let program = home.0.join(name).join("alien-light");
    fs::create_dir(program.parent().unwrap()).unwrap();
    fs::hard_link(env!("CARGO_BIN_EXE_alien-light"), &program).unwrap();
    program
}

#[test]
fn a_service_that_something_else_wrote_is_left_alone() {
    let home = Home::new("theirs");
    let service = home.service();
    fs::create_dir_all(service.parent().unwrap()).unwrap();
    home.set("other", "# Written by someone else\n");
    let check = |theirs: &Path| {
        for arguments in [&["on", "--device", "a"][..], &["off"]] {
            let mut command = home.autostart(arguments);
            let errors = failed(ended(command.env("FRAGMENT", theirs)));
            let expected = format!("didn't write {}, so nothing has changed", theirs.display());
            assert!(errors.contains(&expected), "{errors}");
        }
        assert_eq!(home.asked(), [""; 0]);
        assert_eq!(home.get("other"), "# Written by someone else\n");
    };
    check(&home.0.join("other"));
    assert!(!service.exists());
    fs::copy(home.0.join("other"), &service).unwrap();
    check(&service);
    assert_eq!(fs::read_to_string(&service).unwrap(), home.get("other"));
    fs::remove_file(&service).unwrap();
    symlink(home.0.join("other"), &service).unwrap();
    check(&service);
    assert!(service.is_symlink());
}

#[test]
fn a_step_that_fails_says_what_is_in_use_now() {
    let home = Home::new("fails");
    let on = ["on", "--device", "a"];
    let bare = "Autostart's file is there, but systemd hasn't turned it on, and its service isn't \
                running.";
    let errors = home.fails(&on, ("FAILS", "enable"));
    let expected = format!(
        "Error: `systemctl --user enable alien-light.service` failed: No \u{fffd} bus\nThe new \
         options are saved. {bare}\n"
    );
    assert_eq!(errors, expected);
    home.says(&on);
    let running = "Autostart is on, and its service is running.";
    for step in ["daemon-reload", "restart"] {
        let errors = home.fails(&on, ("FAILS", step));
        let expected = format!("saved. {running} It still uses the options it had before.\n");
        assert!(errors.ends_with(&expected), "{step}: {errors}");
    }
    let errors = home.fails(&on, ("FAILS", "late"));
    let expected = format!("saved. {running} It uses the new options.\n");
    assert!(errors.ends_with(&expected), "{errors}");
    // This one starts, and ends a second later.
    let errors = home.fails(&on, ("FAILS", "soon"));
    let hint = "`alien-light autostart status` shows its last messages.";
    let stopped = "Autostart is on, and its service isn't running.";
    assert_eq!(errors, format!("Error: {stopped} {hint}\n"));
    // systemd stops answering once it has started this one.
    let errors = home.fails(&on, ("FAILS", "after"));
    let expected = format!(
        "Error: `systemctl {SHOW}` failed: No \u{fffd} bus\nThe new options are saved. Run \
         `alien-light autostart status` to see whether autostart is on now.\n"
    );
    assert_eq!(errors, expected);
    fs::remove_file(home.0.join("gone")).unwrap();
    home.set("id", "0\n");
    let errors = home.fails(&["off"], ("FAILS", "disable"));
    assert!(errors.ends_with(&format!("\n{stopped}\n")), "{errors}");
    assert!(home.service().exists());
}

#[test]
fn on_says_if_the_desktop_may_not_start_it_at_login() {
    let home = Home::new("desktop");
    let running = "Autostart is on, and its service is running.";
    let may_not = "But it may not start at login, because this desktop doesn't tell systemd when \
                   it's ready. See https://github.com/alien-light/alien-light#start-at-login for \
                   what to do.";
    // The stand-in fails if this is empty.
    for (desktop, expected) in [
        ("inactive", may_not),
        ("activating", "It starts each time you log in."),
        ("", "It starts each time you log in."),
    ] {
        let mut on = home.autostart(&["on", "--device=a"]);
        let said = printed(ended(on.env("DESKTOP", desktop)));
        let expected = format!("{running} {expected}\nProgram: ");
        assert!(said.starts_with(&expected), "{said}");
    }
}

#[test]
fn two_at_once_never_share_an_unfinished_file() {
    let home = Home::new("together");
    let folder = home.service().parent().unwrap().to_owned();
    fs::create_dir_all(&folder).unwrap();
    let other = folder.join("alien-light.service.0.new");
    fs::write(&other, "not finished").unwrap();
    let all: Vec<_> = (7010..7030)
        .map(|port| {
            let mut on = home.autostart(&["on", "--device=a", &format!("--port={port}")]);
            // This ends each one soon after it has written the file.
            on.env("FAILS", "daemon-reload").stdout(Stdio::piped());
            on.stderr(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    for on in all {
        let errors = failed(on.wait_with_output().unwrap());
        assert!(errors.contains("The new options are saved."), "{errors}");
    }
    let text = fs::read_to_string(home.service()).unwrap();
    assert!(
        text.ends_with("WantedBy=graphical-session.target\n"),
        "{text}"
    );
    assert_eq!(fs::read_to_string(other).unwrap(), "not finished");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
}

#[test]
fn status_says_if_the_program_or_the_layout_is_gone() {
    let home = Home::new("gone");
    let program = linked(&home, "other");
    let mut on = home.with(Command::new(&program), &["on", "--layout=pc.toml"]);
    printed(ended(&mut on));
    let said = home.says(&["status"]);
    assert!(!said.contains("any more"), "{said}");
    fs::remove_file(home.0.join("pc.toml")).unwrap();
    let said = home.says(&["status"]);
    assert!(said.contains("The layout isn't there any more."), "{said}");
    assert!(!said.contains("The program isn't there"), "{said}");
    fs::remove_file(program).unwrap();
    let said = home.says(&["status"]);
    assert!(said.contains("The program isn't there any more."), "{said}");
}

#[test]
fn without_systemd_each_command_says_so() {
    let home = Home::new("none");
    let needs = "systemd to be running for your login, and it didn't answer. Nothing has changed.";
    for why in ["failed: No \u{fffd} bus", "`systemctl` isn't here."] {
        for arguments in [&["on", "--device", "a"][..], &["off"], &["status"]] {
            let errors = home.fails(arguments, ("FAILS", "show"));
            assert!(errors.contains(needs), "{errors}");
            assert!(errors.contains(why), "{errors}");
        }
        let _ = fs::remove_file(home.0.join("bin/systemctl"));
    }
    assert!(!home.0.join("config").exists());
}

/// This is the one real tool of systemd's here, and it only reads the file.
#[test]
fn systemd_accepts_the_file() {
    let home = Home::new("verify");
    let program = linked(&home, "a 50% $HOME b");
    let name = "--device=\"a\" 'b' 5% $HOME ${HOME} \\x ; \\";
    printed(ended(&mut home.with(Command::new(&program), &["on", name])));
    let mut verify = Command::new("systemd-analyze");
    verify.args(["--user", "verify"]).arg(home.service());
    verify.env_remove("DBUS_SESSION_BUS_ADDRESS");
    verify.env("HOME", &home.0).env("XDG_RUNTIME_DIR", &home.0);
    verify.env("XDG_CONFIG_HOME", home.0.join("empty"));
    // A system without systemd can't check this, and the whole file is checked above.
    let output = match verify.output() {
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        output => output.unwrap(),
    };
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{errors}");
    // It can complain about the PC's other services too.
    assert!(!errors.contains("alien-light.service"), "{errors}");
}
