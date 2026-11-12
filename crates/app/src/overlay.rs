//! Volume overlay: pure trigger/content/position logic plus the small Slint
//! window that is shown briefly after a knob key changes the controlled group.
//!
//! The helpers at the top are deterministic and unit tested. Everything from
//! [`install`] downwards touches the UI thread and Win32 and is kept thin.

use std::cell::RefCell;
use std::time::Duration;

use mixer_core::{Config, GroupId};
use mixer_engine::{SnapshotCause, StateSnapshot};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};

use crate::{MainWindow, OverlayWindow};

/// Overlay window width in logical pixels.
pub const OVERLAY_WIDTH: u32 = 320;
/// Overlay window height in logical pixels.
pub const OVERLAY_HEIGHT: u32 = 64;
/// Distance from the bottom edge of the work area to the overlay.
pub const BOTTOM_OFFSET: i32 = 80;
/// How long the overlay stays fully visible after a trigger.
pub const HIDE_DELAY: Duration = Duration::from_millis(1500);
/// Fade-out duration written into the Slint animation.
pub const FADE_OUT: Duration = Duration::from_millis(300);
/// How often the hide countdown is checked while the overlay is visible.
const HIDE_TICK: Duration = Duration::from_millis(50);

/// The two sample overlays used by `--demo-overlay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayDemo {
    /// The normal state: Main at 49 %.
    Normal,
    /// The muted indicator variant.
    Muted,
}

impl OverlayDemo {
    /// Parses the optional value accepted by `--demo-overlay`.
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            None | Some("normal") => Some(Self::Normal),
            Some("muted") => Some(Self::Muted),
            Some(_) => None,
        }
    }

    /// Stable file-name suffix for this demo state.
    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "dark",
            Self::Muted => "muted",
        }
    }

    /// Screenshot path used when `--screenshot` is omitted.
    pub fn screenshot_path(self) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("target/screenshots/ui-overlay-{}.png", self.name()))
    }
}

/// Everything the overlay displays for one snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayContent {
    /// Controlled group name, or a fallback when there is none.
    pub group_name: String,
    /// Level in `0.0..=1.0`, clamped.
    pub level: f32,
    /// Rounded level in `0..=100`.
    pub percent: u8,
    /// Whether the group is muted.
    pub muted: bool,
}

/// Maps a snapshot to the overlay content, clamping hostile levels.
pub fn content_from_snapshot(snapshot: &StateSnapshot) -> OverlayContent {
    let level = clamp_level(snapshot.level);
    let percent = (level * 100.0).round().clamp(0.0, 100.0) as u8;
    let group_name = snapshot
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("No group")
        .to_string();
    OverlayContent {
        group_name,
        level,
        percent,
        muted: snapshot.muted,
    }
}

/// Clamps a raw level and turns NaN into zero.
fn clamp_level(level: f32) -> f32 {
    if level.is_nan() {
        0.0
    } else {
        level.clamp(0.0, 1.0)
    }
}

/// Whether any snapshot should show the overlay when the main window is not in
/// the foreground.
pub fn should_show(cause: SnapshotCause, overlay_enabled: bool, main_window_focused: bool) -> bool {
    overlay_enabled && cause == SnapshotCause::Key && !main_window_focused
}

/// Whether a key snapshot should show the overlay.
///
/// A group-select key is shown even while the main window is focused because the
/// window's own controls do not indicate that a different group became active.
pub fn should_show_key(
    cause: SnapshotCause,
    overlay_enabled: bool,
    main_window_focused: bool,
    group_select: bool,
) -> bool {
    if group_select {
        overlay_enabled && cause == SnapshotCause::Key
    } else {
        should_show(cause, overlay_enabled, main_window_focused)
    }
}

