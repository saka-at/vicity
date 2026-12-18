"""Tests of the r4 reader (tools/phonetail4.py). Run with python -I tools/test_phonetail4.py.

A builder writes r4 captures the way the engine's writer does (row numbers,
n per row, Stats, Clock, ThreadEnd, End with the CRC-32), so each review
finding can be posed exactly; tools/phonetail4-fixture.csv was written by
the engine's writer itself (phonetail::tests::writer_fixture_for_the_reader).
"""

import re
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
MAX = 2**64 - 1
HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped,row,n\n")
SPANS = {"DxgiPresent", "Ecl", "ListClose", "ListOpen", "TitleReset", "PresenterLock",
         "PsoMiss", "PsoMake", "TitleSleep", "HeapPass"}
COUNTED_NOT = {"Anchor", "Loss", "End", "WaitOpen", "Stats", "Clock", "ThreadEnd"}
T, H = 100, 200
OUT = 255


class Cap:
    """1 tick = 1 us. Frames end at 21, 41, 61, 161 (the 100 ms one) and 181 ms."""

    def __init__(self, base=True, fold=50, holder=True):
        self.rows, self.seq, self.fold, self.holder = [], 0, fold, holder
        self.put("Anchor", 0, tid=0, seq=MAX, n=0, why=4, target=1_700_000_000_000, compute=fold)
        if base:
            self.base()

    def put(self, kind, qpc, tid=T, frame=0, why=0, queue=-1, fence=0, target=0, done=0,
            graphics=0, compute=0, lists=0, seq=None, n=1):
        if seq is None:
            seq = self.seq
        self.seq += max(n, 1) if seq != MAX or n else 0
        self.rows.append([seq, qpc, 1_000_000, kind, tid, frame, why, queue, fence, target,
                          done, graphics, compute, lists, 0, 0, None, n])
        return self.rows[-1]

    def zone(self, start, end, place, tid=T, queue=-1):
        return self.put("Zone", end, tid=tid, fence=start, why=place, queue=queue)

    def span(self, kind, start, end, tid=T, **kw):
        return self.put(kind, end, tid=tid, fence=start, n=2, **kw)

    def lock(self, tid, ask, taken, free, site=0, lock=0):
        if ask is not None:
            self.put("LockAsk", ask, tid=tid, why=site, target=lock)
        if taken is not None:
            self.put("LockTaken", taken, tid=tid, why=site, target=lock)
        if free is not None:
            self.put("LockFree", free, tid=tid, why=site, target=lock)

    def group(self, *stages, tid=T):
        for kind, qpc, why in stages:
            self.put(kind, qpc, tid=tid, why=why)

    def base(self):
        for n, at in enumerate((1000, 21000, 41000, 61000, 161000, 181000), 1):
            self.put("Present", at, frame=n)
        edges = [900]
        for at in (1000, 21000, 41000, 61000):
            edges += [at - 50, at + 50]
        prev = 900
        for i, at in enumerate(edges[1:]):
            self.zone(prev, at, OUT if i % 2 == 0 else 22)
            prev = at
        # Long frame 61000..161000.
        self.zone(61050, 91000, OUT)
        self.zone(91000, 101250, 0)
        self.put("ZoneShort", 101300, seq=MAX, n=3, fence=101250, target=50, graphics=0, why=6, compute=20, lists=3)
        self.zone(101300, 160950, OUT)
        self.zone(160950, 161050, 22)
        self.zone(161050, 180950, OUT)
        self.zone(180950, 181050, 22)
        if self.holder:
            self.lock(H, 90000, 90010, 101000, site=1)
        self.lock(T, 91200, 101200, 101240, site=0)
        self.span("PsoMake", 112000, 128000)
        self.span("PsoMiss", 110000, 130000, target=3, lists=1)
        self.put("TitleSleep", 139955, seq=MAX, n=200, queue=-5, fence=135000, target=0x25a, graphics=500, lists=100)
        self.put("ListClose", 150110, seq=MAX, n=4, queue=-2, frame=4, fence=150000, target=20, lists=2)
        self.group(("PresentWait", 152000, 10), ("SubmissionWait", 152010, 10), ("SubmittedLock", 152020, 10),
                   ("RelayWait", 152100, 10), ("Wake", 158000, 10))
        self.span("DxgiPresent", 159000, 160900)
        self.put("Submit", 155000, queue=0, target=7, lists=8)

    def text(self, flags=31, tail_extra=0, anomalies=0, end=True, stop=190000, closed=189000,
             edit=None, after=None):
        """`edit(rows)` changes the body before numbering; `after(lines)` the finished lines before End."""
        rows = [list(r) for r in self.rows]
        # Open zone at the stop for every thread that has zones.
        last = {}
        for r in rows:
            if r[3] in ("Zone", "ZoneShort"):
                last[r[4]] = r[1]
        for tid, at in last.items():
            rows.append([self.seq, stop, 1_000_000, "Zone", tid, 0, OUT, -3, at, 0, 0, 0, 0, 0, 0, 0, None, 1])
            self.seq += 1
        if edit:
            edit(rows)
        per, open_spans, open_waits, open_zone = {}, {}, {}, {}
        for r in rows:
            if r[3] not in COUNTED_NOT:
                c = per.setdefault(r[4], [0, 0])
                c[0] += 1
                c[1] += r[17]
            if r[3] in SPANS and r[7] == -3:
                open_spans[r[4]] = open_spans.get(r[4], 0) + 1
            if r[3] == "WaitOpen":
                open_waits[r[4]] = open_waits.get(r[4], 0) + 1
            if r[3] == "Zone" and r[7] == -3:
                open_zone[r[4]] = (r[6], r[8])
        events = sum(r[17] for r in rows)
        rows.append([MAX, stop, 1_000_000, "Stats", 0, anomalies, 0, -1, 3, 1000, 2, 5, 9, 40, 0, 0, None, 0])
        rows.append([MAX, stop, 1_000_000, "Clock", 0, 0, 0, -1, 0, 1_700_000_000_190, 0, 0, 0, 0, 0, 0, None, 0])
        for tid in sorted(per):
            why, fence = open_zone.get(tid, (254, 0))
            rows.append([MAX, stop, 1_000_000, "ThreadEnd", tid, 0, why, -1, fence, per[tid][1], per[tid][0],
                         open_spans.get(tid, 0), 0, open_waits.get(tid, 0), 0, 0, None, 0])
        lines = []
        for i, r in enumerate(rows):
            r[16] = i
            lines.append(",".join(map(str, r)) + "\n")
        if after:
            after(lines)
        body = HEADER + "".join(lines)
        if end:
            tail = events + tail_extra
            crc = zlib.crc32(body.encode("ascii"))
            body += ",".join(map(str, [MAX, stop, 1_000_000, "End", 0, crc, 0, -1, closed, tail, tail, 0, 0,
                                       flags, 0, 0, len(rows), 0])) + "\n"
        return body


