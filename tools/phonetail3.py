"""Partition long phone frames of a ViCity r3 phone-tail CSV. Pure Python 3.10+.

For each long frame of the presenting thread (Present to Present) every
tick gets exactly one label, the deepest record active then:

  1. a span (DXGI Present, ExecuteCommandLists, list close/open, title list
     reset, presenter lock, PSO miss/make, title Sleep loop, heap pass);
  2. a wait bracket stage (BeforePresent, PresentWait and its settle
     stages, fence/event/value waits);
  3. the engine place active on that thread (submitzones: Lock, Plan, ...,
     Execute, Queue, Present, ...), or "outside places": title code or an
     engine call that has no place;
  4. "unknown": no record covers the tick.

The unattributed remainder is outside places plus unknown. Capture
completeness is checked first; an incomplete capture fails (exit 2).
"""

import argparse
import bisect
import statistics
import sys
from collections import defaultdict

HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped")
MAX = 2**64 - 1
PLACES = ["Lock", "Plan", "Blocked", "Sweep", "Begin", "AskOnce", "Steps", "Preludes",
          "Flush", "Snapshots", "PiecesSend", "TextureSend", "SmallSend", "CardBefore",
          "Execute", "After", "Sync", "Queue", "Join", "Most", "Land", "Release",
          "Present", "Signal", "Wait", "FrameWait"]
OUTSIDE = 255
LOCK_SITES = ["submit", "settle", "cut", "own", "keep", "hand"]
SPANS = {"DxgiPresent", "Ecl", "ListClose", "ListOpen", "TitleReset", "PresenterLock",
         "PsoMiss", "PsoMake", "TitleSleep", "HeapPass"}
OPENERS = {"Entry", "PresentWait", "BeforePresent", "EventRegister", "ValueWait"}
CLOSERS = {"Wake", "Failed", "BeforeReady", "BeforeTimeout", "EventReady", "EventArmed",
           "ValueWoke", "ValueFailed"}
STAGES = {"SubmittedLock", "SubmissionWait", "Settle", "Settled", "LineLock", "RelayWait",
          "LineAgain", "RelayReturn", "RegistryLock", "WaitersLock", "Checked", "UnregisterLock"}
WHY_FENCE = 10
SUM, OPEN = -2, -3
OUTSIDE_LABEL = "outside places (title or unplaced engine call)"
UNKNOWN_LABEL = "unknown (no record)"


def place_name(i):
    return PLACES[i] if 0 <= i < len(PLACES) else ("outside" if i == OUTSIDE else f"place{i}")


def opens(kind, why):
    return kind in OPENERS or (why != WHY_FENCE and kind in ("SubmissionWait", "Settle"))


def closes(kind, why):
    return kind in CLOSERS or (why != WHY_FENCE and kind in ("SubmittedLock", "Settled"))


class Row:
    __slots__ = ("seq", "qpc", "kind", "tid", "frame", "why", "queue", "fence", "target",
                 "done", "graphics", "compute", "lists")

    def __init__(self, f):
        (self.seq, self.qpc, self.kind, self.tid, self.frame, self.why, self.queue, self.fence,
         self.target, self.done, self.graphics, self.compute, self.lists) = (
            int(f[0]), int(f[1]), f[3], int(f[4]), int(f[5]), int(f[6]), int(f[7]), int(f[8]),
            int(f[9]), int(f[10]), int(f[11]), int(f[12]), int(f[13]))


def rows(path):
    """Yields (Row, hz, threshold, dropped). Raises on a cut or malformed row."""
    with open(path, newline="", encoding="ascii") as file:
        if file.readline().rstrip("\r\n") != HEADER:
            raise ValueError("unexpected CSV header (not a phone-tail CSV)")
        for number, line in enumerate(file, 2):
            if not line.endswith("\n"):
                raise ValueError(f"row {number} is cut (no line end): the capture did not finish")
            f = line.rstrip("\r\n").split(",")
            if len(f) != 16:
                raise ValueError(f"row {number} has {len(f)} fields")
            yield Row(f), int(f[2]), int(f[14]), int(f[15])


