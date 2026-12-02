# Managed Fusion tasks

`autorouter run` starts the managed terminal. The native launcher, host integrations, Luna routing, native speed controls, Pulse, the evaluation job and the workspace MCP remain available through their existing commands. `autorouter doctor --native` opens the previous native diagnostics.

## Providers and spending

| Provider | Authentication | Managed behavior |
| --- | --- | --- |
| OpenAI | Official `codex login` browser flow and the Codex credential store | Stdio App Server uses the discovered model catalog, persistent threads, structured output, usage events, standard speed, interruption and steering. Compatibility uses `--transport exec`. |
| Claude Code | User signs into the official CLI in its own terminal | Export a manual handoff and import a reviewed structured result. Subscription automation is disabled. |
| Anthropic API | An authorized Console API key supplied in `ANTHROPIC_API_KEY` | `connect anthropic --api --allow-paid` configures access. Each managed task requires `--allow-paid` to admit the API. The adapter requests text with the official Messages API. |
| Local | A trusted, literal loopback URL | Connect an OpenAI-compatible inference server through its `/v1/models` and `/v1/chat/completions` endpoints. llama.cpp and Ollama can provide these endpoints. |
| Mock | Operator-supplied fixture file | Offline protocol and orchestration tests. |

Check `autorouter providers`, `autorouter status`, or `autorouter doctor`. A status response reports actual authentication type, model IDs, session state, and any official usage windows and resets. Usage windows report the provider's used percentage. Token counts are separate. A missing measurement is represented by `null`. `autorouter disconnect PROVIDER` removes the provider from managed selection. The optional OpenAI `--logout` also invokes the official client sign-out.

