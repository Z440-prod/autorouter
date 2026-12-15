# Where the uncached input goes (2026-12-13 pilot)

Source: provider-reported usage in the session records of the twelve valid benchmark runs, four per
arm. Reproduce with `scripts/context-attribution.py <records>`.

| Arm | Uncached total | First requests | New content | Re-billed, already sent | Cache misses |
| --- | --- | --- | --- | --- | --- |
| Direct Astra | 30,484 | 18,843 | 5,820 | 5,821 | 1 |
| AUTO per task | 46,986 | 18,899 | 5,499 | 22,588 | 5 |
| AUTO via relay | 65,191 | 17,401 | 7,766 | 40,024 | 7 |

The extra 16.5k (per task) and 34.7k (relay) is re-billed context. First requests and new content are
about equal. By model: Sol missed the cache on 12 of 29 follow-up requests, Astra on 1 of 33. A missed
Sol request still hit the 11,392-token static prefix, but not the session's own history.

**The harness does not cause these misses.** `scripts/test-velocity-routing.py` asserts on exact
request bodies that earlier input is resent unchanged, with the same cache key, instructions and tools,
across turns and across a mid-turn switch. Misses showed no clear link to the gap between requests.
Why the provider misses is not observable from here, and twelve runs cannot say how stable the rate is.

## What a request is made of

Characters recorded or captured; token figures are estimates at four characters per token.

| Part | Characters | Origin |
| --- | --- | --- |
| Tool schemas | about 20k (5k tokens) | engine |
| Base instructions | 18k Astra, 28k Sol | engine, per model |
| Permissions, environment, skills | about 6k | engine and user's skills |
| Multi-agent instructions | about 3k | engine |
| Plugin list, user's session hook | about 4k | user's configuration |

Nothing appears twice, and AutoRouter adds no model-visible message through `exec` or the relay.

**A model switch is expensive.** It appends the new model's full instructions (about 18k characters,
4.5k tokens) and multi-agent text to the history, and the new model starts without a cache. This also
applies to de-escalating between turns of a long session. Routing does not yet weigh that.

**One available reduction:** `[agents] enabled = false` in the Codex configuration removes about 8k
characters (2k tokens) from a first request. It also removes sub-agents, so it is not the default.
