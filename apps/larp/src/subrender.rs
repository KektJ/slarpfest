//! More recording threads than the title's build has: eight, or what
//! `LARP_SUBRENDER_WORKERS` asks (6 to 8; 5 leaves the title as it is).
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`larp_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`larp_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`larp_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`larp_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::subrender::{Act, By, Fill, Subrender, Table};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

/// Shards for [`TRACK`] (64 cache-line-aligned RwLocks eliminate cross-core lock
/// contention across recording threads 5-7 on cache misses).
const TRACK_SHARDS: usize = 64;
const TRACK_TLS_SLOTS: usize = 256;
const SHADOW_TLS_SLOTS: usize = 64;

#[repr(align(64))]
struct TrackShard(std::sync::RwLock<Option<std::collections::HashMap<usize, &'static [std::sync::atomic::AtomicU64; 6]>>>);

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: [TrackShard; TRACK_SHARDS] = [const { TrackShard(std::sync::RwLock::new(None)) }; TRACK_SHARDS];

#[inline(always)]
fn track_hash(entry: usize) -> usize {
    (entry >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[inline(always)]
fn track_shard(entry: usize) -> usize {
    (track_hash(entry) >> 58) & (TRACK_SHARDS - 1)
}

thread_local! {
    /// Direct-mapped per-thread cache of `(entry -> &'static [AtomicU64; 6])`.
    /// Valid for the lifetime of the process because cells are leaked `'static`
    /// and `track_made` zeroes the atomics in place without moving the pointer.
    static TRACK_TLS: std::cell::UnsafeCell<[(usize, *const [std::sync::atomic::AtomicU64; 6]); TRACK_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([(0, std::ptr::null()); TRACK_TLS_SLOTS]) };
    /// Direct-mapped per-thread cache of `((row, thread_slot, index) -> &'static View)`.
    static SHADOW_TLS: std::cell::UnsafeCell<[((usize, usize, usize), usize); SHADOW_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([((0, 0, 0), 0); SHADOW_TLS_SLOTS]) };
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let tls_idx = (track_hash(entry) >> 56) & (TRACK_TLS_SLOTS - 1);
    let cached = TRACK_TLS.with(|cache| {
        // SAFETY: thread-local cell accessed strictly without re-entrancy.
        let slot_ref = unsafe { &(*cache.get())[tls_idx] };
        if slot_ref.0 == entry && !slot_ref.1.is_null() {
            Some(slot_ref.1)
        } else {
            None
        }
    });
    if let Some(cells) = cached {
        // SAFETY: `cells` is a `'static` Box::leak pointer to `[AtomicU64; 6]`.
        return unsafe { &(*cells)[at] };
    }
    let shard = &TRACK[track_shard(entry)].0;
    let cells: &'static [std::sync::atomic::AtomicU64; 6] = if let Some(found) =
        shard.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry).copied())
    {
        found
    } else {
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default)
            .entry(entry)
            .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])))
    };
    let ptr: *const [std::sync::atomic::AtomicU64; 6] = cells;
    TRACK_TLS.with(|cache| {
        // SAFETY: thread-local cell accessed strictly without re-entrancy.
        unsafe { (*cache.get())[tls_idx] = (entry, ptr) };
    });
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    let shard = &TRACK[track_shard(entry)].0;
    if let Some(cells) = shard.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry)) {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`rage_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: std::sync::RwLock<Option<std::collections::HashMap<(usize, usize, usize), usize>>> = std::sync::RwLock::new(None);

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let tls_idx = (row.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((scaled >> 4).wrapping_mul(0x517C_C1B7_2722_0A95)) ^ index)
        & (SHADOW_TLS_SLOTS - 1);
    let cached = SHADOW_TLS.with(|cache| {
        // SAFETY: thread-local cell accessed strictly without re-entrancy.
        let slot_ref = unsafe { &(*cache.get())[tls_idx] };
        if slot_ref.0 == key && slot_ref.1 != 0 {
            Some(slot_ref.1)
        } else {
            None
        }
    });
    let view = cached.unwrap_or_else(|| {
        let known = SHADOW_VIEWS.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&key).copied());
        let addr = known.unwrap_or_else(|| {
            let mut map = SHADOW_VIEWS.write().unwrap_or_else(|e| e.into_inner());
            *map.get_or_insert_with(Default::default)
                .entry(key)
                .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
        });
        SHADOW_TLS.with(|cache| {
            // SAFETY: thread-local cell accessed strictly without re-entrancy.
            unsafe { (*cache.get())[tls_idx] = (key, addr) };
        });
        addr
    });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn larp_shadow_view_r12();
    fn larp_shadow_view_r15();
    fn larp_track_load_first();
    fn larp_track_store_first();
    fn larp_track_clear_second();
    fn larp_track_load_second();
    fn larp_track_store_second();
    fn larp_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `larp_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl larp_track_cell
larp_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view
larp_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view_r12
larp_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl larp_shadow_view_r15
larp_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl larp_track_load_first
larp_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl larp_track_store_first
larp_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl larp_track_clear_second
larp_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl larp_track_load_second
larp_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl larp_track_store_second
larp_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl larp_track_clear_first
larp_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too. Every call: the lighting phase split
/// into its parts ([`inject_lighting_split`]), and the workers woken once
/// the batch is queued ([`lpt_lock_and_wake`]).
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        larp_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    let base = LPT_BASE.load(Ordering::Acquire);
    let (split, three_way) = if base != 0 && SPLIT_INSTALLED.load(Ordering::Acquire) {
        inject_lighting_split(list, base)
    } else {
        (false, false)
    };
    SPLIT_ACTIVE_THIS_FRAME.store(split, Ordering::Release);
    SPLIT_3WAY_ACTIVE_THIS_FRAME.store(three_way, Ordering::Release);
    let result = original(list, b, c, d);
    SPLIT_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
    SPLIT_3WAY_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
    lpt_flush_pending_wakes();
    result
}