Managed ChatGPT execution is enabled for Plus and Pro when the App Server confirms included usage and shows no available credit pool in its reported rate-limit buckets. Other account types, API-key billing in Codex, ambiguous allowance, and credit spillover each block the managed turn. Fusion checks again before a turn. Server-side metering and model usage remain authoritative. The exec compatibility transport still uses App Server for the native account, allowance and catalog preflight. There is no credit purchase or rate-limit redemption step. [Codex App Server](https://learn.chatgpt.com/docs/app-server), [Codex authentication](https://learn.chatgpt.com/docs/auth), [non-interactive mode](https://learn.chatgpt.com/docs/non-interactive-mode), [ChatGPT pricing](https://learn.chatgpt.com/docs/pricing)

Anthropic directs third-party products to use Console API keys or supported commercial cloud integration. The managed Claude API adapter accepts only the Console key path, sends it only to Anthropic's official API origin and discards redirects. Native Claude Code sign-in and subscription use remain in the official client. API usage can incur charges, so keep its per-task opt-in off for a zero-spend session. [Claude Code overview](https://code.claude.com/docs/en/overview), [Anthropic legal and compliance](https://code.claude.com/docs/en/legal-and-compliance), [Messages API](https://platform.claude.com/docs/en/api/messages/create)

For an existing local server, use `autorouter connect local --url http://127.0.0.1:11434/v1`. The process listening there must be operator-controlled and configured for local models. Fusion filters cloud-tagged models and loopback redirects. An endpoint can proxy requests under its own configuration, so verify how it runs before sharing project material. [Ollama OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility), [llama.cpp server](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)

## Routing and budgets

| Mode | Selection |
| --- | --- |
| Eco | Prefers a configured local provider for routine work, otherwise chooses a smaller supported Codex family when available. Usually runs one provider. |
| Auto | Runs one provider by default. Several explicitly writable files can justify a bounded planning pass when another provider is available. |
| Turbo | Admits independent graph nodes concurrently when there are independently authorized providers and enough budget. |
| Deep | Selects higher available effort and can independently review read-only work when a second provider is available. |
| Manual | Requires `--provider`. Pin an advertised model with `--model`, an explicitly authorized peer with `--collaborate-with`, and the peer model with `--peer-model`. |

Use `--strategy single|delegated|parallel|consensus` to select explicitly. Single passes the task directly to one provider. Delegated uses an operator graph or a bounded lead plan, schedules nodes in dependency order, and can send compact results back to a persistent lead thread. Parallel runs ready nodes with distinct providers or stages an operator-supplied graph sequentially when only one provider is available. Consensus compares two read-only findings and checks quoted evidence against the supplied source. Deep can request one adjudication when sourced findings disagree. A blocked worker can request one bounded read-only assist in Delegated or Parallel mode.

Use `--graph FILE` to skip model planning. The file is a JSON object with a `tasks` array of one to six objects. Each task carries an `id`, `objective`, `files` and `depends_on`. Duplicate owners and dependency cycles are rejected. `--plan-only` persists the graph. Use a standalone `autorouter run --verify 'python3 -m unittest'` for deterministic verification with zero provider calls.

Routing records the chosen strategy and provider, the observed catalog model and effort, repository size, and a smoothed score from prior locally verified outcomes. A pinned provider remains the sole candidate unless collaboration is explicitly enabled. The native Luna engine remains available for full host workflows. Managed Fusion routes structurally from supplied scope and available providers, so simple requests spend zero inference calls on routing.

`--max-calls`, `--max-tokens`, `--max-seconds`, `--request-seconds`, `--context-bytes`, `--max-output`, and `--jobs` are per-task settings. Defaults are 6 dispatch reservations, 40,000 accounted tokens, 450 seconds, 120 seconds per request, 48,000 context bytes, an output target of 2,000, and two workers. Each provider admits one request at a time. Token reservations are estimates, and official counts replace the estimates on receipt. Codex App Server has no output cap in the supported turn API. Its output target is advisory, so actual usage can be higher than the reservation and is checked before integration. Provider calls filtered by backpressure are tracked separately from dispatches. A rate-limit response pauses the node and opens a circuit before another request. There are no automatic rate-limit retries.

## Checkpoints and terminal controls

```sh
autorouter run --mode turbo --split --provider openai --collaborate-with local \
  --file src/parser.py --file src/formatter.py \
  --verify 'python3 -m unittest discover -s tests' \
  'Normalize the parser and formatter independently while preserving public behavior.'
autorouter status --task TASK
autorouter control TASK NODE pause
autorouter control TASK NODE cancel
autorouter control TASK NODE redirect 'Focus on the legacy input format.'
autorouter --resume TASK --retry-incomplete
```

The terminal shows the lead, current assignments, elapsed time, reported tokens and verification transitions. In an interactive terminal, `--split` shows live Codex and Claude panes above the task graph. Native host TUIs remain available independently. A separate terminal can inspect or control an active node. Codex App Server supports in-flight steering and interruption. For HTTP text providers and compatibility exec, cancellation discards the result at the next local request boundary. A remote request may still finish. Ctrl-C checkpoints unfinished nodes. A completed node and an already-passing verification command are reused on resume. A failed, paused or interrupted task needs `--retry-incomplete` before another request. An explicit `--provider NAME` can change the lead for unfinished work. Explicit budget flags on resume revise the persisted budget. When HEAD has moved, start a new task from the new revision. The original task receipts and patches remain inspectable. After a changed candidate fails a check, `autorouter --resume TASK --retry-incomplete --repair` can dispatch one bounded repair using the same allowed files and read-only acceptance criteria. All checks run again on the repaired revision.

State lives in `AUTOROUTER_HOME` or `~/.local/state/autorouter`. Workspace task state is under `workspaces/<root hash>/fusion/`. The SQLite journal stores status, model attempts, evidence hashes and verification commands. Final reports include Git revision and artifact references. Local log files can include project data and should be handled as private. `autorouter fusion-history` shows recent routing choices and outcomes.

To use the manual workflow, open an official Claude Code session yourself. Review the export, send it through that session, and put the structured response in a file before importing it.

```sh
autorouter handoff anthropic TASK --node NODE > claude-handoff.json
claude
autorouter handoff anthropic TASK --node NODE --result reviewed-result.json
autorouter --resume TASK
```

The result object has `summary`, `edits`, `findings`, `evidence`, `blockers`, `next_action`, and `help_request`. Each edit has `path`, `action` (`write` or `delete`) and `text`. Supply full UTF-8 file content for writes and empty text for deletes. Evidence has `path` and `quote`. Use `{"objective":"","files":[]}` for an empty help request. The importer validates the current revision, reserved paths, and dependencies. Credentials and native Claude session tokens remain with Claude Code.

## Shared context and trust

`--context PATH` shares a committed read-only file and `--file PATH` shares and reserves a writable file. Explicit whole-file text input is limited to 48 KB per file. `--share-relevant` uses current Graphify symbol relationships when configured, then ranks lexical path matches and shares up to four committed files. Bounded source receipts include blob IDs. Dependencies reference changes and findings from validated handoffs. Task runs stop when the checked-out revision moves and their unmerged work remains in artifacts.

`autorouter workspace --target codex --vault /path/to/project-notes` authorizes a project's own curated Obsidian vault. Repeat for `--target claude-code` or `--target local` when collaboration should share those notes. Start the managed task with `--memory` to retrieve up to three snippets using the existing incremental SQLite FTS5 index. Notes remain hypotheses until checked against repository source or a verification receipt. Obsidian excerpt bodies are fetched per run and do not enter the task journal as raw context. The same workspace grants remain available through the existing MCP integration.

Register a reviewed Markdown skill with `autorouter workspace --target codex --skill /path/to/SKILL.md`, authorize the other participating host when needed, and request it by directory name using `--skill NAME`. Fusion pins the approved document hash and treats its content as bounded guidance. Host integrations continue to expose their existing authorized skills and tools, including approved Ponytail, ECC, REA, CLI-Anything and Obsidian workflows. Managed turns use text proposals and have no third-party skill or MCP execution.

## Isolation and troubleshooting

Managed Codex starts in an empty directory with its native read-only sandbox, shell tools, web search, hooks, external MCPs, plugins and nested agents disabled. Approval requests fail closed during managed execution. The ordinary native host keeps its own interactive approval and sandbox settings. Local and API adapters generate text and have no project tools. Each provider receives only its own authentication material through its official client or endpoint. No Fusion orchestration listener starts.

Workers propose bounded file replacements against the pinned revision. AutoRouter stages each proposal in an isolated detached Git worktree in a separate Git directory, checks ownership and the actual diff, then stages the combined patch. Verification commands are operator-provided argv and run with a read-only checkout, an empty home, a writable temporary directory and no host network namespace. The verifier has process and file limits and can use system tools. Verification scripts that need build outputs can direct them to `/tmp`. Existing common test paths, build manifests, explicitly protected paths, and all Git metadata are unavailable for worker edits. For adversarial testing use an operator-controlled oracle that observes candidate behavior outside the candidate process.

Fusion retains patch and verification receipts even when integration fails. A successful result creates one local Git ref with a compare-and-swap on the base revision. The user decides whether to apply the verified branch. There is no remote push and no modification of the original worktree or its index. If a scope overlaps, narrow the file reservations or resolve it in a fresh bounded task.

For a signed-out provider, use its official sign-in. If the managed OpenAI probe reports an unsupported override, inspect the Codex configuration with its own tools. If Bubblewrap cannot create namespaces, run `autorouter doctor` and use read-only review or planning until the local verifier is available. A large file or a verification command that needs the network is outside the managed slice. Native host sessions support larger scope under their own permissions.

Current boundaries include one request per provider, whole-file UTF-8 proposals, no automatic patch conflict resolution, and a terminal activity view without embedded native TUIs. The usage journal measures reported provider tokens. Local servers must support the OpenAI-compatible JSON Schema response format to run managed work. Signed-in provider internals, unsupported counters, context estimates and third-party endpoint caches can leave token and cost fields unknown.

## Agentic execution (V5.3)

An objective with no `--file`, `--graph`, `--strategy` or collaboration flag runs as an agentic task on Codex
App Server: an investigation phase, an implementation phase on the same thread, up to one recovery turn for
reported blockers and up to two repair turns when `--verify` commands fail. A blocked one-shot task escalates
once, keeping its `--file` write scope. `--agent off` restores one-shot behaviour.

Codex's own shell stays disabled. The model uses AutoRouter tools (App Server `dynamicTools`, experimental
protocol): list, search, read, Git history, write, and `run_command` in Bubblewrap with no network on a
throwaway copy. Existing tests, build manifests and verifier paths are read-only; new test files are allowed.

    autorouter run --repo bench=/path/to/companion-repo --verify "python3 -m unittest discover -s tests" "Continue ..."

