//! System tray icon, tooltip, menu, and window show/hide integration.
//!
//! The view-model helpers at the top are pure and unit tested. Everything from
//! [`install`] downwards touches Windows and therefore runs only on the UI
//! thread: `tray-icon` owns window handles and menus that must stay with the
//! thread that created them.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mixer_core::{Config, GroupId};
use mixer_engine::StateSnapshot;
use mixer_trayicon::{render, IconSpec, TaskbarTheme};
use slint::{ComponentHandle, Timer, TimerMode};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::log_error;
use crate::state::AppState;
use crate::MainWindow;

/// Minimum spacing between icon/tooltip updates (at most 20 per second).
const UPDATE_INTERVAL: Duration = Duration::from_millis(50);
/// How often DPI and taskbar-theme changes are re-read.
const THEME_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum spacing between menu rebuilds while levels change.
const MENU_REBUILD_INTERVAL: Duration = Duration::from_millis(250);
/// The generated application icon, used before the first snapshot arrives.
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon-32.png");

/// Everything the tray renders for the currently controlled group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    /// Explicitly controlled group, or the default group when no snapshot exists.
    pub controlled: Option<GroupId>,
    /// Display name of the controlled group.
    pub group_name: Option<String>,
    /// Rounded level of the controlled group, `0..=100`.
    pub percent: Option<u8>,
    /// Whether the controlled group is muted.
    pub muted: bool,
}

impl TrayView {
    /// Builds a view from the engine snapshot, falling back to the config before
    /// the first snapshot arrives.
    pub fn from_state(config: &Config, snapshot: Option<&StateSnapshot>) -> Self {
        if let Some(snapshot) = snapshot {
            return Self {
                controlled: snapshot.controlled,
                group_name: snapshot.group_name.clone(),
                percent: snapshot
                    .controlled
                    .map(|_| percent_from_level(snapshot.level)),
                muted: snapshot.muted,
            };
        }

        let controlled = config
            .settings
            .default_group
            .or_else(|| config.groups.first().map(|group| group.id));
        let group = controlled.and_then(|id| config.groups.iter().find(|group| group.id == id));
        Self {
            controlled,
            group_name: group.map(|group| group.name.clone()),
            percent: group.map(|group| percent_from_level(group.level)),
            muted: group.is_some_and(|group| group.muted),
        }
    }
}

/// Converts an engine level in `0.0..=1.0` to a rounded percentage.
fn percent_from_level(level: f32) -> u8 {
    (level.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// Builds the pure icon specification for the tray renderer.
pub fn icon_spec(view: &TrayView, theme: TaskbarTheme) -> IconSpec<'_> {
    IconSpec {
        percent: view.percent,
        label: view.group_name.as_deref().unwrap_or_default(),
        muted: view.muted,
        theme,
    }
}

/// Returns the tray tooltip for the current view.
pub fn tooltip(view: &TrayView) -> String {
    if view.controlled.is_none() {
        return "Soundlane".to_string();
    }
    let Some(name) = view
        .group_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    else {
        return "Soundlane".to_string();
    };
    if view.muted {
        format!("{name}: muted")
    } else {
        format!("{name}: {}%", view.percent.unwrap_or(0))
    }
}

/// One group as shown in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayGroup {
    /// Stable group id.
    pub id: GroupId,
    /// Display name.
    pub name: String,
    /// Rounded level, `0..=100`.
    pub percent: u8,
}

/// Builds the menu groups, preferring snapshot levels over config levels.
pub fn tray_groups(config: &Config, snapshot: Option<&StateSnapshot>) -> Vec<TrayGroup> {
    config
        .groups
        .iter()
        .map(|group| {
            let level = snapshot
                .and_then(|snapshot| {
                    snapshot
                        .groups
                        .iter()
                        .find(|reported| reported.id == group.id)
                })
                .map_or(group.level, |reported| reported.level);
            TrayGroup {
                id: group.id,
                name: group.name.clone(),
                percent: percent_from_level(level),
            }
        })
        .collect()
}

/// An action encoded by one tray menu item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show and focus the main window.
    OpenWindow,
    /// Make a group the controlled group.
    SelectGroup(GroupId),
    /// Toggle the controlled group's mute state.
    ToggleMute,
    /// Stop the engine, save, and exit.
    Quit,
}

