// Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
//! `LARP_CHUNKS=1` (beta, off by default): pipelines made ahead of their
//! first draw by where the player stands, as a block game loads the chunks
//! around its player (`docs/atlas.md`).
//!
//! A graphics pipeline made at the menu's hold is released and kept as its
//! blob ([`super::make`]); its first draw in play makes it again from that
//! blob on the title's thread that asks, a few to tens of milliseconds. A
//! place entered for the first time in a run asks for dozens at once and the
//! frame stalls. So the pipelines of the cells around the player (25 m x
//! 25 m, 8 m high) are handed to workers of their own before a draw asks,
//! and kept ([`super::make::ahead`]):
//!
//! - near ring (made first): 50 m on foot, 100 m in a vehicle;
//! - far ring (only while nothing else waits): to 100 m on foot, 150 m in a
//!   vehicle;
//!
//! and both rings again around the point a vehicle will be at in a few
//! seconds (`crate::place`).
//!
//! Where the pipelines of a cell come from:
//!
//! - **The library** (`chunk-pipelines.txt` beside the pipeline blobs, a
//!   list that grows with play): each first ask in play is written down with
//!   the cell the player stood in.
//! - **The Atlas** (`LARP_CHUNKS_ATLAS=1`, or `=only` for the Atlas alone):
//!   worked out offline from the game's files, for every 25 m cell the
//!   material effects of the map objects placed there (`atlas-cells.txt`),
//!   and for every effect the exact pipeline keys of its passes
//!   (`atlas-effects.txt`). A place never visited is made ahead too.
//! - **General pipelines** (`chunk-general.txt`, grows with play): the ones
//!   not tied to a place, asked for in a run's first [`ENTRY_SECS`] in the
//!   world or seen in places [`SPREAD_M`] or more apart. Handed over at the
//!   menu, wherever the run starts.
//!
//! The player's position is the title's own, read by the app's script tick
//! (`crate::place::set_player`) and taken here four times a second.
//!
//! Unlike the Atlas Package's larp, a pipeline once made stays made for the
//! run: what bounds them is [`budget`] (`LARP_CHUNKS_MAX`) and the
//! background pre-warm's memory guard, which pauses the making when the
//! card, the process or Windows' commit runs short. Handed over and not
//! made yet when the player is out of range: taken off the queue again.
//!
//! `chunk-asks.tsv` (one run): each first ask in play, where the player
//! stood, what it was (ready, late, not ahead, made otherwise), how far the
//! nearest cell the library knew it in was, and how far and how long before
//! the ask it was handed over. The input of `tools/atlas/atlas_learn.py` and
//! `tools/atlas/atlas_autolearn.py`.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::make::Ahead;
use crate::place::{CELL_XY, CELL_Z, Cell};

const FILE: &str = "chunk-pipelines.txt";

/// Whether the chunks are on: by default; `LARP_CHUNKS=0` turns them off.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::place::default_on(std::env::var("LARP_CHUNKS").ok().as_deref()))
}

/// The Atlas tables with the chunks: by default library-less (`only`: the
/// learned cells are neither read, nor learned, nor written; the general
/// set stays, not tied to a place). `LARP_CHUNKS_ATLAS=1` adds the learned
/// library; `=0` turns the Atlas off (the learned library alone).
fn atlas_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && crate::place::atlas_mode(std::env::var("LARP_CHUNKS_ATLAS").ok().as_deref()).0)
}

/// Library-less Atlas ([`atlas_on`]): the default, or `LARP_CHUNKS_ATLAS=only`.
fn atlas_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| atlas_on() && crate::place::atlas_mode(std::env::var("LARP_CHUNKS_ATLAS").ok().as_deref()).1)
}

const ATLAS_CELLS_FILE: &str = "atlas-cells.txt";
const ATLAS_EFFECTS_FILE: &str = "atlas-effects.txt";

/// The Atlas tables ([`atlas_on`]), read once.
#[derive(Default)]
struct Atlas {
    /// Per (x, y) cell: effects of fragments / boned drawables (both
    /// variants), effects only on plain drawables (non-skinned only).
    cells: HashMap<(i32, i32), (Vec<u16>, Vec<u16>)>,
    /// Per effect: indices into `keys` of its non-skinned and skinned passes.
    plain: Vec<Vec<u32>>,
    skinned: Vec<Vec<u32>>,
    keys: Vec<String>,
    index: HashMap<String, u32>,
}

static ATLAS: OnceLock<Option<Atlas>> = OnceLock::new();

