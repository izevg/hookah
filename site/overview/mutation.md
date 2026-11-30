<!-- hookah:start mutation -->

- **Original condition.** `age >= 18` Test passes.
- **Mutated condition.** `age > 18` The same test passes.
- **Mutation survived.** Hookah can report that the test missed the change. An assertion that
  expects `True` at age 18 detects it.

<!-- hookah:end mutation -->