impl TrayAction {
    /// Stable menu id used to route the menu event back to this action.
    fn menu_id(self) -> String {
        match self {
            Self::OpenWindow => "tray:open".to_string(),
            Self::SelectGroup(id) => format!("tray:group:{id}"),
            Self::ToggleMute => "tray:mute".to_string(),
            Self::Quit => "tray:quit".to_string(),
        }
    }
}

/// One item in the pure tray menu model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItemModel {
    /// A clickable item.
    Item {
        /// Visible text.
        label: String,
        /// Action to run when clicked.
        action: TrayAction,
        /// Whether the item carries a check mark.
        checked: bool,
        /// Whether the item can be clicked.
        enabled: bool,
    },
    /// A horizontal separator.
    Separator,
}

/// Builds the tray menu for the current groups and controlled group.
///
/// Group entries are check items, giving the controlled group a radio-style
/// check mark. The mute entry is disabled when no group is controlled.
pub fn menu_model(
    groups: &[TrayGroup],
    controlled: Option<GroupId>,
    muted: bool,
) -> Vec<MenuItemModel> {
    let mut items = vec![
        MenuItemModel::Item {
            label: "Open window".to_string(),
            action: TrayAction::OpenWindow,
            checked: false,
            enabled: true,
        },
        MenuItemModel::Separator,
    ];

    for group in groups {
        items.push(MenuItemModel::Item {
            label: format!("{}  {}%", group.name, group.percent),
            action: TrayAction::SelectGroup(group.id),
            checked: controlled == Some(group.id),
            enabled: true,
        });
    }
    if !groups.is_empty() {
        items.push(MenuItemModel::Separator);
    }

    items.push(MenuItemModel::Item {
        label: if muted { "Unmute" } else { "Mute" }.to_string(),
        action: TrayAction::ToggleMute,
        checked: false,
        enabled: controlled.is_some(),
    });
    items.push(MenuItemModel::Separator);
    items.push(MenuItemModel::Item {
        label: "Quit".to_string(),
        action: TrayAction::Quit,
        checked: false,
        enabled: true,
    });
    items
}

/// Decides whether a changed specification may replace the tray icon now.
///
/// `elapsed` is the time since the last applied update. An unchanged spec is
/// never reapplied, and changes are limited to roughly 20 per second.
pub fn should_apply_update(elapsed: Option<Duration>, spec_changed: bool) -> bool {
    spec_changed && elapsed.is_none_or(|elapsed| elapsed >= UPDATE_INTERVAL)
}

fn taskbar_theme() -> TaskbarTheme {
    if mixer_platform::system_taskbar_uses_light_theme() {
        TaskbarTheme::Light
    } else {
        TaskbarTheme::Dark
    }
}

/// Decodes the generated 32 px application icon for the pre-snapshot tray state.
fn fallback_app_icon() -> Option<Icon> {
    let image = mixer_platform::decode_png(APP_ICON_PNG)?;
    match Icon::from_rgba(image.rgba, image.width, image.height) {
        Ok(icon) => Some(icon),
        Err(error) => {
            log_error!("failed to build the fallback tray icon: {error}");
            None
        }
    }
}

/// Renders the live volume tray icon for one specification.
fn render_tray_icon(spec: &IconSpec<'_>, size: u32) -> Result<Icon, String> {
    let image = render(spec, size);
    Icon::from_rgba(image.pixels, image.width, image.height)
        .map_err(|error| format!("could not build the tray icon image: {error}"))
}

/// Everything that was last drawn, used to skip identical updates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct IconKey {
    percent: Option<u8>,
    label: String,
    muted: bool,
    theme: TaskbarTheme,
    size: u32,
}

/// The live tray icon and its cached render state.
struct Tray {
    state: Rc<AppState>,
    tray: TrayIcon,
    theme: TaskbarTheme,
    size: u32,
    last_key: Option<IconKey>,
    last_update: Option<Instant>,
    last_theme_check: Instant,
    last_menu: Option<Vec<MenuItemModel>>,
    last_menu_change: Option<Instant>,
    /// True while the tray shows the app icon instead of a live volume icon.
    fallback_icon: bool,
    quitting: bool,
}

