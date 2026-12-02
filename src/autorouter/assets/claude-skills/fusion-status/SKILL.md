---
name: fusion-status
description: Show AutoRouter Fusion objectives, subtasks assigned to this Claude Code session and verification state.
disable-model-invocation: true
allowed-tools: mcp__fusion__fusion_objectives mcp__fusion__fusion_tasks mcp__fusion__fusion_test_results mcp__fusion__fusion_repo
---
Call `fusion_objectives` and `fusion_tasks`. For each task that has an assignment call `fusion_test_results`. Print one compact table: task id (8 chars), objective (one line), your subtask and its state (awaiting-user, claimed, submitted, accepted, rejected), verifier outcome. State clearly what is *awaiting your authorization* versus what is running elsewhere. Claude subscription usage is not visible to Fusion: tell the user to use `/status` for that. Make no changes.