def run(text, *args):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "phone-tail.csv"
        path.write_bytes(text.encode("ascii"))
        return run_path(path, *args)


def run_path(path, *args):
    result = subprocess.run([sys.executable, "-I", str(HERE / "phonetail4.py"), str(path), *args],
                            text=True, capture_output=True, check=False)
    return result.returncode, result.stdout + result.stderr


def bucket(out, label, ms):
    return re.search(rf"\n    {re.escape(label)}\s+{re.escape(ms)}  ", out)


class Complete(unittest.TestCase):
    def test_the_long_frame_is_partitioned_to_the_tick(self):
        code, out = run(Cap().text(), "--baseline", "3")
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete and verified", out)
        self.assertIn("Frame 5 tid 100", out)
        self.assertNotIn("Frame 4 ", out)
        for label, ms in {"lock wait submission": "10.000", "PsoMake": "16.000", "PsoMiss": "4.000",
                          "title Sleep loop envelope": "4.955", "wait PresentWait/RelayWait": "5.900",
                          "DxgiPresent": "1.900", "engine Lock": "0.250",
                          "folded places < fold threshold, within thread": "0.050"}.items():
            self.assertTrue(bucket(out, label, ms), f"{label} {ms}\n{out}")
        self.assertRegex(out, r"identity: specific .* = wall 100\.0000 ms \(exact in ticks")
        self.assertIn("Submit 1", out)

    def test_writer_fixture_from_the_engine_reads_complete(self):
        code, out = run_path(HERE / "phonetail4-fixture.csv")
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete and verified: 41 rows, 242 ring events = drained tail 242", out)
        self.assertIn("tid 200 held it (taken at settle) 9.800 ms; no recorded holder 0.200 ms (cause unknown)", out)
        self.assertIn("Open at the stop (confirmed only to admission close): 1 spans", out)
        self.assertIn("100 calls, 4.955 ms envelope, 0.500 ms inside Sleep", out)

    def test_writer_fixture_missing_one_line_fails(self):
        lines = (HERE / "phonetail4-fixture.csv").read_text(encoding="ascii").splitlines(keepends=True)
        for drop in (5, len(lines) - 3):
            code, out = run("".join(lines[:drop] + lines[drop + 1:]))
            self.assertEqual(code, 2, out)
            self.assertIn("INCOMPLETE OR CORRUPT CAPTURE", out)


