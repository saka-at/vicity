"""Verify and partition format 7 phone captures (Python 3.10+).

Every sequence is present exactly once. A completed span stores both its
begin (compute, fence) and end (seq, qpc). Zone seq opens [fence, qpc).
No folds, even for Sleep. Points use (start, end], path counts use the
presenter's previous meter number. Each positive interval is clipped to
the frame, then partitioned once by latest start, shortest duration and
lock/span/wait/zone priority. Open tails are confirmed only to close.

Exit 2 for invalid evidence or window, 3 for pilot gate failure. Exit 0
does not establish causality or agreement between matched runs.
"""

import argparse
import datetime
import bisect
import os
import re
import statistics
import struct
import sys
import zlib
from collections import defaultdict
from fractions import Fraction

HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped,row,n\n").encode()
FORMAT = 7
CAPACITY = 1 << 20
ROW_CAP = 1 << 26
MAX = 2**64 - 1
SEQ_LIMIT = 2 * ROW_CAP  # at most two inputs per ordinary row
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
KINDS = set("""Entry PresentWait BeforePresent BeforeReady BeforeTimeout EventRegister EventArmed
EventReady ValueWait ValueWoke ValueFailed SubmissionWait Settle Settled SubmittedLock LineLock
RelayWait LineAgain RelayReturn RegistryLock WaitersLock Checked UnregisterLock Wake Failed Submit
Flight Issue Defer Observed CardBegin CardEnd CardFailed LandBegin LandEnd LandWrite RelayThread
LanderThread HelperThread ValueThread Anchor RelaySignal Publish Present Loss Zone
DxgiPresent Ecl ListClose ListOpen TitleReset PresenterLock PsoMiss PsoMake TitleSleep HeapPass
LockTaken LockFree End LockAsk WaitOpen Stats Clock Window ThreadEnd""".split())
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
WRITER = {"Anchor", "Window", "Stats", "Clock", "End", "Loss"}
WHY_FENCE = 10
EXACT, OPEN = -1, -3
CLEAN = 31
BACKLOG_GATE = CAPACITY // 2
DRIFT_GATE_MS = 5.0
OUTSIDE_LABEL = "outside places (title or unplaced engine call)"
UNKNOWN_LABEL = "unknown (no record)"
EXIT_LOG = re.compile(
    r"phone tail end: (\d+) rows, (\d+) bytes, crc ([0-9a-f]{8}), (\d+) ring events "
    r"\((\d+) folded into (\d+) rows, (\d+) exact span rows\), (\d+) wait events below the threshold, "
    r"row cap (not reached|REACHED) \((\d+) events skipped\), (\d+) span anomalies, (\d+) drains: "
    r"longest ([\d.]+) ms, all ([\d.]+) ms, writer I/O: longest (\d+\.\d{3}) ms, all (\d+\.\d{3}) ms, "
    r"ring high water (\d+) of (\d+) \((\d+) samples\), producers quiet (true|false), "
    r"head (\d+) tail (\d+), dropped (\d+)\b")


def place_name(i):
    return PLACES[i] if 0 <= i < len(PLACES) else ("outside" if i == OUTSIDE else f"place{i}")


def opens(kind, why):
    return kind in OPENERS or (why != WHY_FENCE and kind in ("SubmissionWait", "Settle"))


def closes(kind, why):
    return kind in CLOSERS or (why != WHY_FENCE and kind in ("SubmittedLock", "Settled"))


def zone_label(r):
    base = OUTSIDE_LABEL if r.why == OUTSIDE else f"engine {place_name(r.why)}"
    return base + (" (open at stop)" if r.queue == OPEN else "")


def catch_all(label):
    return label in (OUTSIDE_LABEL, UNKNOWN_LABEL) or label.endswith(("(open at stop)", "(open at arm)"))


# One step per wait-stage row. Entry can skip settling. PresentWait
# always returns from settle_for_fence, even if settle_now did no work.
RELAY = {
    "start": {"SubmissionWait": "asking", "RelayReturn": "returned"},
    "asking": {"SubmittedLock": "locked"},
    "locked": {"Settle": "settling"},
    "settling": {"LineLock": "line"},
    "line": {"RelayWait": "relay", "Settled": "settled"},
    "relay": {"LineAgain": "relay", "Settled": "settled"},
    "settled": {"RelayReturn": "returned"},
}
ENTRY = {**RELAY, "start": {**RELAY["start"], "RegistryLock": "registry"},
         "returned": {"RegistryLock": "registry"}, "registry": {"WaitersLock": "checking"},
         "checking": {"Checked": "checked"},
         "checked": {"WaitersLock": "checking", "UnregisterLock": "done"},
         "done": {"Wake": "end", "Failed": "end"}}
PRESENT = {**RELAY, "returned": {"Wake": "end"}}
SETTLE = {"settling": RELAY["settling"], "line": RELAY["line"], "relay": RELAY["relay"]}
SETTLE = {state: {k: "end" if v == "settled" else v for k, v in edges.items()}
          for state, edges in SETTLE.items()}
GRAMMARS = {k: {"start": {c: "end" for c in cs}} for k, cs in CLOSES_FOR.items()}
GRAMMARS.update(Entry=ENTRY, PresentWait=PRESENT, Settle=SETTLE)


def accepts(opener, body, complete, suffix=False):
    graph = GRAMMARS[opener]
    states = set(graph) if suffix else {"settling" if opener == "Settle" else "start"}
    for r in body:
        states = {graph[state][r.kind] for state in states if r.kind in graph.get(state, {})}
        if not states:
            return False
    return ("end" in states) if complete else bool(states - {"end"})


def startup_ok(group):
    # A missing opener can leave just one suffix. BeforePresent may
    # itself have called a standalone submit/settle or a nested wait.
    why = group[0].why
    if any(r.why != why for r in group):
        return False
    choices = (("Entry", "PresentWait", "EventRegister", "ValueWait") if why == WHY_FENCE
               else ("Settle", "SubmissionWait") if why != 0 else ())
    return any(accepts(k, group, True, suffix=True) for k in choices)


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
    """Yields (Row, hz, threshold, dropped, offset of this line, End's check value recomputed or None).
    End's check value: CRC-32 of every byte of the file with End's CRC field written as 0."""
    with open(path, "rb") as file:
        head = file.readline()
        if b"\r" in head:
            raise Corrupt("CR in the header's line end (line ends changed)")
        if head != HEADER:
            raise Corrupt("unexpected CSV header (not an r7 phone-tail CSV)")
        crc = zlib.crc32(head)
        offset = len(head)
        ended = False
        for number, raw in enumerate(file, 2):
            if ended:
                raise Corrupt(f"bytes after End (line {number})")
            if not raw.endswith(b"\n"):
                raise Corrupt(f"line {number} is cut (no line end): the capture did not finish")
            if b"\r" in raw:
                raise Corrupt(f"line {number} has a CR (line ends changed)")
            try:
                f = raw.decode("ascii").rstrip("\n").split(",")
            except UnicodeDecodeError:
                raise Corrupt(f"line {number} is not ASCII") from None
            if len(f) != 18:
                raise Corrupt(f"line {number} has {len(f)} fields")
            try:
                r = Row(f)
                hz, threshold, dropped = int(f[2]), int(f[14]), int(f[15])
            except ValueError as error:
                raise Corrupt(f"line {number}: {error}") from None
            check = None
            if r.kind == "End":
                ended = True
                zeroed = (",".join(f[:5] + ["0"] + f[6:]) + "\n").encode("ascii")
                check = zlib.crc32(zeroed, crc)
            yield r, hz, threshold, dropped, offset, check
            crc = zlib.crc32(raw, crc)
            offset += len(raw)


