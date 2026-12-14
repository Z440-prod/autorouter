import os
from pathlib import Path
import tempfile
import unittest

from autorouter import updater


class BuildRetention(unittest.TestCase):
    def test_build_output_and_old_marked_candidates_are_removed(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            (root / "targets/rust-v9.9.9/debug").mkdir(parents=True)
            updater.prune_build(root / "targets", "rust-v9.9.9")
            self.assertFalse((root / "targets/rust-v9.9.9").exists())
            (root / "candidate.unmarked").mkdir()
            for age, label in enumerate(("new", "mid", "old", "oldest")):
                marker = root / f"candidate.{label}" / updater.RETENTION
                marker.parent.mkdir()
                marker.touch()
                os.utime(marker, (1000 - age, 1000 - age))
            updater.prune_candidates(root)
            self.assertEqual(sorted(p.name for p in root.glob("candidate.*")),
                             ["candidate.mid", "candidate.new", "candidate.unmarked"])


if __name__ == "__main__":
    unittest.main()
