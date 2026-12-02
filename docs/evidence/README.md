# V5 evidence (2026-12-02)

`tui/` — screen captures of the real Rust interface rendered by a terminal emulator (pyte) from a real PTY, produced by `scripts/tui-scenarios.py`. One file per scenario per size: `80x24`, `100x30`, `120x40`, `160x50` (startup, help, palette, slash completion, pickers, provider manager, multiline paste, agents view, running task, task graph, resize during execution, worker interrupt, sessions, resumption, result, scrolling, diff, usage, error states, native Claude handoff + live claim). `tui/checks.json`: 123 assertions (V5.1; was 107), all passed. These runs use an empty HOME and the offline mock provider (no inference).

`tui/real-*.txt`, `tui/fresh-terminal-activated-release.txt` — real providers (probe only, no inference): Codex 5-hour window at 100% shown as rate-limited, Claude native session, Qwen started/stopped through the interface, real Obsidian memory search, and a bare `autorouter` from an `env -i` login shell resolving to the activated release.

`qwen-benchmark.json` — llama-bench CPU sweep for Qwen3.5-2B-Q8_0 on the test workstation (12 threads available): best generation 14.6 tok/s at 6 threads; 12 threads fell to 2.0 tok/s (oversubscription). GPU: the installed llama.cpp build lists no devices, so the Quadro M5000 is unused and no acceleration was measurable.

# V5.1 evidence

- `qwen-v51-backends.json` — CPU thread sweep and Vulkan offload sweep (pp/tg at depth 0 and 2048, memory, end-to-end latency). Produced by `scripts/benchmark-qwen.py`.
- `qwen-v51-roles.json` — Qwen versus deterministic implementations per role (`scripts/eval-qwen-roles.py`).
- `offline-efficiency.json` — routing call counts over the 23-task suite (V5 rule versus V5.1 rule) and a local-Qwen-only arm scored by the task oracles (`scripts/benchmark-offline.py`). Policy-level and local only: **no subscription provider was called, and nothing here estimates Codex or Claude quality or the 43.2% figure.**
- `tui/` — re-captured with the new `/limits`, large-draft and stream scenarios.

# V5.4 evidence

- `local-first-v54.json` — local-first attempts with the real local model; no frontier inference.
- `tui-v54/` — PTY captures of the workspace, budget and Claude assignment screens (offline mock provider).
