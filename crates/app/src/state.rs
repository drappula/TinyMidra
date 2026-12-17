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

use crate::screens::fixes::{self as fixes_screen, FixesState};
use crate::screens::home;
use crate::screens::key_guide::{self, GuideState};
use crate::screens::library::{self as library_screen, LibraryState};
use crate::screens::lumacore_gate::{self as lumacore_gate_screen, LumacoreGateState};
use crate::screens::provider_flow::{self, ProviderFlowState};
use crate::screens::settings_screen::{self, PendingKeyCheck, SettingsPanelState};
use crate::startup::{self, PendingClose, UpdateNotice};
use crate::theme;
use crate::tray::{Tray, TrayCommand};
use iced::widget::image::Handle;
use iced::widget::{Space, button, column, container, mouse_area, row, stack, text};
use iced::{Alignment, Color, Element, Length, Padding, Subscription, Task, window};
use neomidra_core::fixes::{FixGameRow, FixStage};
use neomidra_core::library::{InstalledInfo, Reason};
use neomidra_core::lumacore::LcStatus;
use neomidra_core::preserver::PreserverHandle;
use neomidra_core::remove::RemoveMode;
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_core::steam_path;
use neomidra_providers::datasets::Metadata;
use neomidra_providers::install::InstallStep;
use neomidra_providers::probe::ProbeOutcome;
use neomidra_providers::steam_search::SearchResult;
use neomidra_providers::{Availability, KeyVerdict, ProviderError, ProviderKind};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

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
// `KeyGuide` carries its provider kind from every entry point
// (settings rows, provider-flow choices) so the right guide renders.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    None,
    Settings,
    Library,
    Fixes,
    Lumacore,
    KeyGuide(ProviderKind),
}

/// Top-level screens. `ProviderFlow` hosts the Task 22 remove pages
/// and the Task 23 add-game cascade.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    FirstRun,
    Home,
    ProviderFlow,
}

/// A transient in-app notice (toast). Later tasks push these from task
/// outcomes; the scaffold renders and dismisses them. Toasts expire
/// after 4s like the JS `showToast` (`components.js`), drained by
/// the always-on activation poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
    pub shown_at: Instant,
}

/// Payload wrapper for [`Message::DatasetsRefreshed`]: `Metadata`
/// has no `Debug` (and dumping its maps would be useless noise), so
/// the wrapper's manual `Debug` prints a placeholder.
#[derive(Clone)]
pub(crate) struct MetadataSwap(pub Arc<Metadata>);

