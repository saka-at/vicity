#!/usr/bin/env python3
"""Read-only ViCity AMD pipeline assessment. Python 3.9+, no dependencies.

Examples (run from the checkout):
    python -B tools/gate/amd-pipelines.py path/to/vicity.log
    python -B tools/gate/amd-pipelines.py path/to/logs --cache path/to/cache --json

A directory selects run-*.log.err and vicity.log directly inside it. Supply
one copy per run. Pass the engine cache or its pipelines directory for
optional recipe counts. This tool never opens shader blobs or runs the game.

Exclusions alone do not prove a draw was lost. First requests may recover.
The once-per-pipeline drop messages identify affected IDs. Only the rolling
summary lines give counts, and those can omit startup and shutdown. Never
attribute those totals to individual shader hashes. The cache matches stage
and hash combinations, not exact graphics state. Recipe counts can overlap.
"""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re
import struct
import sys

# pipeline/make.rs. DIVE is a pixel program in this title revision.
RULES = {
    "06a8af4c912176a2": "AMD_MESH_RX9000",
    "4cc64e0e379e2541": "AMD_MESH_ASKED",
    "d36148c34da53e8c": "AMD_DIVE",
    "cad3ecfdcdcf2a7d": "AMD_GLASS_PREPASS",
}
STAGES = "vertex pixel domain hull geometry compute amplification mesh".split()
ANSI = re.compile(r"\x1b\[[0-9;]*m")
KEY = re.compile(r"\bpipeline=([0-9a-f]{32})\b")
SHADER = re.compile(r"\b(" + "|".join(STAGES) + r") ([0-9a-f]{16})\b")
COUNTS = re.compile(r"left out by the AMD (?:crash|glass prepass) workaround "
                    r"\(VICITY_AMD_(LEAVE_OUT|GLASS_PREPASS)\) (\d+)")


def quad_key(base):
    """Match make::quad_key. BLAKE3, one 42-byte block, first 16 output bytes.

    This is deliberately limited to this one input shape. The optional
    cache index only needs IDs already stored in the records.
    """
    if not re.fullmatch(r"[a-f0-9]{32}", base):
        raise ValueError("invalid pipeline key")
    data = (base + " quad mask").encode("ascii")
    msg = struct.unpack("<16I", data.ljust(64, b"\0"))
    iv = [0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
          0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19]
    state = iv + iv[:4] + [0, 0, len(data), 1 | 2 | 8]  # start, end, root

    def rotate(x, n):
        return (x >> n) | ((x << (32 - n)) & 0xFFFFFFFF)

    def mix(a, b, c, d, x, y):
        for word, p, q in ((x, 16, 12), (y, 8, 7)):
            state[a] = (state[a] + state[b] + word) & 0xFFFFFFFF
            state[d] = rotate(state[d] ^ state[a], p)
            state[c] = (state[c] + state[d]) & 0xFFFFFFFF
            state[b] = rotate(state[b] ^ state[c], q)

    for _ in range(7):
        for i in range(4):
            mix(i, 4+i, 8+i, 12+i, msg[2*i], msg[2*i+1])
        for i in range(4):
            mix(i, 4+(i+1)%4, 8+(i+2)%4, 12+(i+3)%4, msg[8+2*i], msg[9+2*i])
        msg = [msg[i] for i in (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)]
    return struct.pack("<4I", *(state[i] ^ state[i+8] for i in range(4))).hex()


def inspect_log(path):
    excluded, requested, dropped = {}, set(), {}
    totals = Counter()
    with path.open(encoding="utf-8-sig", errors="replace") as stream:
        for raw in stream:
            if "not run by the layer in the last" in raw:
                for category, n in COUNTS.findall(ANSI.sub("", raw)):
                    totals[category] += int(n)
            if "pipeline:" not in raw:
                continue
            line = ANSI.sub("", raw)
            match = KEY.search(line)
            if not match:
                continue
            key = match.group(1)
            if "pipeline: unavailable at first request" in line:
                requested.add(key)
            if 'reason="AMD ' not in line:
                continue
            if "pipeline: left out " in line:
                excluded[key] = "glass" if "amdxc64" in line else "driver"
            elif "left-out pipeline dropped" in line:
                dropped[key] = sorted(SHADER.findall(line))
    pairs = {}
    for key in excluded:
        variant = quad_key(key)
        if variant in excluded:
            pairs[variant] = key
    return {
        "run": path.parent.name if path.name == "vicity.log" else path.name,
        "exclusions": len(excluded),
        "driver": list(excluded.values()).count("driver"),
        "glass": list(excluded.values()).count("glass"),
        "quad_to_base": pairs,
        "unpaired_or_base": len(excluded) - len(pairs),
        "first_unavailable_amd": sorted(requested & excluded.keys()),
        "dropped_pipelines": dropped,
        "reported_driver_skips": totals["LEAVE_OUT"],
        "reported_glass_skips": totals["GLASS_PREPASS"],
    }


