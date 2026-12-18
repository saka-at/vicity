"""Partition long phone frames of a ViCity r4 phone-tail CSV. Pure Python 3.10+.

Pass 1 proves the file complete before anything is selected or printed:
contiguous row numbers, a CRC-32 of every byte before End, per-thread row
and event counts against the engine's ThreadEnd rows, ring events consumed
(sum of n) against End's drained tail, End flags, one Anchor, Stats and
Clock, exact submission and presenter lock pairs (Ask, Taken, Free per
thread, never two holders), contiguous zones per thread, properly nested
spans, wait groups and lock waits per thread, and one presenting thread
with strictly increasing meters. Any failure prints INCOMPLETE or CORRUPT
CAPTURE with reasons and exits 2. There is no --force.

Pass 2, per long frame of the presenting thread (Present to Present): every
tick gets one label, the innermost record active then (latest start; ties:
shortest, then lock wait > span > wait stage > zone). Folded short places
are their own bucket per enclosing record; a title Sleep loop is an
envelope with its inside-Sleep share printed, never named Sleep. Short
calls folded per frame are listed, never placed. The buckets plus the
unattributed remainder must equal the frame's wall time to the tick;
otherwise the reader fails (exit 2).
"""

import argparse
import bisect
import statistics
import sys
import zlib
from collections import defaultdict

HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped,row,n")
FORMAT = 4
MAX = 2**64 - 1
PLACES = ["Lock", "Plan", "Blocked", "Sweep", "Begin", "AskOnce", "Steps", "Preludes",
          "Flush", "Snapshots", "PiecesSend", "TextureSend", "SmallSend", "CardBefore",
          "Execute", "After", "Sync", "Queue", "Join", "Most", "Land", "Release",
          "Present", "Signal", "Wait", "FrameWait"]
OUTSIDE = 255
NO_ZONE = 254
LOCKS = ["submission", "presenter"]
LOCK_SITES = ["submit", "settle", "cut", "own", "keep", "hand", "present"]
SPANS = {"DxgiPresent", "Ecl", "ListClose", "ListOpen", "TitleReset", "PresenterLock",
         "PsoMiss", "PsoMake", "TitleSleep", "HeapPass"}
OPENERS = {"Entry", "PresentWait", "BeforePresent", "EventRegister", "ValueWait"}
CLOSERS = {"Wake", "Failed", "BeforeReady", "BeforeTimeout", "EventReady", "EventArmed",
           "ValueWoke", "ValueFailed"}
STAGES = {"SubmittedLock", "SubmissionWait", "Settle", "Settled", "LineLock", "RelayWait",
          "LineAgain", "RelayReturn", "RegistryLock", "WaitersLock", "Checked", "UnregisterLock"}
# The closers each opener's group may end with.
CLOSES_FOR = {"Entry": {"Wake", "Failed"}, "PresentWait": {"Wake", "Failed"},
              "BeforePresent": {"BeforeReady", "BeforeTimeout"}, "EventRegister": {"EventReady", "EventArmed"},
              "ValueWait": {"ValueWoke", "ValueFailed"}, "SubmissionWait": {"SubmittedLock"}, "Settle": {"Settled"}}
POINTS = {"Submit", "Flight", "Defer", "Publish", "Wake", "Issue", "RelaySignal", "Observed"}
MARKERS = {"ThreadEnd", "WaitOpen"}
WRITER = {"Anchor", "Stats", "Clock", "End", "Loss"}
WHY_FENCE = 10
EXACT, SUM, OPEN, UNPAIRED, LOOP = -1, -2, -3, -4, -5
CLEAN = 31
OUTSIDE_LABEL = "outside places (title or unplaced engine call)"
UNKNOWN_LABEL = "unknown (no record)"
ENVELOPE = "title Sleep loop envelope"


def place_name(i):
    return PLACES[i] if 0 <= i < len(PLACES) else ("outside" if i == OUTSIDE else f"place{i}")


def opens(kind, why):
    return kind in OPENERS or (why != WHY_FENCE and kind in ("SubmissionWait", "Settle"))


def closes(kind, why):
    return kind in CLOSERS or (why != WHY_FENCE and kind in ("SubmittedLock", "Settled"))


def zone_label(r):
    if r.kind == "ZoneShort":
        return None
    base = OUTSIDE_LABEL if r.why == OUTSIDE else f"engine {place_name(r.why)}"
    return base + (" (open at stop)" if r.queue == OPEN else "")


def catch_all(label):
    return (label in (OUTSIDE_LABEL, UNKNOWN_LABEL) or label.startswith("folded ")
            or label.startswith(ENVELOPE) or label.endswith("(open at stop)"))


