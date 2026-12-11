// Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
//! The Atlas mid-layer's budget: which kept mip textures leave the card first
//! when larp's limit says bytes must go (`crate::mips` `Store::trim`), chosen
//! by where each texture is used instead of by age (`docs/atlas.md`;
//! steps M1, M2, M5; C13 + C14 + C36).
//!
//! - **Atlas texture layer (`crate::texatlas`):** object-mapped places from
//!   `atlas-textures.txt` (268k+ textures) are consulted first.
//! - **Fine-level learning:** `seen(content, first)` learns the player's cell
//!   only at fine hand-outs or growths (`first <= FINE_FIRST`), never from
//!   coarse distant hand-outs (`coarse_not_learned`). Stored in
//!   `tex-places-v2.tsv`.
//! - **Range by mip level:** a kept level set of first level `f` has keep
//!   range `keep_m * 2^min(f, 3)` (300 m on foot / 400 m in a vehicle; each
//!   title band doubles the distance). A `far` drop also requires the texture
//!   to be kept for at least [`MIN_AGE_FRAMES`]; younger textures are
//!   protected at the back of `general` so freshly-streamed textures are never
//!   evicted ahead of old general textures.
//! - **General families:** cells [`GENERAL_M`] apart, [`MOST_CELLS`] full, or
//!   a mip file in `tex-general-pools.txt` (peds, vehicles, weapons, vfx, ui,
//!   lighting, graphics).
//! - **Off-lock ordering:** [`tick`] runs on the place thread (~4 Hz), taking
//!   a quick snapshot under the handles' lock and ranking with squared
//!   distances completely off the lock.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const FILE: &str = "tex-places-v2.tsv";
/// Mip files of the general families (`path_hash<TAB>pool`), written by
/// the Atlas Package's tooling from the texture links (`tools/atlas/`).
const POOLS_FILE: &str = "tex-general-pools.txt";
const CELL: f32 = crate::place::CELL_XY;
/// Cells kept per texture.
const MOST_CELLS: usize = 16;
/// A texture whose cells span this many metres (their box's diagonal) is general.
const GENERAL_M: f32 = 300.0;
/// Hand-outs and growths at this first level or finer teach a place.
pub(crate) const FINE_FIRST: u32 = 1;
/// Frames a texture is kept before it may go as far (younger: protected).
const MIN_AGE_FRAMES: u64 = 150;
/// Frames an unknown texture is kept before it may leave in `unknown` (~20 s).
const UNKNOWN_MIN_AGE_FRAMES: u64 = 600;
/// Seconds between orders when nothing else asks for one.
const REORDER_S: u64 = 3;
/// Dropped names remembered for [`asked_again`].
const MOST_DROPPED: usize = 200_000;

/// Whether the mid-layer budget is on: by default; `LARP_MIDLAYER_BUDGET=0`
/// turns it off.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::place::default_on(std::env::var("LARP_MIDLAYER_BUDGET").ok().as_deref());
        if on {
            tracing::info!(
                "mid-layer budget (on by default; LARP_MIDLAYER_BUDGET=0 turns it off): kept textures leave by place (far first, near last, range x 2^first), learned in {FILE}"
            );
        }
        on
    })
}

#[derive(Clone, Default)]
pub(crate) struct Place {
    pub(crate) cells: Vec<(i32, i32)>,
    pub(crate) general: bool,
}

#[derive(Default)]
struct Places {
    map: HashMap<(u32, u32), Place>,
    /// Mip files of the general families ([`POOLS_FILE`]).
    pools: HashSet<u32>,
    /// Places added or changed since the last write.
    changed: u64,
}

static PLACES: Mutex<Option<Places>> = Mutex::new(None);

fn with_places<R>(f: impl FnOnce(&mut Places) -> R) -> R {
    let mut g = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(read))
}