/// Whether a key snapshot changed the controlled group, which only a group
/// select key does.
pub fn is_group_select(previous_controlled: Option<GroupId>, snapshot: &StateSnapshot) -> bool {
    previous_controlled.is_some()
        && snapshot.cause == SnapshotCause::Key
        && snapshot.controlled.is_some()
        && snapshot.controlled != previous_controlled
}

/// What the hide timer should do after the given time since the last trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideTimerDecision {
    /// Keep the overlay fully visible.
    Wait,
    /// Start the 300 ms fade-out.
    FadeOut,
    /// The fade is over, hide the native window.
    HideNative,
}

/// Decides the hide-timer phase from the time since the overlay was triggered.
pub fn hide_timer_decision(elapsed: Duration) -> HideTimerDecision {
    if elapsed < HIDE_DELAY {
        HideTimerDecision::Wait
    } else if elapsed < HIDE_DELAY + FADE_OUT {
        HideTimerDecision::FadeOut
    } else {
        HideTimerDecision::HideNative
    }
}

/// Computes the top-left position for the overlay.
///
/// `work_area` is `(left, top, right, bottom)` and `size` is the overlay's
/// physical size. The result is bottom-centred, `offset` pixels above the
/// bottom edge, and never leaves the work area on tiny screens.
pub fn position_for_work_area(
    work_area: (i32, i32, i32, i32),
    size: (u32, u32),
    offset: i32,
) -> (i32, i32) {
    let (left, top, right, bottom) = work_area;
    let width = i32::try_from(size.0).unwrap_or(i32::MAX);
    let height = i32::try_from(size.1).unwrap_or(i32::MAX);
    let free_x = right.saturating_sub(left).saturating_sub(width).max(0);
    let x = left.saturating_add(free_x / 2);
    let y = bottom
        .saturating_sub(offset.max(0))
        .saturating_sub(height)
        .max(top);
    (x, y)
}

/// Screen position in physical pixels for the overlay on the primary monitor.
fn overlay_position(window: &OverlayWindow) -> (i32, i32) {
    let scale = window.window().scale_factor();
    let width = (OVERLAY_WIDTH as f32 * scale).round().max(1.0) as u32;
    let height = (OVERLAY_HEIGHT as f32 * scale).round().max(1.0) as u32;
    position_for_work_area(
        mixer_platform::primary_monitor_work_area(),
        (width, height),
        BOTTOM_OFFSET,
    )
}

/// Extracts the native Win32 handle from a Slint window.
fn native_hwnd(window: &slint::Window) -> Option<isize> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Whether the main window is visible and owns the foreground.
fn main_window_focused(ui: &MainWindow) -> bool {
    let window = ui.window();
    if !window.is_visible() || window.is_minimized() {
        return false;
    }
    native_hwnd(window).is_some_and(|hwnd| mixer_platform::foreground_window() == hwnd)
}

struct OverlayRuntime {
    window: OverlayWindow,
    /// Whether the extended styles and topmost placement were applied.
    styled: bool,
    /// Whether the native window is currently shown.
    visible: bool,
    /// Controlled group from the previous snapshot, for group-select detection.
    previous_controlled: Option<GroupId>,
    /// When the current visible period started, used by the hide countdown.
    triggered_at: Option<std::time::Instant>,
}

impl OverlayRuntime {
    /// Applies the Win32 styles once the native window exists.
    fn ensure_native_style(&mut self) -> Option<isize> {
        let hwnd = native_hwnd(self.window.window())?;
        // The winit window may only expose its handle after the first show.
        crate::appcommand::install_on(hwnd, crate::appcommand::AppCommandWindow::Overlay);
        if !self.styled {
            match mixer_platform::apply_overlay_window_style(hwnd) {
                Ok(()) => self.styled = true,
                Err(error) => {
                    crate::log_error!("failed to style the volume overlay: {error}");
                }
            }
        }
        Some(hwnd)
    }