class Row:
    __slots__ = ("seq", "qpc", "kind", "tid", "frame", "why", "queue", "fence", "target",
                 "done", "graphics", "compute", "lists", "row", "n")

    def __init__(self, f):
        (self.seq, self.qpc, self.kind, self.tid, self.frame, self.why, self.queue, self.fence,
         self.target, self.done, self.graphics, self.compute, self.lists, self.row, self.n) = (
            int(f[0]), int(f[1]), f[3], int(f[4]), int(f[5]), int(f[6]), int(f[7]), int(f[8]),
            int(f[9]), int(f[10]), int(f[11]), int(f[12]), int(f[13]), int(f[16]), int(f[17]))


class Corrupt(Exception):
    pass


def rows(path):
    """Yields (Row, hz, threshold, dropped, crc of every byte before this line)."""
    crc = 0
    with open(path, "rb") as file:
        head = file.readline()
        if head.rstrip(b"\r\n") != HEADER.encode():
            raise Corrupt("unexpected CSV header (not an r4 phone-tail CSV)")
        crc = zlib.crc32(head, crc)
        for number, raw in enumerate(file, 2):
            if not raw.endswith(b"\n"):
                raise Corrupt(f"line {number} is cut (no line end): the capture did not finish")
            f = raw.decode("ascii").rstrip("\r\n").split(",")
            if len(f) != 18:
                raise Corrupt(f"line {number} has {len(f)} fields")
            try:
                r = Row(f)
                hz, threshold, dropped = int(f[2]), int(f[14]), int(f[15])
            except ValueError as error:
                raise Corrupt(f"line {number}: {error}") from None
            yield r, hz, threshold, dropped, crc
            crc = zlib.crc32(raw, crc)


