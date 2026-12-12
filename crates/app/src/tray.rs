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

//! System-tray icon (`sff/ui/tray_icon.py` + the "Quit NeoMidra" action
//! appended in `Main_gui.py`): Show / Hide / Quit menu entries, and a
//! left-click or double-click on the icon shows the window (Python's
//! activation reasons Trigger/DoubleClick). Tray events are polled by
//! the app on a short subscription timer (see `state::App::subscription`)
//! because tray-icon delivers them over global crossbeam channels with
//! no async stream of its own.

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// The app icon, embedded once and shared by the window icon (main) and
/// the tray icon (here) so the bytes exist in the binary a single time.
pub const ICON_PNG: &[u8] = include_bytes!("../../../assets/NeoMidra.png");

/// A command arriving from the tray (menu item or icon activation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Hide,
    Quit,
}

/// Owns the tray icon and its context menu for the process lifetime.
pub struct Tray {
    icon: TrayIcon,
    show_id: MenuId,
    hide_id: MenuId,
    quit_id: MenuId,
}

impl Tray {
    /// Create the tray icon. Must be called on the thread running the
    /// GUI event loop (the app creates it from its `WindowOpened`
    /// handler, like Python creating it after the window exists).
    /// Failures are returned for the caller to log; the app runs fine
    /// without a tray icon (close-to-tray then degrades to quit).
    pub fn new() -> Result<Self, String> {
        let menu = Menu::new();
        let show_item = MenuItem::new("Show NeoMidra", true, None);
        let hide_item = MenuItem::new("Hide NeoMidra", true, None);
        let quit_item = MenuItem::new("Quit NeoMidra", true, None);
        let show_id = show_item.id().clone();
        let hide_id = hide_item.id().clone();
        let quit_id = quit_item.id().clone();
        menu.append(&show_item).map_err(|e| e.to_string())?;
        menu.append(&hide_item).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&quit_item).map_err(|e| e.to_string())?;

        let icon = tray_icon_image()?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("NeoMidra")
            .with_icon(icon)
            // Left-click activates (Show) instead of opening the menu,
            // matching Qt's Trigger activation; right-click gets the menu.
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())?;

        Ok(Self {
            icon,
            show_id,
            hide_id,
            quit_id,
        })
    }

    /// Drain any pending tray/menu events into commands, oldest first.
    pub fn poll(&self) -> Vec<TrayCommand> {
        let mut commands = Vec::new();

        let menu_events = MenuEvent::receiver();
        while let Ok(event) = menu_events.try_recv() {
            if event.id == self.show_id {
                commands.push(TrayCommand::Show);
            } else if event.id == self.hide_id {
                commands.push(TrayCommand::Hide);
            } else if event.id == self.quit_id {
                commands.push(TrayCommand::Quit);
            }
        }

        let tray_events = TrayIconEvent::receiver();
        while let Ok(event) = tray_events.try_recv() {
            if event.id() != self.icon.id() {
                continue;
            }
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick { .. } => commands.push(TrayCommand::Show),
                _ => {}
            }
        }

        commands
    }
}

/// Decode the embedded app icon and downscale it to the 32x32 tray size.
fn tray_icon_image() -> Result<tray_icon::Icon, String> {
    let image = image::load_from_memory(ICON_PNG).map_err(|e| e.to_string())?;
    let resized = image.resize_exact(32, 32, image::imageops::FilterType::Triangle);
    let rgba = resized.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    tray_icon::Icon::from_rgba(rgba.into_raw(), width, height).map_err(|e| e.to_string())
}
