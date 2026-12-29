# Formal verification for native slop v2

The models formalize the signed v2 policy against the charter's reviewed revision
`501b834b0b4c6af3c880de0786578bf83bb2b8c8`. The Rust runtime has a separate
refinement obligation.

| Tier | Artifact | Scope |
| --- | --- | --- |
| 1 | [Z3 and Baker oracle](z3/) | Scalar policy, checked arithmetic, and finite independent matching checks |
| 2 | [TLA+ and TLC](tla/) | Bounded session interleavings and resource-limited clone search |
| 3 | [Lean 4](lean/) | General finite-sequence proofs for Baker matching (L1), intervals (L2), and cfg Kleene (L3) |

## Reproduce locally

Run from the repository root with Z3, Python 3.13, Java 21, the Specular Lite
TLC jar, and Lean 4.37.1 (`~/.elan/bin`) available. The recorded run used Z3
5.4.2, Python 3.13.18, Temurin 21.0.13.1, TLC revision `52a6ba2` from
`tla2tools-1.8.0.jar`, and `leanprover/lean4:v4.37.1`.

```sh
set -eu
bash formal/z3/verify.sh

export PATH="$HOME/.local/share/mise/shims:$PATH"
tlc_work=$(mktemp -d)
trap 'rm -rf "$tlc_work"' EXIT
for model in SlopSession ClonePipeline; do
    java -XX:+UseParallelGC -cp "$HOME/.cache/specular-lite/tla2tools-1.8.0.jar" \
        tlc2.TLC -deadlock -workers auto -coverage 1 -noGenerateSpecTE \
        -metadir "$tlc_work/$model" \
        -config "formal/tla/$model.cfg" "formal/tla/$model.tla"
done

(
    cd formal/lean
    PATH="$HOME/.elan/bin:$PATH" lake build
    PATH="$HOME/.elan/bin:$PATH" lake env leanchecker --fresh HookahFormal
)

bash .github/scripts/rule-of-four.sh
```

The Z3 runner checks the exact output of `z3 -in -smt2`, uses a five-second
per-query solver timeout, and rejects `unknown`, solver failures, count changes,
and extra output.

## Tier 1 verification inventory

| Queries | Contract | Expected verdicts in order |
| --- | --- | --- |
| 1–3 | Z1 strict dilution, incompatibility of the three scalar axioms, and gate noninterference under display-rate changes | `unsat unsat unsat` |
| 4–7 | Z2 zero floor, nonnegativity, monotonicity, 1-Lipschitz, unit crossing, superadditivity and its strict case, convexity, and the growth equivalence | `unsat unsat unsat unsat` |
| 8 | Z3 historical audit of the refuted legacy 0.1.0-provisional design. The real enclosure `[1/21, 1/20]` for `ln(21/20)` forces the conditional score of 24/100 | `unsat` |
| 9–10 | Z4-standalone clean-helper split for one metric and positive new excess despite unrelated repair. The finite-helper extension follows by adding independent disjuncts | `unsat unsat` |
| 11–14 | Z4-standalone witnesses at threshold 10 for `22 → 10,10,10`, `22 → 10,12,12`, `22 → 1,21`, and `22 → 10,19,1×5` | `sat sat sat sat` |
| 15–19 | Comparability guard, safe budget admission, percentile indices, half-open union width, and widened counter addition with guarded narrowing | `unsat unsat unsat unsat unsat` |
| 20–22 | u32 wrap witness, valid widened span widths, and one-count union for duplicate spans at the maximum u32 endpoint | `sat unsat unsat` |

In Z5, Python enumerates identifier permutation orbits independently of the
tagged encoding and search. Both Z5 (`baker_oracle.py`) and L1
(`HookahFormal.Baker`) share the same fixed-symbol hash coefficient convention
`2^32 + sym` (`4294967296 + sym`), with distance tags encoded as their
nonnegative distances and rolling hashes reduced modulo `2^64` at base `31`.
The oracle prints these four lines.

```text
406901 93025 328125 234381
98415
2187 7840 2880 4
4294967299 637459092457193373 15472079738653884805
```