fn read() -> Places {
    let mut map = HashMap::new();
    if let Some(dir) = crate::pipeline::blobs_dir()
        && let Ok(text) = std::fs::read_to_string(dir.join(FILE))
    {
        for line in text.lines() {
            if let Some((key, place)) = parse(line) {
                map.insert(key, place);
            }
        }
    }
    let mut pools = HashSet::new();
    if let Some(dir) = crate::pipeline::blobs_dir()
        && let Ok(text) = std::fs::read_to_string(dir.join(POOLS_FILE))
    {
        for line in text.lines() {
            if let Some(h) = line
                .split('\t')
                .next()
                .and_then(|h| u32::from_str_radix(h.trim(), 16).ok())
            {
                pools.insert(h);
            }
        }
    }
    let general = map.values().filter(|p| p.general).count();
    tracing::info!(
        textures = map.len(),
        general,
        general_files = pools.len(),
        "mid-layer budget: texture places read"
    );
    Places {
        map,
        pools,
        changed: 0,
    }
}

/// `path_hash<TAB>index<TAB>G` or `path_hash<TAB>index<TAB>x,y;x,y...` (cells).
pub(crate) fn parse(line: &str) -> Option<((u32, u32), Place)> {
    let mut f = line.split('\t');
    let path = u32::from_str_radix(f.next()?, 16).ok()?;
    let index = f.next()?.parse().ok()?;
    let rest = f.next()?;
    let place = if rest == "G" {
        Place {
            cells: Vec::new(),
            general: true,
        }
    } else {
        let cells: Vec<(i32, i32)> = rest
            .split(';')
            .filter_map(|c| {
                let (x, y) = c.split_once(',')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            })
            .take(MOST_CELLS)
            .collect();
        if cells.is_empty() {
            return None;
        }
        Place {
            cells,
            general: false,
        }
    };
    Some(((path, index), place))
}

fn format(key: (u32, u32), p: &Place) -> String {
    if p.general {
        return format!("{:08x}\t{}\tG\n", key.0, key.1);
    }
    let cells: Vec<String> = p.cells.iter().map(|c| format!("{},{}", c.0, c.1)).collect();
    format!("{:08x}\t{}\t{}\n", key.0, key.1, cells.join(";"))
}

fn spread(cells: &[(i32, i32)]) -> f32 {
    let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    for c in cells {
        x0 = x0.min(c.0);
        x1 = x1.max(c.0);
        y0 = y0.min(c.1);
        y1 = y1.max(c.1);
    }
    let dx = (x1 - x0) as f32 * CELL;
    let dy = (y1 - y0) as f32 * CELL;
    (dx * dx + dy * dy).sqrt()
}

/// Adds `cell` to `place`; whether it changed.
fn add_cell(place: &mut Place, cell: (i32, i32)) -> bool {
    if place.general || place.cells.contains(&cell) {
        return false;
    }
    place.cells.push(cell);
    if place.cells.len() >= MOST_CELLS || spread(&place.cells) >= GENERAL_M {
        place.general = true;
        place.cells = Vec::new();
    }
    true
}

static LEARNED: AtomicU64 = AtomicU64::new(0);
static COARSE_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// A mip handle was handed out for `content` at `first`, or grew to `first`
/// (`crate::mips::hand_out`, `set_levels`): at a fine level the player's
/// cell is one of its places; a coarse one says nothing.
pub(crate) fn seen(content: Option<crate::mips::Content>, first: u32) {
    if !on() {
        return;
    }
    let Some(c) = content else { return };
    if first > FINE_FIRST {
        COARSE_SKIPPED.fetch_add(1, Relaxed);
        return;
    }
    let Some(cell) = crate::place::cell_xy_fast() else {
        return;
    };
    with_places(|ps| {
        if ps.pools.contains(&c.path) {
            return;
        }
        let place = ps.map.entry((c.path, c.index)).or_default();
        if add_cell(place, cell) {
            ps.changed += 1;
            LEARNED.fetch_add(1, Relaxed);
        }
    });
}

