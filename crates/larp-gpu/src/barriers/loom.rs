//! Loom's barrier work (Atlas Package, `ciips/ATLAS`, GPL-3.0-or-later;
//! its C27, C32, C34, C41 and C46), ported onto slarpfest's barriers. All
//! off unless switched on:
//!
//! - `LARP_BARRIER_COALESCE=1` (C34, C46): back-to-back title `Barrier`
//!   calls with no work between them are held back and recorded as one call
//!   before the list's next work, global barriers another one covers
//!   dropped. No barrier changes: fewer calls and barrier packets.
//! - `LARP_COMPUTE_CHAIN=1` (C27): after a title barrier that orders all
//!   work (or all shading) before it for all work (all shading) after it,
//!   while only compute dispatches of the title's are recorded, a title
//!   barrier's global entries wait for compute shading only: what ran
//!   before the chain was waited for by the barrier that started it.
//! - `LARP_COMPUTE_CHAIN_TEX=1` (C32): the same for texture barriers whose
//!   layouts and accesses before are a compute shader's.
//! - `LARP_SYNC_AFTER_COMPUTE=1` (C41): title barriers held back until a
//!   compute dispatch of the title's make only compute shading wait for
//!   them where they named all shading after; graphics shading then waits
//!   for that compute through one barrier recorded before the list's next
//!   work that is not such a dispatch. Compute can then overlap graphics
//!   still running.
//!
//! The last three change recorded barriers: check them by eye.
//!
//! Where barriers are held back, every recording into the list records
//! them first: the host list hands itself out only through accessors that
//! do so (`crate::host::HostList::list`), except for compute dispatches of
//! the title's (`list_for_dispatch`, C41's place) and calls that only set
//! state (`list_state`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{
    ACCESS_COMMON, ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS,
    Global, LAYOUT_COMMON, LAYOUT_DIRECT_GENERIC_READ, LAYOUT_GENERIC_READ, LAYOUT_SHADER_RESOURCE,
    LAYOUT_UNORDERED_ACCESS, SYNC_ALL, SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, SYNC_COPY, Texture, record,
};
use crate::host::HostList;

/// `D3D12_BARRIER_ACCESS_CONSTANT_BUFFER`.
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
/// Vertex, pixel, compute, all and non-pixel shading.
const SYNC_SHADING: u32 = 0x8 | 0x10 | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | 0x2000;
/// What a SyncBefore must name to wait for compute: all, compute, all
/// shading, non-pixel shading.
const SYNC_HAS_COMPUTE: u32 = SYNC_ALL | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | 0x2000;
/// Accesses a compute shader has: any (common), constant, unordered, shader read.
const ACCESS_COMPUTE: u32 = ACCESS_CONSTANT_BUFFER | ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE;

const _: () = {
    use windows::Win32::Graphics::Direct3D12::*;
    assert!(ACCESS_CONSTANT_BUFFER == D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32);
    assert!(0x8 == D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32);
    assert!(0x10 == D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32);
    assert!(0x2000 == D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0 as u32);
};

fn switch(name: &str, at: &OnceLock<bool>) -> bool {
    *at.get_or_init(|| {
        let on = std::env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"));
        if on {
            tracing::info!("barriers: {name}=1 (Loom, from the Atlas Package)");
        }
        on
    })
}

/// `LARP_BARRIER_COALESCE=1`.
pub(crate) fn coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("LARP_BARRIER_COALESCE", &ON)
}

/// `LARP_COMPUTE_CHAIN=1`.
fn compute_chain() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("LARP_COMPUTE_CHAIN", &ON)
}

/// `LARP_COMPUTE_CHAIN_TEX=1`.
fn compute_chain_tex() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("LARP_COMPUTE_CHAIN_TEX", &ON)
}

/// `LARP_SYNC_AFTER_COMPUTE=1`.
fn sync_after_compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("LARP_SYNC_AFTER_COMPUTE", &ON)
}

/// Counts for the report ([`report`]): title calls held back and then
/// recorded with another, entries a chain narrowed, entries narrowed before
/// a dispatch, compute-to-graphics waits recorded for them.
static COALESCED: AtomicU64 = AtomicU64::new(0);
static CHAIN_NARROWED: AtomicU64 = AtomicU64::new(0);
static AFTER_NARROWED: AtomicU64 = AtomicU64::new(0);
static DEFERRED_WAITS: AtomicU64 = AtomicU64::new(0);
static CHAINS: AtomicU64 = AtomicU64::new(0);

