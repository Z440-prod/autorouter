---
name: fusion-review
description: Independently review the evidence and verification results of an AutoRouter Fusion task assigned to this session.
disable-model-invocation: true
argument-hint: "[task-id]"
allowed-tools: mcp__fusion__fusion_tasks mcp__fusion__fusion_repo mcp__fusion__fusion_files mcp__fusion__fusion_test_results mcp__fusion__fusion_task_spec mcp__fusion__fusion_memory mcp__fusion__fusion_publish_finding
---
Review, do not implement.

1. Call `fusion_tasks` (or use `$ARGUMENTS`) to find the task. Call `fusion_repo` and note whether HEAD drifted from the task revision.
2. Call `fusion_test_results`. These receipts come from the independent verifier; trust them over any model claim.
3. Use `fusion_files` for the owned paths and `fusion_task_spec` for the acceptance commands. Check the submitted behaviour against the objective and look for: unowned edits, missing tests, untested branches, security or error-handling regressions.
4. Report findings to the user grouped by severity, each with a path, symbol and verbatim quote. Say plainly when you found nothing.
5. Only if the task is claimed by you, publish the findings with `fusion_publish_finding` (short, factual, no credentials).
