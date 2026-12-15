# Velocity RC2 handover (Claude, started 2026-12-13 16:34 CET)

## Recovered state
- Branch `velocity/rust-runtime`; RC1 installed from `849e58e`, evidence commit `21b5414`.
- Codex left uncommitted work: `runtime/src/{routing,relay}.rs`, edits to `main.rs`, `registry.rs`,
  `rpc.rs`, a Python bridge in `fusion.py`, version bumps to rc2. Checkpointed as `d843fb1`.
- Baseline on `d843fb1`: 9 runtime + 8 TUI tests, strict Clippy, `scripts/validate.sh`
  (179 tests, 4 skips; 16 ledger tests): all pass.
- OpenAI 5-hour window 100% used until about 17:52 CET; weekly 23% used (read via `autorouter usage`).
- A Codex process from 2026-12-10 (release `cafbfff`) is still running. Leave it alone.

## Done
- `cbdd952`, `48a7e4e`: relay, mid-turn switching, policy fixes, end-to-end fixture.
- RC2 staged and activated from `48a7e4e`. Rollback: `~/.local/lib/autorouter/releases/fusion-48a7e4e/rollback.sh`.
- Tests and measurements: see [velocity.md](velocity.md). Autostart left disabled (idle RSS target missed).

## Pending
- Live validation after the 17:52 CET reset:
  `scripts/test-velocity-routing.py --live ~/.local/lib/autorouter/runtime-codex-0.177.4/bin/codex ~/.local/lib/autorouter/releases/fusion-48a7e4e/bin/autorouter-runtime`
  then `autorouter persist on; autorouter jobs; autorouter persist off`. Record the result in velocity.md.
- Not done: Python to Rust migration of Fusion and memory; intelligence-per-compute benchmark.
- Nothing pushed.
