// NeoMidra - Steam game setup and manifest tool
// Copyright (c) 2025-2026 drappula (https://github.com/drappula)
//
// This file is part of NeoMidra.
//
// NeoMidra is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// NeoMidra is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with NeoMidra.  If not, see <https://www.gnu.org/licenses/>.

use crate::theme;
use crate::tray::{Tray, TrayCommand};
use iced::widget::{button, column, container, text};
use iced::{Element, Length, Subscription, Task, window};
use neomidra_core::preserver::PreserverHandle;
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_core::steam_path;
use neomidra_providers::datasets::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Warning shown in-app when the picked folder is not a Steam root.
/// Python shows it as a modal ("Invalid path" title + this body) and
/// loops back to the picker; the Rust first-run screen keeps the loop
/// semantics in-app (brief-sanctioned deviation).
pub const INVALID_STEAM_PATH_WARNING: &str = "Invalid path — The selected folder does not appear to be a Steam installation (no steamapps folder).";

/// How often tray events are drained while a tray icon exists. tray-icon
/// exposes global crossbeam channels rather than an async stream, so
/// the app polls them on this cadence (activated only with a tray).
const TRAY_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Overlay panels, mirroring the Simple UI panels in `index.html`.
// Variants beyond `Settings` are constructed by the panel tasks
// (Library/Fixes/Lumacore/KeyGuide land in Tasks 24-27).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    None,
    Settings,
    Library,
    Fixes,
    Lumacore,
    KeyGuide,
}

/// Top-level screens. `ProviderFlow` is populated by later tasks; the
/// scaffold renders the same placeholder there as on Home.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    FirstRun,
    Home,
    ProviderFlow,
}

/// A transient in-app notice (toast). Later tasks push these from task
/// outcomes; the scaffold renders and dismisses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
}

/// Application messages. Later tasks append variants only — no renames,
/// no removals. Some variants are first constructed by later tasks'
/// screens, hence the allow.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum Message {
    /// A window opened; carries its id straight from
    /// `window::open_events()` so tray show/hide works from the first
    /// frame (no `window::latest()` round-trip).
    WindowOpened(window::Id),
    SteamPathChosen(Option<PathBuf>),
    OpenPanel(Panel),
    ClosePanel,
    ToastShown(String),
    ToastDismissed(usize),
    TrayCommand(TrayCommand),
    // Task 21 additions (shell plumbing):
    /// First-run "Choose Steam folder" button: runs the folder picker.
    ChooseSteamFolderRequested,
    /// The user asked to close the window (with `exit_on_close_request`
    /// off, iced reports this instead of closing so close-to-tray can
    /// hide instead of quitting).
    WindowCloseRequested(window::Id),
    /// Periodic tray-event drain tick (only subscribed with a tray).
    TrayPoll,
}

/// Whether closing the window should hide to the tray instead of
/// quitting: the `close_to_tray` setting (default ON, read by the
/// caller via `get_bool(key, true)` like Python's `_setting_default_on`)
/// plus an existing tray to restore from, and not already quitting.
pub fn close_hides_to_tray(
    close_to_tray_setting: bool,
    has_tray: bool,
    quit_requested: bool,
) -> bool {
    close_to_tray_setting && has_tray && !quit_requested
}

/// The iced application state. Later tasks add fields (search, provider
/// flow, panels…) — additions only.
pub struct App {
    pub screen: Screen,
    pub panel: Panel,
    pub settings: Settings,
    pub steam_path: Option<PathBuf>,
    pub toasts: Vec<Toast>,
    /// Bundled store metadata, loaded once at startup (`Metadata::load`
    /// re-parses ~24 MB of embedded gz; never load it per screen).
    // Consumed by the screen tasks (22+) from App state.
    #[allow(dead_code)]
    pub metadata: Arc<Metadata>,
    /// Manifest preserver watcher handle, started by the startup jobs
    /// in a later task; dropped on quit to release the watcher.
    pub preserver: Option<PreserverHandle>,
    /// System-tray icon, created on `WindowOpened`.
    pub tray: Option<Tray>,
    pub window_id: Option<window::Id>,
    pub window_visible: bool,
    /// Set when the app should exit (first-run cancel, tray Quit, or a
    /// close that is not hiding to tray). Mirrors Python's `sys.exit(0)`
    /// / `app.quit()` paths; the returned `iced::exit` task does the
    /// actual termination.
    pub quit_requested: bool,
    /// First-run warning for an invalid folder pick.
    pub first_run_error: Option<String>,
    /// A folder-picker task is in flight. Python's modal `QFileDialog`
    /// loop cannot stack dialogs; this guard keeps a double-clicked
    /// "Choose Steam folder" button from doing the same here. Set when
    /// the picker spawns, cleared when its choice comes back.
    pub picker_open: bool,
}