class Capture:
    """Pass 1: every check that makes the file's coverage provable."""

    def __init__(self, path):
        self.errors = []
        self.hz = self.threshold = None
        self.anchor = self.end = self.stats = self.clock = None
        self.presents = []
        self.events = 0
        self.rows = 0
        self.folded_rows = self.folded_events = 0
        self.jumps = set()
        self.open_locks = []
        self.open_pairs = []
        self.open_span_count = 0
        try:
            self._scan(path)
        except Corrupt as error:
            self.errors.append(str(error))
        if self.hz is None and not self.errors:
            self.errors.append("no rows")

    def err(self, text):
        if len(self.errors) < 200:
            self.errors.append(text)

    def _scan(self, path):
        seen = bytearray()
        per_tid = defaultdict(lambda: [0, 0])  # rows, events
        thread_ends = {}
        locks = {}            # (tid, lock) -> (state, row)  state: ask / taken
        holder = {}           # lock -> tid holding it
        group = None          # an open wait group being read (contiguous in the file)
        zone_end = {}         # tid -> end of its last zone row
        zone_open = {}        # tid -> the open zone row
        nest = defaultdict(list)   # tid -> stack of (start, end, what) in end order
        first_present = {}
        open_spans = defaultdict(int)
        pairs = {}            # (tid, "Card"/"Land", queue) -> row of the open begin
        latest = 0
        expected_row = 0
        end_seen = False
        anchors = 0

        def nested(tid, start, end, what):
            if end < start:
                self.err(f"{what} on tid {tid} ends before it starts ({start}..{end})")
                return
            stack = nest[tid]
            while stack and stack[-1][0] >= start:
                stack.pop()
            if stack and stack[-1][1] > start:
                s, e, w = stack[-1]
                self.err(f"crossing records on tid {tid}: {w} {s}..{e} and {what} {start}..{end}")
            stack.append((start, end, what))

        def close_group(g, open_at_stop):
            if not open_at_stop:
                nested(g[0].tid, g[0].qpc, g[-1].qpc, f"wait {g[0].kind}")
            else:
                self.open_waits[g[0].tid] = self.open_waits.get(g[0].tid, 0) + 1
                self.open_groups.append(g)

        self.open_waits = {}
        self.open_groups = []
        for r, hz, threshold, dropped, crc in rows(path):
            if end_seen:
                raise Corrupt(f"rows after End (row {r.row})")
            if r.row != expected_row:
                raise Corrupt(f"row number {r.row} where {expected_row} was due: rows are missing or repeated")
            expected_row += 1
            if self.hz is None:
                self.hz, self.threshold = hz, threshold
            if hz != self.hz or hz <= 0 or threshold != self.threshold:
                raise Corrupt("mixed or invalid clock/threshold columns")
            if dropped:
                raise Corrupt(f"dropped={dropped} at row {r.row}: ring overflow")
            if r.n < 0:
                raise Corrupt(f"row {r.row}: negative n")
            if r.row == 0 and r.kind != "Anchor":
                raise Corrupt("row 0 is not the Anchor")
            # A wait group is contiguous: opener, stages, closer (or a WaitOpen marker).
            if group is not None:
                if r.tid == group[0].tid and r.kind == "WaitOpen":
                    close_group(group, True)
                    group = None
                    self.rows += 1
                    continue
                if r.tid == group[0].tid and r.seq != MAX and not opens(r.kind, r.why) and (
                        r.kind in STAGES or closes(r.kind, group[0].why)):
                    group.append(r)
                    if closes(r.kind, group[0].why):
                        if r.kind not in CLOSES_FOR.get(group[0].kind, ()):
                            self.err(f"wait {group[0].kind} on tid {r.tid} (row {group[0].row}) closed by "
                                     f"{r.kind} (row {r.row}), a closer of another wait")
                        close_group(group, False)
                        group = None
                else:
                    raise Corrupt(f"wait group {group[0].kind} on tid {group[0].tid} from row {group[0].row} "
                                  f"is interrupted by row {r.row} ({r.kind}) without a closer")
            elif r.seq != MAX and opens(r.kind, r.why):
                group = [r]
            elif r.kind in CLOSERS:
                if first_present and r.qpc > min(first_present.values()):
                    self.err(f"{r.kind} on tid {r.tid} at row {r.row} closes no wait")
            elif r.kind == "WaitOpen":
                raise Corrupt(f"WaitOpen at row {r.row} without an open group")
            if r.kind == "End":
                self.end, end_seen = r, True
                if r.frame != crc & 0xFFFFFFFF:
                    self.err(f"CRC-32 of the file before End is {crc:08x}, End says {r.frame:08x}: bytes changed or missing")
                continue
            self.rows += 1
            self.events += r.n
            if r.seq != MAX:
                if r.seq >= len(seen):
                    seen.extend(bytes(max(r.seq + 1 - len(seen), 1 << 20)))
                if seen[r.seq]:
                    self.err(f"duplicate seq {r.seq}")
                seen[r.seq] = 1
            if r.kind not in MARKERS and r.kind not in WRITER:
                if r.tid == 0:
                    self.err(f"row {r.row} ({r.kind}) has no thread")
                per_tid[r.tid][0] += 1
                per_tid[r.tid][1] += r.n
            if r.n > 1 or r.queue in (SUM, LOOP) or r.kind == "ZoneShort":
                self.folded_rows += 1
                self.folded_events += r.n
            k = r.kind
            if k not in WRITER and k not in MARKERS and self.anchor is not None:
                lo = r.fence if (k in SPANS or k in ("Zone", "ZoneShort")) and r.queue != SUM else r.qpc
                if min(lo, r.qpc) < self.anchor.qpc:
                    self.err(f"row {r.row} ({k}) is older than the Anchor")
                latest = max(latest, r.qpc)
            if k in ("CardBegin", "LandBegin"):
                key = (r.tid, k[:4], r.queue)
                if key in pairs:
                    self.err(f"{k} on tid {r.tid} at row {r.row} while row {pairs[key]} is still open")
                pairs[key] = r.row
            elif k in ("CardEnd", "CardFailed", "LandEnd"):
                key = (r.tid, k[:4], r.queue)
                if pairs.pop(key, None) is None:
                    self.err(f"{k} on tid {r.tid} at row {r.row} without its begin")
            if k == "Anchor":
                anchors += 1
                self.anchor = r
                if r.why != FORMAT:
                    self.err(f"Anchor format {r.why}, this reader reads {FORMAT}")
            elif k == "Stats":
                if self.stats is not None:
                    self.err("two Stats rows")
                self.stats = r
            elif k == "Clock":
                self.clock = r
            elif k == "Loss":
                self.err(f"Loss row at qpc {r.qpc} (ring overflow)")
            elif k == "ThreadEnd":
                if r.tid in thread_ends:
                    self.err(f"two ThreadEnd rows for tid {r.tid}")
                thread_ends[r.tid] = r
            elif k == "Present":
                self.presents.append(r)
                first_present.setdefault(r.tid, r.qpc)
            elif k in ("Zone", "ZoneShort"):
                if r.qpc < r.fence:
                    self.err(f"{k} on tid {r.tid} at row {r.row} ends before it starts")
                if r.tid in zone_open:
                    self.err(f"zone row {r.row} on tid {r.tid} after its open-at-stop zone")
                last = zone_end.get(r.tid)
                if last is not None and last != r.fence:
                    self.err(f"zones on tid {r.tid} are not contiguous: one ends at {last}, the next "
                             f"(row {r.row}) starts at {r.fence}")
                zone_end[r.tid] = r.qpc
                if r.queue == OPEN:
                    zone_open[r.tid] = r
            elif k in SPANS:
                if r.queue == UNPAIRED:
                    self.err(f"{k} on tid {r.tid} at row {r.row}: end without its begin (writer anomaly)")
                elif r.queue != SUM:
                    nested(r.tid, r.fence, r.qpc, k)
                    if r.queue == OPEN:
                        open_spans[r.tid] += 1
            elif k in ("LockAsk", "LockTaken", "LockFree"):
                lock = r.target
                key = (r.tid, lock)
                state = locks.get(key)
                where = f"lock {lock} tid {r.tid} row {r.row}"
                if k == "LockAsk":
                    if state is not None:
                        self.err(f"{where}: Ask while already {state[0]} (no recursion or handoff allowed)")
                    locks[key] = ("ask", r)
                elif k == "LockTaken":
                    if state is None or state[0] != "ask":
                        self.err(f"{where}: Taken without its Ask")
                    elif holder.get(lock) not in (None, r.tid):
                        self.err(f"{where}: Taken while tid {holder[lock]} holds it (two holders)")
                    else:
                        nested(r.tid, state[1].qpc, r.qpc, "lock wait")
                    holder[lock] = r.tid
                    locks[key] = ("taken", r)
                else:
                    if state is None or state[0] != "taken":
                        self.err(f"{where}: Free without Taken on this thread (handoff: rejected for this study)")
                    else:
                        del locks[key]
                    if holder.get(lock) == r.tid:
                        del holder[lock]
        if group is not None:
            raise Corrupt(f"wait group {group[0].kind} on tid {group[0].tid} from row {group[0].row} has no "
                          "closer and no WaitOpen marker")
        if self.hz is None:
            return
        if anchors != 1:
            self.err(f"{anchors} Anchor rows")
        if self.threshold != 0:
            self.err(f"VICITY_PHONE_TAIL_MS={self.threshold}: short waits were dropped")
        if self.stats is None:
            self.err("no Stats row")
        if self.clock is None:
            self.err("no Clock row")
        e = self.end
        if e is None:
            self.err("no End row: the final drain did not run (forced exit, I/O error, busy writer or crash)")
            return
        for bit, what in ((1, "a producer was still inside the recorder at the stop"),
                          (2, "reservations were not all drained"), (4, "ring overflow"),
                          (8, "row cap reached"), (16, "writer anomalies (span ends without begins)")):
            if not e.lists & bit:
                self.err(f"End flag {bit} missing: {what}")
        if e.target != e.done:
            self.err(f"End head {e.target} != tail {e.done}")
        if self.events + e.graphics + e.compute != e.done:
            self.err(f"accounting: rows consume {self.events} events + {e.graphics} discarded + {e.compute} "
                     f"skipped != {e.done} drained")
        if e.compute:
            self.err(f"{e.compute} events skipped after the row cap")
        if len(seen) > e.done and any(seen[e.done:]):
            self.err("seq beyond the drained tail")
        if self.stats is not None:
            if self.stats.frame:
                self.err(f"{self.stats.frame} writer anomalies")
            if self.stats.why & 1:
                self.err("row cap reached")
        for tid, (n_rows, n_events) in per_tid.items():
            t = thread_ends.get(tid)
            if t is None:
                self.err(f"tid {tid} has rows but no ThreadEnd")
                continue
            if (t.done, t.target) != (n_rows, n_events):
                self.err(f"tid {tid}: file has {n_rows} rows / {n_events} events, engine wrote {t.done} / {t.target}")
            if t.graphics != open_spans.get(tid, 0):
                self.err(f"tid {tid}: {open_spans.get(tid, 0)} open spans in the file, engine says {t.graphics}")
            if t.lists != self.open_waits.get(tid, 0):
                self.err(f"tid {tid}: {self.open_waits.get(tid, 0)} open wait groups, engine says {t.lists}")
            z = zone_open.get(tid)
            if (t.why, t.fence) != ((z.why, z.fence) if z else (NO_ZONE, 0)):
                self.err(f"tid {tid}: open zone differs from ThreadEnd")
        for tid in thread_ends:
            if tid not in per_tid:
                self.err(f"ThreadEnd for tid {tid} without rows")
        if latest > e.qpc:
            self.err(f"a row is newer ({latest}) than the stop ({e.qpc})")
        self.open_pairs = sorted(pairs.values())
        self.open_span_count = sum(open_spans.values())
        self.open_locks = [(tid, lock, state, r) for (tid, lock), (state, r) in locks.items()]
        # Meters: one thread, strictly increasing time and number, inside the capture.
        tids = {p.tid for p in self.presents}
        if len(tids) > 1:
            self.err(f"Present rows on {len(tids)} threads {sorted(tids)}: presenter handoff (rejected for this study)")
        for a, b in zip(self.presents, self.presents[1:]):
            if b.qpc <= a.qpc:
                self.err(f"Present rows {a.row} and {b.row}: time not increasing ({a.qpc}, {b.qpc})")
            if b.frame <= a.frame:
                self.err(f"Present rows {a.row} and {b.row}: frame number not increasing")
            elif b.frame != a.frame + 1:
                self.jumps.add(b.row)
        if self.anchor is not None:
            for p in self.presents:
                if not self.anchor.qpc <= p.qpc <= e.fence:
                    self.err(f"Present row {p.row} outside the capture's admitted time")
                    break

    def ms(self, ticks):
        return ticks * 1000.0 / self.hz


