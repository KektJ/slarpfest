# Atlas and Mid-Layer (beta, off by default)

Two parts of the **Atlas Package** (`ciips/ATLAS` v2.1, GPL-3.0-or-later), ported to slarpfest:

- **Atlas**: makes graphics pipelines ahead of their first draw by where the player is, so
  entering a new area doesn't freeze on pipeline creation.
- **Mid-Layer**: when the kept mip textures must shrink, drops them by distance from the player
  (far first, near last) instead of oldest first, and lets them use more of the card's unused memory.

Everything is off unless you turn it on. With every switch below unset, slarpfest behaves as before.

> **Status: untested in game.** The port compiles and its unit tests compile. It hasn't been
> run with the game yet. Try it on a copy of your cache folder and compare against a run without it.

## Switches

| Variable | Values | What it does |
|---|---|---|
| `LARP_CHUNKS` | `1` | Turns on the chunk loader (needed for the Atlas). |
| `LARP_CHUNKS_ATLAS` | `1`, `only` | `1`: the Atlas tables plus what play learns (`chunk-pipelines.txt`). `only`: the Atlas tables alone (what the Atlas Package measured). |
| `LARP_CHUNKS_MAX` | number | The most pipelines handed over in one run (default 8000). |
| `LARP_CHUNKS_LEAD` | `0` | Turns off looking ahead of a moving vehicle. |
| `LARP_MIDLAYER_BUDGET` | `1` | Turns on the Mid-Layer drop order and its larger cap. |
| `LARP_TEX_ATLAS` | `0`, `1` | The map's texture places (`atlas-textures.txt`). On by default with `LARP_MIDLAYER_BUDGET=1`. |
| `LARP_TEX_LINKS` | `1` | Research only: lists every streamed texture in `tex-links.tsv`. |

A typical setup is `LARP_CHUNKS=1`, `LARP_CHUNKS_ATLAS=only` and `LARP_MIDLAYER_BUDGET=1`.

## Files beside the pipeline cache

All of these live in the pipeline cache folder (`<cache>\pipelines`, or `LARP_PIPELINE_CACHE_DIR`).

The Atlas reads these. slarpfest doesn't ship them, because they're made from the game's files.
Copy them from the Atlas Package's `tables/` folder:

| File | Used by |
|---|---|
| `atlas-cells.txt`, `atlas-effects.txt` | Atlas (`LARP_CHUNKS_ATLAS`). Missing: the Atlas stays off, with a warning. |
| `chunk-general.txt` | Atlas: pipelines not tied to a place, handed over at the menu. Grows with play. |
| `atlas-textures.txt` | Mid-Layer: each texture's places on the map. |
| `tex-general-pools.txt` | Mid-Layer: texture files used everywhere (peds, vehicles, UI). |
| `tex-places-v2.tsv` | Mid-Layer: places learned in play. Grows with play. |

The pipeline keys in these tables match slarpfest's own: 1,670 of slarpfest's 1,970 early-pipeline
keys appear in the Atlas Package's `chunk-general.txt`.

A run writes `chunk-asks.tsv` (each first use: ready, late, not ahead), `chunk-pipelines.txt`,
`chunk-last-position.txt` and, with the Mid-Layer, `tex-drops.tsv`.

## Tools

- `python -I tools/atlas/atlas_autolearn.py <pipelines>\chunk-asks.tsv <pipelines>` after a run: adds every
  pipeline that was late or not made ahead to `chunk-general.txt`, so the next start makes it at the menu.
- `python -I tools/atlas/midlayer_budget.py <work dir> <pipelines> <label>`: checks the drop order of a run
  from `tex-drops.tsv` and writes a report into `<work dir>`.

The tools that build the tables from the game's files (and the map viewer) stay in the Atlas Package.

## How it differs from the Atlas Package

- **Player position.** The Atlas Package reads it from memory offsets that aren't in its repository.
  slarpfest reads it each frame through the game's own script natives (`PLAYER_PED_ID`,
  `GET_ENTITY_COORDS`, `GET_VEHICLE_PED_IS_USING`), using the script tick co-op already has. Every
  native is checked against the game build first; on any other build the position stays off, and so
  do the Atlas and the Mid-Layer's place order. Co-op itself stays off unless `LARP_COOP=1`.
- **No release.** slarpfest can't take a made pipeline back, so the Atlas Package's "release out of
  range" isn't here. Pipelines made ahead stay for the run. `LARP_CHUNKS_MAX` and the background
  pre-warm's memory guard bound them (making pauses when VRAM, the process's RAM or Windows' commit
  runs short). Pipelines handed over but not made yet are taken off the queue once out of range.
- **Workers.** Pipelines are made from their blobs by two workers of their own, the same way the
  background pre-warm makes them. They don't run while the title is held at the menu or while a draw
  waits for a pipeline. The far ring is made only when nothing else waits.
- **Not ported:** Loom (its files replace slarpfest's own), the research lists (`chunk-timeline.tsv`,
  `chunk-usage.tsv`, `chunk-slow.tsv`), relearning a pipeline's place after it sat idle, the VRAM
  line, `keydump.rs`, and the table-building tools.

## Credits

Includes Atlas Package (Atlas, Mid-Layer, Loom) — GPL-3.0-or-later.
