"""Tests of the r5 reader (tools/phonetail5.py). Run with python -I tools/test_phonetail5.py.

A builder writes captures the way the engine's writer does (row numbers, n
per row, Stats with the bytes before it, Clock, ThreadEnd, End with the
CRC-32), so each finding of reports/review-g23-phone-tail-r4.md can be posed
exactly. tools/phonetail5-fixture.csv was written by the engine's writer
itself (phonetail::tests::writer_fixture_for_the_reader).

Reproduction against the r4 reader: PHONETAIL_FMT=4 PHONETAIL_READER=phonetail4.py
writes the same cases in the r4 format (End outside the CRC, short DXGI
Presents folded as the r4 writer folded them) and runs them on r4.
"""

import os
import re
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
FMT = int(os.environ.get("PHONETAIL_FMT", "5"))
READER = HERE / os.environ.get("PHONETAIL_READER", "phonetail5.py")
MAX = 2**64 - 1
HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped,row,n\n")
SPANS = {"DxgiPresent", "Ecl", "ListClose", "ListOpen", "TitleReset", "PresenterLock",
         "PsoMiss", "PsoMake", "TitleSleep", "HeapPass"}
COUNTED_NOT = {"Anchor", "Loss", "End", "WaitOpen", "Stats", "Clock", "ThreadEnd"}
T, H = 100, 200
OUT = 255
FENCE = 10


def present_wait(c, at, tid=T):
    """A PresentWait group as the engine writes it (WHY_FENCE stages, typed order)."""
    c.group(("PresentWait", at, FENCE), ("SubmissionWait", at + 10, FENCE), ("SubmittedLock", at + 20, FENCE),
            ("Settle", at + 30, FENCE), ("LineLock", at + 40, FENCE), ("RelayWait", at + 100, FENCE),
            ("Settled", at + 5900, FENCE), ("RelayReturn", at + 5950, FENCE), ("Wake", at + 6000, FENCE), tid=tid)


class Cap:
    """1 tick = 1 us. Frames end at 21, 41, 61, 161 (the 100 ms one) and 181 ms."""

    def __init__(self, base=True, fold=50, holder=True):
        self.rows, self.seq, self.fold, self.holder = [], 0, fold, holder
        self.put("Anchor", 0, tid=0, seq=MAX, n=0, why=FMT, target=1_700_000_000_000, compute=fold)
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

    def dxgi(self, start, end, frame, tid=T):
        """A DXGI Present call. The r4 writer folded a short one into a SUM row; r5 never does."""
        if FMT == 4 and end - start < self.fold:
            return self.put("DxgiPresent", end, tid=tid, seq=MAX, n=2, queue=-2, frame=frame, fence=start,
                            target=end - start, lists=1)
        return self.span("DxgiPresent", start, end, tid=tid, frame=frame)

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
        present_wait(self, 152000)
        self.span("DxgiPresent", 159000, 160900, frame=4)
        self.put("Submit", 155000, queue=0, target=7, lists=8)

    def text(self, flags=31, tail_extra=0, head_extra=0, discarded=0, skipped=0, anomalies=0, end=True,
             stop=190000, closed=189000, high=40, clock=None, edit=None, after=None, end_edit=None,
             crc_edit=None, ring=True):
        """`edit(rows)` changes the body before numbering; `after(lines)` the numbered lines
        before Stats bytes and the CRC are computed; `end_edit(fields)` changes End's fields
        before its CRC; `crc_edit(fields)` after it (a stale CRC)."""
        rows = [list(r) for r in self.rows]
        # Open zone at the stop for every thread that has zones.
        last = {}
        for r in rows:
            if r[3] in ("Zone", "ZoneShort"):
                last[r[4]] = r[1]
        for tid, at in last.items():
            rows.append([self.seq, stop, 1_000_000, "Zone", tid, 0, OUT, -3, at, 0, 0, 0, 0, 0, 0, 0, None, 1])
            self.seq += 1
        if ring:
            # Lock rows are raw rows: the file has them in ring order, which is time order per lock.
            slots = [i for i, r in enumerate(rows) if r[3].startswith("Lock")]
            for i, r in zip(slots, sorted((rows[i] for i in slots), key=lambda r: r[1])):
                rows[i] = r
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
        rows.append([MAX, stop, 1_000_000, "Stats", 0, anomalies, 0, -1, 3, 0, 2, 5, 9, high, 0, 0, None, 0])
        at = stop if clock is None else clock
        rows.append([MAX, at, 1_000_000, "Clock", 0, 0, 0, -1, 0, 1_700_000_000_000 + at // 1000, 0, 0, 0, 0, 0, 0,
                     None, 0])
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
        # Stats: bytes before the Stats line.
        for i, l in enumerate(lines):
            if ",Stats," in l:
                f = l.split(",")
                f[9] = str(len(HEADER) + sum(len(x) for x in lines[:i]))
                lines[i] = ",".join(f)
        body = HEADER + "".join(lines)
        if end:
            tail = events + tail_extra + discarded + skipped
            fields = [MAX, stop, 1_000_000, "End", 0, 0, 0, -1, closed, tail + head_extra, tail, discarded,
                      skipped, flags, 0, 0, len(lines), 0]
            if end_edit:
                end_edit(fields)
            if FMT == 4:
                fields[5] = zlib.crc32(body.encode("ascii"))
            else:
                fields[5] = 0
                fields[5] = zlib.crc32((body + ",".join(map(str, fields)) + "\n").encode("ascii"))
            if crc_edit:
                crc_edit(fields)
            body += ",".join(map(str, fields)) + "\n"
        return body


