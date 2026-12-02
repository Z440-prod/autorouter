# AutoRouter Pulse and Adaptive Speed

## Pulse

Use `autorouter pulse --watch` for a live local view or `autorouter pulse --task TASK_ID --detail` to inspect a task. Codex displays native activity automatically and `/status` shows details. See [Pulse usage and host support](pulse.md) and [4.1 verification and benchmarks](4.1-verification.md).

## Adaptive Speed

The speed command evaluates a local forecast and prints a Standard, Fast, or Ultrafast recommendation. It requires an explicit forecast and leaves speed selection in the host's native controls. Model and reasoning effort are independent of speed. Automatic recommendations consider interactivity, predicted model and tool time, provider cooldown, supported tiers, a premium upper bound and residency approval.

```sh
autorouter speed --forecast forecast.json
```

A synthetic forecast, with a common cost unit for premium and budget and seconds for durations:

```json
{
  "preference": "balanced",
  "interactive": true,
  "residency_allowed": true,
  "supported": ["fast"],
  "remaining_budget": 1,
  "premium_upper_bound": {"fast": 0.5},
  "model_seconds": {"standard": 20, "fast": 11},
  "tool_seconds": 3
}
```

Preferences are `economy`, `balanced`, and `speed-first`. Set `minimum_gain` to override the minimum fraction of total predicted time saved, `previous` for hysteresis, or `manual` to pass through an explicit choice. Ultrafast requires `allow_ultrafast: true`, an eligible forecast, and a supported tier. Missing eligibility or cost inputs select Standard in automatic mode.

| Host | Native speed control |
| --- | --- |
| Codex | Native speed selector or service-tier command, subject to the model catalog, account, and client. The provider uses `fast` or `priority` for supported Fast requests and `ultrafast` for supported Ultrafast requests. |
| Claude Code | Native `/fast` for eligible accounts and models. |
| Gemini CLI, OpenCode, Cline | AutoRouter has no speed-tier control for these adapters. Their native provider and model settings remain available. |

[OpenAI Fast](https://developers.openai.com/api/docs/guides/fast-mode) · [OpenAI Ultrafast](https://developers.openai.com/api/docs/guides/ultrafast-mode) · [Claude Code Fast](https://code.claude.com/docs/en/fast-mode)
