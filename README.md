<div align="center">
  <img src="crates/app/assets/icon-256.png" alt="Soundlane icon" width="84" height="84" />
  <h1>Soundlane</h1>
  <p><strong>Put your keyboard's volume knob in charge of groups of apps — not the whole system.</strong></p>

  <p>
    <a href="https://github.com/Ad1FPS/soundlane/releases/latest">
      <img src="https://img.shields.io/github/v/release/Ad1FPS/soundlane?style=flat-square&color=3b82f6" alt="Latest release" />
    </a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20(x64)-0ea5e9?style=flat-square" alt="Windows 10 / 11 x64" />
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="MIT License" />
    </a>
    <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Slint-f97316?style=flat-square" alt="Built with Rust and Slint" />
  </p>

  <p>
    <a href="https://github.com/Ad1FPS/soundlane/releases/latest"><strong>Download latest release</strong></a>
    &nbsp;&middot;&nbsp;
    <a href="#features">Features</a>
    &nbsp;&middot;&nbsp;
    <a href="#install">Install</a>
    &nbsp;&middot;&nbsp;
    <a href="#usage">Usage</a>
    &nbsp;&middot;&nbsp;
    <a href="#build-from-source">Build from source</a>
  </p>
</div>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/ui-final-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/ui-final-light.png" />
    <img src="docs/screenshots/ui-final-dark.png" alt="Soundlane main window" width="900" />
  </picture>
</p>

---

**Soundlane** is a lightweight, native Windows volume mixer written in Rust. Instead of your keyboard's volume knob or media keys changing Windows master volume, Soundlane routes them to **groups of apps** — one group for your games, one for music, one for voice chat — so turning the knob adjusts only what you want, without alt-tabbing into the Windows Volume Mixer.

> **Early release (0.1.x):** daily-driven on Windows 11, bug reports and feedback are very welcome.

## Features

- **Per-group volume control** — Group applications together and control them as one through the Windows Audio Session API (WASAPI), including newly launched sessions.
- **Output devices included** — Mix active playback devices alongside apps inside any group.
- **Keyboard knob & media keys** — Intercepts Volume Up, Volume Down, and Mute (or custom bindings) so they drive the selected group instead of system master volume.
- **Optional group select keys** — Assign a hotkey or modifier combination (such as `Ctrl+F13`) to any group to switch what the knob controls, with an optional automatic revert back to your default group.
- **Smart volume & app balance** — Non-linear step curve (finer steps at low volume, larger steps near 100%) plus an optional **Keep app balance** mode to preserve each app's relative loudness inside a group.
- **Perceptual volume curve** — Uses a cubic taper for per-app sessions so 50% sounds like half as loud, rather than matching Windows' linear mixer scale.
- **Live tray icon** — Shows the controlled group's current volume number and mute state right in the notification area, with a menu to switch groups, mute, open the window, or quit.
- **Volume overlay & soft mute chime** — A subtle floating pill appears briefly on knob changes, paired with an optional two-note mute/unmute chime with adjustable volume.
- **Dark, light, and system themes** — GPU-rendered UI (FemtoVG) with automatic software fallback (`SLINT_BACKEND=winit-software`), plus launch-at-startup, start-in-tray, and close-to-tray options.
- **Signed, self-hosted-free updates** — Checks GitHub Releases for updates and verifies downloaded installers with minisign before installing. Zero telemetry, zero accounts.

## Screenshots

| Dark theme | Light theme |
| :---: | :---: |
| ![Soundlane dark theme](docs/screenshots/ui-final-dark.png) | ![Soundlane light theme](docs/screenshots/ui-final-light.png) |

<p align="center">
  <img src="docs/screenshots/ui-overlay-dark.png" alt="Soundlane floating volume overlay" width="540" />
  <br />
  <sub>Floating on-screen volume pill shown briefly when adjusting volume with the knob.</sub>
</p>

## Requirements

