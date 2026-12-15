"""Faster paths must return exactly what the slow ones did."""
import random
import re
import tempfile
import unittest
from pathlib import Path
import subprocess

from autorouter import fusion_agent, memory, repo_index
from autorouter.fusion_git import Project, ref

SECRETS = ["-----BEGIN RSA PRIVATE KEY-----", "sk-" + "A1" * 10, "ghp_" + "a" * 36, "gho_" + "b" * 36,
           "ghu_" + "c" * 36, "ghs_" + "d" * 36, "ghr_" + "e" * 36, "github_pat_" + "f" * 40, "AKIA" + "Q" * 16,
           "ASIA" + "Z" * 16, "eyJ" + "a" * 20 + "." + "b" * 20 + "." + "c" * 20, "api_key = 1", "API-KEY: x",
           "ApiKey=x", "access_token: y", "Access-Token=y", "accesstoken = y", "  PASSWORD = z", "secret: s",
           "\n\n   Secret =", "\u017fecret = long s", "ap\u0130_key = dotted i", "api_\u212aey = kelvin"]
NOISE = ["", "x", " ", "\n", "def f():", "key", "token", "gh", "sk", "pass", "word", "é", "# comment ", "="]


class HasSecretParity(unittest.TestCase):
    def test_same_verdict_as_the_full_pattern(self):
        rng = random.Random(1)
        matched = 0
        for case in range(6000):
            pieces = [rng.choice(NOISE) for _ in range(rng.randrange(8))]
            if case % 2:
                sample = rng.choice(SECRETS)
                if case % 6 == 1:
                    sample = sample[:rng.randrange(len(sample))]  # near misses
                pieces.insert(rng.randrange(len(pieces) + 1), rng.choice(["", "\n"]) + sample)
            text = "".join(pieces)
            expected = memory.SECRET.search(text) is not None
            matched += expected
            self.assertEqual(memory.has_secret(text), expected, repr(text))
        self.assertGreater(matched, 1000)
        for sample in SECRETS[:20]:
            self.assertTrue(memory.has_secret("x\n" + sample), sample)


class IndexParity(unittest.TestCase):
    def test_cached_splitting_matches_the_original_definition(self):
        def original(text):
            out = []
            for w in repo_index.WORD.findall(text):
                out.extend(p.lower() for p in re.findall(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+", w) if len(p) > 2)
                out.append(w.lower())
            return [w for w in out if w not in repo_index.STOP]
        text = "parseHTTPResponse parse_http self.value2 ABCdef the The def x1 parseHTTPResponse " * 3
        self.assertEqual(repo_index.words(text), original(text))
        freq = {}
        for w in original(text):
            freq[w] = freq.get(w, 0) + 1
        expected = sorted(freq.items(), key=lambda kv: -kv[1])[:60]
        self.assertEqual(list(repo_index.entry_for("a.py", text)["terms"].items()), expected)

    def test_batched_build_reads_exact_content_and_reports_omissions(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            files = {"a.py": "def alpha(): pass\n", "empty.py": "", "uni.md": "héllo wörld\n",
                     "bin.py": "\0binary", "secret.py": "password = x\n", "big.py": "x = 1\n" * 80_000,
                     "after.py": "def omega(): pass\n"}
            for name, text in files.items():
                (root / name).write_text(text)
            git = ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
            for argv in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "i"]):
                subprocess.run([*git, *argv], check=True)
            project = Project(root, ref(root))
            index = repo_index.build(project)
            self.assertEqual(sorted(index["files"]), ["a.py", "after.py", "empty.py", "uni.md"])
            self.assertEqual(index["files"]["after.py"]["symbols"], ["omega"])
            self.assertEqual(index["omitted_files"], 0)
            limit, repo_index.MAX_FILES = repo_index.MAX_FILES, 2
            try:
                self.assertEqual(repo_index.build(project)["omitted_files"], 5)
            finally:
                repo_index.MAX_FILES = limit



class SmallRepositoryTests(unittest.TestCase):
    def bench(self, files):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name) / "r"
        root.mkdir()
        for name, text in files.items():
            (root / name).write_text(text)
        git = ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        for argv in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "i"]):
            subprocess.run([*git, *argv], check=True)
        return fusion_agent.Workbench({"main": Project(root, ref(root))}, Path(temporary.name), persist=False)

    def test_all_or_nothing(self):
        files = {"calc.py": "def add(a, b):\n    return a - b\n", "t.py": "x = 1\n"}
        self.assertEqual(self.bench(files).small_sources(), {"main": files})
        for extra in ({"big.py": "x" * 13_000}, {".env": "A=1"}, {"s.py": "password = x\n"},
                      {f"f{i}.py": "" for i in range(41)}):
            self.assertIsNone(self.bench({**files, **extra}).small_sources(), list(extra)[:1])

if __name__ == "__main__":
    unittest.main()
