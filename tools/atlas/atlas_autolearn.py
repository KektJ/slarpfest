# Ported from the Atlas Package (Atlas, Mid-Layer, Loom), GPL-3.0-or-later.
"""Automatic Atlas self-learning (L11): folds any `not_ahead` or `late` pipeline
keys from the finished run's `chunk-asks.tsv` into `chunk-general.txt` so the
next launch pre-compiles them at the menu without manual intervention.

Usage:
    python -I atlas_autolearn.py <chunk-asks.tsv> <pipelines_dir> [<mirror_dir>]
"""
import os
import re
import sys

HEX32 = re.compile(r"^[0-9a-fA-F]{32}$")


def main() -> int:
    if len(sys.argv) < 3:
        print("usage: atlas_autolearn.py <chunk-asks.tsv> <pipelines_dir> [<mirror_dir>]")
        return 1
    asks_path, pipes_dir = sys.argv[1], sys.argv[2]
    mirror_dir = sys.argv[3] if len(sys.argv) > 3 else None
    gen_path = os.path.join(pipes_dir, "chunk-general.txt")
    if not os.path.exists(asks_path) or not os.path.exists(gen_path):
        print("atlas-autolearn: missing chunk-asks.tsv or chunk-general.txt, skipped")
        return 0

    with open(gen_path, "r", encoding="utf-8", errors="replace") as f:
        lines = [l.strip() for l in f if l.strip()]
    # Lines are `key` or `key why` (larp writes the reason): compare keys.
    seen = {l.split()[0] for l in lines}
    added = []
    with open(asks_path, "r", encoding="utf-8", errors="replace") as f:
        header = f.readline()
        for raw in f:
            parts = raw.rstrip("\r\n").split("\t")
            if len(parts) < 10:
                continue
            kind, key = parts[5].strip(), parts[9].strip()
            if kind in ("not_ahead", "late") and HEX32.match(key) and key not in seen:
                seen.add(key)
                lines.append(key)
                added.append(key)

    if not added:
        print(f"atlas-autolearn: 0 new keys (total {len(lines)})")
        return 0

    payload = "\n".join(lines) + "\n"
    tmp = gen_path + ".tmp"
    with open(tmp, "wb") as f:
        f.write(payload.encode("utf-8"))
    os.replace(tmp, gen_path)
    if mirror_dir and os.path.isdir(mirror_dir):
        mpath = os.path.join(mirror_dir, "chunk-general.txt")
        mtmp = mpath + ".tmp"
        with open(mtmp, "wb") as f:
            f.write(payload.encode("utf-8"))
        os.replace(mtmp, mpath)
    print(f"atlas-autolearn: +{len(added)} new keys added to chunk-general.txt (total {len(lines)})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