class Capture:
    """Pass 1: completeness, clocks and Presents."""

    def __init__(self, path):
        self.errors = []
        self.hz = self.threshold = None
        self.anchor = self.end = None
        self.presents = []
        self.own = 0
        self.max_seq = -1
        seen = bytearray()
        dup = 0
        after_end = 0
        dropped = 0
        try:
            for r, hz, threshold, lost in rows(path):
                if self.hz is None:
                    self.hz, self.threshold = hz, threshold
                if hz != self.hz or hz <= 0 or threshold != self.threshold:
                    raise ValueError("mixed or invalid clock/threshold columns")
                dropped = max(dropped, lost)
                if self.end is not None:
                    after_end += 1
                if r.kind == "Anchor":
                    self.anchor = r
                elif r.kind == "End":
                    self.end = r
                elif r.kind == "Loss":
                    self.errors.append(f"Loss row at qpc {r.qpc} (ring overflow)")
                elif r.kind == "Limit":
                    self.errors.append(f"Limit row at qpc {r.qpc} (row cap reached)")
                elif r.kind == "Present":
                    self.presents.append((r.qpc, r.tid, r.frame))
                if r.seq != MAX:
                    if r.seq >= len(seen):
                        seen.extend(bytes(max(r.seq + 1 - len(seen), 1 << 20)))
                    if seen[r.seq]:
                        dup += 1
                    seen[r.seq] = 1
                    self.own += 1
                    self.max_seq = max(self.max_seq, r.seq)
        except ValueError as error:
            self.errors.append(str(error))
        if self.hz is None:
            self.errors.append("no rows")
            return
        if self.anchor is None:
            self.errors.append("no Anchor row")
        if self.threshold != 0:
            self.errors.append(f"VICITY_PHONE_TAIL_MS={self.threshold}: short waits were dropped")
        if dropped:
            self.errors.append(f"dropped={dropped}: ring overflow")
        if dup:
            self.errors.append(f"{dup} duplicate seq values")
        if after_end:
            self.errors.append(f"{after_end} rows after End")
        e = self.end
        if e is None:
            self.errors.append("no End row: the final drain did not run (forced exit, cap, busy writer or crash)")
        else:
            flags = e.lists
            for bit, what in ((1, "a producer was still inside the recorder at the stop"),
                              (2, "reservations were not all drained"),
                              (4, "ring overflow"), (8, "row cap")):
                if not flags & bit:
                    self.errors.append(f"End flag {bit}: {what}")
            if e.target != e.done:
                self.errors.append(f"End head {e.target} != tail {e.done}")
            if self.own + e.graphics != e.done:
                self.errors.append(f"accounting: {self.own} rows with seq + {e.graphics} folded "
                                   f"!= {e.done} events")
            if self.max_seq >= e.done:
                self.errors.append("seq beyond the drained tail")
        if self.anchor is not None and self.anchor.lists and e is not None:
            ticks = e.fence - self.anchor.graphics
            secs = (e.qpc - self.anchor.qpc) / self.hz
            self.tsc_hz = ticks / secs if secs > 0 and ticks > 0 else None
        else:
            self.tsc_hz = None
        self.presents.sort()

    def ms(self, ticks):
        return ticks * 1000.0 / self.hz


class Frame:
    def __init__(self, tid, number, start, end):
        self.tid, self.number, self.start, self.end = tid, number, start, end
        self.zones, self.spans, self.waits, self.sums, self.points = [], [], [], [], []


