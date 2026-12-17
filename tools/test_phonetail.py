"""CLI regression tests. Run with python -I tools/test_phonetail.py."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class ReaderTests(unittest.TestCase):
    def setUp(self):
        self.rows = []
        self.add("Anchor", 0, target=1700000000000)
        self.add("Present", 100, frame=1)

    def add(self, kind, tick, tid=7, frame=1, why=0, queue=-1, fence=0,
            target=0, done=0, graphics=0, compute=0, lists=0, lost=0):
        self.rows.append([len(self.rows), tick, 1000, kind, tid, frame, why, queue,
                          fence, target, done, graphics, compute, lists, 0, lost])

    def read(self, *args, threshold=0, tail="", ok=True):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "phone-tail.csv"
            with path.open("w", encoding="ascii") as out:
                out.write("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
                          "completed,graphics,compute,lists,threshold_ms,dropped\n")
                for row in self.rows:
                    row[14] = threshold
                    out.write(",".join(map(str, row)) + "\n")
                out.write(tail)
            result = subprocess.run(
                [sys.executable, "-I", str(Path(__file__).with_name("phonetail.py")), path, *args],
                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0 if ok else 2, result.stderr)
        return result.stdout + result.stderr

    def test_normal_split_and_window(self):
        self.add("RelayThread", 101, tid=3)
        self.add("Submit", 102, tid=4, queue=1, target=5)
        self.add("CardBegin", 104, tid=3, queue=1, target=5)
        self.add("CardEnd", 130, tid=3, queue=1, target=5)
        self.add("Observed", 131, tid=3, compute=5)
        self.add("LandBegin", 132, tid=3)
        self.add("Publish", 136, tid=3, queue=1, fence=9, target=11, compute=5)
        self.add("LandEnd", 138, tid=3)
        self.add("Entry", 110, why=10, fence=9, target=10, done=8)
        for t, kind in enumerate(("SubmissionWait", "SubmittedLock", "Settle",
                                  "LineLock", "RelayWait"), 111):
            self.add(kind, t, why=10)
        self.add("Settled", 139, why=10)
        self.add("Wake", 150, why=10)
        self.add("Present", 200, frame=2)
        self.add("Present", 500, frame=3)
        out = self.read("--start", "0.05", "--end", "0.1")
        for text in ("Frame #2", "first Present unix_ms=1700000000100.000",
                     "Present-thread coverage 40.000 ms (40.0%)", "3 (vicity-relay)",
                     "CardBegin->CardEnd q1 target=5", "LandBegin->LandEnd",
                     "first relay observation->publication=5.000", "publication->wake=14.000"):
            self.assertIn(text, out)
        self.assertNotIn("Frame #3", out)
        self.assertNotIn("stayed blocked", out)

    def test_nested_and_concurrent_union_clipped_and_registration_excluded(self):
        self.add("Settle", 110, why=4)
        self.add("LineLock", 115, why=4)
        self.add("Settled", 130, why=4)
        self.add("BeforePresent", 90)
        self.add("BeforeReady", 140)
        self.add("EventRegister", 140, why=10)
        self.add("EventArmed", 150, why=10)
        self.add("LandWrite", 180, tid=3, fence=16, lists=8)
        self.add("ValueWait", 170, why=10, fence=16, lists=50)
        self.add("ValueFailed", 220, why=10)
        self.add("PresentWait", 120, tid=8, why=10)
        self.add("Wake", 160, tid=8, why=10)
        self.add("Present", 200, frame=2)
        out = self.read()
        for text in ("Present-thread coverage 70.000 ms (70.0%)", "any-thread coverage 90.000 ms",
                     "Settle -> Settled tid=7 why=4", "LandWrite", "registration only"):
            self.assertIn(text, out)

    def test_loss_invalidates_stale_bracket_even_with_late_marker(self):
        self.add("Entry", 101, why=10)
        self.add("Wake", 999, why=10)
        self.add("Loss", 1000, lost=2)
        self.add("Present", 200, frame=2, lost=2)
        out = self.read()
        self.assertTrue(out.startswith("Loss rows=1 dropped=2"))
        self.assertIn("coverage unknown", out)
        self.assertNotIn("duration=", out)

    def test_limit_with_partial_bracket(self):
        self.add("Present", 200, frame=2)
        self.add("Entry", 150, why=10)
        self.add("Limit", 201)
        out = self.read()
        self.assertIn("Limit=seq=", out.splitlines()[0])
        self.assertIn("partial", out)
        self.assertIn("incomplete or mismatched", out)

    def test_cut_last_row(self):
        self.add("Present", 200, frame=2)
        for tail in ("3,201,10", "3,201,10\n", "3,201,1000,Publish,7,2,0,-1,8,2,1,0,0,0,0,1"):
            out = self.read(tail=tail)
            self.assertIn("cut final row", out)
            self.assertIn("Frame #2", out)

    def test_reject_bad_interior_row(self):
        self.assertIn("incomplete row", self.read(tail="3,201\n4,202\n", ok=False))

    def test_threshold_and_loading_warning(self):
        self.add("Present", 200, frame=2)
        out = self.read(threshold=20)
        self.assertIn("threshold 20 ms, Present-thread coverage 0.000 ms (0.0%)", out)
        self.assertIn("including loading frames", out)
        self.assertIn("--start and --end", out)

    def test_early_publish_is_not_joined(self):
        self.add("Publish", 109, fence=9, target=10)
        self.add("Entry", 110, why=10, fence=9, target=10)
        self.add("Wake", 150, why=10)
        self.add("Present", 200, frame=2)
        self.assertIn("possible read-to-stamp race", self.read())


if __name__ == "__main__":
    unittest.main()
