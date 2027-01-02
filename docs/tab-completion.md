# Complete with Tab

Tab can complete `alien-light` commands, their options, and the names of your devices. Set it up once for your shell, after you've [installed the program](../README.md#run-it):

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

- **PowerShell:** add this line to the file that `$PROFILE` names. Pressing Tab runs any command inside the line you've typed, such as `"$(calc)"`, so check a line you pasted before you press Tab.

  ```powershell
  $env:ALIEN_LIGHT_COMPLETE = "powershell"; alien-light | Out-String | Invoke-Expression; Remove-Item Env:ALIEN_LIGHT_COMPLETE
  ```

Then open a new terminal. If you have [just](https://just.systems) and a clone of [the repository](https://github.com/alien-light/alien-light), `just install-completions` in the clone does this for fish and bash, and prints the line for the others.

Device names come from OpenRGB, so it has to be running. If you use another port, type `--port` before `--device`. In bash and PowerShell, Tab offers only names made of plain letters, digits, `-`, `_`, and `.`, because those shells wouldn't quote the rest. So a name with a space isn't offered there.
