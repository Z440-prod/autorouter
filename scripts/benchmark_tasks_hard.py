"""Harder tasks for benchmark-intelligence.py, written as ordinary bug reports.

name: (prompt, visible files, hidden verifier). REFERENCE holds one correct solution per task, so the
self-check can show that each verifier rejects the starting code and accepts a repair.
"""

TASKS, REFERENCE = {}, {}


def task(name, prompt, files, verifier, reference):
    TASKS[name], REFERENCE[name] = (prompt, files, verifier), reference


# Distributed state: fencing tokens must outlive the lease they were issued for.
_LEASE = '''import time

class Store:
    def __init__(self, clock=time.monotonic):
        self.clock, self.leases, self.data = clock, {}, {}

    def acquire(self, key, owner, ttl):
        held = self.leases.get(key)
        if held and held[2] > self.clock() and held[0] != owner:
            return None
        token = held[1] + 1 if held else 1
        self.leases[key] = (owner, token, self.clock() + ttl)
        return token

    def release(self, key, owner):
        self.leases.pop(key, None)

    def write(self, key, token, value):
        held = self.leases.get(key)
        if not held or token < held[1]:
            return False
        self.data[key] = value
        return True
'''
task("lease-store",
     "A worker that had paused for a long time managed to overwrite newer data. "
     "`python3 -m unittest` shows one symptom. Fix the store.",
     {"store.py": _LEASE,
      "test_store.py": '''import unittest
from store import Store

class T(unittest.TestCase):
    def test_release_by_other(self):
        s = Store()
        t = s.acquire("k", "a", 10)
        s.release("k", "b")
        self.assertIsNone(s.acquire("k", "b", 10))
        self.assertTrue(s.write("k", t, 1))
'''},
     '''from store import Store
now = [0.0]
s = Store(clock=lambda: now[0])
a = s.acquire("k", "a", 5)
s.release("k", "b")
assert s.acquire("k", "b", 5) is None and s.write("k", a, 1)
s.release("k", "a")
assert not s.write("k", a, 2), "released token still writes"
b = s.acquire("k", "b", 5)
assert b > a, "token reused after release"
assert not s.write("k", a, 3) and s.write("k", b, 4)
now[0] = 100
assert not s.write("k", b, 5), "expired token still writes"
c = s.acquire("k", "a", 5)
assert c > b and s.data["k"] == 4
assert s.acquire("k", "a", 5) >= c
assert s.acquire("other", "z", 5) is not None
''',
     {"store.py": '''import time

class Store:
    def __init__(self, clock=time.monotonic):
        self.clock, self.leases, self.data, self.tokens = clock, {}, {}, {}

    def _held(self, key):
        held = self.leases.get(key)
        return held if held and held[2] > self.clock() else None

    def acquire(self, key, owner, ttl):
        held = self._held(key)
        if held and held[0] != owner:
            return None
        token = self.tokens[key] = self.tokens.get(key, 0) + 1
        self.leases[key] = (owner, token, self.clock() + ttl)
        return token

    def release(self, key, owner):
        held = self.leases.get(key)
        if held and held[0] == owner:
            del self.leases[key]

    def write(self, key, token, value):
        held = self._held(key)
        if not held or token != held[1]:
            return False
        self.data[key] = value
        return True
'''})

