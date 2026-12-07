# Changelog

All notable changes to Soundlane are documented here. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/); versions use `MAJOR.MINOR.PATCH`.

## [0.2.0] - 2026-12-07

### Added

- Live level meters: each group card shows a thin bar that moves with the sound of its apps and devices, and each app in the selected group gets its own small bar. Levels are read only while the window is open; hidden in the tray or minimised, Soundlane stops reading them.
- "Rotate unmutes" setting (on by default). When on, turning the knob on a muted group unmutes it, as before. When off, the knob changes the level while the group stays muted, and only the mute key unmutes.
## [0.1.3] - 2026-11-18

### Fixed

- The keyboard hook health check no longer injects a test key press while you are away from the PC. It used to wake the monitor about every minute while the PC was locked or idle, and could keep the screen from turning off or the PC from locking and sleeping.

## [0.1.2] - 2026-11-13

### Changed

- Smart volume steps are finer (about 11 % of the current level per knob tick instead of 20 %), for example 44 -> 49 -> 54 -> 60 -> 67 -> 74 -> 82 -> 91 -> 100.

## [0.1.1] - 2026-11-12

First public release.

Renamed from the working title "Rust Sound Mixer"; settings from an existing RustSoundMixer folder are copied automatically.

### Added

- Per-group volume control for Windows applications and output devices, using the Windows audio session API.
- Keyboard volume knob and media-key support: Volume Up, Volume Down, and Mute control the selected group.
- Optional per-group select keys, including modifier combinations, to choose which group the knob controls.
- Smart volume with a non-linear volume curve (bigger steps at high volume, smaller at low volume, like the original mixer), plus the optional "Keep app balance" setting.
- Perceptual (cubic) per-app volume curve, so the displayed percentage is relative to perceived loudness rather than the raw Windows mixer value.
- Volume overlay after knob changes.
- Soft mute/unmute chime with adjustable volume.
- Tray icon showing the controlled group's current volume number and mute state, plus a menu to switch groups, mute, open the window, or quit.
- Launch on startup and start in tray on startup; closing the window can keep the app in the tray.
- GPU-rendered UI with automatic software fallback (`SLINT_BACKEND=winit-software`).
- Dark, light, and system themes.
- Default group and automatic revert of an explicit selection after a configurable delay.
- Built-in updater that checks GitHub Releases and verifies downloaded installers with minisign signature verification before installing.
- Per-machine WiX MSI for 64-bit Windows, installing to `C:\Program Files\Soundlane\` with a Start Menu shortcut.
- Portable 64-bit zip build.
- File logging to `%APPDATA%\Soundlane\logs\app.log`, with a `--log-path` switch.
- Licensed under MIT.
