"""Keep the rebuildable Markdown index current with bounded, debounced file events."""

from contextlib import contextmanager
import ctypes
import os
from pathlib import Path
import select
import struct
import sys
import time

ATTRIB = 0x00000004
CLOSE_WRITE = 0x00000008
MOVED_FROM = 0x00000040
MOVED_TO = 0x00000080
CREATE = 0x00000100
DELETE = 0x00000200
DELETE_SELF = 0x00000400
MOVE_SELF = 0x00000800
OVERFLOW = 0x00004000
IGNORED = 0x00008000
ONLY_DIR = 0x01000000
DONT_FOLLOW = 0x02000000
IS_DIR = 0x40000000
WATCH_MASK = (ATTRIB | CLOSE_WRITE | MOVED_FROM | MOVED_TO | CREATE | DELETE |
              DELETE_SELF | MOVE_SELF | ONLY_DIR | DONT_FOLLOW)
REBUILD_MASK = IS_DIR | DELETE_SELF | MOVE_SELF | OVERFLOW | IGNORED
EVENT = struct.Struct("=iIII")


@contextmanager
def notifications(memory):
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "inotify_init1")
    try:
        watches = {}
        for directory, _ in memory.directories():
            wd = libc.inotify_add_watch(fd, os.fsencode(directory), ctypes.c_uint32(WATCH_MASK))
            if wd < 0:
                raise OSError(ctypes.get_errno(), "inotify_add_watch")
            watches[wd] = directory.relative_to(memory.root)
        yield fd, watches
    finally:
        os.close(fd)


def batch(fd, watches):
    ready, _, _ = select.select([fd], [], [], 10)
    if not ready:
        return set()
    time.sleep(0.15)
    changed = set()
    # Rebuild after an overflow or any change to the watched directory structure.
    for _ in range(32):
        try:
            data = os.read(fd, 64 * 1024)
        except BlockingIOError:
            return changed
        offset = 0
        while offset < len(data):
            wd, mask, _, length = EVENT.unpack_from(data, offset)
            offset += EVENT.size
            name = os.fsdecode(data[offset:offset + length].partition(b"\0")[0])
            offset += length
            if mask & REBUILD_MASK or wd not in watches:
                return None
            if name.endswith(".md"):
                changed.add(watches[wd] / Path(name))
    return None


def watch(memory):
    while True:
        if sys.platform == "linux":
            try:
                with notifications(memory) as (fd, watches):
                    memory.reindex()
                    reconcile_at = time.monotonic() + 300
                    while time.monotonic() < reconcile_at:
                        memory.watcher_heartbeat()
                        changed = batch(fd, watches)
                        if changed is None:
                            break
                        if changed:
                            memory.reindex(paths=changed)
                continue
            except OSError as exc:
                print(f"Memory file notifications unavailable ({exc.strerror})", file=sys.stderr)
        # shortcut: portable reconciliation fallback checks the vault every ten seconds.
        memory.reindex()
        memory.watcher_heartbeat()
        time.sleep(10)