def end_fields(text):
    return text.rstrip("\n").rsplit("\n", 1)[1].split(",")


def exit_log(text, **change):
    """The engine's exit log line for a capture (rows include End; bytes are the file)."""
    e = end_fields(text)
    values = dict(rows=int(e[16]) + 1, bytes=len(text.encode("ascii")), crc=int(e[5]), events=int(e[10]),
                  quiet="true", head=int(e[9]), tail=int(e[10]))
    values.update(change)
    return (f"2026-12-18T00:00:00Z INFO vicity_gpu::phonetail: phone tail end: {values['rows']} rows, "
            f"{values['bytes']} bytes, crc {values['crc']:08x}, {values['events']} ring events (1 folded into 1 rows, "
            f"2 exact span rows), 0 wait events below the threshold, row cap not reached (0 events skipped), 0 span "
            f"anomalies, 2 drains: longest 0.010 ms, all 0.1 ms, writer I/O: longest 0.001 ms, all 0.002 ms, "
            f"ring high water 40 of 262144 (3 samples), producers quiet {values['quiet']}, head {values['head']} "
            f"tail {values['tail']}, dropped 0\n")


def run(text, *args, log=None):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "phone-tail.csv"
        path.write_bytes(text.encode("ascii"))
        if log is not None:
            (Path(folder) / "engine.log").write_bytes(log.encode("ascii"))
            args = (*args, "--log", str(Path(folder) / "engine.log"))
        return run_path(path, *args)


def run_path(path, *args):
    result = subprocess.run([sys.executable, "-I", str(READER), str(path), *args],
                            text=True, capture_output=True, check=False)
    return result.returncode, result.stdout + result.stderr


def bucket(out, label, ms):
    return re.search(rf"\n    {re.escape(label)}\s+{re.escape(ms)}  ", out)


class Base(unittest.TestCase):
    def fails(self, text, reason, *args, code=2, log=None):
        got, out = run(text, *args, log=log)
        self.assertEqual(got, code, out)
        if code == 2:
            self.assertIn("INCOMPLETE OR CORRUPT CAPTURE", out)
        self.assertIn(reason, out)
        self.assertNotIn("\nFrame 5", out)
        return out