fn atlas() -> Option<&'static Atlas> {
    if !atlas_on() {
        return None;
    }
    ATLAS
        .get_or_init(|| {
            let dir = super::blobs::dir()?;
            let read = |file: &str| match std::fs::read_to_string(dir.join(file)) {
                Ok(text) => Some(text),
                Err(e) => {
                    tracing::warn!(error = %e, "pipeline chunks: no {file} beside the pipelines; the Atlas stays off");
                    None
                }
            };
            let a = Atlas::parse(&read(ATLAS_EFFECTS_FILE)?, &read(ATLAS_CELLS_FILE)?);
            tracing::info!(
                cells = a.cells.len(),
                effects = a.plain.len(),
                keys = a.keys.len(),
                "pipeline chunks: atlas read (LARP_CHUNKS_ATLAS)"
            );
            Some(a)
        })
        .as_ref()
}

impl Atlas {
    /// The tables from `atlas-effects.txt` (`e <effect> <p|s> <key>` per
    /// line) and `atlas-cells.txt` (`c <x> <y> <all effects> <plain effects>`,
    /// each a comma list or `-`).
    fn parse(effects: &str, cells: &str) -> Atlas {
        let mut a = Atlas::default();
        for line in effects.lines() {
            let mut it = line.split_ascii_whitespace();
            let (Some("e"), Some(id), Some(var), Some(key)) =
                (it.next(), it.next(), it.next(), it.next())
            else {
                continue;
            };
            // Effect ids are u16 in the cells; a larger one names nothing.
            let Ok(id) = id.parse::<u16>() else { continue };
            let id = usize::from(id);
            let k = match a.index.get(key) {
                Some(&k) => k,
                None => {
                    let k = a.keys.len() as u32;
                    a.keys.push(key.to_owned());
                    a.index.insert(key.to_owned(), k);
                    k
                }
            };
            if a.plain.len() <= id {
                a.plain.resize_with(id + 1, Vec::new);
                a.skinned.resize_with(id + 1, Vec::new);
            }
            if var == "s" {
                a.skinned[id].push(k)
            } else {
                a.plain[id].push(k)
            }
        }
        let ids = |s: &str| -> Vec<u16> {
            if s == "-" {
                Vec::new()
            } else {
                s.split(',').filter_map(|v| v.parse().ok()).collect()
            }
        };
        for line in cells.lines() {
            let mut it = line.split_ascii_whitespace();
            let (Some("c"), Some(x), Some(y), Some(all), Some(plain)) =
                (it.next(), it.next(), it.next(), it.next(), it.next())
            else {
                continue;
            };
            let (Ok(x), Ok(y)) = (x.parse(), y.parse()) else {
                continue;
            };
            a.cells.insert((x, y), (ids(all), ids(plain)));
        }
        a
    }

    /// The key indices of cell `c`'s objects.
    fn cell_keys(&self, c: (i32, i32), out: &mut Vec<u32>) {
        let Some((all, plain)) = self.cells.get(&c) else {
            return;
        };
        for &e in all {
            let e = usize::from(e);
            out.extend(self.plain.get(e).into_iter().flatten());
            out.extend(self.skinned.get(e).into_iter().flatten());
        }
        for &e in plain {
            out.extend(self.plain.get(usize::from(e)).into_iter().flatten());
        }
    }

    /// The key indices of the cells within `r` m of `p`.
    fn within(&self, p: [f32; 3], r: f32) -> HashSet<u32> {
        let c = crate::place::cell_of(p);
        let reach = (r / CELL_XY).ceil() as i32 + 1;
        let mut out = HashSet::new();
        let mut ids = Vec::new();
        for dx in -reach..=reach {
            for dy in -reach..=reach {
                if horizontal((c.0 + dx, c.1 + dy, 0), p) > r + CELL_XY * 0.71 {
                    continue;
                }
                ids.clear();
                self.cell_keys((c.0 + dx, c.1 + dy), &mut ids);
                out.extend(ids.iter().copied());
            }
        }
        out
    }
}

/// Most pipelines handed over in a run (`LARP_CHUNKS_MAX`, default 8000).
fn budget() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LARP_CHUNKS_MAX")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(8000)
    })
}

/// Asked for within this many seconds of entering the world: general.
const ENTRY_SECS: f64 = 30.0;
/// Seen in cells this far apart: general.
const SPREAD_M: f32 = 100.0;
const GENERAL_FILE: &str = "chunk-general.txt";