impl App {
    /// Production construction: loads the bundled metadata once from
    /// `data_dir`. `steam_path` is the already-resolved result of
    /// `steam_path::find` (saved setting, then registry).
    pub fn new(settings: Settings, steam_path: Option<PathBuf>, data_dir: &Path) -> Self {
        let metadata = Arc::new(Metadata::load(data_dir));
        Self::from_parts(settings, steam_path, metadata)
    }

    /// Test construction: same state transitions as [`App::new`] but with
    /// an empty metadata set (loading the real seeds takes seconds) and
    /// an explicitly supplied resolved Steam path, so tests never touch
    /// the registry.
    #[allow(dead_code)]
    pub fn with_settings_for_test(settings: Settings, steam_path: Option<PathBuf>) -> Self {
        Self::from_parts(settings, steam_path, Arc::new(Metadata::default()))
    }

    fn from_parts(
        settings: Settings,
        steam_path: Option<PathBuf>,
        metadata: Arc<Metadata>,
    ) -> Self {
        let screen = if steam_path.is_some() {
            Screen::Home
        } else {
            Screen::FirstRun
        };
        Self {
            screen,
            panel: Panel::None,
            settings,
            steam_path,
            toasts: Vec::new(),
            metadata,
            preserver: None,
            tray: None,
            window_id: None,
            window_visible: true,
            quit_requested: false,
            first_run_error: None,
            picker_open: false,
        }
    }

