"""Partition long phone frames of a ViCity r5 phone-tail CSV. Pure Python 3.10+.

Pass 1 proves the file complete before anything is selected or printed. It
recomputes every total from the rows and trusts no summary: contiguous row
numbers; a CRC-32 of the whole file with End's CRC field written as 0 (End's
own fields are inside it); LF line ends only; nothing after End; End flags
exactly 31, head = tail = the sum of n over the rows, nothing discarded or
skipped; Anchor <= admission close <= stop = Stats = every ThreadEnd, open
row and WaitOpen <= Clock; the bytes before Stats; per-thread rows, events,
open spans, open waits and open zone against ThreadEnd; every row's kind,
queue, n and fold arithmetic (a folded row really is under the fold
threshold, a run's places plus outside equal its length); wait groups in
their typed stage order with time never going back; card and landing pairs
with the same target; lock Ask <= Taken <= Free per thread and holds of one
lock never overlapping in time; spans, wait groups and lock waits nested
per thread whatever their order in the file; one presenting thread with
strictly increasing meters. With --log the engine's exit log line must
agree (rows, bytes, CRC, events, quiet, head, tail). Any failure prints
INCOMPLETE OR CORRUPT CAPTURE with reasons and exits 2.

Pilot gates (exit 3, nothing analysed): sampled ring backlog >= 131072,
Unix/QPC clock drift over 5 ms, a meter gap (frame-number jump) in the
window.

Pass 2, per long frame of the presenting thread (Present to Present): every
tick gets one label, the innermost record active then (latest start; ties:
shortest, then lock wait > span > wait stage > zone). Folded short places
are their own bucket per enclosing record; a title Sleep loop is an
envelope; short calls folded per frame are listed, never placed. The
buckets must equal the frame's wall time to the tick, and a lock wait's
holder credits plus "no recorded holder" must equal the wait to the tick;
otherwise exit 2. Each instant of a lock wait is credited to at most one
holder, only where that holder's recorded hold covers it.

Same-path controls: the path of a frame is the number of DXGI Present calls
whose rows carry that frame's number, counted from the rows themselves,
never from durations or time overlap (the writer never folds DxgiPresent).
"""

import argparse
import bisect
import os
import re
import statistics
import sys
import zlib
from collections import defaultdict

HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped,row,n\n").encode()
FORMAT = 5
MAX = 2**64 - 1
SEQ_LIMIT = 2**48
PLACES = ["Lock", "Plan", "Blocked", "Sweep", "Begin", "AskOnce", "Steps", "Preludes",
          "Flush", "Snapshots", "PiecesSend", "TextureSend", "SmallSend", "CardBefore",
          "Execute", "After", "Sync", "Queue", "Join", "Most", "Land", "Release",
          "Present", "Signal", "Wait", "FrameWait"]
OUTSIDE = 255
NO_ZONE = 254
EXEMPT_PLACES = {0, 17, 22}
LOCKS = ["submission", "presenter"]
LOCK_SITES = ["submit", "settle", "cut", "own", "keep", "hand", "present"]
SPANS = {"DxgiPresent", "Ecl", "ListClose", "ListOpen", "TitleReset", "PresenterLock",
         "PsoMiss", "PsoMake", "TitleSleep", "HeapPass"}
# Spans the writer never folds: they define a frame's path.
EXACT_SPANS = {"DxgiPresent"}
KINDS = set("""Entry PresentWait BeforePresent BeforeReady BeforeTimeout EventRegister EventArmed
EventReady ValueWait ValueWoke ValueFailed SubmissionWait Settle Settled SubmittedLock LineLock
RelayWait LineAgain RelayReturn RegistryLock WaitersLock Checked UnregisterLock Wake Failed Submit
Flight Issue Defer Observed CardBegin CardEnd CardFailed LandBegin LandEnd LandWrite RelayThread
LanderThread HelperThread ValueThread Anchor RelaySignal Publish Present Loss Zone ZoneShort
DxgiPresent Ecl ListClose ListOpen TitleReset PresenterLock PsoMiss PsoMake TitleSleep HeapPass
LockTaken LockFree End LockAsk WaitOpen Stats Clock ThreadEnd""".split())
OPENERS = {"Entry", "PresentWait", "BeforePresent", "EventRegister", "ValueWait"}
CLOSERS = {"Wake", "Failed", "BeforeReady", "BeforeTimeout", "EventReady", "EventArmed",
           "ValueWoke", "ValueFailed"}
