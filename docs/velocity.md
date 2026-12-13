# AutoRouter Velocity 6.2.0-rc.1

Velocity is installed on the Z440 from `849e58e` on `velocity/rust-runtime`. The previous launcher was AutoRouter 6.0.0-rc.1, built from `6775788`. The tag `velocity/baseline-6.0.0-rc.1` identifies that source. The candidate includes the fixes through `76139b9` and uses an independently staged Codex 0.177.4 Linux package checked against its published SHA-256. [Codex 0.177.4 release](https://github.com/openai/codex/releases/tag/rust-v0.177.4)

## Runtime and operation

- The Rust launcher uses bounded Tokio IPC to read capabilities, authenticate, select a model, and check subscription limits. Its coding terminal, sandbox, Code Mode host, tool execution, and session store use the upstream Rust Codex runtime. The launcher leaves the original Codex installation and credentials in place. [Codex App Server](https://developers.openai.com/codex/app-server/)
- `autorouter models` shows the authenticated App Server catalog, with a private 15-minute cache. `autorouter models refresh` bypasses Velocity's cache. Codex may still use its own catalog cache or a bundled catalog. Catalog inspection alone provides no proof of successful inference. [OpenAI model-discovery guidance](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference)
- `autorouter model auto` prefers the exact Astra ID when listed. Explicit selections are validated and take precedence. On the Z440, Velocity has its own automatic selection and High effort preferences. The separate Codex configuration still selects Sol. `autorouter effort auto` restores the selected model's advertised default. `autorouter speed standard` selects Standard.
- Code Mode is enabled at native startup when the pinned package includes the host. `autorouter code` reports the request and host availability. `autorouter code inspect SESSION` reports item types, statuses, and exit codes from the latest saved turn on the App Server. Full tool records remain in native session history. `autorouter code off` requires a model that supports conventional tools for subsequent coding work. Astra advertises `code_mode_only`.
- `autorouter persist on` starts the private Unix-socket user service. `autorouter jobs` lists its loaded sessions. `autorouter attach SESSION` reopens a session. Closing the terminal detaches it. `autorouter pause SESSION` pauses an active goal and interrupts its current turn. `autorouter stop SESSION` also clears and verifies cleanup of its background terminals. `autorouter resume SESSION` opens saved history and preserves goal state. Use the native goal controls to resume a paused goal.
- `autorouter persist off` stops the server. `autorouter daemon enable` opts into login startup. It is disabled on the Z440. Native goal state and budgets belong to Codex. The launcher adds no autonomous task loop or separate per-job time and tool accounting layer. Provider retries, session history, and context compaction remain Codex responsibilities.
- `autorouter fusion` opens the event-driven Ratatui frontend. Managed Fusion tasks, multi-provider routing, MCP, Obsidian, and compatibility integrations still use Python. They keep their existing storage and authorization paths. The Velocity Rust catalog covers OpenAI. The Fusion provider view remains responsible for model discovery on the other adapters.

The native path requires ChatGPT authentication and confirmed included usage when launching. It strips API-key and endpoint overrides and does not fall back to API inference. This preflight observes account limits at launch. Codex enforces provider limits during the session. Tool commands use a workspace-only profile, default to closed network access, and route escalation to the user. Configured MCP servers have independent permissions. [Codex permission profiles](https://learn.chatgpt.com/docs/permissions)

## Model and test evidence

The authenticated catalog advertised nine entries, including `gpt-6.3-astra` with text, image, and audio input and low, medium, high, xhigh, max, ultra, and persistent effort. It advertised Fast as service tier `priority`. The Codex catalog reported a 272,000-token base window, an 872,000-token override ceiling, and 258,400 usable tokens by default. Codex's default compaction calculation gives 244,800 tokens for that base window. [Pinned Codex context calculation](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/protocol/src/openai_models.rs)

- Live ChatGPT inference selected Astra explicitly, read a synthetic workspace file, and returned its exact contents in 11.07 seconds. The turn reported 28,335 input tokens, of which 23,552 were cached, and 53 output tokens. The stream also had a nonfatal error item. Fast and provider Persistent reasoning were discovered and were not exercised live.
- The deterministic provider fixture checked both tool modes, the workspace read and write, the denied read through a symlink, and the denied write outside the workspace. It also checked concurrent attachments, detach with a running process, stop cleanup, and saved history after a server crash.
- Portable regression ran 179 tests with 4 existing skips, plus 16 ledger tests. Both Rust crates passed their 8 tests, strict Clippy, and optimized builds. RustSec database `9af89d8` reported no advisories for the two project lockfiles. The new source is formatted. The unchanged legacy TUI files retain their existing formatting.
- The installed launcher passed model discovery and the subscription preflight. The installed user service reached running state, served its jobs query through a mode 0600 socket, and stopped with autostart disabled. An isolated rollback test restored all three prior launcher symlinks and rejected a second stale invocation.
- The Fusion terminal passed all 31 checks in a 120×40 PTY, including a 6,500-byte burst, an 81,000-byte paste, resize during a running task, interruption, resume, and diff review. The event loop batches queued keystrokes to keep long input bursts from repainting once per character.

## Measured performance

The [benchmark receipt](../benchmarks/perf/velocity-z440.json) records same-host median and p95 timings. Warm `models` decreased from 425.74 to 3.17 ms median. The local `version` command decreased from 37.46 to 3.01 ms. The `run --help` entry still imports Python and decreased from 123.66 to 103.62 ms. The 3,000-file fixture's cold index build decreased from 12,765.99 to 806.01 ms. Its repository search decreased from 265.31 to 168.52 ms. These are release-to-release measurements, including inherited Fusion indexing improvements through `76139b9`.

The local Code Mode fixture used the same correctness checks in both cases. Code Mode used two provider round trips versus four for conventional tool calling. Median fixture completion dropped from 383.10 to 336.76 ms across five runs. These are scripted responses with synthetic token counts. Live token savings and general coding throughput are unmeasured.

App Server request latency was 0.30 ms median and 0.71 ms p95. Warm reconnection and session resume were 8.17 ms median and 10.69 ms p95. Fixture idle process RSS was 81.29 MiB, above the 50 MB target. The three-second idle CPU sample was 0.67% of one core, above the 0.5% target. RSS with 1, 5, and 10 loaded sessions was 118.81, 122.87, and 125.65 MiB respectively. The first authenticated native PTY reached idle in 2.67 seconds, above the 100 ms startup target.

## Install and roll back

```sh
scripts/activate-fusion-release.sh --stage 849e58e
scripts/activate-fusion-release.sh --switch 849e58e
```

Activation preserves the previous launchers. To restore them on the Z440, run `~/.local/lib/autorouter/releases/fusion-849e58e/rollback.sh`. Shutdown of Velocity's user service during rollback closes its active native jobs. Session history and credentials remain in their normal stores.