class History:
    """Replay producers in reservation order despite delayed rows.
    16 bytes/event, allocated in chunks only on first use. A positive tag
    pushes the opening sequence + 1, its negative closes that exact record.
    Zero tag denotes a point. tid zero is the unused sentinel.
    """
    event = struct.Struct("<QIi")

    def __init__(self):
        self.chunks = {}
        self.top = -1

    def add(self, seq, tid, at, tag=0):
        if not 0 <= seq < SEQ_LIMIT:
            raise Corrupt(f"seq {seq} beyond any capture")
        key, index = divmod(seq, 4096)
        chunk = self.chunks.get(key)
        if chunk is None:
            chunk = self.chunks[key] = bytearray(4096 * self.event.size)
        offset = index * self.event.size
        if chunk[offset + 8:offset + 12] != b"\x00" * 4:
            raise Corrupt(f"duplicate seq {seq}")
        self.event.pack_into(chunk, offset, at, tid, tag)
        self.top = max(self.top, seq)

    def verify(self, count, window, meters):
        if self.top + 1 != count:
            raise Corrupt("sequence range differs from drained tail")
        stacks, last = defaultdict(list), {}
        meter = iter(meters)
        current = next(meter, None)
        calls = 0
        for key in sorted(self.chunks):
            for index, (at, tid, tag) in enumerate(self.event.iter_unpack(self.chunks[key])):
                if not count:
                    return
                seq = key * 4096 + index
                if (at > window.qpc if seq < window.target else at < window.fence):
                    raise Corrupt(f"seq {seq} inconsistent with arm boundary")
                if tid == window.lists and seq >= window.target:
                    if current and current.seq == seq:
                        if current.lists != calls:
                            raise Corrupt(f"presenter cost counts disagree with sequence history at frame {current.frame}")
                        current = next(meter, None)
                        calls = 0
                    calls += 1
                count -= 1
                if not tid or at < last.get(tid, 0):
                    raise Corrupt(f"missing sequence or time reversal on tid {tid}")
                last[tid] = at
                if tag > 0:
                    stacks[tid].append(tag)
                elif tag < 0 and (not stacks[tid] or stacks[tid].pop() != -tag):
                    raise Corrupt(f"crossing records on tid {tid}")