impl fmt::Debug for MetadataSwap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetadataSwap(..)")
    }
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
    // Task 22 additions (home/search screen):
    /// The search box text changed; arms the 120 ms debounce task.
    SearchQueryChanged(String),
    /// A debounce sleep elapsed, tagged with the search generation
    /// (incremented per keystroke) and the query it was armed for;
    /// stale generations/tags are ignored. The generation extends
    /// the brief's `(String)` shape per the fix-round-1 ruling: one
    /// counter tags debounce, finish, and timeout alike, mirroring
    /// Python clearing both timers on every new search.
    SearchDebounceElapsed(u64, String),
    /// A search finished, tagged with its generation and (trimmed)
    /// query.
    SearchFinished(u64, String, Vec<SearchResult>),
    /// The 30 s search deadline elapsed for the tagged generation.
    SearchTimedOut(u64, String),
    /// A cover fetch finished for an app id (`Err` = chain exhausted,
    /// the row hides the image).
    CoverLoaded(String, Result<Vec<u8>, ()>),
    /// A search result row was clicked; opens the provider flow.
    ResultClicked(SearchResult),
    /// The row's Remove button was clicked (carries the app id).
    RemoveFromSearch(String),
    /// A remove mode was chosen on the mode page.
    RemoveModeChosen(RemoveMode),
    /// The remove confirmation was accepted.
    RemoveConfirmed,
    /// Cancel: confirm page returns to the mode page; mode page
    /// leaves the flow (mirrors `showRemoveConfirm`/`showRemovePage`).
    RemoveCancelled,
    /// Task 22 addition beyond the brief: the `installed_games_for`
    /// refresh task finished (`refreshInstalledGames` in `simple.js`
    /// needs a completion message of its own).
    InstalledLoaded(HashMap<String, InstalledInfo>),
    /// Task 22 addition beyond the brief: the fire-and-forget delete
    /// task finished (mirrors the bridge call returning in Python).
    RemoveFinished,
    /// Task 22 addition beyond the brief: Esc pressed — closes the
    /// dropdown, steps back in the remove flow, or closes a panel,
    /// in that order (the `simple.js` keydown chain).
    EscapePressed,
    /// Task 22 addition beyond the brief: open a URL in the browser
    /// (the Discord corner button).
    OpenUrl(String),
    // Fix-round-1 additions:
    /// The window was resized; drives the title clamp and the
    /// dropdown height cap from the live window size.
    WindowResized(iced::Size),
    /// The remove-flow head Back button (and Esc on the flow):
    /// closes the whole flow, unlike `RemoveCancelled`'s staging.
    RemoveBack,
    /// Tab moved keyboard focus forward (focus-visible ring).
    FocusNext,
    /// Shift+Tab moved keyboard focus backward.
    FocusPrevious,
    /// Enter/Space pressed; activates the ringed element when the
    /// search input does not own the keyboard.
    ActivateFocused,
    /// Sink for focus-operation tasks (they run as side effects and
    /// normally never yield a value).
    FocusOperationDone,
    /// A frame tick while an animation runs (spinner rotation,
    /// fade/slide transitions): exists only to drive redraws; the
    /// handler is a no-op and views read the clock directly.
    FrameTick,
    /// A wheel event captured over a scrollable (by its
    /// `mouse_area` wrapper): add this pixel delta (already
    /// sign-converted) to the scrollable's pending smooth-scroll
    /// delta, to be applied by the FrameTick easing.
    ScrollPending(String, f32),
    /// A scrollable's latest native bounds: (id, offset.y, max y).
    /// Only used to clamp pending deltas at the content edges.
    ScrollBounds(String, f32, f32),
    /// The search input gained/lost real widget focus.
    SearchInputFocusChanged(bool),
    /// The pointer entered/left a search result row (`Some` =
    /// entered that app id's row): drives the full-row hover wash.
    ResultHoverChanged(Option<String>),
    /// The pointer entered/left a provider-choice row (`Some` =
    /// entered that provider's row): drives its hover wash.
    ProviderChoiceHoverChanged(Option<ProviderKind>),
    // Task 23 additions (provider-flow cascade):
    /// A search result was handed off to the provider flow
    /// (`beginProviderFlow` in `simple.js`).
    ProviderStarted(SearchResult),
    /// Advance to the next provider in the chain (`advanceProvider`:
    /// the key prompt's Skip and the not-found page's Try button).
    ProviderNext,
    /// The DRM warning's Continue button (`showDrmWarning` →
    /// `runNextProvider`, without advancing the chain).
    ProviderContinue,
    /// A ranked provider choice was picked (`showProviderChoices`
    /// row select).
    ProviderChosen(ProviderKind),
    /// The key prompt's text changed (the flow keeps the draft).
    ProviderKeyInputChanged(String),
    /// The key prompt's Save & search button (`showKeyPrompt`).
    ProviderKeySaved(String),
    /// The key prompt input gained/lost real widget focus.
    ProviderKeyInputFocusChanged(bool),
    /// The spawned `add_game` task finished for a provider.
    AddGameFinished(ProviderKind, Result<(), ProviderError>),
    /// A provider availability check landed, tagged with the app id
    /// it was kicked for (`simple_check_ryuu`/`simple_check_hubcap`).
    AvailabilityReady(ProviderKind, String, Availability),
    /// One install phase completed (`InstallStep` from the install).
    InstallProgress(InstallStep),
    /// The flow head Back button (and Esc): pops the flow's screen
    /// stack, or closes the flow when the stack is empty
    /// (`goBackScreen`).
    ProviderBack,
    /// A Cancel/Close button: closes the whole flow
    /// (`closeProviderFlow`).
    ProviderCancel,
    /// The ready screen's Open Steam button.
    OpenSteamInstall,
    // Task 24 additions (settings panel + key guide). The brief's
    // `ProviderKeySaved(ProviderKind, String)` is named
    // `SettingsKeySaved` here: Task 23's `ProviderKeySaved(String)`
    // already owns the provider-flow key prompt under that name.
    /// A Behaviour toggle row was clicked (whole row; carries the
    /// setting key from `toggle_defs`).
    ToggleFlipped(&'static str),
    /// A settings key input's text changed (per-provider draft).
    SettingsKeyInputChanged(ProviderKind, String),
    /// A settings key input gained/lost real widget focus.
    SettingsKeyInputFocusChanged(ProviderKind, bool),
    /// A settings panel Save key button: starts the `check_key`
    /// task; the key persists only on an `Ok` verdict.
    SettingsKeySaved(ProviderKind, String),
    /// A settings panel Remove button for a provider key.
    ProviderKeyRemoved(ProviderKind),
    /// A `check_key` task finished for a provider.
    KeyCheckFinished(ProviderKind, KeyVerdict),
    /// Open the Get-key wizard for a provider (`openKeyGuide`).
    OpenKeyGuide(ProviderKind),
    /// The wizard's Next button / step forward.
    GuideNext,
    /// The wizard's head Back button: step back, or close at step 0.
    GuideBack,
    /// The wizard's final-step key input text changed.
    GuideInputChanged(String),
    /// The wizard's key input gained/lost real widget focus.
    GuideInputFocusChanged(bool),
    /// The wizard's Check/Done button (checks, then Done saves).
    GuideCheckPressed,
    // Task 25 additions (library panel). Three variants beyond the
    // brief's list, mirroring Python's task callbacks: the toggle
    // failure needs its own message (busy-clear + toast, no flip), the
    // remove task needs a finish to trigger the reload (`onTask`'s
    // delete_game branch), and the Cancel buttons on the prompt /
    // remove pages need a handler (confirm Cancel stages back to the
    // mode page; the others return to the list).
    /// The Library corner button: open the panel and (re)load the list
    /// (`LibraryUI.open` in `library_simple.js`).
    LibraryOpened,
    /// A `list_games` scan finished, tagged with the library
    /// generation captured when the scan was spawned; stale landings
    /// (panel closed/reopened meanwhile) are dropped, mirroring the
    /// search generation pattern. Replaces the loading rows.
    LibraryLoaded(u64, Vec<neomidra_core::library::LibraryGame>),
    /// A row's Play button (`steam://rungameid/{id}`).
    PlayGame(String),
    /// A row's Install button (`steam://install/{id}`).
    InstallInSteam(String),
    /// A row's Online Fix button: prompts first when Steam is running,
    /// toggles directly otherwise.
    OnlineFixClicked(String),
    /// The Steam-close prompt's confirm button: back to the list, then
    /// the toggle task closes Steam and flips the flag.
    OnlineFixSteamCloseConfirmed(String),
    /// The toggle task finished: flip just that row from `enabled`.
    OnlineFixToggled(String, bool),
    /// The toggle task failed: clear busy, keep the row, toast why.
    OnlineFixToggleFailed(String, String),
    /// A row's trash button: open the remove mode page.
    RemoveFromLibrary(String),
    /// A remove mode was picked on the mode page.
    RemoveModePicked(RemoveMode),
    /// The remove confirmation was accepted.
    RemoveFromLibraryConfirmed,
    /// Cancel on the prompt / remove pages: confirm returns to the
    /// mode page, every other cancel returns to the list.
    LibraryCancelPressed,
    /// The library delete task finished (reloads when the pending game
    /// matches, like `onTask`'s delete_game branch).
    LibraryRemoveFinished(u64, String, Result<String, String>),
    // Task 26 additions (fixes panel). An empty `FixFileSupplied`
    // path is the picker-cancelled case (the brief's variant carries
    // no Option); the handler treats it as a no-op. Fix round 1:
    // the variant also carries the `fixes_generation` captured when
    // the picker was opened, so a stale picker result (panel
    // closed/reopened, or Back + a new flow meanwhile) is dropped
    // instead of feeding the wrong flow.
    /// The Fixes corner button: open the panel and (re)load the list
    /// (`FixesUI.open` in `fixes.js`).
    FixesOpened,
    /// A `fixes::list_games` scan finished; replaces the loading rows.
    FixesListLoaded(u64, Vec<FixGameRow>),
    /// A list row was clicked; starts that game's apply flow.
    FixGameClicked(String),
    /// One stage of the running apply flow (`fixes_progress`).
    FixStageReceived(FixStage),
    /// The flow's "Download in Steam" button.
    FixOpenSteamClicked,
    /// The ManualDownload stage's "Open download page" button.
    FixOpenPageClicked,
    /// The ManualDownload stage's "I have the file" button: opens
    /// the archive picker.
    FixPickFileClicked,
    /// The archive picker returned a path (empty = cancelled),
    /// tagged with the fixes generation captured at pick time; the
    /// path is forwarded into the core flow's supply channel.
    FixFileSupplied(u64, PathBuf),
    /// The flow's Cancel button: fires the cancellation token.
    FixCancelClicked,
    /// The Done stage's "Start game" button.
    FixStartGameClicked,
    /// Head Back mid-flow, the Done stage's Back button, and the
    /// Error/Cancelled stage's Back to games button (`bindBack` /
    /// `fixes-back` / `fixes-close` in `fixes.js`).
    FixBackToGames,
    // Task 27 additions (LumaCore gate + startup jobs). The brief's
    // `LcInstallFinished(Result<(), LumacoreError>)` carries the
    // error as its display string instead: `LumacoreError::Io` wraps
    // a non-Clone `io::Error`, and `Message` derives `Clone`. The
    // brief's `UpdateNoticeChecked(Option<String>)` carries the
    // parsed `(tag, url)` pair for the same reason (one string
    // cannot name both). `BackgroundTaskDone` and
    // `WindowPositionFetched` are beyond the brief: the
    // fire-and-forget jobs' sink, and the
    // close-time geometry save's position reply.
    /// A LumaCore version check landed (`lc_version_checked`).
    LcStatusChecked(LcStatus),
    /// The gate panel's Install button.
    LcInstallClicked,
    /// One install progress line (`lc_progress`).
    LcProgress(String),
    /// The install task finished (`task_finished{auto_lc_setup}`).
    LcInstallFinished(Result<(), String>),
    /// A FAQ question was clicked (index into `lumacore_gate::FAQ`).
    LcFaqToggled(usize),
    /// The startup provider key probe finished.
    ProbeFinished(Vec<ProbeOutcome>),
    /// The self-update check landed (`Some` = a newer release).
    UpdateNoticeChecked(Option<UpdateNotice>),
    /// The update notice's Dismiss button.
    NoticeDismissed,
    /// Sink for fire-and-forget startup jobs (warmup, prewarm)
    /// whose completion changes nothing.
    BackgroundTaskDone,
    /// The blocking Steam filesystem startup work (migration, dirs,
    /// helper, manifest staging backfill) finished; starts the
    /// manifest preserver now that staging is populated.
    SteamStartupBackgroundDone {
        root: PathBuf,
        manifest_preserve: bool,
    },
    /// The background bundled-metadata load finished; `Some` swaps
    /// `App::metadata`, `None` (load failed) keeps the current
    /// (still empty) metadata.
    DatasetsRefreshed(Option<MetadataSwap>),
    /// The single-instance activation poll (200 ms tick): drains the
    /// named-pipe channel a second launch wrote to, and shows/
    /// focuses the window when signaled — the same tasks as the
    /// tray Show command, so activation works while tray-hidden.
    ActivationPoll,
    /// The close-time `window::position` fetch landed; the geometry
    /// save and the pending hide/quit run from here.
    WindowPositionFetched(Option<iced::Point>),
}