def recipes(folder):
    """Read only shader references from complete VICPSOS1 records."""
    path = folder / "created-pipelines.bin"
    if not path.is_file():
        path = folder / "pipelines" / "created-pipelines.bin"
    with path.open("rb") as stream:
        if stream.read(8) != b"VICPSOS1":
            raise ValueError("unrecognized pipeline cache format")
        end = path.stat().st_size
        while stream.tell() < end:
            size = stream.read(4)
            if len(size) != 4:
                raise ValueError("incomplete record length")
            length, = struct.unpack("<I", size)
            after = stream.tell() + length
            if length < 2 or after > end:
                raise ValueError("truncated pipeline record")
            count = stream.read(1)[0]
            if 2 + count * 9 > length:
                raise ValueError("invalid shader count")
            stages = []
            for stage, short in struct.iter_unpack("<BQ", stream.read(count * 9)):
                if stage >= len(STAGES):
                    raise ValueError("unknown shader stage")
                stages.append((STAGES[stage], f"{short:016x}"))
            stream.seek(after)
            yield tuple(sorted(stages))


def assess(paths, cache=None):
    runs = [inspect_log(p) for p in paths]
    affected = defaultdict(set)
    combos = {}
    for run in runs:
        for key, shaders in run["dropped_pipelines"].items():
            combos[tuple(shaders)] = 0
            for _, short in shaders:
                affected[short].add(key)
    hashes = sorted(set(RULES) | affected.keys())
    result = {"runs": runs, "shaders": {
        short: {"rule": RULES.get(short), "dropped_ids": sorted(affected[short])}
        for short in hashes
    }}
    if cache:
        total = flagged = 0
        counts = Counter()
        for recipe in recipes(cache):
            total += 1
            shorts = {short for _, short in recipe}
            counts.update(shorts)
            flagged += bool(shorts & RULES.keys())
            if recipe in combos:
                combos[recipe] += 1
        for short, row in result["shaders"].items():
            row["base_recipes"] = counts[short]
        result["cache"] = {"total": total, "flagged_base_recipes": flagged}
        for run in runs:
            run["matching_stage_recipes"] = {
                k: combos[tuple(stages)] for k, stages in run["dropped_pipelines"].items() if stages
            }
    return result


def display(report):
    for run in report["runs"]:
        print(f"{run['run']}  {run['exclusions']} AMD exclusions "
              f"({run['driver']} driver, {run['glass']} glass), "
              f"{len(run['quad_to_base'])} confirmed quad variants")
        print(f"  {len(run['first_unavailable_amd'])} logged first misses, "
              f"{len(run['dropped_pipelines'])} dropped pipeline IDs, "
              f"{run['reported_driver_skips']} driver and {run['reported_glass_skips']} glass skips reported")
        for key, stages in run["dropped_pipelines"].items():
            print("  ", key, ", ".join(f"{stage} {short}" for stage, short in stages))
    if "cache" in report:
        print(f"{report['cache']['flagged_base_recipes']} of {report['cache']['total']} "
              "base recipes contain a flagged shader")
    for short, row in report["shaders"].items():
        recipes_info = f", {row['base_recipes']} base recipes" if "base_recipes" in row else ""
        print(f"{short}  {row['rule'] or 'other stage'}  {len(row['dropped_ids'])} dropped IDs{recipes_info}")
    print("Totals cover logged intervals only. Recipe counts overlap. Zero reports do not certify a run.")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("logs", nargs="+", type=Path)
    parser.add_argument("--cache", type=Path, help="optional engine cache folder")
    parser.add_argument("--json", action="store_true", help="include quad-to-base mappings")
    args = parser.parse_args()
    paths = {}
    for item in args.logs:
        matches = [item]
        if item.is_dir():
            matches = sorted(item.glob("run-*.log.err")) + list(item.glob("vicity.log"))
            if not matches:
                parser.error(f"no logs in {item}")
        for path in matches:
            paths[path.resolve()] = None
    try:
        report = assess(paths, args.cache)
    except (OSError, ValueError, struct.error, IndexError) as error:
        parser.error(str(error))
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        display(report)


if __name__ == "__main__":
    main()