STAGES = {"SubmittedLock", "SubmissionWait", "Settle", "Settled", "LineLock", "RelayWait",
          "LineAgain", "RelayReturn", "RegistryLock", "WaitersLock", "Checked", "UnregisterLock"}
# The closers each opener's group may end with.
CLOSES_FOR = {"Entry": {"Wake", "Failed"}, "PresentWait": {"Wake", "Failed"},
              "BeforePresent": {"BeforeReady", "BeforeTimeout"}, "EventRegister": {"EventReady", "EventArmed"},
              "ValueWait": {"ValueWoke", "ValueFailed"}, "SubmissionWait": {"SubmittedLock"}, "Settle": {"Settled"}}
FENCE_ONLY = {"RegistryLock", "WaitersLock", "Checked", "UnregisterLock"}
POINTS = {"Submit", "Flight", "Defer", "Publish", "Wake", "Issue", "RelaySignal", "Observed"}
MARKERS = {"ThreadEnd", "WaitOpen"}
WRITER = {"Anchor", "Stats", "Clock", "End", "Loss"}
WHY_FENCE = 10
EXACT, SUM, OPEN, UNPAIRED, LOOP = -1, -2, -3, -4, -5
CLEAN = 31
BACKLOG_GATE = 131072
DRIFT_GATE_MS = 5.0
OUTSIDE_LABEL = "outside places (title or unplaced engine call)"
UNKNOWN_LABEL = "unknown (no record)"
ENVELOPE = "title Sleep loop envelope"
EXIT_LOG = re.compile(r"phone tail end: (\d+) rows, (\d+) bytes, crc ([0-9a-f]{8}), (\d+) ring events .*"
                      r"producers quiet (true|false), head (\d+) tail (\d+), dropped (\d+)")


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


def grammar(g, complete):
    """Typed stage order of one wait group (as the engine's sites record them). Returns an error or None."""
    o = g[0]
    body = g[1:-1] if complete else g[1:]
    if o.kind in ("Entry", "PresentWait"):
        state = "idle"
        extra = FENCE_ONLY if o.kind == "Entry" else set()
    elif o.kind == "Settle":
        state, extra = "s1", set()
    elif o.kind == "SubmissionWait":
        state, extra = "sub", set()
    else:
        state, extra = "plain", set()
    nested_pairs = o.kind in ("Entry", "PresentWait")
    for s in body:
        k = s.kind
        bad = s.why != o.why
        if state == "idle":
            if k == "SubmissionWait":
                state = "sub"
            elif k == "Settle":
                state = "s1"
            elif k == "RelayReturn" or k in extra:
                pass
            else:
                bad = True
        elif state == "sub":
            if k == "SubmittedLock" and nested_pairs:
                state = "idle"
            else:
                bad = True
        elif state == "s1":
            if k == "LineLock":
                state = "s2"
            else:
                bad = True
        elif state in ("s2", "s3"):
            if k == "RelayWait" and state == "s2":
                state = "s3"
            elif k == "LineAgain" and state == "s3":
                pass
            elif k == "Settled" and nested_pairs:
                state = "idle"
            else:
                bad = True
        else:
            bad = True
        if bad:
            what = {"SubmittedLock": "without its SubmissionWait", "Settled": "without its Settle"}.get(k, "out of its typed order")
            return f"wait {o.kind} on tid {o.tid} (row {o.row}): {k} (row {s.row}) {what}"
    if complete:
        end = g[-1]
        ok = {"idle": nested_pairs, "sub": o.kind == "SubmissionWait", "s2": o.kind == "Settle",
              "s3": o.kind == "Settle", "plain": True, "s1": False}[state]
        if not ok or end.why != o.why and end.kind not in CLOSERS:
            return f"wait {o.kind} on tid {o.tid} (row {o.row}) closed by {end.kind} (row {end.row}) in stage state {state}"
    return None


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
            raise Corrupt("unexpected CSV header (not an r5 phone-tail CSV)")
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


