"""Run standalone with python -I or from the Rust writer property test."""

import contextlib
import io
import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import phonetail7 as reader
from test_phonetail5 import Cap, exit_log


def capture():
    # Reuse the r5 test serializer for numbering, summaries and CRC.
    c = Cap(base=False)
    c.rows[0][6] = 7
    return c


def meters(c):
    for frame, at in enumerate((1000, 21000, 41000, 61000, 81000, 101000, 201000), 1):
        c.put("Present", at, frame=frame)


def file(c, **kw):
    arm = kw.pop("arm", 0)
    prefix = kw.pop("prefix", 0)
    presenter = kw.pop("presenter", 100)
    stop = kw.pop("stop", 210000)

    # Match the recorder's call count: from previous meter through the
    # last presenter reservation strictly before this one.
    def telemetry(lines):
        sequences = []
        for line in lines:
            r = reader.Row(line.split(","))
            if r.tid == presenter and r.n:
                sequences.append(r.seq)
                if r.n == 2:
                    sequences.append(r.compute)
        before = prefix
        for i, line in enumerate(lines):
            if ",Present," in line:
                fields = line.split(",")
                at = int(fields[0])
                if fields[13] == "0":
                    fields[13] = str(sum(before <= n < at for n in sequences))
                lines[i] = ",".join(fields)
                before = at
        for i, line in enumerate(lines):
            if ",Clock," in line:
                fields = line.split(",")
                fields[11:13] = ["4", "4"]
                lines[i] = ",".join(fields)
        i = next(i for i, line in enumerate(lines) if ",Stats," in line)
        lines.insert(i, f"{reader.MAX},{arm},1000000,Window,0,0,0,-1,{arm},{prefix},2,3,0,{presenter},0,0,{i},0\n")
        for j in range(i + 1, len(lines)):
            fields = lines[j].split(",")
            fields[16] = str(j)
            lines[j] = ",".join(fields)
    return c.text(stop=stop, closed=kw.pop("closed", stop - 1000), ring=False, after=telemetry, **kw)


def cli(path, *args):
    with contextlib.redirect_stdout(io.StringIO()) as out:
        code = reader.main([str(path), *args])
    return code, out.getvalue()