class Frame:
    def __init__(self, tid, number, start, end):
        self.tid, self.number, self.start, self.end = tid, number, start, end
        self.items, self.sums, self.points = [], [], []


def frames_of(cap, args):
    out = []
    first = cap.presents[0].qpc
    for a, b in zip(cap.presents, cap.presents[1:]):
        if b.row in cap.jumps or b.qpc > cap.end.fence:
            continue
        secs = (b.qpc - first) / cap.hz
        if args.start is not None and secs < args.start:
            continue
        if args.end is not None and secs > args.end:
            continue
        f = Frame(b.tid, b.frame, a.qpc, b.qpc)
        f.before = a.frame
        out.append(f)
    return out, first


PRIO = {"lock": 4, "span": 3, "wait": 2, "zone": 1}


def collect(path, cap, tid, wanted):
    """Pass 2: the presenting thread's intervals for `wanted` frames and every lock hold."""
    wanted = sorted(wanted, key=lambda f: f.start)
    starts = [f.start for f in wanted]
    width = max((f.end - f.start for f in wanted), default=0)
    by_before = defaultdict(list)
    for f in wanted:
        by_before[f.before].append(f)
    stop, closed = cap.end.qpc, cap.end.fence
    holds = []
    asks = {}
    taken = {}
    group = None

    def hit(lo, hi):
        i = bisect.bisect_right(starts, hi)
        j = i - 1
        while j >= 0 and wanted[j].start + width >= lo:
            f = wanted[j]
            if f.end > lo and f.start < hi:
                yield f
            j -= 1

    def add(lo, hi, label, kind, extra=None):
        for f in hit(lo, hi):
            f.items.append((lo, hi, label, kind, extra))

    for r, *_ in rows(path):
        k = r.kind
        if k in ("LockAsk", "LockTaken", "LockFree"):
            key = (r.tid, r.target)
            if k == "LockAsk":
                asks[key] = r
            elif k == "LockTaken":
                a = asks.pop(key, None)
                if a is not None and r.tid == tid:
                    add(a.qpc, r.qpc, f"lock wait {LOCKS[r.target] if r.target < len(LOCKS) else r.target}",
                        "lock", ("wait", r.target, a.qpc, r.qpc, a.why))
                taken[key] = r
            else:
                t = taken.pop(key, None)
                if t is not None:
                    holds.append((r.target, r.tid, t.qpc, r.qpc, t.why, False))
            continue
        if group is not None:
            if k == "WaitOpen":
                stages, group = group, None
                for a, b in zip(stages, stages[1:] + [None]):
                    hi = b.qpc if b is not None else stop
                    stage = a.kind if a is not stages[0] else "enter"
                    if stage == "LineAgain":
                        stage = "RelayWait"
                    if r.tid == tid:
                        add(a.qpc, hi, f"wait {stages[0].kind}/{stage}" + ("" if b else " (open at stop)"), "wait")
                continue
            group.append(r)
            if closes(k, group[0].why):
                g, group = group, None
                if r.tid == tid:
                    for a, b in zip(g, g[1:]):
                        stage = a.kind if a is not g[0] else "enter"
                        if stage == "LineAgain":
                            stage = "RelayWait"
                        add(a.qpc, b.qpc, f"wait {g[0].kind}/{stage}", "wait")
            continue
        if r.seq != MAX and opens(k, r.why):
            group = [r]
            continue
        if r.tid != tid:
            continue
        if k in ("Zone", "ZoneShort"):
            if k == "ZoneShort":
                add(r.fence, r.qpc, None, "zone", r)
            else:
                add(r.fence, r.qpc, zone_label(r), "zone")
        elif k in SPANS:
            if r.queue == SUM:
                for f in by_before.get(r.frame, ()):
                    f.sums.append(r)
            elif r.queue == LOOP:
                add(r.fence, r.qpc, ENVELOPE, "span", r)
            else:
                label = (k if k != "Ecl" else f"Ecl") + (" (open at stop)" if r.queue == OPEN else "")
                add(r.fence, r.qpc, label, "span", r)
        elif k in POINTS or k == "Present":
            for f in hit(r.qpc, r.qpc):
                f.points.append(r)
    for (t, lock), r in taken.items():
        holds.append((lock, t, r.qpc, closed, r.why, True))
    for (t, lock), a in asks.items():
        if t == tid:
            add(a.qpc, stop, f"lock wait {LOCKS[lock] if lock < len(LOCKS) else lock} (open at stop)", "lock",
                ("wait", lock, a.qpc, closed, a.why))
    return holds


