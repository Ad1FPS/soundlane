# Soundlane

A lightweight Windows volume mixer that puts your keyboard's volume knob in charge of **groups of apps** instead of the system master volume. Build one group for your games, one for music, one for voice chat, then turn the knob to adjust only what you are listening to.

Made by [Ad1FPS](https://github.com/Ad1FPS).

**Status:** Early release (0.1.x): feedback and bug reports welcome.

![Soundlane, dark theme](docs/screenshots/ui-final-dark.png)

## Features

- **Per-group volume** — control several applications as one group, with per-app volume applied through the Windows audio session API.
- **Output devices too** — add active playback devices to a group and adjust them alongside applications.
- **Keyboard knob and media keys** — Volume Up, Volume Down, and Mute drive the selected group by default.
- **Optional group select keys** — give each group its own key or modifier combination (for example `Ctrl+F13`) to switch which group the knob controls.
- **Smart volume** — a non-linear volume curve with bigger steps at high volume and smaller steps at low volume, like the original mixer.
- **Keep app balance** — optionally preserves each app's relative loudness inside the group when you change the group level.
- **Perceptual per-app volume** — a cubic curve so the percentage shown matches perceived loudness rather than the raw Windows mixer value.
- **Live tray icon** — the notification-area icon shows the controlled group's current volume number and mute state; its menu can switch groups, mute, open the window, or quit.
- **Volume overlay** — a small on-screen pill appears briefly after a knob change.
- **Mute chime** — a soft two-note chime plays on mute/unmute, with adjustable volume.
- **Dark, light, and system themes** — plus start-in-tray, close-to-tray, and launch-at-startup options.
- **GPU-rendered UI** — FemtoVG rendering with automatic software fallback via `SLINT_BACKEND=winit-software`.
- **Configurable behaviour** — volume step, smart volume, app balance, default group, selection revert time, overlay, chime, and automatic update checks.
- **Signed update manifests** — release installers are verified with minisign before they are installed.

## Screenshots

| Dark | Light |
| --- | --- |
| ![Dark theme](docs/screenshots/ui-final-dark.png) | ![Light theme](docs/screenshots/ui-final-light.png) |

## Requirements

- Windows 10 or Windows 11, 64-bit.
- A keyboard that sends the standard media volume keys (most do). Some keyboards require their vendor software to be running or configured for media keys.
- No account, service, or extra runtime is needed. Slint is linked statically into the executable.

## Install

### MSI (recommended)

1. Download `Soundlane_<version>_x64.msi` from the [latest GitHub release](https://github.com/Ad1FPS/soundlane/releases/latest).
2. Run it and approve the UAC prompt. The installer is per-machine and puts the app in `C:\Program Files\Soundlane\`, with a Start Menu shortcut.
3. Start **Soundlane** from the Start Menu.

The installers are **not code-signed**, so Windows SmartScreen may show "Windows protected your PC". Choose **More info**, then **Run anyway**. Code signing may be added later.

### Portable

1. Download `Soundlane_<version>_x64_portable.zip` from the release.
2. Extract it anywhere you like.
3. Run `soundlane.exe`.

The portable build keeps its configuration in `%APPDATA%\Soundlane\` just like the installed build. Update checks in a portable copy still point at GitHub Releases; accepting an update installs the per-machine MSI, so the portable copy is best updated by downloading a newer zip.

### Uninstall

Use **Settings → Apps → Installed apps → Soundlane → Uninstall**, or **Programs and Features**. The uninstaller removes the program files, Start Menu shortcut, and the app's `Soundlane` autostart entry. Your configuration under `%APPDATA%\Soundlane\` is left in place; delete that folder manually if you want a clean slate.

## Usage

1. **Create groups.** The default group is `Main`. Use **+ Add group** to add more, then rename them as you like.
2. **Add apps.** Select a group and choose **Add app**. The picker lists apps that are currently playing audio; you can also browse for an `.exe` or type an executable name. Start playback in an app first if it does not appear.
3. **Add devices (optional).** Use **Add device** to include an active output device in the group.
4. **Pick the controlled group.** Click a group in the list, use the tray menu, or press the group's optional select key. Without an explicit selection, the knob controls the default group.
5. **Use the knob or media keys.** Volume Up/Down and Mute change the controlled group. The on-screen overlay and tray tooltip show the new level.
6. **Tray icon.** The icon reflects the current group level and mute state. Its menu lets you switch groups, mute/unmute, open the window, or quit.

### Optional select keys

Each group can have a **select key**. Click the select-key field, press the combination you want, and the group becomes the controlled group whenever that combination is pressed. The knob then adjusts that group. Add `Ctrl`, `Alt`, `Shift`, or `Win` to a key if the bare key is used by other applications. If you set a revert time, control returns to the default group after that many seconds.

## Settings

Hover a setting to see its description as a tooltip.

| Setting | What it does |
| --- | --- |
| **Volume step** | How much one knob step changes the level when Smart volume is off, from 1% to 20% (default 5%). |
| **Smart volume** | Non-linear volume curve: bigger steps at high volume, smaller at low volume, like the original mixer. |
| **Keep app balance** | Keep each app's relative volume inside the group when you change the group level. |
| **Default group** | The group the knob controls after the revert time or at start. |
| **Revert selection after** | Seconds until an explicitly selected group falls back to the default group. |
| **Volume overlay** | Show a small volume popup when you change the volume. |
| **Mute chime** | Play a short sound when you mute or unmute. |
| **Chime volume** | How loud the mute/unmute sound is. 0 turns it off. |
| **Launch on startup** | Start Soundlane when you sign in to Windows. |
| **Start in tray on startup** | Start Soundlane minimized to the tray. A manual launch always shows the window. |
| **Close to tray** | Closing the window keeps Soundlane running in the tray. |
| **Theme** | Dark, Light, or Auto (follow the Windows theme). |
| **Check automatically** | Check for updates when Soundlane starts. |

Per-app volume uses a perceptual (cubic) curve like most mixers: the percentage shown in Soundlane is not the raw number the Windows volume mixer shows (50 % here is about 13 there).

## Updates

Soundlane checks the project's [GitHub Releases](https://github.com/Ad1FPS/soundlane/releases) for a Tauri-style `latest.json`, at most once a day when **Check automatically** is enabled. You can also press **Check for updates** at any time.

When a newer version is available, the app asks before doing anything. If you choose **Install and restart**, it downloads the MSI, verifies its minisign signature against the public key built into the app, launches the per-machine installer in passive mode, and exits so the old executable is not locked. The installer closes any remaining running instance before replacing files. A failed download, a bad signature, or a failed install leaves the current version untouched and is reported in the update bar and the log.

The MSI and portable zip are published on GitHub Releases. The manifest's `windows-x86_64-msi` entry carries the signature and the MSI URL.

## Privacy

The only network request the app makes is the update check and, after you approve an update, the download of the installer from GitHub Releases. There is no telemetry, no analytics, no account, and no audio capture sent anywhere. Audio processing happens locally through the Windows audio session API. Configuration and logs stay on your machine under `%APPDATA%\Soundlane\`.

## Build from source

### Prerequisites

- Rust stable with the MSVC toolchain (`x86_64-pc-windows-msvc`).
- Visual Studio Build Tools with the C++ workload and a Windows SDK (needed for the embedded icon/version resource; the build still works with a warning if `rc.exe` is absent).
- For the MSI: WiX 3.14, normally installed by Tauri at `%LOCALAPPDATA%\tauri\WixTools314`, or point `WIX_TOOLS` at the folder containing `candle.exe` and `light.exe`.

### Build

```powershell
cargo build --release
```

The executable is `target\release\soundlane.exe`. Run it directly, or build the installer:

```powershell
tools\build-msi.ps1
# or pin the version:
tools\build-msi.ps1 -Version 0.1.3
```

The scripts read the version from `[workspace.package]` in `Cargo.toml` when `-Version` is omitted. Build output goes to the git-ignored `dist/` folder:

- `dist\Soundlane_<version>_x64.msi`
- `dist\Soundlane_<version>_x64_portable.zip`

Build the portable zip on its own with:

```powershell
tools\build-portable.ps1
```

The MSI is per-machine and uses WiX 3 with the `WixUtilExtension` `CloseApplication` action. It has no custom UI sequence, so passive (`msiexec /i ... /passive /norestart`) installs work unattended, which is what the updater uses. A running copy is asked to close, then terminated after a short grace period so the old executable is not left locked.

If PowerShell refuses to run the scripts because they are not digitally signed, run them with `powershell -ExecutionPolicy Bypass -File tools\build-msi.ps1`, or temporarily use `Set-ExecutionPolicy -Scope Process Bypass` in your session.

## Release process

Releases are built and signed locally with the Tauri CLI and a minisign key. The private key is **never** committed to this repository; the matching public key is embedded in `crates/updater/src/keys.rs`.

```powershell
# Optional: point at a different CLI or key.
$env:TAURI_CLI = 'tauri.cmd'
$env:RSM_SIGNING_KEY = (Join-Path $env:USERPROFILE '.tauri\rsm.key')

tools\make-release.ps1 -Version 0.1.3 -Repo Ad1FPS/soundlane
```

`make-release.ps1` builds the MSI and portable zip, signs the MSI with `tauri signer sign` (empty key password), and writes `dist\latest.json` in the Tauri format. The notes default to the matching `[version]` section of `CHANGELOG.md`. If the CLI or key is missing, signing is skipped with a warning and the manifest gets an empty signature; such a manifest must not be published.

Create a GitHub release tagged `v<version>` and attach:

- `Soundlane_<version>_x64.msi`
- `Soundlane_<version>_x64.msi.sig`
- `latest.json`
- `Soundlane_<version>_x64_portable.zip`

The manifest URL points at `https://github.com/<Repo>/releases/download/v<version>/Soundlane_<version>_x64.msi`, and the app reads `releases/latest/download/latest.json`, so the newest non-draft, non-prerelease GitHub release must carry these assets.

## Troubleshooting

- **Find the log.** The app writes to `%APPDATA%\Soundlane\logs\app.log` (rotated to `app.log.1` when it grows past 512 KiB). Run `soundlane.exe --log-path` to print the exact path and exit. `--config <path>` selects a different configuration file.
- **The window is blank or fails to open.** The UI is GPU rendered (FemtoVG); if your driver, remote desktop, or VM cannot provide OpenGL, set the environment variable `SLINT_BACKEND=winit-software` to use the software renderer.
- **An app is missing from the picker.** The picker only lists apps that are currently playing audio. Start playback, then reopen it. You can also use **Browse for .exe...** or type the executable name.
- **The knob does nothing.** Make sure the keyboard emits standard media keys (some vendor software intercepts them), and check that no other mixer or keyboard utility is swallowing Volume Up/Down. Use the key-capture fields in **Keys** and try a modified combination such as `Ctrl+VolumeUp`.
- **SmartScreen warning.** The installers are unsigned for now: **More info → Run anyway**.
- **An update fails.** Check your connection to GitHub and look at the log. Failed signature checks are intentional; the app will not run an installer that does not match the embedded public key.
- **The MSI reports a newer version is installed.** The installer blocks downgrades. Uninstall the newer version first if you really need to downgrade.
- **Reset everything.** Quit the app and delete `%APPDATA%\Soundlane\`. This removes groups, settings, icon cache, and logs.

## License

MIT, see [LICENSE](LICENSE). Copyright (c) 2026 Ad1FPS.