class Capture:
    """Pass 1: every check that makes the file's coverage provable."""

    def __init__(self, path, log=None):
        self.errors = []
        self.hz = self.threshold = None
        self.anchor = self.end = self.stats = self.clock = None
        self.window = None
        self.presents = []
        self.sleeps = defaultdict(int)
        self.thread_rows = {}
        self.events = 0
        self.rows = 0
        self.bytes = 0
        self.exact_spans = 0
        self.jumps = set()
        self.open_locks = []
        self.open_pairs = []
        self.open_span_count = 0
        self.startup = []
        self.open_waits = {}
        self.calls = defaultdict(lambda: defaultdict(int))   # (tid, frame) -> kind -> calls
        try:
            self._scan(path)
        except (Corrupt, OSError) as error:
            self.errors.append(str(error))
        if self.hz is None and not self.errors:
            self.errors.append("no rows")
        if log is not None and not self.errors:
            self._exit_log(log)

    def err(self, text):
        if len(self.errors) < 200:
            self.errors.append(text)

    def _exit_log(self, path):
        try:
            with open(path, "rb") as file:
                lines = [line.decode("utf-8", "replace") for line in file if b"phone tail end:" in line]
        except OSError as error:
            self.err(f"exit log unreadable: {error}")
            return
        match = EXIT_LOG.search(lines[0]) if len(lines) == 1 and lines[0].count("phone tail end:") == 1 else None
        if not match:
            self.err("exit log must contain exactly one complete phone tail end line")
            return
        s, c = self.stats, self.clock
        fields = match.groups()
        expected = (self.rows + 1, self.bytes, f"{self.end.frame:08x}", self.events,
                    0, 0, self.exact_spans, 0, "not reached", 0, 0, s.done,
                    f"{self.ms(s.graphics):.3f}", f"{self.ms(s.compute):.1f}", None, None,
                    s.lists, CAPACITY, c.compute, "true", self.events, self.events, 0)
        # Stats includes the final drain. Only file I/O can still grow.
        longest, total = fields[14:16]
        if (any(str(v) != a for v, a in zip(expected, fields) if v is not None)
                or float(longest) < float(f"{self.ms(s.fence):.3f}")
                or float(total) < max(float(longest), float(f"{self.ms(c.graphics):.3f}"))):
            self.err("exit log disagrees with the file or writer telemetry")
        else:
            self.log_line = f"exit log agrees including telemetry, final I/O longest {longest} ms, all {total} ms"

    def _shape(self, r):
        k, q = r.kind, r.queue
        where = f"row {r.row} ({k} tid {r.tid})"
        if k not in KINDS:
            raise Corrupt(f"{where}: unknown event")
        if (not 0 <= min(r.seq, r.qpc, r.fence, r.target, r.done, r.graphics, r.compute, r.n)
                or max(r.seq, r.qpc, r.fence, r.target, r.done, r.graphics, r.compute, r.n) > MAX
                or min(r.tid, r.frame, r.lists) < 0 or max(r.tid, r.frame, r.lists) >= 2**32
                or not 0 <= r.why <= 255):
            raise Corrupt(f"{where}: unsigned field out of range")
        if k in WRITER or k in MARKERS:
            if r.seq != MAX or r.n or q != EXACT or (k in MARKERS) != bool(r.tid):
                raise Corrupt(f"{where}: invalid writer row")
            return
        if not r.tid or r.seq >= SEQ_LIMIT or r.n != (2 if k in SPANS and q == EXACT else 1):
            raise Corrupt(f"{where}: invalid thread, seq or n")
        if k in SPANS or k == "Zone":
            if q not in (EXACT, OPEN) or r.fence > r.qpc:
                raise Corrupt(f"{where}: expected exact or open interval")
            if k in SPANS and q == EXACT and r.compute >= r.seq:
                raise Corrupt(f"{where}: begin sequence must precede end")
            if k == "Zone" and r.why != OUTSIDE and r.why >= len(PLACES):
                raise Corrupt(f"{where}: unknown place")
        elif k in ("Submit", "Flight", "Issue", "CardBegin", "CardEnd", "CardFailed"):
            if q not in (0, 1):
                raise Corrupt(f"{where}: invalid queue")
        elif q != EXACT and not (k in ("Entry", "Defer", "Publish") and q in (0, 1)):
            raise Corrupt(f"{where}: unexpected queue")
        if k in ("LockAsk", "LockTaken", "LockFree"):
            allowed = (6,) if r.target == 1 else (range(6) if k == "LockFree" else range(3))
            if r.target not in (0, 1) or r.why not in allowed:
                raise Corrupt(f"{where}: invalid mutex or site")
        elif k != "Zone":
            reasons = ((0,) if k in ("BeforePresent", "BeforeReady", "BeforeTimeout")
                       else (2, 4, 10) if k in ("SubmissionWait", "SubmittedLock")
                       else (2, 4, 5, 6, 7, 8, 10) if k in ("Settle", "LineLock", "RelayWait", "LineAgain", "Settled")
                       else (10,) if k in OPENERS or k in CLOSERS or k in STAGES else (0,))
            if r.why not in reasons:
                raise Corrupt(f"{where}: invalid reason {r.why}")

    def _scan(self, path):
        history = History()
        per_tid = defaultdict(lambda: [0, 0])  # rows, events
        thread_ends = {}
        locks = {}            # (tid, lock) -> (state, row)  state: ask / taken
        holder = {}           # lock -> (tid, Taken row)
        released = {}         # (tid, lock) -> last Free tick
        last_free = {}        # lock -> the latest Free row in file order
        group = None          # an open wait group being read (contiguous in the file)
        zone_end = {}         # tid -> end of its last zone row
        zone_open = {}        # tid -> the open zone row
        stop_rows = []
        outside = defaultdict(list)
        # A partial fence suffix can interleave with its lock and place
        # changes, but cannot follow normal activity on the same thread.
        first_work = {}
        first_present_wait = {}
        lock_seq = -1
        last_meter = {}
        open_spans = defaultdict(int)
        pairs = {}            # (tid, "Card"/"Land", queue) -> begin row
        latest = 0
        expected_row = 0
        anchors = 0
        clocks = 0

        # Only a carried wait can lack its pre-arm stages. Validate
        # that exception against the protected Window footer below.
        partial = []
        first_non_opener = MAX

        def close_group(g, open_at_stop):
            if not accepts(g[0].kind, g[1:], not open_at_stop):
                if not accepts(g[0].kind, g[1:], not open_at_stop, suffix=True):
                    raise Corrupt(f"invalid wait stages at row {g[0].row}")
                partial.append(g[0].seq)
            if any(
                    b.seq <= a.seq or b.why != a.why for a, b in zip(g, g[1:])):
                raise Corrupt(f"invalid {g[0].kind} stage order or reason at row {g[0].row}")
            if open_at_stop:
                self.open_waits[g[0].tid] = self.open_waits.get(g[0].tid, 0) + 1

        for r, hz, threshold, dropped, offset, check in rows(path):
            if r.row != expected_row:
                raise Corrupt(f"row number {r.row} where {expected_row} was due: rows are missing or repeated")
            expected_row += 1
            if self.hz is None:
                self.hz, self.threshold = hz, threshold
            if hz != self.hz or not 0 < hz <= MAX or threshold != self.threshold:
                raise Corrupt("mixed or invalid clock/threshold columns")
            if dropped:
                raise Corrupt(f"dropped={dropped} at row {r.row}: ring overflow")
            if r.row == 0 and r.kind != "Anchor":
                raise Corrupt("row 0 is not the Anchor")
            if r.kind == "Anchor" and r.row != 0:
                self.err(f"a second Anchor at row {r.row}")
            self._shape(r)
            tag = 0
            # A wait group is contiguous: opener, stages, closer (or a WaitOpen marker).
            if group is not None:
                if r.tid == group[0].tid and r.kind == "WaitOpen":
                    stop_rows.append(r)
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
                        tag = -group[0].seq - 1
                        close_group(group, False)
                        group = None
                else:
                    raise Corrupt(f"wait group {group[0].kind} on tid {group[0].tid} from row {group[0].row} "
                                  f"is interrupted by row {r.row} ({r.kind}) without a closer")
            elif r.seq != MAX and opens(r.kind, r.why):
                group = [r]
                tag = r.seq + 1
                if r.kind in ("BeforePresent", "PresentWait"):
                    first_present_wait.setdefault(r.tid, r.seq)
            elif r.kind in STAGES or closes(r.kind, r.why):
                outside[r.tid].append(r)
            elif r.kind == "WaitOpen":
                raise Corrupt(f"WaitOpen at row {r.row} without an open group")
            if r.kind == "End":
                self.end = r
                self.end_check = check
                continue
            self.rows += 1
            self.events += r.n
            if r.kind not in MARKERS and r.kind not in WRITER:
                per_tid[r.tid][0] += 1
                per_tid[r.tid][1] += r.n
            k = r.kind
            if k == "TitleSleep":
                self.sleeps[r.tid] += 1
            if r.seq != MAX:
                if not (opens(k, r.why) or k in ("Zone", "LockAsk", "LockTaken", "LandBegin", "CardBegin")
                        or k in SPANS and r.queue == OPEN):
                    first_non_opener = min(first_non_opener, r.seq)
                lo = r.fence if k in SPANS or k == "Zone" else r.qpc
                if lo < self.anchor.qpc:
                    self.err(f"row {r.row} ({k}) is older than the Anchor")
                latest = max(latest, r.qpc)
                at = r.qpc
                if k in SPANS:
                    if r.queue == EXACT:
                        self.exact_spans += 1
                        history.add(r.compute, r.tid, lo, r.compute + 1)
                        tag = -r.compute - 1
                        if k in ("DxgiPresent", "Ecl"):
                            # Meter and span completions are emitted in order
                            # on the presenter. Other threads can race a meter.
                            if r.tid in last_meter and r.frame != last_meter[r.tid]:
                                raise Corrupt(f"{k} at row {r.row} stamped with the wrong meter")
                            self.calls[(r.tid, r.frame)][k] += 1
                    else:
                        at, tag = lo, r.seq + 1
                elif k == "Zone":
                    at = lo
                elif k == "LockAsk":
                    tag = r.seq + 1
                elif k == "LockTaken":
                    ask = locks.get((r.tid, r.target))
                    if ask:
                        tag = -ask[1].seq - 1
                history.add(r.seq, r.tid, at, tag)
            if (r.seq != MAX and k != "Zone" and not (k.startswith("Lock") and r.why == 1)
                    and not (outside.get(r.tid) and outside[r.tid][-1] is r)):
                first_work[r.tid] = min(first_work.get(r.tid, MAX),
                                        r.compute if k in SPANS and r.queue == EXACT else r.seq)
            if k in ("CardBegin", "LandBegin"):
                key = (r.tid, k[:4], r.queue)
                if key in pairs:
                    self.err(f"{k} on tid {r.tid} while still open")
                pairs[key] = r
            elif k in ("CardEnd", "CardFailed", "LandEnd"):
                begin = pairs.pop((r.tid, k[:4], r.queue), None)
                if begin is None or begin.target != r.target or r.qpc < begin.qpc or r.seq <= begin.seq:
                    self.err(f"{k} on tid {r.tid} at row {r.row} without a matching begin")
            if k == "Anchor":
                anchors += 1
                self.anchor = r
                if r.why != FORMAT:
                    self.err(f"Anchor format {r.why}, this reader reads {FORMAT}")
            elif k == "Window":
                if self.window is not None:
                    self.err("two Window rows")
                self.window = r
            elif k == "Stats":
                if self.stats is not None:
                    self.err("two Stats rows")
                self.stats = r
                if r.target != offset:
                    self.err(f"Stats says {r.target} bytes before Stats, the file has {offset}")
            elif k == "Clock":
                clocks += 1
                if clocks > 1:
                    self.err("two Clock rows")
                self.clock = r
            elif k == "Loss":
                self.err(f"Loss row at qpc {r.qpc} (ring overflow)")
            elif k == "ThreadEnd":
                if r.tid in thread_ends:
                    self.err(f"two ThreadEnd rows for tid {r.tid}")
                thread_ends[r.tid] = r
                stop_rows.append(r)
            elif k == "Present":
                last_meter[r.tid] = r.frame
                self.presents.append(r)
            elif k == "Zone":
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
                    stop_rows.append(r)
            elif k in SPANS:
                if r.queue == OPEN:
                    open_spans[r.tid] += 1
                    stop_rows.append(r)
            elif k in ("LockAsk", "LockTaken", "LockFree"):
                if r.seq <= lock_seq:
                    raise Corrupt("lock rows out of reservation order")
                lock_seq = r.seq
                lock = r.target
                key = (r.tid, lock)
                state = locks.get(key)
                where = f"lock {lock} tid {r.tid} row {r.row}"
                if k == "LockAsk":
                    if state is not None:
                        self.err(f"{where}: Ask while already {state[0]} (no recursion or handoff allowed)")
                    if r.qpc < released.get(key, 0):
                        raise Corrupt(f"{where}: Ask before previous Free")
                    locks[key] = ("ask", r)
                elif k == "LockTaken":
                    if state is None or state[0] != "ask":
                        self.err(f"{where}: Taken without its Ask")
                    elif holder.get(lock, (r.tid,))[0] != r.tid:
                        self.err(f"{where}: Taken while tid {holder[lock][0]} holds it (two holders)")
                    elif r.qpc < state[1].qpc:
                        self.err(f"{where}: Taken at {r.qpc} before its Ask at {state[1].qpc}")
                    else:
                        if state[1].why != r.why:
                            self.err(f"{where}: site changed between Ask and Taken")
                        free = last_free.get(lock)
                        if free is not None and free.qpc > r.qpc:
                            self.err(f"{where}: Taken at {r.qpc} before the previous holder's Free at {free.qpc} "
                                     f"(row {free.row}): holds overlap")
                    holder[lock] = (r.tid, r)
                    locks[key] = ("taken", r)
                else:
                    if state is None or state[0] != "taken":
                        self.err(f"{where}: Free without Taken on this thread (handoff: rejected for this study)")
                    else:
                        if r.qpc < state[1].qpc:
                            self.err(f"{where}: Free at {r.qpc} before its Taken at {state[1].qpc}")
                        # A carried submit guard can be freed at another
                        # submission site. Settle never hands off a guard.
                        if (r.why == 1) != (state[1].why == 1):
                            self.err(f"{where}: incompatible Free site")
                        released[key] = r.qpc
                        del locks[key]
                    if holder.get(lock, (None,))[0] == r.tid:
                        del holder[lock]
                    last_free[lock] = r
        if group is not None:
            raise Corrupt(f"wait group {group[0].kind} on tid {group[0].tid} from row {group[0].row} has no "
                          "closer and no WaitOpen marker")
        if self.hz is None:
            return
        self.bytes = os.path.getsize(path)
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
        if self.end_check != e.frame:
            self.err(f"CRC-32 of the file (End's CRC field as 0) is {self.end_check:08x}, End says {e.frame:08x}: "
                     "bytes changed or missing")
        if (e.seq, e.tid, e.why, e.queue, e.n) != (MAX, 0, 0, EXACT, 0):
            self.err("End row has unexpected seq/tid/why/queue/n columns")
        if e.lists != CLEAN:
            self.err(f"End flags {e.lists} (exactly {CLEAN} required)")
        for bit, what in ((1, "a producer was still inside the recorder at the stop"),
                          (2, "reservations were not all drained"), (4, "ring overflow"),
                          (8, "row cap reached"), (16, "writer anomalies (span ends without begins)")):
            if not e.lists & bit:
                self.err(f"End flag {bit} missing: {what}")
        if e.target != e.done:
            self.err(f"End head {e.target} != tail {e.done}")
        if self.events + e.graphics + e.compute != e.done or self.events != e.done:
            self.err(f"accounting: rows consume {self.events} events + {e.graphics} discarded + {e.compute} "
                     f"skipped; End says {e.done} drained (all of them must be in rows)")
        if e.graphics:
            self.err(f"End says {e.graphics} wait events discarded (threshold must be 0, none discarded)")
        if e.compute:
            self.err(f"{e.compute} events skipped after the row cap")
        if not self.errors:
            w = self.window
            if (w is None or w.row + 1 != self.stats.row or w.why or w.frame or not w.lists
                    or not self.anchor.qpc <= w.fence <= w.qpc <= e.fence
                    or w.target > min(first_non_opener, e.done, 512 * 64)
                    or w.done > w.graphics or w.compute > self.stats.done):
                raise Corrupt("missing or invalid recording Window")
            if any(seq >= w.target for seq in partial):
                raise Corrupt("incomplete wait stages after arm")
            if self.rows >= ROW_CAP:
                raise Corrupt("row budget reached")
            history.verify(e.done, w, self.presents)
            self.thread_rows = {t: counts[0] for t, counts in per_tid.items()}
        anchor_qpc = self.anchor.qpc if self.anchor is not None else 0
        if not anchor_qpc <= e.fence:
            self.err(f"admission closed ({e.fence}) before the Anchor ({anchor_qpc})")
        if e.fence > e.qpc:
            self.err(f"admission closed after the stop ({e.fence} > {e.qpc})")
        if self.stats is not None:
            if self.stats.graphics > self.stats.compute or self.stats.lists > CAPACITY:
                self.err("impossible drain statistics")
            if self.clock and (self.clock.graphics < self.stats.fence or self.clock.compute < 2 * self.stats.done):
                self.err("impossible I/O or backlog sample statistics")
            if self.stats.qpc != e.qpc:
                self.err(f"Stats time {self.stats.qpc} is not the stop {e.qpc}")
            if self.stats.frame:
                self.err(f"{self.stats.frame} writer anomalies")
            if self.stats.why:
                self.err("row cap reached")
        if self.clock is not None:
            if self.clock.qpc < e.qpc:
                self.err(f"Clock time {self.clock.qpc} is before the stop {e.qpc}")
            if self.anchor is not None and self.clock.target < self.anchor.target:
                self.err("Clock Unix time is before the Anchor's")
        for r in stop_rows:
            if r.qpc != e.qpc:
                self.err(f"row {r.row} ({r.kind} tid {r.tid}) open at the stop ends at {r.qpc}, not at the stop "
                         f"{e.qpc}")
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
        if zone_open.keys() != zone_end.keys():
            self.err("missing final open zone")
        if latest > e.qpc:
            self.err(f"a row is newer ({latest}) than the stop ({e.qpc})")
        # Quarantine only a possible suffix before the first global meter.
        # Zone and lock rows can occur between its stages. BeforePresent can
        # enclose a complete standalone group, including one at startup.
        for tid, suffix in outside.items():
            boundary = self.presents[0].seq if self.presents else 0
            before = suffix[-1].kind in ("BeforeReady", "BeforeTimeout")
            inner = suffix[:-1] if before else suffix
            if (before and (suffix[-1].seq >= first_present_wait.get(tid, MAX)
                            or inner and inner[0].why in (0, WHY_FENCE))
                    or any(r.seq >= boundary or r.qpc > self.presents[0].qpc for r in suffix)
                    or any(a.seq >= b.seq for a, b in zip(suffix, suffix[1:]))
                    or inner and (not startup_ok(inner) or inner[-1].seq >= first_work.get(tid, MAX))):
                raise Corrupt(f"invalid startup wait prefix on tid {tid}")
            self.startup.extend(suffix)
        self.open_pairs = sorted(r.row for r in pairs.values())
        self.open_span_count = sum(open_spans.values())
        self.open_locks = [(tid, lock, state, r) for (tid, lock), (state, r) in locks.items()]
        # Meters: one thread, strictly increasing time and number, inside the capture.
        if len(self.presents) < 2:
            self.err(f"{len(self.presents)} Present rows: fewer than two meters, no frame can be measured")
        tids = {p.tid for p in self.presents}
        if len(tids) > 1:
            self.err(f"Present rows on {len(tids)} threads {sorted(tids)}: presenter handoff (rejected for this study)")
        for a, b in zip(self.presents, self.presents[1:]):
            if b.qpc <= a.qpc:
                self.err(f"Present rows {a.row} and {b.row}: time not increasing ({a.qpc}, {b.qpc})")
            if b.target > b.qpc - a.qpc:
                self.err(f"recording cost exceeds frame {b.frame}")
            if b.frame <= a.frame:
                self.err(f"Present rows {a.row} and {b.row}: frame number not increasing")
            elif b.frame != a.frame + 1:
                self.jumps.add(b.row)
        for p in self.presents:
            if self.window and self.window.lists and p.tid != self.window.lists:
                self.err("Present cost measured on a different thread")
            if not anchor_qpc <= p.qpc <= e.qpc:
                self.err(f"Present row {p.row} outside the capture")
                break

    def ms(self, ticks):
        return ticks * 1000.0 / self.hz

    def drift_ms(self):
        a, c = self.anchor, self.clock
        return (c.target - a.target) - (c.qpc - a.qpc) * 1000.0 / self.hz


