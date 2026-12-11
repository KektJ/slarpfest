# Loom's barriers (test switches)

Part of Loom, the third layer of the [Atlas Package](https://git.gtahub.st/ciips/ATLAS)
(GPL-3.0-or-later), ported onto slarpfest's barrier code in
`crates/larp-gpu/src/barriers/loom.rs`. Everything here is **off** unless
switched on, and is in slarpfest to be measured: see "Promote or remove"
below.

| Switch | Loom item | What it changes |
|---|---|---|
| `LARP_BARRIER_COALESCE=1` | C34, C46 | Title `Barrier` calls with no work between them are held back and recorded as one call before the list's next work; global barriers another one covers are dropped. The barriers themselves do not change. |
| `LARP_COMPUTE_CHAIN=1` | C27 | After a title barrier that orders all work (or all shading) before it for all work (all shading) after it, while only the title's compute dispatches are recorded, later title buffer barriers wait for compute shading only. |
| `LARP_COMPUTE_CHAIN_TEX=1` | C32 | The same for texture barriers whose layout and accesses before are a compute shader's. |
| `LARP_SYNC_AFTER_COMPUTE=1` | C41 | Title barriers held back until a compute dispatch, and naming only shading after, make only compute shading wait; graphics shading waits for that compute through one barrier before the list's next other work. Compute can then overlap graphics that is still running. |

The last three change which work the card waits for. A mistake there shows
as flicker, broken shadows or smeared frames, not as a crash, so a test run
needs watching, not only its log.

## How it fits

- The host command list hands itself out only through accessors
  (`HostList::list`, `list7`): every recording first records the barriers
  held back, and ends a compute chain.
- A compute dispatch of the title's opens a `HostList::dispatching` guard:
  the barriers held back are recorded for the dispatch (C41's narrowing),
  and what the dispatch records ahead of itself keeps the chain.
- The layer's own barriers (`barriers::wait`, its copies) record everything
  held back first and end the chain, as do its ray-tracing structure builds
  (`HostList::list_own_work`), even inside a dispatch.
- slarpfest's widened wait before buffer copies (`Wait::CopyBefore`, all
  work) stays: Loom's `LARP_SCOPED_COPY_BARRIER` is not ported.
- Calls that only set state the next draw takes (targets, viewports,
  scissors, blend factor, stencil reference, vertex buffers) and markers
  or events keep the barriers held back, so calls around them can merge.
- Differences from Loom:
  - A compute chain starts only from one barrier entry that waits for all
    work (level 2) or all shading (level 1) on both sides and makes every
    write before it available (access before "common"), in a call that
    moves no texture out of compute's layouts; the title's full wait starts
    one too. Loom starts one from the stages or'ed over a call's entries,
    whatever their accesses. In the first test that left a lingering,
    ghost-like image on screen (2026-12-11): a pixel shader's writes from
    before the chain were never flushed.
  - The compute-to-graphics wait always covers every access (Loom's
    records nothing when the narrowed entries' accesses were all "common").
  - Loom's per-list work tracking (`drains.rs`) is replaced by one chain
    level on the list.

The log prints, at most every 30 s while any switch is on, a line
`barriers (Loom) the last 30 s` with the calls merged, chains started, entries narrowed by
a chain and before a dispatch, and the compute-to-graphics waits recorded.

## Not ported

Loom's other items: parallel ray-tracing builds and the barriers around
them (a later step, after a flicker fix in v1.3.0 made those barriers wide
on purpose), deep barriers (C51, C67), the copy-batch deferral (C56), the
separate compute queue (Loom's own measurements found it slower on PC), and
its per-frame counters.

## Promote or remove

Run with all four on, GPU-bound (3440x1440, DLSS Quality), against the same
build with them off, on the same route, watching for glitches. If a switch
shows a gain with no glitch, make it the default and remove its switch; if
it shows none, or glitches, remove it and its code.