def frames_of(cap, args):
    by_tid = defaultdict(list)
    for qpc, tid, frame in cap.presents:
        by_tid[tid].append((qpc, frame))
    if not by_tid:
        return None, [], 0
    tid = max(by_tid, key=lambda t: len(by_tid[t]))
    first = cap.presents[0][0]
    stop = cap.end.qpc if cap.end is not None else MAX
    seq = by_tid[tid]
    out = []
    for (a, _), (b, number) in zip(seq, seq[1:]):
        secs = (b - first) / cap.hz
        if b <= a or b >= stop:
            continue
        if args.start is not None and secs < args.start:
            continue
        if args.end is not None and secs > args.end:
            continue
        out.append(Frame(tid, number, a, b))
    return tid, out, first


def collect(path, cap, tid, wanted):
    """Pass 2: the presenting thread's records and every lock hold for `wanted` frames."""
    wanted = sorted(wanted, key=lambda f: f.start)
    span_max = max((f.end - f.start for f in wanted), default=0)
    starts = [f.start for f in wanted]
    holds = []
    open_groups = []
    group = None

    def hit(lo, hi):
        i = bisect.bisect_right(starts, hi)
        out = []
        j = i - 1
        while j >= 0 and wanted[j].start + span_max >= lo:
            f = wanted[j]
            if f.end > lo and f.start < hi:
                out.append(f)
            j -= 1
        return out

    for r, _, _, _ in rows(path):
        if r.kind == "LockHold":
            holds.append(r)
            continue
        if group is not None and r.tid == group[0].tid and r.seq != MAX and (
                r.kind in STAGES or closes(r.kind, group[0].why)) and not opens(r.kind, r.why):
            group.append(r)
            if closes(r.kind, group[0].why):
                for f in hit(group[0].qpc, r.qpc):
                    if r.tid == tid:
                        f.waits.append(group)
                group = None
            continue
        if group is not None:
            open_groups.append(group)
            group = None
        if r.tid != tid:
            continue
        if opens(r.kind, r.why) and r.seq != MAX:
            group = [r]
        elif r.kind in ("Zone", "ZoneShort"):
            for f in hit(r.fence, r.qpc):
                f.zones.append(r)
        elif r.kind in SPANS:
            target = (lambda f: f.sums) if r.queue == SUM else (lambda f: f.spans)
            for f in hit(r.fence, r.qpc):
                target(f).append(r)
        elif r.kind in ("Submit", "Flight", "Present"):
            for f in hit(r.qpc, r.qpc):
                f.points.append(r)
    if group is not None:
        open_groups.append(group)
    return holds, open_groups


def wait_parts(group):
    """(start, end, label) for each stage of a wait group."""
    out = []
    opener = group[0].kind
    for a, b in zip(group, group[1:]):
        stage = a.kind if a is not group[0] else "enter"
        if stage == "LineAgain":
            stage = "RelayWait"
        out.append((a.qpc, b.qpc, f"wait {opener}/{stage}"))
    return out


def partition(cap, f):
    """Label of every tick in (start, end]: list of (start, end, label, level, cpu_ticks or None)."""
    a, b = f.start, f.end
    spans = [(r.fence, r.qpc, r.kind) for r in f.spans]
    waits = [p for g in f.waits for p in wait_parts(g)]
    zones = []
    for r in f.zones:
        if r.kind == "Zone":
            label = OUTSIDE_LABEL if r.why == OUTSIDE else f"engine {place_name(r.why)}"
        else:
            label = "short stages (folded)"
        zones.append((r.fence, r.qpc, label, r))
    cuts = {a, b}
    for lo, hi, *_ in spans + waits + zones:
        if a < lo < b:
            cuts.add(lo)
        if a < hi < b:
            cuts.add(hi)
    cuts = sorted(cuts)
    out = []
    for lo, hi in zip(cuts, cuts[1:]):
        mid = (lo + hi) / 2
        active = [s for s in spans if s[0] <= mid < s[1]]
        if active:
            label = max(active, key=lambda s: (s[0], -s[1]))[2]
            out.append((lo, hi, label, 3, None))
            continue
        active = [w for w in waits if w[0] <= mid < w[1]]
        if active:
            out.append((lo, hi, max(active, key=lambda w: (w[0], -w[1]))[2], 2, None))
            continue
        active = [z for z in zones if z[0] <= mid < z[1]]
        if active:
            z = active[0]
            if len(active) > 1:
                out.append((lo, hi, "overlapping zone records (corrupt)", 0, None))
            elif z[3].kind == "ZoneShort":
                # Exact totals, unknown order: split by share, never by place.
                r = z[3]
                cut = lo + (hi - lo) * r.target / max(r.qpc - r.fence, 1)
                out.append((lo, cut, "short stages: engine places", 1, None))
                out.append((cut, hi, "short stages: outside places", 1, None))
            else:
                out.append((lo, hi, z[2], 1, None))
            continue
        out.append((lo, hi, UNKNOWN_LABEL, 0, None))
    return out


