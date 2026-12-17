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

//! Regenerate the committed packed embedded-metadata blobs
//! (`assets/names.pack`, `assets/ryuu.pack`) from the gz seeds.
//! Run: `cargo run -p neomidra-providers --example pack_metadata --locked`
//! Output is deterministic (sorted appids): re-running must leave the
//! `.pack` files byte-identical.

use std::path::PathBuf;

fn header_count(pack: &[u8]) -> u32 {
    u32::from_le_bytes(pack[8..12].try_into().expect("pack header"))
}

fn main() {
    let assets: PathBuf = [env!("CARGO_MANIFEST_DIR"), "assets"].iter().collect();
    let (names, ryuu) = neomidra_providers::datasets::pack_embedded();
    for (file, pack) in [("names.pack", &names), ("ryuu.pack", &ryuu)] {
        let path = assets.join(file);
        std::fs::write(&path, pack).expect("write pack file");
        println!(
            "{file}: {} entries, {} bytes -> {}",
            header_count(pack),
            pack.len(),
            path.display()
        );
    }
}
