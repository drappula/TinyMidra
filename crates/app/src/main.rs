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

//! NeoMidra app shell: logging/crash capture, the single-instance guard,
//! then the iced window. Startup order mirrors `Main_gui.py`: the
//! debug.log and crash hook first, then the single-instance guard,
//! settings and Steam discovery, the window, and finally the tray. The
//! Steam-path gate itself lives in the first-run screen (`state.rs`);
//! the boot-time background jobs (LumaCore check/gate, key probe,
//! self-update check, store-metadata cache load, prewarm, preserver)
//! run from `WindowOpened` via `startup.rs`.

// GUI subsystem: no console window beside the app window (all output
// goes to debug.log / crash.log in the data dir).
#![windows_subsystem = "windows"]

mod cover;
mod screens;
mod single_instance;
mod startup;
mod state;
mod theme;
mod tray;

use neomidra_core::settings::data_dir;
use state::App;
use std::path::{Path, PathBuf};

fn main() -> iced::Result {
    // RAM: wgpu defaults to `Backends::all()`, which initializes every
    // backend stack (DX12 + Vulkan + GL). On Windows that pulls in the
    // Vulkan ICD and any implicit layers plus OpenGL just to pick DX12,
    // measured ~24 MB working set / ~30 MB private bytes here. Pin the
    // instance to DX12 unless the user explicitly overrides the backend.
    // SAFETY: no threads exist yet (first statement in `main`).
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        unsafe {
            std::env::set_var("WGPU_BACKEND", "dx12");
        }
    }
    let dir = data_dir();
    // The non-blocking writer's guard flushes/joins on drop at process
    // end; keep it bound for the whole run.
    let _log_guard = init_logging(&dir);
    install_panic_hook(dir.clone());

    let _instance_guard = match single_instance::try_acquire() {
        Some(guard) => guard,
        // A second launch already activated the running window.
        None => return Ok(()),
    };

    iced::application(App::boot, App::update, App::view)
        .title("NeoMidra")
        .window(window_settings())
        // Segoe UI: Windows' inbox UI font, resolved from system
        // fonts by the text stack's font db (Regular/Semibold/Bold
        // faces ship with Windows), so no font files are embedded.
        .default_font(iced::Font {
            family: iced::font::Family::Name("Segoe UI"),
            ..iced::Font::default()
        })
        .theme(theme::SimpleTheme::theme())
        .subscription(App::subscription)
        .run()
}

/// Window defaults from Python's `SFFMainWindow`: 1020x780, minimum
/// 960x700, always launched maximized (the WindowOpened handler
/// re-asserts maximize so a saved smaller geometry cannot shrink it).
/// `exit_on_close_request` is off so the app decides between
/// hide-to-tray and quit itself (see `state::App::update`).
fn window_settings() -> iced::window::Settings {
    let icon = match iced::window::icon::from_file_data(tray::ICON_PNG, None) {
        Ok(icon) => Some(icon),
        Err(err) => {
            tracing::warn!("failed to decode window icon: {err}");
            None
        }
    };
    iced::window::Settings {
        size: iced::Size::new(1020.0, 780.0),
        maximized: true,
        min_size: Some(iced::Size::new(960.0, 700.0)),
        position: iced::window::Position::Centered,
        icon,
        // Start hidden: the window otherwise flashes at a tiny
        // 16x16 placeholder rect while the GPU renderer initializes
        // (~300ms), then pops maximized. `WindowOpened` maximizes
        // and only then shows it (see startup::window_opened).
        visible: false,
        exit_on_close_request: false,
        ..iced::window::Settings::default()
    }
}

/// Start `tracing` writing to `debug.log` in `dir` (Python's file
/// handler path), non-blocking so log bursts never stall the UI.
fn init_logging(dir: &Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let appender = tracing_appender::rolling::never(dir, "debug.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    if let Err(err) = tracing::subscriber::set_global_default(subscriber) {
        eprintln!("failed to install tracing subscriber: {err}");
        return None;
    }
    Some(guard)
}

/// Mirror Python's global excepthook: write the failure (with location
/// and stack backtrace) to `crash.log` in `dir`, then chain the
/// previous hook so the default stderr report still happens.
fn install_panic_hook(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload: String = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Box<dyn Any>".to_string()
        };
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let message = format!(
            "thread '{thread_name}' panicked at {location}:\n{payload}\n\nStack backtrace:\n{}",
            std::backtrace::Backtrace::force_capture()
        );
        if let Err(err) = std::fs::write(dir.join("crash.log"), &message) {
            eprintln!("failed to write crash.log: {err}");
        }
        previous(info);
    }));
}
