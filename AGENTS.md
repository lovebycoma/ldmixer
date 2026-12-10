# AGENTS.md

Guidance for coding agents (and humans) working on **lD Mixer** (`ldmixer`), an unofficial Linux mixer for Audient iD USB interfaces. Read this before changing code. User-facing documentation is in `README.md`; the USB protocol is in `docs/PROTOCOL.md`.

## What the project is for

lD Mixer replaces Audient's iD Mixer on Linux and targets the iD family in general (profiles per model; unverified models are recognized, not driven). Tested only on the owner's iD24 (firmware 1.12) with Artix Linux, kernel 7.3.1 (CachyOS), PipeWire 1.6.11, WirePlumber 0.5.18, EasyEffects 8.3, niri (Wayland) with a quickshell tray. The project is largely AI-written ("~90% vibe coding") without a proper human review, and the README says so together with a use-at-your-own-risk notice; keep that notice. The README's tested-environment list names components without versions (they change too often); only the interface firmware version is listed.

## Project rules (from the owner; do not break)

1. **Never change the owner's real system.** Do not install packages, edit system or user configuration (PipeWire, WirePlumber, ALSA, udev, gtk), or restart services on their machine. When something like that is needed, explain it and let the owner run it (in Claude Code: `! sudo …`). Reading is fine.
2. **The program never changes system settings either.** No PipeWire or WirePlumber configuration, no default devices, no sample rate or quantum changes (they are display-only), no kernel modules, no groups. The only system file the package installs is the udev rule `70-ldmixer.rules`, which grants `uaccess` only to the product IDs in `PROFILES` (a unit test keeps them in sync; add a line when a model becomes driven). Virtual devices are child processes that disappear with the service.
3. **Ask before writing to the interface during experiments.** Take a snapshot first (`ldmixer snapshot <file>`); read-only probing is fine.
4. **Native packages, no Flatpak.** Arch (`packaging/arch/PKGBUILD`, built with `makepkg`), Fedora (`packaging/fedora/ldmixer.spec`), Nix (`flake.nix`), and `make install`. Every install path must be fully removable with **`ldmixer uninstall`**.
5. **One command, `ldmixer`.** `ldmixer gui` opens the window, `ldmixer uninstall` removes everything; no extra binaries.
6. **Rust.** egui (eframe, wgpu backend), rusb, ksni. No GTK or Qt: the window must look the same whatever the desktop theme is (the owner moved off GTK 4 + libadwaita because theme switches looked wrong).
7. **US English** for code comments and docs. There is no translated README; keep `README.md` short. Agents always reply to the owner in English and work in English (commit messages, tool descriptions, notes), even when the owner writes in another language.
8. **No hard wrapping in Markdown.** One paragraph or list item is one line; break lines only for a real new paragraph, list item, table row or code block. The owner edits these files by hand.
9. **Behave like Audient's iD Mixer**: Main, Cue A, Cue B, monitor section, routing, loopback.
10. Commit messages follow Conventional Commits (`type(scope): summary`, e.g. `feat(gui): …`, `fix(daemon): …`, `docs: …`, `chore(release): 0.6.3`; `!` marks a breaking change). Add the co-author trailer only when the session provides one. Commit or push only when asked or as part of an agreed task.

## Names and identifiers

| Thing | Value |
|-------|-------|
| Product name | lD Mixer (lD = Linux iD) |
| Command, package, crate | `ldmixer` |
| App ID (Wayland app_id, desktop file, icon, tray) | `com.lovebycoma.ldmixer` (`ldmixer::APP_ID`) |
| Repository | `github.com/lovebycoma/ldmixer` (private until published) |
| Config / state | `~/.config/ldmixer/`, `~/.local/state/ldmixer/` |
| Socket | `$XDG_RUNTIME_DIR/ldmixer.sock` (mode 0600) |
| Virtual device nodes | `ldmixer_<strip>` (e.g. `ldmixer_daw_3_4`), `ldmixer_loopback` |

## Architecture