class Frame:
    def __init__(self, tid, number, start, end):
        self.tid, self.number, self.start, self.end = tid, number, start, end
        self.items, self.points = [], []
        self.boundary = False


def frames_of(cap, args):
    """The eligible meters must bracket both edges. Keep left-edge hitch
    ends visible, but never use partial frames in either arm of a comparison.
    """
    eligible = [p for p in cap.presents if cap.window.qpc <= p.qpc <= cap.end.fence]
    if len(eligible) < 2:
        raise Corrupt("fewer than two meters before admission closed")
    first, last = eligible[0].qpc, eligible[-1].qpc
    lo = first if args.start is None else first + Fraction(str(args.start)) * cap.hz
    hi = last if args.end is None else first + Fraction(str(args.end)) * cap.hz
    if not first <= lo < hi <= last:
        raise Corrupt("requested window is not bracketed by eligible meters or has no duration")
    if eligible[0] != cap.presents[0]:
        raise Corrupt("meter before guaranteed arm time")
    if len(eligible) != len(cap.presents):
        print(f"Excluded {len(cap.presents) - len(eligible)} meter(s) after admission closed")
        if args.end is None:
            raise Corrupt("last meter after admission closed, specify a fully covered window")
    out, gaps = [], []
    for a, b in zip(eligible, eligible[1:]):
        if b.qpc < lo or a.qpc >= hi:
            continue
        if b.row in cap.jumps:
            gaps.append((a.frame, b.frame, (b.qpc - first) / cap.hz))
            continue
        if b.qpc > hi:
            print(f"Excluded frame {b.frame} ending after window")
            continue
        f = Frame(b.tid, b.frame, a.qpc, b.qpc)
        f.before = a.frame
        f.boundary = a.qpc < lo
        if f.boundary:
            print(f"Frame {b.frame} starts before window, excluded from comparison")
        out.append(f)
    return out, gaps, first


