# Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
"""Checks the mid-layer budget (larp `LARP_MIDLAYER_BUDGET=1`, `texplaces.rs`) after a run, and measures it.

    python -I midlayer_budget.py <work> <larp pipelines dir> <label> [--log <play.log>]

Reads larp's tex-drops.tsv (one row per kept texture dropped when the card was full, and per name asked for again
after its drop: time, position, in vehicle, path hash, index, first level, class, distance, bytes) and
tex-places.tsv (each texture's places: 25 m cells, or G for general). Writes <work>/doku/<label>-budget.md, appends
a row to <work>/doku/budget-history.tsv (one per run, for A/B over runs), and <work>/viewer/midlayer/budget.js for
the mid-layer stats page.

The checks (each PASS / FAIL / n/a, with counts):

1. Order: within each second of drops, no texture of an earlier class (far < unknown < general < near) is dropped
   after one of a later class. The order is remade about once a second and new kept textures enter between, so a
   few out-of-order drops are allowed (at most 2 %).
2. Far is far: every `far` drop's distance is beyond the keep range (300 m on foot, 400 m in a vehicle), and every
   `near` drop's is within it (+18 m: a cell's half diagonal).
3. Distance agrees with the places: the distance recomputed from tex-places.tsv and the logged position is not
   larger than the logged one (places only grow during a run), for far and near drops.
4. Near last: a `near` drop only in a second with no far / unknown / general one left to drop after it (warned,
   not failed: a near drop is allowed when nothing else is kept).
5. Rows against the log: the last `mid-layer budget:` line's counts match the rows (rows can lag by a second).

The measure: re-asks (a dropped texture read again) per class and overall, per 1,000 drops and per GB dropped,
MB read again per GB dropped, by first level and by pool family (C13: the coarse sets were the ones the C09 order
dropped wrongly), and the time from drop to re-ask. Compared with the earlier runs in budget-history.tsv.

C13 (larp `texplaces.rs`): the places file is tex-places-v2.tsv (tex-places.tsv of C09 read when v2 is missing),
the keep range of a kept set grows with its first level (300 m on foot / 400 m in a vehicle, times 2^first, first
at most 3): checks 2 use it.
The data names game content only by hashes, but stays in the work folder all the same.
"""
import collections, json, math, os, re, sys

args = sys.argv[1:]
log = None
if '--log' in args:
    i = args.index('--log')
    log = args[i + 1]
    del args[i:i + 2]
work, pipes, label = args[:3]
CELL = 25.0
ORDER = {'far': 0, 'unknown': 1, 'general': 2, 'near': 3, 'by_age': 9}


def rows(path):
    with open(path, encoding='utf-8', errors='replace') as f:
        r = [l.rstrip('\n').split('\t') for l in f if l.strip()]
    return [dict(zip(r[0], x)) for x in r[1:] if len(x) == len(r[0])]


def num(v, d=math.nan):
    try:
        return float(v)
    except (TypeError, ValueError):
        return d


drops_path = os.path.join(pipes, 'tex-drops.tsv')
places_path = os.path.join(pipes, 'tex-places-v2.tsv')
if not os.path.exists(places_path):
    places_path = os.path.join(pipes, 'tex-places.tsv')
if not os.path.exists(drops_path):
    print('midlayer_budget: no tex-drops.tsv (the run had neither LARP_MIDLAYER_BUDGET=1 nor LARP_TEX_LINKS=1)')
    sys.exit(0)
ev = rows(drops_path)
drops = [r for r in ev if r['event'] == 'drop']
agains = [r for r in ev if r['event'] == 'again']

places = {}
general = 0
if os.path.exists(places_path):
    for line in open(places_path, encoding='utf-8'):
        f = line.rstrip('\n').split('\t')
        if len(f) < 3:
            continue
        if f[2] == 'G':
            places[(f[0], f[1])] = None
            general += 1
        else:
            cells = []
            for c in f[2].split(';'):
                x, _, y = c.partition(',')
                try:
                    cells.append((int(x), int(y)))
                except ValueError:
                    pass
            places[(f[0], f[1])] = cells
cell_counts = collections.Counter(min(len(v), 16) for v in places.values() if v)

checks = []


def check(name, ok, detail, warn=False):
    state = 'n/a' if ok is None else ('PASS' if ok else ('WARN' if warn else 'FAIL'))
    checks.append((name, state, detail))


# 1. Order within each second.
by_sec = collections.defaultdict(list)
for r in drops:
    by_sec[int(num(r['t_s'], 0))].append(ORDER.get(r['class'], 9))
mode = 'by place' if any(r['class'] != 'by_age' for r in drops) else ('by age' if drops else 'none')
bad = 0
for sec, cls in by_sec.items():
    seen_max = -1
    for c in cls:
        if c == 9:
            continue
        if c < seen_max:
            bad += 1
        seen_max = max(seen_max, c)