/// General pipelines (see the module's notes), with the ones not on disk yet.
struct General {
    keys: HashSet<String>,
    fresh: Vec<(String, &'static str)>,
}
static GENERAL: Mutex<Option<General>> = Mutex::new(None);
/// General keys added this run, by why: entry, spread.
static GENERAL_NEW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When the player's position was first known in this run (world entry).
static ENTERED: OnceLock<Instant> = OnceLock::new();

fn with_general<R>(f: impl FnOnce(&mut General) -> R) -> R {
    let mut g = GENERAL.lock().unwrap_or_else(|e| e.into_inner());
    let g = g.get_or_insert_with(|| {
        let mut keys = HashSet::new();
        if let Some(dir) = super::blobs::dir()
            && let Ok(text) = std::fs::read_to_string(dir.join(GENERAL_FILE))
        {
            for line in text.lines() {
                if let Some(key) = line.split_ascii_whitespace().next() {
                    keys.insert(key.to_owned());
                }
            }
        }
        tracing::info!(keys = keys.len(), "pipeline chunks: general pipelines read");
        General {
            keys,
            fresh: Vec::new(),
        }
    });
    f(g)
}

/// Adds `key` to the general pipelines; `why` 0 entry, 1 spread.
fn general_add(key: &str, why: usize) {
    const WHY: [&str; 2] = ["entry", "spread"];
    let added = with_general(|g| {
        let added = g.keys.insert(key.to_owned());
        if added {
            g.fresh.push((key.to_owned(), WHY[why]));
        }
        added
    });
    if added {
        GENERAL_NEW[why].fetch_add(1, Relaxed);
    }
}

/// Whether cells lie [`SPREAD_M`] or more apart (their bounding box's diagonal).
fn spread(cells: &[Cell]) -> bool {
    let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    for c in cells {
        x0 = x0.min(c.0);
        x1 = x1.max(c.0);
        y0 = y0.min(c.1);
        y1 = y1.max(c.1);
    }
    let dx = (x1 - x0) as f32 * CELL_XY;
    let dy = (y1 - y0) as f32 * CELL_XY;
    cells.len() > 1 && (dx * dx + dy * dy).sqrt() >= SPREAD_M
}

/// Hands the general pipelines to the workers (at the menu).
fn ahead_general() {
    let keys: Vec<String> = with_general(|g| g.keys.iter().cloned().collect());
    let [mut queued, mut made, mut unknown] = [0u32; 3];
    let mut full = false;
    {
        let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        let ahead = ahead.get_or_insert_with(HashMap::new);
        let at = Instant::now();
        for key in keys {
            if ahead.contains_key(&key) {
                continue;
            }
            if ahead.len() >= budget() {
                full = true;
                break;
            }
            match super::make::ahead(&key, true) {
                Ahead::Queued => {
                    ahead.insert(key, ([0.0; 3], at));
                    QUEUED_AHEAD.fetch_add(1, Relaxed);
                    queued += 1;
                }
                Ahead::Made => made += 1,
                Ahead::Unknown => unknown += 1,
            }
        }
    }
    tracing::info!(
        queued,
        made_already = made,
        not_created_by_the_title = unknown,
        budget_full = full,
        "pipeline chunks: general pipelines handed over at the menu"
    );
}

/// When the chunks' thread started (the lists' seconds).
static T0: OnceLock<Instant> = OnceLock::new();

fn secs() -> f64 {
    T0.get().map_or(0.0, |t| t.elapsed().as_secs_f64())
}

struct Library {
    cells: HashMap<Cell, HashSet<String>>,
    /// The cells each key is in.
    key_cells: HashMap<String, Vec<Cell>>,
    /// Pairs not on disk yet.
    fresh: Vec<(Cell, String)>,
    keys: usize,
}

static LIBRARY: Mutex<Option<Library>> = Mutex::new(None);
/// Keys handed to the workers ahead of a draw, with where the player stood
/// and when.
static AHEAD: Mutex<Option<HashMap<String, ([f32; 3], Instant)>>> = Mutex::new(None);

/// Rows for `chunk-asks.tsv`, written by the chunks' thread ([`flush`]).
static ASKS: Mutex<Vec<String>> = Mutex::new(Vec::new());

static QUEUED_AHEAD: AtomicU64 = AtomicU64::new(0);
static MADE_AHEAD: AtomicU64 = AtomicU64::new(0);
/// Handed over, never made, and taken off the queue out of range ([`prune`]).
static DROPPED_AHEAD: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// First uses made before they were asked for, not ahead by place (compute
/// pipelines, ones the hot set or the background pre-warm kept): not
/// written down, nothing to make ahead.
static MADE_OTHERWISE: AtomicU64 = AtomicU64::new(0);
static NOTED: AtomicU64 = AtomicU64::new(0);
static NO_POSITION: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

fn with_library<R>(f: impl FnOnce(&mut Library) -> R) -> Option<R> {
    // Library-less (`LARP_CHUNKS_ATLAS=only`): the learned library is not
    // read, learned, nor written (the general set still is).
    if atlas_only() {
        return None;
    }
    let mut lib = LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    if lib.is_none() {
        let dir = super::blobs::dir()?;
        let mut cells: HashMap<Cell, HashSet<String>> = HashMap::new();
        let mut key_cells: HashMap<String, Vec<Cell>> = HashMap::new();
        let mut keys = 0;
        if let Ok(text) = std::fs::read_to_string(dir.join(FILE)) {
            for line in text.lines() {
                let mut it = line.split_ascii_whitespace();
                let (Some(x), Some(y), Some(z), Some(key)) =
                    (it.next(), it.next(), it.next(), it.next())
                else {
                    continue;
                };
                let (Ok(x), Ok(y), Ok(z)) = (x.parse(), y.parse(), z.parse()) else {
                    continue;
                };
                if cells.entry((x, y, z)).or_default().insert(key.to_owned()) {
                    keys += 1;
                    key_cells.entry(key.to_owned()).or_default().push((x, y, z));
                }
            }
        }
        tracing::info!(
            cells = cells.len(),
            pairs = keys,
            "pipeline chunks: library read"
        );
        *lib = Some(Library {
            cells,
            key_cells,
            fresh: Vec::new(),
            keys,
        });
    }
    lib.as_mut().map(f)
}

/// A draw or dispatch asked for the pipeline with `key` for the first time
/// in this run (`make::ready`); `made` whether it was made already.
pub(crate) fn note(key: &str, made: bool) {
    if !on() || !STARTED.load(Relaxed) {
        return;
    }
    let ahead = AHEAD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|a| a.get(key).copied());
    let kind = match (ahead.is_some(), made) {
        (true, true) => {
            HITS.fetch_add(1, Relaxed);
            "ready"
        }
        (true, false) => {
            LATE.fetch_add(1, Relaxed);
            "late"
        }
        (false, true) => {
            MADE_OTHERWISE.fetch_add(1, Relaxed);
            "made_otherwise"
        }
        (false, false) => {
            MISSES.fetch_add(1, Relaxed);
            "not_ahead"
        }
    };
    let Some((p, car)) = crate::place::player() else {
        NO_POSITION.fetch_add(1, Relaxed);
        return;
    };
    let cell = crate::place::cell_of(p);
    let record = kind != "made_otherwise";
    let (nearest, spread_now) = with_library(|lib| {
        let nearest = nearest_known(lib, key, p);
        let mut spread_now = false;
        if record && lib.cells.entry(cell).or_default().insert(key.to_owned()) {
            lib.keys += 1;
            lib.fresh.push((cell, key.to_owned()));
            let cells = lib.key_cells.entry(key.to_owned()).or_default();
            cells.push(cell);
            spread_now = spread(cells);
            NOTED.fetch_add(1, Relaxed);
        }
        (nearest, spread_now)
    })
    .unwrap_or((None, false));
    if record
        && ENTERED
            .get()
            .is_some_and(|t| t.elapsed().as_secs_f64() < ENTRY_SECS)
    {
        general_add(key, 0);
    } else if spread_now {
        general_add(key, 1);
    }
    ask_row(kind, p, car, nearest, ahead, key);
}