- Line 1 counts encoding comparisons, full-window predecessor checks, clamped
  substring positions, and rolling slides. The alphabet contains three names
  and two fixed symbols. Equality and predecessor checks use lengths 0–4.
  Clamping and sliding use every length-six input, plus six slides across
  width-24 windows that exercise modulo 2^64 wrap.
- Line 2 counts aligned diagonal cases with four-token words over two names
  and a fixed symbol, caps 1–5, and seed widths 1–3.
- Line 3 counts all-offset corpus searches, rejected forced hash hits,
  discovery-order and budget checks, and four targeted fixtures. The fixtures
  cover full-length left extension, same-file touching periodic matches,
  segment cuts, and language and role partitioning under exhaustion. The
  corpus also checks repeated identifiers and exact versus renamed matches.
- Line 4 prints deterministic cross-tier hash vectors checked identically in
  Python `baker_oracle.py` and Lean 4 `HookahFormal.Baker` (`hash64 31`):
  fixed-only `[.fixed 3]` (`4294967299`), and a mixed fixed/identifier
  width-24 sliding window with modulo `2^64` wrap over
  `([.ident 0, .fixed 3, .ident 0, .fixed 4, .ident 1, .ident 1] * 4) ++ [.ident 0]`
  (window 0: `637459092457193373`, window 1 direct and rolled slide:
  `15472079738653884805`).

## Tier 2 verification inventory

| Model | Checked contract | Finite bounds |
| --- | --- | --- |
| `SlopSession` | S1 exact Stop diagnostics with explicit deterministic precedence (`Absent`/`InProgress`/`Stale`/`Failed`, then `Schema`, `Scope`, `Policy`, `Partial`/`Ambiguous`, `Comparable`) and visible fail-open, with silent Off mode. S2 atomic publication fenced by root, session, and generation, plus the pre-edit epoch check. S3 schema, scope, policy, and per-entity comparability. S4 repeatable verdicts and excess-growth gating across both under-limit and over-limit baselines. `ClaimSettles` checks progress separately under weak fairness of read, publish, timeout, or failure. | Two workers, two files with one edit each, generations 1–2, three root/session keys with at most one context switch, baseline metrics 9 and 15 at threshold 10 (producing 9/12/15 and 15/12/18 after edits), v1 and v2 snapshots, nine settings records, and three current-evidence kinds |
| `ClonePipeline` | C1 language and role isolation, production priority, and all buckets closed with completion or an explicit failure reason before leaving Scan. C2 retained antichain and one same-class retained parent covering each subsumed group. C3 independent expected-coverage derivation from both member spans before display pruning and exclusion of non-code lines. C4 equivalent paired runs over permuted discovery, deterministic work-before-byte budget precedence, identical truncation reasons and balances, no overdraft, no cross-cut pair, and same-file nonoverlap. | Four language/role buckets, 12 file IDs, 14 seed records, three discovery orders, work limits 5/12/26, byte limits 3/7/16, posting caps 6/2/2/2, width and code-line minima of 2, and display cap 1 per bucket |

| Model | Generated states | Distinct states | Depth | Coverage entries | Errors |
| --- | ---: | ---: | ---: | ---: | ---: |
| `SlopSession` | 5,857,562 | 1,063,480 | 25 | 329 (0 unhit) | 0 |
| `ClonePipeline` | 6,738 | 3,648 | 33 | 3,143 (0 unhit) | 0 |

Every reported TLC coverage entry had at least one hit in both runs.

### Seeded faults

Each row is a fresh TLC run with a single local edit to a temporary model
copy. The original config and invariants stay enabled. To reproduce, copy the
model and config into a fresh temporary directory, apply the row's edit, and
run the same Java command there with `-workers 1 -fp 0 -seed 0`, omitting
`-coverage 1`. TLC exited 12 for invariant violations and 13 for the temporal
violation. Counts describe the search stopped at the counterexample.

