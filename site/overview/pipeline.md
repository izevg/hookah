## Where Hookah fits

A typical sequence is shown below. Teams can run CI and code review in parallel.

<!-- hookah:start pipeline -->

1. **Repository instructions.** Files such as `AGENTS.md` and `CLAUDE.md` describe the rules.
2. **Agent edits.** The agent changes code and tests.
3. **Hookah.** Configured checks can return findings during the agent's work.
4. **Git hooks.** Repository hooks run checks when a Git operation triggers them.
5. **CI.** The pipeline runs the team's configured checks.
6. **Code review.** Reviewers evaluate the changes and the evidence.

<!-- hookah:end pipeline -->