/// How far the nearest cell the library has `key` in is from `p`
/// (horizontally, to the cell's middle), m.
fn nearest_known(lib: &Library, key: &str, p: [f32; 3]) -> Option<f32> {
    lib.key_cells
        .get(key)?
        .iter()
        .map(|c| horizontal(*c, p))
        .min_by(f32::total_cmp)
}

fn horizontal(c: Cell, p: [f32; 3]) -> f32 {
    crate::place::to_cell((c.0, c.1), [p[0], p[1]])
}

fn ask_row(
    kind: &str,
    p: [f32; 3],
    car: bool,
    nearest: Option<f32>,
    ahead: Option<([f32; 3], Instant)>,
    key: &str,
) {
    let (lead_m, lead_s) = ahead.map_or((String::new(), String::new()), |(q, at)| {
        let d = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt();
        (
            format!("{d:.1}"),
            format!("{:.2}", at.elapsed().as_secs_f64()),
        )
    });
    let row = format!(
        "{:.2}\t{:.1}\t{:.1}\t{:.1}\t{}\t{kind}\t{}\t{lead_m}\t{lead_s}\t{key}\n",
        secs(),
        p[0],
        p[1],
        p[2],
        u8::from(car),
        nearest.map_or(String::new(), |d| format!("{d:.1}")),
    );
    ASKS.lock().unwrap_or_else(|e| e.into_inner()).push(row);
}

const ASKS_FILE: &str = "chunk-asks.tsv";

