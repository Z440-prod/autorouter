"""Matched development tasks. Each task: broken or incomplete repo, public prompt, independent oracle, reference fix.

The reference fix exists only to prove the oracle can pass and the starting repo fails it. Offline runs never
measure model intelligence. `scoring: external` marks tasks whose toolchain is absent from the verifier sandbox."""

T = []


def task(name, category, lang, files, prompt, oracle, owned, reference, *, scoring="sandbox", verify=None):
    T.append(dict(name=name, category=category, lang=lang, files=files, prompt=prompt, oracle=oracle,
                  owned=owned, reference=reference, scoring=scoring,
                  verify=verify or ["python3", "-m", "unittest", "-q", next(iter(oracle))[:-3]]))


def py(test_body, imports):
    return {"test_oracle.py": f"import unittest\n{imports}\nclass T(unittest.TestCase):\n{test_body}\n"}


# --- debugging ---
task("dbg-off-by-one", "debugging", "python", {"window.py": "def window(xs, n):\n    return [xs[i:i+n] for i in range(len(xs) - n)]\n"},
     "window(xs, n) must return every contiguous slice of length n. It misses the last one.",
     py("    def test(self):\n        self.assertEqual(window([1,2,3,4],2), [[1,2],[2,3],[3,4]])\n        self.assertEqual(window([1],2), [])", "from window import window"),
     ["window.py"], {"window.py": "def window(xs, n):\n    return [xs[i:i+n] for i in range(len(xs) - n + 1)]\n"})
task("dbg-mutable-default", "debugging", "python", {"bag.py": "def add(item, bag=[]):\n    bag.append(item)\n    return bag\n"},
     "Repeated calls to add(item) without a bag must not share state.",
     py("    def test(self):\n        self.assertEqual(add(1), [1])\n        self.assertEqual(add(2), [2])", "from bag import add"),
     ["bag.py"], {"bag.py": "def add(item, bag=None):\n    bag = [] if bag is None else bag\n    bag.append(item)\n    return bag\n"})
task("dbg-integer-division", "debugging", "python", {"stats.py": "def mean(xs):\n    return sum(xs) // len(xs)\n"},
     "mean must return the arithmetic mean as a float.",
     py("    def test(self):\n        self.assertEqual(mean([1,2]), 1.5)\n        self.assertEqual(mean([4]), 4)", "from stats import mean"),
     ["stats.py"], {"stats.py": "def mean(xs):\n    return sum(xs) / len(xs)\n"})
task("dbg-stable-sort", "debugging", "python", {"rank.py": "def rank(rows):\n    return sorted(rows, key=lambda r: (r[1], r[0]), reverse=True)\n"},
     "rank sorts (name, score) rows by score descending; ties keep original input order.",
     py("    def test(self):\n        self.assertEqual(rank([('a',1),('b',1),('c',2)]), [('c',2),('a',1),('b',1)])", "from rank import rank"),
     ["rank.py"], {"rank.py": "def rank(rows):\n    return sorted(rows, key=lambda r: -r[1])\n"})
task("dbg-cross-file", "debugging", "python",
     {"units.py": "RATE = 1000\n", "convert.py": "from units import RATE\n\ndef km_to_m(km):\n    return km * RATE / 10\n"},
     "km_to_m returns wrong values. Fix the defect wherever it lives.",
     py("    def test(self):\n        self.assertEqual(km_to_m(2), 2000)", "from convert import km_to_m"),
     ["convert.py", "units.py"], {"convert.py": "from units import RATE\n\ndef km_to_m(km):\n    return km * RATE\n"})

# --- feature implementation ---
task("feat-slugify", "feature", "python", {"slug.py": "def slugify(text):\n    raise NotImplementedError\n"},
     "Implement slugify: lowercase ASCII words joined by single hyphens, punctuation dropped, no leading or trailing hyphen.",
     py("    def test(self):\n        self.assertEqual(slugify('Hello,  World!'), 'hello-world')\n        self.assertEqual(slugify('--A_b--'), 'a-b')", "from slug import slugify"),
     ["slug.py"], {"slug.py": "import re\n\ndef slugify(text):\n    return '-'.join(re.findall(r'[a-z0-9]+', text.lower()))\n"})
