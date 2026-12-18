"""Reproductions of the r3 review findings against the r3 reader (tools/phonetail3.py).

Each test builds an r3 capture that the review described and asserts that the
r3 reader gets it WRONG (accepts missing data, names a lock owner by
inference, names folded time, joins frames). The tests pass while the defect
exists; they document why r4 (tools/phonetail4.py) changed the format.
Run with python -I tools/test_phonetail3_review.py.
"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_phonetail3 as r3  # noqa: E402

T, H = r3.T, r3.H
MAX = r3.MAX


def drop_kinds(text, kinds):
    lines = text.splitlines(keepends=True)
    return "".join(l for l in lines if l.split(",")[3:4] and l.split(",")[3] not in kinds or l.startswith("seq,"))


class FindingReproductions(unittest.TestCase):
    def test_f1_deleting_every_folded_zone_row_still_reads_complete(self):
        # Zone and ZoneShort rows carry seq u64::MAX: nothing in the file counts them.
        code, out = r3.run(drop_kinds(r3.Capture().text(), {"Zone", "ZoneShort"}))
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete", out)

    def test_f1_orphan_pairs_and_unrelated_closer_read_complete(self):
        c = r3.Capture()
        c.add("CardBegin", 50000, queue=0, target=5)        # no CardEnd
        c.add("LockFree", 50010, tid=H, why=0)              # no LockTaken
        c.add("Entry", 50020, tid=H, why=10)                # closed by an unrelated closer
        c.add("BeforeReady", 50030, tid=H)
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete", out)

    def test_f2_two_short_holds_around_a_wait_name_an_owner(self):
        c = r3.Capture()
        c.rows = [r for r in c.rows if r[3] != "LockHold"]
        # Two 30 us holds at 91000 and 101270 summed into one SUM row:
        # neither overlaps the 10 ms Lock wait 91200..101200.
        c.add("LockHold", 101300, tid=300, seq=MAX, queue=-2, fence=91000, why=0, target=60, lists=2)
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("tid 300 sum of short holds taken at submit 10.000 ms", out)

    def test_f2_standalone_submission_wait_loses_its_holder(self):
        c = r3.Capture()
        c.add("SubmissionWait", 170000, why=4)
        c.add("SubmittedLock", 179000, why=4)
        c.add("LockHold", 178000, tid=H, seq=MAX, fence=169000, why=1)
        code, out = r3.run(c.text(), "--min-ms", "15")
        self.assertEqual(code, 0, out)
        self.assertIn("wait SubmissionWait/enter", out)
        frame6 = out.split("Frame 6 ")[1]
        self.assertIn("lock waits on this thread and the recorded holders:\n    none over 0.05 ms", frame6)
        self.assertNotIn("hold taken at settle 9.000", frame6)

    def test_f3_a_sleep_loop_envelope_is_named_title_sleep(self):
        c = r3.Capture()
        # 20 ms loop, 0.5 ms inside Sleep (graphics), 40 calls.
        c.add("TitleSleep", 135000, seq=MAX, fence=115000, target=7, graphics=500, lists=40)
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertRegex(out, r"\n    TitleSleep\s+20\.000  ")

    def test_f3_folded_run_is_split_by_share(self):
        code, out = r3.run(r3.Capture().text())
        self.assertEqual(code, 0, out)
        self.assertIn("short stages: outside places", out)
        self.assertIn("short stages: engine places", out)

    def test_f4_fixed_priority_hides_a_lock_inside_a_wait(self):
        c = r3.Capture()
        c.rows = [r for r in c.rows if not (r[3] == "Zone" and r[8] == 111250)]
        for start, end, place in ((111250, 122000, 255), (122000, 132000, 0), (132000, 140000, 255)):
            c.add("Zone", end, seq=MAX, fence=start, why=place)
        c.group(("BeforePresent", 120000, 0), ("BeforeReady", 135000, 0))
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertRegex(out, r"\n    wait BeforePresent/enter\s+15\.010  ")
        self.assertRegex(out, r"\n    engine Lock\s+10\.000  ")   # the second 10 ms Lock vanished

    def test_f4_one_moved_meter_joins_two_frames(self):
        c = r3.Capture()
        for r in c.rows:
            if r[3] == "Present" and r[1] == 61000:
                r[4] = 999
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("120.0000 ms", out)

    def test_f4_duplicate_meter_qpc_passes(self):
        c = r3.Capture()
        c.add("Present", 41000, frame=9)
        code, out = r3.run(c.text())
        self.assertEqual(code, 0, out)
        self.assertIn("Capture complete", out)


if __name__ == "__main__":
    unittest.main()
