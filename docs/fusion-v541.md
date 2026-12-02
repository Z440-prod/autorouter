# Fusion 5.4.1: runtime hotfix

## Root causes (from the two persisted tasks)

| Symptom | Cause |
| --- | --- |
| 73bff0cf: `plan phase budget exhausted` after raising the limit to 300,000 | Not a token limit. The planning phase allows one call by default and the cancelled call still counted. No `--max-tokens` value could clear it. |
| 8709a3b7: no repository context, again | A 4.1.0 checkpoint kept `strategy: single` on resume. Escalation needs `agent_allowed`, which old checkpoints lack. |
| Toolchains not selected | No profile or workspace registration existed on the machine, saved profile names are never selected automatically, and nothing checked before inference. |
| Implementation phase for a read-only objective | Phases were fixed; the prohibition was not read. |
| Qwen idle | Automatic discovery stops at OpenAI and the interface only started the local server for eco, turbo, deep or collaboration. |
| Claude idle | Assignments existed only with `--claude` / `/agentic claude ROLE`. |

## Token audit of 73bff0cf

120,402 input tokens reported: 83,072 cached (69%), 37,330 uncached, 1,670 output. The first prompt was 3,505 bytes,
so planning overhead was not the cost. 32 tool calls returned 77,313 characters (about 19,000 tokens by the
4-characters estimate, not a measurement): 31,189 file reads, 16,801 Git history, 13,349 search. Every tool round
resends the thread, so input accumulates. With no toolchain mounted, several of the 9 commands were probes for one.
The budget counts input including cached, which is why a 100,000 limit was cancelled at about 122,000.

## Behaviour now

- **Budgets.** Changing `--max-tokens` or `--budget` on resume rescales explicit `phase_tokens`; used tokens are kept;
  a limit below usage is refused with the number to use. Default phase call counts restart on each authorized retry.
  Operator `phase_calls`, total calls and total tokens still bound the task.
- **Old checkpoints** are never resumed silently. `/restart TASK` (`--resume TASK --restart`) starts a fresh task and
  marks the old one superseded. `/migrate TASK` upgrades a checkpoint whose strategy is still valid.
- **Read-only.** "Do not modify source code" (or `--read-only`) removes the implementation phase and refuses writes.
  When the objective is only inspection and tests, it runs as a diagnostic: revision, Git status, checkpoint
  documents, toolchains and test commands, with **no frontier call**. `/diagnose on|off|auto` overrides.
  Detection is a narrow phrase match; use the flag when it matters.
- **Preflight.** A repository with a virtualenv or `Cargo.toml` and no authorized toolchain stops before inference.
  `/toolchain suggested` authorizes the detected ones; `/toolchain none` runs with system tools only. Python
  `pytest` import and `cargo metadata --offline` are checked in the sandbox before any provider turn.
- **Accounting** shows uncached, cached and output separately. Read-only investigations get smaller tool results
  (4,000 characters) and at most 40 tool calls.
- **Providers.** The interface starts a configured local worker for new runs. It classifies the task and explains a
  failing diagnostic command (advisory, not measured). An objective that asks for Claude gets a `code-review`
  assignment once there is a candidate to review; you still run `claude` and `/fusion-task` yourself.

## Verification

143 offline tests, including both reproductions (`tests/test_fusion_v541.py`). Copies of the two real tasks were
replayed: 5.4.0 reproduced both failures; 5.4.1 refused to resume them and restarted them. Through the real terminal
interface on a Python and Rust workspace: `pytest` 58 passed, 3 skipped; `cargo test --offline --workspace --locked` passed;
0 frontier tokens; about 24 s. No live frontier inference was run.

## Limitations

- No token saving for frontier tasks that need judgement has been measured.
- A retried investigation starts a new provider thread and reads again.
- The 3 skipped workspace tests were not made to run. That project's CI also runs fmt, clippy and a release build; the diagnostic
  does not. Add them with `/check`.
- Additional repositories (such as a companion benchmark) are only seen after `/repo NAME PATH`.