```
            ┌──────────── ldmixer daemon (owns the USB device) ────────────┐
ldmixer gui │  engine thread ── USB (rusb, DFU interface 4)                 │
  (client) ◄┼─ Unix socket ──┤ mixer state (MixerState) ── config files    │
ldmixer CLI │                ├ vdev::Manager ── pw-loopback children        │
  (client) ◄┤                └ tray (ksni StatusNotifierItem)              │
            └───────────────────────────────────────────────────────────────┘
```

- **Daemon** (`src/daemon.rs`): single owner of the device. All inputs (engine events, client requests, tray actions, timer, signals) go through one channel to the main thread, so state needs no locks. Restores the mix on connect (first run: reads the device's mix instead of writing), autosaves one second after the last change, reconciles virtual devices. Remembers the last monitor volume (`<model>.monitor.json`, outside the mix and presets) and, when the "Restore Volume" setting is on, writes it back on connect (the iD24 powers up at -inf), retrying for 10 s and not recording the power-up value meanwhile. Stops itself when its socket file disappears (checked every 500 ms by device/inode): the daemon is started with `setsid` and survives logout, while elogind removes `$XDG_RUNTIME_DIR` (socket and lock) with the session, so a leftover daemon would keep the USB claim and lock out the next session's daemon (the cause of the occasional "in use by another program" on login, with a GUI that did nothing). On exit it removes the socket only if it is still its own.
- **Engine** (`src/engine.rs`): background thread with the USB handle. Diffs the desired state and writes only changed cells/routes; polls meters (~30 Hz), the monitor section (150 ms), system state (1 s; PipeWire quantum every 5 s). Goes quiet for 3 s when the stream rate changes (control traffic during a rate change can wedge the firmware). After a system sleep (boot clock ahead of the monotonic clock) it reopens the device and rewrites the whole mix, since the interface can be reset while the USB handle survives. When the claim fails with Busy, `device::usb_holders` lists this user's processes with the device node open (from `/proc`); an `ldmixer daemon` among them whose socket (from its `XDG_RUNTIME_DIR`) no longer answers is an orphan and gets SIGTERM, then SIGKILL after 5 s, and the engine retries after 0.5 s; a reachable daemon is left alone, and other holders are named in the error. A panic restarts the engine instead of leaving the daemon without one (that once left the device unmanaged after a suspend until the daemon was restarted).
- **IPC** (`src/ipc.rs`): newline-delimited JSON `Request`/`Notice`. `RemoteIo` implements `ControlIo` over the socket so CLI commands work while the daemon runs. `connect_or_spawn` starts the daemon on demand.
- **Device layer** (`src/device.rs`): `ControlIo` trait with typed helpers; `UsbDevice` (real) and `mock::MockDevice` (`--mock`).
- **Protocol tables** (`src/protocol.rs`): profiles (only the iD24 is driven), routing codes, level encoding, fader taper.
- **Mixer model** (`src/mixer.rs`): strips, links, per-mix sends, mix names and colors (`mix_colors`, `#rrggbb`, empty = default), hidden strips; computes the 96-cell matrix (mute/solo/pan/master are baked in, as the hardware has none of them). `STATE_VERSION` = 2; version 1 files are migrated (linked pairs get L100/R100).
- **Virtual devices** (`src/vdev.rs`): one `pw-loopback` per device; `Manager::reconcile` keeps the running set equal to the wanted set and retries failures.
- **Tray** (`src/tray.rs`), **CLI** (`src/cli.rs`), **entry point** (`src/main.rs`, embeds `data/uninstall.sh`).
- **GUI** (`src/gui/mod.rs`, `src/gui/widgets.rs`): egui, pure daemon client. A connection thread forwards notices and reconnects; the window edits a copy of `MixerState` and sends it (coalesced to ~60/s).

## Hardware and protocol facts that matter

Details and sources in `docs/PROTOCOL.md`. Verified on an iD24 (firmware 1.12):

- Control requests go to the spare **DFU interface** (interface 4), which no kernel driver binds, so audio keeps running. **Never detach a kernel driver or reset the device.**
- Mixer: 16 nodes (Mic 1-2, Digi 1-8, DAW 1-6) x 6 sends, `cell = node*6 + bus*2 + side`. Levels are int16 in 1/256 dB, `0x8000` = silence. Matrix and routing answer GET, so a first start can read them.
- Routing codes follow BiD's ear-verified table: Main `0x25/26`, Alt `0x27/28`, Cue A `0x1e/1f`, Cue B `0x20/21`, DAW n `n`, input n `0x10+n`. Outputs 10/11 are the **loopback**; it comes back as capture channels 11/12 and works (BiD reported it silent).
- **Meters**: GET_MEM offset 0, one uint16 per node, linear peak amplitude (65535 = full scale, 0 = silence), not 1/256 dB like the levels.
- **Feature unit 0x0c**: reads are junk (unwritten channels read -inf); writing channel 2 attenuates Main R. snd-usb-audio exposes channels 1-4 as "Monitor Mix Playback Volume", caches the junk -inf and writes it back on system resume, which muted Main R until a replug. The engine therefore writes 0 dB to channels 1-4 on every connect (a resume reconnects) and otherwise leaves the unit alone.
- The interface stores what it is sent (routing survives power cycles), so uninstalling lD Mixer does not revert the hardware.
- The "no sound" incident during development was the owner's front-panel knob, not software; check the knob first.

## PipeWire integration

- Virtual devices: the device-side stream sets `target.object`, `node.dont-move`, `node.dont-fallback`, `node.dont-reconnect`, `node.passive`, `stream.dont-remix` and `state.restore-props/target=false`. Without `node.dont-move`, EasyEffects moved the stream into its own sink and created a feedback cycle (silence). `tests/vdev_live.rs` checks the actual links.
- Children get `PR_SET_PDEATHSIG` and a reset signal mask (`ldmixer::reset_signal_mask`; the daemon blocks SIGTERM/SIGINT/SIGHUP).
- Inputs need the card profile "Multichannel Duplex" or "Pro Audio".

## GUI notes

- egui via eframe with the **wgpu** renderer (Vulkan, or GLES without Vulkan); it took about a third less CPU per frame than eframe's glow backend on the owner's NVIDIA card. egui redraws the whole window each frame, so frame count is the cost: meter readings schedule one frame each with `request_repaint_after(1 ms)` (a zero-delay `request_repaint()` makes egui draw two frames), the connection thread drops repeated identical meter readings, and an idle window draws nothing. Measured with mock meters moving: ~4.6% of one core at 30 fps; idle ~0.
- `NativeOptions::system_font_fallback` is off: egui's on-demand system font provider cost several percent of CPU per frame. `load_fonts` asks fontconfig once (`fc-match`, read-only) for sans-serif regular and bold (the `bold` font family) plus one CJK font for the user's locale (ko/ja/zh), ahead of egui's built-in fonts. The built-in fonts have no emoji or symbols, so icons (speaker, microphone, pencil, chevrons) are drawn by `widgets::paint_icon`; do not put symbol characters in labels.
- Theme: dark by default, light from the side column (`Settings::light_theme`, stored by the daemon). Nothing follows the desktop's GTK/Qt theme. All colors are in `widgets::Palette` (`DARK`, `LIGHT`); state colors (cut, dim, talk) are fixed; `setup_style` maps the palette onto stock egui widgets (combo boxes, dialogs) for both themes.
- No in-app header bar: the title bar is the window manager's (niri, with the owner's `prefer-no-csd`, draws none). The window title carries the device (`App::update_title`). The former main menu is laid out inline in the Monitor column between Outputs and System (Presets; lD Mixer: theme, load from device, reset, quit); About (version, links, credits, license) is a section below System, and Hidden Channels a collapsible section under the mixes. Section titles carry no descriptions, and buttons use the stock color (no red). In the wide layout the Mixes and Monitor columns scroll separately.
- Sizes are in em (`widgets::em`, 1 em = 14 points); egui points already include the output scale.
- Layout: strips (edge to edge, linked pair = exactly 2 x `strip_w()`) | Mixes accordion | Monitor column, split by hand from the remaining rect (`egui::Panel::right` does not shrink a top-down parent `Ui` in 0.38). Below 90 em Mixes stack above Monitor; below 55 em the side column becomes an overlay toggled by a floating "Mixes & Monitor" button. Strip order (modeled on Audient's iD Mixer): header (name, input type, top line in the open mix's color), Ø/device buttons, pans with L/R, MONO/STEREO badge (click links or unlinks the pair), S | M, level, meter + fader.
- Widgets (`src/gui/widgets.rs`) edit the value they are given and return whether the user changed it; device echoes never fire callbacks. Typed values: click any dB/pan readout (`value_edit`). Scroll over a fader or knob changes it and is taken from the surrounding scroll area.
- Single instance: `ldmixer gui` takes `$XDG_RUNTIME_DIR/ldmixer.gui.lock`; a second one sends `Request::Raise` through the daemon (`Notice::Raise` to windows) and exits. The tray's "Open" spawns `ldmixer gui`, so it raises an open window the same way.