class Complete(Base):
    def test_the_long_frame_is_partitioned_to_the_tick(self):
        code, out = run(Cap().text(), "--baseline", "3")
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete and verified", out)
        self.assertIn("Frame 5 tid 100", out)
        self.assertNotIn("Frame 4 ", out)
        for label, ms in {"lock wait submission": "10.000", "PsoMake": "16.000", "PsoMiss": "4.000",
                          "title Sleep loop envelope": "4.955", "wait PresentWait/RelayWait": "5.800",
                          "DxgiPresent": "1.900", "engine Lock": "0.250",
                          "folded places < fold threshold, within thread": "0.050"}.items():
            self.assertTrue(bucket(out, label, ms), f"{label} {ms}\n{out}")
        self.assertRegex(out, r"identity: specific .* = wall 100\.0000 ms \(exact in ticks")

    def test_writer_fixture_from_the_engine_reads_complete(self):
        code, out = run_path(HERE / "phonetail5-fixture.csv")
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete and verified", out)
        self.assertIn("tid 200 held it (taken at settle) 9.800 ms; no recorded holder 0.200 ms (cause unknown)", out)
        self.assertIn("Open at the stop (confirmed only to admission close): 1 spans", out)
        self.assertIn("100 calls, 4.955 ms envelope, 0.500 ms inside Sleep", out)

    def test_writer_fixture_missing_or_changed_line_fails(self):
        lines = (HERE / "phonetail5-fixture.csv").read_text(encoding="ascii").splitlines(keepends=True)
        for drop in range(1, len(lines)):
            code, out = run("".join(lines[:drop] + lines[drop + 1:]))
            self.assertEqual(code, 2, f"line {drop}\n{out}")
            self.assertIn("INCOMPLETE OR CORRUPT CAPTURE", out)


class R4High1Path(Base):
    """review High 1: same-path selection must not depend on durations."""

    def capture(self, short):
        # Frames end 20 ms apart: three 20 ms controls, then a 100 ms hitch.
        c = Cap(base=False)
        presents = [1000, 21000, 41000, 61000, 161000]
        for n, at in enumerate(presents, 1):
            c.put("Present", at, frame=n)
        # Controls 2..4 (frame numbers before them 1..3): two with a short DXGI call and 12 ms PsoMake,
        # one with a 100 us call and no PsoMake.
        for before, (start, end) in zip((1, 2), ((1000, 21000), (21000, 41000))):
            c.span("PsoMake", start + 2000, start + 14000)
            c.dxgi(end - 500, end - 500 + short, before)
        c.dxgi(60400, 60500, 3)
        # The hitch: 48 ms PsoMake.
        c.span("PsoMake", 62000, 110000)
        c.dxgi(160400, 160500, 4)
        return c

    def test_short_dxgi_calls_keep_their_frames_on_the_path(self):
        code, out = run(self.capture(30).text(), "--baseline", "20")
        self.assertEqual(code, 0, out)
        self.assertIn("against the median of 3 earlier ordinary same-path frames", out)
        self.assertRegex(out, r"\+\s+36\.000  PsoMake")

    def test_the_choice_does_not_flip_with_the_call_duration(self):
        a = run(self.capture(30).text(), "--baseline", "20")
        b = run(self.capture(100).text(), "--baseline", "20")
        self.assertEqual((a[0], b[0]), (0, 0), a[1] + b[1])
        pick = lambda out: re.search(r"against the median of (\d+) earlier", out).group(1)
        self.assertEqual(pick(a[1]), pick(b[1]))

    def test_controls_are_found_past_four_times_the_baseline(self):
        c = Cap(base=False)
        presents = [1000, 21000, 41000, 61000, 81000, 101000, 121000, 221000]
        for n, at in enumerate(presents, 1):
            c.put("Present", at, frame=n)
        c.dxgi(20400, 20500, 1)     # frame 2: same path as the hitch
        c.dxgi(220400, 220500, 7)   # the hitch, frame 8
        code, out = run(c.text(stop=230000, closed=229000), "--baseline", "1")
        self.assertEqual(code, 0, out)
        self.assertIn("against the median of 1 earlier ordinary same-path frames", out)

    def test_a_folded_dxgi_present_is_refused(self):
        if FMT == 4:
            self.skipTest("r5 format only")
        c = self.capture(100)
        c.put("DxgiPresent", 20530, seq=MAX, n=2, queue=-2, frame=1, fence=20500, target=30, lists=1)
        self.fails(c.text(), "DxgiPresent folded")