    /// Boot state for the running app: settings from the exe directory
    /// (Python's `sff_data_dir()`), then Steam discovery.
    pub fn boot() -> Self {
        let dir = data_dir();
        let settings = Settings::load(&dir);
        let resolved = steam_path::find(&settings);
        Self::new(settings, resolved, &dir)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(id) => {
                self.window_id = Some(id);
                self.window_visible = true;
                if self.tray.is_none() {
                    match Tray::new() {
                        Ok(tray) => self.tray = Some(tray),
                        Err(err) => {
                            tracing::warn!("system tray unavailable: {err}");
                        }
                    }
                }
                // Startup jobs (preserver start, updates, probes…) hook
                // in here in a later task.
                Task::none()
            }
            Message::ChooseSteamFolderRequested => {
                if self.picker_open {
                    Task::none()
                } else {
                    self.picker_open = true;
                    Task::perform(pick_steam_folder(), Message::SteamPathChosen)
                }
            }
            Message::SteamPathChosen(None) => {
                self.picker_open = false;
                self.request_quit()
            }
            Message::SteamPathChosen(Some(path)) => {
                self.picker_open = false;
                if steam_path::validate(&path) {
                    // Python persists `path.resolve()`; canonicalize the
                    // same way (falling back to the raw pick) so the
                    // stored setting and `app.steam_path` share one
                    // spelling.
                    let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
                    let rendered = resolved.to_string_lossy().into_owned();
                    self.settings.set_string(keys::STEAM_PATH, &rendered);
                    if let Err(err) = self.settings.save() {
                        tracing::warn!("failed to save Steam path setting: {err}");
                    }
                    self.steam_path = Some(resolved);
                    self.first_run_error = None;
                    self.screen = Screen::Home;
                } else {
                    // Python loops back to the picker with this warning;
                    // the first-run screen already offers the picker.
                    tracing::debug!("Steam path pick rejected: {}", path.display());
                    self.first_run_error = Some(INVALID_STEAM_PATH_WARNING.to_string());
                    self.screen = Screen::FirstRun;
                }
                Task::none()
            }
            Message::OpenPanel(panel) => {
                self.panel = panel;
                Task::none()
            }
            Message::ClosePanel => {
                self.panel = Panel::None;
                Task::none()
            }
            Message::ToastShown(text) => {
                self.toasts.push(Toast { text });
                Task::none()
            }
            Message::ToastDismissed(index) => {
                if index < self.toasts.len() {
                    self.toasts.remove(index);
                }
                Task::none()
            }
            Message::TrayCommand(command) => self.handle_tray_command(command),
            Message::WindowCloseRequested(id) => {
                self.window_id = Some(id);
                let hide = close_hides_to_tray(
                    self.settings.get_bool(keys::CLOSE_TO_TRAY, true),
                    self.tray.is_some(),
                    self.quit_requested,
                );
                if hide {
                    self.hide_window(id)
                } else {
                    self.request_quit()
                }
            }
            Message::TrayPoll => {
                let commands = self
                    .tray
                    .as_ref()
                    .map(|tray| tray.poll())
                    .unwrap_or_default();
                let mut task = Task::none();
                for command in commands {
                    let step = self.handle_tray_command(command);
                    task = task.chain(step);
                }
                task
            }
        }
    }

    fn handle_tray_command(&mut self, command: TrayCommand) -> Task<Message> {
        match command {
            TrayCommand::Show => self.show_window(),
            TrayCommand::Hide => match self.window_id {
                Some(id) => self.hide_window(id),
                None => Task::none(),
            },
            TrayCommand::Quit => self.request_quit(),
        }
    }

    /// Quit the app: release the preserver watcher (dropping the handle
    /// joins its thread) and exit, mirroring Python's quit paths.
    fn request_quit(&mut self) -> Task<Message> {
        self.quit_requested = true;
        self.preserver = None;
        iced::exit()
    }

    fn hide_window(&mut self, id: window::Id) -> Task<Message> {
        self.window_visible = false;
        window::set_mode(id, window::Mode::Hidden)
    }

    fn show_window(&mut self) -> Task<Message> {
        match self.window_id {
            Some(id) => {
                self.window_visible = true;
                let show: Task<Message> = window::set_mode(id, window::Mode::Windowed);
                show.then(move |_| window::gain_focus(id))
            }
            None => Task::none(),
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            window::open_events().map(Message::WindowOpened),
            window::close_requests().map(Message::WindowCloseRequested),
        ];
        if self.tray.is_some() {
            subscriptions.push(iced::time::every(TRAY_POLL_INTERVAL).map(|_| Message::TrayPoll));
        }
        Subscription::batch(subscriptions)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let p = theme::palette();
        let body: Element<'_, Message> = match self.screen {
            Screen::FirstRun => {
                let mut column = column![
                    text("NeoMidra").size(34).color(p.fg),
                    text("Steam installation path could not be found. Please select the folder that contains steam.exe.")
                        .color(p.muted),
                ]
                .spacing(16)
                .align_x(iced::Alignment::Center);
                if let Some(error) = &self.first_run_error {
                    column = column.push(text(error.clone()).color(p.danger));
                }
                column = column.push(
                    button(text("Choose Steam folder"))
                        .on_press(Message::ChooseSteamFolderRequested),
                );
                container(column)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into()
            }
            Screen::Home | Screen::ProviderFlow => {
                // Scaffold placeholder (wordmark only); later tasks
                // build the real home/provider screens here.
                container(text("NeoMidra").size(34).color(p.fg))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into()
            }
        };

        let mut main_column = column![body].width(Length::Fill).height(Length::Fill);
        if !self.toasts.is_empty() {
            let mut toasts = column![].spacing(8).align_x(iced::Alignment::Center);
            for (index, toast) in self.toasts.iter().enumerate() {
                toasts = toasts.push(
                    container(
                        column![
                            text(toast.text.clone()).color(p.fg),
                            button("Dismiss").on_press(Message::ToastDismissed(index)),
                        ]
                        .spacing(8),
                    )
                    .padding(12)
                    .style(move |_theme: &iced::Theme| container::Style {
                        background: Some(iced::Background::Color(p.surface)),
                        border: iced::Border {
                            color: p.border,
                            width: 1.0,
                            radius: 10.0.into(),
                        },
                        ..container::Style::default()
                    }),
                );
            }
            main_column = main_column.push(toasts);
        }
        if self.panel != Panel::None {
            // Scaffold placeholder; panel bodies land in later tasks.
            main_column = main_column.push(
                container(
                    column![
                        text(panel_title(self.panel)).size(22).color(p.fg),
                        button("Close").on_press(Message::ClosePanel),
                    ]
                    .spacing(12)
                    .align_x(iced::Alignment::Center),
                )
                .padding(16)
                .style(move |_theme: &iced::Theme| container::Style {
                    background: Some(iced::Background::Color(p.surface)),
                    border: iced::Border {
                        color: p.border,
                        width: 1.0,
                        radius: 12.0.into(),
                    },
                    ..container::Style::default()
                }),
            );
        }

        container(main_column)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(p.bg)),
                ..container::Style::default()
            })
            .into()
    }
}

