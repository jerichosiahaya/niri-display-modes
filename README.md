<p align="center">
  <img src="assets/niri-display-modes-header.svg" alt="Niri Display Modes — one shortcut, every screen arrangement" width="100%">
</p>

<h1 align="center">Niri Display Modes</h1>

<p align="center">
  <strong>One shortcut. Every screen arrangement.</strong><br>
  Persistent display routing for Niri and Noctalia.
</p>

<p align="center">
  <a href="https://github.com/jerichosiahaya/niri-display-modes/blob/master/LICENSE"><img src="https://img.shields.io/github/license/jerichosiahaya/niri-display-modes?style=flat-square" alt="MIT license"></a>
</p>

A Noctalia v5 plugin and Rust controller for a laptop running Niri. Choose **Laptop**, **Mirror**, **Extend**, or **External**. The last successful choice and display identity are saved and restored after login or reconnect.

> **Mirror is intentionally honest:** it uses `wl-mirror` to capture the laptop output into a fullscreen window. It is not native hardware cloning, and may add latency or black bars.

## The four modes

| Mode | What it does | Accent |
| --- | --- | --- |
| **Laptop** | Keep the built-in display on and turn the selected external display off. | Cyan |
| **Extend** | Keep both displays active and restore their saved positions. | Mint |
| **Mirror** | Show a fullscreen capture of the laptop on the external display. | Amber |
| **External** | Turn the laptop display off and use the selected external display. | Cyan |

## Use

- **Super+P**: open the quick menu. With multiple external displays, pick one first.
- **Super+Alt+P**: open the Noctalia panel. Select a display and then a mode.
- **Super+Ctrl+P**: turn the laptop display back on. This also works if the controller has stopped; it does not erase the saved preference.

To add the panel to Control Center, open **Noctalia Settings → Control Center → Shortcuts** and add **Display Modes**. No existing shortcuts are replaced automatically.

When the saved external display is unplugged, the controller enables the laptop screen. It reapplies the saved mode when the same display returns. A monitor with a serial number can be recognized on a different port; otherwise the connector, make and model must match. Ambiguous serials are not selected automatically.

The controller retains the last observed positions of the laptop and selected external display. Use Niri or a display configuration tool to adjust their positions while both are active; selecting a mode then captures those positions. Preferences are in `~/.config/niri-display-modes/config.json`, separate from the Niri configuration. Niri output IPC changes are temporary; a Niri output-configuration reload may override them until the mode is selected again or the display reconnects.

## Duplicate limitations

Niri does not provide native cloning. Duplicate captures the laptop output with `wl-mirror` and puts its window fullscreen on the external output. It can add latency or black bars, and shell overlays may appear above it. The second screen remains a separate Niri output; this is not an interactive hardware clone. Sensitive windows blocked from screencasts may not appear in the capture. A notification and the active control-center tile indicate that screen sharing is active.

The controller only changes the laptop display and the chosen external display; other external displays are left alone. The monitor identity and last successful selection are local files; no network access is needed.

## Local installation

Requirements: Niri, Noctalia v5 (plugin API 43), `wl-mirror`, `notify-send`, and a Rust toolchain for building. Python 3 is needed only for the integration tests.

From this checkout, build and install the Rust executable, then enable the service and plugin:

```sh
cargo install --locked --path . --root "$HOME/.local"
mkdir -p ~/.config/systemd/user ~/.local/share/noctalia/plugins
ln -s "$PWD/niri-display-modes.service" ~/.config/systemd/user/
ln -s "$PWD/niri-display-modes" ~/.local/share/noctalia/plugins/
systemctl --user daemon-reload
systemctl --user enable --now niri-display-modes.service
noctalia msg plugins enable jericho/niri-display-modes
```

If the Python version is already installed, stop its service before replacing the symlinks and update the keybindings. These commands do not migrate an existing installation automatically.

Add these shortcuts inside Niri's `binds`, replacing `USER` with your login:

```kdl
Mod+P repeat=false { spawn "/home/USER/.local/bin/niri-display-modes" "menu"; }
Mod+Alt+P repeat=false { spawn "noctalia" "msg" "panel-toggle" "jericho/niri-display-modes:panel"; }
Mod+Ctrl+P repeat=false { spawn "/home/USER/.local/bin/niri-display-modes" "recover"; }
```

## Releases

Stable releases are published on the [GitHub Releases page](https://github.com/jerichosiahaya/niri-display-modes/releases). Each release includes the Rust binary, systemd unit, Noctalia plugin, source archive, and a SHA-256 checksum.

The project is licensed under the [MIT License](LICENSE). See [CHANGELOG.md](CHANGELOG.md) for release notes.

## Troubleshooting

```sh
systemctl --user status niri-display-modes.service
journalctl --user -u niri-display-modes.service -b
~/.local/bin/niri-display-modes status
noctalia plugins lint niri-display-modes
cargo test --locked
cargo build --release --locked
python3 -m unittest discover -s tests -v
```

If a screen is missing, use **Super+Ctrl+P** or run `~/.local/bin/niri-display-modes recover`. If the saved preference is no longer wanted, stop the service before removing `~/.config/niri-display-modes/config.json`, then start it again. To uninstall, disable the plugin and user service, remove their symlinks and the three Niri keybindings; remove the preference file only if desired.

Automated tests simulate Niri and `wl-mirror`; they do not replace a live test with the intended monitor and GPU. See [benchmarks/README.md](benchmarks/README.md) for the Python-versus-Rust comparison and reproduction steps.
