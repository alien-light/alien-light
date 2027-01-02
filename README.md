# Alien Light

Alien Light controls a PC's lights. One engine works out the colour at each point of a 3D scene, and sends it to the lights through [OpenRGB](https://openrgb.org). For now, the colours come from the PC's load, which is how hard it's working, from blue when it's idle to red at full load. The next light source is the monitor's picture.

It's in early development, and there's no release yet, but you can [build it and run it](#run-it). [roadmap.yaml](roadmap.yaml) says what's done and what's planned. It's built with the help of [Awesome Humans](https://awesome-humans.net) and an [Australian Cattle Dog](https://heelr.dev).

## Run it

You need:

- [OpenRGB](https://openrgb.org) 1.0 or later, running on the same PC. On its SDK Server tab, choose Start Server.
- [Rust](https://rustup.rs) 1.101 or later, and Git, to build it.
- An NVIDIA GPU, only if you want the GPU's load to count.

Build and install it with one command, from any folder:

```sh
cargo install --locked --git https://github.com/alien-light/alien-light alien-light
```

Then run these in order. Only `alien-light run` without `--dry-run`, and `identify`, change a device:

```sh
alien-light devices
alien-light load
alien-light run --dry-run
alien-light run --device 'Example Fan Hub'
alien-light identify --device 'Example Fan Hub' --zone 'Channel 1' --leds 0-7
alien-light check pc-layout.toml
alien-light run --layout pc-layout.toml --dry-run
alien-light run --layout pc-layout.toml
alien-light run --layout pc-layout.toml --sweep x
alien-light run --layout pc-layout.toml --simulate-load rise
```

1. `alien-light devices` lists the devices OpenRGB has found.
2. `alien-light load` shows how hard the PC is working, and the colour that gives.
3. `alien-light run --dry-run` prints each colour it would send, until you press Ctrl+C.
4. `alien-light run` with `--device` controls a device. Write its name exactly as it's listed, and repeat `--device` for more.
5. `identify` lights only the LEDs you choose, so you can see where they are. They run from blue at the first to red at the last, and the rest of that device goes dark. Count the LEDs from 0 in the zone. If two devices share a name, add `--location` with a piece of the location that only one of them has.
6. `check` says what's wrong with a layout, or that it's fine. A layout is a file that says where your LEDs are. It can describe any space, though a PC is what Alien Light works with today. Copy [docs/example-layout.toml](docs/example-layout.toml) to start your own, because it explains each field.
7. `alien-light run` with `--layout` and `--dry-run` prints the colours as the load climbs from the lowest LEDs to the highest. Below each update, it lists the parts that changed, with the colours of their lowest and highest LEDs. With `--sweep`, they're the first and last LEDs along the path instead.
8. `alien-light run` with only `--layout` sends those colours to the devices in the layout, and changes no others. An LED on them that's in no part shows the whole load's colour. If the layout has a mistake, it says what `check` would, and changes nothing.
9. `--sweep` makes the load run along the lowest LEDs, climb, then run back along the highest ones. Without it, LEDs at one height all change together. Choose which way it runs along the lowest ones: `x` is to the right, `-x` to the left, `y` away from you, and `-y` towards you. Add `--dry-run` to see the colours first.
10. `alien-light run` with `--simulate-load` follows a simulated load instead of this PC's, so you can try the lights without making the PC work. It still changes the devices, unless you add `--dry-run`. Give it one of these:
    - A whole number from 0 to 100 holds that load.
    - `rise` climbs from 0 to 100 over 30 seconds, holds for 10, falls over 30, and holds for 10.
    - `jump` goes from 0 to 100 after a second, then changes over every 8 seconds.
    - `blips` is an idle PC with small bumps.

You can start OpenRGB and `alien-light run` in either order. With `--device` or `--layout`, it waits up to 30 seconds for OpenRGB to find the devices, and `--wait` changes that, from 0 to 600 seconds. To keep waiting with no end, give `--wait` the word `forever`.

On Linux, `--notify` also shows a desktop notification when it needs you: if OpenRGB or a device is still missing 60 seconds after the start, if OpenRGB has been lost for 30 seconds and then when it's back, and if an error ends `alien-light run`. It uses `notify-send`, which comes with libnotify. Everything is still printed in the terminal too. With a `--wait` of `forever` too, you can leave it alone:

```sh
alien-light run --layout pc-layout.toml --wait forever --notify
```

To have that start by itself at each login, see [Start at login](#start-at-login).

After the PC sleeps, `alien-light run` sets the devices up again at once. 10 seconds later, it asks OpenRGB to look for devices again, as Rescan Devices does in OpenRGB, because some lights work again only after that. They can show another effect for a few seconds, and then Alien Light controls them again.

Only one `alien-light run` or `identify` works at a time, so two can't send different colours to the same lights. A second one changes nothing, says that another copy is running, and ends. If you run OpenRGB on two ports, each port can have one. This covers only your own copies: one that another user runs, or that you run with `sudo` on Linux, isn't stopped.

Press Ctrl+C to stop. The program tries to turn each device it changed blue, the idle colour, and lists any it couldn't. Then it lists how many colour updates each device got. A device doesn't go back to the effect it had before.

It's been tried on Linux with real devices, but not on Windows. For an AI agent, `alien-light --skill` prints a manual.

Tab can complete the commands, the options, and your devices' names: [docs/tab-completion.md](docs/tab-completion.md) says how to set it up.

### Start at login

On Linux with systemd, `autostart` makes Alien Light control the lights after each login, with no terminal open:

```sh
alien-light autostart on --layout pc-layout.toml --sweep y
alien-light autostart status
alien-light autostart off
```

- **`autostart on`** starts `alien-light run` now, and each time you log in. Give it the options you'd give `run`, apart from `--dry-run`, `--wait`, and `--notify`: it always waits for OpenRGB with no end, and shows notifications. It checks the layout first, and a mistake changes nothing. To change the options, run it again with all the ones you want.
- **`alien-light autostart status`** says whether it's on and running, with which options, and shows its last messages.
- **`alien-light autostart off`** stops it, which turns the lights blue, and removes it.

It uses the program and the layout from where they are, so run `autostart on` again if you move either one. An edit to the layout counts from the next start. To stop the lights only until your next login, run `systemctl --user stop alien-light`.

It's a systemd user service, `alien-light.service`, in `~/.config/systemd/user`, or in `systemd/user` in the folder that `XDG_CONFIG_HOME` names, if that's set to a full path. systemd has to see the same value, or it won't find the service. It starts and stops with `graphical-session.target`, which most desktops start. If yours doesn't, it won't start at login, and `autostart on` says that it may not. Then run `alien-light autostart off`, and use the command below instead. It runs as you, so don't use `sudo`. If it crashes, it starts again 5 seconds later, and gives up after 3 crashes in a minute.

On Linux without systemd, or with a desktop that doesn't start that target, have your desktop start this command at login instead. Use your layout's full path, because the desktop can start it in another folder:

```sh
alien-light run --layout /home/you/pc-layout.toml --wait forever --notify
```

If the desktop can't find `alien-light`, use its full path too, which `command -v alien-light` prints.

Alien Light never starts OpenRGB or changes its settings, so set OpenRGB to start at login too. In OpenRGB 1.1, open Settings, then General Settings, and find Start at Login:

1. Turn on Enable Start at Login.
2. Turn on Start Minimized, so its window stays hidden in the tray.
3. In Custom Arguments, write "--server", without the quotes, which starts its server.

## Kudos

Thank you to the developers of [OpenRGB](https://openrgb.org), and everyone who has contributed to it.

## Work on it

[AGENTS.md](AGENTS.md) has the layout, the commands, and the rules for a change, for people as well as agents. [DESIGN.md](DESIGN.md) says how things look and read.

## Licence

[GPL-3.0-or-later](LICENSE).

<sub>*Alien is beautiful.*</sub>
