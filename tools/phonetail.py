"""Report ViCity phone-tail waits from the lab CSV. Pure Python 3.10+."""

import argparse
import bisect
import csv
import sys
from collections import defaultdict
from typing import NamedTuple


HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped")
ROLES = {"RelayThread": "vicity-relay", "LanderThread": "vicity-land",
         "HelperThread": "vicity-late-wait", "ValueThread": "vicity-value-wait"}
ENDS = {
    "Entry": {"Wake", "Failed"}, "PresentWait": {"Wake", "Failed"},
    "BeforePresent": {"BeforeReady", "BeforeTimeout"},
    "EventRegister": {"EventArmed", "EventReady"},
    "ValueWait": {"ValueWoke", "ValueFailed"},
    "Settle": {"Settled"}, "SubmissionWait": {"SubmittedLock"},
    "CardBegin": {"CardEnd", "CardFailed"}, "LandBegin": {"LandEnd"},
}
STAGES = {"LineLock", "RelayWait", "LineAgain", "RelayReturn", "RegistryLock",
          "WaitersLock", "Checked", "UnregisterLock"}
BRACKETS = STAGES | set(ENDS) | set.union(*ENDS.values())


class Event(NamedTuple):
    tick: int
    seq: int
    kind: str
    tid: int
    frame: int
    why: int
    queue: int
    fence: int
    target: int
    completed: int
    graphics: int
    compute: int
    lists: int


def first_after(events, tick):
    i = bisect.bisect_right(events, tick, key=lambda e: e.tick)
    return events[i] if i < len(events) else None


def overlaps(groups, start, end):
    for group in groups:
        if group[0].tick >= end:
            break
        if group[-1].tick > start:
            yield group


def covered(groups, start, end):
    # Ordered by start. Count each tick once, including nested polls.
    total, cursor = 0, start
    for group in groups:
        left, right = max(cursor, group[0].tick), min(end, group[-1].tick)
        total += max(0, right - left)
        cursor = max(cursor, right)
    return total