class Seen:
    """Sparse set of seq numbers (bounded before anything is allocated)."""

    def __init__(self):
        self.chunks = {}
        self.top = -1

    def add(self, seq):
        chunk = self.chunks.setdefault(seq >> 16, bytearray(1 << 16))
        if chunk[seq & 0xFFFF]:
            return False
        chunk[seq & 0xFFFF] = 1
        self.top = max(self.top, seq)
        return True


class Capture:
    """Pass 1: every check that makes the file's coverage provable."""

    def __init__(self, path, log=None):
        self.errors = []
        self.hz = self.threshold = None
        self.anchor = self.end = self.stats = self.clock = None
        self.presents = []
        self.events = 0
        self.rows = 0
        self.bytes = 0
        self.folded_rows = self.folded_events = self.exact_spans = 0
        self.jumps = set()
        self.open_locks = []
        self.open_pairs = []
        self.open_span_count = 0
        self.startup = []
        self.open_waits = {}
        self.calls = defaultdict(lambda: defaultdict(int))   # (tid, frame) -> kind -> calls
        try:
            self._scan(path)
        except Corrupt as error:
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
                text = file.read().decode("utf-8", "replace")
        except OSError as error:
            self.err(f"exit log unreadable: {error}")
            return
        found = EXIT_LOG.findall(text)
        if not found:
            self.err("exit log: no 'phone tail end' line (the final drain did not report)")
            return
        if len(found) > 1:
            self.err(f"exit log: {len(found)} 'phone tail end' lines")
            return
        rows, size, crc, events, quiet, head, tail, dropped = found[0]
        e = self.end
        want = {"rows": (int(rows), self.rows + 1), "bytes": (int(size), self.bytes),
                "crc": (int(crc, 16), e.frame), "events": (int(events), self.events),
                "producers quiet": (quiet, "true"), "head": (int(head), self.events),
                "tail": (int(tail), self.events), "dropped": (int(dropped), 0)}
        bad = [f"{k} {a} vs file {b}" for k, (a, b) in want.items() if a != b]
        if bad:
            self.err("exit log disagrees with the file: " + "; ".join(bad))
        else:
            self.log_line = (f"exit log agrees: {rows} rows, {size} bytes, crc {crc}, {events} events, "
                             f"producers quiet, head = tail = {tail}")

    def _shape(self, r, min_ticks):
        """Kind, queue, seq, n and fold arithmetic of one row. Returns an error or None."""
        k, q = r.kind, r.queue
        where = f"row {r.row} ({k} tid {r.tid})"
        if k not in KINDS:
            return f"{where}: unknown event"
        if k in WRITER or k in MARKERS:
            if r.seq != MAX or r.n != 0:
                return f"{where}: a writer row with seq {r.seq} n {r.n}"
            if (k in MARKERS) != (r.tid != 0):
                return f"{where}: wrong thread column"
            return None
        if r.tid == 0:
            return f"{where}: no thread"
        if k == "ZoneShort":
            if r.seq != MAX or q != EXACT or r.lists < 1 or r.n != r.lists:
                return f"{where}: n {r.n} for {r.lists} segments (seq {r.seq}, queue {q})"
            if r.target + r.graphics != r.qpc - r.fence or r.compute > r.target:
                return (f"{where}: ZoneShort places {r.target} + outside {r.graphics} != run length "
                        f"{r.qpc - r.fence} (or largest place {r.compute} > places)")
            if min_ticks < 1 or r.qpc - r.fence > r.lists * (min_ticks - 1) or r.why in EXEMPT_PLACES:
                return f"{where}: ZoneShort run is not made of segments under the fold threshold"
            return None
        if k == "Zone":
            if q == EXACT:
                if r.n != 1 or r.seq == MAX:
                    return f"{where}: n {r.n} seq {r.seq} for an exact zone"
                if r.qpc - r.fence < min_ticks and r.why not in EXEMPT_PLACES:
                    return f"{where}: an exact zone of {r.qpc - r.fence} ticks is under the fold threshold {min_ticks}"
                return None
            if q == OPEN:
                return None if r.n == 1 and r.seq != MAX else f"{where}: n {r.n} for an open zone"
            return f"{where}: zone queue {q}"
        if k in SPANS:
            if q == EXACT:
                if r.n != 2 or r.seq == MAX:
                    return f"{where}: n {r.n} seq {r.seq} for an exact span"
                if r.qpc - r.fence < min_ticks and k not in EXACT_SPANS:
                    return f"{where}: exact but {r.qpc - r.fence} ticks < fold threshold {min_ticks}"
                if k == "TitleSleep" and (r.lists != 1 or r.graphics != r.qpc - r.fence):
                    return f"{where}: a single Sleep call with {r.lists} calls / {r.graphics} ticks inside"
                return None
            if q == SUM:
                if k in EXACT_SPANS:
                    return f"{where}: DxgiPresent folded into a SUM row (path-defining calls are never folded)"
                if r.seq != MAX or r.lists < 1 or r.n != 2 * r.lists or r.qpc < r.fence:
                    return f"{where}: n {r.n} for {r.lists} folded calls"
                if min_ticks < 1 or r.target > r.lists * (min_ticks - 1):
                    return f"{where}: {r.lists} folded calls hold {r.target} ticks, more than the fold threshold allows"
                return None
            if q == OPEN:
                return None if r.n == 1 and r.seq != MAX else f"{where}: n {r.n} for an open span"
            if q == LOOP:
                if k != "TitleSleep" or r.seq != MAX or r.lists < 2 or r.n != 2 * r.lists:
                    return f"{where}: n {r.n} for a Sleep loop of {r.lists} calls"
                if r.graphics > r.qpc - r.fence or r.qpc - r.fence < min_ticks:
                    return f"{where}: Sleep loop envelope {r.qpc - r.fence} ticks with {r.graphics} inside"
                return None
            if q == UNPAIRED:
                return f"{where}: end without its begin (writer anomaly)"
            return f"{where}: span queue {q}"
        if k in ("LockAsk", "LockTaken", "LockFree"):
            if r.n != 1 or r.seq == MAX or r.target not in (0, 1) or not 0 <= r.why < len(LOCK_SITES):
                return f"{where}: n {r.n} lock {r.target} site {r.why}"
            return None
        if r.n != 1 or r.seq == MAX:
            return f"{where}: n {r.n} seq {r.seq} for a raw row"
        return None

    def _scan(self, path):
        seen = Seen()
        per_tid = defaultdict(lambda: [0, 0])  # rows, events
        thread_ends = {}
        locks = {}            # (tid, lock) -> (state, row)  state: ask / taken
        holder = {}           # lock -> (tid, Taken row)
        holds = defaultdict(list)   # lock -> [(take, free, tid)]
        last_free = {}        # lock -> the latest Free row in file order
        group = None          # an open wait group being read (contiguous in the file)
        zone_end = {}         # tid -> end of its last zone row
        zone_open = {}        # tid -> the open zone row
        intervals = defaultdict(list)   # tid -> [(start, end, what)] for the nesting check
        stop_rows = []        # rows that must end at the stop
        outside = []          # stages and closers outside any wait group: (row, thread already active)
        active = set()        # threads with a row that is not such a stray stage
        open_spans = defaultdict(int)
        pairs = {}            # (tid, "Card"/"Land", queue) -> begin row
        latest = 0
        expected_row = 0
        anchors = 0
        clocks = 0
        min_ticks = None

        def close_group(g, open_at_stop):
            for a, b in zip(g, g[1:]):
                if b.qpc < a.qpc:
                    self.err(f"wait {g[0].kind} on tid {g[0].tid} (row {g[0].row}): stages out of order in time "
                             f"(row {b.row} at {b.qpc} after row {a.row} at {a.qpc})")
                    break
            problem = grammar(g, not open_at_stop)
            if problem:
                self.err(problem)
            if open_at_stop:
                self.open_waits[g[0].tid] = self.open_waits.get(g[0].tid, 0) + 1
                intervals[g[0].tid].append((g[0].qpc, None, f"open wait {g[0].kind}"))
            else:
                intervals[g[0].tid].append((g[0].qpc, g[-1].qpc, f"wait {g[0].kind}"))

        for r, hz, threshold, dropped, offset, check in rows(path):
            if r.row != expected_row:
                raise Corrupt(f"row number {r.row} where {expected_row} was due: rows are missing or repeated")
            expected_row += 1
            if self.hz is None:
                self.hz, self.threshold = hz, threshold
            if hz != self.hz or hz <= 0 or threshold != self.threshold:
                raise Corrupt("mixed or invalid clock/threshold columns")
            if dropped:
                raise Corrupt(f"dropped={dropped} at row {r.row}: ring overflow")
            if r.n < 0 or r.qpc < 0:
                raise Corrupt(f"row {r.row}: negative n or time")
            if r.seq != MAX and r.seq >= SEQ_LIMIT:
                raise Corrupt(f"row {r.row}: seq {r.seq} beyond any capture")
            if r.row == 0:
                if r.kind != "Anchor":
                    raise Corrupt("row 0 is not the Anchor")
                min_ticks = r.compute * hz // 1_000_000
            if r.kind == "Anchor" and r.row != 0:
                self.err(f"a second Anchor at row {r.row}")
            problem = self._shape(r, min_ticks)
            if problem:
                self.err(problem)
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
                        close_group(group, False)
                        group = None
                else:
                    raise Corrupt(f"wait group {group[0].kind} on tid {group[0].tid} from row {group[0].row} "
                                  f"is interrupted by row {r.row} ({r.kind}) without a closer")
            elif r.seq != MAX and opens(r.kind, r.why):
                group = [r]
            elif r.kind in STAGES or closes(r.kind, r.why):
                outside.append((r, r.tid in active))
            elif r.kind == "WaitOpen":
                raise Corrupt(f"WaitOpen at row {r.row} without an open group")
            if r.kind not in WRITER and r.kind not in MARKERS and not (outside and outside[-1][0] is r):
                active.add(r.tid)
            if r.kind == "End":
                self.end = r
                self.end_check = check
                continue
            self.rows += 1
            self.events += r.n
            if r.seq != MAX and not seen.add(r.seq):
                self.err(f"duplicate seq {r.seq}")
            if r.kind not in MARKERS and r.kind not in WRITER:
                per_tid[r.tid][0] += 1
                per_tid[r.tid][1] += r.n
            if r.queue in (SUM, LOOP) or r.kind == "ZoneShort":
                self.folded_rows += 1
                self.folded_events += r.n
            elif r.kind in SPANS and r.queue == EXACT:
                self.exact_spans += 1
            k = r.kind
            if k not in WRITER and k not in MARKERS and self.anchor is not None:
                lo = r.fence if (k in SPANS or k in ("Zone", "ZoneShort")) and r.queue != SUM else r.qpc
                if min(lo, r.qpc) < self.anchor.qpc:
                    self.err(f"row {r.row} ({k}) is older than the Anchor")
                latest = max(latest, r.qpc)
            if k in SPANS and r.queue in (EXACT, SUM, OPEN):
                calls = r.lists if r.queue == SUM else 1
                self.calls[(r.tid, r.frame)][k] += calls
            if k in ("CardBegin", "LandBegin"):
                key = (r.tid, k[:4], r.queue)
                if key in pairs:
                    self.err(f"{k} on tid {r.tid} at row {r.row} while row {pairs[key].row} is still open")
                pairs[key] = r
            elif k in ("CardEnd", "CardFailed", "LandEnd"):
                key = (r.tid, k[:4], r.queue)
                begin = pairs.pop(key, None)
                if begin is None:
                    self.err(f"{k} on tid {r.tid} at row {r.row} without its begin")
                elif begin.target != r.target or r.qpc < begin.qpc:
                    self.err(f"{k} on tid {r.tid} at row {r.row}: target {r.target} at {r.qpc}, its begin (row "
                             f"{begin.row}) target {begin.target} at {begin.qpc}")
            if k == "Anchor":
                anchors += 1
                self.anchor = r
                if r.why != FORMAT:
                    self.err(f"Anchor format {r.why}, this reader reads {FORMAT}")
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
                self.presents.append(r)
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
                    stop_rows.append(r)
            elif k in SPANS:
                if r.queue in (EXACT, OPEN, LOOP):
                    if r.qpc < r.fence:
                        self.err(f"{k} on tid {r.tid} at row {r.row} ends before it starts")
                    intervals[r.tid].append((r.fence, None if r.queue == OPEN else r.qpc, k))
                    if r.queue == OPEN:
                        open_spans[r.tid] += 1
                        stop_rows.append(r)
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
                    elif holder.get(lock, (r.tid,))[0] != r.tid:
                        self.err(f"{where}: Taken while tid {holder[lock][0]} holds it (two holders)")
                    elif r.qpc < state[1].qpc:
                        self.err(f"{where}: Taken at {r.qpc} before its Ask at {state[1].qpc}")
                    else:
                        intervals[r.tid].append((state[1].qpc, r.qpc, "lock wait"))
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
                        holds[lock].append((state[1].qpc, r.qpc, r.tid))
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
        if seen.top >= e.done:
            self.err(f"seq {seen.top} beyond the drained tail {e.done}")
        anchor_qpc = self.anchor.qpc if self.anchor is not None else 0
        if not anchor_qpc <= e.fence:
            self.err(f"admission closed ({e.fence}) before the Anchor ({anchor_qpc})")
        if e.fence > e.qpc:
            self.err(f"admission closed after the stop ({e.fence} > {e.qpc})")
        if self.stats is not None:
            if self.stats.qpc != e.qpc:
                self.err(f"Stats time {self.stats.qpc} is not the stop {e.qpc}")
            if self.stats.frame:
                self.err(f"{self.stats.frame} writer anomalies")
            if self.stats.why & 1:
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
        if latest > e.qpc:
            self.err(f"a row is newer ({latest}) than the stop ({e.qpc})")
        # Holds of one lock never overlap in time (asks may); open holds run to admission close.
        for (tid, lock), (state, r) in locks.items():
            if state == "taken":
                holds[lock].append((r.qpc, e.fence, tid))
            else:
                intervals[tid].append((r.qpc, None, "open lock wait"))
        for lock, hs in holds.items():
            hs.sort()
            for a, b in zip(hs, hs[1:]):
                if b[0] < a[1]:
                    self.err(f"lock {lock}: holds overlap in time: tid {a[2]} {a[0]}..{a[1]} and tid {b[2]} "
                             f"{b[0]}..{b[1]}")
        # Nesting per thread, whatever the order of the rows in the file.
        for tid, items in intervals.items():
            items = sorted(((s, e.qpc if x is None else x, w) for s, x, w in items), key=lambda t: (t[0], -t[1]))
            stack = []
            for s, x, w in items:
                while stack and stack[-1][1] <= s:
                    stack.pop()
                if stack and stack[-1][1] < x:
                    a = stack[-1]
                    self.err(f"crossing records on tid {tid}: {a[2]} {a[0]}..{a[1]} and {w} {s}..{x}")
                    break
                stack.append((s, x, w))
        # Stages and closers outside any group: a startup partial group (its opener before the capture)
        # only if they come before every other row of their thread; otherwise a wait without its opener.
        for r, was_active in outside:
            if was_active:
                self.err(f"{r.kind} on tid {r.tid} at row {r.row} closes no wait (no group open on its thread, "
                         "which had recorded since the start)")
            else:
                self.startup.append(r)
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
            if b.frame <= a.frame:
                self.err(f"Present rows {a.row} and {b.row}: frame number not increasing")
            elif b.frame != a.frame + 1:
                self.jumps.add(b.row)
        for p in self.presents:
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
        self.items, self.sums, self.points = [], [], []