/// The drop classes, in the order they go ([module docs](self)); [`AGE`]
/// with the order off.
const FAR: u8 = 0;
const UNKNOWN: u8 = 1;
const GENERAL: u8 = 2;
const NEAR: u8 = 3;
pub(crate) const AGE: u8 = 4;
const CLASSES: usize = 5;
const CLASS_NAMES: [&str; CLASSES] = ["far", "unknown", "general", "near", "by_age"];

/// The keep range of a kept level set whose first level is `first`: each
/// band of the title doubles the distance, so a coarser set is wanted from
/// farther away.
fn range_m(keep: f32, first: u32) -> f32 {
    keep * f32::from(1u16 << first.min(3))
}

/// Sort key for `general` and `unknown` drops (C40): evict larger/finer mips
/// (`first = 0, 1`, ~320 KB each) before tiny shared coarse base mips
/// (`first = 2, 3`, ~11 KB each) so we free 10-30x more VRAM per drop and stop
/// the 0.9 s re-read storm of shared `first = 3` base LODs. Within each mip
/// tier, least recently kept (`since`) goes first.
#[inline]
fn tier_age_key(first: u32, since: u64) -> f32 {
    let tier = first.min(3) as f32;
    tier * 1.0e7 + (since.min(9_999_999) as f32)
}

#[inline]
fn cell_dist2(c: (i32, i32), p: [f32; 2]) -> f32 {
    let dx = c.0 as f32 * CELL + CELL * 0.5 - p[0];
    let dy = c.1 as f32 * CELL + CELL * 0.5 - p[1];
    dx * dx + dy * dy
}

/// Where the player is now, for [`Ranker::rank`]: the position, the point
/// ahead, the keep range. None: no position.
struct Ranker {
    at: Option<([f32; 2], Option<[f32; 2]>, f32)>,
}

impl Ranker {
    fn now() -> Ranker {
        let at = crate::place::now()
            .map(|n| ([n.pos[0], n.pos[1]], n.ahead(), crate::place::keep_m(n.car)));
        Ranker { at }
    }

    /// The class of the kept level set `name` (path, index, first level),
    /// kept `age` frames, and its sort key within the class (lower goes
    /// first): far and near by distance over the set's range, farthest
    /// first; the others by `since` (least recently kept first).
    fn rank(&self, places: &Places, name: (u32, u32, u32), since: u64, age: u64) -> (u8, f32) {
        let by_age = tier_age_key(name.2, since);
        let Some((p, q, keep)) = self.at else {
            return (UNKNOWN, by_age);
        };
        if places.pools.contains(&name.0) {
            return (GENERAL, by_age);
        }
        // Combine the map's place (`crate::texatlas`) and play-learned places (`places.map`):
        // if play learned this texture across > 300 m (`general`), that overrides a single
        // static map placement (fixes dynamically-spawned props/terrain).
        let learned = places.map.get(&(name.0, name.1));
        if learned.is_some_and(|p| p.general) {
            return (GENERAL, by_age);
        }
        let atlas = crate::texatlas::get((name.0, name.1));
        if atlas.is_some_and(|p| p.general) {
            return (GENERAL, by_age);
        }
        if atlas.is_none() && learned.is_none() {
            // Young unknown textures sit at the back of GENERAL (by_age) for ~20 s so
            // active unmapped textures are not evicted before old general textures.
            return if age < UNKNOWN_MIN_AGE_FRAMES {
                (GENERAL, by_age)
            } else {
                (UNKNOWN, by_age)
            };
        }
        let mut d2 = f32::INFINITY;
        for src in [atlas, learned].into_iter().flatten() {
            for &c in &src.cells {
                d2 = d2.min(cell_dist2(c, p));
                if let Some(q) = q {
                    d2 = d2.min(cell_dist2(c, q));
                }
            }
        }
        let range = range_m(keep, name.2);
        let limit = range + CELL * 0.71;
        let d = d2.sqrt();
        if d2 > limit * limit {
            if age < MIN_AGE_FRAMES {
                return (GENERAL, by_age);
            }
            return (FAR, -d / range);
        }
        (NEAR, -d / range)
    }
}