class Trace:
    def __init__(self, path):
        self.presents = []
        self.waits = []
        self.relay = []
        self.roles = {}
        self.signals = defaultdict(list)
        self.writes = defaultdict(list)
        self.submits = defaultdict(list)
        self.observed = [[], []]
        self.hz = self.dropped = self.losses = 0
        self.limit = self.first_loss = self.anchor = None
        self.cut = self.broken = False
        active = {}
        # The writer emits each completed wait together, even across drains.
        # Use QPC for intervals, never assume row order is time order.
        with open(path, newline="", encoding="utf-8-sig") as file:
            if file.readline().rstrip("\r\n") != HEADER:
                raise ValueError("unexpected CSV header")
            for number, line in enumerate(file, 2):
                # Even a complete-looking number may have been cut mid-digit.
                if not line.endswith(("\n", "\r")):
                    self.cut = True
                    break
                row = next(csv.reader([line]))
                if len(row) != 16:
                    if len(row) < 16 and not file.readline():
                        self.cut = True
                        break
                    raise ValueError(f"incomplete row {number}")
                seq, tick, hz, kind, tid, frame, why, q, fence, target, done, g, c, lists, ms, lost = row
                if not self.hz:
                    self.hz, self.ms = int(hz), int(ms)
                if self.hz <= 0 or int(hz) != self.hz or int(ms) != self.ms:
                    raise ValueError("invalid or mixed capture clocks/thresholds")
                self.dropped = max(self.dropped, int(lost))
                if kind == "Loss":
                    self.losses += 1
                    if self.first_loss is None:
                        self.first_loss = f"seq={seq} qpc={tick} head={target}"
                elif kind == "Limit":
                    self.limit = f"seq={seq} qpc={tick}"
                elif kind == "Anchor":
                    self.anchor = int(tick), int(target)
                elif kind in ROLES:
                    self.roles[int(tid)] = ROLES[kind]
                elif kind == "Observed":
                    for queue, value in enumerate((int(g), int(c))):
                        values = self.observed[queue]
                        if value == 2**64 - 1:
                            raise ValueError("device removal sentinel in relay sample")
                        if not values or value > values[-1][0]:
                            values.append((value, int(tick)))
                elif kind in BRACKETS or kind in ("Present", "Submit", "Publish", "LandWrite"):
                    e = Event(int(tick), int(seq), kind, int(tid), int(frame), int(why),
                              int(q), int(fence), int(target), int(done), int(g), int(c), int(lists))
                    if kind == "Present":
                        self.presents.append(e)
                    elif kind == "Submit":
                        self.submits["thread", e.tid].append(e)
                        self.submits["queue", e.queue].append(e)
                    elif kind == "Publish":
                        self.signals[e.fence].append(e)
                    elif kind == "LandWrite":
                        self.writes[e.fence].append(e)
                    elif not (self.dropped or self.losses or self.limit):
                        self.bracket(active, e)
        self.broken |= bool(active)
        print(f"Loss rows={self.losses} dropped={self.dropped} first={self.first_loss or 'none'}; "
              f"Limit={self.limit or 'none'}", flush=True)
        if self.cut:
            print("Warning: skipped cut final row.", file=sys.stderr)
        if self.broken:
            print("Warning: incomplete or mismatched brackets.", file=sys.stderr)
        if self.dropped or self.losses:
            # r1 records Loss only at drain end. Even earlier rows may
            # already contain stale joins. Never rank those durations.
            self.waits.clear()
            self.relay.clear()
        self.incomplete = bool(self.cut or self.broken or self.dropped or self.losses or self.limit)
        if self.incomplete:
            print("Incomplete capture. Signal attribution unknown.")
        self.presents.sort()
        self.waits.sort()
        self.relay.sort()
        for series in (*self.submits.values(), *self.signals.values(), *self.writes.values()):
            series.sort()
        if len(self.presents) < 2:
            raise ValueError("need at least two Present events")

    def bracket(self, active, e):
        group = active.get(e.tid)
        # Within a null-event or Present call these are stages, not
        # independent brackets. Other settles are written separately.
        if (group and group[0].kind in ("Entry", "PresentWait")
                and e.kind in ("SubmissionWait", "SubmittedLock", "Settle", "Settled")):
            group.append(e)
        elif e.kind in ENDS:
            self.broken |= group is not None
            active[e.tid] = [e]
        elif not group or e.why != group[0].why or e.tick < group[-1].tick:
            self.broken = True
            active.pop(e.tid, None)
        elif e.kind in ENDS[group[0].kind]:
            group.append(e)
            dest = self.relay if group[0].kind in ("CardBegin", "LandBegin") else self.waits
            dest.append(active.pop(e.tid))
        elif e.kind in STAGES:
            group.append(e)
        else:
            self.broken = True
            active.pop(e.tid)

    def thread(self, tid):
        return f"{tid} ({self.roles[tid]})" if tid in self.roles else str(tid)

    def elapsed(self, start, end):
        if start is None or end is None:
            return "?"
        return f"{(end - start) * 1000 / self.hz:.3f}"

    def publication(self, stages):
        entry, wake = stages[0], stages[-1]
        if self.incomplete:
            return None, "incomplete capture"
        if entry.kind != "Entry":
            return None, "no single fence target for this call"
        if wake.kind != "Wake":
            return None, "wait failed"
        end = next((e.tick for e in reversed(stages) if e.kind == "Checked"), wake.tick)
        series = self.signals[entry.fence]
        first = bisect.bisect_left(series, entry.tick, key=lambda e: e.tick)
        signal = None
        for i in range(first, len(series)):
            e = series[i]
            if e.tick > end:
                break
            if e.target >= entry.target:
                if signal is None:
                    signal = e
            elif signal is not None:
                return None, "rewind after crossing"
        return (signal, "") if signal else (None, "no observed target crossing (possible read-to-stamp race)")

    def producer(self, frontier, entry):
        times = []
        for q, value in enumerate((frontier.graphics, frontier.compute)):
            if not value:
                continue
            samples = self.observed[q]
            i = bisect.bisect_left(samples, (value,))
            when = samples[i][1] if i < len(samples) else None
            times.append(when)
            sent = self.submits["queue", q]
            j = bisect.bisect_right(sent, value, key=lambda s: s.target)
            prior = "unknown"
            if j:
                s = sent[j - 1]
                prior = (f"target={s.target} lists={s.lists} tid={self.thread(s.tid)} "
                         f"at entry{self.offset(entry, s.tick)} ms")
            print(f"    q{q} through target={value}, last submit {prior}, "
                  f"first relay observation at entry{self.offset(entry, when)} ms")
        return max(times) if times and None not in times else None

    def offset(self, entry, tick):
        return "?" if tick is None else f"{(tick - entry.tick) * 1000 / self.hz:+.3f}"

    def describe(self, stages, before):
        entry, wake = stages[0], stages[-1]
        print(f"  {entry.kind} -> {wake.kind} tid={self.thread(entry.tid)} why={entry.why} "
              f"start={self.offset(before, entry.tick)} ms duration={self.elapsed(entry.tick, wake.tick)} ms")
        if entry.kind == "EventRegister":
            print(f"    fence={entry.fence:#x} target={entry.target} handle={entry.graphics:#x} "
                  f"completed={wake.completed} (registration only)")
            return
        if entry.kind == "ValueWait":
            print(f"    address={entry.fence:#x} seen={entry.completed} timeout={entry.lists} ms")
        if len(stages) > 2:
            print("    ms from entry " + " ".join(
                f"{e.kind}={self.offset(entry, e.tick)}" for e in stages[1:-1]))
        if entry.kind in ("ValueWait", "Entry"):
            address = entry.fence if entry.kind == "ValueWait" else entry.graphics
            writes = self.writes.get(address, [])
            i = bisect.bisect_left(writes, entry.tick, key=lambda e: e.tick)
            while i < len(writes) and writes[i].tick <= wake.tick:
                w = writes[i]
                print(f"    LandWrite at entry{self.offset(entry, w.tick)} ms address={address:#x} "
                      f"bytes={w.lists} (value and effect unknown)")
                i += 1
        if entry.kind not in ("Entry", "PresentWait", "Settle"):
            return
        signal, reason = self.publication(stages)
        pub = signal.tick if signal else None
        queue = signal.queue if signal else -1
        if entry.kind == "Entry":
            print(f"    q={queue} fence={entry.fence:#x} target={entry.target} completed={entry.completed}")
        if signal:
            print(f"    first crossing Publish tid={self.thread(signal.tid)} value={signal.target} "
                  f"at entry{self.offset(entry, pub)} ms")
        else:
            print(f"    publication unknown ({reason})")
        first = {s.kind: s.tick for s in reversed(stages)}
        frontier = signal
        if not self.incomplete and entry.kind == "PresentWait":
            frontier = next((e for e in stages if e.kind == "LineLock"), None)
        observed = self.producer(frontier, entry) if frontier else None
        if observed is not None and pub is not None and observed > pub:
            observed = None
        candidates = [first_after(self.submits["thread", entry.tid], wake.tick)]
        if queue >= 0:
            candidates.append(first_after(self.submits["queue", queue], wake.tick))
        submit = min((s for s in candidates if s), default=None)
        present = first_after(self.presents, wake.tick)
        waiting = first.get("RelayWait", first.get("WaitersLock"))
        returned = first.get("RelayReturn")
        print("    ms  " + "  ".join(
            f"{name}={self.elapsed(a, b)}" for name, a, b in [
                ("wait->first relay observation", waiting, observed),
                ("first relay observation->publication", observed, pub),
                ("publication->relay_return", pub, returned),
                ("relay_return->wake", returned, wake.tick),
                ("publication->wake", pub, wake.tick),
                ("wake->next_submit", wake.tick, submit.tick if submit else None),
                ("wake->next_global_Present", wake.tick, present.tick if present else None),
            ]))
        if submit:
            print(f"    next submit (same thread or queue) q{submit.queue} tid={self.thread(submit.tid)} "
                  f"target={submit.target} lists={submit.lists}")

    def report(self, count, start, end):
        origin = self.presents[0].tick
        print(f"QPC {self.hz} Hz, first Present {origin}, threshold {self.ms} ms. "
              "q0 graphics, q1 compute, -1 unknown.")
        if self.anchor:
            tick, unix = self.anchor
            print(f"Anchor qpc={tick} unix_ms={unix}, estimated first Present unix_ms="
                  f"{unix + (origin - tick) * 1000 / self.hz:.3f}")
        else:
            print("No clock anchor (legacy capture, limited wait coverage).")
        if start == 0 and end == float("inf"):
            print("Ranking the whole capture including loading frames. "
                  "Use --start and --end in seconds from first Present.")
        else:
            print(f"Ranking frame ends in [{start}, {end}] seconds from first Present.")
        print("Coverage = union of recorded wait calls clipped to each frame, excluding event registration. "
              "Wall time inside calls does not establish OS blocking, GPU finish or causality.")
        print("Relay timings are separate. Negative intervals mean an earlier observation.")
        if self.roles:
            print("Thread roles " + ", ".join(self.thread(tid) for tid in sorted(self.roles)))
        frames = []
        for before, after in zip(self.presents, self.presents[1:]):
            if after.frame != before.frame + 1 or after.tick <= before.tick:
                print(f"Skipping invalid Present pair {before.frame} and {after.frame}", file=sys.stderr)
                continue
            if start <= (after.tick - origin) / self.hz <= end:
                frames.append((after.tick - before.tick, before, after))
        if not frames:
            raise ValueError("no consecutive Presents in range")
        for duration, before, after in sorted(frames, reverse=True)[:count]:
            print(f"\nFrame #{after.frame} ({(after.tick-origin)/self.hz:.6f} s) "
                  f"{self.elapsed(before.tick, after.tick)} ms, Present tid={self.thread(after.tid)}")
            if self.dropped or self.losses:
                print(f"  threshold {self.ms} ms, coverage unknown after loss, brackets unknown")
                continue
            groups = list(overlaps(self.waits, before.tick, after.tick))
            waits = [g for g in groups if g[0].kind != "EventRegister"]
            presenting = [g for g in waits if g[0].tid == after.tid]

            def share(calls):
                ticks = covered(calls, before.tick, after.tick)
                return f"{self.elapsed(0, ticks)} ms ({100 * ticks / duration:.1f}%)"

            partial = " (partial, missing coverage unknown)" if self.incomplete else ""
            print(f"  threshold {self.ms} ms, Present-thread coverage {share(presenting)}, "
                  f"any-thread coverage {share(waits)}{partial}")
            if not presenting:
                print("  No retained Present-thread wait here. Uninstrumented time remains unknown.")
            for a, b in overlaps(self.relay, before.tick, after.tick):
                detail = f" q{a.queue} target={a.target}" if a.kind == "CardBegin" else ""
                print(f"  relay tid={self.thread(a.tid)} {a.kind}->{b.kind}{detail} "
                      f"frame offsets {self.offset(before, a.tick)}..{self.offset(before, b.tick)} ms")
            for stages in groups:
                self.describe(stages, before)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv")
    parser.add_argument("-n", "--longest", type=int, default=10)
    parser.add_argument("--start", type=float, default=0, help="seconds from first Present")
    parser.add_argument("--end", type=float, default=float("inf"), help="seconds from first Present")
    args = parser.parse_args()
    if args.longest < 1 or not 0 <= args.start <= args.end:
        parser.error("require positive N and 0 <= start <= end")
    try:
        Trace(args.csv).report(args.longest, args.start, args.end)
    except (OSError, ValueError, csv.Error) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