- **Windows 10 or Windows 11 (64-bit).**
- A keyboard or volume knob that emits standard media volume keys (most do; some keyboards require their vendor utility to be configured for standard media keys).
- No runtime dependencies, no background service, and no account required — everything is statically linked into a single native executable.

## Install

### MSI installer (recommended)

1. Download `Soundlane_<version>_x64.msi` from the [**latest GitHub release**](https://github.com/Ad1FPS/soundlane/releases/latest).
2. Run the installer and approve the UAC prompt. It installs per-machine to `C:\Program Files\Soundlane\` and creates a Start Menu shortcut.
3. Launch **Soundlane** from the Start Menu.

> [!NOTE]
> Release installers are **not code-signed** yet, so Windows SmartScreen may show *"Windows protected your PC"*. Click **More info** → **Run anyway**. Built-in updates are still cryptographically verified using an embedded minisign public key.

### Portable build

1. Download `Soundlane_<version>_x64_portable.zip` from the latest release.
2. Extract it anywhere you like and run `soundlane.exe`.

The portable build stores its config and logs in `%APPDATA%\Soundlane\` just like the installed copy. Accepting an in-app update installs the per-machine MSI, so portable users are best off updating by grabbing the newer zip.

### Uninstall

Uninstall via **Settings → Apps → Installed apps → Soundlane → Uninstall**. The uninstaller removes the program files, Start Menu shortcut, and the `Soundlane` autostart registry entry. Your configuration in `%APPDATA%\Soundlane\` is kept so upgrades and reinstalls preserve your setup — delete that folder manually if you want a clean slate.

## Usage

1. **Create groups** — Soundlane starts with a `Main` group. Click **+ Add group** to add more (for example `Games`, `Music`, `Voice`) and rename them inline.
2. **Add apps** — Select a group and click **Add app**. The picker lists apps currently playing audio; you can also browse for an `.exe` or type an executable name directly.
3. **Add devices (optional)** — Click **Add device** to include an active Windows playback device in the group.
4. **Control with your knob** — Volume Up, Volume Down, and Mute now control the selected group. Switch groups from the main window, the tray menu, or a group's optional **Select key**.
5. **Tray & overlay** — The tray icon displays the controlled group's current level and mute state, and the floating pill confirms changes without stealing focus from fullscreen games.

### Optional select keys

Each group can have its own **Select key**. Click the field at the bottom of the centre panel and press the key or combination you want (for example `Ctrl+F13`). Pressing it switches knob control to that group; if **Revert selection after** is set, control automatically returns to your default group once the timer expires. Use a modifier (`Ctrl`, `Alt`, `Shift`, or `Win`) if the bare key is already used by other apps.

## Settings

Hover over any setting in the app to see a tooltip explaining what it does.

| Setting | What it does |
| --- | --- |
| **Volume step** | Percentage change per knob tick when **Smart volume** is off, from 1% to 20% (default 5%). |
| **Smart volume** | Non-linear step curve (~11% relative step per tick): smaller, finer adjustments at low volume and larger steps near 100%. |
| **Keep app balance** | Preserves each app's relative loudness inside the group when changing the group level. |
| **Default group** | The group controlled on launch and after the revert timer expires. |
| **Revert selection after** | Seconds before an explicitly selected group falls back to the default group. |
| **Volume overlay** | Shows the floating on-screen volume pill when the knob changes a group's level. |
| **Mute chime** | Plays a soft two-note chime when muting or unmuting a group. |
| **Chime volume** | Volume of the mute/unmute chime (`0%` silences it, default `55%`). |
| **Launch on startup** | Starts Soundlane automatically when you sign in to Windows. |
| **Start in tray on startup** | Keeps autostart launches tucked in the tray; manual launches always open the window. |
| **Close to tray** | Closing the window minimizes Soundlane to the notification area instead of exiting. |
| **Theme** | `Dark`, `Light`, or `Auto` (follows Windows dark/light mode). |
| **Check automatically** | Checks GitHub Releases for updates at most once per day on startup. |

> Per-app volume uses a perceptual (cubic) curve: 50% in Soundlane maps to roughly 13% on the raw linear Windows Volume Mixer scale, which matches perceived loudness much more naturally.

## Updates & Privacy

- **Zero telemetry:** Soundlane makes no analytics calls, needs no account, and never captures or transmits audio. Everything runs locally via WASAPI, and config/logs stay in `%APPDATA%\Soundlane\`.
- **Signed updates:** The only network request Soundlane ever makes is checking `releases/latest/download/latest.json` on this repository (once a day when enabled, or when you click **Check for updates**). Nothing downloads without your approval. When you click **Install and restart**, Soundlane downloads the MSI, verifies its minisign signature against the embedded public key, runs the installer in passive mode, and exits cleanly. A bad signature or failed download leaves your installed version untouched.

## Build from source

### Prerequisites

- Rust stable with the MSVC toolchain (`x86_64-pc-windows-msvc`).
- Visual Studio Build Tools with the C++ workload and a Windows SDK (used for embedding the icon and version resource).
- *Optional, for MSI builds:* WiX 3.14 (usually at `%LOCALAPPDATA%\tauri\WixTools314`, or set `WIX_TOOLS` to the directory containing `candle.exe` and `light.exe`).

### Commands

```powershell
# Build the release binary -> target\release\soundlane.exe
cargo build --release

# Run the test suite and linters
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Build the MSI installer and portable zip -> dist\
tools\build-msi.ps1
tools\build-portable.ps1
```

If PowerShell blocks unsigned local scripts, run with `powershell -ExecutionPolicy Bypass -File tools\build-msi.ps1`.

<details>
<summary><strong>Maintainer release &amp; signing notes</strong></summary>

Releases are built and signed locally with a minisign key. The private key is never committed to this repository; the matching public key is embedded in `crates/updater/src/keys.rs`.

```powershell
# Optional overrides:
$env:TAURI_CLI = 'tauri.cmd'
$env:RSM_SIGNING_KEY = (Join-Path $env:USERPROFILE '.tauri\rsm.key')

tools\make-release.ps1 -Version 0.1.3 -Repo Ad1FPS/soundlane
```

`make-release.ps1` builds the MSI and portable zip, signs the MSI with `tauri signer sign`, and generates `dist\latest.json` using the matching section from `CHANGELOG.md`. Upload `Soundlane_<version>_x64.msi`, `Soundlane_<version>_x64.msi.sig`, `latest.json`, and `Soundlane_<version>_x64_portable.zip` to the `v<version>` GitHub Release.

</details>

## Troubleshooting

- **Find the log:** Logs are written to `%APPDATA%\Soundlane\logs\app.log` (rotated at 512 KiB). Run `soundlane.exe --log-path` to print the exact path, or `--diagnose` to print hook and integrity diagnostics.
- **Blank window or GPU issues / lower RAM:** Soundlane uses GPU rendering (FemtoVG) by default. If your driver, VM, or remote desktop cannot provide OpenGL — or if you prefer the smallest possible RAM footprint (~28 MB vs ~90 MB with the OpenGL driver loaded) — set the environment variable `SLINT_BACKEND=winit-software`.
- **An app isn't listed in the picker:** The picker shows apps currently holding a Windows audio session. Start audio playback in the app and reopen the picker, or use **Browse for .exe...** / type the executable name directly.
- **The knob does nothing:** Confirm your keyboard emits standard media keys (check vendor keyboard utilities) and that no other tool is intercepting Volume Up/Down. You can also test custom bindings in the **Keys** section.
- **Reset configuration:** Quit Soundlane and delete `%APPDATA%\Soundlane\` to remove all groups, settings, cached icons, and logs.

## License

MIT — see [LICENSE](LICENSE). Copyright &copy; 2026 [Ad1FPS](https://github.com/Ad1FPS).