def partition(cap, f):
    """[(lo, hi, label, item)] covering (start, end] exactly, innermost record first."""
    a, b = f.start, f.end
    items = sorted((it for it in f.items if min(it[1], b) > max(it[0], a)), key=lambda it: max(it[0], a))
    cuts = sorted({a, b} | {max(it[0], a) for it in items} | {min(it[1], b) for it in items})
    out, active, i = [], [], 0
    rank = lambda it: (it[0], -it[1], PRIO[it[3]])
    for lo, hi in zip(cuts, cuts[1:]):
        active = [it for it in active if min(it[1], b) > lo]
        while i < len(items) and max(items[i][0], a) <= lo:
            active.append(items[i])
            i += 1
        if not active:
            out.append((lo, hi, UNKNOWN_LABEL, None))
            continue
        best = max(active, key=rank)
        label = best[2]
        if best[3] == "zone" and label is None:
            parents = [it for it in active if it[3] != "zone"]
            parent = max(parents, key=rank)[2] if parents else "thread"
            label = f"folded places < fold threshold, within {parent}"
        out.append((lo, hi, label, best))
    return out


def totals(parts):
    t = defaultdict(int)
    for lo, hi, label, _ in parts:
        t[label] += hi - lo
    return t


def lock_lines(cap, f, holds):
    out = []
    for lo, hi, label, kind, extra in f.items:
        if kind != "lock":
            continue
        lo2, hi2 = max(lo, f.start), min(hi, f.end)
        if cap.ms(hi2 - lo2) < 0.05:
            continue
        _, lock, wlo, whi, site = extra
        whi = min(whi, hi2)
        by = defaultdict(list)
        for hlock, htid, hlo, hhi, hsite, hopen in holds:
            if hlock != lock or htid == f.tid or hhi <= lo2 or hlo >= whi:
                continue
            by[(htid, hsite, hopen)].append((max(hlo, lo2), min(hhi, whi)))
        covered = []
        parts = []
        for (htid, hsite, hopen), spans in sorted(by.items()):
            ticks = sum(h - l for l, h in spans)
            covered.extend(spans)
            name = LOCK_SITES[hsite] if hsite < len(LOCK_SITES) else str(hsite)
            parts.append(f"tid {htid} held it (taken at {name}{', open at stop' if hopen else ''}) "
                         f"{cap.ms(ticks):.3f} ms")
        covered.sort()
        union, cur = 0, None
        for l, h in covered:
            if cur is None or l > cur[1]:
                if cur:
                    union += cur[1] - cur[0]
                cur = [l, h]
            else:
                cur[1] = max(cur[1], h)
        if cur:
            union += cur[1] - cur[0]
        wait = max(whi - lo2, 0)
        site_name = LOCK_SITES[site] if site < len(LOCK_SITES) else str(site)
        parts.append(f"no recorded holder {cap.ms(wait - union):.3f} ms (cause unknown)")
        out.append(f"    {label} at {site_name} +{cap.ms(lo2 - f.start):.3f} for {cap.ms(wait):.3f} ms: "
                   + "; ".join(parts))
    return out


