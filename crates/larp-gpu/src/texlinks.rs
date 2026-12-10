// Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
//! `LARP_TEX_LINKS=1`: which streamed texture the title brings in, where the
//! player stood, and the finest level it reached, for the Atlas's texture
//! layer (`tools/atlas/tex_links.py`). Reads only what the mip hand-out
//! already has (`crate::mips::Range`); changes nothing the title or the layer
//! does.
//!
//! A streamed texture is named by its mip file (the hash of its path, the
//! file record's +36) and its index among that file's textures
//! (`crate::mips::Content`): the same pair names it in the game's texture
//! pools (`data/ttdb/*.ttpf`, in their texture order), where its asset key is,
//! the key the materials name. The description (width, height, depth or
//! array size, levels, DXGI format) is the class's full texture, to tell the
//! files apart offline.
//!
//! `tex-links.tsv` beside the pipeline library, one row per event:
//! `new` the first hand-out of a texture this run, `finer` a hand-out of it
//! at a finer first level than any before (a lower `first`; 0 the finest).
//! Rows are gathered under a lock and appended once a second by the frame
//! line ([`second`]).

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const FILE: &str = "tex-links.tsv";

/// Whether `LARP_TEX_LINKS=1` asks for the list.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TEX_LINKS").is_ok_and(|v| v == "1");
        if on {
            tracing::info!(
                "texture links (LARP_TEX_LINKS=1): streamed textures' hand-outs listed in {FILE}"
            );
        }
        on
    })
}

/// Per texture (path hash, index): the finest first level handed out.
static SEEN: Mutex<Option<HashMap<(u32, u32), u32>>> = Mutex::new(None);
static ROWS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static T0: OnceLock<Instant> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
/// Hand-outs with no file record (not listed), textures listed, rows.
static UNNAMED: AtomicU64 = AtomicU64::new(0);
static TEXTURES: AtomicU64 = AtomicU64::new(0);
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// A mip handle was handed out for `range` (`crate::mips::hand_out`).
pub(crate) fn handed(range: &crate::mips::Range) {
    if !on() {
        return;
    }
    let Some(c) = range.content else {
        UNNAMED.fetch_add(1, Relaxed);
        return;
    };
    let event = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_with(HashMap::new);
        match seen.get_mut(&(c.path, c.index)) {
            None => {
                seen.insert((c.path, c.index), range.first);
                TEXTURES.fetch_add(1, Relaxed);
                "new"
            }
            Some(f) if range.first < *f => {
                *f = range.first;
                "finer"
            }
            Some(_) => return,
        }
    };
    let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64();
    let d = &range.desc;
    // D3D12_RESOURCE_DESC: width words 4-5, height 6, depth or array size
    // and levels in word 7, format 8.
    let (width, height, depth, levels, format) = (
        u64::from(d[4]) | u64::from(d[5]) << 32,
        d[6],
        d[7] & 0xFFFF,
        d[7] >> 16,
        d[8],
    );
    let (x, y, z, car) = match crate::place::player() {
        Some(([x, y, z], car)) => (
            format!("{x:.0}"),
            format!("{y:.0}"),
            format!("{z:.0}"),
            u8::from(car).to_string(),
        ),
        None => (String::new(), String::new(), String::new(), String::new()),
    };
    let kind = if range.kind == crate::mips::Kind::Whole {
        "whole"
    } else {
        "in_place"
    };
    let row = format!(
        "{t:.2}\t{x}\t{y}\t{z}\t{car}\t{event}\t{:08x}\t{}\t{width}\t{height}\t{depth}\t{levels}\t{format}\t{}\t{}\t{kind}\n",
        c.path, c.index, range.first, range.size
    );
    ROWS.lock().unwrap_or_else(|e| e.into_inner()).push(row);
}

/// Once a second (the frame line's): appends the rows gathered since the
/// last call; the file is started with its header at the first.
pub(crate) fn second() {
    if !on() {
        return;
    }
    let Some(dir) = crate::pipeline::blobs_dir() else {
        return;
    };
    let path = dir.join(FILE);
    if !STARTED.swap(true, Relaxed) {
        let head = "t_s\tx\ty\tz\tin_vehicle\tevent\tpath_hash\tindex\twidth\theight\tdepth\tlevels\tdxgi_format\tfirst\tsize\tkind\n";
        if let Err(e) = std::fs::write(&path, head) {
            tracing::warn!(error = %e, "texture links: {FILE} not started");
        }
    }
    let rows = std::mem::take(&mut *ROWS.lock().unwrap_or_else(|e| e.into_inner()));
    if rows.is_empty() {
        return;
    }
    let n = rows.len() as u64;
    let text: String = rows.concat();
    match std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
    {
        Ok(()) => {
            let all = WRITTEN.fetch_add(n, Relaxed) + n;
            // A line about every 10,000 rows: enough to see it running.
            if all / 10_000 != (all - n) / 10_000 {
                tracing::info!(
                    textures = TEXTURES.load(Relaxed),
                    rows = all,
                    unnamed = UNNAMED.load(Relaxed),
                    "texture links: listed so far"
                );
            }
        }
        Err(e) => tracing::warn!(error = %e, "texture links: rows not written"),
    }
}
