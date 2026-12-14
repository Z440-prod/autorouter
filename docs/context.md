# Context-first framework

One versioned policy, active by default in AutoRouter, Codex and Claude Code. It is an instruction
to a model: it shapes behaviour, it does not guarantee it. What the runtime enforces itself is
listed separately below.

## Commands

```sh
autorouter context status            # what is installed and whether it is current
autorouter context inspect [TASK]    # the policy, or what one task was given
autorouter context audit             # stale or duplicated copies, credential-like text, stale task notes
autorouter context refresh           # update installed copies after an upgrade; reindex the granted vault
autorouter context install|uninstall # reversible; every changed file is backed up first
autorouter context on|off            # runtime delivery; installed files still load until uninstall
```

`AUTOROUTER_CONTEXT=0` turns runtime delivery off for one process.

## Where it lives

| Item | Location |
| --- | --- |
| Canonical text and markers | `runtime/core/src/context_policy.md`, `runtime/core/src/context.rs` |
| Delivery and the command | `runtime/src/context.rs` |
| Codex | `$CODEX_HOME/AGENTS.override.md` if it has text, else `$CODEX_HOME/AGENTS.md` (`~/.codex`) |
| Claude Code | `~/.claude/CLAUDE.md`, skill `~/.claude/skills/context-engineering/`, `PreCompact` and `UserPromptSubmit` hooks |
| Backups | `~/.local/state/autorouter/context-backups/<milliseconds>/` |

## One copy per conversation

| Path | How the policy arrives |
| --- | --- |
| `autorouter`, `exec`, background jobs, resumed sessions | Codex loads the instruction file. If the file lacks it, the launcher passes developer instructions, unless you set your own |
| Fusion turns on OpenAI | the instruction file; in the prompt only if the file lacks it |
| Fusion turns on Anthropic API, local or fixture providers | first field of the prompt, once per provider conversation |
| Claude roles and workers over MCP | the version number if your `CLAUDE.md` carries it, else the text |
| `autorouter handoff` packets | the text, because a packet can be pasted into any chat |

## What the runtime does deterministically

- Classifies each task as `quick`, `standard` or `deep` from the existing routing demand, with no
  model call, and records it with the task. The class changes retrieval and saving, not the model.
- For `standard` and `deep` tasks, retrieves project memory, only from a vault you granted to that
  repository with `autorouter workspace`.
- After such a task is **verified**, saves its receipt to that vault. No grant, no note.
- Filters credential-like text from notes; refuses to edit instruction files with damaged markers.
- The `PreCompact` hook asks compaction to keep the objective, constraints, verification conditions,
  decisions, failures, findings and pending work.

Memory is the existing Markdown vault and its SQLite index; no second store or MCP server was added.
Claude Code workers reach the same notes through the vault's knowledge tool.

## Measured

| Measure | Value |
| --- | --- |
| Managed section | 1,119 bytes per instruction file |
| Claude Code memory files with it | `CLAUDE.md` 804 tokens; skill listing about 80 tokens |
| Additional inference calls | 0 |
| `context status` check time | under 1 ms |
| Extra processes or databases | none |
| Peak memory of `context status` or `audit` | about 7.5 MB, a short-lived process |

Six live two-phase runs of one trivial task, `gpt-6.2-sol` medium, means of three per arm:

| Arm | Input | Cached | Uncached | Output | Seconds |
| --- | --- | --- | --- | --- | --- |
| Policy installed | 44,520 | 37,327 | 7,192 | 529 | 21.4 |
| No policy | 36,365 | 31,146 | 5,219 | 424 | 18.0 |

That is about 22% more input and 38% more uncached input with the policy. The section itself is only a
few hundred tokens per turn, so most of the difference is what the model did with it. The sample is
too small and the task too trivial to say what it costs or gains in general; no quality benefit has
been measured.

## Verified on 2026-12-14

An interactive session's `/status` lists `~/.codex/AGENTS.md`. Rollout records show one copy each in a fresh `exec` session, a Fusion worker thread and a session
created before installation and resumed after it. A fresh Claude Code session lists the file and the
skill. A real `/compact` ran the hook. One Codex session with a model switch and a compaction kept exactly
one copy of the policy and the constraint given before compaction. `tests/test_context.py` covers installation, rollback,
override precedence, upgrade, off, delivery, depth, Claude claims and granted-vault saving.