Additional repositories must be named with `--repo`; commands see them at `/repos/NAME`. Each changed repository
gets its own `autorouter/fusion/TASK` branch (publication across repositories is not atomic). Without `--verify`
the patch is saved and no branch is published.

Sensitive paths and files holding credential material are left out of the sandbox copy. Local and Claude
providers do not run Codex's agentic turns. Agentic defaults are 8 calls, 2400 s and 900 s per turn.

## Toolchains, workspaces, budgets and collaboration (V5.4)

### Toolchains
Nothing outside `/usr` is visible to commands unless you name it. A specification is a virtualenv path, `rust` or
`rust:VERSION`, a directory, or a saved profile.

    autorouter toolchain suggest /path/to/project
    autorouter toolchain save myproj /path/to/project/.venv rust:1.95.0
    autorouter run --toolchain myproj --verify "pytest -q -p no:cacheprovider" --verify "cargo test --locked" "..."

Mounts are read-only; network is off. Each command gets a fresh writable copy of the committed files and a
disposable `/build` (Cargo target and home). Only the Cargo registry and git caches are mounted, never Cargo's
configuration or credentials, so dependencies must already be fetched. `/`, home directories, top-level
directories and anything containing `.ssh`, `.aws`, `.config`, `.git`, `.env` or similar names are refused.
Editable Python installs of the repository are remapped to the copy.