// ============================================================================
// The order the workers take a batch in, and the lighting phase in parts.
// Ported from LarpCeption (REA, `c884a225`, `5794626b`, `fd510ef3`) for
// build 1.0.2.1 only (`install_lpt_scheduler` checks `run_phases`' address);
// the addresses below are that build's image offsets.
// ============================================================================

/// How many of a parallel batch's heaviest independent phases go to the
/// front of the workers' queue (the rest keep the title's order, so the
/// render thread's submission is still fed from the first task at once):
/// the longest first, so no worker is left starting one late. REA's choice
/// with the lighting phase in three parts.
const LPT_HOISTED: usize = 6;

static LPT_BASE: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_LEN: AtomicUsize = AtomicUsize::new(0);
static mut LPT_PENDING_EVENTS: [usize; 16] = [0; 16];

/// Empirical open-world CPU weights (units of ~0.1 ms) for independent
/// (`dep_sem == 0`) parallel render phases, keyed by `(phase_id, fn_rva)`
/// (REA's measurements).
#[inline]
fn lpt_phase_weight(pid: u32, fn_rva: usize) -> u16 {
    match fn_rva {
        0x015b_4aa0 => 230, // pid=1  lighting (~21.9 ms unsplit, ~12.1 ms Part A)
        0x0093_cd10 => 135, // pid=78 (~12.3-13.5 ms)
        0x0135_3d40 => 120, // pid=65 (~11.8 ms)
        0x0125_8ad0 => 100, // pid=11 scene/water (~9.8-11.0 ms)
        0x0047_df60 => if pid == 84 { 70 } else { 25 }, // pid=84 (~7.0 ms) / pid=83 (~2.4 ms)
        0x00d3_ac60 => 60,  // pid=36 (~5.9 ms)
        0x00fd_2d80 => 55,  // pid=67 (~5.4 ms)
        0x004a_db60 => 51,  // pid=15 postfx (~5.1 ms)
        0x0111_c540 => if pid == 25 { 44 } else { 32 }, // pid=25/24/23 (~2.3-4.4 ms)
        0x00c0_2530 => 34,  // pid=58 (~3.3 ms)
        0x0130_4dd0 => 28,  // pid=14 (~2.8 ms)
        0x011c_e190 => 25,  // pid=74 (~2.5 ms)
        0x0107_cbb0 => 24,  // pid=18 (~2.4 ms)
        0x0115_44b0 => 22,  // pid=13 (~2.2 ms)
        0x0122_d9c0 => 20,  // pid=42 (~2.0 ms)
        0x00d0_1b10 => 19,  // pid=81 (~1.9 ms)
        0x0065_7280 => 14,  // pid=21 paraboloid shadows (~1.3 ms x4-5)
        _ => 0,
    }
}

/// Into `out`, the tasks of `tasks` (task, weight) with the `n` heaviest of
/// weight above 0 first, heaviest first (the earlier of equal ones first),
/// and the rest in their order.
fn hoist(tasks: &[(usize, u16)], n: usize, out: &mut [usize]) {
    let mut chosen = [false; 128];
    let mut len = 0usize;
    for _ in 0..n.min(tasks.len()) {
        let mut best: Option<usize> = None;
        let mut best_weight = 0u16;
        for (j, task) in tasks.iter().enumerate() {
            if !chosen[j] && task.1 > best_weight {
                best_weight = task.1;
                best = Some(j);
            }
        }
        let Some(j) = best else { break };
        chosen[j] = true;
        out[len] = tasks[j].0;
        len += 1;
    }
    for (j, task) in tasks.iter().enumerate() {
        if !chosen[j] {
            out[len] = task.0;
            len += 1;
        }
    }
}

/// The workers' start events held back by [`lpt_defer_wake`], set now.
#[inline]
fn lpt_flush_pending_wakes() {
    let n = LPT_PENDING_LEN.swap(0, Ordering::AcqRel);
    if n == 0 {
        return;
    }
    let base = LPT_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: `base + 0x5930` is the title's `SetEvent` wrapper;
    // `LPT_PENDING_EVENTS` is only written and read on the render thread,
    // inside `run_phases`.
    unsafe {
        let set_event: extern "system" fn(usize) -> usize = std::mem::transmute(base + 0x5930);
        for i in 0..n.min(16) {
            let event = LPT_PENDING_EVENTS[i];
            if event != 0 {
                set_event(event);
            }
        }
    }
}

/// Replaces `0x43c407a: call 0x5930` (`SetEvent(worker[i].start_event)` on
/// the first parallel task of a batch): the wake is held back until every
/// parallel task of the batch is in the ring queue.
extern "system" fn lpt_defer_wake(event: usize) -> usize {
    let idx = LPT_PENDING_LEN.load(Ordering::Relaxed);
    if idx < 16 {
        // SAFETY: only called on the render thread inside `run_phases`.
        unsafe {
            LPT_PENDING_EVENTS[idx] = event;
        }
        LPT_PENDING_LEN.store(idx + 1, Ordering::Release);
        return 1;
    }
    // SAFETY: the title's `SetEvent` wrapper.
    let set_event: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(LPT_BASE.load(Ordering::Relaxed) + 0x5930) };
    set_event(event)
}