    fn show(&mut self, snapshot: &StateSnapshot) {
        let content = content_from_snapshot(snapshot);
        self.window.set_group_name(content.group_name.into());
        self.window.set_level(content.level);
        self.window.set_percent(i32::from(content.percent));
        self.window.set_muted(content.muted);

        HIDE_TIMER.with(Timer::stop);
        self.window.set_hiding(false);

        if !self.visible {
            self.window.set_fade(0.0);
            let (x, y) = overlay_position(&self.window);
            self.window
                .window()
                .set_position(PhysicalPosition::new(x, y));
            if let Err(error) = self.window.show() {
                crate::log_error!("failed to show the volume overlay: {error}");
                return;
            }
            self.visible = true;
        }

        if let Some(hwnd) = self.ensure_native_style() {
            mixer_platform::show_no_activate(hwnd);
        }

        // The scale factor is only trustworthy once the window exists.
        let (x, y) = overlay_position(&self.window);
        self.window
            .window()
            .set_position(PhysicalPosition::new(x, y));
        self.window.set_hiding(false);
        self.window.set_fade(1.0);
        self.window.window().request_redraw();

        // Restart the 1.5 s countdown; a quick second knob step keeps it up.
        self.triggered_at = Some(std::time::Instant::now());
        HIDE_TIMER.with(|timer| {
            timer.start(TimerMode::Repeated, HIDE_TICK, hide_tick);
        });
    }
}

thread_local! {
    static OVERLAY: RefCell<Option<OverlayRuntime>> = const { RefCell::new(None) };
    static HIDE_TIMER: Timer = Timer::default();
}

/// Creates the overlay window without showing it.
///
/// The caller may ignore an error; the rest of the app keeps working without a
/// volume overlay.
pub fn install(dark: bool) -> Result<(), String> {
    let window = OverlayWindow::new().map_err(|error| error.to_string())?;
    if let Some(hwnd) = native_hwnd(window.window()) {
        // Cover the overlay too: it is a separate native window and must not
        // let an app command fall through to the system volume.
        crate::appcommand::install_on(hwnd, crate::appcommand::AppCommandWindow::Overlay);
    }
    window.set_dark_theme(dark);
    window.set_opaque_fallback(false);
    window.set_fade(0.0);
    window.set_hiding(false);
    OVERLAY.with(|slot| {
        *slot.borrow_mut() = Some(OverlayRuntime {
            window,
            styled: false,
            visible: false,
            previous_controlled: None,
            triggered_at: None,
        });
    });
    Ok(())
}

/// Updates the overlay palette when the app theme changes.
pub fn set_dark_theme(dark: bool) {
    OVERLAY.with(|slot| {
        if let Some(runtime) = slot.borrow().as_ref() {
            runtime.window.set_dark_theme(dark);
        }
    });
}

/// Reacts to every engine snapshot, showing the overlay only for knob changes.
pub fn handle_snapshot(ui: &MainWindow, config: &Config, snapshot: &StateSnapshot) {
    let focused = main_window_focused(ui);
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(runtime) = slot.as_mut() else {
            return;
        };
        let group_select = is_group_select(runtime.previous_controlled, snapshot);
        runtime.previous_controlled = snapshot.controlled;
        if snapshot.controlled.is_none() {
            return;
        }
        if should_show_key(snapshot.cause, config.ui.overlay, focused, group_select) {
            runtime.show(snapshot);
        }
    });
}

/// Advances the hide countdown: keep waiting, fade out, then hide for real.
fn hide_tick() {
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(runtime) = slot.as_mut() else {
            HIDE_TIMER.with(Timer::stop);
            return;
        };
        let Some(triggered_at) = runtime.triggered_at else {
            HIDE_TIMER.with(Timer::stop);
            return;
        };

        // The native window handle is normally ready right after show(); if it
        // was not, retry while the overlay is visible.
        if !runtime.styled {
            let _ = runtime.ensure_native_style();
        }

        match hide_timer_decision(triggered_at.elapsed()) {
            HideTimerDecision::Wait => {}
            HideTimerDecision::FadeOut => {
                if !runtime.window.get_hiding() {
                    runtime.window.set_hiding(true);
                    runtime.window.set_fade(0.0);
                }
            }
            HideTimerDecision::HideNative => {
                if runtime.visible {
                    if let Err(error) = runtime.window.hide() {
                        crate::log_error!("failed to hide the volume overlay: {error}");
                    }
                    runtime.visible = false;
                }
                runtime.window.set_fade(0.0);
                runtime.window.set_hiding(false);
                runtime.triggered_at = None;
                HIDE_TIMER.with(Timer::stop);
            }
        }
    });
}