/// One scrollable's smooth-scroll state: `pending` is the
/// not-yet-applied wheel delta (the FrameTick applies a fraction
/// per tick via `scroll_by`), `current`/`max` are the last native
/// bounds, used only to clamp `pending` at the content edges.
#[derive(Clone, Debug, Default)]
pub struct ScrollAnim {
    pub pending: f32,
    pub current: f32,
    pub max: f32,
}

impl ScrollAnim {
    /// Clamp `pending` to the range scrollable from the last
    /// reported bounds (no-op until a report has arrived).
    fn clamp_pending(&mut self) {
        if self.max <= 0.0 && self.current <= 0.0 {
            return;
        }
        let hi = self.max - self.current;
        if hi >= -self.current {
            self.pending = self.pending.clamp(-self.current, hi);
        } else {
            self.pending = 0.0;
        }
    }
}

/// A keyboard-focusable element for the custom focus-visible ring.
/// iced 0.14 buttons expose no focus state in their style status, so
/// the ring is tracked here and rendered from this identity
/// (fix round 1, ruling 2); the search input additionally keeps its
/// real widget focus in sync via focus operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    SearchInput,
    ResultRow(String),
    SearchRemove(String),
    CornerDiscord,
    CornerLibrary,
    CornerFixes,
    CornerSettings,
    RemoveBack,
    RemoveChoice(RemoveMode),
    RemoveYes,
    RemoveCancel,
    PanelClose,
    // Task 23 additions (provider-flow buttons):
    ProviderBack,
    DrmContinue,
    ProviderCancel,
    ProviderChoice(ProviderKind),
    ProviderGetKey(ProviderKind),
    ProviderKeyInput,
    ProviderKeySave,
    ProviderKeySkip,
    NotFoundTry,
    ReadyOpenSteam,
    // Task 24 additions (settings panel + key-guide controls):
    SettingsToggle(&'static str),
    SettingsKeyInput(ProviderKind),
    SettingsKeySave(ProviderKind),
    SettingsKeyRemove(ProviderKind),
    SettingsGetKey(ProviderKind),
    GuideHeaderBack,
    GuideOpen(&'static str),
    GuideKeyInput,
    GuideCheckBtn,
    GuideNextBtn,
    GuideCancelBtn,
    // Task 25 additions (library panel controls):
    LibraryOnlineFix(String),
    LibraryInstall(String),
    LibraryPlay(String),
    LibraryRemove(String),
    LibraryRemoveChoice(RemoveMode),
    LibraryRemoveYes,
    LibraryOnlineFixConfirm,
    LibraryCancel,
    // Task 26 additions (fixes panel controls):
    FixesRow(String),
    FixesDiscord,
    FixesOpenSteam,
    FixesOpenPage,
    FixesPickFile,
    FixesCancel,
    FixesStartGame,
    FixesBackToGames,
    // Task 27 additions (LumaCore gate + update notice):
    LumacoreSetup,
    LumacoreFaq(usize),
    LumacoreInstall,
    LumacoreCancel,
    UpdateNoticeOpen,
    UpdateNoticeDismiss,
}

/// Which network path a search takes first, mirroring the bridge's
/// `_bridge_simple_search` composition: a numeric AppID query tries
/// `resolve_app_id` first (falling back to suggestions when it
/// resolves nothing); anything else goes straight to suggestions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    Resolve,
    Suggestions,
}

/// One step of the remove-from-search flow (Python's
/// `showRemovePage` → `showRemoveConfirm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveStage {
    ModeChoice,
    Confirm(RemoveMode),
}

/// The game being removed from search, captured when its row's
/// Remove button is clicked (Python's `showRemovePage(game,
/// installed)` arguments).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoveFlow {
    pub app_id: String,
    pub name: String,
    pub path: PathBuf,
    pub stage: RemoveStage,
}

