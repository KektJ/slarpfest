# Atlas and Mid-Layer (on by default)

Two parts of the **Atlas Package** (`ciips/ATLAS` v2.1, GPL-3.0-or-later), ported to slarpfest:

- **Atlas**: makes graphics pipelines ahead of their first draw by where the player is, so
  entering a new area doesn't freeze on pipeline creation.
- **Mid-Layer**: when the kept mip textures must shrink, drops them by distance from the player
  (far first, near last) instead of oldest first, and lets them use more of the card's unused memory.

Both are on by default since slarpfest v1.1.0. `LARP_CHUNKS=0` and `LARP_MIDLAYER_BUDGET=0` turn
them off, which gives slarpfest's behaviour before them.

The player's position comes from the game's camera (the viewport records frame generation reads),
with the vehicle flag guessed from its speed: in a vehicle from 10 m/s, on foot again below 4 m/s.
The co-op script tick would be used first, but in game it is never called.

> **Measured** (one ~90 s run each, same save and route, Series S 2560x1440, RTX 4070 Ti, warm
> cache): pipeline waits in play went from 54 (7.1 s, one of 6.2 s) to 17 (0.27 s, worst 59 ms);
> the worst 10% of moments from 7.4 to 25.5 fps; 90% of first uses were ready ahead. Textures
> dropped: 72,495 to 16,864; asked for again: 42,340 to 6,917. Average fps was about the same.

## Switches

| Variable | Values | What it does |
|---|---|---|
| `LARP_CHUNKS` | `0` | On by default; `0` turns off the chunk loader (and with it the Atlas). |
| `LARP_CHUNKS_ATLAS` | `only`, `1`, `0` | `only` (default): the Atlas tables alone (what the Atlas Package measured). `1`: the tables plus what play learns (`chunk-pipelines.txt`). `0`: no tables. |
| `LARP_CHUNKS_MAX` | number | The most pipelines handed over in one run (default 8000). |
| `LARP_CHUNKS_LEAD` | `0` | Turns off looking ahead of a moving vehicle. |
| `LARP_MIDLAYER_BUDGET` | `0` | On by default; `0` turns off the Mid-Layer drop order and its larger cap. |
| `LARP_TEX_ATLAS` | `0`, `1` | The map's texture places (`atlas-textures.txt`). On with the Mid-Layer unless `0`. |
| `LARP_TEX_LINKS` | `1` | Research only: lists every streamed texture in `tex-links.tsv`. |



## Files beside the pipeline cache

All of these live in the pipeline cache folder (`<cache>\pipelines`, or `LARP_PIPELINE_CACHE_DIR`).

The Atlas reads these. slarpfest doesn't ship them, because they're made from the game's files:
`setup-runtime.cmd` downloads them from the Atlas Package (`ciips/ATLAS` at `06a480e`, SHA-256
checked) into `bin\atlas\`, and the launcher copies any that are missing into the cache's
`pipelines` folder (never over one already there, since two of them grow with play). Without them
the game runs; the Atlas then has nothing to make ahead, and the Mid-Layer learns places as you play.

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
