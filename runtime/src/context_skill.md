---
name: context-engineering
description: Use for complex or consequential work (architecture, research, difficult debugging, multi-step features, high-impact decisions) to run the full context-first procedure. Not for simple questions or small edits.
metadata:
  managed-by: autorouter
---

# Context engineering, deep procedure

The standing policy in CLAUDE.md always applies. Use this for the tasks that justify more.

1. **Define.** Write the outcome, deliverables, constraints and acceptance criteria. For code, decide how each will be verified before changing anything.
2. **Retrieve.** Read, in this order and only what bears on the task: the current conversation, project instructions and docs, the project's vault note, `autorouter knowledge search "<symbol or topic>"` (heed each result's state: only `verified` is current), git history.
3. **Research** material uncertainties only: existing implementation, official documentation, primary sources. Check versions and dates. Separate established findings from hypotheses; never invent a source or a number.
4. **Clarify.** Ask only what no source answers and that would change expensive or irreversible work. Otherwise take the reversible default and state it.
5. **Reference.** Find a working example or a proven pattern and say what makes it work. Respect licences.
6. **Execute and verify.** Baseline, change, build, test the production path, repair real defects. Report failures and skipped steps as they are.
7. **Learn.** Save only what future work needs: decisions, constraints, failed approaches, verified findings with file locations, pending work. Mark assumptions. Update or delete notes the change made false. Never store credentials or raw conversations. Use the `checkpoint` skill where it exists. In a repository with a granted notes folder, save a checked discovery with `autorouter knowledge record --class finding --depends FILE "what you found" -- CHECK COMMAND`; without a passing check it is kept as unverified.

Keep knowledge in its scope: global preferences, project decisions, task progress and unverified experiments are separate. Do not carry one project's private context into another.