def timeline(cap, f, parts, min_ms):
    merged = []
    for lo, hi, label, _ in parts:
        if merged and merged[-1][2] == label and merged[-1][1] == lo:
            merged[-1][1] = hi
        else:
            merged.append([lo, hi, label])
    lines, small, small_n = [], 0, 0
    for lo, hi, label in merged:
        if cap.ms(hi - lo) < min_ms:
            small += hi - lo
            small_n += 1
            continue
        if small_n:
            lines.append(f"    {'':>9} {'':>9}  ({small_n} shorter segments, {cap.ms(small):.3f} ms)")
            small, small_n = 0, 0
        lines.append(f"    {cap.ms(lo - f.start):9.3f} {cap.ms(hi - lo):9.3f}  {label}")
    if small_n:
        lines.append(f"    {'':>9} {'':>9}  ({small_n} shorter segments, {cap.ms(small):.3f} ms)")
    return lines


def path_key(f):
    return any(it[2] == "DxgiPresent" for it in f.items)


def report(cap, f, holds, baseline, first, args):
    parts = partition(cap, f)
    wall = f.end - f.start
    t = totals(parts)
    if sum(t.values()) != wall:
        return None, f"frame {f.number}: buckets sum to {sum(t.values())} ticks, wall is {wall}"
    specific = sum(v for k, v in t.items() if not catch_all(k))
    folded = sum(v for k, v in t.items() if k.startswith("folded "))
    envelope = sum(v for k, v in t.items() if k.startswith(ENVELOPE))
    opened = sum(v for k, v in t.items() if k.endswith("(open at stop)") and not k.startswith(ENVELOPE))
    outside, unknown = t.get(OUTSIDE_LABEL, 0), t.get(UNKNOWN_LABEL, 0)
    print(f"\nFrame {f.number} tid {f.tid} end +{(f.end - first) / cap.hz:.6f} s {cap.ms(wall):.4f} ms "
          f"qpc {f.start}..{f.end}")
    counts = defaultdict(int)
    for p in f.points:
        counts[p.kind] += 1
    if counts:
        print("  points on this thread: " + ", ".join(f"{k} {n}" for k, n in sorted(counts.items())))
        shown = sorted(f.points, key=lambda p: p.qpc)
        for p in shown[:args.points]:
            print(f"    +{cap.ms(p.qpc - f.start):9.3f}  {p.kind:<12} queue {p.queue:>2} lists {p.lists:>3} "
                  f"fence {p.fence} target {p.target}")
        if len(shown) > args.points:
            print(f"    ({len(shown) - args.points} more of {len(shown)} not listed; counts above are complete)")
    print("  timeline (ms after the previous Present, duration, label):")
    for line in timeline(cap, f, parts, args.min_segment_ms):
        print(line)
    print("  exclusive buckets (sum = wall time to the tick):")
    for label, v in sorted(t.items(), key=lambda kv: -kv[1]):
        print(f"    {label:<64} {cap.ms(v):9.3f}  {100.0 * v / wall:5.1f}%")
    print(f"  identity: specific {cap.ms(specific):.4f} + folded {cap.ms(folded):.4f} + Sleep loop envelopes "
          f"{cap.ms(envelope):.4f} + open at stop {cap.ms(opened):.4f} + outside places {cap.ms(outside):.4f} "
          f"+ unknown {cap.ms(unknown):.4f} = wall {cap.ms(wall):.4f} ms (exact in ticks of 1/{cap.hz} s)")
    loops = [it[4] for it in f.items if it[2] == ENVELOPE and it[4] is not None]
    for r in loops:
        print(f"    Sleep loop at place {r.target:#x}: {r.lists} calls, {cap.ms(r.qpc - r.fence):.3f} ms envelope, "
              f"{cap.ms(r.graphics):.3f} ms inside Sleep (position inside the envelope unknown)")
    runs = [it[4] for it in f.items if it[3] == "zone" and it[4] is not None]
    if runs:
        places = sum(r.target for r in runs)
        out = sum(r.graphics for r in runs)
        print(f"    folded runs: {len(runs)} runs, {sum(r.lists for r in runs)} segments; whole-run totals "
              f"(including any record nested in them, runs may cross the frame edge): places {cap.ms(places):.3f} ms, "
              f"outside {cap.ms(out):.3f} ms")
    sums = defaultdict(lambda: [0, 0])
    for r in f.sums:
        sums[r.kind][0] += r.lists
        sums[r.kind][1] += r.target
    if sums:
        print("  short calls below the fold threshold recorded in this frame (inclusive, may nest, inside the "
              "buckets above, never placed): " + ", ".join(f"{k} n={n} {cap.ms(v):.3f} ms"
                                                       for k, (n, v) in sorted(sums.items())))
    print("  lock waits on this thread and confirmed holders (holds are stamped after taking and before "
          "letting go: lower bounds):")
    for line in lock_lines(cap, f, holds) or ["    none over 0.05 ms"]:
        print(line)
    share = None
    if baseline:
        med = {}
        base_totals = [totals(partition(cap, g)) for g in baseline]
        for label in set(t) | {k for bt in base_totals for k in bt}:
            med[label] = statistics.median(bt.get(label, 0) for bt in base_totals)
        excess = wall - statistics.median(g.end - g.start for g in baseline)
        subs = statistics.median(sum(1 for p in g.points if p.kind == "Submit") for g in baseline)
        print(f"  against the median of {len(baseline)} earlier ordinary same-path frames (frame excess "
              f"{cap.ms(excess):.3f} ms; Submit rows here {counts.get('Submit', 0)}, there median {subs}):")
        diffs = sorted(((t.get(k, 0) - med[k], k) for k in med), reverse=True)
        for d, k in diffs[:8]:
            if cap.ms(d) >= 0.05:
                print(f"    +{cap.ms(d):8.3f}  {k}  (ordinary median {cap.ms(med[k]):.3f})")
        if excess > 0 and diffs:
            d, k = diffs[0]
            share = (k, d / excess)
            print(f"  largest change carries {100.0 * d / excess:.1f}% of the excess: {k}"
                  f"{' (catch-all: unresolved)' if catch_all(k) else ''}")
    else:
        print("  no earlier ordinary same-path frame: no excess comparison")
    return (specific / wall, share), None


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("csv")
    p.add_argument("--min-ms", type=float, default=50.0, help="long frame: strictly over this (default 50)")
    p.add_argument("--start", type=float, help="first frame end, seconds after the first Present")
    p.add_argument("--end", type=float, help="last frame end, seconds after the first Present")
    p.add_argument("--limit", type=int, default=40, help="print at most this many long frames, longest first")
    p.add_argument("--baseline", type=int, default=20, help="earlier ordinary frames to compare (0: none)")
    p.add_argument("--ordinary-ms", type=float, default=25.0)
    p.add_argument("--min-segment-ms", type=float, default=0.05, help="timeline lines at least this long")
    p.add_argument("--points", type=int, default=60, help="point rows listed per frame (counts are always complete)")
    p.add_argument("--stats", action="store_true", help="only validate and print the capture statistics (pilot)")
    args = p.parse_args(argv)
    cap = Capture(args.csv)
    if cap.errors:
        print("INCOMPLETE OR CORRUPT CAPTURE: coverage cannot be proven; nothing is analysed.")
        for e in cap.errors:
            print(f"  - {e}")
        return 2
    s, e, a, c = cap.stats, cap.end, cap.anchor, cap.clock
    print(f"Capture complete and verified: {cap.rows} rows, {cap.events} ring events = drained tail {e.done}; "
          f"{cap.folded_rows} folded rows hold {cap.folded_events} events; CRC-32 {e.frame:08x}")
    print(f"Writer: {s.target} bytes before Stats, {s.done} drains, longest drain {cap.ms(s.graphics):.3f} ms, "
          f"all drains {cap.ms(s.compute):.1f} ms, longest flush {cap.ms(s.fence):.3f} ms, ring high water {s.lists}; "
          f"fold threshold {a.compute} us")
    drift = (c.target - a.target) - (c.qpc - a.qpc) * 1000.0 / cap.hz
    print(f"Clock: Unix ms vs QPC drift over the capture {drift:+.1f} ms (Unix stamps are whole ms)")
    if cap.open_locks:
        print("Locks still asked or held at the stop: " + ", ".join(
            f"tid {t} {LOCKS[l] if l < len(LOCKS) else l} {s}" for t, l, s, _ in cap.open_locks))
    first_unix = a.target + (cap.presents[0].qpc - a.qpc) * 1000.0 / cap.hz if cap.presents else 0
    print(f"First Present approx Unix ms {first_unix:.3f}; admission closed at +"
          f"{(e.fence - cap.presents[0].qpc) / cap.hz if cap.presents else 0:.3f} s")
    print(f"Open at the stop (confirmed only to admission close): {cap.open_span_count} spans, "
          f"{sum(cap.open_waits.values())} wait groups")
    if cap.open_pairs:
        print(f"{len(cap.open_pairs)} card or landing begin(s) still open at the stop (rows {cap.open_pairs[:5]})")
    if cap.jumps:
        print(f"{len(cap.jumps)} meter interval(s) skip a frame number (an unmetered present): not analysed")
    if args.stats:
        return 0
    if len(cap.presents) < 2:
        print("need at least two Present rows")
        return 2
    frames, first = frames_of(cap, args)
    if not frames:
        print("no frames in the window")
        return 0
    tid = cap.presents[0].tid
    long_all = [f for f in frames if cap.ms(f.end - f.start) > args.min_ms]
    long_frames = sorted(long_all, key=lambda f: f.start - f.end)[:args.limit]
    long_frames.sort(key=lambda f: f.start)
    ordinary = [f for f in frames if cap.ms(f.end - f.start) <= args.ordinary_ms]
    print(f"Presenting thread {tid}: {len(frames)} frames in the window, {len(long_all)} over {args.min_ms} ms"
          + (f", the {len(long_frames)} longest printed" if len(long_frames) < len(long_all) else ""))
    wanted = {id(f): f for f in long_frames}
    cands = {}
    for f in long_frames:
        i = bisect.bisect_right([g.end for g in ordinary], f.start)
        cands[f.number] = ordinary[max(0, i - 4 * args.baseline):i] if args.baseline else []
        for g in cands[f.number]:
            wanted[id(g)] = g
    holds = collect(args.csv, cap, tid, list(wanted.values()))
    failures = []
    worst = 1.0
    for f in long_frames:
        key = path_key(f)
        base = [g for g in cands[f.number] if path_key(g) == key][-args.baseline:] if args.baseline else []
        for g in base:
            gt = totals(partition(cap, g))
            if sum(gt.values()) != g.end - g.start:
                failures.append(f"baseline frame {g.number}: identity failed")
        result, failure = report(cap, f, holds, base, first, args)
        if failure:
            failures.append(failure)
            continue
        worst = min(worst, result[0])
    if failures:
        print("\nCORRUPT COVERAGE: the partition identity failed:")
        for x in failures:
            print(f"  - {x}")
        return 2
    if long_frames:
        print(f"\nLowest specific coverage among these frames: {100.0 * worst:.1f}% "
              "(the reading rule needs >= 95% in matched hitches)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