class R4High2End(Base):
    """review High 2: End's own fields, totals recomputed, nothing after End."""

    def test_an_end_only_edit_of_the_flags_fails(self):
        def lie(f):
            f[13] = "31"
        self.fails(Cap().text(flags=30, crc_edit=lie), "CRC-32")

    def test_lf_to_crlf_fails(self):
        self.fails(Cap().text().replace("\n", "\r\n"), "CR")

    def test_close_after_stop_fails(self):
        self.fails(Cap().text(closed=195000), "admission closed after the stop")

    def test_flags_must_be_exactly_31(self):
        self.fails(Cap().text(flags=63), "End flags 63")

    def test_discarded_events_at_threshold_zero_fail(self):
        self.fails(Cap().text(discarded=5), "discarded")

    def test_head_must_equal_tail_and_the_rows(self):
        self.fails(Cap().text(head_extra=1), "head")
        self.fails(Cap().text(tail_extra=1), "accounting")

    def test_trailing_bytes_and_a_second_end_fail(self):
        text = Cap().text()
        self.fails(text + "x", "after End")
        self.fails(text + text.rstrip("\n").rsplit("\n", 1)[1] + "\n", "after End")

    def test_stop_endpoints_must_agree(self):
        def late_stats(lines):
            for i, l in enumerate(lines):
                if ",Stats," in l:
                    f = l.split(",")
                    f[1] = "189500"
                    lines[i] = ",".join(f)
        self.fails(Cap().text(after=late_stats), "Stats")
        self.fails(Cap().text(clock=180000), "Clock")

    def test_stats_bytes_are_recomputed(self):
        def wrong(lines):
            for i, l in enumerate(lines):
                if ",Stats," in l:
                    lines[i] = l.replace(",Stats,0,0,0,-1,3,", ",Stats,0,0,0,-1,3,1", 1)
        text = Cap().text()
        e = end_fields(text)
        body = text[:text.rstrip("\n").rfind("\n") + 1]
        stats = next(l for l in body.splitlines() if ",Stats," in l)
        f = stats.split(",")
        f[9] = str(int(f[9]) + 1)
        changed = body.replace(stats, ",".join(f))
        e[5] = "0"
        e[5] = str(zlib.crc32((changed + ",".join(e) + "\n").encode("ascii")))
        self.fails(changed + ",".join(e) + "\n", "bytes before Stats")

    def test_the_exit_log_must_agree(self):
        if FMT == 4:
            self.skipTest("r5 format only")
        text = Cap().text()
        code, out = run(text, "--stats", log=exit_log(text))
        self.assertEqual(code, 0, out)
        self.assertIn("exit log agrees", out)
        self.fails(text, "exit log", "--stats", log=exit_log(text, quiet="false"))
        self.fails(text, "exit log", "--stats", log=exit_log(text, rows=3))
        self.fails(text, "exit log", "--stats", log="nothing here\n")


class R4High3Locks(Base):
    """review High 3: overlapping holder stamps must not double-credit."""

    def test_overlapping_holds_fail(self):
        c = Cap(holder=False)
        c.lock(300, 91100, 91150, 101100)
        c.lock(400, 91250, 91300, 101180)
        self.fails(c.text(ring=False), "overlap")

    def test_free_before_its_own_take_fails(self):
        c = Cap(holder=False)
        c.lock(300, 91100, 95000, 94000)
        self.fails(c.text(ring=False), "before")

    def test_disjoint_holders_are_credited_once_and_the_rest_is_unknown(self):
        c = Cap(holder=False)
        c.lock(300, 91100, 91150, 95000)
        c.lock(400, 94000, 95100, 99000)
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("lock wait submission at submit +30.200 for 10.000 ms: tid 300 held it (taken at submit) "
                      "3.800 ms; tid 400 held it (taken at submit) 3.900 ms; no recorded holder 2.300 ms "
                      "(cause unknown)", out)


