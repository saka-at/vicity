"""Run with python -B tools/gate/test_amd_pipelines.py. Uses only synthetic inputs."""
import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("amd_pipelines", Path(__file__).with_name("amd-pipelines.py"))
amd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(amd)

# Known base/quad pair from a logged run. No game data required.
BASE = "40df84eb1f89f5be89249e5bb3a518d5"
QUAD = "d250124de6d329734c89b474806fb7d0"
MESH = "06a8af4c912176a2"
PIXEL = "d36148c34da53e8c"


class Assessment(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.log = self.folder / "vicity.log"
        self.cache = self.folder / "created-pipelines.bin"

    def test_quad_key(self):
        self.assertEqual(amd.quad_key(BASE), QUAD)
        with self.assertRaises(ValueError):
            amd.quad_key("short")

    def test_preload_and_first_miss_are_not_drops(self):
        self.log.write_text(
            f'pipeline: left out pipeline={BASE} reason="AMD driver crash workaround"\n'
            f'pipeline: left out pipeline={QUAD} reason="AMD driver crash workaround"\n'
            f'pipeline: unavailable at first request pipeline={BASE}\n'
            f'pipeline: left out pipeline={"b"*32} reason="named in VICITY_LEAVE_OUT"\n'
        )
        result = amd.inspect_log(self.log)
        self.assertEqual(result["exclusions"], 2)
        self.assertEqual(result["quad_to_base"], {QUAD: BASE})
        self.assertEqual(result["first_unavailable_amd"], [BASE])
        self.assertEqual(result["dropped_pipelines"], {})
        self.assertEqual(result["reported_driver_skips"], 0)

    def test_actual_drops_and_overlapping_rules(self):
        self.log.write_text(
            f'pipeline: a draw or dispatch with a left-out pipeline dropped '
            f'pipeline=\x1b[0m{BASE} shaders=[pixel {PIXEL}, mesh {MESH}] reason="AMD driver"\n'
            'not run by the layer in the last 5.0 s (100 frames), in all: draws 5 '
            '(left out by the AMD crash workaround (VICITY_AMD_LEAVE_OUT) 5)\n'
            'not run by the layer in the last 5.0 s (101 frames), in all: draws 8 '
            '(left out by the AMD crash workaround (VICITY_AMD_LEAVE_OUT) 7, '
            'left out by the AMD glass prepass workaround (VICITY_AMD_GLASS_PREPASS) 1)\n'
        )
        body = struct.pack("<BBQBQB", 2, 7, int(MESH, 16), 1, int(PIXEL, 16), 0)
        self.cache.write_bytes(b"VICPSOS1" + struct.pack("<I", len(body)) + body)
        result = amd.assess([self.log], self.folder)
        run = result["runs"][0]
        self.assertEqual(run["reported_driver_skips"], 12)
        self.assertEqual(run["reported_glass_skips"], 1)
        self.assertEqual(run["matching_stage_recipes"], {BASE: 1})
        self.assertEqual(result["cache"]["flagged_base_recipes"], 1)
        for short in (MESH, PIXEL):
            self.assertEqual(result["shaders"][short]["base_recipes"], 1)
            self.assertEqual(result["shaders"][short]["dropped_ids"], [BASE])

    def test_reject_incomplete_recipe(self):
        self.cache.write_bytes(b"VICPSOS1" + struct.pack("<I", 128) + b"x")
        with self.assertRaisesRegex(ValueError, "truncated"):
            list(amd.recipes(self.folder))


if __name__ == "__main__":
    unittest.main()