task("feat-lru", "feature", "python", {"lru.py": "class LRU:\n    def __init__(self, size):\n        raise NotImplementedError\n"},
     "Implement LRU(size) with get(key, default=None) and put(key, value) evicting the least recently used entry.",
     py("    def test(self):\n        c = LRU(2); c.put(1,1); c.put(2,2); c.get(1); c.put(3,3)\n        self.assertEqual((c.get(2), c.get(1), c.get(3)), (None, 1, 3))", "from lru import LRU"),
     ["lru.py"], {"lru.py": "from collections import OrderedDict\n\nclass LRU:\n    def __init__(self, size):\n        self.size, self.d = size, OrderedDict()\n    def get(self, key, default=None):\n        if key not in self.d:\n            return default\n        self.d.move_to_end(key)\n        return self.d[key]\n    def put(self, key, value):\n        self.d[key] = value\n        self.d.move_to_end(key)\n        if len(self.d) > self.size:\n            self.d.popitem(last=False)\n"})
task("feat-cli-flag", "feature", "python",
     {"tool.py": "import sys\n\ndef main(argv):\n    return ' '.join(argv)\n"},
     "Add a --upper flag to main(argv): when present it is removed from the arguments and the result is uppercased.",
     py("    def test(self):\n        self.assertEqual(main(['a','--upper','b']), 'A B')\n        self.assertEqual(main(['a']), 'a')", "from tool import main"),
     ["tool.py"], {"tool.py": "import sys\n\ndef main(argv):\n    up = '--upper' in argv\n    out = ' '.join(a for a in argv if a != '--upper')\n    return out.upper() if up else out\n"})
task("feat-two-file", "feature", "python",
     {"store.py": "DATA = {}\n", "api.py": "from store import DATA\n"},
     "Add set_value(k, v) and get_value(k) in api.py. get_value of a missing key raises KeyError. Values live in store.DATA.",
     py("    def test(self):\n        api.set_value('a', 1)\n        self.assertEqual(api.get_value('a'), 1)\n        self.assertEqual(store.DATA['a'], 1)\n        with self.assertRaises(KeyError):\n            api.get_value('z')", "import api, store"),
     ["api.py"], {"api.py": "from store import DATA\n\ndef set_value(k, v):\n    DATA[k] = v\n\ndef get_value(k):\n    return DATA[k]\n"})
task("feat-retry", "feature", "python", {"retry.py": "def retry(fn, attempts):\n    raise NotImplementedError\n"},
     "retry(fn, attempts) calls fn until it returns, re-raising the last exception after `attempts` failures.",
     py("    def test(self):\n        n = []\n        def f():\n            n.append(1)\n            if len(n) < 3: raise ValueError\n            return 'ok'\n        self.assertEqual(retry(f, 3), 'ok')\n        with self.assertRaises(ValueError):\n            retry(lambda: (_ for _ in ()).throw(ValueError()), 2)", "from retry import retry"),
     ["retry.py"], {"retry.py": "def retry(fn, attempts):\n    for i in range(attempts):\n        try:\n            return fn()\n        except Exception:\n            if i == attempts - 1:\n                raise\n"})

# --- refactoring (behaviour preserved, structure checked) ---
task("ref-extract-function", "refactoring", "python",
     {"price.py": "def total(items):\n    t = 0\n    for p, q in items:\n        t += p * q\n    t = t * 1.2\n    return round(t, 2)\n"},
     "Refactor price.py: extract a function subtotal(items) returning the untaxed sum; total must keep its behaviour.",
     py("    def test(self):\n        self.assertEqual(price.subtotal([(2,3)]), 6)\n        self.assertEqual(price.total([(2,3)]), 7.2)", "import price"),
     ["price.py"], {"price.py": "def subtotal(items):\n    return sum(p * q for p, q in items)\n\ndef total(items):\n    return round(subtotal(items) * 1.2, 2)\n"})
task("ref-dedupe", "refactoring", "python",
     {"fmt.py": "def a(x):\n    return '<' + str(x).strip() + '>'\n\ndef b(x):\n    return '<' + str(x).strip() + '>'\n"},
     "Remove the duplicated body in fmt.py: keep a and b as public names with identical behaviour, but only one may contain the formatting expression.",
     py("    def test(self):\n        import inspect\n        self.assertEqual((fmt.a(' x '), fmt.b(1)), ('<x>', '<1>'))\n        self.assertEqual(inspect.getsource(fmt).count(\"'<'\"), 1)", "import fmt"),
     ["fmt.py"], {"fmt.py": "def a(x):\n    return '<' + str(x).strip() + '>'\n\nb = a\n"})