/// Replaces `0x43c3b41: call 0x4e9b640` (`lock(queue_mutex)` at the start
/// of the NULL-sentinel flush loop). Holding the queue mutex, before any
/// worker has popped a task, puts the batch's [`LPT_HOISTED`] heaviest
/// independent phases first (the GPU submission array's order is not
/// changed), then wakes the held-back workers.
extern "system" fn lpt_lock_and_wake(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x4e9b640` is the queue mutex lock function.
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let res = lock_fn(mutex);
    if LPT_PENDING_LEN.load(Ordering::Acquire) == 0 {
        return res;
    }
    // SAFETY: we hold `queue_mutex` and no worker has been woken.
    unsafe {
        let ring = (base + 0x9C3_BA30) as *mut usize;
        let write_idx = ((base + 0x9C3_BE48) as *const u32).read_volatile() as usize;
        let read_idx = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
        let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;
        if count > 1 && count <= 120 && (read_idx + count) % 128 == write_idx % 128 {
            let three_way = SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire);
            let mut tasks: [(usize, u16); 128] = [(0, 0); 128];
            for (j, task) in tasks.iter_mut().enumerate().take(count) {
                let ptr = ring.add((read_idx + 1 + j) % 128).read();
                let phase = if ptr != 0 { (ptr as *const usize).read() } else { 0 };
                let weight = if phase != 0 && (phase as *const usize).read() == 0 {
                    if phase == (&raw const PART_B_PHASE) as usize {
                        if three_way { 115 } else { 225 }
                    } else if phase == (&raw const PART_C_PHASE) as usize {
                        75
                    } else {
                        let fn_rva = ((phase + 0x08) as *const usize).read().wrapping_sub(base);
                        let pid = ((phase + 0x1C) as *const u32).read();
                        if fn_rva == 0x015b_4aa0 && three_way { 125 } else { lpt_phase_weight(pid, fn_rva) }
                    }
                } else {
                    0
                };
                *task = (ptr, weight);
            }
            let mut out: [usize; 128] = [0; 128];
            hoist(&tasks[..count], LPT_HOISTED, &mut out[..count]);
            for (j, &task) in out.iter().enumerate().take(count) {
                ring.add((read_idx + 1 + j) % 128).write(task);
            }
        }
    }
    lpt_flush_pending_wakes();
    res
}

// The lighting phase (`phase=1`, `0x15b4aa0`/`0x15b4ab0`) in three parts on
// three workers, split where no ray-tracing scope is open and no branch
// crosses (REA's analysis):
//   - Part A (Markers `0x3e..0x48`): the prolog and its markers; signals
//     `PAST_46` at `0x47` (`0x15b58ae`) and `PART_A_DONE` at `0x49`
//     (`0x15b5c66`), then jumps to the epilog (`0x15b6d84`).
//   - Part B (`0x49..` up to `0x15b63b4`): a phase of ours injected right
//     after the lighting phase in `run_phases`' list, so the title's own
//     `subrender_exec_task` gives it the next command list in submission
//     order (and its own texture-state tracking resolves the barriers
//     between the lists). Runs the prolog, binds the per-thread `gctx`
//     globals Part A would have left (`on_light_at_3f`), jumps to
//     `0x15b5c3c`, waits for `PAST_46` before `49b` (`0x15b6207`, which
//     touches the ping-pong history Part A writes up to `0x47`), and goes
//     to the epilog at `0x15b63b4`.
//   - Part C (`0x15b63ab`: `LockRT(1)`, Markers `0x4e..0x53`): a second
//     phase of ours, after Part B; no wait (REA's shipped `none`).
// If the hook at `0x15b63b4` cannot be placed, two parts: Part B runs on to
// the end and waits for `PART_A_DONE` at `0x4e` (`0x15b644a`).

/// A render phase as the title's queue holds it.
#[repr(C, align(64))]
struct RagePhase {
    dep_sem: usize,  // +0x00
    fn_ptr: usize,   // +0x08
    this_ptr: usize, // +0x10
    arg_u32: u32,    // +0x18
    phase_id: u32,   // +0x1C
    _pad: [u64; 4],  // +0x20..+0x40
}

static mut PART_B_PHASE: RagePhase = RagePhase { dep_sem: 0, fn_ptr: 0, this_ptr: 0, arg_u32: 0, phase_id: 1, _pad: [0; 4] };
static mut PART_C_PHASE: RagePhase = RagePhase { dep_sem: 0, fn_ptr: 0, this_ptr: 0, arg_u32: 0, phase_id: 1, _pad: [0; 4] };

static SPLIT_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_3WAY_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_ACTIVE_THIS_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_3WAY_ACTIVE_THIS_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PAST_46_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static PART_A_DONE_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// (epoch, past 0x46, Part A done), for the parts that wait.
static LIGHT_SYNC: (std::sync::Mutex<(u64, bool, bool)>, std::sync::Condvar) =
    (std::sync::Mutex::new((0, true, true)), std::sync::Condvar::new());

static ORIG_FREE_PHASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_TLS_INDEX: AtomicUsize = AtomicUsize::new(0);
static LIGHT_MARKER_TARGET: AtomicUsize = AtomicUsize::new(0);
static LIGHT_63B4_TARGET: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// 0 = not a lighting part, 1 = Part A, 2 = Part B, 3 = Part C.
    static TLS_LIGHT_ROLE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static TLS_LIGHT_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The title's TLS block of the calling thread.
#[inline]
unsafe fn read_tls_base() -> usize {
    let idx = TITLE_TLS_INDEX.load(Ordering::Relaxed);
    let table: *const usize;
    // SAFETY: the thread's TLS slot table (TEB + 0x58), at the title's index.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) table, options(nostack, readonly, preserves_flags));
        *table.add(idx)
    }
}

/// A new frame's split: nothing signalled yet.
fn light_sync_reset() {
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.0 = g.0.wrapping_add(1);
    g.1 = false;
    g.2 = false;
    SPLIT_EPOCH.store(g.0, Ordering::Release);
    PAST_46_FAST.store(false, Ordering::Release);
    PART_A_DONE_FAST.store(false, Ordering::Release);
}

fn light_signal_past_46() {
    if PAST_46_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_part_a_done() {
    PAST_46_FAST.store(true, Ordering::Release);
    if PART_A_DONE_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    g.2 = true;
    LIGHT_SYNC.1.notify_all();
}

/// Waits, in this frame's split, until `ready` of the signals is true.
fn light_wait(fast: &std::sync::atomic::AtomicBool, ready: fn(&(u64, bool, bool)) -> bool) {
    if fast.load(Ordering::Acquire) {
        return;
    }
    let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    while g.0 == my_epoch && !ready(&g) {
        g = LIGHT_SYNC.1.wait(g).unwrap_or_else(|e| e.into_inner());
    }
}

static PART_B_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PART_C_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Entry point of the injected Part B phase: calls `0x15b4ab0` itself, so
/// the prolog runs on Part B's worker and `larp_light_at_3f` sends it to
/// `0x15b5c3c` (`Marker 0x49`). Its own counter keeps the linker from
/// folding it with [`lighting_part_c_entry`].
#[inline(never)]
extern "system" fn lighting_part_b_entry(this_ptr: usize, arg_u32: u32) -> u64 {
    PART_B_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the lighting phase's body in the title's image.
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LPT_BASE.load(Ordering::Relaxed) + 0x015B_4AB0) };
    body(this_ptr, arg_u32)
}

/// Entry point of the injected Part C phase: as Part B's, sent to
/// `0x15b63ab` (`LockRT(1)` + `Marker 0x4e..0x53`).
#[inline(never)]
extern "system" fn lighting_part_c_entry(this_ptr: usize, arg_u32: u32) -> u64 {
    PART_C_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the lighting phase's body in the title's image.
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LPT_BASE.load(Ordering::Relaxed) + 0x015B_4AB0) };
    body(this_ptr, arg_u32)
}

/// Detour of `0x4ea5b20(mgr, phase)`, which returns a finished phase to the
/// title's free list: our two never go there; `tls[0x10e8]` is cleared as
/// the title would.
extern "system" fn safe_free_phase(mgr: usize, phase: usize) -> u64 {
    if phase == (&raw const PART_B_PHASE) as usize || phase == (&raw const PART_C_PHASE) as usize {
        // SAFETY: as `0x4ea5b43: mov qword ptr [rax + 0x10e8], 0`.
        unsafe {
            let tls = read_tls_base();
            *((tls + 0x10E8) as *mut usize) = 0;
        }
        return 0;
    }
    // SAFETY: the address the detour stored, of the function's moved start.
    let orig: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(ORIG_FREE_PHASE.load(Ordering::Acquire)) };
    orig(mgr, phase)
}

/// Puts Part B (and Part C, three-way) right after the lighting phase
/// (`0x15b4aa0`, `dep_sem == 0`) in `run_phases(list)`'s 128-entry ring.
/// Returns whether the split runs this frame, and in three parts.
fn inject_lighting_split(list: usize, base: usize) -> (bool, bool) {
    if list == 0 {
        return (false, false);
    }
    let three_way = SPLIT_3WAY_INSTALLED.load(Ordering::Acquire);
    let add_n = if three_way { 2usize } else { 1usize };
    // SAFETY: on the render thread at `run_phases(list)`'s entry, before it
    // pops from the ring; the phases are the title's, and ours.
    unsafe {
        let entries = (list + 0x50) as *mut usize;
        let write_ptr = (list + 0x450) as *mut u32;
        let read_idx = *((list + 0x454) as *const u32) as usize;
        let count_ptr = (list + 0x458) as *mut u32;
        let write_idx = write_ptr.read() as usize;
        let count = count_ptr.read() as usize;
        if count < 4 || count + add_n > 121 || (read_idx + count) % 128 != write_idx % 128 {
            return (false, false);
        }
        let flags = *((list + 0x530) as *const usize);
        if flags == 0 || *((flags + 4) as *const u32) == 0x8000_0000 {
            return (false, false);
        }
        let target_fn = base + 0x015B_4AA0;
        let part_b_addr = (&raw mut PART_B_PHASE) as usize;
        let part_c_addr = (&raw mut PART_C_PHASE) as usize;
        let found = (0..count).find(|&j| {
            let phase = entries.add((read_idx + 1 + j) % 128).read();
            phase != 0
                && phase != part_b_addr
                && phase != part_c_addr
                && (phase as *const usize).read() == 0
                && ((phase + 0x08) as *const usize).read() == target_fn
                && ((phase + 0x1C) as *const u32).read() == 1
        });
        let Some(lj) = found else {
            return (false, false);
        };
        let src_phase = entries.add((read_idx + 1 + lj) % 128).read();
        let src_this = ((src_phase + 0x10) as *const usize).read();
        let src_arg = ((src_phase + 0x18) as *const u32).read();
        PART_B_PHASE.dep_sem = 0;
        PART_B_PHASE.fn_ptr = lighting_part_b_entry as *const () as usize;
        PART_B_PHASE.this_ptr = src_this;
        PART_B_PHASE.arg_u32 = src_arg;
        PART_B_PHASE.phase_id = 1;
        if three_way {
            PART_C_PHASE.dep_sem = 0;
            PART_C_PHASE.fn_ptr = lighting_part_c_entry as *const () as usize;
            PART_C_PHASE.this_ptr = src_this;
            PART_C_PHASE.arg_u32 = src_arg;
            PART_C_PHASE.phase_id = 1;
        }
        for j in (lj + 1..count).rev() {
            let from = (read_idx + 1 + j) % 128;
            let to = (read_idx + 1 + j + add_n) % 128;
            entries.add(to).write(entries.add(from).read());
        }
        entries.add((read_idx + 1 + lj + 1) % 128).write(part_b_addr);
        if three_way {
            entries.add((read_idx + 1 + lj + 2) % 128).write(part_c_addr);
        }
        write_ptr.write(((write_idx + add_n) % 128) as u32);
        count_ptr.write((count + add_n) as u32);
        light_sync_reset();
        (true, three_way)
    }
}

/// Binds a static global CBV (`base + cbv_rva`) into `gctx + 0x5540` under
/// the engine's global variable id at `base + id_rva`, as `0x3574440` /
/// `0x1d9c50` do.
#[inline]
unsafe fn bind_static_cbv(base: usize, gctx: usize, id_rva: usize, cbv_rva: usize) {
    // SAFETY: the caller's: a live `gctx` on its own thread.
    unsafe {
        let id = *((base + id_rva) as *const u16) as u32;
        if id == 0 {
            return;
        }
        let slot = (id >> 2) as usize;
        let cbv = (base + cbv_rva) as u64;
        let cell = (gctx + 0x5540 + slot * 8) as *mut u64;
        if cell.read() != cbv {
            cell.write(cbv);
            let dirty = (gctx + 0x20) as *mut u64;
            dirty.write(dirty.read() | (0x1000u64 << (id & 3)));
            let notify: extern "system" fn(usize, u32, u32) = std::mem::transmute(base + 0x04DA_8E20);
            notify(gctx, id, 0);
            *((gctx + 0x70C0 + slot * 2) as *mut u16) = 0;
        }
    }
}

/// Called by `larp_light_at_3f` (`0x15b4b71`). For Part B (role 2) or Part C
/// (role 3): binds the per-thread `gctx` deferred lighting globals Part A
/// sets on its own thread (no draws), and returns where the part begins,
/// `base + 0x15b5c3c` (`Marker 0x49`) or `base + 0x15b63ab`. Else 0.
extern "C" fn on_light_at_3f() -> usize {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role != 2 && role != 3 {
        return 0;
    }
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: on Part B's or C's worker after the prolog set its TLS and
    // `gctx`; the helpers bind per-thread `gctx` state only (REA's analysis).
    unsafe {
        let tls = read_tls_base();
        let gctx = *((tls + 0x12A8) as *const usize);
        // The depth copy (`0x11018c0`) is Part A's, on the card before B and C.
        *((tls + 0x973) as *mut u8) = 1;
        *((tls + 0x974) as *mut u32) = 0;
        // Stochastic RT reflections' per-thread state, which Part A sets
        // (`0x15b5723` -> `0x358f5a0(0)`, `0x15b5728` -> `0x3598ef0`) and B
        // and C read: without it a worker whose TLS had `0x9a4 == 0` or a
        // stale `0x9a0` took the fallback branch of `0x3599560` (REA,
        // `fd510ef3`).
        *((tls + 0x9A0) as *mut u32) = 0;
        *((tls + 0x9A4) as *mut u8) = 1;
        *((tls + 0x9A5) as *mut u8) = 0;
        let bind_gbuffers: extern "system" fn(usize) = std::mem::transmute(base + 0x050D_0D10);
        let bind_depth_srv: extern "system" fn() = std::mem::transmute(base + 0x050C_CB70);
        let bind_cbv_1: extern "system" fn() = std::mem::transmute(base + 0x001D_9C50);
        let bind_cbv_2: extern "system" fn() = std::mem::transmute(base + 0x001D_9CF0);
        let bind_gi_cbv: extern "system" fn() = std::mem::transmute(base + 0x0357_4440);
        if gctx != 0 {
            bind_gbuffers(gctx);
            bind_static_cbv(base, gctx, 0x0876_A790, 0x0876_A750);
            bind_static_cbv(base, gctx, 0x0876_F2E0, 0x0876_F2A0);
        }
        bind_depth_srv();
        bind_cbv_1();
        bind_cbv_2();
        bind_gi_cbv();
    }
    if role == 3 { base + 0x015B_63AB } else { base + 0x015B_5C3C }
}

/// Called by `larp_light_at_49` (`0x15b5c66`). Part A (role 1) signals
/// `PART_A_DONE` and goes to the epilog (`base + 0x15b6d84`). Else 0.
extern "C" fn on_light_at_49() -> usize {
    if TLS_LIGHT_ROLE.with(|c| c.get()) != 1 {
        return 0;
    }
    light_signal_part_a_done();
    LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84
}

/// Called by `larp_light_at_63b4` (`0x15b63b4: call 0x52d22e0`, before
/// `LockRT(1)` + `Marker 0x4e..0x53`). Three-way, Part B (role 2) ends here
/// and goes to the epilog; Part C carries on from here. Else 0.
extern "C" fn on_light_at_63b4() -> usize {
    if SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) && TLS_LIGHT_ROLE.with(|c| c.get()) == 2 {
        return LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84;
    }
    0
}

/// Replaces `0x15b58ae: call 0x369a50` (`Marker 0x47`): Part A signals
/// `PAST_46`.
extern "system" fn light_at_47(ctx: usize, marker_id: u32) -> u64 {
    if TLS_LIGHT_ROLE.with(|c| c.get()) == 1 {
        light_signal_past_46();
    }
    // SAFETY: the title's marker function.
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    f(ctx, marker_id)
}

/// Replaces `0x15b6207: call 0x3298510` (`49b`): Part B waits for `PAST_46`
/// before `0x25eed00` can touch the ping-pong history `0x076b9000`.
extern "system" fn light_at_49b(a: usize, b: usize, c: usize, d: usize) -> u64 {
    if TLS_LIGHT_ROLE.with(|cell| cell.get()) == 2 {
        light_wait(&PAST_46_FAST, |g| g.1);
    }
    // SAFETY: the function the title's call names.
    let f: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(LPT_BASE.load(Ordering::Relaxed) + 0x0329_8510) };
    f(a, b, c, d)
}

/// Replaces `0x15b644a: call 0x369a50` (`Marker 0x4e`): two-way, Part B
/// waits for `PART_A_DONE` (three-way it has ended before here).
extern "system" fn light_at_4e(ctx: usize, marker_id: u32) -> u64 {
    if TLS_LIGHT_ROLE.with(|c| c.get()) == 2 {
        light_wait(&PART_A_DONE_FAST, |g| g.2);
    }
    // SAFETY: the title's marker function.
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    f(ctx, marker_id)
}

unsafe extern "C" {
    fn larp_light_at_3f();
    fn larp_light_at_49();
    fn larp_light_at_63b4();
}

// Each stub: ask; on 0 go on to the call's own target, else drop the call's
// return address and jump where asked (at `0x3f`, with `rdi = rbx` as the
// body has it at `0x49`).
std::arch::global_asm!(
    "
    .globl larp_light_at_3f
larp_light_at_3f:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_3f}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    mov rdi, rbx
    jmp rax

    .globl larp_light_at_49
larp_light_at_49:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_49}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl larp_light_at_63b4
larp_light_at_63b4:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_63b4}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {target_63b4}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax
    ",
    on_3f = sym on_light_at_3f,
    on_49 = sym on_light_at_49,
    on_63b4 = sym on_light_at_63b4,
    marker_target = sym LIGHT_MARKER_TARGET,
    target_63b4 = sym LIGHT_63B4_TARGET,
);

/// Replaces `0x43c430f: call 0x43c4370` (`subrender_exec_task`) in the
/// worker loop: a lighting part's worker knows its role, and Parts A and B
/// (and the unsplit phase) run at `TIME_CRITICAL`, the frame's longest path.
extern "system" fn lpt_exec_task(task: usize, gctx: usize, async_ctx: usize) -> u64 {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    let base = LPT_BASE.load(Ordering::Relaxed);
    // 0 = other, 1 = Part A, 2 = Part B, 3 = Part C, 4 = lighting unsplit.
    let light_kind: u8 = if task != 0 && base != 0 {
        // SAFETY: `task` is a live record of the title's; `[task]` its phase.
        unsafe {
            let phase = (task as *const usize).read();
            if phase == 0 {
                0
            } else if phase == (&raw const PART_B_PHASE) as usize {
                2
            } else if phase == (&raw const PART_C_PHASE) as usize {
                3
            } else if ((phase + 0x08) as *const usize).read().wrapping_sub(base) == 0x015B_4AA0 {
                if SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire) { 1 } else { 4 }
            } else {
                0
            }
        }
    } else {
        0
    };
    let is_lighting = light_kind != 0;
    let prev_prio = if is_lighting && light_kind != 3 {
        // SAFETY: the current thread's pseudo-handle.
        unsafe {
            let h = GetCurrentThread();
            let old = GetThreadPriority(h);
            if old != THREAD_PRIORITY_ERROR_RETURN && old != THREAD_PRIORITY_TIME_CRITICAL {
                SetThreadPriority(h, THREAD_PRIORITY_TIME_CRITICAL);
                Some(old)
            } else {
                None
            }
        }
    } else {
        None
    };
    if is_lighting {
        TLS_LIGHT_ROLE.with(|c| c.set(if matches!(light_kind, 1..=3) { light_kind } else { 0 }));
        TLS_LIGHT_EPOCH.with(|c| c.set(SPLIT_EPOCH.load(Ordering::Acquire)));
    }
    // SAFETY: `base + 0x43c4370` is `subrender_exec_task`.
    let exec: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(base + 0x43C_4370) };
    let res = exec(task, gctx, async_ctx);
    if is_lighting {
        // Part A unblocks its waiters however it ended.
        if light_kind == 1 {
            light_signal_part_a_done();
        }
        TLS_LIGHT_ROLE.with(|c| c.set(0));
        if let Some(old) = prev_prio {
            // SAFETY: the current thread's pseudo-handle.
            unsafe {
                SetThreadPriority(GetCurrentThread(), old);
            }
        }
    }
    res
}

/// The batch order and the lighting split, for build 1.0.2.1 (by
/// `run_phases`' address): after the recording threads are placed, as the
/// split needs `run_phases` detoured.
fn install_lpt_scheduler(s: &Subrender, base: usize) {
    if s.run_phases != 0x43C_38A0 {
        return;
    }
    LPT_BASE.store(base, Ordering::Release);
    let Some(tls_idx) = larp_loader::title_tls_index() else {
        tracing::warn!("subrender LPT: the title's TLS index is not known; not installed");
        return;
    };
    TITLE_TLS_INDEX.store(tls_idx as usize, Ordering::Release);
    LIGHT_MARKER_TARGET.store(base + 0x0036_9A50, Ordering::Release);
    LIGHT_63B4_TARGET.store(base + 0x052D_22E0, Ordering::Release);

    const WAKE_OLD: [u8; 5] = [0xE8, 0xB1, 0x18, 0xC4, 0xFB];
    const LOCK_OLD: [u8; 5] = [0xE8, 0xFA, 0x7A, 0xAD, 0x00];
    const EXEC_OLD: [u8; 5] = [0xE8, 0x5C, 0x00, 0x00, 0x00];
    // SAFETY: 5-byte `call rel32` sites in `run_phases` (`0x43c38a0`) and the
    // worker loop (`0x43c4140`), each compared before it is changed, before
    // any title thread runs.
    unsafe {
        if let Err(e) = larp_loader::call_site(base + 0x43C_407A, &WAKE_OLD, lpt_defer_wake as *const () as usize) {
            tracing::warn!("subrender LPT: wake hook not placed: {e}");
            return;
        }
        if let Err(e) = larp_loader::call_site(base + 0x43C_3B41, &LOCK_OLD, lpt_lock_and_wake as *const () as usize) {
            tracing::warn!("subrender LPT: lock hook not placed: {e}");
            return;
        }
        if let Err(e) = larp_loader::call_site(base + 0x43C_430F, &EXEC_OLD, lpt_exec_task as *const () as usize) {
            // Without it no worker knows its part: no split.
            tracing::warn!("subrender LPT: exec hook not placed: {e}; no lighting split");
            return;
        }
        if RUN_PHASES.load(Ordering::Acquire) != 0 {
            const AT_3F_OLD: [u8; 5] = [0xE8, 0xDA, 0x4E, 0xDB, 0xFE];
            const AT_47_OLD: [u8; 5] = [0xE8, 0x9D, 0x41, 0xDB, 0xFE];
            const AT_49_OLD: [u8; 5] = [0xE8, 0xE5, 0x3D, 0xDB, 0xFE];
            const AT_49B_OLD: [u8; 5] = [0xE8, 0x04, 0x23, 0xCE, 0x01];
            const AT_63B4_OLD: [u8; 5] = [0xE8, 0x27, 0xBF, 0xD1, 0x03];
            const AT_4E_OLD: [u8; 5] = [0xE8, 0x01, 0x36, 0xDB, 0xFE];
            let free_ok = larp_loader::detour_found(base + 0x04EA_5B20, base + 0x04EA_5B74, safe_free_phase as *const () as usize, &ORIG_FREE_PHASE);
            let h1 = larp_loader::call_site(base + 0x015B_4B71, &AT_3F_OLD, larp_light_at_3f as *const () as usize);
            let h2 = larp_loader::call_site(base + 0x015B_58AE, &AT_47_OLD, light_at_47 as *const () as usize);
            let h3 = larp_loader::call_site(base + 0x015B_5C66, &AT_49_OLD, larp_light_at_49 as *const () as usize);
            let h4 = larp_loader::call_site(base + 0x015B_6207, &AT_49B_OLD, light_at_49b as *const () as usize);
            let h5 = larp_loader::call_site(base + 0x015B_644A, &AT_4E_OLD, light_at_4e as *const () as usize);
            match (free_ok, h1, h2, h3, h4, h5) {
                (Ok(()), Ok(()), Ok(()), Ok(()), Ok(()), Ok(())) => {
                    SPLIT_INSTALLED.store(true, Ordering::Release);
                    match larp_loader::call_site(base + 0x015B_63B4, &AT_63B4_OLD, larp_light_at_63b4 as *const () as usize) {
                        Ok(()) => {
                            SPLIT_3WAY_INSTALLED.store(true, Ordering::Release);
                            tracing::info!("lighting split: three parts (A = 0x3e..0x48, B = 0x49..0x15b63b4, C = 0x15b63ab..0x53)");
                        }
                        Err(e) => tracing::warn!("lighting split: the third part's hook not placed ({e}); two parts"),
                    }
                }
                res => tracing::warn!("lighting split: a hook not placed, no split: {res:?}"),
            }
        }
    }
    tracing::info!("subrender LPT: the {LPT_HOISTED} heaviest phases of a batch first");
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// The recording threads to run, if more than the build's: what
/// `LARP_SUBRENDER_WORKERS` asks for, else `most`.
fn asked(most: usize) -> Option<usize> {
    let Ok(text) = std::env::var("LARP_SUBRENDER_WORKERS") else {
        return (most > BUILT).then_some(most);
    };
    match text.trim().parse::<usize>() {
        Ok(n) if n == BUILT => None,
        Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
        _ => {
            tracing::warn!("recording threads: LARP_SUBRENDER_WORKERS={text} is not {BUILT} to {most}; the title keeps its {BUILT}");
            None
        }
    }
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    let Some(s) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked((BUILT + s.added.len().min(larp_loader::MAX_ADDED)).min(8)) else {
        install_lpt_scheduler(s, base);
        return;
    };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = larp_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<larp_loader::Moved> = s
        .tables
        .iter()
        .map(|t| larp_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { larp_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            install_lpt_scheduler(s, base);
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off"
            );
        }
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        larp_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { larp_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { larp_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &larp_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    larp_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    larp_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { larp_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { larp_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { larp_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { larp_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { larp_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        larp_track_load_first,
        larp_track_store_first,
        larp_track_clear_second,
        larp_track_load_second,
        larp_track_store_second,
        larp_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [larp_shadow_view_r12, larp_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { larp_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_cell_tls_and_track_made_share_and_zero_cells() {
        let entry = 0x1234_5670usize;
        let p0 = track_cell(entry, 5, 0);
        let p1 = track_cell(entry, 5, 0);
        assert_eq!(p0, p1);
        let p_other = track_cell(entry, 7, 1);
        assert_ne!(p0, p_other);
        // SAFETY: `p0` and `p_other` point into the leaked `[AtomicU64; 6]`.
        unsafe {
            (*p0).store(0xDEAD_BEEF, Ordering::Relaxed);
            (*p_other).store(0xCAFE_BABE, Ordering::Relaxed);
        }
        track_made(entry, 0);
        // SAFETY: same leaked cell; `track_made` zeroes in place without moving it.
        unsafe {
            assert_eq!((*p0).load(Ordering::Relaxed), 0);
            assert_eq!((*p_other).load(Ordering::Relaxed), 0);
        }
        // Subsequent TLS lookup returns the exact same pointer.
        assert_eq!(track_cell(entry, 5, 0), p0);
    }

    #[test]
    fn the_heaviest_phases_go_first_and_the_rest_keep_their_order() {
        let tasks = [(10, 0), (11, 30), (12, 5), (13, 30), (14, 0), (15, 90)];
        let mut out = [0; 6];
        hoist(&tasks, 2, &mut out);
        assert_eq!(out, [15, 11, 10, 12, 13, 14]);
        // No more than have a weight; more asked than there are.
        hoist(&tasks, 9, &mut out);
        assert_eq!(out, [15, 11, 13, 12, 10, 14]);
        hoist(&tasks, 0, &mut out);
        assert_eq!(out, [10, 11, 12, 13, 14, 15]);
    }

    #[test]
    fn the_lighting_parts_go_right_after_the_lighting_phase_across_the_ring_end() {
        const BASE: usize = 0x1000_0000;
        // Phases: dep_sem, fn_ptr, this, arg | id << 32.
        let phase = |f: usize, id: u64| Box::leak(Box::new([0usize, f, 0x77, (0x55 | (id << 32)) as usize]));
        let other = [phase(BASE + 0x100, 2), phase(BASE + 0x200, 3), phase(BASE + 0x300, 4), phase(BASE + 0x400, 5)];
        let lighting = phase(BASE + 0x015B_4AA0, 1);
        let flags: &'static [u32; 2] = Box::leak(Box::new([0, 1]));
        let list: &'static mut [usize] = Box::leak(vec![0usize; 0x600 / 8].into_boxed_slice());
        let at = |slot: usize| (0x50 / 8) + slot;
        // Read index 125, five queued in slots 126, 127, 0, 1, 2.
        let queued = [other[0].as_ptr() as usize, lighting.as_ptr() as usize, other[1].as_ptr() as usize, other[2].as_ptr() as usize, other[3].as_ptr() as usize];
        for (j, &p) in queued.iter().enumerate() {
            list[at((125 + 1 + j) % 128)] = p;
        }
        let words = list.as_mut_ptr() as usize;
        // SAFETY: the fake list, as long as the fields read.
        unsafe {
            *((words + 0x450) as *mut u32) = 2;
            *((words + 0x454) as *mut u32) = 125;
            *((words + 0x458) as *mut u32) = 5;
            *((words + 0x530) as *mut usize) = flags.as_ptr() as usize;
        }
        SPLIT_3WAY_INSTALLED.store(true, Ordering::Release);
        assert_eq!(inject_lighting_split(words, BASE), (true, true));
        let (b, c) = ((&raw const PART_B_PHASE) as usize, (&raw const PART_C_PHASE) as usize);
        let slots: Vec<usize> = (0..7).map(|j| list[at((125 + 1 + j) % 128)]).collect();
        assert_eq!(slots, [queued[0], queued[1], b, c, queued[2], queued[3], queued[4]]);
        // SAFETY: as above.
        unsafe {
            assert_eq!(*((words + 0x450) as *const u32), 4);
            assert_eq!(*((words + 0x458) as *const u32), 7);
            let (pb, pc) = (&raw const PART_B_PHASE, &raw const PART_C_PHASE);
            assert_eq!(((*pb).this_ptr, (*pb).arg_u32), (0x77, 0x55));
            assert_eq!((*pc).fn_ptr, lighting_part_c_entry as *const () as usize);
        }
        SPLIT_3WAY_INSTALLED.store(false, Ordering::Release);
    }
}