class Reader(unittest.TestCase):
    def check(self, text, *args, code=0, log=None):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "tail.csv"
            path.write_bytes(text.encode("ascii"))
            if log is not None:
                other = path.with_suffix(".log")
                other.write_text(log)
                args = (*args, "--log", str(other))
            got, out = cli(path, *args)
            self.assertEqual(got, code, out)
            return out

    def test_arm_prefix(self):
        c = capture()
        c.put("Ecl", 990, seq=1, n=2, fence=50, compute=0)
        meters(c)
        self.assertIn("1 open records at arm", self.check(file(c, arm=200, prefix=1)))
        self.check(file(c, arm=200), code=2)
        self.check(file(c, arm=200, prefix=2), code=2)
        self.check(file(c, arm=20, prefix=1), code=2)
        self.check(file(c, arm=200, prefix=1, presenter=101), code=2)

    def test_carried_wait_only(self):
        c = capture()
        c.group(("ValueWait", 1, 10), ("ValueWoke", 300, 10))
        c.group(("Entry", 400, 10), ("UnregisterLock", 800, 10), ("Wake", 900, 10))
        meters(c)
        self.check(file(c), code=2)
        c = capture()
        c.group(("Entry", 400, 10), ("UnregisterLock", 800, 10), ("Wake", 900, 10))
        meters(c)
        self.check(file(c, arm=500, prefix=1))

    def test_costs(self):
        c = capture()
        meters(c)
        c.rows[2][9], c.rows[2][13] = 77, 1
        out = self.check(file(c), "--stats", "--costs")
        self.assertIn("cost frame=2 calls=1 ticks=77", out)
        self.assertIn("Drain CPU total", out)
        c.rows[2][13] = 21
        self.check(file(c), "--stats", code=2)

    def test_gate_requires_both_segments(self):
        c = capture()
        for i in range(73):
            c.put("Present", 1000 + i * 1000000, frame=i + 1, lists=int(i > 0))
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "gate-lines.txt"
            from datetime import datetime, timezone
            def gate(edges):
                names = ["play clock starts at 12 s", "segment phone1 starts", "segment phone1 ends",
                         "segment phone2 starts", "segment phone2 ends"]
                path.write_text("".join(datetime.fromtimestamp(1700000000 + t, timezone.utc)
                                .strftime("%Y-%m-%dT%H:%M:%S.%fZ  INFO gate.ps1: ") + name + "\n"
                                for name, t in zip(names, edges)))
            text = file(c, stop=73000000)
            opts = ("--gate-lines", str(path), "--stats")
            gate([1, 11, 41, 41.1, 71.097])
            for name in ("pre", "phone", "phone1", "phone2"):
                self.check(text, *opts, "--segment", name)
            for edges in ([0, 10, 40, 40.1, 70.1], [2, 12, 42, 42.1, 72.1],
                          [1, 11, 41, 41.1], [1, 11, 41, 41.1, 42]):
                gate(edges)
                self.check(text, *opts, "--segment", "phone1", code=2)

    def test_legacy_failure_does_not_invent_zero_telemetry(self):
        c = capture()
        c.rows[0][6] = 5
        meters(c)
        out = self.check(file(c, flags=19), "--stats", code=2)
        self.assertIn("I/O total and sample count unavailable", out)
        self.assertNotIn("io_total_ms=", out)
        self.assertIn("flags=19", out)

    def test_loss_stats_survive_early_rejection(self):
        c = capture()
        meters(c)
        c.rows[2][15] = 353
        text = file(c, flags=19, skipped=14354, end_edit=lambda r: r.__setitem__(15, 53339))
        out = self.check(text, "--stats", code=2)
        for field in ("UNVERIFIED", "flags=19", "dropped=53339", "skipped=14354", "high_water=40"):
            self.assertIn(field, out)
        self.assertNotIn("verdict:", out)
        self.assertIn("End unavailable", self.check(file(c, end=False), "--stats", code=2))

    def test_incomplete_windows(self):
        for start, end in [(".01", "1000"), ("-.1", ".2"), (".001", ".02"), (".05", ".05")]:
            c = capture()
            meters(c)
            self.check(file(c), "--start", start, "--end", end, code=2)
        c = capture()
        meters(c)
        text = file(c, closed=200999)
        self.check(text, code=2)
        self.check(text, "--end", ".2", code=2)
        self.check(text, "--end", ".1")

    def test_boundary_and_minimum(self):
        for start, count in [("0", 5), (".0199", 4), (".0201", 3)]:
            c = capture()
            c.zone(0, 202000, 14)
            meters(c)
            out = self.check(file(c), "--start", start, "--end", ".2")
            self.assertIn(f"median of {count} earlier", out)
            self.assertIn("verdict: " + ("candidate" if count == 5 else "unresolved"), out)

    def test_boundary_hitch_is_visible(self):
        c = capture()
        meters(c)
        out = self.check(file(c), "--start", ".101", code=2)
        self.assertIn("boundary hitch end", out)
        self.assertIn("verdict: unresolved", out)

    def test_contiguous_catch_all_uses_ticks(self):
        for stop, expected in [(102999, "candidate"), (103000, "unresolved"), (103020, "unresolved")]:
            c = capture()
            meters_times = (1000, 21000, 41000, 61000, 81000, 101000, 201000)
            for i, t in enumerate(meters_times[:-1], 1):
                c.put("Present", t, frame=i)
            # Unknown followed by outside across a label change.
            c.zone(101990, stop, 255)
            c.zone(stop, 202000, 14)
            c.put("Present", 201000, frame=7)
            out = self.check(file(c), "--min-segment-ms", "5")
            self.assertIn(f"longest contiguous catch-all {stop - 101000} ticks", out)
            self.assertIn("verdict: " + expected, out)

    def test_startup_with_intervening_lock(self):
        for entry in (False, True):
            c = capture()
            c.put("SubmissionWait", 1, why=10)
            c.lock(100, 2, 3, None, site=1)
            for i, k in enumerate(("SubmittedLock", "Settle", "LineLock", "Settled"), 4):
                c.put(k, i, why=10)
            c.lock(100, None, None, 8, site=1)
            c.put("RelayReturn", 9, why=10)
            if entry:
                for i, k in enumerate(("RegistryLock", "WaitersLock", "Checked", "UnregisterLock"), 10):
                    c.put(k, i, why=10)
            c.put("Wake", 14, why=10)
            meters(c)
            self.assertIn("quarantined stages", self.check(file(c)))

    def test_bad_prefix(self):
        for kinds in [("Wake", "Failed", "BeforeTimeout"), ("Wake", "Wake"), ("Wake", "BeforeTimeout"), ("BeforeReady", "BeforeTimeout"),
                      ("SubmissionWait", "Settled", "Wake"), ("Checked", "RegistryLock", "Wake")]:
            c = capture()
            for i, k in enumerate(kinds):
                c.put(k, i, why=0 if k.startswith("Before") else 10)
            meters(c)
            self.check(file(c), code=2)

    def test_unrelated_work_ends_startup(self):
        c = capture()
        c.put("Submit", 1, queue=0)
        c.put("Wake", 2, why=10)
        meters(c)
        self.check(file(c), code=2)

    def test_before_present_can_enclose_a_settle_at_startup(self):
        c = capture()
        c.group(("Settle", 1, 4), ("LineLock", 2, 4), ("Settled", 3, 4), ("BeforeReady", 4, 0))
        meters(c)
        self.check(file(c))

    def test_typed_fence_loop(self):
        for stages, code in [
            ("Entry RegistryLock WaitersLock Checked WaitersLock Checked UnregisterLock Wake", 0),
            ("Entry UnregisterLock Checked WaitersLock RegistryLock Wake", 2),
            ("Entry RegistryLock Checked UnregisterLock Failed", 2),
            ("PresentWait RelayReturn Failed", 2),
            ("PresentWait RelayReturn Wake", 0),
        ]:
            c = capture()
            for i, k in enumerate(stages.split()):
                c.put(k, i, why=10)
            meters(c)
            self.check(file(c), code=code)

    def test_lock_credit_and_reversed_ask(self):
        for ask in (90100, 101240):
            c = capture()
            c.put("Present", 1000, frame=1)
            c.lock(300, 90000, 90010, None)
            c.lock(100, 91200, None, None)
            c.lock(300, None, None, 101100)
            c.lock(100, None, 101200, 101240)
            c.lock(100, ask, 101300, 101400)
            c.put("Present", 161000, frame=2)
            out = self.check(file(c), code=2 if ask == 90100 else 0)
            if ask == 90100:
                self.assertIn("Ask before previous Free", out)
            else:
                self.assertIn("tid 300 held it (taken at submit) 9.900 ms", out)
                self.assertIn("no recorded holder 0.100 ms", out)

    def test_log(self):
        c = capture()
        meters(c)
        text = file(c)
        log = (exit_log(text).replace("262144", "1048576").replace("1 folded into 1", "0 folded into 0").replace("2 exact", "0 exact")
               .replace("0.010", "0.005").replace("0.1 ms", "0.0 ms").replace("3 samples", "4 samples")
               .replace("0.001 ms", "0.003 ms").replace("0.002 ms", "0.004 ms"))
        self.check(text, log=log)
        for label in ("40 of", "0 folded", "0 exact", "2 drains", "0.005 ms", "4 samples", "1048576"):
            self.check(text, log=log.replace(label, "20000" + label), code=2)
        self.check(text, log=log.replace("0.003 ms", "0.001 ms"), code=2)
        self.check(text, log=log + log, code=2)

    def test_domains_and_corruption(self):
        for kind, field, value in [("Present", 0, -1), ("Present", 0, 2**48), ("LockAsk", 7, -2),
                                   ("LockTaken", 6, 6), ("LockTaken", 6, 2), ("Wake", 6, 0),
                                   ("LockFree", 9, 2), ("LockAsk", 5, 2**32)]:
            c = capture()
            c.lock(100, 1, 2, 3)
            c.group(("PresentWait", 4, 10), ("RelayReturn", 5, 10), ("Wake", 6, 10))
            meters(c)
            next(r for r in c.rows if r[3] == kind)[field] = value
            self.check(file(c), code=2)
        for kw in [dict(high=-1), dict(flags=23), dict(skipped=1), dict(end=False),
                   dict(crc_edit=lambda row: row.__setitem__(13, 30))]:
            c = capture()
            meters(c)
            self.check(file(c, **kw), code=2)

    def test_backlog_and_jump(self):
        c = capture()
        meters(c)
        self.check(file(c, high=reader.BACKLOG_GATE), code=3)
        c.rows[-1][5] += 1
        self.check(file(c), "--end", ".15", code=3)

    def test_exact_span_pair_and_stamp(self):
        for frame, begin, code in [(1, 1, 0), (1, 0, 2), (2, 1, 2)]:
            c = capture()
            c.put("Present", 1000, frame=1)
            c.put("DxgiPresent", 2000, seq=2, n=2, fence=1999, compute=begin, frame=frame)
            c.put("Present", 100000, frame=2)
            self.check(file(c), code=code)

    def test_no_lossy_rows(self):
        for kind, queue in [("Ecl", -2), ("TitleSleep", -5), ("ZoneShort", -1)]:
            c = capture()
            c.put(kind, 10, queue=queue)
            meters(c)
            self.check(file(c), code=2)