/// Stops the timer and drops the overlay window during shutdown.
pub fn shutdown() {
    HIDE_TIMER.with(Timer::stop);
    OVERLAY.with(|slot| {
        if let Some(runtime) = slot.borrow_mut().take() {
            if runtime.visible {
                let _ = runtime.window.hide();
            }
        }
    });
}

/// Fills the offscreen demo window with the sample content.
pub fn apply_demo(window: &OverlayWindow, demo: OverlayDemo, dark: bool) {
    window.set_dark_theme(dark);
    window.set_opaque_fallback(false);
    window.set_group_name("Main".into());
    window.set_level(0.49);
    window.set_percent(49);
    window.set_muted(demo == OverlayDemo::Muted);
    window.set_hiding(false);
    window.set_demo_static(true);
    window.set_fade(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        cause: SnapshotCause,
        controlled: Option<GroupId>,
        name: Option<&str>,
        level: f32,
        muted: bool,
    ) -> StateSnapshot {
        StateSnapshot {
            controlled,
            group_name: name.map(str::to_owned),
            level,
            muted,
            groups: Vec::new(),
            members: Vec::new(),
            hook_state: mixer_engine::HookState::Active,
            cause,
        }
    }

    #[test]
    fn key_snapshot_shows_when_enabled_and_main_is_not_focused() {
        assert!(should_show(SnapshotCause::Key, true, false));
        assert!(!should_show(SnapshotCause::Key, false, false));
        assert!(!should_show(SnapshotCause::Key, true, true));
    }

    #[test]
    fn non_key_causes_never_show_the_overlay() {
        for cause in [
            SnapshotCause::Command,
            SnapshotCause::Reload,
            SnapshotCause::Tick,
            SnapshotCause::Startup,
            SnapshotCause::Health,
        ] {
            assert!(!should_show(cause, true, false));
            assert!(!should_show_key(cause, true, false, true));
        }
    }

    #[test]
    fn group_select_shows_even_when_the_main_window_is_focused() {
        assert!(should_show_key(SnapshotCause::Key, true, true, true));
        assert!(!should_show_key(SnapshotCause::Key, true, true, false));
        assert!(!should_show_key(SnapshotCause::Key, false, true, true));
    }

    #[test]
    fn group_select_is_detected_from_a_changed_controlled_group() {
        let selected = snapshot(SnapshotCause::Key, Some(2), Some("Games"), 0.5, false);
        assert!(is_group_select(Some(1), &selected));
        assert!(!is_group_select(Some(2), &selected));
        assert!(!is_group_select(None, &selected));

        let raise = snapshot(SnapshotCause::Key, Some(1), Some("Main"), 0.5, false);
        assert!(!is_group_select(Some(1), &raise));

        let command = snapshot(SnapshotCause::Command, Some(2), Some("Games"), 0.5, false);
        assert!(!is_group_select(Some(1), &command));
    }

    #[test]
    fn content_maps_name_percent_and_muted() {
        let content = content_from_snapshot(&snapshot(
            SnapshotCause::Key,
            Some(1),
            Some("Main"),
            0.49,
            true,
        ));
        assert_eq!(content.group_name, "Main");
        assert!((content.level - 0.49).abs() < 1e-4);
        assert_eq!(content.percent, 49);
        assert!(content.muted);
    }

    #[test]
    fn content_clamps_levels_above_and_below_the_range() {
        let loud = content_from_snapshot(&snapshot(
            SnapshotCause::Key,
            Some(1),
            Some("Main"),
            4.0,
            false,
        ));
        assert_eq!(loud.level, 1.0);
        assert_eq!(loud.percent, 100);

        let quiet = content_from_snapshot(&snapshot(
            SnapshotCause::Key,
            Some(1),
            Some("Main"),
            -3.0,
            false,
        ));
        assert_eq!(quiet.level, 0.0);
        assert_eq!(quiet.percent, 0);
    }

    #[test]
    fn content_turns_nan_into_zero() {
        let content = content_from_snapshot(&snapshot(
            SnapshotCause::Key,
            Some(1),
            Some("Main"),
            f32::NAN,
            false,
        ));
        assert_eq!(content.level, 0.0);
        assert_eq!(content.percent, 0);
    }

    #[test]
    fn content_falls_back_for_a_missing_or_blank_name() {
        let missing = content_from_snapshot(&snapshot(SnapshotCause::Key, None, None, 0.5, false));
        assert_eq!(missing.group_name, "No group");
        let blank = content_from_snapshot(&snapshot(
            SnapshotCause::Key,
            Some(1),
            Some("   "),
            0.5,
            false,
        ));
        assert_eq!(blank.group_name, "No group");
    }

    #[test]
    fn position_is_bottom_centred_and_offset() {
        let (x, y) = position_for_work_area((0, 0, 1920, 1040), (320, 64), 80);
        assert_eq!(x, 800);
        assert_eq!(y, 896);
    }

    #[test]
    fn position_accounts_for_a_non_zero_work_area_origin() {
        let (x, y) = position_for_work_area((100, 50, 1100, 850), (320, 64), 80);
        assert_eq!(x, 440);
        assert_eq!(y, 706);
    }

    #[test]
    fn position_stays_inside_a_small_work_area() {
        let (x, y) = position_for_work_area((0, 0, 200, 100), (320, 64), 80);
        assert_eq!(x, 0);
        assert_eq!(y, 0);

        let (x, y) = position_for_work_area((10, 20, 100, 60), (40, 20), -10);
        assert_eq!(x, 35);
        assert_eq!(y, 40);
    }

    #[test]
    fn hide_timer_waits_then_fades_then_hides() {
        assert_eq!(hide_timer_decision(Duration::ZERO), HideTimerDecision::Wait);
        assert_eq!(
            hide_timer_decision(HIDE_DELAY - Duration::from_millis(1)),
            HideTimerDecision::Wait
        );
        assert_eq!(hide_timer_decision(HIDE_DELAY), HideTimerDecision::FadeOut);
        assert_eq!(
            hide_timer_decision(HIDE_DELAY + FADE_OUT - Duration::from_millis(1)),
            HideTimerDecision::FadeOut
        );
        assert_eq!(
            hide_timer_decision(HIDE_DELAY + FADE_OUT),
            HideTimerDecision::HideNative
        );
        assert_eq!(
            hide_timer_decision(HIDE_DELAY + FADE_OUT + Duration::from_secs(2)),
            HideTimerDecision::HideNative
        );
    }

    #[test]
    fn demo_variants_and_paths_are_stable() {
        assert_eq!(OverlayDemo::parse(None), Some(OverlayDemo::Normal));
        assert_eq!(OverlayDemo::parse(Some("muted")), Some(OverlayDemo::Muted));
        assert_eq!(OverlayDemo::parse(Some("other")), None);
        assert_eq!(
            OverlayDemo::Normal.screenshot_path(),
            std::path::PathBuf::from("target/screenshots/ui-overlay-dark.png")
        );
        assert_eq!(
            OverlayDemo::Muted.screenshot_path(),
            std::path::PathBuf::from("target/screenshots/ui-overlay-muted.png")
        );
    }
}