/// Starts this run's list with its header.
fn begin_lists() {
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    let _ = std::fs::write(
        dir.join(ASKS_FILE),
        "t_s\tx\ty\tz\tin_vehicle\tkind\tnearest_known_m\tlead_m\tlead_s\tkey\n",
    );
}

/// Writes the rows gathered since the last call.
fn flush() {
    let rows = std::mem::take(&mut *ASKS.lock().unwrap_or_else(|e| e.into_inner()));
    if rows.is_empty() {
        return;
    }
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(ASKS_FILE))
        .and_then(|mut f| f.write_all(rows.concat().as_bytes()));
}

/// Takes the pipelines handed over and not made yet whose places are all
/// out of the keep range of `p` off the workers' queue, and out of the
/// budget. (In one run of the Atlas Package the budget filled at 150 s and
/// nothing was made ahead for the rest of the drive.)
fn prune(p: [f32; 3], car: bool) {
    let keep_r = crate::place::keep_m(car);
    let general: HashSet<String> = with_general(|g| g.keys.clone());
    let atlas_near = atlas().map(|a| (a, a.within(p, keep_r)));
    let near_lib: HashSet<String> = with_library(|lib| {
        lib.key_cells
            .iter()
            .filter(|(_, cells)| cells.iter().any(|c| horizontal(*c, p) < keep_r))
            .map(|(k, _)| k.clone())
            .collect()
    })
    .unwrap_or_default();
    let mut dropped = 0u64;
    if let Some(ahead) = AHEAD.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        ahead.retain(|key, (at, _)| {
            let d = ((at[0] - p[0]).powi(2) + (at[1] - p[1]).powi(2)).sqrt();
            if d < keep_r || general.contains(key) || near_lib.contains(key) {
                return true;
            }
            let in_atlas = atlas_near
                .as_ref()
                .is_some_and(|(a, near)| a.index.get(key).is_some_and(|k| near.contains(k)));
            if in_atlas || !super::make::drop_ahead(key) {
                return true;
            }
            dropped += 1;
            false
        });
    }
    if dropped > 0 {
        DROPPED_AHEAD.fetch_add(dropped, Relaxed);
        tracing::info!(
            dropped,
            dropped_total = DROPPED_AHEAD.load(Relaxed),
            x = format_args!("{:.0}", p[0]),
            y = format_args!("{:.0}", p[1]),
            "pipeline chunks: handed over, not made yet, out of range: taken off the queue"
        );
    }
}

/// Appends the pairs and the general keys not on disk yet.
pub(crate) fn save() {
    if !on() {
        return;
    }
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    save_general(dir);
    let fresh = with_library(|lib| std::mem::take(&mut lib.fresh)).unwrap_or_default();
    if fresh.is_empty() {
        return;
    }
    let mut text = String::new();
    for ((x, y, z), key) in &fresh {
        text.push_str(&format!("{x} {y} {z} {key}\n"));
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE))
        .and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, "pipeline chunks: library not saved");
        with_library(|lib| lib.fresh.extend(fresh));
    }
}

/// Appends the general keys not on disk yet (`key why` per line).
fn save_general(dir: &std::path::Path) {
    let fresh = with_general(|g| std::mem::take(&mut g.fresh));
    if fresh.is_empty() {
        return;
    }
    let mut text = String::new();
    for (key, why) in &fresh {
        text.push_str(&format!("{key} {why}\n"));
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(GENERAL_FILE))
        .and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, "pipeline chunks: general pipelines not saved");
        with_general(|g| g.fresh.extend(fresh));
    }
}

/// A pipeline handed over was made (by a chunk worker, `make::ahead`).
pub(super) fn made_ahead() {
    MADE_AHEAD.fetch_add(1, Relaxed);
}

/// Starts the place thread when a part that works by place is on
/// (`crate::place::wanted`); called by the app once the player's position
/// is read for it (`crate::place::set_player`). Once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !crate::place::wanted() {
            return;
        }
        let _ = T0.set(Instant::now());
        if on() {
            begin_lists();
        }
        let spawned = std::thread::Builder::new().name("larp-chunks".into()).spawn(run);
        match spawned {
            Ok(_) if on() => tracing::info!(
                budget = budget(),
                atlas = atlas_on(),
                library_less = atlas_only(),
                "pipeline chunks: on (beta); near ring 50 m on foot / 100 m in a vehicle, far ring 100 m / 150 m"
            ),
            Ok(_) => tracing::info!("place thread: on (the mid-layer or the texture links work by place)"),
            Err(e) => tracing::warn!(error = %e, "pipeline chunks: no thread"),
        }
    });
}

