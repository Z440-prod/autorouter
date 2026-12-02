# Fusion benchmark

Run the offline fixture with `python3 scripts/benchmark-fusion.py`. Add `--live` to run at most four short Codex turns using permitted included ChatGPT usage. Adding `--local-url http://127.0.0.1:8080/v1` runs one additional Codex plus local arm using the operator's existing server. The script creates a temporary repository with two independent functions, runs the same two independent acceptance tests in every arm, and reports total requests and available token counters. It checks out no other project and requires only the normal Linux verifier.

## Observations on the test workstation

Sample from December 2, 2026 using Codex CLI 0.171.0 and Python 3.12.3. Each row is one matched task with two assertions. Elapsed time includes CLI startup, provider discovery, staging, and verification. Peak RSS is the sum of sampled process RSS every 25 ms and can count shared pages more than once. Model usage comes from official events. Where a fixture supplied an edit, its token fields are undefined.

| Arm | Verified | Provider or fixture calls | Input | Output | Elapsed | Peak summed RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct Codex exec | 1/1 | 1 | 12,494 | 156 | 9.486 s | 269.1 MiB |
| Fusion single, Codex | 1/1 | 1 | 7,217 | 214 | 8.728 s | 189.9 MiB |
| Fusion Eco, Codex | 1/1 | 1 | 7,065 | 126 | 7.779 s | 189.3 MiB |
| Fusion parallel, Codex and one scripted mock | 1/1 | 2 | 7,375 reported | 146 reported | 7.791 s | 188.7 MiB |
| Offline single fixture | 1/1 | 1 | Unknown | Unknown | 0.410 s | 39.8 MiB |
| Offline delegated fixture | 1/1 | 3 | Unknown | Unknown | 0.410 s | 49.9 MiB |
| Offline graph fixture | 1/1 | 2 | Unknown | Unknown | 0.409 s | 40.7 MiB |

The single Fusion run used 41.3% fewer reported tokens than direct Codex exec in this fixture. Those arms have distinct transport, structured prompt and client overhead. Eco used 3.2% fewer tokens and finished 0.949 s sooner than Fusion single. The Codex-plus-mock run used 90 more reported Codex tokens than single and finished 0.937 s sooner. These observations lack repeated trials, a second live provider and a broader workload.

All measured Codex arms recorded zero cached input tokens and zero failed requests. The offline delegated run serialized 103 bytes of dependency handoff context. The supplied parallel graph required zero dependency handoff bytes. Model prompt bytes and provider token counts remain distinct. File ownership prevented duplicate changed paths. The benchmark does not observe duplicate internal reasoning or exact provider cost. Both the benchmark and control used standard execution speed and the included-use gate. A separate two-turn probe resumed the same native thread after a process restart and recalled the first turn’s label. The resumed turn reported 6,656 cached tokens out of 6,941 input tokens. No paid API was called.

Five starts of a fresh CLI process for `run --help` gave a 0.103 s median, with ordinary OS filesystem caching. Five fresh processes querying an existing task checkpoint gave a 0.127 s median. These are command-path timings, with no background daemon required for Fusion. The jcode reference was its shared session state and bounded scheduler. The Fusion benchmark does not compare the two projects or their percentages. [jcode repository and published baseline](https://github.com/1jehuang/jcode)

## Real Codex and local collaboration

A separate two-file probe used Codex for `alpha.py` and Qwen3.5 2B Q8_0 through a temporary local llama.cpp server for `beta.py`. The branch passed the independent combined assertion. Both provider calls reported counts, for a total of 7,435 input tokens and 328 output tokens. Coordinator time after discovery was 19.576 s. The local request took 19.330 s and the concurrent Codex request took 6.316 s. This run verified real parallel execution and showed no speed gain over the small single-provider fixture. The smaller Qwen3.5 0.8B model reported a blocker on its first edit. The temporary server was shut down after testing.

## ANC-Bench replay

The external adapter replays a verified Fusion proposal against a matching public task and pinned Git revision. The ANC-Bench operator's oracle verifies it independently. Pack with the Fusion task's JSON report in the original repository and match the registered ANC-Bench task ID.

```sh
receipt=$(python3 /path/to/autorouter/scripts/anc-bench-fusion.py pack report.json TASK_ID)
anc-bench --home /path/to/separate-workspace add --name fusion-replay \
  --exec /path/to/autorouter/scripts/anc-bench-fusion.py --args "$receipt"
anc-bench --home /path/to/separate-workspace run --agent fusion-replay --suite SUITE
anc-bench --home /path/to/separate-workspace verify RUN_ID
```

The replay command uses existing nonempty source files as hash-checked anchors. It runs offline and uses no provider credentials. Keep the receipt and ANC-Bench run bundle private when the source is private. A smoke run on a temporary extraction of ANC-Bench commit `5bf3bac` passed 1/1 external oracle checks at the task level and sealed one receipt. The active ANC-Bench checkout stopped in its own verifier with an undefined `cleanup` variable. The cloud providers cannot run as ANC-Bench command adapters under the observed no-network and no-child-process sandbox contract. Replay evidence is fixture coverage, and indicates no model benchmark result.

## Matched suite (Phase III)

`scripts/benchmark-suite.py` and `benchmarks/fusion-suite/tasks.py` define 23 tasks: debugging 6, feature 6, refactoring 4, repository comprehension 3, documentation 2, terminal 2 (Python 18, Rust 3, shell 2). Each has a broken repository, an independent oracle and a reference fix. `validate` proves every oracle fails on the starting repository and passes with the reference fix; it caught one invalid oracle during development. This is fixture validation, not a measurement of model intelligence.

Arms: A direct `codex exec`; B Fusion single; C Fusion eco; D Fusion auto; E Codex writer plus native Claude review (the packet is exported and the user runs Claude, so the harness does not run it); F Codex plus local Qwen delegation. Every cell records provider calls, input, output and cached tokens, wall time, peak RSS, Fusion status and a separate independent oracle run on the integrated commit. Rust tasks are scored outside the verifier sandbox because the sandbox exposes only `/usr`. Results append to `benchmarks/fusion-suite/results/results.jsonl`; `run` skips completed cells, refuses to start without `--authorize-calls`, and stops at the first limit signal. **No live results exist yet.** The earlier 43.2% figure remains a single unmatched observation.