/// A drop order: the kept level sets (path, index, first) with their
/// `since`, class and distance (m; NaN unless far or near), the first to go
/// last (to pop).
pub(crate) type Order = Vec<((u32, u32, u32), u64, u8, f32)>;

/// The newest order made on the place thread, not taken yet.
static ORDER: Mutex<Option<Order>> = Mutex::new(None);
/// The last order ran out: make one at the next [`tick`].
static WANT: AtomicBool = AtomicBool::new(true);

/// The newest order, if one was made since the last take (`Store::drop_next`, under the handles' lock).
pub(crate) fn take_order() -> Option<Order> {
    ORDER.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The order in use ran out (`Store::drop_next`).
pub(crate) fn want_order() {
    WANT.store(true, Relaxed);
}

/// On the place thread, about four times a second (`pipeline::chunks`):
/// makes a new order when the player's cell changed, the last ran out, or
/// [`REORDER_S`] passed, from a copy of the kept side taken under the
/// handles' lock; the ranking and sorting run without it.
pub(crate) fn tick() {
    static LAST: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
    if !on() {
        return;
    }
    // Skip snapshotting and sorting when kept bytes are comfortably below the cap (C37).
    if !WANT.load(Relaxed) && !crate::mips::kept_near_cap() {
        return;
    }
    let generation = crate::place::generation();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let due = match *last {
            None => true,
            Some((g, at)) => {
                g != generation
                    || WANT.load(Relaxed)
                    || at.elapsed() >= Duration::from_secs(REORDER_S)
            }
        };
        if !due {
            return;
        }
        *last = Some((generation, Instant::now()));
    }
    WANT.store(false, Relaxed);
    let began = Instant::now();
    let (kept, ticks, frame) = crate::mips::kept_snapshot();
    let snap_us = u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
    SNAP_US.fetch_add(snap_us, Relaxed);
    SNAP_US_MAX.fetch_max(snap_us, Relaxed);
    if kept.is_empty() {
        return;
    }
    let began = Instant::now();
    let order = order_of(&kept, &ticks, frame);
    let us = u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
    ORDERS.fetch_add(1, Relaxed);
    ORDER_US.fetch_add(us, Relaxed);
    ORDER_US_MAX.fetch_max(us, Relaxed);
    ORDER_LEN_MAX.fetch_max(kept.len() as u64, Relaxed);
    *ORDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(order);
}

/// Orders made (off the lock), their time (µs, sum and most), the most kept
/// textures ordered at once, and the copies of the kept side (under the
/// handles' lock, µs).
static ORDERS: AtomicU64 = AtomicU64::new(0);
static ORDER_US: AtomicU64 = AtomicU64::new(0);
static ORDER_US_MAX: AtomicU64 = AtomicU64::new(0);
static ORDER_LEN_MAX: AtomicU64 = AtomicU64::new(0);
static SNAP_US: AtomicU64 = AtomicU64::new(0);
static SNAP_US_MAX: AtomicU64 = AtomicU64::new(0);

/// The frame a texture kept at `since` was kept in, from the (tick, frame)
/// samples `ticks` (oldest first); none: older than the samples.
fn frame_of(ticks: &[(u64, u64)], since: u64) -> Option<u64> {
    let i = ticks.partition_point(|&(t, _)| t <= since);
    (i > 0).then(|| ticks[i - 1].1)
}

fn order_of(kept: &[((u32, u32, u32), u64)], ticks: &[(u64, u64)], frame: u64) -> Order {
    let ranker = Ranker::now();
    let mut ranked: Vec<(u8, f32, usize)> = with_places(|places| {
        kept.iter()
            .enumerate()
            .map(|(i, &(name, since))| {
                let age = frame_of(ticks, since).map_or(u64::MAX, |f| frame.saturating_sub(f));
                let (class, key) = ranker.rank(places, name, since, age);
                (class, key, i)
            })
            .collect()
    });
    ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    let keep = ranker.at.map_or(0.0, |a| a.2);
    ranked
        .into_iter()
        .map(|(class, key, i)| {
            let (name, since) = kept[i];
            let d = if class == FAR || class == NEAR {
                -key * range_m(keep, name.2)
            } else {
                f32::NAN
            };
            (name, since, class, d)
        })
        .collect()
}