# Resource ownership: early exit, double release, and use after close.
task("pool-ownership",
     "Our service slowly runs out of pooled connections. `python3 -m unittest` shows one way. Fix it.",
     {"pool.py": '''class Pool:
    def __init__(self, size, factory):
        self.free = [factory() for _ in range(size)]

    def acquire(self):
        if not self.free:
            raise RuntimeError("pool exhausted")
        return self.free.pop()

    def release(self, conn):
        self.free.append(conn)


def rows(pool, query):
    conn = pool.acquire()
    for row in conn.execute(query):
        yield row
    pool.release(conn)
''',
      "test_pool.py": '''import unittest
from pool import Pool, rows

class C:
    def execute(self, q): return iter([1, 2, 3])

class T(unittest.TestCase):
    def test_early_stop(self):
        p = Pool(1, C)
        g = rows(p, "q")
        next(g)
        g.close()
        self.assertEqual(len(p.free), 1)
'''},
     '''from pool import Pool, rows
class C:
    def execute(self, q):
        if q == "boom": raise ValueError(q)
        def gen():
            yield 1
            if q == "mid": raise KeyError(q)
            yield 2
        return gen()
p = Pool(2, C)
for q, error in (("boom", ValueError), ("mid", KeyError)):
    for _ in range(3):
        try: list(rows(p, q))
        except error: pass
        else: raise AssertionError("error swallowed")
assert len(p.free) == 2
g = rows(p, "q"); next(g); g.close(); assert len(p.free) == 2
a = p.acquire(); p.release(a)
try: p.release(a)
except Exception: pass
assert len(p.free) == 2 and len(set(map(id, p.free))) == 2, "double release duplicated a connection"
try: p.release(C())
except Exception: pass
assert len(p.free) == 2, "foreign object entered the pool"
x, y = p.acquire(), p.acquire()
assert x is not y
try: p.acquire()
except RuntimeError: pass
else: raise AssertionError("over-allocated")
''',
     {"pool.py": '''class Pool:
    def __init__(self, size, factory):
        self.free = [factory() for _ in range(size)]
        self.used = set()

    def acquire(self):
        if not self.free:
            raise RuntimeError("pool exhausted")
        conn = self.free.pop()
        self.used.add(conn)
        return conn

    def release(self, conn):
        if conn in self.used:
            self.used.remove(conn)
            self.free.append(conn)


def rows(pool, query):
    conn = pool.acquire()
    try:
        yield from conn.execute(query)
    finally:
        pool.release(conn)
'''})

# Multi-file regression: a cache that every writer must invalidate.
task("stale-totals",
     "Since we added caching, order totals are sometimes stale. `python3 -m unittest` shows one case. "
     "Fix all of them without removing the caching.",
     {"cache.py": '''class Cache:
    def __init__(self):
        self.values, self.hits = {}, 0

    def get(self, key, compute):
        if key in self.values:
            self.hits += 1
        else:
            self.values[key] = compute()
        return self.values[key]

    def drop(self, key):
        self.values.pop(key, None)
''',
      "catalog.py": '''class Catalog:
    def __init__(self):
        self.prices = {}

    def set_price(self, sku, price):
        self.prices[sku] = price
''',
      "orders.py": '''from cache import Cache

class Orders:
    def __init__(self, catalog):
        self.catalog, self.lines, self.cache = catalog, {}, Cache()

    def add(self, order, sku, quantity):
        lines = self.lines.setdefault(order, {})
        lines[sku] = lines.get(sku, 0) + quantity

    def remove(self, order, sku):
        self.lines[order].pop(sku, None)

    def move(self, source, target):
        for sku, quantity in self.lines.pop(source, {}).items():
            self.add(target, sku, quantity)

    def total(self, order):
        return self.cache.get(order, lambda: sum(
            self.catalog.prices[sku] * n for sku, n in self.lines.get(order, {}).items()))
''',
      "test_orders.py": '''import unittest
from catalog import Catalog
from orders import Orders

class T(unittest.TestCase):
    def test_add_after_total(self):
        c = Catalog(); c.set_price("a", 2)
        o = Orders(c); o.add(1, "a", 1); self.assertEqual(o.total(1), 2)
        o.add(1, "a", 1); self.assertEqual(o.total(1), 4)
'''},
     '''from catalog import Catalog
from orders import Orders
c = Catalog(); c.set_price("a", 2); c.set_price("b", 5)
o = Orders(c); p = Orders(c)
o.add(1, "a", 1); o.add(2, "b", 1); p.add(9, "a", 3)
assert (o.total(1), o.total(2), p.total(9)) == (2, 5, 6)
o.add(1, "a", 1); assert o.total(1) == 4
c.set_price("a", 3); assert (o.total(1), p.total(9)) == (6, 9), "price change"
o.remove(1, "a"); assert o.total(1) == 0
assert o.total(2) == 5
o.move(2, 1); assert (o.total(1), o.total(2)) == (5, 0), "move"
c.set_price("b", 7); assert o.total(1) == 7
before = o.cache.hits; o.total(1); o.total(1)
assert o.cache.hits >= before + 2, "caching removed"
''',
     {"catalog.py": '''class Catalog:
    def __init__(self):
        self.prices, self.version = {}, 0

    def set_price(self, sku, price):
        self.prices[sku] = price
        self.version += 1
''',
      "orders.py": '''from cache import Cache

class Orders:
    def __init__(self, catalog):
        self.catalog, self.lines, self.cache = catalog, {}, Cache()

    def add(self, order, sku, quantity):
        lines = self.lines.setdefault(order, {})
        lines[sku] = lines.get(sku, 0) + quantity
        self.cache.drop(order)

    def remove(self, order, sku):
        self.lines[order].pop(sku, None)
        self.cache.drop(order)

    def move(self, source, target):
        for sku, quantity in self.lines.pop(source, {}).items():
            self.add(target, sku, quantity)
        self.cache.drop(source)

    def total(self, order):
        version, value = self.cache.get(order, lambda: self._sum(order))
        if version != self.catalog.version:
            self.cache.drop(order)
            version, value = self.cache.get(order, lambda: self._sum(order))
        return value

    def _sum(self, order):
        return self.catalog.version, sum(
            self.catalog.prices[sku] * n for sku, n in self.lines.get(order, {}).items())
'''})