impl Tray {
    fn new(state: Rc<AppState>) -> Result<Self, String> {
        let theme = taskbar_theme();
        let size = mixer_platform::small_icon_size();
        let config = state.config();
        let snapshot = state.snapshot();
        let view = TrayView::from_state(&config, snapshot.as_ref());
        let spec = icon_spec(&view, theme);
        let key = icon_key(&spec, theme, size);
        let fallback = if snapshot.is_none() {
            fallback_app_icon()
        } else {
            None
        };
        let (icon, fallback_icon) = match fallback {
            Some(icon) => (icon, true),
            None => (render_tray_icon(&spec, size)?, false),
        };
        let tooltip_text = tooltip(&view);
        let model = menu_model(
            &tray_groups(&config, snapshot.as_ref()),
            view.controlled,
            view.muted,
        );
        let menu = build_menu(&model)
            .map_err(|error| format!("could not build the tray menu: {error}"))?;

        let tray = TrayIconBuilder::new()
            .with_tooltip(tooltip_text)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .map_err(|error| format!("could not create the tray icon: {error}"))?;

        let now = Instant::now();
        Ok(Self {
            state,
            tray,
            theme,
            size,
            last_key: Some(key),
            last_update: Some(now),
            last_theme_check: now,
            last_menu: Some(model),
            last_menu_change: Some(now),
            fallback_icon,
            quitting: false,
        })
    }

    fn tick(&mut self, ui: &MainWindow) {
        if self.quitting {
            return;
        }
        self.poll_events(ui);
        if self.quitting {
            return;
        }

        if self.last_theme_check.elapsed() >= THEME_CHECK_INTERVAL {
            self.last_theme_check = Instant::now();
            self.refresh_environment();
        }
        self.refresh_icon();
        self.refresh_menu();
    }

    fn poll_events(&mut self, ui: &MainWindow) {
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                self.toggle_window(ui);
            }
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            self.handle_menu(event.id.as_ref(), ui);
            if self.quitting {
                break;
            }
        }
    }

    fn handle_menu(&mut self, id: &str, ui: &MainWindow) {
        match id {
            "tray:open" => self.show_window(ui),
            "tray:mute" => self.toggle_mute(ui),
            "tray:quit" => self.quit(),
            other => {
                if let Some(raw_id) = other.strip_prefix("tray:group:") {
                    if let Ok(group_id) = raw_id.parse::<GroupId>() {
                        self.select_group(ui, group_id);
                        // A CheckMenuItem toggles itself when clicked. Rebuild
                        // unconditionally so clicking the already-controlled
                        // group cannot leave it visually unchecked.
                        self.last_menu = None;
                        self.last_menu_change = None;
                        self.refresh_menu();
                    }
                }
            }
        }
    }

    /// Re-reads the taskbar theme and small-icon size. A change invalidates the
    /// cached key so the next tick redraws even when the volume did not move.
    fn refresh_environment(&mut self) {
        let theme = taskbar_theme();
        let size = mixer_platform::small_icon_size();
        if theme != self.theme || size != self.size {
            self.theme = theme;
            self.size = size;
            self.last_key = None;
        }
    }

    fn refresh_icon(&mut self) {
        let config = self.state.config();
        let snapshot = self.state.snapshot();
        let view = TrayView::from_state(&config, snapshot.as_ref());
        let spec = icon_spec(&view, self.theme);
        let key = icon_key(&spec, self.theme, self.size);
        let needs_fallback_replacement = self.fallback_icon && snapshot.is_some();
        if !needs_fallback_replacement && self.last_key.as_ref() == Some(&key) {
            return;
        }
        if !should_apply_update(self.last_update.map(|last| last.elapsed()), true) {
            return;
        }

        let icon = match render_tray_icon(&spec, self.size) {
            Ok(icon) => icon,
            Err(error) => {
                log_error!("failed to build the tray icon: {error}");
                return;
            }
        };
        if let Err(error) = self.tray.set_icon(Some(icon)) {
            log_error!("failed to update the tray icon: {error}");
            return;
        }

        let tooltip_text = tooltip(&view);
        if let Err(error) = self.tray.set_tooltip(Some(tooltip_text.as_str())) {
            log_error!("failed to update the tray tooltip: {error}");
        }

        self.last_key = Some(key);
        self.last_update = Some(Instant::now());
        self.fallback_icon = false;
    }

    fn refresh_menu(&mut self) {
        let config = self.state.config();
        let snapshot = self.state.snapshot();
        let view = TrayView::from_state(&config, snapshot.as_ref());
        let model = menu_model(
            &tray_groups(&config, snapshot.as_ref()),
            view.controlled,
            view.muted,
        );
        if self.last_menu.as_ref() == Some(&model) {
            return;
        }
        if self
            .last_menu_change
            .is_some_and(|last| last.elapsed() < MENU_REBUILD_INTERVAL)
        {
            // Retried by the next tick; the model is cheap to rebuild.
            return;
        }

        match build_menu(&model) {
            Ok(menu) => {
                self.tray.set_menu(Some(Box::new(menu)));
                self.last_menu = Some(model);
                self.last_menu_change = Some(Instant::now());
            }
            Err(error) => {
                log_error!("failed to rebuild the tray menu: {error}");
            }
        }
    }

    fn toggle_window(&mut self, ui: &MainWindow) {
        if ui.window().is_visible() && !ui.window().is_minimized() {
            if let Err(error) = ui.hide() {
                log_error!("failed to hide the window from the tray: {error}");
            }
            crate::meters::stop();
        } else {
            self.show_window(ui);
        }
    }

    fn show_window(&mut self, ui: &MainWindow) {
        self.refresh_environment();
        crate::tray::show_window(ui);
    }

    fn toggle_mute(&mut self, ui: &MainWindow) {
        let config = self.state.config();
        let snapshot = self.state.snapshot();
        let view = TrayView::from_state(&config, snapshot.as_ref());
        let Some(id) = view.controlled else {
            return;
        };
        let muted = !view.muted;

        self.state.with_config(|config| {
            if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                group.muted = muted;
            }
        });
        self.state.set_group_muted(id, muted);
        self.state.config_changed();

        if let Some(index) = config.groups.iter().position(|group| group.id == id) {
            ui.set_selected_index(index as i32);
            ui.set_muted(muted);
        }
    }

    fn select_group(&mut self, ui: &MainWindow, id: GroupId) {
        self.state.select_group(id);
        let config = self.state.config();
        let snapshot = self.state.snapshot();
        if let Some(index) = config.groups.iter().position(|group| group.id == id) {
            ui.set_selected_index(index as i32);
        }
        crate::apply_snapshot(ui, &config, snapshot.as_ref());
    }

    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.state.stop_engine();
        self.state.save_now();
        if let Err(error) = slint::quit_event_loop() {
            log_error!("failed to quit the event loop from the tray: {error}");
        }
    }
}