def per_record(frame, parts):
    """Exclusive ticks per chosen interval, keyed by every enclosing
    interval in this frame, including segments spanning meter edges."""
    result = Counter()
    for lo, hi, label, _ in parts:
        parents = tuple((index, item[2]) for index, item in enumerate(frame.items)
                        if item[0] <= lo and item[1] >= hi)
        result[label, parents] += hi - lo
    return result


def snapshot(path):
    """Compare every frame on every thread, including all enclosing records
    and raw counts, plus exact shares and the entire printed analysis."""
    cap = reader.Capture(path)
    assert not cap.errors, cap.errors
    raw = [(r.tid, r.kind, r.seq, r.qpc, r.frame, r.why, r.queue, r.fence, r.target,
            r.done, r.graphics, r.compute, r.lists, r.n)
           for r, *_ in reader.rows(path) if r.kind not in reader.WRITER]
    by_frame = {}
    for tid in {r[0] for r in raw}:
        frames, gaps, _ = reader.frames_of(cap, SimpleNamespace(start=None, end=None))
        assert not gaps
        for f in frames:
            f.tid = tid
        holds = reader.collect(path, cap, tid, frames)
        for f in frames:
            parts = reader.partition(cap, f)
            totals = reader.totals(parts)
            assert sum(totals.values()) == f.end - f.start
            calls = Counter((k, why) for t, k, _, qpc, _, why, *_ in raw if t == tid and f.start < qpc <= f.end)
            locks, failure = reader.lock_lines(cap, f, holds)
            assert not failure, failure
            by_frame[tid, f.number] = (totals, calls, f.items, per_record(f, parts), locks)
    reports = []
    original = reader.report

    def record(cap, frame, holds, controls, *args):
        result = original(cap, frame, holds, controls, *args)
        reports.append((frame.number, [f.number for f in controls], result))
        return result

    with patch.object(reader, "report", record):
        code, out = cli(path)
    assert code == 0 and reports and "verdict:" in out, out
    return raw, by_frame, reports, out[out.index("Presenting thread"):]


def properties(directory):
    for case in range(12):
        zero, fifty, five_hundred = [snapshot(directory / f"{case}-{fold}.csv") for fold in (0, 50, 500)]
        assert zero == fifty == five_hundred, case
        _, frames, reports, out = zero
        if case == 0:
            assert "no recorded holder 10.000 ms" in out and "tid 300 held" not in out
        elif case == 1:
            assert reports[0][1] == [2, 3, 4] and "45.0% of the excess: PsoMake" in out, out
        elif case in (2, 3):
            assert reports[0][1] == [2, 3, 4, 5, 6]
            assert frames[100, 2][0]["Ecl"] == 45 * (49 if case == 2 else 51)
            assert frames[100, 7][0]["Ecl"] == 41000
            assert ("48.5%" if case == 2 else "48.4%") + " of the excess: Ecl" in out, out
            assert "verdict: unresolved" in out


if __name__ == "__main__":
    if sys.argv[1:2] == ["--property"]:
        properties(Path(sys.argv[2]))
    else:
        unittest.main()