| Edit in the temporary copy | Caught by | Generated | Distinct | Depth | Counterexample |
| --- | --- | ---: | ---: | ---: | --- |
| Remove generation equality from `OwnsSlot` | S2 | 65,473 | 20,520 | 8 | Worker 1 publishes generation 1 after timeout and worker 2's generation 2 claim. |
| Remove key equality from `OwnsSlot` | S2 | 60,457 | 19,104 | 8 | Worker 1 publishes into another session's generation 1 claim. |
| Replace the intended-epoch guard in `Publish` with `TRUE` | S2 | 18,379 | 6,444 | 7 | A snapshot containing file epochs `<<1, 0>>` becomes Ready. |
| Delete the version branch in `ComparisonReason` | S1 | 645 | 416 | 4 | A legacy snapshot loses its schema failure report at Stop. |
| Swap version check ahead of status check in `ComparisonReason` | S1 | 6 | 6 | 2 | An absent snapshot reports `Schema` instead of `Absent` despite overlapping version mismatch. |
| Swap scope check ahead of version check in `ComparisonReason` | S1 | 645 | 416 | 4 | A legacy snapshot with Test scope reports `Scope` instead of `Schema`. |
| Swap evidence-kind check ahead of scope check in `ComparisonReason` | S1 | 26,365 | 8,873 | 7 | A Ready snapshot with Test scope and Partial evidence reports `Partial` instead of `Scope`. |
| Change the scope reason to `Absent` | S1 | 26,356 | 8,864 | 7 | A Ready snapshot reports absence for an incompatible scope. |
| Change the policy reason to `Absent` | S1 | 26,364 | 8,872 | 7 | A Ready snapshot reports absence for an incompatible policy. |
| Change the partial-evidence reason to `Absent` | S1 | 26,366 | 8,874 | 7 | Stop reports absence for partial current evidence. |
| Change the ambiguous-evidence reason to `Absent` | S1 | 26,375 | 8,883 | 7 | Stop reports absence for ambiguous current evidence. |
| Render `Comparable` as `Absent` without changing the comparison | S1 | 26,357 | 8,865 | 7 | A numeric comparison reports absence. |
| Render a reason in Off mode | S1 | 12 | 12 | 2 | An Off Stop emits an absence diagnostic. |
| Permit comparison on a `Scope` mismatch | S1 | 26,356 | 8,864 | 7 | Stop compares evidence while reporting an incompatible scope. |
| Set the reported comparison flag to `FALSE` | S3 | 26,357 | 8,865 | 7 | Stop suppresses the flag on a comparable v2 snapshot. |
| Raise the regression threshold inside `StopResult` to 12 | S4 | 67,468 | 20,995 | 8 | One edit gives CC 12 and an incorrect Pass at threshold 10. |
| Delete `evidence.metric > snapshot.payload.metric` from `StopResult` | S4 | 40,412 | 13,130 | 7 | An over-limit baseline (15) without growth (15 or 12) erroneously returns Block. |
| Require `attempt = 1` in the active branch of the Stop verdict | S4 | 156,015 | 44,694 | 9 | Two Stops with identical inputs give Block then Pass. |
| Delete `WF_vars(Settle)` from `Spec` | ClaimSettles | 100,778 | 30,168 | 8 | An in-progress claim can stutter indefinitely. |
| Allow `Scan` to enter `Cover` while `slot <= Len(RoleOrder)` | C1 | 28 | 28 | 2 | The pipeline enters `Cover` with all four buckets still `Unrun`. |
| Change the child-member quantifier in `Subsumes` from universal to existential | C2 | 3,082 | 1,801 | 12 | A group sharing just one covered member loses its independent peer. |
| Remove the match-class check from `Subsumes` | C2 | 4,012 | 2,284 | 14 | Exact seed 1 discards the geometrically contained renamed seed 14. |
| Move both Test buckets ahead of Source in `RoleOrder` | C1 | 28 | 28 | 2 | The Rust test bucket starts before either source bucket concludes. |
| Interleave Test and Source in `RoleOrder` with `<<1, 3, 2, 4>>` | C1 | 190 | 163 | 4 | The Rust test bucket starts before Python Source concludes. |
| Copy a later failure into the completed Rust Source status in `CloseBucket` | C1 | 1,780 | 1,108 | 9 | The Python Source budget failure relabels the completed Rust Source bucket. |
| Overwrite `covered` in the Prune branch of `Advance` using `Coverage(Display(kept[b]))` | C3 | 3,082 | 1,801 | 12 | The display limit drops qualified peer coverage. |
| Remove the eligible line intersection from `CodeLines` | C3 | 2,632 | 1,564 | 11 | Seed 3 counts the non-code line `<<3, 2>>` as covered. |
| Drop the second member (`fileB`/`startB`) from `Coverage` spans | C3 | 1,162 | 757 | 8 | Published coverage omits member B points such as `<<2, 0>>` for seed 1. |
| Replace `Coverage` spans with `{}` | C3 | 1,162 | 757 | 8 | Published coverage collapses to empty sets despite qualified pairs. |
| Change `Position` half-open `m.lo..(m.hi - 1)` to inclusive `m.lo..m.hi` | C3 | 1,162 | 757 | 8 | Published coverage over-counts each span's exclusive end offset. |
| Select the earliest discovered pending ID in `ScanBucket` | C4 | 87 | 86 | 3 | The two runs charge different seeds at the same step. |
| Remove the first member's segment-end cap in `Reach` | C4 | 472 | 346 | 5 | Seed 4 emits a span across file 1's cut. |
| Remove the same-file cap from `Reach` | C4 | 1,924 | 1,189 | 9 | Seed 6 emits overlapping spans in file 4. |