fn run() {
    crate::host::background_thread();
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows_sys::Win32::System::Threading::*;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut last_cell: Option<(Cell, bool, Option<Cell>)> = None;
    let mut last_said = Instant::now() - Duration::from_secs(10);
    let mut last_report = Instant::now();
    let mut last_pos: Option<([f32; 3], Instant)> = None;
    let mut last_rescan = Instant::now();
    let mut warmed_last = false;
    let mut last_saved = Instant::now();
    let mut last_flush = Instant::now();
    let mut last_prune = Instant::now();
    let mut last_learned_saved = Instant::now();
    if on() {
        // Read here, not at a first ask on a title thread ([`note`]).
        with_library(|_| ());
        with_general(|_| ());
        let _ = atlas();
    }
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if last_flush.elapsed() >= Duration::from_secs(2) {
            last_flush = Instant::now();
            flush();
        }
        // The mid-layer's drop order, off the handles' lock.
        crate::texplaces::tick();
        if !on() {
            // The other parts only: the position for them.
            crate::place::publish(if super::make::holding() {
                None
            } else {
                crate::place::latest()
            });
            continue;
        }
        if super::make::holding() {
            crate::place::publish(None);
            // At the menu: the general ones first, needed wherever the save
            // starts; then the cells around where the last run ended, where
            // its save most likely starts the next.
            if !warmed_last && super::make::listed_queued() {
                warmed_last = true;
                ahead_general();
                if let Some(p) = read_last() {
                    ahead_led(p, false, None, "the last run's position, at the menu");
                }
            }
            continue;
        }
        let now = Instant::now();
        let got = crate::place::latest();
        if !STARTED.load(Relaxed) && got.is_some() {
            let _ = ENTERED.set(Instant::now());
            STARTED.store(true, Relaxed);
        }
        crate::place::publish(got);
        if now - last_said >= Duration::from_secs(2) {
            last_said = now;
            match got {
                Some((p, car)) => {
                    let speed = last_pos.map_or(0.0, |(q, at): ([f32; 3], Instant)| {
                        let d =
                            ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2))
                                .sqrt();
                        d / (now - at).as_secs_f32().max(0.001)
                    });
                    last_pos = Some((p, now));
                    let c = crate::place::cell_of(p);
                    tracing::debug!(
                        x = format_args!("{:.1}", p[0]),
                        y = format_args!("{:.1}", p[1]),
                        z = format_args!("{:.1}", p[2]),
                        in_vehicle = car,
                        speed_m_s = format_args!("{speed:.1}"),
                        cell = format_args!("{},{},{}", c.0, c.1, c.2),
                        "pipeline chunks: player"
                    );
                }
                None => tracing::debug!("pipeline chunks: no player position"),
            }
        }
        if now - last_report >= Duration::from_secs(30) {
            last_report = now;
            report();
        }
        let Some((p, car)) = got else { continue };
        if now - last_saved >= Duration::from_secs(5) {
            last_saved = now;
            save_last(p);
        }
        // The title is often ended by force: keep what was learned on disk.
        if now - last_learned_saved >= Duration::from_secs(30) {
            last_learned_saved = now;
            save();
        }
        if now - last_prune >= Duration::from_secs(5) {
            last_prune = now;
            prune(p, car);
        }
        let here = crate::place::now();
        let lead = here.and_then(|n| n.lead);
        let c = crate::place::cell_of(p);
        let lead_cell = here.and_then(|n| n.lead_cell);
        // A new cell (or the point ahead in one), or a while in one.
        if last_cell == Some((c, car, lead_cell)) && now - last_rescan < Duration::from_secs(5) {
            continue;
        }
        last_cell = Some((c, car, lead_cell));
        last_rescan = now;
        ahead_led(p, car, lead, "moved");
    }
}

