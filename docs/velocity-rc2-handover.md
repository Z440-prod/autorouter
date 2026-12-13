# Velocity RC2 handover (Claude, started 2026-12-13 16:34 CET)

## Recovered state
- Branch `velocity/rust-runtime`; RC1 installed from `849e58e`, evidence commit `21b5414`.
- Codex left uncommitted work: `runtime/src/{routing,relay}.rs`, edits to `main.rs`, `registry.rs`,
  `rpc.rs`, a Python bridge in `fusion.py`, version bumps to rc2. Checkpointed as `d843fb1`.
- Baseline on `d843fb1`: 9 runtime + 8 TUI tests, strict Clippy, `scripts/validate.sh`
  (179 tests, 4 skips; 16 ledger tests): all pass.
- OpenAI 5-hour window 100% used until about 17:52 CET; weekly 23% used (read via `autorouter usage`).
- A Codex process from 2026-12-10 (release `cafbfff`) is still running. Leave it alone.

## Findings and next actions
1. `turn/settings/update` exists in Codex 0.177.4: native mid-turn switching. Relay only switched per turn.
2. Extreme demand resolved to `ultra`; project rule caps automatic effort at `max`.
3. Short follow-ups dropped difficult threads back to Standard.
4. Relay capped frames at 2 MiB; long-session resume would fail.
5. Next: implement fixes, add `scripts/test-velocity-routing.py` (real engine, mock provider), release.

## Commands
`(cd runtime && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings)`;
`scripts/validate.sh`; `scripts/activate-fusion-release.sh --stage HEAD`, then `--switch`.