def totals(parts):
    t = defaultdict(float)
    for lo, hi, label, *_ in parts:
        t[label] += hi - lo
    return t


def is_remainder(label):
    return label in (OUTSIDE_LABEL, UNKNOWN_LABEL, "short stages: outside places",
                     "overlapping zone records (corrupt)")


def cpu_lines(cap, f):
    if not cap.tsc_hz:
        return []
    acc = defaultdict(lambda: [0, 0])
    for r in f.zones + f.spans:
        if r.kind == "ZoneShort" or r.queue == OPEN or r.fence < f.start or r.qpc > f.end:
            continue
        label = (OUTSIDE_LABEL if r.why == OUTSIDE else f"engine {place_name(r.why)}") if r.kind == "Zone" else r.kind
        acc[label][0] += r.qpc - r.fence
        acc[label][1] += r.done
    lines = []
    for label, (wall, cycles) in sorted(acc.items(), key=lambda kv: -kv[1][0]):
        wall_ms = cap.ms(wall)
        cpu_ms = cycles * 1000.0 / cap.tsc_hz
        if wall_ms >= 0.5:
            flag = "  (cpu > wall: cycle units suspect)" if cpu_ms > wall_ms * 1.05 + 0.01 else ""
            lines.append(f"    {label:<48} wall {wall_ms:8.3f}  cpu {cpu_ms:8.3f}  "
                         f"off-cpu {max(0.0, wall_ms - cpu_ms):8.3f}{flag}")
    return lines


def lock_lines(cap, f, parts, holds):
    out = []
    waits = [(lo, hi, label) for lo, hi, label, *_ in parts
             if label == "engine Lock" or label.endswith("/SubmissionWait")]
    merged = []
    for lo, hi, label in waits:
        if merged and merged[-1][2] == label and merged[-1][1] == lo:
            merged[-1][1] = hi
        else:
            merged.append([lo, hi, label])
    for lo, hi, label in merged:
        if cap.ms(hi - lo) < 0.05:
            continue
        who = []
        for h in holds:
            if h.tid == f.tid or h.qpc <= lo or h.fence >= hi:
                continue
            kind = "sum of short holds" if h.queue == SUM else ("open at stop" if h.queue == OPEN else "hold")
            site = LOCK_SITES[h.why] if h.why < len(LOCK_SITES) else str(h.why)
            who.append(f"tid {h.tid} {kind} taken at {site} {cap.ms(min(h.qpc, hi) - max(h.fence, lo)):.3f} ms")
        held = "; ".join(who) if who else "no other holder recorded (wait = wake latency or unrecorded)"
        out.append(f"    {label} +{cap.ms(lo - f.start):.3f} for {cap.ms(hi - lo):.3f} ms: {held}")
    return out