class R4Medium(Base):
    """review Medium: validation gaps with consistent CRC and totals; points; gates."""

    def test_a_stage_after_the_wake_fails(self):
        def reverse(rows):
            r = next(r for r in rows if r[3] == "RelayReturn")
            r[1] = 158500
        self.fails(Cap().text(edit=reverse), "out of order")

    def test_a_standalone_closer_stage_fails(self):
        c = Cap()
        c.put("SubmittedLock", 50000, tid=H, why=2)
        self.fails(c.text(), "closes no wait")

    def test_a_stage_out_of_its_typed_order_fails(self):
        c = Cap()
        c.group(("PresentWait", 170000, FENCE), ("SubmittedLock", 170010, FENCE), ("Wake", 170020, FENCE), tid=H)
        self.fails(c.text(), "SubmittedLock")

    def test_card_targets_must_match(self):
        c = Cap()
        c.put("CardBegin", 50000, tid=H, queue=0, target=77)
        c.put("CardEnd", 51000, tid=H, queue=0, target=78)
        self.fails(c.text(), "target")

    def test_two_clocks_fail(self):
        def twice(lines):
            i = next(i for i, l in enumerate(lines) if ",Clock," in l)
            lines.insert(i, lines[i])
            for j, l in enumerate(lines):
                f = l.split(",")
                f[16] = str(j)
                lines[j] = ",".join(f)
        self.fails(Cap().text(after=twice), "Clock")

    def test_an_open_row_ending_before_the_stop_fails(self):
        c = Cap()
        c.put("PsoMake", 185000, tid=300, fence=170000, queue=-3)
        self.fails(c.text(), "open at the stop")

    def test_crossing_spans_in_reverse_file_order_fail(self):
        def first(rows):
            i = next(i for i, r in enumerate(rows) if r[3] == "PsoMake")
            rows.insert(i, [rows[i][0] + 50_000, 131000, 1_000_000, "HeapPass", T, 0, 0, -1, 125000, 0, 0, 0, 0, 0,
                            0, 0, None, 2])
        self.fails(Cap().text(edit=first), "crossing")

    def test_an_unknown_event_fails(self):
        c = Cap()
        c.put("Bogus", 50000, tid=H)
        self.fails(c.text(), "unknown event")

    def test_n_moved_between_rows_of_one_thread_fails(self):
        def move(rows):
            next(r for r in rows if r[3] == "ZoneShort")[17] = 1
            next(r for r in rows if r[3] == "PsoMake")[17] = 4
        self.fails(Cap().text(edit=move), "n ")

    def test_a_run_with_more_outside_than_its_length_fails(self):
        def inflate(rows):
            next(r for r in rows if r[3] == "ZoneShort")[11] = 10000
        self.fails(Cap().text(edit=inflate), "ZoneShort")

    def test_an_unfolded_short_span_fails(self):
        c = Cap()
        c.span("ListClose", 140000, 140010)
        self.fails(c.text(), "fold threshold")

    def test_a_huge_seq_is_refused_before_allocating(self):
        c = Cap()
        c.put("Submit", 50000, tid=H, seq=2**50)
        self.fails(c.text(), "seq")

    def test_wake_and_the_closing_present_are_points_of_the_frame(self):
        code, out = run(Cap().text())
        self.assertEqual(code, 0, out)
        self.assertIn("points on this thread: Present 1, Submit 1, Wake 1", out)

    def test_a_point_on_the_opening_meter_belongs_to_the_frame_before(self):
        c = Cap()
        c.put("Submit", 61000, queue=0, target=6, lists=1)
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("points on this thread: Present 1, Submit 1, Wake 1", out)

    def test_startup_partial_groups_are_flagged(self):
        # A thread blocked since before the capture: its stages and Wake come before any other row of it.
        c = Cap()

        def early(rows):
            for i, (kind, at) in enumerate((("WaitersLock", 70000), ("Checked", 70010), ("UnregisterLock", 70020),
                                            ("Wake", 70030)), 1):
                rows.insert(i, [c.seq + i - 1, at, 1_000_000, kind, H, 0, FENCE, -1, 0, 0, 0, 0, 0, 0, 0, 0, None, 1])
        code, out = run(c.text(edit=early))
        self.assertEqual(code, 0, out)
        self.assertIn("startup partial wait groups: 1 on threads [200] (4 stage rows", out)

    def test_a_stray_wake_after_its_thread_recorded_fails(self):
        c = Cap()
        c.put("Wake", 170000, tid=H, why=FENCE)
        self.fails(c.text(), "closes no wait")


class R4Gates(Base):
    def test_no_meters_fail_stats(self):
        c = Cap(base=False)
        c.put("Submit", 5000, tid=H)
        self.fails(c.text(), "Present", "--stats")

    def test_an_empty_window_fails(self):
        code, out = run(Cap().text(), "--start", "50")
        self.assertEqual(code, 2, out)
        self.assertIn("no frames in the window", out)

    def test_every_long_frame_is_printed_by_default(self):
        c = Cap(base=False)
        for n in range(1, 46):
            c.put("Present", 1000 + 60000 * n, frame=n)
        code, out = run(c.text(stop=3_000_000, closed=2_900_000), "--baseline", "0")
        self.assertEqual(code, 0, out)
        self.assertEqual(out.count("\nFrame "), 44, out)

    def test_pilot_gates_backlog_and_drift(self):
        code, out = run(Cap().text(high=131072), "--stats")
        self.assertEqual(code, 3, out)
        self.assertIn("PILOT GATE FAILED", out)
        def drift(lines):
            for i, l in enumerate(lines):
                if ",Clock," in l:
                    lines[i] = l.replace(",1700000000190,", ",1700000000200,")
        code, out = run(Cap().text(after=drift), "--stats")
        self.assertEqual(code, 3, out)
        self.assertIn("drift", out)

    def test_a_meter_gap_in_the_window_fails(self):
        c = Cap()
        for r in c.rows:
            if r[3] == "Present" and r[5] >= 5:
                r[5] += 1
        code, out = run(c.text())
        self.assertEqual(code, 3, out)
        self.assertIn("meter gap", out)


