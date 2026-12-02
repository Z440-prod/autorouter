---
name: fusion-submit
description: Submit finished work for a claimed AutoRouter Fusion subtask and request independent verification.
disable-model-invocation: true
argument-hint: "[task-id/node]"
allowed-tools: mcp__fusion__fusion_tasks mcp__fusion__fusion_submit mcp__fusion__fusion_request_verification mcp__fusion__fusion_test_results mcp__fusion__fusion_report_blocker
---
Use this when the work for a claimed subtask is already done in this conversation.

1. Identify the task and node (`$ARGUMENTS` or `fusion_tasks`) and the claim token you received from `fusion_claim` earlier in this session. If you have no token, tell the user to run `/fusion-task` first.
2. Assemble the result object exactly matching the task's `result_schema` (summary, edits for owned paths only as whole-file writes/deletes, findings, verbatim evidence, blockers, next_action, help_request).
3. Call `fusion_submit`, then `fusion_request_verification`, then `fusion_test_results`, and report the verifier's outcome exactly.