/// Names dropped, by (path, index, first level): the class each went in.
static DROPPED: Mutex<Option<HashMap<(u32, u32, u32), u8>>> = Mutex::new(None);
static DROPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static DROP_BYTES: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static AGAIN: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// A kept texture of `name` (path, index, first level) left the card in
/// `class`, its nearest place `d` m away (NaN: none).
pub(crate) fn dropped(name: (u32, u32, u32), class: u8, bytes: u64, d: f32) {
    let i = usize::from(class).min(CLASSES - 1);
    DROPS[i].fetch_add(1, Relaxed);
    DROP_BYTES[i].fetch_add(bytes, Relaxed);
    log_row("drop", name, class, bytes, d);
    let mut g = DROPPED.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() >= MOST_DROPPED {
        m.clear();
    }
    m.insert(name, class);
}

/// A change asked for `name` and found nothing in the store: counted if it
/// was dropped before.
pub(crate) fn asked_again(name: (u32, u32, u32)) {
    let mut g = DROPPED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(class) = g.as_mut().and_then(|m| m.remove(&name)) else {
        return;
    };
    drop(g);
    AGAIN[usize::from(class).min(CLASSES - 1)].fetch_add(1, Relaxed);
    log_row("again", name, class, 0, f32::NAN);
}

/// `tex-drops.tsv` beside the pipeline library, for checking the order
/// offline (`tools/atlas/midlayer_budget.py`): one row per drop
/// and per name asked for again after its drop, with the player's position.
/// Written with the order on or with `LARP_TEX_LINKS=1` (the old order's
/// rows, for A/B); the file is started anew each run.
const LOG_FILE: &str = "tex-drops.tsv";
static LOG_ROWS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOG_T0: OnceLock<Instant> = OnceLock::new();

fn log_on() -> bool {
    on() || crate::texlinks::on()
}

fn log_row(event: &str, name: (u32, u32, u32), class: u8, bytes: u64, d: f32) {
    if !log_on() {
        return;
    }
    let t = LOG_T0.get_or_init(Instant::now).elapsed().as_secs_f64();
    let (x, y, car) = match crate::place::player() {
        Some((p, car)) => (
            format!("{:.0}", p[0]),
            format!("{:.0}", p[1]),
            u8::from(car).to_string(),
        ),
        None => (String::new(), String::new(), String::new()),
    };
    let d = if d.is_finite() {
        format!("{d:.0}")
    } else {
        String::new()
    };
    let row = format!(
        "{t:.2}\t{x}\t{y}\t{car}\t{event}\t{:08x}\t{}\t{}\t{}\t{d}\t{bytes}\n",
        name.0,
        name.1,
        name.2,
        CLASS_NAMES[usize::from(class).min(CLASSES - 1)]
    );
    LOG_ROWS.lock().unwrap_or_else(|e| e.into_inner()).push(row);
}

fn write_log() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !log_on() {
        return;
    }
    let Some(dir) = crate::pipeline::blobs_dir() else {
        return;
    };
    let path = dir.join(LOG_FILE);
    if !STARTED.swap(true, Relaxed) {
        let _ = std::fs::write(
            &path,
            "t_s\tx\ty\tin_vehicle\tevent\tpath_hash\tindex\tfirst\tclass\tdistance_m\tbytes\n",
        );
    }
    let rows = std::mem::take(&mut *LOG_ROWS.lock().unwrap_or_else(|e| e.into_inner()));
    if rows.is_empty() {
        return;
    }
    use std::io::Write;
    if std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(rows.concat().as_bytes()))
        .is_err()
    {
        tracing::warn!("mid-layer budget: {LOG_FILE} rows not written");
    }
}