class F1Completeness(unittest.TestCase):
    def fails(self, text, reason, *args):
        code, out = run(text, *args)
        self.assertEqual(code, 2, out)
        self.assertIn("INCOMPLETE OR CORRUPT CAPTURE", out)
        self.assertIn(reason, out)
        self.assertNotIn("Frame 5", out)

    def test_deleted_zone_rows_break_the_row_numbers(self):
        drop = lambda lines: lines.__setitem__(slice(None), [l for l in lines if ",Zone," not in l])
        self.fails(Cap().text(after=drop), "rows are missing or repeated")

    def test_deleted_and_renumbered_rows_still_fail(self):
        def drop(lines):
            kept = [l.split(",") for l in lines if ",ZoneShort," not in l]
            for i, f in enumerate(kept):
                f[16] = str(i)
            lines[:] = [",".join(f) for f in kept]
        self.fails(Cap().text(after=drop), "not contiguous")

    def test_edited_bytes_break_the_crc(self):
        text = Cap().text()
        self.fails(text.replace(",PsoMake,100,", ",PsoMake,100,", 1).replace(",112000,", ",112001,", 1), "CRC-32")

    def test_rows_missing_from_a_consistent_file_break_the_accounting(self):
        # The engine consumed one more event than the rows hold.
        self.fails(Cap().text(tail_extra=1), "accounting")

    def test_per_thread_counts_must_match_threadend(self):
        def bump(lines):
            for i, l in enumerate(lines):
                if ",ThreadEnd,100," in l:
                    f = l.split(",")
                    f[10] = str(int(f[10]) + 1)
                    lines[i] = ",".join(f)
        self.fails(Cap().text(after=bump), "engine wrote")

    def test_orphan_pairs_fail(self):
        for add, reason in (
                (lambda c: c.lock(H, None, None, 50000), "Free without Taken"),
                (lambda c: c.lock(H, None, 50000, None), "Taken without its Ask"),
                (lambda c: c.put("CardEnd", 50000, tid=H, queue=0, target=5), "CardEnd on tid 200"),
                (lambda c: c.put("LandEnd", 50000, tid=H), "LandEnd on tid 200")):
            c = Cap()
            add(c)
            self.fails(c.text(), reason)

    def test_a_wait_closed_by_another_waits_closer_fails(self):
        c = Cap()
        c.group(("Entry", 50000, 10), ("BeforeReady", 50010, 0), tid=H)
        self.fails(c.text(), "a closer of another wait")

    def test_an_interrupted_wait_group_fails(self):
        def split(rows):
            i = next(i for i, r in enumerate(rows) if r[3] == "RelayWait")
            rows.insert(i, [rows[i][0] + 10_000, 152050, 1_000_000, "Submit", H, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, None, 1])
        self.fails(Cap().text(edit=split), "is interrupted by row")

    def test_end_flags_missing_end_and_anomalies_fail(self):
        self.fails(Cap().text(flags=30), "End flag 1 missing")
        self.fails(Cap().text(flags=23), "row cap")
        self.fails(Cap().text(end=False), "no End row")
        self.fails(Cap().text(anomalies=1, flags=15), "writer anomalies")

    def test_a_cut_last_line_fails(self):
        self.fails(Cap().text()[:-1], "is cut")


class F2Locks(unittest.TestCase):
    def test_two_short_holds_around_a_wait_name_no_owner(self):
        c = Cap(holder=False)
        c.lock(300, 90900, 90910, 90940)
        c.lock(300, 101250, 101260, 101290)
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("lock wait submission at submit +30.200 for 10.000 ms: no recorded holder 10.000 ms (cause unknown)", out)
        self.assertNotIn("held it", out)

    def test_two_holders_at_once_fail(self):
        c = Cap()
        c.rows = [r for r in c.rows if not (r[3] == "LockFree" and r[4] == T)]
        c.lock(300, 101210, 101220, 101230)
        c.lock(T, None, None, 101240)
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("two holders", out)

    def test_a_standalone_settle_wait_names_its_confirmed_holder(self):
        c = Cap()
        c.lock(T, 170000, 179000, 179100, site=1)
        c.lock(H, 169000, 169010, 178000, site=0)
        code, out = run(c.text(), "--min-ms", "15")
        self.assertEqual(code, 0, out)
        self.assertIn("lock wait submission at settle +9.000 for 9.000 ms: tid 200 held it (taken at submit) 8.000 ms; "
                      "no recorded holder 1.000 ms (cause unknown)", out)

    def test_preemption_after_unlock_never_extends_a_hold(self):
        # H stamps its release before unlocking: at most up to its Free.
        c = Cap()
        for r in c.rows:
            if r[3] == "LockFree" and r[4] == H:
                r[1] = 100500
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("tid 200 held it (taken at settle) 9.300 ms; no recorded holder 0.700 ms", out)