## Project memory

Validity comes from file content, so merges, squashes and rebases do not matter. Committed and
uncommitted changes both count. Every retrieved note carries a state and a reason:

| State | Meaning |
| --- | --- |
| `verified` | every recorded dependency still matches, or the class does not depend on code |
| `historical` | true of its version: benchmarks, failed approaches, notes without provenance |
| `revalidation-required` | a dependency changed, is gone or is unknown; or it was never verified |
| `superseded` | a newer record replaces it; never put in a prompt |

A prompt receives at most three notes, at most two of them not verified, 400 characters each. Records
of another project are dropped, even from a shared vault. Older notes are never called `verified`.

A verified `standard` or `deep` task writes one short record: `class` (`bugfix` or `finding`),
project (the history's first commit), commit, dates, task, dependency hashes, findings, failed
attempts and the checks that passed. An equivalent record only has its `verified:` date moved; a new
one for the same objective lists what it `supersedes:`. No model is called to save or retrieve.

To write one by hand, give `autorouter_record: 1` and a `class:` of `preference`, `practice`,
`architecture`, `decision`, `finding`, `bugfix`, `benchmark`, `failure` or `hypothesis`, then as
needed `status: verified`, `project:`, `git_revision:`, `depends: <sha256> <path>` and
`supersedes: <file name>`. `preference` and `practice` hold regardless of code; without `project:`
they apply wherever the vault is granted.

### Where notes are delivered

| Path | How | Needs a grant for |
| --- | --- | --- |
| `run`, `fusion`, jobs, role workers | in the assembled prompt, or the knowledge tool | the provider's host |
| `autorouter` terminals, resumed included | the relay adds them to a turn as untrusted context; the engine records them only when they change | `codex` |
| Claude Code | `UserPromptSubmit` hook, printed only when they change; reset by compaction | `claude-code` |
| `autorouter knowledge search` | `records`, plus states on `Architecture` notes; `--state` filters | any |

A conversation carries at most three notes. Short routine prompts retrieve nothing new, but notes
already given are judged again. No model is called.

Interactive and Claude Code conversations save nothing by themselves: nothing there proves a claim.
`autorouter knowledge record --class finding --depends FILE "what you found" -- CHECK COMMAND` saves
one, verified only if the check passes at that moment. The check is chosen by whoever saves, so
`verified` means that command passed, not that the sentence was proved.

### Other dependencies

Records also hold the version of the compiler or interpreter their files imply (`rustc`, `node`,
`python3`, `go`, `cc`), and a hash of build settings such as `RUSTFLAGS` and `NODE_ENV`; values are
never stored. `--interface "NAME VERSION"` names something that cannot be checked here, and such a
record is never `verified`. Tool versions are those found on `PATH` from `/`.

Not covered: symbol-level findings (a change anywhere in the file counts); `autorouter exec` and
plain `codex`, which get the policy but no notes; the `autorouter-memory` server's own search tools,
which return unjudged text. Code is in `autorouter_core::validity`, `runtime/src/recall.rs` and
`runtime/src/fusion/record.rs`.

## Limitations

- Loading a policy is not proof a model follows it.
- A record's dependencies are the files a task changed, read through its tools, cited or named in a
  check, plus manifests above them. A file read by a shell command, an external service or an
  unlisted environment variable is not seen, so `verified` means what was recorded is unchanged, not
  that behaviour is.
- One live two-phase Fusion task failed with the policy installed: the worker wrongly concluded its
  writing tools were read-only. It did not recur in 9 further runs with the policy, so the cause is
  not established. The worker instructions now state that the writing tools work.
- The Python compatibility loop (`AUTOROUTER_NATIVE_FUSION=0`) does not add the policy to prompts.
- Depth is a keyword heuristic; it can under- or over-classify.

## Rollback

`autorouter context uninstall` removes the section, the skill and the hook and keeps everything else.
The previous runtime release restores with `<release>/rollback.sh`; uninstall first.