/// Once a second (the frame line's): the line every 30 s, the table written
/// once a minute when it grew.
pub(crate) fn second() {
    static LAST_LINE: Mutex<Option<Instant>> = Mutex::new(None);
    static LAST_SAVE: Mutex<Option<Instant>> = Mutex::new(None);
    let due = |m: &Mutex<Option<Instant>>, every: Duration| {
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let t = g.get_or_insert_with(Instant::now);
        if t.elapsed() >= every {
            *t = Instant::now();
            true
        } else {
            false
        }
    };
    write_log();
    let drops: u64 = DROPS.iter().map(|a| a.load(Relaxed)).sum();
    if (on() || drops > 0) && due(&LAST_LINE, Duration::from_secs(30)) {
        let by = |a: &[AtomicU64; CLASSES], mb: bool| {
            (0..CLASSES)
                .filter(|&i| DROPS[i].load(Relaxed) > 0)
                .map(|i| {
                    let v = a[i].load(Relaxed);
                    if mb {
                        format!("{} {:.0} MB", CLASS_NAMES[i], v as f64 / 1048576.0)
                    } else {
                        format!("{} {v}", CLASS_NAMES[i])
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (known, general) = if on() {
            with_places(|ps| (ps.map.len(), ps.map.values().filter(|p| p.general).count()))
        } else {
            (0, 0)
        };
        let orders = ORDERS.load(Relaxed);
        tracing::info!(
            order = if on() { "by place" } else { "by age" },
            atlas_known = crate::texatlas::known(),
            places_known = known,
            general,
            cells_learned_this_run = LEARNED.load(Relaxed),
            coarse_not_learned = COARSE_SKIPPED.load(Relaxed),
            orders,
            order_ms_mean = format_args!(
                "{:.2}",
                ORDER_US.load(Relaxed) as f64 / 1e3 / orders.max(1) as f64
            ),
            order_ms_most = format_args!("{:.2}", ORDER_US_MAX.load(Relaxed) as f64 / 1e3),
            copy_ms_mean = format_args!(
                "{:.2}",
                SNAP_US.load(Relaxed) as f64 / 1e3 / orders.max(1) as f64
            ),
            copy_ms_most = format_args!("{:.2}", SNAP_US_MAX.load(Relaxed) as f64 / 1e3),
            order_kept_most = ORDER_LEN_MAX.load(Relaxed),
            "mid-layer budget: kept textures dropped [{}] ({}); asked again after their drop [{}]",
            by(&DROPS, false),
            by(&DROP_BYTES, true),
            by(&AGAIN, false),
        );
    }
    if on() && due(&LAST_SAVE, Duration::from_secs(60)) {
        save();
    }
}

/// Writes the table if it changed, on a thread of its own.
fn save() {
    let Some(dir) = crate::pipeline::blobs_dir() else {
        return;
    };
    let text = {
        let mut g = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ps) = g.as_mut() else { return };
        if ps.changed == 0 {
            return;
        }
        ps.changed = 0;
        let mut text = String::with_capacity(ps.map.len() * 32);
        for (k, p) in &ps.map {
            if p.general || !p.cells.is_empty() {
                text.push_str(&format(*k, p));
            }
        }
        text
    };
    let path = dir.join(FILE);
    let _ = std::thread::Builder::new()
        .name("larp tex places".into())
        .spawn(move || {
            let tmp = path.with_extension("tsv.tmp");
            if std::fs::write(&tmp, text)
                .and_then(|()| std::fs::rename(&tmp, &path))
                .is_err()
            {
                tracing::warn!("mid-layer budget: {FILE} not written");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_reads_back() {
        let p = Place {
            cells: vec![(-100, -240), (-101, -240)],
            general: false,
        };
        let line = format((0xab12, 7), &p);
        let (k, q) = parse(line.trim_end()).unwrap();
        assert_eq!(k, (0xab12, 7));
        assert_eq!(q.cells, p.cells);
        let (_, g) = parse("0000ab12\t7\tG").unwrap();
        assert!(g.general);
    }

    #[test]
    fn far_apart_cells_make_it_general() {
        let mut p = Place::default();
        assert!(add_cell(&mut p, (0, 0)));
        assert!(!add_cell(&mut p, (0, 0)));
        assert!(add_cell(&mut p, (5, 5)));
        assert!(!p.general);
        assert!(add_cell(&mut p, (12, 0)));
        assert!(p.general);
        let mut p = Place::default();
        for i in 0..MOST_CELLS as i32 {
            add_cell(&mut p, (i % 4, i / 4));
        }
        assert!(p.general);
    }

    #[test]
    fn far_ones_go_first_near_ones_last() {
        let mut places = Places::default();
        places.map.insert(
            (1, 0),
            Place {
                cells: vec![(40, 0)],
                general: false,
            },
        ); // 1 km away
        places.map.insert(
            (1, 1),
            Place {
                cells: vec![(1, 0)],
                general: false,
            },
        ); // 37 m away
        places.map.insert(
            (1, 2),
            Place {
                cells: Vec::new(),
                general: true,
            },
        );
        places.pools.insert(7);
        let r = Ranker {
            at: Some(([0.0, 0.0], None, 300.0)),
        };
        let old = MIN_AGE_FRAMES;
        assert_eq!(r.rank(&places, (1, 0, 0), 5, old).0, FAR);
        // Young far/unknown textures are protected in GENERAL (not evicted early in UNKNOWN).
        assert_eq!(r.rank(&places, (1, 0, 0), 5, 10).0, GENERAL);
        assert_eq!(r.rank(&places, (9, 9, 0), 5, 10).0, GENERAL);
        // A coarse set (first 2: range 1,200 m) of the same 1 km texture is near.
        assert_eq!(r.rank(&places, (1, 0, 2), 5, old).0, NEAR);
        assert_eq!(r.rank(&places, (1, 1, 0), 5, old).0, NEAR);
        assert_eq!(r.rank(&places, (1, 2, 0), 5, old).0, GENERAL);
        assert_eq!(r.rank(&places, (7, 3, 0), 5, old).0, GENERAL);
        assert_eq!(r.rank(&places, (9, 9, 0), 5, 300).0, GENERAL);
        assert_eq!(
            r.rank(&places, (9, 9, 0), 5, UNKNOWN_MIN_AGE_FRAMES).0,
            UNKNOWN
        );
        // Ahead of a car: its place near the point ahead is near.
        let r = Ranker {
            at: Some(([0.0, 0.0], Some([900.0, 0.0]), 400.0)),
        };
        assert_eq!(r.rank(&places, (1, 0, 0), 5, old).0, NEAR);
    }

    #[test]
    fn frames_of_kept_ticks() {
        let ticks = [(10, 100), (20, 101), (30, 105)];
        assert_eq!(frame_of(&ticks, 5), None);
        assert_eq!(frame_of(&ticks, 10), Some(100));
        assert_eq!(frame_of(&ticks, 25), Some(101));
        assert_eq!(frame_of(&ticks, 99), Some(105));
    }

    #[test]
    fn general_evicts_fine_large_mips_before_coarse_base_mips() {
        // C40 tier order: first=0 < first=1 < first=2 < first=3.
        assert!(tier_age_key(0, 5000) < tier_age_key(1, 10));
        assert!(tier_age_key(1, 5000) < tier_age_key(2, 10));
        assert!(tier_age_key(2, 5000) < tier_age_key(3, 10));
        // Within the same mip tier, older (`since` smaller) goes first.
        assert!(tier_age_key(0, 10) < tier_age_key(0, 5000));
        assert!(tier_age_key(3, 10) < tier_age_key(3, 5000));
    }
}