def timeline(cap, f, parts, min_ms):
    merged = []
    for lo, hi, label, *_ in sorted(parts):
        if merged and merged[-1][2] == label and abs(merged[-1][1] - lo) <= 1:
            merged[-1][1] = hi
        else:
            merged.append([lo, hi, label])
    lines, small, small_n = [], 0.0, 0
    for lo, hi, label in merged:
        ms = cap.ms(hi - lo)
        if ms < min_ms:
            small += ms
            small_n += 1
            continue
        if small_n:
            lines.append(f"    {'':>9} {'':>9}  ({small_n} shorter segments, {small:.3f} ms)")
            small, small_n = 0.0, 0
        lines.append(f"    {cap.ms(lo - f.start):9.3f} {ms:9.3f}  {label}")
    if small_n:
        lines.append(f"    {'':>9} {'':>9}  ({small_n} shorter segments, {small:.3f} ms)")
    return lines


def report(cap, f, holds, baseline, first, args):
    parts = partition(cap, f)
    total = f.end - f.start
    t = totals(parts)
    accounted = sum(t.values())
    remainder = sum(v for k, v in t.items() if is_remainder(k))
    named = accounted - remainder
    print(f"\nFrame {f.number} tid {f.tid} end +{(f.end - first) / cap.hz:.6f} s "
          f"{cap.ms(total):.4f} ms qpc {f.start}..{f.end}")
    submits = [p for p in f.points if p.kind == "Submit"]
    if submits:
        print(f"  {len(submits)} Submit rows on this thread, lists {sum(p.lists for p in submits)}")
    print("  timeline (ms after the previous Present, duration, label):")
    for line in timeline(cap, f, parts, args.min_segment_ms):
        print(line)
    print("  exclusive totals:")
    for label, v in sorted(t.items(), key=lambda kv: -kv[1]):
        print(f"    {label:<48} {cap.ms(v):9.3f}  {100.0 * v / total:5.1f}%")
    if abs(accounted - total) > 2:
        print(f"  ERROR: partition sums to {cap.ms(accounted):.4f} ms, frame is {cap.ms(total):.4f} ms")
    print(f"  named {cap.ms(named):.3f} ms ({100.0 * named / total:.1f}%); unattributed remainder "
          f"{cap.ms(remainder):.3f} ms ({100.0 * remainder / total:.1f}%): outside places "
          f"{cap.ms(t[OUTSIDE_LABEL] + t['short stages: outside places']):.3f}, unknown {cap.ms(t[UNKNOWN_LABEL]):.3f}")
    sums = defaultdict(lambda: [0, 0])
    for r in f.sums:
        sums[r.kind][0] += r.lists
        sums[r.kind][1] += r.target
    if sums:
        print("  folded short spans in drains overlapping this frame (not placed, already inside the labels above): "
              + ", ".join(f"{k} n={n} {cap.ms(v):.3f} ms" for k, (n, v) in sorted(sums.items())))
    locks = lock_lines(cap, f, parts, holds)
    print("  lock waits on this thread and the recorded holders:")
    for line in locks or ["    none over 0.05 ms"]:
        print(line)
    cpu = cpu_lines(cap, f)
    if cpu:
        print("  thread cycles (VICITY_PHONE_TAIL_CPU) for whole records inside the frame:")
        for line in cpu:
            print(line)
    if baseline:
        med = {}
        base_totals = [totals(partition(cap, g)) for g in baseline]
        for label in set(t) | {k for bt in base_totals for k in bt}:
            med[label] = statistics.median(bt.get(label, 0.0) for bt in base_totals)
        excess = total - statistics.median(g.end - g.start for g in baseline)
        print(f"  against the median of {len(baseline)} earlier ordinary frames (frame excess "
              f"{cap.ms(excess):.3f} ms), largest changes:")
        diffs = sorted(((t.get(k, 0.0) - med[k], k) for k in med), reverse=True)
        for d, k in diffs[:8]:
            if cap.ms(d) >= 0.05:
                print(f"    +{cap.ms(d):8.3f}  {k}  (ordinary median {cap.ms(med[k]):.3f})")
        for d, k in sorted(diffs)[:3]:
            if cap.ms(d) <= -0.05:
                print(f"    {cap.ms(d):9.3f}  {k}  (ordinary median {cap.ms(med[k]):.3f})")
    return remainder, total


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("csv")
    p.add_argument("--min-ms", type=float, default=50.0, help="long frame: strictly over this (default 50)")
    p.add_argument("--start", type=float, help="first frame end, seconds after the first Present")
    p.add_argument("--end", type=float, help="last frame end, seconds after the first Present")
    p.add_argument("--limit", type=int, default=40, help="at most this many long frames, longest first")
    p.add_argument("--baseline", type=int, default=20, help="earlier ordinary frames to compare (0: none)")
    p.add_argument("--ordinary-ms", type=float, default=25.0)
    p.add_argument("--min-segment-ms", type=float, default=0.05, help="timeline lines at least this long")
    p.add_argument("--force", action="store_true", help="print even if incomplete (still exits 2)")
    args = p.parse_args(argv)
    cap = Capture(args.csv)
    if cap.errors:
        print("INCOMPLETE CAPTURE: coverage cannot be stated as known.")
        for e in cap.errors:
            print(f"  - {e}")
        if not args.force:
            return 2
        print("--force: what follows is a lower bound only.")
    if cap.hz is None or len(cap.presents) < 2:
        print("need at least two Present rows")
        return 2
    print(f"Capture {'INCOMPLETE' if cap.errors else 'complete'}: {cap.own} rows with seq, {cap.end.graphics if cap.end else '?'} folded, "
          f"{cap.end.done if cap.end else '?'} events; fold threshold {cap.anchor.compute if cap.anchor else '?'} us; "
          f"thread cycles {'on' if cap.tsc_hz else 'off'}")
    if cap.anchor is not None:
        first_unix = cap.anchor.target + (cap.presents[0][0] - cap.anchor.qpc) * 1000.0 / cap.hz
        print(f"First Present approx Unix ms {first_unix:.3f} (Anchor integer ms)")
    tid, frames, first = frames_of(cap, args)
    if not frames:
        print("no frames in the window")
        return 2 if cap.errors else 0
    long_frames = [f for f in frames if cap.ms(f.end - f.start) > args.min_ms]
    long_frames = sorted(long_frames, key=lambda f: f.start - f.end)[:args.limit]
    long_frames.sort(key=lambda f: f.start)
    ordinary = [f for f in frames if cap.ms(f.end - f.start) <= args.ordinary_ms]
    bases = {}
    for f in long_frames:
        i = bisect.bisect_right([g.end for g in ordinary], f.start)
        bases[f.number] = ordinary[max(0, i - args.baseline):i] if args.baseline else []
    wanted = {id(f): f for f in long_frames}
    for b in bases.values():
        for g in b:
            wanted[id(g)] = g
    print(f"Presenting thread {tid}: {len(frames)} frames in the window, "
          f"{len(long_frames)} over {args.min_ms} ms")
    holds, open_groups = collect(args.csv, cap, tid, list(wanted.values()))
    bad = []
    last = max((f.end for f in wanted.values()), default=0)
    for g in open_groups:
        if g[0].tid == tid and g[0].qpc < last:
            bad.append(f"open {g[0].kind} on the presenting thread from qpc {g[0].qpc}")
    if bad:
        print("INCOMPLETE CAPTURE: a wait on the presenting thread never closed:")
        for b in bad:
            print(f"  - {b}")
        if not args.force:
            return 2
    others = [g for g in open_groups if g[0].tid != tid or g[0].qpc >= last]
    if others:
        print(f"{len(others)} wait(s) still open at the stop, outside the frames read")
    worst = 0.0
    for f in long_frames:
        remainder, total = report(cap, f, holds, bases[f.number], first, args)
        worst = max(worst, remainder / total)
    if long_frames:
        print(f"\nLargest unattributed share among these frames: {100.0 * worst:.1f}%")
    return 2 if (cap.errors or bad) else 0


if __name__ == "__main__":
    sys.exit(main())