### Repositories and uncommitted work
    autorouter fusion-workspace add-repo bench /path/to/bench
    autorouter fusion-workspace toolchain bench /path/to/bench/.venv
    autorouter fusion-workspace verify bench python3 -m unittest discover -s tests
    autorouter run --workspace --dirty committed "..."

`--dirty ask` (default) stops on uncommitted changes. `committed` works from HEAD. `snapshot` copies the working
tree into a private repository, withholding credential files. Your index, working tree and HEAD are not modified.

### Publication and recovery
All repositories are verified before any branch is created, and each step is journalled. **This is not atomic
across repositories.** `autorouter publication TASK show|recover|rollback` finishes or undoes an interrupted
publication; rollback deletes only branches still pointing at the task's commit.

### Budgets
`--budget eco|auto|turbo|deep` = 30,000 / 100,000 / 200,000 / 300,000 reported frontier tokens;
`research` requires `--max-tokens`. These are checkpoint targets: providers expose no hard token cap, so an
in-flight turn can overshoot (cancellation is requested at 1.2×). Reported tokens include cached input and are
not a measure of subscription allowance. Local-model tokens are counted separately.

### Claude Code subtasks
`--claude architecture|investigation|implementation|debugging|security-review|code-review` creates an assignment
and pauses. You run `claude` in the project and `/fusion-task` yourself; then `autorouter --resume TASK`.
Review roles cannot write. Fusion never drives your subscription.

### Local-first (experimental)
`--local-first` lets a configured local model attempt a task with one writable file of at most 6,000 characters
and a verification command. The change must pass verification; otherwise the task escalates with the diagnostic.
Measured with Qwen3.5-2B Q8_0 on six small hand-written fixes (`docs/evidence/local-first-v54.json`): **2 of 6
verified**, 8–13 s per attempt. No frontier-token saving has been measured.

### Terminal interface
`/workspace /repo /toolchain /check /dirty /budget /agentic /publication /diagnose /restart /migrate /task`.

### Messages and tasks
A new message is classified, without a frontier model, before anything is scheduled:

| Message | Handling |
| --- | --- |
| Status or result question | Stored task state, no provider call; works while a task runs |
| Chat or clarification | An already-running local model, otherwise fixed text |
| Unclear ("continue", "fix it", a bare topic) | Not started; `/task` runs it as written |
| Request to look ("inspect ...", "explain ...") | Read-only task |
| Request to change ("fix ...", "implement ...") | Engineering task |

The rules are English phrase matching, so they can misread unusual wording; the safe side is not starting.
On the command line, explicit execution options (`--provider`, `--mode`, `--max-tokens`, edit paths, checks)
let unclear text run; status questions and chat never do.
Recovery, read-only diagnostics and toolchain preflight: [fusion-v541.md](fusion-v541.md).

### Measured limits
Live multi-turn Codex tasks measured under V5.3 reported about 99k–124k tokens, so Auto (100,000) can checkpoint
on comparable work; use Turbo or `/limits tokens=N`. V5.4's new tools were accepted by the App Server at thread
start but **no live V5.4 inference or Claude session was run**. Offline, in the sandbox, a Python and Rust
workspace ran its pytest suite (58 passed, 3 skipped: tests that need `rustup` under HOME) and `cargo test`;
builds that write into the original virtualenv are not supported.