class R4Telemetry(Base):
    def test_exact_pairs_are_not_folded(self):
        code, out = run(Cap().text(), "--stats")
        self.assertEqual(code, 0, out)
        self.assertIn("3 folded rows hold 207 events", out)


class Kept(Base):
    """r4 cases that must still fail or pass."""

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
        self.fails(text.replace(",112000,", ",112001,", 1), "CRC-32")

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
        c.group(("Entry", 50000, FENCE), ("BeforeReady", 50010, 0), tid=H)
        self.fails(c.text(), "a closer of another wait")

    def test_an_interrupted_wait_group_fails(self):
        def split(rows):
            i = next(i for i, r in enumerate(rows) if r[3] == "RelayWait")
            rows.insert(i, [rows[i][0] + 10_000, 152050, 1_000_000, "Submit", H, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0,
                            None, 1])
        self.fails(Cap().text(edit=split), "is interrupted by row")

    def test_end_flags_missing_end_and_anomalies_fail(self):
        self.fails(Cap().text(flags=30), "End flag 1 missing")
        self.fails(Cap().text(flags=23, skipped=2), "row cap")
        self.fails(Cap().text(end=False), "no End row")
        self.fails(Cap().text(anomalies=1, flags=15), "writer anomalies")

    def test_a_cut_last_line_fails(self):
        self.fails(Cap().text()[:-1], "is cut")

    def test_two_holders_at_once_fail(self):
        c = Cap()
        c.rows = [r for r in c.rows if not (r[3] == "LockFree" and r[4] == T)]
        c.lock(300, 101210, 101220, 101230)
        c.lock(T, None, None, 101240)
        self.fails(c.text(), "two holders")

    def test_a_standalone_settle_wait_names_its_confirmed_holder(self):
        c = Cap()
        c.lock(T, 170000, 179000, 179100, site=1)
        c.lock(H, 169000, 169010, 178000, site=0)
        code, out = run(c.text(), "--min-ms", "15")
        self.assertEqual(code, 0, out)
        self.assertIn("lock wait submission at settle +9.000 for 9.000 ms: tid 200 held it (taken at submit) 8.000 ms; "
                      "no recorded holder 1.000 ms (cause unknown)", out)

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

    def test_a_lock_inside_a_wait_is_the_innermost_record(self):
        c = Cap()
        c.lock(T, 141000, 149000, 149010)
        c.group(("BeforePresent", 140000, 0), ("BeforeReady", 150000, 0))
        code, out = run(c.text())
        self.assertEqual(code, 0, out)
        self.assertTrue(bucket(out, "lock wait submission", "18.000"), out)
        self.assertTrue(bucket(out, "wait BeforePresent/enter", "2.000"), out)

    def test_presenter_handoff_and_time_order_fail(self):
        c = Cap()
        for r in c.rows:
            if r[3] == "Present" and r[1] == 61000:
                r[4] = 999
        self.fails(c.text(), "presenter handoff")
        c = Cap()
        c.put("Present", 41000, frame=9)
        self.fails(c.text(), "time not increasing")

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
        self.fails(c.text(after=lose), "open spans in the file")

    def test_rows_after_the_stop_fail(self):
        c = Cap()
        c.put("Submit", 195000, tid=H)
        self.fails(c.text(), "newer")

    def test_stats_mode_prints_the_pilot_numbers(self):
        code, out = run(Cap().text(), "--stats")
        self.assertEqual(code, 0, out)
        self.assertIn("2 drains", out)
        self.assertNotIn("Frame ", out)


if __name__ == "__main__":
    unittest.main()
