#!/usr/bin/env python3
"""Qwen3.5-2B llama.cpp backend matrix: CPU threads, Vulkan offload, context depth, memory, end-to-end latency.

CPU backend: the existing installed build (never modified). Vulkan backend: a separate prebuilt tree under
~/.local/share/autorouter/llama-vulkan-b12780. Output JSON path is argv[1]."""
import json, os, subprocess, sys, threading, time, urllib.request
from pathlib import Path

HOME = Path.home()
LOCAL = Path(os.environ.get("AUTOROUTER_MODELS") or HOME / ".local/share/autorouter/local")
MODEL = LOCAL / "Qwen3.5-2B-Q8_0.gguf"
CPU = next((LOCAL / "llama").glob("*/llama-bench")).parent
VK = HOME / ".local/share/autorouter/llama-vulkan-b12780/llama-b12780"


def gpu_mem():
    try:
        return int(subprocess.run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
                                  capture_output=True, text=True, timeout=5).stdout.split()[0])
    except Exception:
        return None


def bench(build, label, args):
    cmd = [str(build / "llama-bench"), "-m", str(MODEL), "-r", "2", "-o", "json", *args]
    peak = {"rss": 0, "gpu": 0}
    base_gpu = gpu_mem() or 0
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env={**os.environ, "LD_LIBRARY_PATH": str(build)})

    def watch():
        while p.poll() is None:
            try:
                for l in Path(f"/proc/{p.pid}/status").read_text().splitlines():
                    if l.startswith("VmHWM:"):
                        peak["rss"] = max(peak["rss"], int(l.split()[1]) // 1024)
            except OSError:
                pass
            g = gpu_mem()
            if g:
                peak["gpu"] = max(peak["gpu"], g - base_gpu)
            time.sleep(0.4)
    th = threading.Thread(target=watch, daemon=True); th.start()
    out, err = p.communicate(timeout=900); th.join()
    rows = []
    try:
        for r in json.loads(out):
            rows.append({"test": f"pp{r['n_prompt']}" if r.get("n_prompt") else f"tg{r['n_gen']}", "depth": r.get("n_depth", 0),
                         "tok_s": round(r["avg_ts"], 2), "stddev": round(r.get("stddev_ts", 0), 2)})
    except (ValueError, KeyError):
        rows = [{"error": (err or out)[-200:]}]
    print(label, rows, flush=True)
    return {"config": label, "args": args, "results": rows, "peak_rss_mb": peak["rss"], "peak_vram_mb": peak["gpu"]}


def server_latency(build, args, label):
    """End-to-end: cold load, then a ~600-token prompt generating 64 tokens through the OpenAI-style endpoint."""
    port = 8791
    t0 = time.time()
    p = subprocess.Popen([str(build / "llama-server"), "-m", str(MODEL), "--host", "127.0.0.1", "--port", str(port), "-c", "4096", *args,
                          "--alias", "q"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env={**os.environ, "LD_LIBRARY_PATH": str(build)})
    try:
        while time.time() - t0 < 120:
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1); break
            except Exception:
                time.sleep(0.3)
        load = time.time() - t0
        prompt = "Summarize the following notes. " + " ".join(f"Item {i}: the scheduler retries failed jobs with backoff {i}." for i in range(55))
        def ask(n):
            body = json.dumps({"model": "q", "messages": [{"role": "user", "content": prompt}], "max_tokens": n, "temperature": 0,
                               "chat_template_kwargs": {"enable_thinking": False}}).encode()
            t = time.time()
            r = json.load(urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/v1/chat/completions", body, {"Content-Type": "application/json"}), timeout=120))
            return time.time() - t, r["usage"]
        ask(4)  # warm
        lat, usage = ask(64)
        return {"config": label, "cold_load_s": round(load, 2), "prompt_tokens": usage["prompt_tokens"], "completion_tokens": usage["completion_tokens"],
                "latency_s": round(lat, 2)}
    finally:
        p.terminate(); p.wait()


def main(out):
    res = {"model": MODEL.name, "cpu_threads_available": os.cpu_count(), "runs": [], "latency": []}
    for t in (4, 6, 8):
        res["runs"].append(bench(CPU, f"cpu t={t}", ["-ngl", "0", "-t", str(t), "-p", "512", "-n", "128", "-d", "0,2048"]))
    for ngl in (0, 12, 20, 99):
        res["runs"].append(bench(VK, f"vulkan ngl={ngl} t=6", ["-ngl", str(ngl), "-t", "6", "-p", "512", "-n", "128", "-d", "0,2048"]))
    res["runs"].append(bench(VK, "vulkan ngl=99 ctx-scan", ["-ngl", "99", "-t", "6", "-p", "128,512,2048", "-n", "64"]))
    res["runs"].append(bench(CPU, "cpu t=6 ctx-scan", ["-ngl", "0", "-t", "6", "-p", "128,512,2048", "-n", "64"]))
    res["latency"].append(server_latency(CPU, ["-ngl", "0", "-t", "6"], "cpu t=6"))
    res["latency"].append(server_latency(VK, ["-ngl", "99", "-t", "6"], "vulkan ngl=99"))
    Path(out).write_text(json.dumps(res, indent=1))


if __name__ == "__main__":
    main(sys.argv[1])