/// Hands the pipelines of the cells around `p` to the workers, with the
/// rings laid around `p + lead` too (`crate::place`): a cell is near or far
/// by the nearer of the two, and comes after those at the same distance from
/// the player by half the lead.
fn ahead_led(p: [f32; 3], car: bool, lead: Option<[f32; 2]>, why: &str) {
    let (near, far) = rings(car);
    let c = crate::place::cell_of(p);
    let reach = (far / CELL_XY).ceil() as i32 + 1;
    let q = lead.map(|l| [p[0] + l[0], p[1] + l[1], p[2]]);
    let lead_len = lead.map_or(0.0, |l| l[0].hypot(l[1]));
    // The cells to look at: around the player and the point ahead.
    let (lo, hi) = match q {
        Some(q) => {
            let qc = crate::place::cell_of(q);
            (
                (c.0.min(qc.0) - reach, c.1.min(qc.1) - reach),
                (c.0.max(qc.0) + reach, c.1.max(qc.1) + reach),
            )
        }
        None => ((c.0 - reach, c.1 - reach), (c.0 + reach, c.1 + reach)),
    };
    let place = |cell: Cell| {
        ring_of(
            horizontal(cell, p),
            q.map_or(f32::INFINITY, |q| horizontal(cell, q)),
            lead_len,
            near,
            far,
        )
    };
    // (sort distance, near, keys).
    let mut wanted: Vec<(f32, bool, Vec<String>)> = Vec::new();
    with_library(|lib| {
        for x in lo.0..=hi.0 {
            for y in lo.1..=hi.1 {
                let Some((d, is_near)) = place((x, y, 0)) else {
                    continue;
                };
                // Floors above and below: two either way near, one far.
                let dz = if is_near { 2 } else { 1 };
                for z in -dz..=dz {
                    if let Some(keys) = lib.cells.get(&(x, y, c.2 + z)) {
                        wanted.push((
                            d + z.unsigned_abs() as f32 * CELL_Z,
                            is_near,
                            keys.iter().cloned().collect(),
                        ));
                    }
                }
            }
        }
    });
    // The Atlas's keys of the same cells (all floors: its cells are x, y
    // only), after the library's at the same distance.
    let mut atlas_keys = 0usize;
    if let Some(a) = atlas() {
        let mut ids = Vec::new();
        for x in lo.0..=hi.0 {
            for y in lo.1..=hi.1 {
                let Some((d, is_near)) = place((x, y, 0)) else {
                    continue;
                };
                ids.clear();
                a.cell_keys((x, y), &mut ids);
                if ids.is_empty() {
                    continue;
                }
                atlas_keys += ids.len();
                wanted.push((
                    d + 0.01,
                    is_near,
                    ids.iter().map(|&k| a.keys[k as usize].clone()).collect(),
                ));
            }
        }
    }
    wanted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let cells = wanted.len();
    let [mut near_new, mut far_new, mut known, mut made, mut unknown] = [0u32; 5];
    let mut full = false;
    {
        let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        let ahead = ahead.get_or_insert_with(HashMap::new);
        let at = Instant::now();
        'cells: for (_, is_near, keys) in wanted {
            for key in keys {
                if ahead.contains_key(&key) {
                    known += 1;
                    continue;
                }
                if ahead.len() >= budget() {
                    full = true;
                    break 'cells;
                }
                match super::make::ahead(&key, is_near) {
                    Ahead::Queued => {
                        ahead.insert(key, (p, at));
                        QUEUED_AHEAD.fetch_add(1, Relaxed);
                        if is_near { near_new += 1 } else { far_new += 1 }
                    }
                    Ahead::Made => made += 1,
                    Ahead::Unknown => unknown += 1,
                }
            }
        }
    }
    if near_new + far_new > 0 || full {
        tracing::info!(
            why,
            x = format_args!("{:.0}", p[0]),
            y = format_args!("{:.0}", p[1]),
            z = format_args!("{:.0}", p[2]),
            in_vehicle = car,
            lead_m = format_args!("{lead_len:.0}"),
            cells_with_pipelines = cells,
            atlas_keys_around = atlas_keys,
            queued_near = near_new,
            queued_far = far_new,
            queued_before = known,
            made_already = made,
            not_created_by_the_title = unknown,
            budget_full = full,
            "pipeline chunks: ahead"
        );
    }
}

/// The near and the far ring, m: on foot, in a vehicle.
fn rings(car: bool) -> (f32, f32) {
    if car { (100.0, 150.0) } else { (50.0, 100.0) }
}

/// Where a cell `d` m from the player and `dq` m from the point ahead (of a
/// lead `lead_len` m long) falls: its sort distance and whether it is in the
/// near ring; none past the far ring of both.
fn ring_of(d: f32, dq: f32, lead_len: f32, near: f32, far: f32) -> Option<(f32, bool)> {
    let pad = CELL_XY * 0.71;
    if d.min(dq) > far + pad {
        return None;
    }
    Some((d.min(dq + lead_len * 0.5), d.min(dq) <= near + pad))
}

const LAST_FILE: &str = "chunk-last-position.txt";

/// The last position of the run, for the next start's menu ([`run`]).
fn save_last(p: [f32; 3]) {
    if let Some(dir) = super::blobs::dir() {
        let _ = std::fs::write(dir.join(LAST_FILE), format!("{} {} {}\n", p[0], p[1], p[2]));
    }
}

fn read_last() -> Option<[f32; 3]> {
    parse_last(&std::fs::read_to_string(super::blobs::dir()?.join(LAST_FILE)).ok()?)
}

