# Fusion V5.2 evaluation (2026-12-02)

Raw data is in `docs/evidence/`. One trial per cell on small synthetic tasks: these are pilot observations, not established effects.

## Pilot: 8 matched tasks (`pilot-v52.jsonl`, `pilot-v52-summary.json`)

| Arm | Oracle passed | Fusion published | Input | of which cached | Output | Input+output minus cached | Wall |
|---|---|---|---|---|---|---|---|
| A direct `codex exec` | 8/8 | n/a | 1,062,422 | 914,176 | 8,674 | 156,920 | 270 s |
| B Fusion single (gpt-6.2-sol, low) | 8/8 | 7/8 | 56,952 | 0 | 2,317 | 59,269 | 84 s |
| C Fusion Eco (gpt-6-luna, low) | 8/8 | 7/8 | 55,749 | 19,968 | 1,333 | 37,114 | 57 s |
| D Fusion Auto (gpt-6.2-sol, low) | 8/8 | 7/8 | 56,945 | 5,248 | 2,363 | 54,060 | 84 s |

What this supports:
- On these tasks, Fusion's one-shot proposal used about 18x fewer total tokens than an agentic `codex exec` session (about 2.6x to 4.2x fewer when cached input is excluded) and took less time, with the same oracle result.
- Correctness did not differ between arms, and the tasks are too easy to reveal a difference.

What it does not support:
- A is not matched on model or effort: it used the operator's own Codex defaults, which were not recorded. It can read the oracle and run it; Fusion workers get the prompt and selected files.
- D equals B in model and effort here: with one provider and one or two coupled files, Auto has nothing to route differently.
- C uses a different model, so its token count is not a price comparison. Cached counts vary by run order.
- No claim about large repositories, hard tasks or multi-turn work.

`term-exit-codes` was rejected by Fusion in B, C and D although the outside oracle passed. The reference fix also fails inside the verifier: the test writes into the working directory and `/repo` is mounted read-only. This is a verifier false negative. Isolation was left unchanged.

Rust tasks were not run through Fusion (no toolchain in the verifier sandbox).

## Local Qwen

- Pipeline arm L on 20 sandbox tasks: 7/20 oracle passes (`pilot-v52-local.jsonl`). Before the thinking-mode fix, all 10 recorded tasks failed (`pilot-v52-local-before-fix.jsonl`).
- Qwen first, Codex Eco on failure (**simulated from separate cells, not executed**): on the 8 pilot tasks Qwen solved 2, frontier tokens 42,913 instead of 57,082 (-25%), 8/8 oracle passes, plus 100 s of local time. This assumes the acceptance command is as strong as the oracle. Automatic escalation is not implemented.
- Classification (`qwen-v52-matched.json`): Qwen added a label on 15/23 tasks and changed planned effort on 0. No token effect on this suite; 0.6 s added per task.
- Retrieval, 20 single-labeller queries on this repository, hit in the top 4: path words 0/20, new `relevant_context` 10/20, index rank 11/20, index rank plus Qwen re-rank 11/20 (hit at 1: 4 versus 7). Qwen re-ranking is not wired in.
  The path-words baseline had no code graph; installations with a graph would do better than 0/20. The better retrieval also sends more: mean selected file size 3.7 kB to 32.6 kB before excerpting. Its effect on live tokens and success was not measured.

**Qwen has not been shown to reduce frontier tokens in the shipped product.** The only saving is the simulated cascade.

## Codex streaming and sessions (`codex-smoke-v52.json`)

55 incremental text events in the first turn; a new process resumed the thread, recalled the label and reported 6,528 cached tokens. Interrupt and steer were not tested live.

## Collaboration (`collaboration-v52.txt`)

Codex (7,111 in / 220 out) and Qwen (254 / 212) completed their nodes; the dependent node waits for a user-run Claude session. The native half is covered offline with the mock provider only, until that session is run.

## Live Claude handoff audit (task 157c15dbb61e4f6cbeca3e0b)

Verified and published; the working tree was untouched. The auditor was the same kind of Claude session that performed it. Found: instructions written for a tool-less worker ("do not execute tools"), a submit reply pointing at a CLI resume instead of verification, owned source fetched twice, test file not named, no handoff measurements, and (from code reading) the double-execution defect. Claude token use is not observable from Fusion.

## Allowance used

35 of the 40 authorized Codex runs (2 smoke, 32 pilot, 1 collaboration). Each arm A run makes several model requests, so total pilot input was about 1.23M tokens (mostly cached in arm A), well above the 0.4M estimated beforehand. 5-hour window went from 0% to 9% before the collaboration run; weekly from 16% to 17%. Claude was not called by any script. Paid cost: none.

## Not done
Repeated trials, harder multi-file and large-specification tasks, a live multi-provider arm on the suite, measured prompt-cache gain from the new ordering, automatic Qwen escalation.