fn panel_title(panel: Panel) -> &'static str {
    match panel {
        Panel::None => "",
        Panel::Settings => "Settings",
        Panel::Library => "Library",
        Panel::Fixes => "Fixes",
        Panel::Lumacore => "Install LumaCore",
        Panel::KeyGuide => "Key guide",
    }
}

/// Blocking folder picker on a task-worker thread (the dialog pumps its
/// own native messages), titled like Python's `getExistingDirectory`.
async fn pick_steam_folder() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Select Steam folder (contains steam.exe)")
        .pick_folder()
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomidra_core::settings::{Settings, keys};
    use std::path::Path;
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();

    // `Settings::load` touches the secret store (OS keyring); swap in
    // keyring's in-memory mock so tests never touch the real credential
    // manager, mirroring the core crate tests.
    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        });
    }

    fn test_settings(dir: &Path) -> Settings {
        force_mock_keyring();
        Settings::load(dir)
    }

    fn valid_steam_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("steamapps")).unwrap();
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    #[test]
    fn missing_steam_path_shows_first_run() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        // Stale saved path: no steamapps folder under it.
        settings.set_string(
            keys::STEAM_PATH,
            data_dir.path().join("stale").to_str().unwrap(),
        );

        // `with_settings_for_test` takes the already-resolved Steam path
        // (`None` = `steam_path::find` found nothing valid, registry
        // included), so this is deterministic in any test environment.
        let mut app = App::with_settings_for_test(settings, None);
        assert_eq!(app.screen, Screen::FirstRun);
        // Test construction carries an empty (unloaded) metadata set;
        // production `App::new` loads the embedded seeds once instead.
        assert_eq!(app.metadata.app_name(400), None);
        // The first-run view builds without panicking.
        drop(app.view());

        let _task = app.update(Message::SteamPathChosen(Some(valid_path.clone())));
        assert_eq!(app.screen, Screen::Home);
        // The pick is canonicalized before persisting (Python
        // `path.resolve()`), and app state shares that spelling.
        let canonical = valid_path.canonicalize().unwrap();
        assert_eq!(app.steam_path, Some(canonical.clone()));
        assert_eq!(app.settings.steam_path(), Some(canonical));

        // Cancelling the folder pick mirrors Python's `sys.exit(0)`.
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), None);
        let _task = app.update(Message::SteamPathChosen(None));
        assert!(app.quit_requested);
    }

    #[test]
    fn invalid_steam_pick_stays_on_first_run_with_warning() {
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), None);
        let not_steam = data_dir.path().join("somewhere-else");
        std::fs::create_dir(&not_steam).unwrap();

        let _task = app.update(Message::SteamPathChosen(Some(not_steam)));

        assert_eq!(app.screen, Screen::FirstRun);
        assert_eq!(
            app.first_run_error.as_deref(),
            Some(
                "Invalid path — The selected folder does not appear to be a Steam installation (no steamapps folder)."
            )
        );
        assert!(!app.quit_requested);
    }

    #[test]
    fn picker_guard_blocks_second_press_and_clears_on_choice() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), None);
        assert!(!app.picker_open);

        // First press spawns the picker task (dropped unexecuted here —
        // rfd's native dialog can't run in tests) and arms the guard.
        let _task = app.update(Message::ChooseSteamFolderRequested);
        assert!(app.picker_open);

        // A second press while the picker is open is ignored — the
        // guard stays armed and no second dialog task is spawned.
        let _task = app.update(Message::ChooseSteamFolderRequested);
        assert!(app.picker_open);

        // The choice coming back clears the guard (valid pick here).
        let _task = app.update(Message::SteamPathChosen(Some(valid_path)));
        assert!(!app.picker_open);
        assert_eq!(app.screen, Screen::Home);

        // Cancel also clears it (before the quit takes effect).
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), None);
        let _task = app.update(Message::ChooseSteamFolderRequested);
        assert!(app.picker_open);
        let _task = app.update(Message::SteamPathChosen(None));
        assert!(!app.picker_open);
        assert!(app.quit_requested);
    }

    #[test]
    fn window_opened_carries_its_id_into_state() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), Some(valid_path));

        let id = iced::window::Id::unique();
        let _task = app.update(Message::WindowOpened(id));
        // The id from `open_events()` lands in state directly, so tray
        // show/hide can target the window from the first frame.
        assert_eq!(app.window_id, Some(id));
        assert!(app.window_visible);
    }

    #[test]
    fn panels_and_toasts_update_state() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), Some(valid_path));
        assert_eq!(app.screen, Screen::Home);
        assert_eq!(app.panel, Panel::None);

        for panel in [
            Panel::Settings,
            Panel::Library,
            Panel::Fixes,
            Panel::Lumacore,
            Panel::KeyGuide,
        ] {
            let _task = app.update(Message::OpenPanel(panel));
            assert_eq!(app.panel, panel);
        }

        let _task = app.update(Message::ClosePanel);
        assert_eq!(app.panel, Panel::None);

        let _task = app.update(Message::ToastShown("saved".to_string()));
        let _task = app.update(Message::ToastShown("second".to_string()));
        assert_eq!(app.toasts.len(), 2);
        assert_eq!(app.toasts[0].text, "saved");

        let _task = app.update(Message::ToastDismissed(0));
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].text, "second");

        // Out-of-range dismissal is a no-op.
        let _task = app.update(Message::ToastDismissed(99));
        assert_eq!(app.toasts.len(), 1);
    }

    #[test]
    fn scaffold_views_build_for_every_screen_and_panel() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), Some(valid_path));

        // Home placeholder, provider-flow placeholder, and the panel and
        // toast overlays all build (later tasks replace the bodies).
        drop(app.view());
        app.screen = Screen::ProviderFlow;
        drop(app.view());
        app.screen = Screen::Home;
        let _task = app.update(Message::ToastShown("hello".to_string()));
        for panel in [
            Panel::Settings,
            Panel::Library,
            Panel::Fixes,
            Panel::Lumacore,
            Panel::KeyGuide,
        ] {
            let _task = app.update(Message::OpenPanel(panel));
            drop(app.view());
        }
    }

    #[test]
    fn close_to_tray_decision_matches_python_defaults() {
        // Close hides only when the (default-ON) setting allows it, a tray
        // exists to restore from, and we are not already quitting.
        assert!(close_hides_to_tray(true, true, false));
        assert!(!close_hides_to_tray(false, true, false));
        assert!(!close_hides_to_tray(true, false, false));
        assert!(!close_hides_to_tray(true, true, true));
    }

    #[test]
    fn window_close_quits_when_close_to_tray_disabled() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        settings.set_bool(keys::CLOSE_TO_TRAY, false);
        let mut app = App::with_settings_for_test(settings, Some(valid_path));

        let _task = app.update(Message::WindowCloseRequested(iced::window::Id::unique()));
        assert!(app.quit_requested);
    }

    #[test]
    fn tray_quit_requests_exit() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        settings.set_bool(keys::CLOSE_TO_TRAY, true);
        let mut app = App::with_settings_for_test(settings, Some(valid_path));

        let _task = app.update(Message::TrayCommand(crate::tray::TrayCommand::Quit));
        assert!(app.quit_requested);
        // The preserver slot is released on quit (handle drop stops it).
        assert!(app.preserver.is_none());
    }
}