task("ref-class-to-dataclass", "refactoring", "python",
     {"pt.py": "class Pt:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n"},
     "Convert Pt to a frozen dataclass with equality and repr.",
     py("    def test(self):\n        p = Pt(1, 2)\n        self.assertEqual(p, Pt(1, 2))\n        with self.assertRaises(Exception):\n            p.x = 3\n        self.assertIn('x=1', repr(p))", "from pt import Pt"),
     ["pt.py"], {"pt.py": "from dataclasses import dataclass\n\n@dataclass(frozen=True)\nclass Pt:\n    x: int\n    y: int\n"})

# --- repository comprehension ---
_big = "".join(f"def helper_{i}(x):\n    return x + {i}\n\n" for i in range(60))
task("cmp-find-rate", "comprehension", "python",
     {"util.py": _big, "billing.py": "from util import helper_7\nLATE_FEE_PERCENT = 12\n\ndef late(x):\n    return helper_7(x) * LATE_FEE_PERCENT / 100\n", "answer.py": "FEE = None\n"},
     "Set FEE in answer.py to the late fee percentage the billing code applies. Change only answer.py.",
     py("    def test(self):\n        self.assertEqual(answer.FEE, 12)", "import answer"),
     ["answer.py"], {"answer.py": "FEE = 12\n"})
task("cmp-call-chain", "comprehension", "python",
     {"a.py": "from b import f\ndef start():\n    return f()\n", "b.py": "from c import g\ndef f():\n    return g()\n", "c.py": "def g():\n    return 'leaf-42'\n", "answer.py": "VALUE = None\n"},
     "Set VALUE in answer.py to the string start() returns. Change only answer.py.",
     py("    def test(self):\n        self.assertEqual(answer.VALUE, 'leaf-42')", "import answer"),
     ["answer.py"], {"answer.py": "VALUE = 'leaf-42'\n"})
task("cmp-config-source", "comprehension", "python",
     {"cfg.py": "import os\nDEFAULTS = {'port': 8080}\ndef port():\n    return int(os.environ.get('SVC_PORT', DEFAULTS['port']))\n", "answer.py": "ENV_VAR = None\nDEFAULT = None\n"},
     "Set ENV_VAR to the environment variable that overrides the port and DEFAULT to the default port. Change only answer.py.",
     py("    def test(self):\n        self.assertEqual((answer.ENV_VAR, answer.DEFAULT), ('SVC_PORT', 8080))", "import answer"),
     ["answer.py"], {"answer.py": "ENV_VAR = 'SVC_PORT'\nDEFAULT = 8080\n"})

# --- documentation ---
task("doc-docstrings", "documentation", "python",
     {"calc.py": "def add(a, b):\n    return a + b\n\ndef div(a, b):\n    return a / b\n"},
     "Add a docstring to every public function in calc.py. The div docstring must mention ZeroDivisionError. Do not change behaviour.",
     py("    def test(self):\n        self.assertTrue(calc.add.__doc__ and calc.div.__doc__)\n        self.assertIn('ZeroDivisionError', calc.div.__doc__)\n        self.assertEqual((calc.add(1,2), calc.div(4,2)), (3, 2))", "import calc"),
     ["calc.py"], {"calc.py": "def add(a, b):\n    \"\"\"Return a plus b.\"\"\"\n    return a + b\n\ndef div(a, b):\n    \"\"\"Return a divided by b. Raises ZeroDivisionError when b is 0.\"\"\"\n    return a / b\n"})
task("doc-readme-usage", "documentation", "python",
     {"tool.py": "def run(name, times=1):\n    return name * times\n", "README.md": "# tool\n"},
     "Document run() in README.md under a '## Usage' heading: show the call `run('ab', times=2)` and its result `abab`.",
     {"test_oracle.py": "import unittest\nclass T(unittest.TestCase):\n    def test(self):\n        t = open('README.md').read()\n        self.assertIn('## Usage', t)\n        self.assertIn(\"run('ab', times=2)\", t)\n        self.assertIn('abab', t)\n"},
     ["README.md"], {"README.md": "# tool\n\n## Usage\n\n`run('ab', times=2)` returns `abab`.\n"})

# --- Rust (external scoring: no toolchain inside the verifier sandbox) ---
def rs(test, extra=""):
    return {"oracle.rs": "mod lib;\nuse lib::*;\n" + extra + "#[test]\nfn t() {\n" + test + "\n}\n"}