fn parse_last(text: &str) -> Option<[f32; 3]> {
    let v: Vec<f32> = text
        .split_ascii_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect();
    (v.len() == 3 && v.iter().all(|f| f.is_finite())).then(|| [v[0], v[1], v[2]])
}

fn report() {
    let (cells, pairs) = with_library(|lib| (lib.cells.len(), lib.keys)).unwrap_or((0, 0));
    let (from_tick, from_camera) = crate::place::sources();
    tracing::info!(
        positions_from_script_tick = from_tick,
        positions_from_camera = from_camera,
        library_cells = cells,
        library_pairs = pairs,
        noted_this_run = NOTED.load(Relaxed),
        queued_ahead = QUEUED_AHEAD.load(Relaxed),
        made_ahead = MADE_AHEAD.load(Relaxed),
        first_uses_ready = HITS.load(Relaxed),
        first_uses_ahead_not_ready = LATE.load(Relaxed),
        first_uses_not_ahead = MISSES.load(Relaxed),
        first_uses_made_otherwise = MADE_OTHERWISE.load(Relaxed),
        first_uses_without_position = NO_POSITION.load(Relaxed),
        dropped_ahead_out_of_range = DROPPED_AHEAD.load(Relaxed),
        general = with_general(|g| g.keys.len()),
        general_new_entry = GENERAL_NEW[0].load(Relaxed),
        general_new_spread = GENERAL_NEW[1].load(Relaxed),
        held_ahead = AHEAD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, HashMap::len),
        private_gb = format_args!("{:.2}", crate::host::private_resident() as f64 / 1e9),
        budget = budget(),
        "pipeline chunks: since the start"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_atlas_tables_parse() {
        let effects = "e 0 p aaaa\ne 0 s bbbb\ne 2 p cccc\ne 2 p aaaa\ne 70000 p dddd\njunk line\n";
        let cells = "c 0 0 0 -\nc 1 0 - 2\nc 2 0 0,2 2\nc x y - -\n";
        let a = Atlas::parse(effects, cells);
        // `dddd` names an effect past u16: left out.
        assert_eq!(a.keys, ["aaaa", "bbbb", "cccc"]);
        let keys = |c: (i32, i32)| {
            let mut ids = Vec::new();
            a.cell_keys(c, &mut ids);
            let mut keys: Vec<&str> = ids.iter().map(|&k| a.keys[k as usize].as_str()).collect();
            keys.sort_unstable();
            keys
        };
        // A boned drawable's effect brings both variants.
        assert_eq!(keys((0, 0)), ["aaaa", "bbbb"]);
        // A plain drawable's effect brings only its non-skinned passes.
        assert_eq!(keys((1, 0)), ["aaaa", "cccc"]);
        assert!(keys((5, 5)).is_empty());
        assert_eq!(a.cells.len(), 3);
    }

    #[test]
    fn within_takes_the_cells_in_range_only() {
        let a = Atlas::parse("e 0 p near\ne 1 p far\n", "c 0 0 0 -\nc 20 0 1 -\n");
        let got = a.within([12.5, 12.5, 0.0], 100.0);
        assert!(got.contains(&a.index["near"]));
        assert!(!got.contains(&a.index["far"]));
    }

    #[test]
    fn rings_by_the_nearer_of_the_player_and_the_point_ahead() {
        let (near, far) = rings(false);
        assert_eq!(
            ring_of(10.0, f32::INFINITY, 0.0, near, far),
            Some((10.0, true))
        );
        assert_eq!(
            ring_of(90.0, f32::INFINITY, 0.0, near, far).map(|r| r.1),
            Some(false)
        );
        assert_eq!(ring_of(500.0, f32::INFINITY, 0.0, near, far), None);
        // Far from the player, at the point ahead: near, sorted after the
        // player's own cells by half the lead.
        let (near, far) = rings(true);
        let (d, is_near) = ring_of(240.0, 0.0, 240.0, near, far).unwrap();
        assert!(is_near);
        assert!((d - 120.0).abs() < 1e-3);
    }

    #[test]
    fn spread_needs_cells_far_apart() {
        assert!(!spread(&[(0, 0, 0)]));
        assert!(!spread(&[(0, 0, 0), (1, 1, 0)]));
        assert!(spread(&[(0, 0, 0), (4, 0, 0)]));
    }

    #[test]
    fn the_last_position_reads_back() {
        assert_eq!(parse_last("1.5 -2 30\n"), Some([1.5, -2.0, 30.0]));
        assert_eq!(parse_last("1 2"), None);
        assert_eq!(parse_last("1 NaN 3"), None);
    }
}