/// The counts since the last line, once every 30 s at most: a line for the log.
fn report() {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(30);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now + 30, Relaxed, Relaxed).is_err() {
        return;
    }
    tracing::info!(
        calls_merged = COALESCED.swap(0, Relaxed),
        chains_started = CHAINS.swap(0, Relaxed),
        chain_narrowed = CHAIN_NARROWED.swap(0, Relaxed),
        sync_after_narrowed = AFTER_NARROWED.swap(0, Relaxed),
        compute_to_graphics_waits = DEFERRED_WAITS.swap(0, Relaxed),
        "barriers (Loom) the last 30 s"
    );
}

/// Whether a stage set `big` covers `small` (compound stages expanded).
fn sync_covers(big: u32, small: u32) -> bool {
    const SPLIT: u32 = 0x8000_0000;
    if (big | small) & SPLIT != 0 {
        return big == small;
    }
    if big & SYNC_ALL != 0 {
        return true;
    }
    let (b, s) = (sync_expand(big), sync_expand(small));
    b & s == s
}

/// A stage set with its compound stages' parts added.
fn sync_expand(sync: u32) -> u32 {
    const DRAW: u32 = 0x2;
    const INDEX_INPUT: u32 = 0x4;
    const VERTEX: u32 = 0x8;
    const PIXEL: u32 = 0x10;
    const DEPTH_STENCIL: u32 = 0x20;
    const RENDER_TARGET: u32 = 0x40;
    const RAYTRACING: u32 = 0x100;
    const NON_PIXEL: u32 = 0x2000;
    let mut s = sync;
    if s & DRAW != 0 {
        s |= INDEX_INPUT | VERTEX | PIXEL | DEPTH_STENCIL | RENDER_TARGET;
    }
    if s & SYNC_ALL_SHADING != 0 {
        s |= VERTEX | PIXEL | SYNC_COMPUTE_SHADING | RAYTRACING | NON_PIXEL;
    }
    if s & NON_PIXEL != 0 {
        s |= VERTEX | SYNC_COMPUTE_SHADING | RAYTRACING;
    }
    s
}

/// Whether an access set `big` covers `small` (common covers any but none).
fn access_covers(big: u32, small: u32) -> bool {
    if big == ACCESS_NO_ACCESS || small == ACCESS_NO_ACCESS {
        return big == small;
    }
    big == ACCESS_COMMON || (small != ACCESS_COMMON && big & small == small)
}

/// Whether global barrier `big` covers every stage and access of `small`.
fn subsumes(big: Global, small: Global) -> bool {
    sync_covers(big.sync[0], small.sync[0])
        && sync_covers(big.sync[1], small.sync[1])
        && access_covers(big.access[0], small.access[0])
        && access_covers(big.access[1], small.access[1])
}

/// Adds `g` to `globals` unless one there covers it, dropping those it covers.
fn add_global(globals: &mut Vec<Global>, g: Global) {
    if globals.iter().any(|&prev| subsumes(prev, g)) {
        return;
    }
    globals.retain(|&prev| !subsumes(g, prev));
    globals.push(g);
}

/// `globals` without the entries another covers.
fn subsume_all(globals: &mut Vec<Global>) {
    let all = std::mem::take(globals);
    for g in all {
        add_global(globals, g);
    }
}

/// Title barriers held back on a list ([`title_call`]), recorded before
/// its next work ([`flush`], [`flush_for_dispatch`]).
#[derive(Default)]
pub(crate) struct PendingBarriers {
    globals: Vec<Global>,
    textures: Vec<Texture>,
    /// Title calls held back.
    calls: u32,
    /// Entries [`narrow_after_for_dispatch`] left to compute: graphics
    /// shading waits for compute ([`GRAPHICS_WAIT`]) before the next work
    /// that is not a compute dispatch.
    deferred_gfx: bool,
}

// SAFETY: a `Texture`'s resource is a host texture the list holds until it
// is reset (`HostList::stated`), and the list is recorded on one thread at
// a time.
unsafe impl Send for PendingBarriers {}

impl PendingBarriers {
    pub(crate) fn clear(&mut self) {
        self.globals.clear();
        self.textures.clear();
        self.calls = 0;
        self.deferred_gfx = false;
    }

    /// Whether a texture of `incoming` is one already held back: the two
    /// calls then stay apart, in order.
    fn names_again(&self, incoming: &[Texture]) -> bool {
        !self.textures.is_empty()
            && incoming.iter().any(|t| self.textures.iter().any(|p| p.resource == t.resource))
    }

    fn push(&mut self, globals: &[Global], textures: &[Texture]) {
        for &g in globals {
            add_global(&mut self.globals, g);
        }
        self.textures.extend_from_slice(textures);
        self.calls += 1;
    }

