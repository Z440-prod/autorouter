# Changelog

## 6.2.1

- Resolve the pinned engine before Bubblewrap re-exec and run an actual workspace sandbox check in `autorouter doctor`.
- Find user-installed hook interpreters under systemd and restart the running App Server after activation.
- Keep Fusion MCP handoffs and project records scoped to the current repository. Require explicit host authorization for global handoff discovery.
- Validate Rust fixture behavior and iterator refactoring in unique workspace build directories. Add repeatable terminal recovery checks.
- Fixed: the shared memory MCP server returned other projects' notes. It now filters by checkout before the result limit, and stricter frontmatter and Git handling closes parser bypasses.

## 6.0.0-rc.1 (2026-12-03)

- Fixed: tool results could be incomplete without saying so (search skipped large files, files past the first 3,000
  and long-line tails; handoffs dropped findings and blockers; MCP file reads cut silently). Every cut is now stated
  and the original is retrievable (`read_output`, `fusion_output`, `next_offset`).
- Fixed: uncommitted files over 2 MB entered snapshots without a credential scan.
- Added: unrestricted mode (`--unrestricted`, `/budget unrestricted`) with loop and stall detection.
- Added: provider failures are classified; overload backs off exponentially; cooldowns say why and until when.
- Added: `fusion_tasks` reports handoffs waiting in other workspaces.
- Status, verified scope and pending live checks: `docs/v6.md`.

## 5.4.2 (2026-12-02)

- Fixed: a message such as "whats happening" was scheduled as an agentic task (about 129,000 reported tokens).
- Every new message is classified before scheduling. Status and result questions are answered from stored task
  state; chat uses an already-running local model or fixed text; unclear messages are not started.
- `/task TEXT` (CLI `--task`) schedules text as written. A request only to look is now read-only.

## 5.4.1 (2026-12-02)

- Fixed: raising the token limit could not recover a task stopped in planning (`plan phase budget exhausted`).
- Fixed: checkpoints from older orchestration were resumed with their obsolete strategy; now `/restart` or `/migrate`.
- Fixed: read-only objectives got an implementation phase; pure diagnostics now use no frontier call.
- Preflight for missing toolchains and dependencies before inference; `/toolchain suggested`.
- Separate uncached/cached/output accounting, recovery actions and per-provider contribution reasons.
- Details and limits: `docs/fusion-v541.md`.

## 5.4.0 (2026-12-02)

- Read-only, operator-named toolchains (virtualenvs, Rust and offline Cargo caches, directories, saved profiles).
- Verification and commands run on disposable writable copies; originals are never modified.
- Multi-repository workspaces, dirty-tree snapshot or committed-only modes, journalled publication with recovery.
- Budget profiles, native Claude role assignments, experimental local-first execution, symbol search.
- Terminal commands for all of the above. `install.sh` for a fresh Linux machine.
- Model directory default is now `~/.local/share/autorouter/local` (`AUTOROUTER_MODELS` or `ANC_LOCAL` override).

## Fusion V5.3

- Fix: open-ended objectives ran as one tool-less patch request with empty context and could not investigate.
- Agentic execution with AutoRouter-mediated tools, phased investigate/implement, bounded recovery and repair.
- Explicit multi-repository authorization with `--repo NAME=PATH`.

## Fusion V5.2 (2026-12-02)
- Fixed: an automatic provider could execute a subtask already assigned to a native Claude session.
- Fixed: the local adapter left model thinking on, so Qwen runs ended at the output cap without a result.
- Fixed: `--share-relevant` fell back to matching file path words when no code graph existed; it now ranks committed symbols and identifiers.
- Native handoff: tool-appropriate instruction, acceptance file names, byte receipts, per-session specification deduplication.
- Shared specification is serialized first in worker prompts (cache effect not yet measured).
- Benchmark: local arm, no double counting of cached tokens, a pause is no longer reported as a rate limit.
- Evidence and limits: `docs/fusion-v52-evaluation.md`.

## 4.1.0

- Pulse follows native Codex activity and checks plan milestones against tool results. The portable CLI reads native and legacy progress without inference.
- Claude Code, Gemini CLI and OpenCode adapters expose observed activity using local hooks. Cline keeps its scoped MCP read tool.
- Obsidian indexing uses debounced Linux file notifications with periodic reconciliation and a portable fallback.
- Portable Luna routing reuses one eligible decision for an unchanged stage. Speed estimates can account for cache loss.

## Adaptive Performance Engine preview

- Added local Pulse progress to the native Codex footer, CLI, and authorized workspace MCP.
- Added an advisory speed policy with budget, eligibility, residency, and cooldown checks.
- Reduced warm memory and Graphify query overhead with committed snapshots and revision-aware indexes.
- Compact stage handoffs retain original requirements and refer to durable checkpoints.
- Reused native Luna decisions when the routing scope and relevant evidence remain unchanged.

## 0.2.0

- Added a host-independent workspace service and a local MCP interface.
- Added native Claude Code and Gemini CLI packages, an OpenCode 1.x plugin, and Cline CLI registration.
- Preserved the native Codex TUI launcher and optional Luna-first patch.
- Added scoped Markdown retrieval, skill discovery, advisory routing, and durable checkpoints.