PRIO = {"lock": 4, "span": 3, "wait": 2, "zone": 1}


def collect(path, cap, tid, wanted):
    """Pass 2: intervals and points on tid, and other holders overlapping selected frames."""
    wanted = sorted(wanted, key=lambda f: f.start)
    starts = [f.start for f in wanted]
    stop, closed = cap.end.qpc, cap.end.fence
    holds = defaultdict(list)
    asks = {}
    taken = {}
    group = None

    def hit(lo, hi):
        # Meter frames are disjoint, even if a single call spans many.
        i = max(0, bisect.bisect_right(starts, lo) - 1)
        while i < len(wanted) and wanted[i].start < hi:
            if wanted[i].end > lo:
                yield wanted[i]
            i += 1

    def add(lo, hi, label, kind, extra=None):
        for f in hit(lo, hi):
            f.items.append((lo, hi, label, kind, extra))

    def point(r):
        # A point belongs to the frame (start, end]: the closing meter is in it, the opening one is not.
        i = bisect.bisect_left(starts, r.qpc) - 1
        if i >= 0 and r.qpc <= wanted[i].end:
            wanted[i].points.append(r)

    for r, *_ in rows(path):
        k = r.kind
        if r.tid == tid and (k in POINTS or k == "Present"):
            point(r)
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
                if t is not None and r.tid != tid and next(hit(t.qpc, r.qpc), None):
                    holds[r.target].append((t.qpc, r.qpc, r.tid, t.why, False))
            continue
        if group is not None:
            if k == "WaitOpen":
                stages, group = group, None
                for a, b in zip(stages, stages[1:] + [None]):
                    hi = b.qpc if b is not None else stop
                    stage = a.kind if a is not stages[0] else "enter"
                    if stage == "LineAgain":
                        stage = "RelayWait"
                    if r.tid == tid and stages[0].seq >= cap.window.target:
                        add(a.qpc, hi, f"wait {stages[0].kind}/{stage}" + ("" if b else " (open at stop)"), "wait")
                continue
            group.append(r)
            if closes(k, group[0].why):
                g, group = group, None
                if r.tid == tid and g[0].seq >= cap.window.target:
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
        if k == "Zone":
            add(r.fence, r.qpc, zone_label(r), "zone")
        elif k in SPANS:
            opened = r.seq if r.queue == OPEN else r.compute
            label = k + (" (open at stop)" if r.queue == OPEN else "")
            if opened < cap.window.target:
                label = k + " (open at arm)"
            add(r.fence, r.qpc, label, "span")
    for (t, lock), r in taken.items():
        if t != tid and r.qpc < closed:
            holds[lock].append((r.qpc, closed, t, r.why, True))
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
    def rank(it):
        return it[0], -it[1], PRIO[it[3]]

    for lo, hi in zip(cuts, cuts[1:]):
        active = [it for it in active if min(it[1], b) > lo]
        while i < len(items) and max(items[i][0], a) <= lo:
            active.append(items[i])
            i += 1
        if not active:
            out.append((lo, hi, UNKNOWN_LABEL, None))
            continue
        best = max(active, key=rank)
        out.append((lo, hi, best[2], best))
    return out