    /// Records what is held back (the entries, then none).
    fn record_held(&mut self, list: &HostList) {
        if !self.globals.is_empty() || !self.textures.is_empty() {
            record(list.barrier_list(), &self.globals, &self.textures);
            COALESCED.fetch_add(u64::from(self.calls.saturating_sub(1)), Relaxed);
        }
        self.globals.clear();
        self.textures.clear();
        self.calls = 0;
    }
}

/// A title `Barrier` call's entries, read ([`super::title_groups`]): with a
/// compute chain on, narrowed by it and starting one; then held back
/// (with `LARP_BARRIER_COALESCE` or `LARP_SYNC_AFTER_COMPUTE`, and no
/// twin copies around the call) or recorded after what is held back.
pub(super) fn title_call(list: &HostList, kept: &mut [Global], textures: &mut [Texture], no_twins: bool) {
    let chain = compute_chain();
    let chain_tex = compute_chain_tex();
    if chain || chain_tex {
        // The level a chain this call starts would have, from its entries before any narrowing.
        let starts_at = chain_start(kept);
        let all_compute_tex = textures.iter().all(|t| compute_layout(t.layout[0]));
        let level = list.chain.load(Relaxed);
        if level > 0 && (textures.is_empty() || (chain_tex && all_compute_tex)) {
            let mut n = if chain { narrow_to_compute(kept, level) } else { 0 };
            if chain_tex {
                n += narrow_textures_to_compute(textures, level);
            }
            CHAIN_NARROWED.fetch_add(u64::from(n), Relaxed);
        }
        if !textures.is_empty() && !(chain_tex && all_compute_tex) {
            // A texture leaving a layout compute does not use ends the chain.
            list.chain.store(0, Relaxed);
        }
        // (A call that also moves a texture out of compute's layouts starts none.)
        if starts_at > 0 && (textures.is_empty() || (chain_tex && all_compute_tex)) {
            list.chain.store(starts_at, Relaxed);
            CHAINS.fetch_add(1, Relaxed);
        }
        report();
    }
    if no_twins && (coalesce() || sync_after_compute()) {
        let mut p = list.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
        if p.names_again(textures) {
            p.record_held(list);
        }
        p.push(kept, textures);
        list.has_pending_barriers.store(true, Relaxed);
    } else {
        flush(list);
        record(list.barrier_list(), kept, textures);
    }
}

/// The title's wait for all earlier work (`super::sync_wait`): recorded in
/// full after what is held back, and, with a compute chain on, starting one.
pub(super) fn full_wait(list: &HostList) {
    flush(list);
    record(list.barrier_list(), &[super::FULL], &[]);
    let on = compute_chain() || compute_chain_tex();
    list.chain.store(if on { 2 } else { 0 }, Relaxed);
    if on {
        CHAINS.fetch_add(1, Relaxed);
    }
}

/// Records what the list holds back before work that is not a compute
/// dispatch of the title's: the title barriers, and the compute-to-graphics
/// wait C41 left. No lock when there is nothing.
#[inline]
pub(crate) fn flush(list: &HostList) {
    if !list.has_pending_barriers.load(Relaxed) && !list.has_deferred_gfx.load(Relaxed) {
        return;
    }
    flush_slow(list);
}

/// Records the title barriers held back before a compute dispatch of the
/// title's (with C41, narrowed for it). No lock when there are none.
#[inline]
pub(crate) fn flush_for_dispatch(list: &HostList) {
    if !list.has_pending_barriers.load(Relaxed) {
        return;
    }
    flush_dispatch_slow(list);
}

#[cold]
fn flush_slow(list: &HostList) {
    let mut p = list.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
    list.has_pending_barriers.store(false, Relaxed);
    list.has_deferred_gfx.store(false, Relaxed);
    if std::mem::take(&mut p.deferred_gfx) && !p.globals.iter().any(|&e| subsumes(e, GRAPHICS_WAIT)) {
        p.globals.push(GRAPHICS_WAIT);
        DEFERRED_WAITS.fetch_add(1, Relaxed);
    }
    subsume_all(&mut p.globals);
    p.record_held(list);
    drop(p);
    report();
}

#[cold]
fn flush_dispatch_slow(list: &HostList) {
    let mut p = list.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
    list.has_pending_barriers.store(false, Relaxed);
    if sync_after_compute() && (!p.globals.is_empty() || !p.textures.is_empty()) {
        let held = &mut *p;
        let n = narrow_after_for_dispatch(&mut held.globals, &mut held.textures);
        if n > 0 {
            subsume_all(&mut p.globals);
            AFTER_NARROWED.fetch_add(u64::from(n), Relaxed);
            // A compute list has no graphics stages to wait for later.
            // SAFETY: a plain query of the list.
            let compute_list = unsafe { list.list_state().GetType() }
                == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_COMPUTE;
            if !compute_list {
                p.deferred_gfx = true;
                list.has_deferred_gfx.store(true, Relaxed);
            }
        }
    }
    p.record_held(list);
}