# Subtle algorithm: lazy deletion with duplicate values.
task("window-median",
     "`medians` gives wrong results on some inputs. It must stay faster than sorting every window. "
     "Find out why and fix it.",
     {"median.py": '''import heapq

def medians(values, k):
    """Median of every window of k values; the mean of the middle two when k is even."""
    low, high, gone, out = [], [], {}, []

    def prune(heap, sign):
        while heap and gone.get(sign * heap[0], 0):
            gone[sign * heap[0]] -= 1
            heapq.heappop(heap)

    for i, value in enumerate(values):
        heapq.heappush(low, -value)
        heapq.heappush(high, -heapq.heappop(low))
        if len(high) > len(low):
            heapq.heappush(low, -heapq.heappop(high))
        if i >= k:
            old = values[i - k]
            gone[old] = gone.get(old, 0) + 1
            prune(low, -1)
            prune(high, 1)
        if i >= k - 1:
            out.append(-low[0] if k % 2 else (-low[0] + high[0]) / 2)
    return out
'''},
     '''import random, statistics, time
from median import medians
random.seed(7)
for _ in range(600):
    n = random.randint(1, 40); k = random.randint(1, n)
    v = [random.randint(-4, 4) for _ in range(n)]
    want = [statistics.median(v[i:i + k]) for i in range(n - k + 1)]
    got = medians(v, k)
    assert got == want, (v, k, got, want)
v = [random.randint(0, 10**6) for _ in range(60000)]
start = time.perf_counter(); medians(v, 5001)
assert time.perf_counter() - start < 3, "too slow"
''',
     {"median.py": '''from bisect import bisect_left, insort

def medians(values, k):
    window, out = [], []
    for i, value in enumerate(values):
        insort(window, value)
        if i >= k:
            del window[bisect_left(window, values[i - k])]
        if i >= k - 1:
            out.append(window[k // 2] if k % 2 else (window[k // 2 - 1] + window[k // 2]) / 2)
    return out
'''})

