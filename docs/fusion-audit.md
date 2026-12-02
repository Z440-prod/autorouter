# Phase II audit of AutoRouter Fusion

The audited checkout started clean on `fusion/multi-provider` at `6903cc1`. The installed user launcher resolved to the older `cafbfff` release. The expected load is one local operator, two concurrent frontier workers and several independent task processes sharing a provider lease.

| Priority | Observed condition at the starting commit | Consequence and repair |
| --- | --- | --- |
| P0 | A writable `oracle.py` passed the filename filter even when verification was `python3 oracle.py`. | A proposal could change its own check. Reserve repository paths supplied to verification and reject overlap before dispatch and on resume. |
| P0 | Structured strings nested in JSON arrays only received a raw serialized-text credential scan. | Escaped assignment-like secrets in findings could enter a later prompt. Scan decoded strings recursively at the handoff boundary. |
| P1 | The graph checked exact filename collisions only. New paths `src/new` and `src/new/item` could get different owners. | Integration cannot represent both. Reject conflicting prefixes at admission. |
| P1 | The catalog default effort was forwarded even when missing from the advertised effort set. Historical successes pooled unrelated tasks, transports and harness revisions. | Routing could issue invalid combinations or learn a misleading preference. Filter efforts and version the history. |
| P1 | A dropped native connection or malformed notification could leave an unresolved turn. A late cancellation discarded usage already returned by a provider. | Distinguish failures and preserve measured consumption. |
| P1 | Each staging commit materialized an entire checkout solely to write Git index entries. | Populate detached staging indexes directly and reserve full checkouts for independent verification. |
| P1 | The terminal filtered native item lifecycle events and counted passing receipts from old candidate revisions. | Expose real events and count verification on the active candidate. |
| P1 | The previous benchmark raised on a failed arm. One passing trial per arm could not measure reliability or uncertainty. | Keep every outcome and aggregate paired tasks. |
| P2 | Vault excerpts lacked Git revision receipts and reviewer findings were free text. | Add provenance and validate advisory findings independently of writer proposals. |

The initial transport audit confirmed native ChatGPT authentication, a per-task paid Anthropic API opt-in, manual Claude Code handoff, loopback-only local transport and a distinct mock adapter. File ownership, private Git staging, compare-and-swap branch creation, SQLite checkpoints and independent Bubblewrap verification already existed. Existing tests covered auth guards, 429 cooldown, revision drift, recovered handoffs, failed tests and dirty working trees. Existing Pulse, native model selection and optional plugins remain separate entry points.

## Archived Phase I audit

AutoRouter 4.1 runs a native Codex client with Luna model routing and exposes portable workspace MCP adapters for other hosts. The audited load was one developer on the test workstation running one engineering task with a small number of active workers. The clean `release/4.1-pulse` checkout at `1173e13` contained post-`main` Pulse repairs and was the newest clean local checkout of the requested repository. The older source checkout had uncommitted changes, and the installed launcher targeted `cafbfff`.

## Must fix for managed collaboration

1. **Cross-provider execution was manual.** The workspace tool registry carried notes and checkpoints between hosts. A single terminal request could neither dispatch two providers nor record their dependency order. Fusion now uses a bounded task graph and one controller for worktree and state transitions. [Workspace tools](../src/autorouter/universal.py)
2. **App Server state was local to the Codex runner.** The previous synchronous client was used for Codex-only calls, and its approval path could prompt on a terminal. Fusion reuses its transport with an unattended fail-closed approval policy, explicit native thread IDs and a scoped start directory. [JSON-RPC](../src/autorouter/rpc.py), [provider adapter](../src/autorouter/providers.py)
3. **Host checkpoints could report completion before there was repository-level evidence.** The portable writer stored a user/model summary without applying or checking patches. Fusion protects acceptance paths, validates actual edit ownership, runs operator-owned commands, and publishes one local ref on success. [Checkpoint API](../src/autorouter/universal.py), [isolated Git integration](../src/autorouter/fusion_git.py)

## Should fix for efficiency and recovery

4. **Running two native hosts would duplicate context and lose usage attribution.** The existing host catalog and Pulse operated per client. Fusion uses bounded source projections, compact handoffs, independent provider usage receipts, and a resume journal. [Existing host adapters](host-adapters.md), [Fusion architecture](fusion.md)
5. **A skill document could change after registration.** The existing portable registry remembered a path. Newly approved documents now get a hash, and managed use checks that hash before loading text. Existing host-native registrations keep their incumbent trust flows. [Workspace configuration](../src/autorouter/hosts.py)
6. **Cross-provider benchmark coverage was absent.** Existing routing and Pulse benchmarks check the native path. Fusion adds matched local checks, a small included-use Codex sample, and an external ANC-Bench oracle replay. [Prior benchmarks](benchmarking.md), [Fusion results](fusion-benchmark.md)

## Installed skills and reference integrations

Reviewed the build and entry points, provider transport, native launch controls, provider-independent MCP registry, Obsidian and Graphify retrieval, Git history, CI and usage tests. The baseline suite passed 44 AutoRouter tests. The 4.1 source preserves native stage routing, reasoning effort and model pins, evaluation, fast/standard advice, and Pulse. The evaluator found in source is the existing catalog-backed evaluation job. No independent Jev executable was discovered on PATH.

The selected installed Codex skill inventory covers ECC, Obsidian Skills, Ponytail, REA and CLI-Anything. REA and specialized ECC tools remain native host capabilities. Fusion can pass an approved text skill without granting its tool permissions.

| Named installation scope | Skills inspected | Name and description line bytes | Skill document bytes |
| --- | ---: | ---: | ---: |
| Codex plugin cache `ecc/ecc/2.2.3/skills` | 50 sampled | 17,753 | 446,457 |
| Codex plugin cache `obsidian-skills/obsidian/1.2.0/skills` | 7 | 1,995 | 47,982 |
| Codex plugin cache `ponytail/ponytail/5.3.3/skills` | 6 | 202 | 21,177 |
| Codex plugin cache `rea/rea/6.9.0/skills` | 1 | 502 | 43,608 |
| `~/.codex/skills/cli-anything/SKILL.md` | 1 | 275 | 6,077 |

The static metadata sample counted the literal `name` and `description` lines and excludes continuation lines and runtime instructions. Its roughly 5,200-token estimate at four bytes per token is an estimate of sampled metadata alone. The Claude native client was unavailable on PATH. Live Codex context is available through `/status`. Live Claude context uses `/context` in Claude Code.

The highest priority was provider-safe dispatch and independently verified integration. Native Rust internals, every plugin body, and authenticated Claude and local-model sessions were outside the audited execution sample. [Native model routing](model-routing.md), [Pulse](pulse.md), [skills](skills.md)