placed = sum(1 for r in drops if r['class'] != 'by_age')
if placed:
    check('1. order (far, unknown, general, near) within each second', bad <= 0.02 * placed,
          f'{bad} of {placed} drops out of order ({bad / placed * 100:.2f} %, at most 2 %)')
else:
    check('1. order (far, unknown, general, near) within each second', None, f'no drops by place ({mode})')

# 2. Far is far, near is near.
far_bad = near_bad = far_n = near_n = 0
for r in drops:
    keep = (400.0 if r['in_vehicle'] == '1' else 300.0) * 2 ** min(int(num(r['first'], 0)), 3)
    d = num(r['distance_m'])
    if r['class'] == 'far':
        far_n += 1
        far_bad += not (d > keep)
    elif r['class'] == 'near':
        near_n += 1
        near_bad += not (d <= keep + 18)
check('2. far drops beyond the keep range (x 2^first), near ones within', (far_bad + near_bad == 0) if far_n + near_n else None,
      f'far {far_n} ({far_bad} wrong), near {near_n} ({near_bad} wrong)')

# 3. Distance from the places file.
worse = looked = 0
for r in drops:
    if r['class'] not in ('far', 'near') or not r['x']:
        continue
    cells = places.get((r['path_hash'], r['index']))
    if not cells:
        continue
    x, y = num(r['x']), num(r['y'])
    d = min(math.hypot(c[0] * CELL + CELL / 2 - x, c[1] * CELL + CELL / 2 - y) for c in cells)
    looked += 1
    # Logged distance is to the nearer of the player and the point ahead: never more than to the player.
    worse += d > num(r['distance_m']) + 1 and r['in_vehicle'] != '1'
check('3. logged distance agrees with tex-places.tsv (on foot)', (worse == 0) if looked else None,
      f'{looked} drops looked at, {worse} with a place farther than the logged distance')

# 4. Near last.
near_early = 0
for sec, cls in by_sec.items():
    for i, c in enumerate(cls):
        if c == 3 and any(o < 3 for o in cls[i + 1:]):
            near_early += 1
check('4. near ones only after the rest', (near_early == 0) if near_n else None,
      f'{near_early} near drops with another class dropped after them in the same second', warn=True)

# 5. Rows against the last log line.
if log and os.path.exists(log):
    last = None
    for line in open(log, encoding='utf-8', errors='replace'):
        if 'mid-layer budget: kept textures dropped' in line:
            last = line
    if last:
        m = re.search(r'dropped \[([^\]]*)\]', last)
        logged = sum(int(x) for x in re.findall(r'\b\w+ (\d+)\b', m.group(1))) if m else 0
        ok = len(drops) >= logged
        lag = len(drops) > 1.5 * logged + 100
        check('5. rows against the log line', ok and not lag,
              f'log {logged} drops at its last line, rows {len(drops)}' + (' (rows run far past the last line)' if lag else ''),
              warn=ok)
    else:
        check('5. rows against the log line', None, 'no mid-layer budget line in the log')

# The measure.
classes = sorted({r['class'] for r in drops}, key=lambda c: ORDER.get(c, 9))
first_drop = {}
for r in drops:
    first_drop.setdefault((r['path_hash'], r['index'], r['first']), num(r['t_s']))
gaps = collections.defaultdict(list)
for r in agains:
    t0 = first_drop.get((r['path_hash'], r['index'], r['first']))
    if t0 is not None:
        gaps[r['class']].append(num(r['t_s']) - t0)