## Tier 3 verification inventory

Lean 4 (`leanprover/lean4:v4.37.1`, pure core library with zero external
dependencies) proves the unbounded finite-sequence theorems below with zero
`sorry`, zero `native_decide`, and only standard Lean axioms (`propext`,
`Classical.choice`, `Quot.sound`), verified by both `lake build` and
`lake env leanchecker --fresh HookahFormal`.

| Module | Theorems | Contract |
| --- | --- | --- |
| `HookahFormal.Baker` (L1) | `length_prev`, `clamped_substring_lemma`, `left_signature_equiv`, `renaming_inverse_on_support`, `prev_eq_iff_bijection`, `rolling_hash_slide_correction`, `maximal_diagonal_completeness` | Parameterized `prev` bijection equivalence, clamped substrings, exact `k * B^(w-k)` modulo `2^64` slide correction using the shared `2^32 + sym` fixed-symbol convention, full-window left-signature equivalence, and maximal diagonal enumeration completeness |
| `HookahFormal.Intervals` (L2) | `mem_mergeIntervals_iff`, `mergeIntervals_pairwise_disjoint_sorted`, `covered_iff`, `mergedLen_eq_card_union`, `mem_coveredEligible_iff`, `eligible_coverage_bound` | Half-open `[lo, hi)` union preservation, strict disjoint sorted output, exact union cardinality, and eligible file-tagged coverage bound `0 <= covered <= eligible` |
| `HookahFormal.CfgKleene` (L3) | `evalKleene_sound_true`, `evalKleene_sound_false`, `evalKleene_test_always_false`, `removal_preserves_non_test_code` | Soundness of Strong Kleene 3-valued `cfg` evaluation for all fuel depths and Boolean completions with `test = false`, atomic `test` evaluation before fuel exhaustion, and non-test code retention |

## Runtime obligations

The SMT model covers the specified arithmetic and decision predicates. The
Baker oracle covers its finite syntactic corpus. TLC covers the configured
state spaces with abstract scanner transitions, budget charges, and atomic
storage updates. The seeded traces demonstrate model sensitivity to deliberate
faults.

Rust tests must connect these checks to scanner identities, token and line
fidelity, widened arithmetic, resource accounting, disk/schema compatibility,
and actual asynchronous baseline publication. Rust fixtures or fakes must
exercise the corresponding failure traces once the v2 paths exist. Project
gates, Rust mutation testing, and cold-start benchmarks remain release
obligations.
