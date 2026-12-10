// Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
//! The Atlas texture layer (mid-layer M5, C14 / C36): each streamed texture's
//! places from the map's objects, made offline from the game's files
//! (the Atlas Package's `tables/atlas-textures.txt`, or the same made by its
//! tooling: model -> material texture
//! asset keys, placed objects, the texture pools' index, the texture
//! links' pool -> path hash) and read from `atlas-textures.txt` beside the
//! pipeline library, in `tex-places` format.
//!
//! The mid-layer budget (`crate::texplaces`) takes a texture's place from
//! here first, then from what it learned in play, then (none) by age: the
//! title's own logic stays the fallback. Read once, at the first use.
//!
//! Enabled automatically with `LARP_MIDLAYER_BUDGET=1` (unless `LARP_TEX_ATLAS=0`),
//! or standalone with `LARP_TEX_ATLAS=1`.

use std::collections::HashMap;
use std::sync::OnceLock;

const FILE: &str = "atlas-textures.txt";

/// Whether the Atlas texture layer is active: `LARP_TEX_ATLAS=1`, or
/// automatically with `LARP_MIDLAYER_BUDGET=1` unless `LARP_TEX_ATLAS=0`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_TEX_ATLAS") {
        Ok(v) => matches!(v.trim(), "1" | "on" | "true"),
        Err(_) => crate::texplaces::on(),
    })
}

static TABLE: OnceLock<HashMap<(u32, u32), crate::texplaces::Place>> = OnceLock::new();

fn table() -> &'static HashMap<(u32, u32), crate::texplaces::Place> {
    TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        if on()
            && let Some(dir) = crate::pipeline::blobs_dir()
        {
            match std::fs::read_to_string(dir.join(FILE)) {
                Ok(text) => {
                    for line in text.lines() {
                        if let Some((key, place)) = crate::texplaces::parse(line) {
                            map.insert(key, place);
                        }
                    }
                }
                Err(_) => tracing::warn!("mid-layer texture atlas: no {FILE} beside the pipelines"),
            }
        }
        let general = map.values().filter(|p| p.general).count();
        if on() {
            tracing::info!(
                textures = map.len(),
                general,
                "mid-layer texture atlas: places from the map's objects read"
            );
        }
        map
    })
}

/// The texture (path hash, index)'s place from the map, if the atlas has it.
pub(crate) fn get(key: (u32, u32)) -> Option<&'static crate::texplaces::Place> {
    if !on() {
        return None;
    }
    table().get(&key)
}

/// Textures the atlas knows (for the log line).
pub(crate) fn known() -> usize {
    if on() { table().len() } else { 0 }
}