/// Home/search screen state. The first six fields are the Task 22
/// brief's; the rest are the dropdown/timeout bookkeeping and
/// remove-flow state the brief's behaviour needs.
#[derive(Clone, Debug, Default)]
pub struct HomeState {
    pub query: String,
    pub results: Vec<SearchResult>,
    pub searching: bool,
    pub installed: HashMap<String, InstalledInfo>,
    pub search_deadline: Option<Instant>,
    pub pending_search_result: Option<SearchResult>,
    /// Whether the results dropdown is shown (`setDropdown` in
    /// `simple.js`); Esc closes it without dropping the results.
    pub dropdown_open: bool,
    /// The 30 s deadline elapsed with no reply; the empty row then
    /// reads "Steam did not respond. Try again." instead of
    /// "No games found.".
    pub timed_out: bool,
    /// An `installed_games_for` refresh is in flight (`_installPending`
    /// in `simple.js`); further refreshes are skipped while set.
    pub installed_pending: bool,
    /// The result row whose click started the provider flow; its
    /// spinner shows while the flow starts.
    pub clicked_app_id: Option<String>,
    /// The path the most recent search start selected (recorded for
    /// tests and diagnostics).
    pub last_search_kind: Option<SearchKind>,
    /// The open remove-from-search flow, if any.
    pub remove: Option<RemoveFlow>,
    /// Per-search generation, incremented on every keystroke (a new
    /// debounce arm); debounce/finish/timeout messages carry the
    /// generation they were spawned with and stale ones are dropped.
    pub search_generation: u64,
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
    /// Bundled store metadata, loaded in the background at startup
    /// and swapped in when ready (starts empty so the first frame
    /// never waits on parsing; never load it per screen).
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
    /// When the window opened; drives the delayed first show (the
    /// window starts hidden so its creation flash is never seen —
    /// see `startup::window_opened` and the `ActivationPoll` arm).
    pub window_opened_at: Option<Instant>,
    /// Whether the delayed first show already happened (separate
    /// from `window_visible` so a later hide-to-tray is not undone
    /// by the poll).
    pub startup_shown: bool,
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
    /// Home/search screen state (Task 22).
    pub home: HomeState,
    /// Fetched store covers by app id (`_installedGames`-style cache
    /// for images); failures are not cached, so the next search for
    /// the same title retries the chain.
    pub covers: HashMap<String, Handle>,
    /// App ids with a cover fetch in flight, so a redraw never spawns
    /// a duplicate fetch for the same row.
    pub covers_pending: HashSet<String>,
    /// Last known window size (resize subscription); drives the
    /// title clamp and dropdown cap. `None` until the first resize
    /// event, which falls back to desktop-width values.
    pub window_size: Option<iced::Size>,
    /// When the current screen/panel transition started; the view
    /// crossfades+slides from it over 300ms (the CSS enter
    /// animations). Set by the `update` wrapper on any
    /// screen/panel change.
    pub screen_anim_at: Option<Instant>,
    /// When the dropdown last opened (or its results landed);
    /// drives the dropdown's 240ms fade/slide-in.
    pub dropdown_anim_at: Option<Instant>,
    /// The search result row under the pointer, if any.
    pub hovered_result: Option<String>,
    /// The provider-choice row under the pointer, if any.
    pub hovered_provider_choice: Option<ProviderKind>,
    /// Per-scrollable smooth-scroll state, keyed by the
    /// scrollable's widget id (see `ScrollPending`): wheel input is
    /// captured by a mouse-area wrapper and eased here instead of
    /// jumping natively (`scroll-behavior: smooth`).
    pub scroll_anims: HashMap<String, ScrollAnim>,
    /// The search input holds real widget focus right now.
    pub search_input_focused: bool,
    /// The keyboard-focus ring target (fix round 1); `None` until
    /// the user tabs.
    pub focus_target: Option<FocusTarget>,
    /// The open add-game provider cascade (Task 23), if any.
    pub provider: Option<ProviderFlowState>,
    /// The key-prompt input holds real widget focus right now (the
    /// provider-flow analogue of `search_input_focused`).
    pub provider_key_focused: bool,
    /// Opens a URL / `steam://` link in the default handler. The
    /// production opener spawns `cmd /C start`; tests substitute a
    /// recorder (Task 23's ready-screen test).
    pub url_opener: Arc<dyn Fn(&str) + Send + Sync>,
    /// Provider-flow generation token (fix round 1): bumped on flow
    /// start and on close, so a spawn stream captured under an older
    /// flow drops its stale completions instead of misattributing
    /// them to the next flow on the same provider.
    pub provider_generation: Arc<AtomicU64>,
    /// Settings panel state (Task 24): provider-key row drafts.
    pub settings_panel: SettingsPanelState,
    /// The open Get-key wizard (Task 24), if any.
    pub key_guide_state: Option<GuideState>,
    /// A provider key awaiting its `check_key` verdict (Task 24).
    pub pending_key_check: Option<PendingKeyCheck>,
    /// Key-check generation token (fix round 2): bumped on every
    /// pending registration and clear, so a stale check stream
    /// captured under an older value drops its verdict at the
    /// stream level instead of persisting the newer pending key —
    /// the same pattern as `provider_generation`, because
    /// `KeyCheckFinished` carries only kind + verdict by design.
    pub key_check_generation: Arc<AtomicU64>,
    /// A settings key input holds real widget focus right now.
    pub settings_key_focused: Option<ProviderKind>,
    /// The key-guide input holds real widget focus right now.
    pub guide_key_focused: bool,
    /// Library panel state (Task 25): loaded rows and the prompt /
    /// remove sub-pages.
    pub library: LibraryState,
    /// Test seam for the Steam-running probe (Task 25): `Some` forces
    /// the probe result so tests never touch the real process table.
    pub steam_running_override: Option<bool>,
    /// Kills every `steam.exe` process before an Online Fix toggle
    /// writes the flag (Task 25); production is
    /// `crate::screens::library::kill_steam_processes`, tests record.
    pub steam_killer: Arc<dyn Fn() + Send + Sync>,
    /// Library generation token (fix-round pattern): bumped on panel
    /// open/close, so an Online Fix toggle stream captured under an
    /// older value drops its late flip/toast instead of landing on a
    /// freshly opened panel (whose reload already re-read the file).
    pub library_generation: Arc<AtomicU64>,
    /// Fixes panel state (Task 26): loaded rows, the active apply
    /// flow and its download bookkeeping.
    pub fixes: FixesState,
    /// Fixes generation token (Task 23 pattern): bumped on panel
    /// open/close and on leaving a flow via Back, so a spawn stream
    /// captured under an older value drops its stale stage events
    /// instead of landing on a freshly opened panel or list.
    pub fixes_generation: Arc<AtomicU64>,
    /// LumaCore gate + panel state (Task 27).
    pub lumacore: LumacoreGateState,
    /// The path-independent startup jobs have been spawned (once).
    pub startup_started: bool,
    /// The Steam-dependent startup jobs have run (once the path is
    /// known; deferred past first-run otherwise).
    pub steam_startup_done: bool,
    /// Bounded tray-creation retries spent after the initial attempt
    /// (Task 27; Python retries 3 s × 5 min).
    pub tray_retry_attempts: u32,
    /// `TrayPoll` ticks since the last tray-creation retry.
    pub tray_polls_since_attempt: u32,
    /// A close (hide/quit) waiting on its geometry position fetch.
    pub pending_close: Option<PendingClose>,
}

impl App {
    /// Production construction: metadata is the packed embedded base
    /// (zero-cost static lookups from the first frame); writable-cache
    /// overlays land later via the background task at `WindowOpened`
    /// (see `startup.rs`). `steam_path` is the already-resolved result
    /// of `steam_path::find` (saved setting, then registry).
    pub fn new(settings: Settings, steam_path: Option<PathBuf>) -> Self {
        Self::from_parts(settings, steam_path, Arc::new(Metadata::embedded()))
    }

