"""CLI tests of the r3 reader on a synthetic capture. Run with python -I tools/test_phonetail3.py."""

import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

MAX = 2**64 - 1
HEADER = ("seq,qpc,hz,event,tid,present,why,queue,fence,target,"
          "completed,graphics,compute,lists,threshold_ms,dropped\n")
T = 100   # presenting thread
H = 200   # another submitter


class Capture:
    """1 tick = 1 us. Frames end at 21, 41, 61, 161 (the 100 ms one) and 181 ms."""

    def __init__(self, threshold=0):
        self.rows, self.seq, self.merged, self.threshold = [], 0, 0, threshold
        self.add("Anchor", 0, seq=MAX, target=1_700_000_000_000, graphics=0, compute=50, lists=1)
        for n, at in enumerate((1000, 21000, 41000, 61000, 161000, 181000), 1):
            self.add("Present", at, frame=n)
        zone = lambda start, end, place, cycles=0, queue=-1: self.add(
            "Zone", end, seq=MAX, fence=start, why=place, done=cycles, queue=queue)
        zone(900, 60990, 255)
        zone(60990, 61100, 22)
        zone(61100, 91100, 255, cycles=5_000_000)
        zone(91100, 91200, 17)
        zone(91200, 101200, 0)
        self.add("LockHold", 101150, tid=H, seq=MAX, fence=90000, why=1, target=1)
        self.add("ZoneShort", 101250, seq=MAX, fence=101200, target=40, graphics=10, why=1, compute=40, lists=3)
        zone(101250, 111250, 14)
        self.add("Ecl", 111200, fence=101300, target=0x1234, graphics=0, lists=8)
        self.add("Submit", 111210, queue=0, target=7, lists=8)
        zone(111250, 140000, 255)
        self.group(("BeforePresent", 140100, 0), ("BeforeReady", 140110, 0))
        self.group(("PresentWait", 140200, 10), ("SubmissionWait", 140210, 10), ("SubmittedLock", 140220, 10),
                   ("Settle", 140230, 10), ("LineLock", 140240, 10), ("RelayWait", 140250, 10),
                   ("LineAgain", 145000, 10), ("Settled", 150150, 10), ("RelayReturn", 150190, 10),
                   ("Wake", 150200, 10))
        self.add("DxgiPresent", 160900, fence=160000)
        self.add("Ecl", 160950, fence=160940, queue=-2, target=10, lists=4)
        zone(140000, 161100, 22)
        zone(161100, 180990, 255)
        zone(180990, 181100, 22)
        self.merged += 40

    def add(self, kind, qpc, tid=T, frame=0, why=0, queue=-1, fence=0, target=0, done=0,
            graphics=0, compute=0, lists=0, seq=None):
        if seq is None:
            seq, self.seq = self.seq, self.seq + 1
        self.rows.append([seq, qpc, 1_000_000, kind, tid, frame, why, queue, fence, target,
                          done, graphics, compute, lists, self.threshold, 0])

    def group(self, *stages):
        for kind, qpc, why in stages:
            self.add(kind, qpc, why=why)

    def text(self, flags=15, merged=None, end=True, cut=False):
        events = self.seq + (self.merged if merged is None else merged)
        body = HEADER + "".join(",".join(map(str, r)) + "\n" for r in self.rows)
        if end:
            body += ",".join(map(str, [MAX, 200000, 1_000_000, "End", 0, 0, 0, -1, 200_000_000,
                                       self.seq + self.merged, events, self.merged, 0, flags,
                                       self.threshold, 0])) + "\n"
        return body[:-1] if cut else body


def run(text, *args):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "phone-tail.csv"
        path.write_text(text, encoding="ascii", newline="\n")
        result = subprocess.run([sys.executable, "-I", str(Path(__file__).with_name("phonetail3.py")),
                                 str(path), *args], text=True, capture_output=True, check=False)
    return result.returncode, result.stdout + result.stderr


class ReaderTests(unittest.TestCase):
    def test_long_frame_is_partitioned_to_the_tick(self):
        code, out = run(Capture().text(), "--baseline", "3")
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete: 22 rows with seq, 40 folded, 62 events", out)
        self.assertIn("Frame 5 tid 100", out)
        self.assertIn("100.0000 ms", out)
        self.assertNotIn("Frame 4 ", out)
        totals = {
            "outside places (title or unplaced engine call)": "58.750",
            "engine Present": "10.190", "engine Lock": "10.000", "wait PresentWait/RelayWait": "9.900",
            "Ecl": "9.900", "DxgiPresent": "0.900", "engine Execute": "0.100", "engine Queue": "0.100",
            "short stages: engine places": "0.040", "short stages: outside places": "0.010",
            "wait BeforePresent/enter": "0.010",
        }
        for label, ms in totals.items():
            self.assertRegex(out, rf"\n    {re.escape(label)}\s+{ms}  ", label)
        self.assertIn("named 41.240 ms (41.2%); unattributed remainder 58.760 ms (58.8%): "
                      "outside places 58.760, unknown 0.000", out)
        self.assertIn("engine Lock +30.200 for 10.000 ms: tid 200 hold taken at settle 9.950 ms", out)
        self.assertRegex(out, r"outside places \(title or unplaced engine call\)\s+wall\s+58\.750\s+cpu\s+5\.000\s+off-cpu\s+53\.750")
        self.assertIn("folded short spans", out)
        self.assertIn("Ecl n=4 0.010 ms", out)
        self.assertIn("against the median of 3 earlier ordinary frames (frame excess 80.000 ms)", out)
        self.assertIn("+  38.750  outside places (title or unplaced engine call)  (ordinary median 20.000)", out)
        self.assertIn("    30.200    10.000  engine Lock", out)
        self.assertIn("Largest unattributed share among these frames: 58.8%", out)

    def test_window_excludes_the_long_frame(self):
        code, out = run(Capture().text(), "--end", "0.15")
        self.assertEqual(code, 0, out)
        self.assertIn("0 over 50.0 ms", out)

    def test_incomplete_captures_fail_loudly(self):
        cases = {
            "no End row": Capture().text(end=False),
            "a producer was still inside": Capture().text(flags=14),
            "row cap": Capture().text(flags=7),
            "accounting": Capture().text(merged=39),
            "is cut": Capture().text(cut=True),
            "VICITY_PHONE_TAIL_MS=1": Capture(threshold=1).text(),
        }
        for reason, text in cases.items():
            code, out = run(text)
            self.assertEqual(code, 2, reason)
            self.assertIn("INCOMPLETE CAPTURE", out, reason)
            self.assertIn(reason, out)
            self.assertNotIn("Frame 5", out, reason)

    def test_loss_fails(self):
        c = Capture()
        c.add("Loss", 50000, target=99)
        code, out = run(c.text())
        self.assertEqual(code, 2)
        self.assertIn("Loss row", out)

    def test_a_wait_left_open_on_the_presenting_thread_fails(self):
        c = Capture()
        c.add("Entry", 150300, why=10)
        code, out = run(c.text())
        self.assertEqual(code, 2, out)
        self.assertIn("never closed", out)
        self.assertIn("open Entry on the presenting thread from qpc 150300", out)

    def test_force_prints_but_still_fails(self):
        code, out = run(Capture().text(flags=13), "--force")
        self.assertEqual(code, 2)
        self.assertIn("lower bound only", out)
        self.assertIn("Frame 5 tid 100", out)


if __name__ == "__main__":
    unittest.main()
