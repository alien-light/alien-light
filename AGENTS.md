# Agent instructions

Alien Light controls a PC's lights. One engine works out the colour at each point of a 3D scene, and hardware load is its first light source. The engine sends those colours to the lights through [OpenRGB](https://openrgb.org).

This file holds the facts every change needs. It doesn't say how to plan or carry out work, because the project is still comparing ways to do that.

## Layout

- **[roadmap.yaml](roadmap.yaml):** what's done, planned, and dropped. Only the maintainer decides an item's `when`.
- **[REVIEW.md](REVIEW.md):** what a review flags.
- **[DESIGN.md](DESIGN.md):** how things look and read.
- **`crates/alien-light/`:** the engine as a library, which turns hardware load into one colour, fades between colours, works out where a part's LEDs are, and gives each LED a colour from the load and its height, or its place along a sweep. It only does sums, with no I/O. Beside it is the program, `alien-light`. `alien-light devices` lists the devices OpenRGB has found, `alien-light load` shows the load and its colour, `alien-light run --device <name>` controls the devices you name, and `alien-light run --layout <file>` makes the load climb the devices in a layout, from the lowest LEDs to the highest. Adding `--sweep <direction>` makes the load run along the lowest LEDs, climb, and run back along the highest. Adding `--simulate-load <what>` makes it follow a simulated load instead of the PC's, for trying things out and for tests. With `--dry-run`, it sends nothing, and prints the updates that would be sent, or the colours of each part in a layout. `alien-light autostart` turns `run` on or off for each login, with the same options, or says how it's going. `alien-light identify` lights only the LEDs you choose on one device, so a person can see where they are. `alien-light check <file>` says what's wrong with a layout, which is a file of where the LEDs are, and only reads from OpenRGB. `alien-light --skill` prints a manual for agents, which is `SKILL.md` in this folder. A test checks it and the README against the command line, so change them together. `src/layout.rs` reads a layout, which is untrusted. `src/run.rs` follows the load for both kinds of `run`, and is the only place that keeps devices going through a restart of OpenRGB, a changed list, or sleep. `src/lock.rs` lets only one copy at a time change the lights through each port of OpenRGB, and owns every platform difference in that. `src/sleep.rs` tells how long the PC has slept, and owns every platform difference in that. `src/notices.rs` decides what `run --notify` shows on the desktop, and when, in the times it's given. `src/notify.rs` shows it with `notify-send`, and owns every platform difference in that. `src/autostart.rs` makes `run` start at login as a systemd user service, and owns the service's file, every call to systemd, and every platform difference in that. `src/target.rs` finds a device and its LEDs, for `identify`, `check`, and `run --layout`. `src/meter.rs` reads the load, and owns every platform difference in doing so. `src/readings.rs` chooses the loads that `run` follows, which are the meter's or simulated. `src/complete.rs` answers a shell when someone presses Tab, and decides which device names are safe to offer it.
- **`crates/alien-light-openrgb/`:** the client that lists the devices OpenRGB has found, and sets their colours. It sends seven messages, and two change a device themselves: one chooses its per-LED mode, and one sets its colours, which can differ for each LED. A third asks OpenRGB to detect its devices again, which can reset them. It keeps changes to one device at least 200 ms apart. It depends on nothing else here, apart from the fake server for its tests.
- **`crates/alien-light-openrgb-fake/`:** a fake OpenRGB server for tests. It fails a test that sends a message it doesn't allow.
- **`docs/`:** guides for people who use the program. [docs/tab-completion.md](docs/tab-completion.md) says how to set up Tab. [docs/example-layout.toml](docs/example-layout.toml) explains each field of a layout, and a test reads it.
- **`assets/logo/`:** (planned) the logo. Edit the source files there, and never the ones under `export/`.

