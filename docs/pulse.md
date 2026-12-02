# AutoRouter Pulse 2.0

Run `autorouter` to open the native Codex editor. The Pulse footer follows the current turn. Use `/status` for the detailed view. A small terminal shows the compact view. Export `AUTOROUTER_PULSE_ASCII=1` for ASCII output or `AUTOROUTER_PULSE_OFF=1` to turn off the native footer and host collection. The original `progress` command remains an alias.

```sh
autorouter version
autorouter pulse
autorouter pulse --watch
autorouter pulse --task TURN_OR_THREAD_ID --detail
autorouter pulse --task TASK_ID --json
autorouter routing usage SESSION_ID TURN_ID
autorouter speed --forecast forecast.json
```

## What the display measures

The Codex adapter watches `turn/started`, `turn/completed`, `turn/plan/updated`, typed tool items, thread approval flags, goal state, retries and existing route updates. Turn and item IDs keep unrelated events and duplicate tool results out of the estimate. The native editor and its shortcuts stay available. Pulse reads and writes only local metadata. It has no inference client, tool schema, added prompt, or model request.

A plan declares scope. Pulse gives one unit to inspection, three to edits and two to test verification. A completed step needs a matching successful inspection command, applied file change or test receipt. A failed test or subsequent patch clears its verification credit. Unsupported plan steps leave overall progress indeterminate. A terminal success can reach 100% only when all declared steps have supporting evidence. These are category-level receipts, so read the task output for exact assertions and results. Without a declared scope, the footer shows observed activity and an unknown percentage.

Native timing samples require a successful, verified turn with an unchanged model and no recorded retry or approval wait. Pulse compares up to 32 recent observations with the same ordered milestone types and model. It shows a central historical range after five matches and uses completed wall-clock duration so overlapping tools do not accrue time twice. The range narrows or shifts as scope and elapsed time change. It is unavailable during recorded holds and when a comparable turn has already overrun the historical window. A possible stall is based on a quiet interval and excludes known running tools and approval waits. Neither estimates nor stalls change any route or restart a task.

The CLI unifies the most recent snapshot for each native thread with legacy SQLite tasks and authorized workspace checkpoints. Legacy history estimates the current stage and the CLI labels it as such. Native snapshots and timing samples live under `AUTOROUTER_HOME/pulse` or the default local state directory. Snapshots store IDs, time, model, stage, issue state and milestone categories. The native client and host observers omit prompt text, plan descriptions, tool arguments and results. Another terminal can watch changes without polling every SQLite row.

## Host support

| Host | View | Events |
| --- | --- | --- |
| Codex | Native footer and `/status`, plus CLI | Native app-server lifecycle, receipt and plan updates |
| Claude Code | Optional native status line, plus CLI | Approved workspace plugin hooks for prompt, tools, permission and stop |
| Gemini CLI | CLI | Approved workspace extension hooks for agent, tool and session events |
| OpenCode 1.x | CLI | Approved workspace plugin session status events |
| Cline | Scoped read-only `progress` MCP tool or CLI | Existing workspace checkpoints |

Claude Code, Gemini CLI and OpenCode show observed activity with an unknown percentage until they supply verifiable milestone structure. Cline has a scoped checkpoint surface. Use `autorouter workspace --target HOST` and `autorouter install --target HOST` from the approved project. For Claude Code, set the following `statusLine` in its settings if you choose to use the AutoRouter view.

```json
{
  "statusLine": {
    "type": "command",
    "command": "autorouter pulse-hook --host claude-code --status-line"
  }
}
```

[Claude Code status line](https://code.claude.com/docs/en/statusline) · [Claude Code hooks](https://code.claude.com/docs/en/hooks) · [Gemini CLI extension hooks](https://geminicli.com/docs/extensions/reference/) · [OpenCode plugin documentation](https://opencode.ai/docs/plugins/)