    /// Test construction: same state transitions as [`App::new`] but with
    /// an empty metadata set (deterministic misses; production answers
    /// embedded lookups immediately) and an explicitly supplied
    /// resolved Steam path, so tests never touch the registry.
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
            window_opened_at: None,
            startup_shown: false,
            quit_requested: false,
            first_run_error: None,
            picker_open: false,
            home: HomeState::default(),
            covers: HashMap::new(),
            covers_pending: HashSet::new(),
            window_size: None,
            screen_anim_at: None,
            dropdown_anim_at: None,
            hovered_result: None,
            hovered_provider_choice: None,
            scroll_anims: HashMap::new(),
            search_input_focused: false,
            focus_target: None,
            provider: None,
            provider_key_focused: false,
            url_opener: default_url_opener(),
            provider_generation: Arc::new(AtomicU64::new(0)),
            settings_panel: SettingsPanelState::default(),
            key_guide_state: None,
            pending_key_check: None,
            key_check_generation: Arc::new(AtomicU64::new(0)),
            settings_key_focused: None,
            guide_key_focused: false,
            library: LibraryState::default(),
            steam_running_override: None,
            steam_killer: Arc::new(library_screen::kill_steam_processes),
            library_generation: Arc::new(AtomicU64::new(0)),
            fixes: FixesState::default(),
            fixes_generation: Arc::new(AtomicU64::new(0)),
            lumacore: LumacoreGateState::default(),
            startup_started: false,
            steam_startup_done: false,
            tray_retry_attempts: 0,
            tray_polls_since_attempt: 0,
            pending_close: None,
        }
    }

    /// Boot state for the running app: settings from the exe directory
    /// (Python's `sff_data_dir()`), then Steam discovery.
    pub fn boot() -> Self {
        let dir = data_dir();
        let settings = Settings::load(&dir);
        let resolved = steam_path::find(&settings);
        Self::new(settings, resolved)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let before = (
            self.screen,
            self.panel,
            self.home.dropdown_open,
            self.home.searching,
        );
        let task = self.update_inner(message);
        // Animation triggers (the CSS enter animations key off
        // these transitions): a screen/panel swap crossfades, the
        // dropdown opening or its results landing fades/slides in.
        let now = Instant::now();
        if (self.screen, self.panel) != (before.0, before.1) {
            self.screen_anim_at = Some(now);
        }
        if self.home.dropdown_open && (!before.2 || (before.3 && !self.home.searching)) {
            self.dropdown_anim_at = Some(now);
        }
        task
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(id) => startup::window_opened(self, id),
            Message::ChooseSteamFolderRequested => {
                if self.picker_open {
                    Task::none()
                } else {
                    self.picker_open = true;
                    Task::perform(pick_steam_folder(), Message::SteamPathChosen)
                }
            }
            Message::SteamPathChosen(None) => {
                tracing::debug!("first-run: Steam folder pick cancelled; quitting");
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
                    let resolved = match path.canonicalize() {
                        Ok(resolved) => resolved,
                        Err(err) => {
                            tracing::debug!(
                                "first-run: could not canonicalize picked Steam path {} ({err}); using it as picked",
                                path.display()
                            );
                            path.clone()
                        }
                    };
                    let rendered = resolved.to_string_lossy().into_owned();
                    self.settings.set_string(keys::STEAM_PATH, &rendered);
                    if let Err(err) = self.settings.save() {
                        tracing::warn!("failed to save Steam path setting: {err}");
                    }
                    self.steam_path = Some(resolved);
                    self.first_run_error = None;
                    self.screen = Screen::Home;
                    // The Steam-dependent startup jobs (migration,
                    // preserver, LumaCore check, prewarm) that could
                    // not run at WindowOpened (no path yet) run now.
                    return startup::steam_ready_jobs(self);
                } else {
                    // Python loops back to the picker with this warning;
                    // the first-run screen already offers the picker.
                    tracing::debug!("Steam path pick rejected: {}", path.display());
                    self.first_run_error = Some(INVALID_STEAM_PATH_WARNING.to_string());
                    self.screen = Screen::FirstRun;
                }
                Task::none()
            }
            Message::OpenPanel(Panel::KeyGuide(kind)) => key_guide::open_guide(self, kind),
            Message::OpenPanel(Panel::Library) => library_screen::opened(self),
            Message::OpenPanel(Panel::Fixes) => fixes_screen::opened(self),
            Message::OpenPanel(panel) => {
                self.panel = panel;
                Task::none()
            }
            Message::ClosePanel => {
                self.panel = Panel::None;
                self.key_guide_state = None;
                self.guide_key_focused = false;
                self.settings_key_focused = None;
                // Closing a panel abandons its in-flight key check.
                settings_screen::clear_pending_check(self);
                library_screen::panel_closed(self);
                fixes_screen::panel_closed(self);
                Task::none()
            }
            Message::ToastShown(text) => {
                self.toasts.push(Toast {
                    text,
                    shown_at: Instant::now(),
                });
                Task::none()
            }
            Message::ToastDismissed(index) => {
                if index < self.toasts.len() {
                    self.toasts.remove(index);
                }
                Task::none()
            }
            Message::TrayCommand(command) => self.handle_tray_command(command),
            Message::WindowCloseRequested(id) => startup::close_requested(self, id),
            Message::TrayPoll => startup::tray_poll(self),
            // Task 22 additions: home/search handling lives in
            // `screens::home`; these arms only route.
            Message::SearchQueryChanged(value) => home::query_changed(self, value),
            Message::SearchDebounceElapsed(generation, tag) => {
                home::debounce_elapsed(self, generation, tag)
            }
            Message::SearchFinished(generation, tag, results) => {
                home::search_finished(self, generation, tag, results)
            }
            Message::SearchTimedOut(generation, tag) => {
                home::search_timed_out(self, generation, tag)
            }
            Message::CoverLoaded(app_id, result) => home::cover_loaded(self, app_id, result),
            Message::ResultClicked(result) => home::result_clicked(self, result),
            Message::RemoveFromSearch(app_id) => home::remove_from_search(self, app_id),
            Message::RemoveModeChosen(mode) => home::remove_mode_chosen(self, mode),
            Message::RemoveConfirmed => home::remove_confirmed(self),
            Message::RemoveCancelled => home::remove_cancelled(self),
            Message::InstalledLoaded(map) => home::installed_loaded(self, map),
            Message::RemoveFinished => Task::none(),
            Message::EscapePressed => home::escape_pressed(self),
            Message::OpenUrl(url) => home::open_url(&url),
            Message::WindowResized(size) => {
                self.window_size = Some(size);
                Task::none()
            }
            Message::RemoveBack => home::remove_back(self),
            Message::FocusNext => home::focus_step(self, true),
            Message::FocusPrevious => home::focus_step(self, false),
            Message::ActivateFocused => home::activate_focused(self),
            Message::FocusOperationDone => Task::none(),
            Message::FrameTick => {
                // Drive smooth-scroll animations: apply a fraction
                // of each pending wheel delta per tick (`scroll_by`
                // is relative; the widget clamps at the bounds and
                // `clamp_pending` stops a fling past the end from
                // fighting the edge). Paced by the 16ms subscription
                // only: mapping completion back to FrameTick would
                // re-enter update/view immediately in a tight loop
                // until the animation settles, starving redraws
                // (scroll lag). FocusOperationDone is the inert sink.
                let mut tasks = Vec::new();
                self.scroll_anims.retain(|id, anim| {
                    anim.clamp_pending();
                    if anim.pending.abs() <= 0.5 {
                        return false;
                    }
                    let step = anim.pending * 0.35;
                    anim.pending -= step;
                    tasks.push(
                        iced::advanced::widget::operate(
                            iced::advanced::widget::operation::scrollable::scroll_by::<()>(
                                iced::widget::Id::from(id.clone()),
                                iced::advanced::widget::operation::scrollable::AbsoluteOffset {
                                    x: 0.0,
                                    y: step,
                                },
                            ),
                        )
                        .map(|_| Message::FocusOperationDone),
                    );
                    true
                });
                Task::batch(tasks)
            }
            Message::ScrollPending(id, dy) => {
                let anim = self.scroll_anims.entry(id).or_default();
                anim.pending += dy;
                anim.clamp_pending();
                Task::none()
            }
            Message::ScrollBounds(id, ty, max_y) => {
                let anim = self.scroll_anims.entry(id).or_default();
                anim.current = ty;
                anim.max = max_y;
                anim.clamp_pending();
                Task::none()
            }
            Message::SearchInputFocusChanged(focused) => {
                self.search_input_focused = focused;
                Task::none()
            }
            Message::ResultHoverChanged(id) => {
                self.hovered_result = id;
                Task::none()
            }
            Message::ProviderChoiceHoverChanged(kind) => {
                self.hovered_provider_choice = kind;
                Task::none()
            }
            // Task 23 additions: provider-flow handling lives in
            // `screens::provider_flow`; these arms only route.
            Message::ProviderStarted(result) => provider_flow::started(self, result),
            Message::ProviderNext => provider_flow::advance_provider(self),
            Message::ProviderContinue => provider_flow::provider_continue(self),
            Message::ProviderChosen(kind) => provider_flow::provider_chosen(self, kind),
            Message::ProviderKeyInputChanged(value) => {
                provider_flow::key_input_changed(self, value)
            }
            Message::ProviderKeySaved(value) => provider_flow::key_saved(self, value),
            Message::ProviderKeyInputFocusChanged(focused) => {
                self.provider_key_focused = focused;
                if focused {
                    self.search_input_focused = false;
                }
                Task::none()
            }
            Message::AddGameFinished(kind, result) => {
                provider_flow::add_game_finished(self, kind, result)
            }
            Message::AvailabilityReady(kind, app_id, availability) => {
                provider_flow::availability_ready(self, kind, app_id, availability)
            }
            Message::InstallProgress(step) => provider_flow::install_progress(self, step),
            Message::ProviderBack => provider_flow::provider_back(self),
            Message::ProviderCancel => provider_flow::close_flow(self),
            Message::OpenSteamInstall => provider_flow::open_steam_install(self),
            // Task 24 additions: settings + key-guide handling lives
            // in `screens::settings_screen` / `screens::key_guide`.
            Message::ToggleFlipped(key) => settings_screen::toggle_flipped(self, key),
            Message::SettingsKeyInputChanged(kind, value) => {
                settings_screen::settings_key_input_changed(self, kind, value)
            }
            Message::SettingsKeyInputFocusChanged(kind, focused) => {
                settings_screen::settings_key_input_focus_changed(self, kind, focused)
            }
            Message::SettingsKeySaved(kind, value) => {
                settings_screen::settings_key_saved(self, kind, value)
            }
            Message::ProviderKeyRemoved(kind) => settings_screen::provider_key_removed(self, kind),
            Message::KeyCheckFinished(kind, verdict) => {
                settings_screen::key_check_finished(self, kind, verdict)
            }
            Message::OpenKeyGuide(kind) => key_guide::open_guide(self, kind),
            Message::GuideNext => key_guide::guide_next(self),
            Message::GuideBack => key_guide::guide_back(self),
            Message::GuideInputChanged(value) => key_guide::guide_input_changed(self, value),
            Message::GuideInputFocusChanged(focused) => {
                key_guide::guide_input_focus_changed(self, focused)
            }
            Message::GuideCheckPressed => key_guide::guide_check_pressed(self),
            // Task 25 additions: library handling lives in
            // `screens::library`; these arms only route.
            Message::LibraryOpened => library_screen::opened(self),
            Message::LibraryLoaded(generation, games) => {
                library_screen::loaded(self, generation, games)
            }
            Message::PlayGame(app_id) => library_screen::play_game(self, &app_id),
            Message::InstallInSteam(app_id) => library_screen::install_in_steam(self, &app_id),
            Message::OnlineFixClicked(app_id) => library_screen::online_fix_clicked(self, app_id),
            Message::OnlineFixSteamCloseConfirmed(app_id) => {
                library_screen::online_fix_steam_close_confirmed(self, app_id)
            }
            Message::OnlineFixToggled(app_id, enabled) => {
                library_screen::online_fix_toggled(self, app_id, enabled)
            }
            Message::OnlineFixToggleFailed(app_id, text) => {
                library_screen::online_fix_toggle_failed(self, app_id, text)
            }
            Message::RemoveFromLibrary(app_id) => library_screen::remove_from_library(self, app_id),
            Message::RemoveModePicked(mode) => library_screen::remove_mode_picked(self, mode),
            Message::RemoveFromLibraryConfirmed => library_screen::remove_confirmed(self),
            Message::LibraryCancelPressed => library_screen::cancel_pressed(self),
            Message::LibraryRemoveFinished(generation, app_id, result) => {
                library_screen::remove_finished(self, generation, app_id, result)
            }
            // Task 26 additions: fixes handling lives in
            // `screens::fixes`; these arms only route.
            Message::FixesOpened => fixes_screen::opened(self),
            Message::FixesListLoaded(generation, games) => {
                fixes_screen::loaded(self, generation, games)
            }
            Message::FixGameClicked(app_id) => fixes_screen::game_clicked(self, app_id),
            Message::FixStageReceived(stage) => fixes_screen::stage_received(self, stage),
            Message::FixOpenSteamClicked => fixes_screen::open_steam_clicked(self),
            Message::FixOpenPageClicked => fixes_screen::open_page_clicked(self),
            Message::FixPickFileClicked => fixes_screen::pick_file_clicked(self),
            Message::FixFileSupplied(generation, path) => {
                fixes_screen::file_supplied(self, generation, path)
            }
            Message::FixCancelClicked => fixes_screen::cancel_clicked(self),
            Message::FixStartGameClicked => fixes_screen::start_game_clicked(self),
            Message::FixBackToGames => fixes_screen::back_pressed(self),
            // Task 27 additions: LumaCore gate + startup jobs; these
            // arms only route (handling lives in
            // `screens::lumacore_gate` / `startup`).
            Message::LcStatusChecked(status) => lumacore_gate_screen::status_checked(self, status),
            Message::LcInstallClicked => lumacore_gate_screen::install_clicked(self),
            Message::LcProgress(msg) => lumacore_gate_screen::progress(self, msg),
            Message::LcInstallFinished(result) => {
                lumacore_gate_screen::install_finished(self, result)
            }
            Message::LcFaqToggled(index) => lumacore_gate_screen::faq_toggled(self, index),
            Message::ProbeFinished(outcomes) => {
                lumacore_gate_screen::probe_finished(self, outcomes)
            }
            Message::UpdateNoticeChecked(notice) => {
                lumacore_gate_screen::update_notice_checked(self, notice)
            }
            Message::NoticeDismissed => lumacore_gate_screen::notice_dismissed(self),
            Message::BackgroundTaskDone => Task::none(),
            Message::SteamStartupBackgroundDone {
                root,
                manifest_preserve,
            } => startup::steam_background_done(self, root, manifest_preserve),
            Message::DatasetsRefreshed(metadata) => {
                if let Some(metadata) = metadata {
                    tracing::debug!("datasets: loaded metadata swapped into app state");
                    self.metadata = metadata.0;
                }
                Task::none()
            }
            Message::ActivationPoll => {
                // Toasts live 4s (`showToast`'s setTimeout); this
                // tick is the drain (the 190ms fade-out is skipped).
                let now = Instant::now();
                self.toasts
                    .retain(|toast| now.duration_since(toast.shown_at) < Duration::from_secs(4));
                let mut tasks = Vec::new();
                // Delayed first show: the window starts hidden (see
                // `startup::window_opened`); once the renderer has
                // initialized (~300ms) and the maximize has landed,
                // show it — on this 200ms poll, which is already
                // always subscribed. Fires once (`startup_shown`).
                if !self.startup_shown
                    && let Some(id) = self.window_id
                    && self
                        .window_opened_at
                        .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(500))
                {
                    self.startup_shown = true;
                    self.window_visible = true;
                    tracing::debug!("startup: showing window after delayed first show");
                    tasks.push(window::set_mode(id, window::Mode::Windowed));
                }
                if crate::single_instance::poll_activation() {
                    tracing::debug!(
                        "single-instance: second-launch activation received via pipe; showing window"
                    );
                    tasks.push(self.show_window());
                }
                Task::batch(tasks)
            }
            Message::WindowPositionFetched(position) => startup::position_fetched(self, position),
        }
    }

    pub(crate) fn handle_tray_command(&mut self, command: TrayCommand) -> Task<Message> {
        match command {
            TrayCommand::Show => self.show_window(),
            // Routed through the close-time position fetch so the
            // saved geometry is the hide-time position (Task 27
            // fix round 1).
            TrayCommand::Hide => startup::tray_hide(self),
            // Always a real quit (Python's tray `force_quit` +
            // `app.quit()`), routed through the geometry save first.
            TrayCommand::Quit => startup::tray_quit(self),
        }
    }

    /// Quit the app: release the preserver watcher (dropping the handle
    /// joins its thread) and exit, mirroring Python's quit paths.
    pub(crate) fn request_quit(&mut self) -> Task<Message> {
        self.quit_requested = true;
        self.preserver = None;
        iced::exit()
    }

    pub(crate) fn hide_window(&mut self, id: window::Id) -> Task<Message> {
        self.window_visible = false;
        window::set_mode(id, window::Mode::Hidden)
    }

    fn show_window(&mut self) -> Task<Message> {
        match self.window_id {
            Some(id) => {
                self.window_visible = true;
                self.startup_shown = true;
                let show: Task<Message> = window::set_mode(id, window::Mode::Windowed);
                show.then(move |_| window::gain_focus(id))
            }
            None => Task::none(),
        }
    }

    /// Whether any time-based animation needs redraw ticks:
    /// transitions in flight, a visible spinner, live toasts
    /// (fade in/out), or the switch knob slide.
    fn needs_frame_tick(&self) -> bool {
        let now = Instant::now();
        let recent = |start: Option<Instant>, ms: u64| {
            start.is_some_and(|t| now.duration_since(t) < Duration::from_millis(ms))
        };
        recent(self.screen_anim_at, 220)
            || recent(self.dropdown_anim_at, 200)
            || !self.toasts.is_empty()
            || self.home.searching
            || self.home.clicked_app_id.is_some()
            || (self.panel == Panel::Library && self.library.games.is_none())
            || (self.panel == Panel::Library
                && self
                    .library
                    .games
                    .as_ref()
                    .is_some_and(|games| games.iter().any(|game| game.reason == Reason::Busy)))
            || (self.panel == Panel::Fixes && self.fixes.games.is_none())
            || self.provider.as_ref().is_some_and(|flow| {
                matches!(
                    flow.screen,
                    crate::screens::provider_flow::ProviderScreen::Searching(_)
                ) || flow.choice_anim.as_ref().is_some_and(|anim| {
                    now.duration_since(anim.at)
                        < Duration::from_millis(crate::screens::provider_flow::CHOICE_ANIM_MS + 32)
                })
            })
            || self
                .settings_panel
                .switch_anim
                .is_some_and(|(_, at)| now.duration_since(at) < Duration::from_millis(280))
            || self
                .scroll_anims
                .values()
                .any(|anim| anim.pending.abs() > 0.5)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            window::open_events().map(Message::WindowOpened),
            window::close_requests().map(Message::WindowCloseRequested),
        ];
        // The poll drains tray events while a tray exists, and drives
        // the bounded tray-creation retry while it does not (Task 27).
        if self.tray.is_some() || self.tray_retry_attempts < startup::TRAY_RETRY_MAX_ATTEMPTS {
            subscriptions.push(iced::time::every(TRAY_POLL_INTERVAL).map(|_| Message::TrayPoll));
        }
        // Second-launch activation: the pipe server thread forwards
        // into a channel this tick drains (always subscribed — a
        // tray-hidden primary must still wake; the drain is a no-op
        // when nothing signaled).
        subscriptions.push(iced::time::every(TRAY_POLL_INTERVAL).map(|_| Message::ActivationPoll));
        // Window size drives the title clamp and dropdown cap.
        subscriptions.push(window::resize_events().map(|(_id, size)| Message::WindowResized(size)));
        // Esc acts as the visible Back button (`simple.js` keydown
        // chain); Tab/Shift+Tab move the focus ring and Enter/Space
        // activate it (the home handlers decide what each does).
        // Animation frames: a 16ms tick only while something is
        // animating (spinners, transitions, toast fades).
        if self.needs_frame_tick() {
            subscriptions
                .push(iced::time::every(Duration::from_millis(16)).map(|_| Message::FrameTick));
        }
        subscriptions.push(iced::event::listen_with(|event, _status, _window| {
            let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, .. }) =
                event
            else {
                return None;
            };
            match key {
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) => {
                    Some(Message::EscapePressed)
                }
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab) => {
                    Some(if modifiers.shift() {
                        Message::FocusPrevious
                    } else {
                        Message::FocusNext
                    })
                }
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter)
                | iced::keyboard::Key::Named(iced::keyboard::key::Named::Space) => {
                    Some(Message::ActivateFocused)
                }
                _ => None,
            }
        }));
        Subscription::batch(subscriptions)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let p = theme::palette();
        // Task 24 panels are full-screen sections (Python's absolute
        // `.simple-panel` overlays): while one is open it replaces
        // the body (the underlying screen state is untouched), but
        // toasts still render below it like every other screen.
        let body: Element<'_, Message> = match self.panel {
            Panel::KeyGuide(kind) => key_guide::view(self, kind),
            Panel::Settings => settings_screen::view(self),
            Panel::Library => library_screen::view(self),
            Panel::Fixes => fixes_screen::view(self),
            Panel::Lumacore => lumacore_gate_screen::view(self),
            _ => match self.screen {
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
                Screen::Home => home::view(self),
                Screen::ProviderFlow => {
                    if self.home.remove.is_some() {
                        // Remove-from-search pages (Task 22).
                        home::remove_view(self)
                    } else if self.provider.is_some() {
                        // Add-game cascade (Task 23).
                        provider_flow::view(self)
                    } else {
                        // Momentary placeholder between the row click and
                        // the ProviderStarted handoff task landing.
                        container(text("NeoMidra").size(34).color(p.fg))
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .center_x(Length::Fill)
                            .center_y(Length::Fill)
                            .into()
                    }
                }
            },
        };

        // The self-update notice (`.simple-notice`) floats 20px
        // below the top edge, centered, above every screen. The
        // notice and screen-fade layers are ALWAYS present (empty
        // or fully transparent when idle) so the body's tree path
        // never changes while animations run — a structural swap
        // would recreate widget state (search focus) mid-typing.
        // The fade is a bg-colored overlay dissolving over the new
        // screen (the CSS enter fade+rise, approximated; iced has
        // no widget opacity or transforms).
        let notice_layer: Element<'_, Message> =
            container(match lumacore_gate_screen::update_notice_view(self) {
                Some(notice) => notice,
                None => Space::new().width(Length::Fill).height(0.0).into(),
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Start)
            .padding(Padding {
                top: 20.0,
                right: 24.0,
                bottom: 0.0,
                left: 24.0,
            })
            .into();
        let screen_t = theme::anim_progress(self.screen_anim_at, 200);
        let fade_layer: Element<'_, Message> = container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(Color::from_rgba(
                    p.bg.r,
                    p.bg.g,
                    p.bg.b,
                    1.0 - screen_t,
                ))),
                ..container::Style::default()
            })
            .into();
        // No slide offset: padding-driven motion relayouts the
        // whole tree per frame and reads choppy under tiny-skia;
        // the fade alone carries the transition.
        let body: Element<'_, Message> = container(stack![body, notice_layer, fade_layer])
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        let mut main_column = column![body].width(Length::Fill).height(Length::Fill);
        if !self.toasts.is_empty() {
            // `.simple-toasts`: bottom-center stack, 420px cap,
            // 22px from the bottom edge. Toasts carry the info
            // left-bar (the CSS `.simple-toast` left border);
            // click dismisses (the JS auto-dismisses after 4s —
            // see the ActivationPoll drain).
            let toast_w = self
                .window_size
                .map(|size| (size.width - 36.0).clamp(0.0, 420.0))
                .unwrap_or(420.0);
            let mut toasts = column![].spacing(8);
            let now = Instant::now();
            for (index, toast) in self.toasts.iter().enumerate() {
                let bar = container(Space::new())
                    .width(3.0)
                    .height(Length::Fill)
                    .style(move |_theme: &iced::Theme| container::Style {
                        background: Some(iced::Background::Color(p.muted)),
                        ..container::Style::default()
                    });
                // Fade in over 240ms, out over the last 190ms
                // before the 4s expiry (the CSS toast animations),
                // via a bg-colored overlay inside the toast box.
                let age_ms = now.duration_since(toast.shown_at).as_millis() as f32;
                let fade_in = if age_ms < 240.0 {
                    1.0 - theme::ease_out_cubic(age_ms / 240.0)
                } else {
                    0.0
                };
                let fade_out = ((age_ms - 3810.0) / 190.0).clamp(0.0, 1.0);
                let overlay_alpha = fade_in.max(fade_out);
                let toast_fade = container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(move |_theme: &iced::Theme| container::Style {
                        background: Some(iced::Background::Color(Color::from_rgba(
                            p.bg.r,
                            p.bg.g,
                            p.bg.b,
                            overlay_alpha,
                        ))),
                        ..container::Style::default()
                    });
                let toast_el = container(stack![
                    row![
                        bar,
                        container(
                            text(toast.text.clone())
                                .size(13)
                                .line_height(1.5)
                                .color(p.fg)
                        )
                        .padding(Padding {
                            top: 12.0,
                            right: 14.0,
                            bottom: 12.0,
                            left: 14.0,
                        })
                        .width(Length::Fill)
                    ]
                    .spacing(0),
                    toast_fade,
                ])
                .width(Length::Fixed(toast_w))
                .clip(true)
                .style(move |_theme: &iced::Theme| container::Style {
                    background: Some(theme::glass_fill()),
                    border: iced::Border {
                        color: p.glass_edge,
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                    shadow: iced::Shadow::default(),
                    ..container::Style::default()
                });
                toasts = toasts.push(mouse_area(toast_el).on_press(Message::ToastDismissed(index)));
            }
            main_column = main_column.push(
                container(toasts)
                    .width(Length::Fill)
                    .align_x(Alignment::Center)
                    .padding(Padding {
                        top: 0.0,
                        right: 0.0,
                        bottom: 22.0,
                        left: 0.0,
                    }),
            );
        }
        if self.panel != Panel::None
            && !matches!(
                self.panel,
                Panel::Settings
                    | Panel::KeyGuide(_)
                    | Panel::Library
                    | Panel::Fixes
                    | Panel::Lumacore
            )
        {
            // Scaffold placeholder; panel bodies land in later tasks.
            let close_focused = self.focus_target == Some(FocusTarget::PanelClose);
            main_column = main_column.push(
                container(
                    column![
                        text(panel_title(self.panel)).size(22).color(p.fg),
                        button("Close").on_press(Message::ClosePanel).style(
                            move |_theme: &iced::Theme, _status: button::Status| {
                                button::Style {
                                    border: if close_focused {
                                        iced::Border {
                                            color: p.accent,
                                            width: 2.0,
                                            radius: 10.0.into(),
                                        }
                                    } else {
                                        iced::Border::default()
                                    },
                                    ..button::Style::default()
                                }
                            }
                        ),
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

/// The production URL opener: the home screen's `cmd /C start`
/// spawn (Windows-only v1, like Python's `QDesktopServices.openUrl`).
fn default_url_opener() -> Arc<dyn Fn(&str) + Send + Sync> {
    Arc::new(|url: &str| {
        let _task = home::open_url(url);
    })
}

fn panel_title(panel: Panel) -> &'static str {
    match panel {
        Panel::None => "",
        Panel::Settings => "Settings",
        Panel::Library => "Library",
        Panel::Fixes => "Fixes",
        Panel::Lumacore => "Install LumaCore",
        Panel::KeyGuide(_) => "Key guide",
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
        // Test construction carries an empty metadata set (production
        // `App::new` answers packed embedded lookups from frame 1).
        assert_eq!(app.metadata.app_name(400), None);
        // The first-run view builds without panicking.
        drop(app.view());

        let _task = app.update(Message::SteamPathChosen(Some(valid_path.clone())));
        assert_eq!(app.screen, Screen::Home);
        assert!(
            app.steam_startup_done,
            "first-run pick kicks the Steam-dependent startup jobs"
        );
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
    fn production_new_answers_embedded_immediately() {
        let data_dir = tempfile::tempdir().unwrap();
        let app = App::new(
            test_settings(data_dir.path()),
            Some(PathBuf::from("C:\\steam")),
        );
        assert_eq!(app.metadata.app_name(400).as_deref(), Some("Portal"));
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
        assert!(
            app.steam_startup_done,
            "WindowOpened kicks the Steam-dependent startup jobs when the path is known"
        );
        // The window starts hidden (creation-flash suppression) and
        // is shown by the activation poll once past renderer init.
        assert!(!app.window_visible);
        assert!(!app.startup_shown);
        assert!(app.window_opened_at.is_some());
        app.window_opened_at = Some(Instant::now() - Duration::from_secs(1));
        let _task = app.update(Message::ActivationPoll);
        assert!(app.window_visible, "delayed first show fired");
        assert!(app.startup_shown);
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
            Panel::KeyGuide(ProviderKind::Hubcap),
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
            Panel::KeyGuide(ProviderKind::Hubcap),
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

        // Simulate a background task's stamp persisted through its
        // own fresh Settings instance after App's map was loaded:
        // the close-time geometry save must merge onto the on-disk
        // map, not clobber the stamp (fix round 1, ruling 4).
        let mut worker = test_settings(data_dir.path());
        worker.set_string(keys::LUMACORE_LAST_CHECK, "12345");
        worker.save().unwrap();

        let _task = app.update(Message::WindowCloseRequested(iced::window::Id::unique()));
        // The quit waits for the close-time position fetch that
        // precedes the geometry save (Task 27, Python closeEvent).
        assert!(!app.quit_requested);
        let _task = app.update(Message::WindowPositionFetched(Some(iced::Point::new(
            10.0, 20.0,
        ))));
        assert!(app.quit_requested);
        // Geometry saved on close (size defaults until a resize lands).
        assert_eq!(
            app.settings.get_string(keys::WINDOW_GEOMETRY).as_deref(),
            Some("10,20,1020,780")
        );
        // On disk: geometry merged in, worker stamp preserved.
        let reloaded = test_settings(data_dir.path());
        assert_eq!(
            reloaded.get_string(keys::WINDOW_GEOMETRY).as_deref(),
            Some("10,20,1020,780")
        );
        assert_eq!(
            reloaded.get_string(keys::LUMACORE_LAST_CHECK).as_deref(),
            Some("12345")
        );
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

    #[test]
    fn smooth_scroll_pending_eases_and_clamps_at_bounds() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut app = App::with_settings_for_test(test_settings(data_dir.path()), Some(valid_path));

        // Bounds arrive first (offset 0 of a 300px overflow).
        let _task = app.update(Message::ScrollBounds("settings-scroll".into(), 0.0, 300.0));
        // A fling far past the bottom clamps to the 300px range.
        let _task = app.update(Message::ScrollPending("settings-scroll".into(), 5000.0));
        assert_eq!(
            app.scroll_anims["settings-scroll"].pending, 300.0,
            "pending clamped to the scrollable range"
        );
        // Each FrameTick applies a fraction and decays the pending;
        // the anim is dropped once settled.
        let mut ticks = 0;
        while app.scroll_anims.contains_key("settings-scroll") && ticks < 100 {
            let _task = app.update(Message::FrameTick);
            ticks += 1;
        }
        assert!(ticks > 3, "easing spans several ticks, took {ticks}");
        assert!(
            !app.scroll_anims.contains_key("settings-scroll"),
            "settled anim is removed"
        );

        // At the bottom (bounds report offset == max), further
        // downward pending clamps to zero; upward works again.
        let _task = app.update(Message::ScrollBounds(
            "settings-scroll".into(),
            300.0,
            300.0,
        ));
        let _task = app.update(Message::ScrollPending("settings-scroll".into(), 120.0));
        assert_eq!(app.scroll_anims["settings-scroll"].pending, 0.0);
        let _task = app.update(Message::ScrollPending("settings-scroll".into(), -60.0));
        assert_eq!(app.scroll_anims["settings-scroll"].pending, -60.0);
    }
}