## Testing

```sh
cargo test                                   # unit tests (model, protocol, parsing)
cargo test --test vdev_live -- --ignored     # live PipeWire test, needs an iD interface
cargo run -- gui --mock                      # UI against the simulated iD24
```

Isolated runs that do not disturb the owner's running instance:

- `LDMIXER_CONFIG_DIR=<dir>`: separate lD Mixer settings (theme included).
- A short `XDG_RUNTIME_DIR` (socket paths are limited to 108 bytes) plus an absolute `WAYLAND_DISPLAY=/run/user/<uid>/wayland-1`.
- `LDMIXER_SCREENSHOT=<png>` renders the window to a file at the real output scale and quits (`LDMIXER_SCREENSHOT_BUS=main|cuea|cueb`, `LDMIXER_SCREENSHOT_DELAY_MS=<ms>`); it also skips the single-instance lock so it does not hand off to a running window. Each run opens a real window on the owner's screen; keep the number of runs small.
- `LDMIXER_MOCK_SILENT=1`: mock meters stay silent (for CPU comparisons).
- CPU: sample `utime+stime` from `/proc/<pid>/stat` over a few seconds.

## Packaging and releases

- Version lives in `Cargo.toml`, `packaging/arch/PKGBUILD` (`pkgver=`) and `packaging/fedora/ldmixer.spec`. `makepkg` rewrites the PKGBUILD's `pkgver` line; do not commit that change (`git checkout` it).
- The PKGBUILD builds from the local clone's committed state (`LDMIXER_SOURCE` overrides). `LDMIXER_WORKTREE=1 makepkg -Csi` builds the working tree instead (`-C`: an earlier build's working copy in `src/` can fail to update) (uncommitted and untracked, non-ignored files) via a snapshot commit made with a temporary index and kept at `refs/ldmixer/worktree`; branch, index and stash are untouched.
- `make install` writes a manifest used by `ldmixer uninstall` for manual installs. The uninstaller detects pacman, rpm, Nix or the manifest.

## History of decisions

1. Flatpak was planned first, then dropped for native packages (the owner's call) with a one-command uninstall.
2. Python was considered, then Rust was chosen (the owner's preference).
3. Control over the DFU interface (BiD's approach) instead of a kernel module (Monix) or a patched snd-usb-audio (audient-id24-dkms).
4. Single `ldmixer` binary; background service + tray so the mix and virtual devices outlive the window; GUI and CLI are clients.
5. Renamed from `ld-mixer` to `ldmixer` before any public release; App ID `com.lovebycoma.ldmixer`.
6. GTK 4 + libadwaita was replaced by egui (the owner's call): following the desktop's GTK theme looked wrong on theme switches. Dark is the default; the title bar follows the window manager.

## Open items

- Other iD models (iD4/14/22/44/48): profiles are known from BiD/Monix but unverified; they are recognized and not driven.
- F1-F3 buttons and the alt-speaker trim are not reachable without a capture of the official app.
- Meter blocks at GET_MEM offsets 1-3 (outputs, buses) are unexplored.
- Possible: an `ldmixer autostart on|off` command (one user-level autostart file, removed by the uninstaller).
