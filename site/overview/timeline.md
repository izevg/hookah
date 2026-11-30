### Hook phases

<!-- hookah:start timeline -->

1. **Session start.** Hookah can queue a background baseline to record existing static findings
   for the session.
2. **Edit.** Configured format, lint, typecheck, and architecture checks run for the edited file.
3. **Stop.** Hookah checks the changed files, then runs configured unused-code checks and
   related light tests. A test change that fits the budget can also trigger mutation testing.

<!-- hookah:start outcomes -->

- **Pass.** The harness can finish the turn.
- **Findings.** The harness can report them to the agent, which can revise the code.

<!-- hookah:end outcomes -->

<!-- hookah:end timeline -->

Which findings reach the model and whether a stop can be delayed depend on the
[harness](#supported-agent-harnesses).