# Architectural repair: reentrancy in an event bus.
task("event-bus",
     "Handlers that publish or unsubscribe while handling an event behave strangely. Events must be "
     "delivered in the order published, each to the handlers subscribed when its delivery starts, and "
     "one failing handler must not stop the others; re-raise the first error once delivery is done.",
     {"bus.py": '''class Bus:
    def __init__(self):
        self.handlers = []

    def subscribe(self, handler):
        self.handlers.append(handler)
        return lambda: self.handlers.remove(handler)

    def publish(self, event):
        for handler in self.handlers:
            handler(event)
'''},
     '''from bus import Bus
b = Bus(); seen = []
off = b.subscribe(lambda e: (seen.append(("a", e)), off()) and None)
b.subscribe(lambda e: seen.append(("b", e)))
b.publish(1); b.publish(2)
assert seen == [("a", 1), ("b", 1), ("b", 2)], seen
b = Bus(); seen = []
def first(e):
    seen.append(("first", e))
    if e == 1:
        b.publish(2)
        b.subscribe(lambda x: seen.append(("late", x)))
b.subscribe(first); b.subscribe(lambda e: seen.append(("second", e)))
b.publish(1)
assert seen == [("first", 1), ("second", 1), ("first", 2), ("second", 2), ("late", 2)], seen
b = Bus(); seen = []
def bad(e): raise ValueError(e)
def worse(e): raise KeyError(e)
b.subscribe(bad); b.subscribe(worse); b.subscribe(seen.append)
try: b.publish(3)
except ValueError: pass
else: raise AssertionError("first error lost")
assert seen == [3]
try: b.publish(4)
except ValueError: pass
assert seen == [3, 4], "bus stuck after an error"
unsub = b.subscribe(seen.append); unsub(); unsub()
b = Bus(); count = []
b.subscribe(lambda e: (count.append(e), e < 5000 and b.publish(e + 1)) and None)
b.publish(0); assert len(count) == 5001
''',
     {"bus.py": '''from collections import deque

class Bus:
    def __init__(self):
        self.handlers, self.queue, self.busy = [], deque(), False

    def subscribe(self, handler):
        entry = [handler]
        self.handlers.append(entry)
        return lambda: entry in self.handlers and self.handlers.remove(entry)

    def publish(self, event):
        self.queue.append(event)
        if self.busy:
            return
        self.busy, error = True, None
        try:
            while self.queue:
                current = self.queue.popleft()
                for entry in list(self.handlers):
                    try:
                        entry[0](current)
                    except Exception as caught:
                        error = error or caught
        finally:
            self.busy = False
        if error:
            raise error
'''})

# Concurrency: single-flight loading without serializing unrelated keys.
task("single-flight",
     "Under load our loader is called many times for the same key and the database suffers. Fix it. "
     "Slow keys must not delay other keys, and a failed load must not be remembered.",
     {"loader.py": '''class Loader:
    def __init__(self, load):
        self.load, self.values = load, {}

    def get(self, key):
        if key not in self.values:
            self.values[key] = self.load(key)
        return self.values[key]
'''},
     '''import threading, time
from loader import Loader
calls = []; gate = threading.Event()
def load(key):
    calls.append(key)
    if key == "slow": assert gate.wait(5)
    else: time.sleep(.05)
    if key == "bad" and calls.count("bad") == 1: raise ValueError(key)
    return key.upper()
l = Loader(load)
def many(key, n=12):
    out = []
    def one():
        try: out.append(l.get(key))
        except ValueError as e: out.append(e)
    ts = [threading.Thread(target=one, daemon=True) for _ in range(n)]
    [t.start() for t in ts]
    return ts, out
slow, got = many("slow")
time.sleep(.1)
fast, other = many("fast")
[t.join(2) for t in fast]
assert other == ["FAST"] * 12 and calls.count("fast") == 1, "other keys blocked"
gate.set(); [t.join(5) for t in slow]
assert got == ["SLOW"] * 12 and calls.count("slow") == 1
ts, out = many("bad"); [t.join(5) for t in ts]
assert len(out) == 12 and not any(t.is_alive() for t in ts), "waiters hung"
assert any(isinstance(x, ValueError) for x in out)
assert l.get("bad") == "BAD", "failure was remembered"
''',
     {"loader.py": '''import threading
from concurrent.futures import Future

class Loader:
    def __init__(self, load):
        self.load, self.values, self.lock = load, {}, threading.Lock()

    def get(self, key):
        with self.lock:
            future = self.values.get(key)
            owner = future is None
            if owner:
                future = self.values[key] = Future()
        if owner:
            try:
                future.set_result(self.load(key))
            except BaseException as error:
                with self.lock:
                    del self.values[key]
                future.set_exception(error)
        return future.result()
'''})