def frames_of(cap, args):
    """Frames in the window and the meter gaps inside it."""
    out, gaps = [], []
    first = cap.presents[0].qpc
    for a, b in zip(cap.presents, cap.presents[1:]):
        if b.qpc > cap.end.fence:
            continue
        secs = (b.qpc - first) / cap.hz
        if args.start is not None and secs < args.start:
            continue
        if args.end is not None and secs > args.end:
            continue
        if b.row in cap.jumps:
            gaps.append((a.frame, b.frame, secs))
            continue
        f = Frame(b.tid, b.frame, a.qpc, b.qpc)
        f.before = a.frame
        out.append(f)
    return out, gaps, first


PRIO = {"lock": 4, "span": 3, "wait": 2, "zone": 1}


def collect(path, cap, tid, wanted):
    """Pass 2: the presenting thread's intervals and points for `wanted` frames, and every lock hold."""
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

    def point(r):
        # A point belongs to the frame (start, end]: the closing meter is in it, the opening one is not.
        i = bisect.bisect_left(starts, r.qpc) - 1
        while i >= 0 and wanted[i].start + width >= r.qpc:
            f = wanted[i]
            if f.start < r.qpc <= f.end:
                f.points.append(r)
            i -= 1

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
                add(r.fence, r.qpc, k + (" (open at stop)" if r.queue == OPEN else ""), "span", r)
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
    """Each instant of a wait goes to the one holder whose recorded hold covers it, else to unknown.
    Returns (lines, failure)."""
    out = []
    for lo, hi, label, kind, extra in f.items:
        if kind != "lock":
            continue
        lo2, hi2 = max(lo, f.start), min(hi, f.end)
        if cap.ms(hi2 - lo2) < 0.05:
            continue
        _, lock, wlo, whi, site = extra
        whi = min(whi, hi2)
        mine = [(max(hlo, lo2), min(hhi, whi), (htid, hsite, hopen))
                for hlock, htid, hlo, hhi, hsite, hopen in holds
                if hlock == lock and htid != f.tid and hhi > lo2 and hlo < whi]
        cuts = sorted({lo2, whi} | {c for l, h, _ in mine for c in (l, h)})
        credit = defaultdict(int)
        unknown = 0
        for a, b in zip(cuts, cuts[1:]):
            if b <= lo2 or a >= whi:
                continue
            covering = {who for l, h, who in mine if l <= a and h >= b}
            if len(covering) == 1:
                credit[next(iter(covering))] += b - a
            else:
                unknown += b - a
        wait = max(whi - lo2, 0)
        if sum(credit.values()) + unknown != wait:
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
    """DXGI Present calls whose rows carry this frame's number (exact, open; never folded)."""
    return cap.calls.get((f.tid, f.before), {}).get("DxgiPresent", 0)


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
    folded = sum(v for k, v in t.items() if k.startswith("folded "))
    envelope = sum(v for k, v in t.items() if k.startswith(ENVELOPE))
    opened = sum(v for k, v in t.items() if k.endswith("(open at stop)") and not k.startswith(ENVELOPE))
    outside, unknown = t.get(OUTSIDE_LABEL, 0), t.get(UNKNOWN_LABEL, 0)
    print(f"\nFrame {f.number} tid {f.tid} end +{(f.end - first) / cap.hz:.6f} s {cap.ms(wall):.4f} ms "
          f"qpc {f.start}..{f.end}")
    calls = cap.calls.get((f.tid, f.before), {})
    print(f"  path: {path_key(cap, f)} DxgiPresent call(s); Ecl calls {calls.get('Ecl', 0)} "
          "(counted from the rows of this frame number, folded or not)")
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
          "letting go: lower bounds; each instant credited to at most one holder):")
    for line in locks or ["    none over 0.05 ms"]:
        print(line)
    share = None
    if baseline:
        med = {}
        base_totals = [totals(partition(cap, g)) for g in baseline]
        for label in set(t) | {k for bt in base_totals for k in bt}:
            med[label] = statistics.median(bt.get(label, 0) for bt in base_totals)
        excess = wall - statistics.median(g.end - g.start for g in baseline)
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
            print(f"  largest change carries {100.0 * d / excess:.1f}% of the excess: {k}"
                  f"{' (catch-all: unresolved)' if catch_all(k) else ''}")
    else:
        print("  no earlier ordinary same-path frame: no excess comparison")
    return (specific / wall, share), None


