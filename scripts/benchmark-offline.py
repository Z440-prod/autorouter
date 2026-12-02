#!/usr/bin/env python3
"""V5.1 offline efficiency experiments on the 23-task suite. No subscription provider is called.

1. routing: for every task, planned provider calls under the V5 rule (any multi-file task goes parallel, which also spends
   a planning call) versus the V5.1 rule (import-graph independence decides). Policy-level counts, not tokens.
2. local: Qwen (local, EUR 0) rewrites each single-file task's owned file from the public prompt; the independent task
   oracle scores it. Measured tokens, latency and verified success. Multi-file tasks are not delegated.
Usage: benchmark-offline.py OUT.json"""
import importlib.util, json, os, sys, tempfile, time
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src")); sys.path.insert(0, str(ROOT / "benchmarks/fusion-suite"))
from tasks import T                                   # noqa: E402
from autorouter import repo_index, fusion_plan        # noqa: E402
from autorouter.fusion_git import Project, ref        # noqa: E402


OUT = sys.argv[1] if len(sys.argv) > 1 else None


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path); mod = importlib.util.module_from_spec(spec)
    sys.argv = ["x"]; spec.loader.exec_module(mod); return mod


bs = load("bs", "scripts/benchmark-suite.py")


def routing():
    rows = []
    for task in T:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp) / "r"; bs.materialize(task, work)
            idx = repo_index.build(Project(work, ref(work)))
            files = task["owned"]; groups = fusion_plan.decompose(idx, files)
            prof = {"difficulty": "medium" if len(files) > 1 else "low", "risk": "ordinary"}
            row = {"task": task["name"], "files": len(files), "groups": len(groups)}
            for mode in ("eco", "auto", "turbo"):
                old_parallel = len(files) > 1 and mode in {"auto", "turbo"}
                new_parallel, why = fusion_plan.parallel_decision(groups, ["openai", "anthropic"], mode, prof)
                row[mode] = {"v5_calls": (1 + len(files)) if old_parallel else 1,
                             "v51_calls": len(groups) if new_parallel else 1, "v51_reason": why}
            rows.append(row)
    total = {m: {"v5": sum(r[m]["v5_calls"] for r in rows), "v51": sum(r[m]["v51_calls"] for r in rows)} for m in ("eco", "auto", "turbo")}
    return {"tasks": rows, "provider_calls_total": total}


def local(port):
    ev = load("ev", "scripts/eval-qwen-roles.py"); ev.PORT = port
    out, per = [], defaultdict(lambda: [0, 0])
    for task in T:
        if len(task["owned"]) != 1:
            out.append({"task": task["name"], "category": task["category"], "skipped": "multi-file: not delegated locally"}); continue
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp) / "r"; bs.materialize(task, work)
            name = task["owned"][0]; src = (work / name).read_text()
            t = time.time()
            body = {"type": "object", "properties": {"content": {"type": "string"}}, "required": ["content"]}
            r, lat, usage = ask_usage(ev, body, task["prompt"], name, src)
            ok = False
            if r:
                (work / name).write_text(r["content"])
                try: ok = bs.oracle(task, work)
                except Exception: ok = False
        per[task["category"]][0] += ok; per[task["category"]][1] += 1
        out.append({"task": task["name"], "category": task["category"], "verified": ok, "latency_s": round(lat, 2), **usage})
    done = [o for o in out if "verified" in o]
    return {"tasks": out, "verified": sum(o["verified"] for o in done), "attempted": len(done),
            "by_category": {k: f"{v[0]}/{v[1]}" for k, v in per.items()},
            "tokens_local_total": sum(o.get("total_tokens", 0) for o in done), "mean_latency_s": round(sum(o["latency_s"] for o in done) / len(done), 2)}


def ask_usage(ev, schema, prompt, name, src):
    import urllib.request
    body = json.dumps({"model": "q", "messages": [{"role": "system", "content": "Return the complete corrected file content. Change only what the task requires."},
                       {"role": "user", "content": f"Task: {prompt}\nFile {name}:\n{src}"}], "temperature": 0, "max_tokens": 1200,
                       "chat_template_kwargs": {"enable_thinking": False},
                       "response_format": {"type": "json_schema", "json_schema": {"name": "r", "schema": schema, "strict": True}}}).encode()
    t = time.time()
    r = json.load(urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{ev.PORT}/v1/chat/completions", body, {"Content-Type": "application/json"}), timeout=180))
    try: parsed = json.loads(r["choices"][0]["message"]["content"])
    except ValueError: parsed = None
    u = r["usage"]
    return parsed, time.time() - t, {"prompt_tokens": u["prompt_tokens"], "completion_tokens": u["completion_tokens"], "total_tokens": u["total_tokens"]}


def main(out):
    os.environ["AUTOROUTER_HOME"] = tempfile.mkdtemp()
    res = {"routing": routing()}
    from autorouter import local_service as L
    s = L.start(); res["local_backend"] = {k: s.get(k) for k in ("backend", "gpu_layers", "model")}
    try:
        res["local"] = local(L.settings()["port"])
    finally:
        L.stop()
    Path(out).write_text(json.dumps(res, indent=1))
    print(json.dumps({"routing": res["routing"]["provider_calls_total"], "local": {k: v for k, v in res["local"].items() if k != "tasks"}}, indent=1))


if __name__ == "__main__":
    main(OUT)
