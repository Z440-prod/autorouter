"""Optional lifecycle manager for a loopback llama.cpp worker (Qwen).

Never downloads anything. Never starts a second server for the same port or model.
The server is a detached process; an idle watchdog (also detached) stops it after a
period without CPU activity. Everything is bound to 127.0.0.1.
"""
import glob
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

from .hosts import atomic
from .universal import state_root

PORT = 8765
# backend: "auto" uses the separately installed Vulkan build when it lists a usable device, else the CPU build.
# Measured on Quadro M5000 / Qwen3.5-2B Q8_0 (docs/evidence/qwen-v51-backends.json): full Vulkan offload is 3.2x
# faster end to end than the CPU build; the CPU build is never modified and remains the fallback.
DEFAULTS = {"port": PORT, "threads": None, "context": 8192, "gpu_layers": None, "idle_seconds": 600, "backend": "auto"}
BACKENDS = ("auto", "cpu", "vulkan")


def base():
    # GGUF models and an optional llama.cpp build (llama/<build>/llama-server). ANC_LOCAL is the older name.
    return Path(os.environ.get("AUTOROUTER_MODELS") or os.environ.get("ANC_LOCAL")
                or Path.home() / ".local/share/autorouter/local")


def directory():
    path = state_root().parent / "local-service"
    path.mkdir(parents=True, mode=0o700, exist_ok=True)
    return path


def settings():
    try:
        saved = json.loads((directory() / "settings.json").read_text())
    except (OSError, ValueError):
        saved = {}
    return {**DEFAULTS, **{k: v for k, v in saved.items() if k in DEFAULTS}}


def configure(**values):
    current = settings()
    for key, value in values.items():
        if key not in DEFAULTS:
            raise ValueError(f"Unknown setting {key}")
        if value is not None:
            current[key] = value
    if not 1 <= int(current["context"]) <= 131072 or not 1 <= int(current["port"]) <= 65535 \
            or (current["gpu_layers"] is not None and not 0 <= int(current["gpu_layers"]) <= 999) \
            or current["backend"] not in BACKENDS or not 10 <= int(current["idle_seconds"]) <= 86400 \
            or (current["threads"] is not None and not 1 <= int(current["threads"]) <= 256):
        raise ValueError("Setting out of range")
    atomic(directory() / "settings.json", json.dumps(current).encode())
    return current


def vulkan_server():
    root = Path(os.environ.get("AUTOROUTER_VULKAN_DIR") or Path.home() / ".local/share/autorouter")
    for path in sorted(glob.glob(str(root / "llama-vulkan-*/llama-*/llama-server")), reverse=True):
        if os.access(path, os.X_OK):
            return path
    return None


def vulkan_usable(server):
    try:
        out = subprocess.run([server, "--list-devices"], capture_output=True, text=True, timeout=20,
                             env={**os.environ, "LD_LIBRARY_PATH": str(Path(server).parent)})
        return "Vulkan" in out.stdout + out.stderr and "Available devices" in out.stdout + out.stderr
    except (OSError, subprocess.SubprocessError):
        return False


def choose_server(cfg):
    """(server, backend, gpu_layers). Explicit LLAMA_SERVER and backend=cpu keep the CPU build untouched."""
    cpu = find_server()
    if cfg.get("backend") != "cpu" and not os.environ.get("LLAMA_SERVER"):
        vk = vulkan_server()
        if vk and (cfg.get("backend") == "vulkan" or vulkan_usable(vk)):
            layers = cfg["gpu_layers"] if cfg.get("gpu_layers") is not None else 99
            return vk, "vulkan", layers
    return cpu, "cpu", 0


def find_server():
    explicit = os.environ.get("LLAMA_SERVER")
    candidates = [explicit] if explicit else []
    candidates += [shutil.which("llama-server"), *sorted(glob.glob(str(base() / "llama/*/llama-server")), reverse=True)]
    return next((c for c in candidates if c and os.access(c, os.X_OK)), None)


def find_models():
    return sorted(glob.glob(str(base() / "*.gguf")))