per = []
for c in classes:
    n = sum(1 for r in drops if r['class'] == c)
    mb = sum(num(r['bytes'], 0) for r in drops if r['class'] == c) / 1048576
    a = sum(1 for r in agains if r['class'] == c)
    g = sorted(gaps[c])
    per.append({'class': c, 'drops': n, 'mb': round(mb), 'again': a, 'per_1000': round(a / n * 1000, 1) if n else 0,
                'median_s': round(g[len(g) // 2], 1) if g else None})
# By first level and by pool family; MB read again per GB dropped.
drop_bytes = {}
for r in drops:
    drop_bytes[(r['path_hash'], r['index'], r['first'])] = num(r['bytes'], 0)
pool_of = {}
for pth in sorted(__import__('glob').glob(os.path.join(work, 'doku', '*-pools.tsv'))):
    for pr in rows(pth):
        if num(pr.get('share'), 0) >= 0.9:
            pool_of[pr['path_hash'].lower()] = pr['pool'].split('/')[0]


def table_by(key):
    out = []
    for k in sorted({key(r) for r in drops}):
        ds = [r for r in drops if key(r) == k]
        ag = [r for r in agains if key(r) == k]
        mb = sum(num(r['bytes'], 0) for r in ds) / 1048576
        re_mb = sum(drop_bytes.get((r['path_hash'], r['index'], r['first']), 0) for r in ag) / 1048576
        out.append({'key': k, 'drops': len(ds), 'mb': round(mb), 'again': len(ag),
                    'per_1000': round(len(ag) / len(ds) * 1000, 1) if ds else 0,
                    'mb_again_per_gb': round(re_mb / (mb / 1024), 1) if mb else 0})
    return out


by_first = table_by(lambda r: r['first'])
by_family = table_by(lambda r: pool_of.get(r['path_hash'].lower(), '?'))
n_all = len(drops)
mb_all = sum(num(r['bytes'], 0) for r in drops) / 1048576
a_all = len(agains)
re_all = sum(drop_bytes.get((r['path_hash'], r['index'], r['first']), 0) for r in agains) / 1048576
summary = {'label': label, 'order': mode, 'drops': n_all, 'mb': round(mb_all), 'again': a_all,
           'mb_again_per_gb': round(re_all / (mb_all / 1024), 1) if mb_all else 0,
           'per_1000': round(a_all / n_all * 1000, 1) if n_all else 0,
           'per_gb': round(a_all / (mb_all / 1024), 1) if mb_all else 0,
           'places': len(places), 'general': general}

hist_path = os.path.join(work, 'doku', 'budget-history.tsv')
os.makedirs(os.path.dirname(hist_path), exist_ok=True)
hist = rows(hist_path) if os.path.exists(hist_path) else []
hist = [h for h in hist if h.get('label') != label]
cols = ['label', 'order', 'drops', 'mb', 'again', 'per_1000', 'per_gb', 'mb_again_per_gb', 'places', 'general', 'checks_failed']
summary['checks_failed'] = sum(1 for c in checks if c[1] == 'FAIL')
hist.append({k: str(summary[k]) for k in cols})
with open(hist_path, 'w', encoding='utf-8') as f:
    f.write('\t'.join(cols) + '\n')
    for h in hist:
        f.write('\t'.join(h.get(k, '') for k in cols) + '\n')

md = [f'# Mid-layer budget: {label}', '', f'Order: **{mode}**. {n_all:,} kept textures dropped ({mb_all:,.0f} MB), '
      f'{a_all:,} asked for again after their drop ({summary["per_1000"]} per 1,000 drops, {summary["per_gb"]} per GB). '
      f'Places known: {len(places):,} ({general:,} general).', '', '## Checks', '', '| Check | Result | Detail |', '|---|---|---|']
md += [f'| {n} | {s} | {d} |' for n, s, d in checks]
md += ['', '## By class', '', '| Class | Drops | MB | Asked again | per 1,000 | Median s to the re-ask |', '|---|---|---|---|---|---|']
md += [f"| {p['class']} | {p['drops']:,} | {p['mb']:,} | {p['again']:,} | {p['per_1000']} | {p['median_s'] if p['median_s'] is not None else ''} |" for p in per]
for title, tab in (('By first level', by_first), ('By pool family', by_family)):
    md += ['', f'## {title}', '', '| | Drops | MB | Asked again | per 1,000 | MB read again per GB dropped |', '|---|---|---|---|---|---|']
    md += [f"| {t['key']} | {t['drops']:,} | {t['mb']:,} | {t['again']:,} | {t['per_1000']} | {t['mb_again_per_gb']} |" for t in tab]
md += ['', '## Runs (budget-history.tsv)', '', '| ' + ' | '.join(cols) + ' |', '|' + '---|' * len(cols)]
md += ['| ' + ' | '.join(h.get(k, '') for k in cols) + ' |' for h in hist]
md += ['', 'Lower re-asks per 1,000 drops (or per GB) at a similar drop volume is the gain; compare runs on the same save and route.']
out_md = os.path.join(work, 'doku', f'{label}-budget.md')
with open(out_md, 'w', encoding='utf-8') as f:
    f.write('\n'.join(md) + '\n')

page = {'summary': summary, 'checks': checks, 'per_class': per, 'history': hist, 'by_first': by_first, 'by_family': by_family,
        'cells': sorted(cell_counts.items())}
out_js = os.path.join(work, 'viewer', 'midlayer', 'budget.js')
os.makedirs(os.path.dirname(out_js), exist_ok=True)
with open(out_js, 'w', encoding='utf-8') as f:
    f.write('window.MIDLAYER_BUDGET = ' + json.dumps(page, separators=(',', ':')) + ';\n')
for n, s, d in checks:
    print(f'{s:5} {n}: {d}')
print({k: summary[k] for k in ('order', 'drops', 'mb', 'again', 'per_1000', 'places', 'general')}, '->', out_md)