class F3Folding(unittest.TestCase):
    def test_sleep_loop_is_an_envelope_never_named_sleep(self):
        code, out = run(Cap().text())
        self.assertEqual(code, 0, out)
        self.assertFalse(bucket(out, "TitleSleep", "4.955"))
        self.assertIn("100 calls, 4.955 ms envelope, 0.500 ms inside Sleep (position inside the envelope unknown)", out)

    def test_folded_runs_are_their_own_bucket_within_the_enclosing_record(self):
        c = Cap()
        c.span("HeapPass", 101245, 101400)
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertTrue(bucket(out, "folded places < fold threshold, within HeapPass", "0.050"), out)
        self.assertNotIn("short stages: engine places", out)

    def test_short_calls_are_listed_for_their_frame_only(self):
        code, out = run(Cap().text(), "--min-ms", "15")
        self.assertEqual(code, 0, out)
        frames = out.split("\nFrame ")
        five = next(f for f in frames if f.startswith("5 "))
        self.assertIn("ListClose n=2 0.020 ms", five)
        for f in frames:
            if not f.startswith("5 ") and f[:1].isdigit():
                self.assertNotIn("ListClose n=", f)


class F4Nesting(unittest.TestCase):
    def test_a_lock_inside_a_wait_is_the_innermost_record(self):
        c = Cap()
        # As the writer writes them: lock rows at once, the group at its close.
        c.lock(T, 141000, 149000, 149010)
        c.group(("BeforePresent", 140000, 0), ("BeforeReady", 150000, 0))
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertTrue(bucket(out, "lock wait submission", "18.000"), out)
        self.assertTrue(bucket(out, "wait BeforePresent/enter", "2.000"), out)

    def test_meter_defects_fail_or_are_excluded(self):
        c = Cap()
        for r in c.rows:
            if r[3] == "Present" and r[1] == 61000:
                r[4] = 999
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("presenter handoff", out)
        c = Cap()
        c.put("Present", 41000, frame=9)
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("time not increasing", out)
        c = Cap()
        for r in c.rows:
            if r[3] == "Present" and r[5] >= 5:
                r[5] += 1
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("skip a frame number", out)
        self.assertNotIn("Frame 6 ", out)
        self.assertIn("0 over 50.0 ms", out)

    def test_zone_defects_fail(self):
        for change, reason in ((lambda r: r.__setitem__(8, 170000), "ends before it starts"),
                               (lambda r: r.__setitem__(8, 101290), "not contiguous")):
            c = Cap()
            change(next(r for r in c.rows if r[3] == "Zone" and r[8] == 101300))
            code, out = run(c.text())
            self.assertEqual(code, 2, out)
            self.assertIn(reason, out)

    def test_crossing_spans_fail(self):
        c = Cap()
        c.span("HeapPass", 125000, 131000)
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("crossing records on tid 100", out)


class F5Stop(unittest.TestCase):
    def test_open_spans_must_match_threadend(self):
        c = Cap()
        c.put("PsoMake", 190000, tid=300, fence=170000, queue=-3)
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("Open at the stop (confirmed only to admission close): 1 spans", out)

        def lose(lines):
            for i, l in enumerate(lines):
                if ",ThreadEnd,300," in l:
                    f = l.split(",")
                    f[11] = "0"
                    lines[i] = ",".join(f)
        code, out = run(c.text(after=lose))
        self.assertEqual(code, 2, out)
        self.assertIn("open spans in the file", out)

    def test_rows_after_the_stop_fail(self):
        c = Cap()
        c.put("Submit", 195000, tid=H)
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("newer", out)

    def test_stats_mode_prints_the_pilot_numbers(self):
        code, out = run(Cap().text(), "--stats")
        self.assertEqual(code, 0, out)
        self.assertIn("Writer: 1000 bytes before Stats, 2 drains", out)
        self.assertNotIn("Frame ", out)


if __name__ == "__main__":
    unittest.main()