/// The level of the compute chain title barrier entries `kept` start: 2
/// when one entry waits for all work before it for all work after it, 1
/// for all shading for all shading, 0 none. The entry must also make every
/// write before it available (access before "common"): a chain's later
/// barriers then wait for compute only, and flush only compute's writes.
/// (Loom's starts a chain from the call's stages or'ed over its entries,
/// whatever their accesses: a pixel shader's writes before the chain could
/// then be left unflushed, which showed as a lingering image.)
fn chain_start(kept: &[Global]) -> u8 {
    kept.iter()
        .filter(|g| g.access[0] == ACCESS_COMMON)
        .map(|g| {
            if g.sync[0] & SYNC_ALL != 0 && g.sync[1] & SYNC_ALL != 0 {
                2
            } else if sync_covers(g.sync[0], SYNC_ALL_SHADING) && sync_covers(g.sync[1], SYNC_ALL_SHADING) {
                1
            } else {
                0
            }
        })
        .max()
        .unwrap_or(0)
}

/// Texture layouts a compute dispatch uses with no graphics-only writes.
fn compute_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON | LAYOUT_GENERIC_READ | LAYOUT_UNORDERED_ACCESS | LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_GENERIC_READ
    )
}

/// Inside a compute chain of `level`: each global entry whose SyncBefore
/// names more than compute shading (compute among it), whose AccessBefore a
/// compute shader can have, and, in a chain started for all shading (1),
/// whose syncs name shading stages only, waits for compute shading only.
/// How many entries changed.
fn narrow_to_compute(kept: &mut [Global], level: u8) -> u32 {
    let mut n = 0;
    for g in kept.iter_mut() {
        let [before, after] = g.sync;
        let wider = before & !SYNC_COMPUTE_SHADING != 0 && before & SYNC_HAS_COMPUTE != 0;
        let access = g.access[0] & !ACCESS_COMPUTE == 0;
        let covered = level >= 2 || (level == 1 && before & !SYNC_SHADING == 0 && after & !SYNC_SHADING == 0);
        if wider && access && covered {
            g.sync[0] = SYNC_COMPUTE_SHADING;
            n += 1;
        }
    }
    n
}

/// [`narrow_to_compute`] for texture entries whose layout before is a
/// compute shader's (the copy stage the layer adds to a generic-read
/// layout allowed after). Layouts, accesses and SyncAfter stay.
fn narrow_textures_to_compute(textures: &mut [Texture], level: u8) -> u32 {
    let mut n = 0;
    for t in textures.iter_mut() {
        let [before, after] = t.sync;
        let wider = before & !SYNC_COMPUTE_SHADING != 0 && before & SYNC_HAS_COMPUTE != 0;
        let access = t.access[0] & !ACCESS_COMPUTE == 0;
        let after_ok = after & !SYNC_SHADING == 0
            || (t.layout[1] == LAYOUT_GENERIC_READ && after & !(SYNC_SHADING | SYNC_COPY) == 0);
        let covered = level >= 2 || (level == 1 && before & !SYNC_SHADING == 0 && after_ok);
        if wider && access && compute_layout(t.layout[0]) && covered {
            t.sync[0] = SYNC_COMPUTE_SHADING;
            n += 1;
        }
    }
    n
}

/// The wait graphics shading takes after entries were left to compute
/// ([`narrow_after_for_dispatch`]): for all compute before, every access.
/// (Loom's names their accesses after and records none when they are all
/// "common", which is zero: graphics shading would then not wait at all.)
const GRAPHICS_WAIT: Global = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };

/// Before a compute dispatch: entries whose SyncAfter names shading only,
/// compute among more, and whose accesses after a compute shader can have
/// (textures: in a compute layout after), wait for nothing but compute
/// shading after; graphics shading waits for that compute later
/// ([`GRAPHICS_WAIT`], [`flush_slow`]). How many.
fn narrow_after_for_dispatch(globals: &mut [Global], textures: &mut [Texture]) -> u32 {
    let mut n = 0;
    let narrows = |after: u32, access: u32| {
        after & !SYNC_COMPUTE_SHADING != 0
            && after & SYNC_HAS_COMPUTE != 0
            && after & !SYNC_SHADING == 0
            && (access == ACCESS_COMMON || access & !ACCESS_COMPUTE == 0)
    };
    for g in globals.iter_mut() {
        if narrows(g.sync[1], g.access[1]) {
            g.sync[1] = SYNC_COMPUTE_SHADING;
            n += 1;
        }
    }
    for t in textures.iter_mut() {
        if narrows(t.sync[1], t.access[1]) && compute_layout(t.layout[1]) {
            t.sync[1] = SYNC_COMPUTE_SHADING;
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::ACCESS_COPY_SOURCE;

    fn g(before: u32, after: u32, access_before: u32, access_after: u32) -> Global {
        Global { sync: [before, after], access: [access_before, access_after] }
    }

    #[test]
    fn a_wider_global_covers_a_narrower() {
        let wide = g(SYNC_ALL_SHADING, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON);
        let narrow = g(SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE);
        assert!(subsumes(wide, narrow));
        assert!(!subsumes(narrow, wide));
        let mut all = vec![narrow, wide, narrow];
        subsume_all(&mut all);
        assert_eq!(all, vec![wide]);
        // A copy is not shading: not covered by all shading.
        let copy = g(SYNC_COPY, SYNC_COPY, ACCESS_COPY_SOURCE, ACCESS_COPY_SOURCE);
        assert!(!subsumes(wide, copy));
        assert!(subsumes(super::super::FULL, copy));
    }

    #[test]
    fn no_access_stays_apart() {
        let none = g(SYNC_ALL, SYNC_ALL, ACCESS_NO_ACCESS, ACCESS_NO_ACCESS);
        let common = g(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON);
        assert!(!subsumes(common, none));
    }

    #[test]
    fn a_chain_narrows_what_it_covers() {
        // All shading before and after, unordered before: narrowed at either level.
        let mut k = [g(SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_COMMON)];
        assert_eq!(narrow_to_compute(&mut k, 1), 1);
        assert_eq!(k[0].sync, [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING]);
        // All work before needs a chain started by all work.
        let mut k = [g(SYNC_ALL, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_COMMON)];
        assert_eq!(narrow_to_compute(&mut k, 1), 0);
        assert_eq!(narrow_to_compute(&mut k, 2), 1);
        // A copy's access before is not a compute shader's: kept.
        let mut k = [g(SYNC_ALL, SYNC_COMPUTE_SHADING, ACCESS_COPY_SOURCE, ACCESS_COMMON)];
        assert_eq!(narrow_to_compute(&mut k, 2), 0);
        // Already compute only: nothing to do.
        let mut k = [g(SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_COMMON)];
        assert_eq!(narrow_to_compute(&mut k, 2), 0);
    }

    #[test]
    fn before_a_dispatch_shading_after_narrows_to_compute() {
        let mut gl = [
            g(SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE),
            // Copies after: not shading only, kept.
            g(SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING | SYNC_COPY, ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE),
            // All work after: kept.
            g(SYNC_COMPUTE_SHADING, SYNC_ALL, ACCESS_UNORDERED_ACCESS, ACCESS_COMMON),
        ];
        let n = narrow_after_for_dispatch(&mut gl, &mut []);
        assert_eq!(n, 1);
        assert_eq!(gl[0].sync[1], SYNC_COMPUTE_SHADING);
        assert_eq!(gl[1].sync[1], SYNC_ALL_SHADING | SYNC_COPY);
        assert_eq!(gl[2].sync[1], SYNC_ALL);
    }

    #[test]
    fn only_a_full_flush_starts_a_chain() {
        // All work for all work, every write flushed: level 2.
        assert_eq!(chain_start(&[super::super::FULL]), 2);
        assert_eq!(chain_start(&[g(SYNC_ALL_SHADING, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON)]), 1);
        // Broad stages, but only unordered writes flushed: no chain.
        assert_eq!(chain_start(&[g(SYNC_ALL, SYNC_ALL, ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS)]), 0);
        // Stages that are broad only or'ed over two entries: no chain.
        assert_eq!(
            chain_start(&[
                g(SYNC_ALL, SYNC_COMPUTE_SHADING, ACCESS_COMMON, ACCESS_COMMON),
                g(SYNC_COMPUTE_SHADING, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON),
            ]),
            0
        );
        assert_eq!(chain_start(&[]), 0);
    }

    #[test]
    fn held_calls_merge_and_drop_what_is_covered() {
        let mut p = PendingBarriers::default();
        let a = g(SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS);
        let b = g(SYNC_ALL_SHADING, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON);
        p.push(&[a], &[]);
        p.push(&[a, b], &[]);
        assert_eq!(p.globals, vec![b]);
        assert_eq!(p.calls, 2);
    }
}
