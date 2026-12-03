"""Information integrity: partial data is always declared and recoverable; stale content is never served."""
import os
from pathlib import Path
import tempfile
import time
import unittest

from autorouter import fusion_agent as fa, fusion_cli, fusion_mcp, fusion_workspace, integrity, memory


def bench(files, directory):
    b = fa.Workbench.__new__(fa.Workbench)
    b.overlay, b.seen, b.directory = {fa.MAIN: {}}, {}, Path(directory)
    b.project = lambda repo: None
    b.paths = lambda repo, prefix="": sorted(files)
    b.blobs = lambda project, names: {n: files[n].encode() for n in names}
    b.text = lambda repo, path: files[path]
    return b


class IntegrityTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)

    def test_search_counts_every_match_in_every_file(self):  # 750 matches in 30 files must not become 393 in 16
        files = {f"m{i:02}.py": "def handler(): pass\n" * 25 for i in range(30)}
        out = bench(files, self.dir).t_search("def ")
        self.assertIn("showing 80 of 750 matching lines", out)

    def test_search_covers_large_files_and_files_past_3000(self):
        large = bench({"big.py": "x\n" * fa.MAX_SOURCE + "NEEDLE\n"}, self.dir).t_search("NEEDLE")
        self.assertIn("big.py:", large)
        files = {f"f{i:05}.py": "x" for i in range(3100)} | {"z.py": "NEEDLE"}
        self.assertIn("z.py:1: NEEDLE", bench(files, self.dir).t_search("NEEDLE"))

    def test_binary_files_are_reported_as_unsearched(self):
        out = bench({"a.bin": "\0NEEDLE"}, self.dir).t_search("NEEDLE")
        self.assertIn("not searched: 1 binary", out)

    def test_withheld_paths_are_reported_not_silently_skipped(self):
        b = bench({}, self.dir)
        b.project = lambda repo: type("P", (), {"entries": {".env": ("100644", "blob", "x")}})()
        out = b.t_search("TOKEN")
        self.assertIn("not searched: 1 files withheld", out)
        self.assertNotEqual(out.splitlines()[0], "No matches")

    def test_long_lines_are_declared(self):
        b = bench({"m.js": "NEEDLE " + "a" * 30000 + "TAIL"}, self.dir)
        self.assertIn("200 of ", b.t_search("NEEDLE"))
        out = fa.clip(b.t_read_file("m.js"), directory=self.dir)
        self.assertIn("[PARTIAL:", out)

    def test_truncation_keeps_errors_and_recovers_the_original_exactly(self):
        text = "ok héllo 漢字\n" * 150_000 + "error[E0308]: mismatched types\n" + "ok\n" * 150_000
        out = integrity.excerpt(text, 8000, self.dir)
        self.assertLess(len(out), 12_000)
        self.assertIn("error[E0308]", out)
        self.assertIn(integrity.digest(text), out)
        self.assertIn(f"of {len(text)} characters omitted", out)
        self.assertEqual(integrity.load(self.dir, integrity.digest(text)), text)
        self.assertEqual((self.dir / "artifacts" / (integrity.digest(text) + ".txt")).stat().st_mode & 0o077
                         if os.name == "posix" else 0, 0)

    def test_paging_an_artifact_reassembles_it(self):
        text = "".join(f"line {i}\n" for i in range(5000))
        b = bench({}, self.dir)
        b.output_limit = 8000
        name, offset, parts = integrity.save(self.dir, text), 0, []
        while offset < len(text):
            part = b.t_read_output(name, offset).rsplit("\n[characters ", 1)[0]
            parts.append(part)
            offset += len(part)
        self.assertEqual("".join(parts), text)

    def test_tampered_or_unknown_artifacts_are_refused(self):
        name = integrity.save(self.dir, "evidence")
        (self.dir / "artifacts" / (name + ".txt")).write_text("changed")
        for bad in (name, "../secret", "0" * 64):
            with self.assertRaises(ValueError):
                integrity.load(self.dir, bad)

    def test_credentials_are_redacted_before_they_are_stored(self):
        text = "password = 'hunter2hunter2hunter2'\n" + "x\n" * 20000
        fa.clip(text, 2000, self.dir)
        stored = "".join(p.read_text() for p in (self.dir / "artifacts").iterdir())
        self.assertNotIn("hunter2", stored)

    def test_dropped_list_items_are_declared(self):
        out = integrity.bounded([f"finding {i}" for i in range(80)], 64, 2000, self.dir)
        self.assertIn("16 of 80 items omitted", out[-1])

    def test_mcp_pages_declare_and_complete_a_large_file(self):
        text = "x" * 40_000 + "TAIL"
        piece, joined, offset = fusion_mcp.page(text, 0, 16_000), "", 0
        self.assertTrue(piece["truncated"])
        while True:
            piece = fusion_mcp.page(text, offset, 16_000)
            joined += piece["text"]
            if "next_offset" not in piece:
                break
            offset = piece["next_offset"]
        self.assertEqual(joined, text)
        self.assertIn("PARTIAL", fusion_mcp.compact(text, 600))

    def test_truncated_view_cannot_be_written_back(self):
        b = bench({}, self.dir)
        b.repos, b.persist = {fa.MAIN: type("P", (), {"entries": {}})()}, False
        for view in (integrity.excerpt("a" * 20000, 8000), fusion_mcp.compact("a" * 20000, 600)):
            with self.assertRaisesRegex(ValueError, "PARTIAL"):
                b.put(fa.MAIN, "m.py", view)

    def test_changed_content_is_served_even_with_same_size_and_mtime(self):
        files = {"a.py": "old = 1"}
        b = bench(files, self.dir)
        b.t_read_file("a.py")
        files["a.py"] = "new = 2"
        self.assertIn("new = 2", b.t_read_file("a.py"))
        note = self.dir / "n.md"
        note.write_text("AAAA")
        before = note.stat()
        stamp = memory.version(before)
        time.sleep(0.05)
        replacement = self.dir / "n.new"
        replacement.write_text("BBBB")
        os.utime(replacement, ns=(before.st_atime_ns, before.st_mtime_ns))
        os.replace(replacement, note)
        self.assertNotEqual(stamp, memory.version(note.stat()))

    def test_snapshot_secret_scan_covers_large_files(self):
        path = self.dir / "big.txt"
        path.write_text("a\n" * 1_500_000 + "password = 'hunter2hunter2hunter2'\n")
        self.assertTrue(fusion_workspace.file_has_secret(path))
        path.write_text("a" * 999_990 + "\npassword = 'hunter2hunter2hunter2'\n")  # across a window boundary
        self.assertTrue(fusion_workspace.file_has_secret(path))

    def test_handoffs_waiting_in_another_workspace_are_reported(self):
        os.environ["XDG_STATE_HOME"], old = str(self.dir / "state"), os.environ.get("XDG_STATE_HOME")
        self.addCleanup(lambda: os.environ.__setitem__("XDG_STATE_HOME", old) if old
                        else os.environ.pop("XDG_STATE_HOME"))
        project, other = self.dir / "project", self.dir / "other"
        project.mkdir(), other.mkdir()
        store = fusion_cli.directory_store(project)
        assignments = fusion_mcp.Assignments(store)
        assignments.assign({"id": "a" * 24, "nodes": {"n": {"status": "pending"}}}, "n")
        store.db.close()
        found = fusion_mcp.waiting_elsewhere(other, "anthropic")
        self.assertEqual(found, [{"workspace": str(project), "awaiting": 1}])
        self.assertEqual(fusion_mcp.waiting_elsewhere(project, "anthropic"), [])


if __name__ == "__main__":
    unittest.main()