def gates(cap):
    """Pilot gates fixed before any capture: (lines, failed)."""
    lines, failed = [], False
    hw = cap.stats.lists
    ok = hw < BACKLOG_GATE
    failed |= not ok
    lines.append(f"  sampled ring backlog high water {hw} < {BACKLOG_GATE}: {'pass' if ok else 'FAIL'}")
    drift = cap.drift_ms()
    ok = abs(drift) <= DRIFT_GATE_MS
    failed |= not ok
    lines.append(f"  Unix vs QPC clock drift {drift:+.1f} ms within +-{DRIFT_GATE_MS:.0f} ms: {'pass' if ok else 'FAIL'}")
    return lines, failed


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("csv")
    p.add_argument("--min-ms", type=float, default=50.0, help="long frame: strictly over this (default 50)")
    p.add_argument("--start", type=float, help="first frame end, seconds after the first Present")
    p.add_argument("--end", type=float, help="last frame end, seconds after the first Present")
    p.add_argument("--limit", type=int, default=None, help="print at most this many long frames, longest first "
                   "(default: all)")
    p.add_argument("--baseline", type=int, default=20, help="nearest earlier ordinary same-path frames to compare "
                   "(0: none)")
    p.add_argument("--ordinary-ms", type=float, default=25.0)
    p.add_argument("--min-segment-ms", type=float, default=0.05, help="timeline lines at least this long")
    p.add_argument("--points", type=int, default=None, help="point rows listed per frame (default: all; counts "
                   "are always complete)")
    p.add_argument("--log", help="the engine log: its 'phone tail end' line must agree with the file")
    p.add_argument("--stats", action="store_true", help="only validate and print the capture statistics (pilot)")
    args = p.parse_args(argv)
    cap = Capture(args.csv, args.log)
    if cap.errors:
        print("INCOMPLETE OR CORRUPT CAPTURE: coverage cannot be proven; nothing is analysed.")
        for e in cap.errors:
            print(f"  - {e}")
        return 2
    s, e, a = cap.stats, cap.end, cap.anchor
    print(f"Capture complete and verified: {cap.rows} rows + End, {cap.events} ring events = head = tail {e.done}; "
          f"{cap.folded_rows} folded rows hold {cap.folded_events} events; {cap.exact_spans} exact span rows; "
          f"CRC-32 {e.frame:08x}")
    if args.log:
        print(cap.log_line)
    print(f"Writer before Stats: {s.target} bytes, {s.done} drains, longest drain {cap.ms(s.graphics):.3f} ms, "
          f"all drains {cap.ms(s.compute):.1f} ms, longest single file write or flush {cap.ms(s.fence):.3f} ms, "
          f"sampled ring high water {s.lists}; fold threshold {a.compute} us (the exit log adds the final drain)")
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
          f"{sorted({r.tid for r in cap.startup})[:8]} ({len(cap.startup)} stage rows before any other row of their "
          "thread: their opener was before the capture)")
    if cap.jumps:
        print(f"{len(cap.jumps)} meter interval(s) skip a frame number (an unmetered present)")
    print("pilot gates:")
    lines, failed = gates(cap)
    for line in lines:
        print(line)
    if failed:
        print("PILOT GATE FAILED: nothing analysed")
        return 3
    if args.stats:
        return 0
    frames, gaps, first = frames_of(cap, args)
    if gaps:
        print(f"PILOT GATE FAILED: {len(gaps)} meter gap(s) in the window (frame numbers "
              + ", ".join(f"{x}->{y} at +{t:.3f} s" for x, y, t in gaps[:5]) + "): nothing analysed")
        return 3
    if not frames:
        print("no frames in the window")
        return 2
    tid = cap.presents[0].tid
    long_all = [f for f in frames if cap.ms(f.end - f.start) > args.min_ms]
    limit = len(long_all) if args.limit is None else args.limit
    long_frames = sorted(long_all, key=lambda f: f.start - f.end)[:limit]
    long_frames.sort(key=lambda f: f.start)
    ordinary = [f for f in frames if cap.ms(f.end - f.start) <= args.ordinary_ms]
    print(f"Presenting thread {tid}: {len(frames)} frames in the window, {len(long_all)} over {args.min_ms} ms"
          + (f", the {len(long_frames)} longest printed" if len(long_frames) < len(long_all) else ""))
    wanted = {id(f): f for f in long_frames}
    base = {}
    ends = [g.end for g in ordinary]
    for f in long_frames:
        key = path_key(cap, f)
        i = bisect.bisect_right(ends, f.start)
        chosen = []
        if args.baseline:
            for g in reversed(ordinary[:i]):
                if path_key(cap, g) == key:
                    chosen.append(g)
                    if len(chosen) == args.baseline:
                        break
        base[f.number] = chosen[::-1]
        for g in chosen:
            wanted[id(g)] = g
    holds = collect(args.csv, cap, tid, list(wanted.values()))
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
    return 0


if __name__ == "__main__":
    sys.exit(main())