The website is in [alien-light/website](https://github.com/alien-light/website).

When you add or move a top-level folder, update this list in the same pull request.

Name a YAML file `.yaml`, never `.yml`, unless a tool accepts only `.yml`.

## Commands

Run every check through the `justfile`'s recipes, never Cargo directly, so it runs the same way on every machine and in CI.

- **`just verify`:** every check a change must pass, which are formatting, `cargo audit`, `cargo deny`, Clippy, and the tests.
- **`just format`:** formats the code.
- **`just install-tools`:** installs the tools the checks need, apart from `just` itself.
- **`just install-completions`:** sets up Tab for `alien-light` in fish and bash, and prints the line to add for zsh and PowerShell.

## Rust

Before you write or change Rust, load the `follow-rust-opinions` skill. Without that skill, read [the Awesome Humans of Rust conventions](https://awesome-humans.net/rust/llms-simon-mckenna.txt), and each opinion it links that covers your change. Follow both the cited opinions and the house opinions of the `simon-mckenna` profile, which this repository uses. Where this repository's rules differ, they win. So far, two do:

- **Automation is in the `justfile`,** not in an `xtask` crate.
- **The code is a workspace from the start,** though it's small, because the crates that read untrusted input need stricter lints than the rest.

Alien Light runs on Linux and Windows. Don't call a shell from Rust code, don't build a path by joining strings, and keep each platform difference in the one module that owns it.

**Write for any space** in code, file formats, and messages about positions, because the lights can be in a room or a car too. Say layout, part, and the axes x, y, and z, not words for a PC case. PC words are fine in an example, and in what reads the PC, such as its load.

## Tests

Follow [the Rust testing opinion](https://awesome-humans.net/rust/opinions/testing/). This repository adds:

- **Test what reaches a device against the fake server,** from `alien-light-openrgb-fake`. Give the client `server.port()`, or the program `--port`. Check what arrived with `server.changes()`, not only what the program printed.
- **Use the made-up clock in `run.rs` for anything there that takes time.** Its `play` helper runs a load in made-up seconds, with events such as a restart of OpenRGB. The client still keeps changes to one device 200 ms apart in real time, so each one makes a test slower.
- **Never depend on this PC's load.** Give the engine a load, or the program `--simulate-load`. A test that reads the real load has to pass whatever it is.
- **Never let a test, or a try by hand, reach the real systemd.** `tests/it/autostart.rs` has stand-ins for `systemctl` and `journalctl`. Give `alien-light autostart` a temporary `HOME`, `XDG_CONFIG_HOME`, and `XDG_RUNTIME_DIR`, only stand-ins on its `PATH`, and no `DBUS_SESSION_BUS_ADDRESS`. A network of its own doesn't cut off systemd.
- **Use a closed port only to test what's said about one,** because Windows takes about 2 seconds to report it. `with_no_devices` checks a layout by itself without one.
- **Wait for the program with a helper from `tests/it/main.rs`,** which gives up and says why. Use `wait_until` for what it does, `wait_until_says` or `first_lines` for what it prints, and `ended` for its end. A bare loop or read hangs until nextest stops it.
- **Name a test as a sentence that says what holds,** such as `a_repeat_never_goes_to_an_old_id`.
- **Show the value in an `assert!`,** as in `assert!(gap >= GAP, "{gap:?}")`, so a failure in CI says what was wrong.

### Seeing tests fail

A test that has never failed proves nothing. Both rules come from [the .NET testing opinion](https://awesome-humans.net/dotnet/opinions/testing/#seeing-tests-fail).

- **See each test fail on its assertion before you trust it.** Break the code it tests, once for each assertion, and check that it fails at that assertion's line. Then put the code back, and see it pass. Writing the test first isn't enough, because one that fails only since a function doesn't exist yet can pass whatever that function does. This is for a new or changed check, not a reworded message.
- **Review a passing suite as the devil's advocate.** Write the simplest wrong code that still passes every test, then add a case that catches it. Look for a value that no test varies. The tests of `run --layout` once lit only the first zone of a device, so code that ignored where a zone starts would have lit the wrong LEDs, and every test still passed. Check the value in the middle of a round trip too, because two mistakes can cancel out.

Broken code could reach real lights, so break it safely:

- **Break a copy, never your worktree.** Copy only what Git tracks to a temporary folder, so nothing broken is committed or left in `target/`.
- **Go into the copy before you build or test.** From your worktree, the same command tests the good code, so every wrong version looks as if it got past the tests.
- **Keep the copy's build output apart from your worktree's,** by setting `CARGO_TARGET_DIR` to a folder in the copy. If it's already set to a shared folder, a broken `alien-light` would replace the good one there.
- **Build and run it only where the real OpenRGB can't be reached.** On Linux, give it a network of its own. If you can't, don't run it.

On Linux, start in your worktree:

```sh
copy="$(mktemp -d)"
git ls-files -z | xargs -0 cp --parents --no-dereference --target-directory="$copy"
cd "$copy"
# Break the code here, and then:
CARGO_TARGET_DIR="$copy/target" unshare -rn sh -c 'ip link set lo up && just test'
```

## Hardware

A wrong command can damage a device for good.

- **Never send anything to real lights.** Test against a fake OpenRGB server, and always pass its port, because `run` and `identify` use OpenRGB's real port by default. The maintainer runs the tests on real hardware.
- **Treat what OpenRGB and every device report as untrusted input.** Each crate that reads it turns on the stricter lints in the conventions' security opinion.
- **A driver talks only to the exact models it names.** It never probes for a device, and never writes to a device's saved memory or firmware.
- **Only `run` may ask OpenRGB for a rescan, once after each sleep of the PC.** That's the one exception to never probing, because OpenRGB does the probing, and it resets some chips only when it detects devices. Nothing else asks for one, and `run` never repeats one that was sent, whatever the answer.

## Privacy

- **Collect no personal data,** and send nothing over the internet unless the user has turned it on.
- **Log each internet request in full,** so the user can see what was sent.

## Licence

The code is GPL-3.0-or-later.

- **Add only dependencies whose licence fits GPL-3.0.** MIT, BSD, Apache-2.0, and GPL-2.0-or-later do, and GPL-2.0-only doesn't. `just deny` checks this, so extend the list in `deny.toml` only for a licence that fits, and say why there.
- **When you port code, keep its copyright notice and name its source** in the file.
- **Write a vendor's name as plain text only.** Never use its logo or brand colours.

## Pull requests

- **Branch:** name it after its commit's Conventional Commits type, then a slash and a short kebab-case slug, such as `feat/fade-colours`. A worktree that `heelr run start --worktree` makes keeps the run's name, which can't hold a slash. Settle the name before you open the pull request, because renaming the branch of an open one closes it.
- **Before you open one:** run `just verify`, and read your change against [REVIEW.md](REVIEW.md).
- **Title:** follow [Conventional Commits](https://www.conventionalcommits.org), in lowercase, such as `feat(engine): fade between colours`.
- **Description:** use two sections, `## What changed` and `## Why`. End the first with the checks you ran and what came of them. Keep it under about 200 words, without tables, checkboxes, or inline links, because it becomes the commit message. End with a `Closes: #<number>` or `Refs: #<number>` line for each related issue. When the work belongs to a roadmap item, add a line that names it, such as `Roadmap: load-glow`.
- **Roadmap:** change an item's `when` in the pull request that does the work, not in one of its own. The first one for an item moves it to `now`, and the one that finishes it moves it to `done`. Ask the maintainer before you make either change.
- **Attribution:** leave agent attribution out of commits, titles, and descriptions. End each comment an agent posts with a line that names the harness and model.
- **Reviews:** Greptile reviews each pull request once, when it opens. After later commits, comment `@greptileai review` for another. For a second opinion, comment `@coderabbitai review`, or mention `@claude`. None of them reviews Renovate's pull requests unasked, so don't ask.
- **Findings:** reviews are advisory. Fix each finding, or reply with the reason you didn't.
- **Merging:** the maintainer merges.

Write everything in Australian English, in short, plain sentences.
