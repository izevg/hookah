<!-- hookah:start workflow -->

<!-- hookah:start lane -->

### Checks at handoff

1. The agent edits files.
2. The agent finishes its turn.
3. A developer or CI runs checks.
4. A developer reviews any findings.

<!-- hookah:end lane -->

<!-- hookah:start hookah-lane -->

### Checks in the agent loop

1. The agent edits files.
2. Hookah runs configured checks.
3. Findings can go back to the agent for another edit.
4. The agent can finish its turn.

<!-- hookah:end hookah-lane -->

<!-- hookah:end workflow -->

Configured CI and code review still apply.