fn icon_key(spec: &IconSpec<'_>, theme: TaskbarTheme, size: u32) -> IconKey {
    IconKey {
        percent: spec.percent,
        label: spec.label.to_string(),
        muted: spec.muted,
        theme,
        size,
    }
}

fn build_menu(model: &[MenuItemModel]) -> Result<Menu, tray_icon::menu::Error> {
    let menu = Menu::new();
    for item in model {
        match item {
            MenuItemModel::Separator => {
                menu.append(&PredefinedMenuItem::separator())?;
            }
            MenuItemModel::Item {
                label,
                action,
                checked,
                enabled,
            } => match action {
                TrayAction::SelectGroup(_) => {
                    menu.append(&CheckMenuItem::with_id(
                        action.menu_id(),
                        label,
                        *enabled,
                        *checked,
                        None,
                    ))?;
                }
                _ => {
                    menu.append(&MenuItem::with_id(action.menu_id(), label, *enabled, None))?;
                }
            },
        }
    }
    Ok(menu)
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    static TRAY_TIMER: Timer = Timer::default();
}

/// Creates the tray icon and menu on the UI thread.
///
/// Returns an error string when Windows or the tray library refuses to create
/// the icon; the caller then keeps normal window-close behaviour.
pub fn install(state: Rc<AppState>) -> Result<(), String> {
    let runtime = Tray::new(state)?;
    TRAY.with(|slot| *slot.borrow_mut() = Some(runtime));
    Ok(())
}

/// Whether a tray icon is currently installed.
pub fn is_active() -> bool {
    TRAY.with(|slot| slot.borrow().is_some())
}

/// Starts the 20 Hz tray event/update timer on the UI thread.
pub fn start_timer(ui: slint::Weak<MainWindow>) {
    TRAY_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, UPDATE_INTERVAL, move || {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            TRAY.with(|slot| {
                if let Some(tray) = slot.borrow_mut().as_mut() {
                    // A tray/drawing panic must not take the whole UI down.
                    if catch_unwind(AssertUnwindSafe(|| tray.tick(&ui))).is_err() {
                        log_error!("tray timer caught a panic");
                    }
                }
            });
        });
    });
}

/// Drops the tray icon, for example when the event loop is shutting down.
pub fn shutdown() {
    TRAY_TIMER.with(Timer::stop);
    TRAY.with(|slot| *slot.borrow_mut() = None);
}

/// Re-reads the taskbar theme and small-icon size on the UI thread.
pub fn refresh_environment() {
    TRAY.with(|slot| {
        if let Some(tray) = slot.borrow_mut().as_mut() {
            tray.refresh_environment();
        }
    });
}