_rv = ["sh", "-c", "rustc --edition 2021 --test oracle.rs -o /tmp/oracle && /tmp/oracle -q"]
task("rs-fix-overflow", "debugging", "rust", {"lib.rs": "pub fn avg(a: u8, b: u8) -> u8 {\n    (a + b) / 2\n}\n"},
     "avg(a, b) panics for large values. Make avg(200, 100) return 150 without changing the signature.",
     rs("    assert_eq!(avg(200, 100), 150);\n    assert_eq!(avg(1, 2), 1);"), ["lib.rs"],
     {"lib.rs": "pub fn avg(a: u8, b: u8) -> u8 {\n    ((a as u16 + b as u16) / 2) as u8\n}\n"}, scoring="external", verify=_rv)
task("rs-feature-parse", "feature", "rust", {"lib.rs": "pub fn parse_kv(s: &str) -> Option<(String, i32)> {\n    None\n}\n"},
     "Implement parse_kv: parse 'key=number' into (key, number); return None for malformed input.",
     rs("    assert_eq!(parse_kv(\"a=5\"), Some((\"a\".to_string(), 5)));\n    assert_eq!(parse_kv(\"a5\"), None);\n    assert_eq!(parse_kv(\"a=x\"), None);"), ["lib.rs"],
     {"lib.rs": "pub fn parse_kv(s: &str) -> Option<(String, i32)> {\n    let (k, v) = s.split_once('=')?;\n    Some((k.to_string(), v.trim().parse().ok()?))\n}\n"}, scoring="external", verify=_rv)
task("rs-refactor-iter", "refactoring", "rust",
     {"lib.rs": "pub fn evens(v: &[i32]) -> Vec<i32> {\n    let mut out = Vec::new();\n    for i in 0..v.len() {\n        if v[i] % 2 == 0 {\n            out.push(v[i]);\n        }\n    }\n    out\n}\n"},
     "Refactor evens to use iterator adapters instead of index loops. Keep behaviour.",
     rs("    assert_eq!(evens(&[1, 2, 3, 4]), vec![2, 4]);\n    let src = std::fs::read_to_string(\"lib.rs\").unwrap();\n    assert!(!src.contains(\"0..v.len()\"));"), ["lib.rs"],
     {"lib.rs": "pub fn evens(v: &[i32]) -> Vec<i32> {\n    v.iter().copied().filter(|x| x % 2 == 0).collect()\n}\n"}, scoring="external", verify=_rv)

# --- terminal engineering ---
def sh(test):
    return {"test_oracle.py": "import subprocess, unittest\n\ndef run(*a, **k):\n    return subprocess.run(['sh', *a], capture_output=True, text=True, **k)\n\nclass T(unittest.TestCase):\n" + test + "\n"}


task("term-exit-codes", "terminal", "shell", {"check.sh": "#!/bin/sh\ngrep -q \"$1\" \"$2\"\necho done\n"},
     "check.sh PATTERN FILE must exit 0 and print 'found' when matched, exit 1 and print 'missing' when not, and exit 2 if FILE is unreadable.",
     sh("    def test(self):\n        open('f.txt', 'w').write('hello\\n')\n        self.assertEqual((run('check.sh', 'hel', 'f.txt').returncode, run('check.sh', 'hel', 'f.txt').stdout), (0, 'found\\n'))\n        self.assertEqual((run('check.sh', 'x', 'f.txt').returncode, run('check.sh', 'x', 'f.txt').stdout), (1, 'missing\\n'))\n        self.assertEqual(run('check.sh', 'x', 'nope').returncode, 2)"),
     ["check.sh"], {"check.sh": "#!/bin/sh\n[ -r \"$2\" ] || exit 2\nif grep -q \"$1\" \"$2\"; then echo found; else echo missing; exit 1; fi\n"})
task("term-quote-safe", "terminal", "shell", {"count.sh": "#!/bin/sh\nls $1 | wc -l\n"},
     "count.sh DIR prints the number of entries in DIR. It must handle directory names containing spaces.",
     sh("    def test(self):\n        import os\n        os.makedirs('a b', exist_ok=True)\n        open('a b/x', 'w').close(); open('a b/y', 'w').close()\n        self.assertEqual(run('count.sh', 'a b').stdout.strip(), '2')"),
     ["count.sh"], {"count.sh": "#!/bin/sh\nls -- \"$1\" | wc -l\n"})