def totals(parts):
    t = defaultdict(int)
    for lo, hi, label, _ in parts:
        t[label] += hi - lo
    return t


def lock_lines(cap, f, holds):
    """Each instant of a wait goes to the one holder whose recorded hold covers it, else to unknown.
    Returns (lines, failure)."""
    out = []
    for lo, hi, label, kind, extra in f.items:
        if kind != "lock":
            continue
        lo2, hi2 = max(lo, f.start), min(hi, f.end)
        if (hi2 - lo2) * 20000 < cap.hz:
            continue
        _, lock, _, whi, site = extra
        whi = min(whi, hi2)
        # Verified non-overlap and monotone Free times in reservation order.
        # Only holds on this lock ending after the start can contribute.
        index = holds.get(lock, ())
        i = bisect.bisect_right(index, lo2, key=lambda h: h[1])
        credit = defaultdict(int)
        wait = unknown = max(whi - lo2, 0)
        while i < len(index) and index[i][0] < whi:
            hlo, hhi, htid, hsite, hopen = index[i]
            overlap = min(hhi, whi) - max(hlo, lo2)
            if overlap > 0:
                credit[htid, hsite, hopen] += overlap
                unknown -= overlap
            i += 1
        if unknown < 0 or sum(credit.values()) + unknown != wait:
            return out, f"frame {f.number}: lock wait credits {sum(credit.values())} + {unknown} != {wait} ticks"
        parts = []
        for (htid, hsite, hopen), ticks in sorted(credit.items()):
            name = LOCK_SITES[hsite] if hsite < len(LOCK_SITES) else str(hsite)
            parts.append(f"tid {htid} held it (taken at {name}{', open at stop' if hopen else ''}) "
                         f"{cap.ms(ticks):.3f} ms")
        site_name = LOCK_SITES[site] if site < len(LOCK_SITES) else str(site)
        parts.append(f"no recorded holder {cap.ms(unknown):.3f} ms (cause unknown)")
        out.append(f"    {label} at {site_name} +{cap.ms(lo2 - f.start):.3f} for {cap.ms(wait):.3f} ms: "
                   + "; ".join(parts))
    return out, None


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


def path_key(cap, f):
    """DXGI Present calls whose rows carry this frame's number (completed, never folded)."""
    return cap.calls.get((f.tid, f.before), {}).get("DxgiPresent", 0)


def longest_catch_all(parts):
    longest = run = 0
    for lo, hi, label, _ in parts:
        run = run + hi - lo if catch_all(label) else 0
        longest = max(longest, run)
    return longest