def preferred_model():
    models = find_models()
    return next((m for m in models if "2B-Q8" in m), models[0] if models else None)


def capabilities():
    server = choose_server(settings())[0]
    gpu = None
    if shutil.which("nvidia-smi"):
        try:
            out = subprocess.run(["nvidia-smi", "--query-gpu=name,memory.total,memory.used", "--format=csv,noheader"],
                                 capture_output=True, text=True, timeout=5).stdout.strip().splitlines()
            gpu = out[0].strip() if out else None
        except (OSError, subprocess.SubprocessError):
            gpu = None
    devices = []
    if server:
        try:
            out = subprocess.run([server, "--list-devices"], capture_output=True, text=True, timeout=15,
                                 env={**os.environ, "LD_LIBRARY_PATH": str(Path(server).parent)})
            devices = [l.strip() for l in (out.stdout + out.stderr).splitlines()
                       if ":" in l and "Available" not in l and "none" not in l.lower()]
        except (OSError, subprocess.SubprocessError):
            pass
    return {"server": server, "model": preferred_model(), "models": find_models(), "cpu_threads": os.cpu_count(),
            "gpu_hardware": gpu, "gpu_backends": devices,
            "gpu_usable": bool(devices),
            "note": None if devices else ("This llama.cpp build exposes no GPU backend; the GPU is not used."
                                          if gpu else "No GPU detected.")}


def healthy(port, timeout=1.5):
    try:
        from urllib.request import urlopen  # first use only; see providers.request
        with urlopen(f"http://127.0.0.1:{port}/health", timeout=timeout) as r:
            return r.status == 200
    except (OSError, ValueError):
        return False


def pid_record():
    try:
        return json.loads((directory() / "server.json").read_text())
    except (OSError, ValueError):
        return None


def alive(pid):
    try:
        cmd = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
    except OSError:
        return False
    return bool(cmd) and b"llama-server" in cmd[0]


