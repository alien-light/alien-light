# Alien Light

Alien Light makes a PC's lighting follow what the PC is doing. One engine works out the colour at each point of a 3D scene, and sends it to the lights through [OpenRGB](https://openrgb.org). The first light source is how hard the PC is working, from blue when it's idle to red at full load. The next is the monitor's picture.

It's in early development, and there's no release yet, but you can [build it and run it](#run-it). [roadmap.yaml](roadmap.yaml) says what's done and what's planned. It's built with the help of [Awesome Humans](https://awesome-humans.net) and an [Australian Cattle Dog](https://heelr.dev).

## Run it

You need:

- [OpenRGB](https://openrgb.org) 1.0 or later, running on the same PC. On its SDK Server tab, choose Start Server.
- [Rust](https://rustup.rs) and Git, to build it.
- An NVIDIA GPU, only if you want the GPU's load to count.

Build and install it from source:

```sh
git clone https://github.com/alien-light/alien-light.git
cd alien-light
cargo install --locked --path crates/alien-light
```

Then run these in order. Only the last one changes a device:

```sh
alien-light devices
alien-light load
alien-light run --dry-run
alien-light run --device 'Example Fan Hub'
```

1. `alien-light devices` lists the devices OpenRGB has found.
2. `alien-light load` shows how hard the PC is working, and the colour that gives.
3. `alien-light run --dry-run` prints each colour it would send, until you press Ctrl+C.
4. `alien-light run` with `--device` makes a device follow the load. Write its name exactly as it's listed, and repeat `--device` for more.

Press Ctrl+C to stop. The program tries to turn each device it changed blue, the idle colour, and prints a message naming any it couldn't. A device doesn't go back to the effect it had before.

It's been tried on Linux with real devices, but not on Windows. For an AI agent, `alien-light --skill` prints a manual.

### Complete with Tab

Tab can complete the commands, the options, and the names of your devices. Set it up once for your shell, after you've installed `alien-light`:

- **fish:** put this line in `~/.config/fish/completions/alien-light.fish`:

  ```fish
  ALIEN_LIGHT_COMPLETE=fish alien-light | source
  ```

- **bash:** add this line to `~/.bashrc`:

  ```bash
  eval "$(ALIEN_LIGHT_COMPLETE=bash alien-light)"
  ```

- **zsh:** add this line to `~/.zshrc`, after `compinit`:

  ```zsh
  source <(ALIEN_LIGHT_COMPLETE=zsh alien-light)
  ```

- **PowerShell:** add this line to the file that `$PROFILE` names:

  ```powershell
  $env:ALIEN_LIGHT_COMPLETE = "powershell"; alien-light | Out-String | Invoke-Expression; Remove-Item Env:ALIEN_LIGHT_COMPLETE
  ```

Then open a new terminal. If you have [just](https://just.systems), `just install-completions` does this for fish and bash, and prints the line for the others.

Device names come from OpenRGB, so it has to be running. If you use another port, type `--port` before `--device`. In bash and PowerShell, Tab offers only names made of plain letters, digits, `-`, `_`, and `.`, because those shells wouldn't quote the rest. So a name with a space isn't offered there.

## Kudos

Thank you to the developers of [OpenRGB](https://openrgb.org), and everyone who has contributed to it.

## Work on it

[AGENTS.md](AGENTS.md) has the layout, the commands, and the rules for a change, for people as well as agents. [DESIGN.md](DESIGN.md) says how things look and read.

## Licence

[GPL-3.0-or-later](LICENSE).

<sub>*Alien is beautiful.*</sub>
