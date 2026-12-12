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

//! Core settings, Steam storage, and library logic for NeoMidra.

pub mod fixes;
pub(crate) mod fs_atomic;
pub mod library;
pub mod lumacore;
pub mod online_fix;
pub mod preserver;
pub mod provider_credentials;
pub mod remove;
pub mod secrets;
pub mod settings;
pub mod steam_path;
pub mod storage;
pub mod update_pins;
