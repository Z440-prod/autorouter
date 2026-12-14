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
| Claude Code | `~/.claude/CLAUDE.md`, skill `~/.claude/skills/context-engineering/`, one `PreCompact` hook |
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
Claude Code reaches the same notes through the vault and `autorouter knowledge search`.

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

## Limitations

- Loading a policy is not proof a model follows it.
- Saved notes are bound to one git revision. A note from a task that changed code is retrieved only
  after that result is merged and while `HEAD` is exactly that commit. The next commit, a merge
  commit or a squash leaves it out of automatic retrieval. It stays in the vault for
  `autorouter knowledge search`.
- One live two-phase Fusion task failed with the policy installed: the worker wrongly concluded its
  writing tools were read-only. It did not recur in 9 further runs with the policy, so the cause is
  not established. The worker instructions now state that the writing tools work.
- The Python compatibility loop (`AUTOROUTER_NATIVE_FUSION=0`) does not add the policy to prompts.
- Depth is a keyword heuristic; it can under- or over-classify.

## Rollback

`autorouter context uninstall` removes the section, the skill and the hook and keeps everything else.
The previous runtime release restores with `<release>/rollback.sh`; uninstall first.
