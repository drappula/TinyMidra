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

//! Screen views, one module per screen. `state.rs` owns the `App`
//! update loop and delegates each screen's rendering and message
//! handling to its module here.

/// NeoMidra's own Discord invite — the single definition shared by
/// every Discord button/link (home corner button, fixes empty list,
/// provider-flow DRM warning fallback). Provider Discords (Hubcap,
/// Ryuu) have their own constants at their call sites.
pub(crate) const DISCORD_URL: &str = "https://discord.gg/wCTTrPqJpb";

pub mod fixes;
pub mod home;
pub mod key_guide;
pub mod library;
pub mod lumacore_gate;
pub mod provider_flow;
pub mod settings_screen;