def tick_median(values):
    ordered = sorted(values)
    i = len(ordered) // 2
    return Fraction(ordered[i] + ordered[(len(ordered) - 1) // 2], 2)


def report(cap, f, holds, baseline, first, args):
    parts = partition(cap, f)
    wall = f.end - f.start
    t = totals(parts)
    if sum(t.values()) != wall:
        return None, f"frame {f.number}: buckets sum to {sum(t.values())} ticks, wall is {wall}"
    locks, failure = lock_lines(cap, f, holds)
    if failure:
        return None, failure
    specific = sum(v for k, v in t.items() if not catch_all(k))
    longest = longest_catch_all(parts)
    opened = sum(v for k, v in t.items() if k.endswith("(open at stop)"))
    outside, unknown = t.get(OUTSIDE_LABEL, 0), t.get(UNKNOWN_LABEL, 0)
    print(f"\nFrame {f.number} tid {f.tid} end +{(f.end - first) / cap.hz:.6f} s {cap.ms(wall):.4f} ms "
          f"qpc {f.start}..{f.end}")
    calls = cap.calls.get((f.tid, f.before), {})
    print(f"  path: {path_key(cap, f)} DxgiPresent call(s); Ecl calls {calls.get('Ecl', 0)} "
          "(counted from the rows of this frame number, completed spans)")
    counts = defaultdict(int)
    for p in f.points:
        counts[p.kind] += 1
    if counts:
        print("  points on this thread: " + ", ".join(f"{k} {n}" for k, n in sorted(counts.items())))
        shown = sorted(f.points, key=lambda p: p.qpc)
        limit = len(shown) if args.points is None else args.points
        for p in shown[:limit]:
            print(f"    +{cap.ms(p.qpc - f.start):9.3f}  {p.kind:<12} queue {p.queue:>2} lists {p.lists:>3} "
                  f"fence {p.fence} target {p.target}")
        if len(shown) > limit:
            print(f"    ({len(shown) - limit} more of {len(shown)} not listed; counts above are complete)")
    print("  timeline (ms after the previous Present, duration, label):")
    for line in timeline(cap, f, parts, args.min_segment_ms):
        print(line)
    print("  exclusive buckets (sum = wall time to the tick):")
    for label, v in sorted(t.items(), key=lambda kv: -kv[1]):
        print(f"    {label:<64} {cap.ms(v):9.3f}  {100.0 * v / wall:5.1f}%")
    print(f"  identity: specific {cap.ms(specific):.4f} + open at stop {cap.ms(opened):.4f} + "
          f"outside places {cap.ms(outside):.4f} + unknown {cap.ms(unknown):.4f} = wall {cap.ms(wall):.4f} ms")
    print(f"  longest contiguous catch-all {longest} ticks ({cap.ms(longest):.4f} ms)")
    print("  lock waits on this thread and confirmed holders (holds are stamped after taking and before "
          "letting go: lower bounds; each instant credited to at most one holder):")
    for line in locks or ["    none over 0.05 ms"]:
        print(line)
    share = None
    verdict = "unresolved"
    if f.boundary:
        baseline = []
        print("  boundary hitch end, comparison excluded")
    if baseline:
        med = {}
        base_totals = [totals(partition(cap, g)) for g in baseline]
        for label in set(t) | {k for bt in base_totals for k in bt}:
            med[label] = tick_median(bt.get(label, 0) for bt in base_totals)
        excess = wall - tick_median(g.end - g.start for g in baseline)
        subs = statistics.median(sum(1 for p in g.points if p.kind == "Submit") for g in baseline)
        ecls = statistics.median(cap.calls.get((g.tid, g.before), {}).get("Ecl", 0) for g in baseline)
        print(f"  against the median of {len(baseline)} earlier ordinary same-path frames (frames "
              f"{', '.join(str(g.number) for g in baseline[:20])}; frame excess {cap.ms(excess):.3f} ms; "
              f"Submit rows here {counts.get('Submit', 0)}, there median {subs}; Ecl calls here "
              f"{calls.get('Ecl', 0)}, there median {ecls}):")
        diffs = sorted(((t.get(k, 0) - med[k], k) for k in med), reverse=True)
        for d, k in diffs[:8]:
            if cap.ms(d) >= 0.05:
                print(f"    +{cap.ms(d):8.3f}  {k}  (ordinary median {cap.ms(med[k]):.3f})")
        if excess > 0 and diffs:
            d, k = diffs[0]
            share = (k, d / excess)
            if (len(baseline) >= 5 and not catch_all(k) and 2 * d > excess
                    and 100 * specific >= 95 * wall and 1000 * longest < 2 * cap.hz):
                verdict = f"candidate {k} (requires matched repeat)"
            print(f"  largest change carries {100.0 * d / excess:.1f}% of the excess: {k}"
                  f"{' (catch-all: unresolved)' if catch_all(k) else ''}")
    else:
        print("  no earlier ordinary same-path frame: no excess comparison")
    print(f"  verdict: {verdict} ({len(baseline)} controls, minimum 5)")
    return (specific / wall, share), None


def gates(cap):
    """Pilot gates fixed before any capture: (lines, failed)."""
    lines, failed = [], False
    hw = cap.stats.lists
    ok = hw < BACKLOG_GATE
    failed |= not ok
    lines.append(f"  sampled ring backlog high water {hw} < {BACKLOG_GATE}: {'pass' if ok else 'FAIL'}")
    drift = cap.drift_ms()
    ok = abs((cap.clock.target - cap.anchor.target) * cap.hz - (cap.clock.qpc - cap.anchor.qpc) * 1000) <= 5 * cap.hz
    failed |= not ok
    lines.append(f"  Unix vs QPC clock drift {drift:+.1f} ms within +-{DRIFT_GATE_MS:.0f} ms: {'pass' if ok else 'FAIL'}")
    if cap.window.compute:
        lines.append("  drain CPU measurement failed")
        failed = True
    return lines, failed


def gate_window(path, cap, segment):
    """Use UTC gate lines, never process uptime or rounded CLI output."""
    names = ("play clock starts", "segment phone1 starts", "segment phone1 ends",
             "segment phone2 starts", "segment phone2 ends")
    stamps = []
    with open(path, encoding="utf-8-sig") as file:
        for line in file:
            stamp, sep, msg = line.strip().partition("  INFO gate.ps1: ")
            if not sep or not msg.startswith(("play clock starts", "segment phone1 ", "segment phone2 ")):
                continue
            if msg.startswith("play clock starts at "):
                msg = names[0]
            if len(stamps) >= len(names) or msg != names[len(stamps)]:
                raise Corrupt("duplicate or misordered gate boundaries")
            dt = datetime.datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%S.%fZ")
            delta = dt - datetime.datetime(1970, 1, 1)
            unix = Fraction(delta // datetime.timedelta(microseconds=1), 1000000)
            stamps.append(unix - Fraction(cap.anchor.target, 1000)
                          - Fraction(cap.presents[0].qpc - cap.anchor.qpc, cap.hz))
    if len(stamps) != 5:
        raise Corrupt("missing play or phone gate boundaries")
    play, a, b, c, d = stamps
    # Gate polls at 100 ms and logs after reading its stopwatch. A slight
    # undershoot is possible. Use the actual edges without rounding them.
    if not (9.75 <= a - play <= 11 and 29.75 <= b - a <= 31 and 0 <= c - b <= 1 and 29.75 <= d - c <= 31):
        raise Corrupt("unexpected gate timing for phone scenario")
    covered = [p for p in cap.presents if cap.window.qpc <= p.qpc <= cap.end.fence]
    origin = cap.presents[0].qpc
    if (not covered or origin + play * cap.hz < covered[0].qpc
            or origin + d * cap.hz > covered[-1].qpc):
        raise Corrupt("meters do not cover pre-phone and both phone segments")
    for x, y in zip(covered, covered[1:]):
        if y.row in cap.jumps and x.qpc < origin + d * cap.hz and y.qpc >= origin + play * cap.hz:
            raise Corrupt("meter gap in requested route")
    for lo, hi in ((play, a), (a, b), (c, d)):
        if sum(origin + lo * cap.hz <= p.qpc <= origin + hi * cap.hz for p in covered) < 2:
            raise Corrupt("no whole frame in a required segment")
    return {"pre": (play, a), "phone1": (a, b), "phone2": (c, d),
            "phone": (a, d), None: (play, d)}[segment]


def failed_stats(path):
    # A loss switches the writer to raw rows. Do not feed these to
    # analysis or trust anything here, even if a footer is readable.
    print("UNVERIFIED diagnostic telemetry (no conclusions)")
    try:
        with open(path, "rb") as file:
            header = file.readline(512)
            anchor = file.readline(512).split(b",")
            # r5 left both Clock fields at their default zero. The exit
            # log alone had those measurements.
            clock_counters = (header == HEADER and len(anchor) == 18 and anchor[3] == b"Anchor"
                              and anchor[6] in (b"6", b"7"))
            size = file.seek(0, 2)
            print(f"bytes={size}")
            file.seek(max(0, size - (4 << 20)))
            found = set()
            for raw in file:
                try:
                    f = raw.decode("ascii").strip().split(",")
                    if len(f) != 18 or f[3] not in ("Window", "Stats", "Clock", "End"):
                        continue
                    r, hz = Row(f), int(f[2])
                    if not 0 < hz <= MAX:
                        continue
                    ms = 1000 / hz
                    if r.kind == "Window":
                        print(f"arm={r.qpc} carried={r.target} drain_cpu_ms={r.graphics / 10000:.3f} failures={r.compute}")
                    if r.kind == "Stats":
                        print(f"cap={r.why} anomalies={r.frame} drains={r.done} longest_ms={ms*r.graphics:.3f} "
                              f"total_ms={ms*r.compute:.3f} io_max_ms={ms*r.fence:.3f} high_water={r.lists}")
                    if r.kind == "Clock":
                        if clock_counters:
                            print(f"io_total_ms={ms*r.graphics:.3f} samples={r.compute}")
                        else:
                            print("I/O total and sample count unavailable for this format")
                    if r.kind == "End":
                        print(f"rows={r.row+1} flags={r.lists} head={r.target} tail={r.done} dropped={int(f[15])} "
                              f"skipped={r.compute} discarded={r.graphics} closed={r.fence} stop={r.qpc}")
                    found.add(r.kind)
                except (ValueError, OverflowError):
                    continue
            for k in sorted({"Window", "Stats", "Clock", "End"} - found):
                print(k + " unavailable in file tail")
    except OSError as error:
        print(error)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("csv")
    p.add_argument("--min-ms", type=Fraction, default=50, help="long frame: strictly over this (default 50)")
    p.add_argument("--start", type=Fraction, help="window start, seconds after the first Present")
    p.add_argument("--end", type=Fraction, help="window end, seconds after the first Present")
    p.add_argument("--limit", type=int, default=None, help="print at most this many long frames, longest first "
                   "(default: all)")
    p.add_argument("--baseline", type=int, default=20, help="nearest earlier ordinary same-path frames to compare "
                   "(0: none)")
    p.add_argument("--ordinary-ms", type=Fraction, default=25)
    p.add_argument("--min-segment-ms", type=float, default=0.05, help="timeline lines at least this long")
    p.add_argument("--points", type=int, default=None, help="point rows listed per frame (default: all; counts "
                   "are always complete)")
    p.add_argument("--log", help="the engine log: its 'phone tail end' line must agree with the file")
    p.add_argument("--stats", action="store_true", help="only validate and print the capture statistics (pilot)")
    p.add_argument("--gate-lines", help="require coverage of play through phone2 end from this gate-lines.txt")
    p.add_argument("--segment", choices=("pre", "phone1", "phone2", "phone"), help="subset of --gate-lines")
    p.add_argument("--costs", action="store_true", help="print presenter recorder wall time for each whole frame")
    args = p.parse_args(argv)
    if args.segment and not args.gate_lines or args.gate_lines and (args.start is not None or args.end is not None):
        p.error("use --gate-lines [--segment NAME] or explicit offsets")
    cap = Capture(args.csv, args.log)
    if cap.errors:
        print("INCOMPLETE OR CORRUPT CAPTURE: coverage cannot be proven; nothing is analysed.")
        if args.stats:
            failed_stats(args.csv)
        for e in cap.errors:
            print(f"  - {e}")
        return 2
    s, e, a = cap.stats, cap.end, cap.anchor
    print(f"Capture complete and verified: {cap.rows} rows + End, {cap.events} ring events = head = tail {e.done}; "
          f"0 folded rows, {cap.exact_spans} exact span rows; "
          f"CRC-32 {e.frame:08x}")
    if args.log:
        print(cap.log_line)
    print(f"Writer before Stats: {s.target} bytes, {s.done} drains, longest drain {cap.ms(s.graphics):.3f} ms, "
          f"all drains {cap.ms(s.compute):.1f} ms, longest single file write or flush {cap.ms(s.fence):.3f} ms, "
          f"sampled ring high water {s.lists}; requested fold {a.compute} us (ignored), {cap.clock.compute} samples, final drain included")
    w = cap.window
    print(f"Format {FORMAT}, QPC Hz={cap.hz}, covered [{w.qpc},{e.fence}], trigger={w.fence}, "
          f"{w.target} open records at arm, End flags={e.lists}, bytes={cap.bytes}")
    print(f"Drain CPU total {w.graphics/10000:.3f} ms, max {w.done/10000:.3f} ms, "
          f"{w.compute} missing, I/O before Stats {cap.ms(cap.clock.graphics):.3f} ms")
    print(f"TitleSleep counts {dict(cap.sleeps)}, presenter rows {cap.thread_rows[cap.presents[0].tid]}")
    if cap.open_locks:
        print("Locks still asked or held at the stop: " + ", ".join(
            f"tid {t} {LOCKS[l] if l < len(LOCKS) else l} {st}" for t, l, st, _ in cap.open_locks))
    first_unix = a.target + (cap.presents[0].qpc - a.qpc) * 1000.0 / cap.hz
    print(f"First Present approx Unix ms {first_unix:.3f}; admission closed at +"
          f"{(e.fence - cap.presents[0].qpc) / cap.hz:.3f} s; {len(cap.presents)} meters")
    print(f"Open at the stop (confirmed only to admission close): {cap.open_span_count} spans, "
          f"{sum(cap.open_waits.values())} wait groups, {len(cap.open_pairs)} card or landing begins "
          f"{cap.open_pairs[:5]}")
    print(f"startup partial wait groups: {len({r.tid for r in cap.startup})} on threads "
          f"{sorted({r.tid for r in cap.startup})[:8]} ({len(cap.startup)} quarantined stages before first meter)")
    if cap.jumps:
        print(f"{len(cap.jumps)} meter interval(s) skip a frame number (an unmetered present)")
    print("pilot gates:")
    lines, failed = gates(cap)
    for line in lines:
        print(line)
    if failed:
        print("PILOT GATE FAILED: nothing analysed")
        return 3
    try:
        if args.gate_lines:
            args.start, args.end = gate_window(args.gate_lines, cap, args.segment)
            print(f"Gate window +{float(args.start):.6f}..+{float(args.end):.6f} s")
        frames, gaps, first = frames_of(cap, args)
    except (Corrupt, OSError, ValueError) as error:
        print(f"Invalid window: {error}")
        return 2
    if gaps:
        print(f"PILOT GATE FAILED: {len(gaps)} meter gap(s) in the window (frame numbers "
              + ", ".join(f"{x}->{y} at +{t:.3f} s" for x, y, t in gaps[:5]) + "): nothing analysed")
        return 3
    complete = any(not f.boundary for f in frames)
    if not complete:
        print("no complete frames in the window")
    if complete:
        meters = {p.frame: p for p in cap.presents}
        cost = [meters[f.number] for f in frames if not f.boundary]
        times = sorted(p.target for p in cost)
        print(f"Presenter record wall ms p50={cap.ms(times[(len(times)-1)//2]):.4f} "
              f"p99={cap.ms(times[(99*len(times)-1)//100]):.4f} max={cap.ms(times[-1]):.4f}")
        if args.costs:
            for m in cost:
                print(f"cost frame={m.frame} calls={m.lists} ticks={m.target} ms={cap.ms(m.target):.4f}")
    if args.stats:
        return 0 if complete else 2
    tid = cap.presents[0].tid
    long_all = [f for f in frames if (f.end - f.start) * 1000 > args.min_ms * cap.hz]
    limit = len(long_all) if args.limit is None else args.limit
    long_frames = sorted(long_all, key=lambda f: f.start - f.end)[:limit]
    long_frames.sort(key=lambda f: f.start)
    ordinary = [f for f in frames if not f.boundary and (f.end - f.start) * 1000 <= args.ordinary_ms * cap.hz]
    print(f"Presenting thread {tid}: {len(frames)} frames in the window, {len(long_all)} over {args.min_ms} ms"
          + (f", the {len(long_frames)} longest printed" if len(long_frames) < len(long_all) else ""))
    wanted = {id(f): f for f in long_frames}
    base = {}
    ends = [g.end for g in ordinary]
    for f in long_frames:
        key = path_key(cap, f)
        i = bisect.bisect_right(ends, f.start)
        chosen = []
        if args.baseline > 0 and not f.boundary:
            for j in range(i - 1, -1, -1):
                g = ordinary[j]
                if path_key(cap, g) == key:
                    chosen.append(g)
                    if len(chosen) == args.baseline:
                        break
        base[f.number] = chosen[::-1]
        for g in chosen:
            wanted[id(g)] = g
    holds = collect(args.csv, cap, tid, list(wanted.values())) if wanted else {}
    failures = []
    worst = 1.0
    for f in long_frames:
        for g in base[f.number]:
            gt = totals(partition(cap, g))
            if sum(gt.values()) != g.end - g.start:
                failures.append(f"baseline frame {g.number}: identity failed")
        result, failure = report(cap, f, holds, base[f.number], first, args)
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
    return 0 if complete else 2


if __name__ == "__main__":
    sys.exit(main())