def process_stats(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        ticks = int(fields[11]) + int(fields[12])
        rss = next(int(l.split()[1]) for l in Path(f"/proc/{pid}/status").read_text().splitlines()
                   if l.startswith("VmRSS:")) * 1024
        return {"cpu_seconds": ticks / os.sysconf("SC_CLK_TCK"), "rss_bytes": rss}
    except (OSError, ValueError, StopIteration, IndexError):
        return None


def status():
    cfg, rec = settings(), pid_record()
    up = healthy(cfg["port"])
    pid = rec["pid"] if rec and alive(rec["pid"]) else None
    owned = pid is not None
    state = "ready" if up else "starting" if owned else "offline"
    return {"state": state, "managed": owned, "pid": pid, "port": cfg["port"],
            "endpoint": f"http://127.0.0.1:{cfg['port']}/v1" if up else None,
            "model": rec.get("model") if owned and rec else None,
            "backend": rec.get("backend", "cpu") if owned and rec else None,
            "gpu_layers": rec.get("gpu_layers") if owned and rec else None,
            "settings": cfg, "resources": process_stats(pid) if pid else None,
            "started": rec.get("started") if owned and rec else None}


def start(*, wait=90, notify=lambda _msg: None, force_cpu=False):
    cfg = {**settings(), **({"backend": "cpu"} if force_cpu else {})}
    if healthy(cfg["port"]):
        return {**status(), "note": "A server already answers on this port; not starting another"}
    rec = pid_record()
    if rec and alive(rec["pid"]):
        return {**status(), "note": "Managed server is still loading"}
    server, backend, layers = choose_server(cfg)
    model = preferred_model()
    if not server:
        raise ValueError("llama-server not found (set LLAMA_SERVER or install llama.cpp)")
    if not model:
        raise ValueError("No GGUF model found; nothing is downloaded automatically")
    threads = int(cfg["threads"] or max(1, (os.cpu_count() or 2) // 2))
    log = directory() / "server.log"
    cmd = [server, "-m", model, "--host", "127.0.0.1", "--port", str(cfg["port"]), "-c", str(cfg["context"]),
           "-t", str(threads), "-ngl", str(layers), "--alias", Path(model).stem, "--jinja"]
    notify("starting " + Path(model).name)
    with open(log, "ab") as out:
        proc = subprocess.Popen(cmd, stdout=out, stderr=out, stdin=subprocess.DEVNULL, start_new_session=True,
                                env={**os.environ, "LD_LIBRARY_PATH": str(Path(server).parent)})
    atomic(directory() / "server.json", json.dumps({"pid": proc.pid, "model": model, "started": time.time(),
                                                    "threads": threads, "backend": backend, "gpu_layers": layers}).encode())
    subprocess.Popen([sys.executable, "-m", "autorouter.local_service", "watch", str(proc.pid)],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                     start_new_session=True)
    deadline = time.time() + wait
    while time.time() < deadline:
        if proc.poll() is not None:
            if backend == "vulkan" and not force_cpu:
                notify("Vulkan backend exited; falling back to the CPU build")
                return {**start(wait=wait, notify=notify, force_cpu=True), "fallback": "vulkan failed; running on CPU"}
            tail = log.read_text(errors="replace")[-400:] if log.exists() else ""
            raise ValueError("llama-server exited during start: " + tail.strip().splitlines()[-1] if tail.strip() else
                             "llama-server exited during start")
        if healthy(cfg["port"]):
            return status()
        time.sleep(0.5)
    return {**status(), "note": "Still loading after %ds; check again with /local" % wait}


def stop():
    rec = pid_record()
    if not rec or not alive(rec["pid"]):
        return {**status(), "note": "No managed server is running (an externally started server is left alone)"}
    os.kill(rec["pid"], signal.SIGTERM)
    for _ in range(40):
        if not alive(rec["pid"]):
            break
        time.sleep(0.25)
    return status()


def watch(pid, poll=5):
    """Detached idle watchdog: stop the server after idle_seconds without CPU activity."""
    last_cpu, last_busy = None, time.time()
    while alive(pid):
        stats = process_stats(pid)
        if stats:
            if last_cpu is None or stats["cpu_seconds"] - last_cpu > poll * 0.05:
                last_busy = time.time()
            last_cpu = stats["cpu_seconds"]
        if time.time() - last_busy > settings()["idle_seconds"]:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass
            return
        time.sleep(poll)


def benchmark(threads=(2, 4, 6, 12), tokens=64):
    """Short CPU llama-bench sweep; reports GPU as unavailable when the build has no GPU backend."""
    caps = capabilities()
    server, model = caps["server"], caps["model"]
    if not server or not model:
        raise ValueError("llama-server or model missing")
    bench = Path(server).parent / "llama-bench"
    if not bench.exists():
        raise ValueError("llama-bench not found")
    rows = []
    for t in threads:
        out = subprocess.run([str(bench), "-m", model, "-t", str(t), "-p", "128", "-n", str(tokens), "-r", "1",
                              "-o", "json", "-ngl", "0"], capture_output=True, text=True, timeout=300,
                             env={**os.environ, "LD_LIBRARY_PATH": str(bench.parent)})
        try:
            for item in json.loads(out.stdout):
                rows.append({"threads": t, "test": "pp128" if item.get("n_prompt") else f"tg{tokens}",
                             "tokens_per_second": round(item.get("avg_ts", 0), 2)})
        except ValueError:
            rows.append({"threads": t, "error": (out.stderr or out.stdout).strip()[-200:]})
    return {"capabilities": caps, "cpu": rows,
            "gpu": "not measurable: this llama.cpp build has no GPU backend" if not caps["gpu_usable"] else "see gpu_backends"}


if __name__ == "__main__":
    if sys.argv[1:2] == ["watch"]:
        watch(int(sys.argv[2]))
    else:
        print(json.dumps({"status": status, "capabilities": capabilities, "stop": stop}.get(
            sys.argv[1] if len(sys.argv) > 1 else "status", status)(), indent=2))