/// Shows and focuses the window, re-reading the taskbar theme/icon size first.
///
/// Called from the tray and from the single-instance show listener.
pub fn show_window_and_refresh(ui: &MainWindow) {
    refresh_environment();
    show_window(ui);
}

/// Shows the window and brings it to the foreground.
pub fn show_window(ui: &MainWindow) {
    ui.window().set_minimized(false);
    if let Err(error) = ui.show() {
        log_error!("failed to show the window: {error}");
    }
    crate::meters::start();
    crate::ensure_main_window_ready(ui);
    // The window backend may re-register raw input when a window is shown, so
    // repeat the removal on every tray show (logging is rate-limited).
    crate::remove_raw_input_registrations();
    ui.window().request_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(
        controlled: Option<GroupId>,
        name: Option<&str>,
        percent: Option<u8>,
        muted: bool,
    ) -> TrayView {
        TrayView {
            controlled,
            group_name: name.map(str::to_owned),
            percent,
            muted,
        }
    }

    fn group(id: GroupId, name: &str, percent: u8) -> TrayGroup {
        TrayGroup {
            id,
            name: name.to_string(),
            percent,
        }
    }

    fn groups() -> Vec<TrayGroup> {
        vec![group(1, "Main", 49), group(2, "Games", 70)]
    }

    fn menu_item(model: &[MenuItemModel], action: TrayAction) -> Option<&MenuItemModel> {
        model.iter().find(|item| {
            matches!(
                item,
                MenuItemModel::Item {
                    action: item_action,
                    ..
                } if *item_action == action
            )
        })
    }

    #[test]
    fn icon_spec_uses_the_controlled_percent_name_and_theme() {
        let input = view(Some(1), Some("Main"), Some(49), false);
        let spec = icon_spec(&input, TaskbarTheme::Dark);
        assert_eq!(spec.percent, Some(49));
        assert_eq!(spec.label, "Main");
        assert!(!spec.muted);
        assert_eq!(spec.theme, TaskbarTheme::Dark);
    }

    #[test]
    fn icon_spec_keeps_muted_and_light_theme() {
        let input = view(Some(1), Some("Main"), Some(49), true);
        let spec = icon_spec(&input, TaskbarTheme::Light);
        assert!(spec.muted);
        assert_eq!(spec.theme, TaskbarTheme::Light);
        assert_eq!(spec.percent, Some(49));
    }

    #[test]
    fn icon_spec_has_no_percent_without_a_controlled_group() {
        let input = view(None, None, None, false);
        let spec = icon_spec(&input, TaskbarTheme::Dark);
        assert_eq!(spec.percent, None);
        assert_eq!(spec.label, "");
        assert!(!spec.muted);
    }

    #[test]
    fn tooltip_shows_the_percentage_for_an_unmuted_group() {
        assert_eq!(
            tooltip(&view(Some(1), Some("Main"), Some(49), false)),
            "Main: 49%"
        );
    }

    #[test]
    fn tooltip_shows_muted_instead_of_a_percentage() {
        assert_eq!(
            tooltip(&view(Some(1), Some("Main"), Some(49), true)),
            "Main: muted"
        );
    }

    #[test]
    fn tooltip_falls_back_without_a_controlled_group() {
        assert_eq!(tooltip(&view(None, None, None, false)), "Soundlane");
        assert_eq!(tooltip(&view(Some(1), None, None, false)), "Soundlane");
        assert_eq!(
            tooltip(&view(Some(1), Some("  "), Some(10), false)),
            "Soundlane"
        );
    }

    #[test]
    fn menu_model_lists_percentages_and_checks_the_controlled_group() {
        let model = menu_model(&groups(), Some(2), false);

        assert_eq!(
            model[0],
            MenuItemModel::Item {
                label: "Open window".to_string(),
                action: TrayAction::OpenWindow,
                checked: false,
                enabled: true,
            }
        );
        assert_eq!(model[1], MenuItemModel::Separator);

        let main = menu_item(&model, TrayAction::SelectGroup(1)).expect("Main item");
        assert!(matches!(
            main,
            MenuItemModel::Item {
                label,
                checked: false,
                ..
            } if label == "Main  49%"
        ));
        let games = menu_item(&model, TrayAction::SelectGroup(2)).expect("Games item");
        assert!(matches!(
            games,
            MenuItemModel::Item {
                label,
                checked: true,
                ..
            } if label == "Games  70%"
        ));
    }

    #[test]
    fn menu_model_uses_mute_and_unmute_labels() {
        let model = menu_model(&groups(), Some(1), false);
        let mute = menu_item(&model, TrayAction::ToggleMute).expect("Mute item");
        assert!(matches!(
            mute,
            MenuItemModel::Item {
                label,
                enabled: true,
                ..
            } if label == "Mute"
        ));

        let unmuted = menu_model(&groups(), Some(1), true);
        let unmute = menu_item(&unmuted, TrayAction::ToggleMute).expect("Unmute item");
        assert!(matches!(
            unmute,
            MenuItemModel::Item {
                label,
                enabled: true,
                ..
            } if label == "Unmute"
        ));
    }

    #[test]
    fn menu_model_disables_mute_without_a_controlled_group() {
        let model = menu_model(&groups(), None, false);
        let mute = menu_item(&model, TrayAction::ToggleMute).expect("Mute item");
        assert!(matches!(mute, MenuItemModel::Item { enabled: false, .. }));

        let quit = menu_item(&model, TrayAction::Quit).expect("Quit item");
        assert!(matches!(
            quit,
            MenuItemModel::Item {
                label,
                enabled: true,
                ..
            } if label == "Quit"
        ));
    }

    #[test]
    fn menu_model_contains_all_required_separators() {
        let model = menu_model(&groups(), Some(1), false);
        let separators = model
            .iter()
            .filter(|item| **item == MenuItemModel::Separator)
            .count();
        assert_eq!(separators, 3);
        assert_eq!(
            model.last(),
            Some(&MenuItemModel::Item {
                label: "Quit".to_string(),
                action: TrayAction::Quit,
                checked: false,
                enabled: true,
            })
        );
    }

    #[test]
    fn tray_view_prefers_the_snapshot_and_falls_back_to_config() {
        let mut config = Config::default();
        config.groups[0].level = 0.49;
        config.groups[0].muted = true;

        let from_config = TrayView::from_state(&config, None);
        assert_eq!(from_config.controlled, Some(1));
        assert_eq!(from_config.group_name.as_deref(), Some("Main"));
        assert_eq!(from_config.percent, Some(49));
        assert!(from_config.muted);

        let snapshot = StateSnapshot {
            controlled: Some(1),
            group_name: Some("Main".to_string()),
            level: 0.70,
            muted: false,
            groups: Vec::new(),
            members: Vec::new(),
            hook_state: mixer_engine::HookState::Active,
            cause: mixer_engine::SnapshotCause::Startup,
        };
        let from_snapshot = TrayView::from_state(&config, Some(&snapshot));
        assert_eq!(from_snapshot.percent, Some(70));
        assert!(!from_snapshot.muted);

        let no_group = StateSnapshot {
            controlled: None,
            group_name: None,
            level: 0.0,
            muted: false,
            groups: Vec::new(),
            members: Vec::new(),
            hook_state: mixer_engine::HookState::Active,
            cause: mixer_engine::SnapshotCause::Startup,
        };
        let empty = TrayView::from_state(&config, Some(&no_group));
        assert_eq!(empty.controlled, None);
        assert_eq!(empty.percent, None);
        assert_eq!(empty.group_name, None);
    }

    #[test]
    fn tray_groups_prefer_snapshot_levels() {
        use mixer_engine::GroupState;

        let mut config = Config::default();
        config.groups[0].level = 0.10;
        let snapshot = StateSnapshot {
            controlled: Some(1),
            group_name: Some("Main".to_string()),
            level: 0.42,
            muted: false,
            groups: vec![GroupState {
                id: 1,
                level: 0.42,
                muted: false,
            }],
            members: Vec::new(),
            hook_state: mixer_engine::HookState::Active,
            cause: mixer_engine::SnapshotCause::Startup,
        };

        let groups = tray_groups(&config, Some(&snapshot));
        assert_eq!(groups[0].percent, 42);
        let config_only = tray_groups(&config, None);
        assert_eq!(config_only[0].percent, 10);
    }

    #[test]
    fn throttle_allows_the_first_change_and_limits_the_rate() {
        assert!(should_apply_update(None, true));
        assert!(!should_apply_update(None, false));
        assert!(!should_apply_update(Some(Duration::from_millis(10)), true));
        assert!(should_apply_update(Some(Duration::from_millis(50)), true));
        assert!(!should_apply_update(Some(Duration::from_millis(50)), false));
    }
}
