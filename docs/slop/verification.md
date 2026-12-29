# Formal verification

The [formal suite](../../formal/) checks the v2 policy, session protocol, and clone algorithms
at three levels. The [verification inventory](../../formal/README.md) records the reviewed
revision, model bounds, tool versions, and seeded faults.

## Refuted hypotheses

| Hypothesis | Counterexample or result |
| --- | --- |
| A weighted composite score out of 100 can combine density and absolute debt while preserving all desired gate properties. | `Z1.1` shows that adding clean exposure strictly dilutes positive debt density. `Z1.2` shows that scale invariance, neutrality under adding clean exposure, and strict debt sensitivity are incompatible. [SMT queries 1 and 2](../../formal/z3/evidence_policy.smt2) |
| The legacy `0.1.0-provisional` score reliably signals how severe a single over-limit function is. | In the isolated positive-SLOC case with the other dimensions zero, CC 11 and CC 1,000,000 at a limit of 10 both give 24/100. `Z3` checks the conditional real-arithmetic formula with `ln(21/20)` enclosed in `[1/21, 1/20]`. The 24/100 ceiling applies to this case. [SMT query 8](../../formal/z3/evidence_policy.smt2) |
| Blind token-class normalization is sufficient for detecting renamed clones. | Two occurrences of the same name and two occurrences of distinct names collapse under an identifier-only tag. They belong to different renaming orbits. The exhaustive oracle distinguishes them, and `prev_eq_iff_bijection` proves the general equivalence for tagged `prev()`. [Baker oracle](../../formal/z3/baker_oracle.py) · [Baker proof](../../formal/lean/HookahFormal/Baker.lean) |
| Measuring physical-line spans after display pruning gives clone coverage. | Two 101-line members with two eligible code lines each can appear to cover 202 lines when the eligible-line count is four. Pruning can also drop a covered peer. The `C3` fault controls catch both counting non-code lines and recomputing coverage from displayed groups. [TLA+ model](../../formal/tla/ClonePipeline.tla) · [Seeded faults](../../formal/README.md#seeded-faults) |
| Post-edit lexical split credit can reliably link new helpers to the repaired function. | In `p(c)`, the parameter `c` can shadow an unrelated global `c(z)`, so a spelling match can award credit to the wrong function. A CC-based allowance can also be inflated with CC-1 dummy helpers. At limit 10, the standalone witnesses `22 -> 1, 21` and `22 -> 10, 19, 1×5` still flag the new over-limit function. The SMT queries model the metric outcomes. The shadowing example explains the rejected lexical assumption. [SMT queries 13 and 14](../../formal/z3/evidence_policy.smt2) |

## Proven invariants and bounds

| Tier | Recorded result | What the artifacts establish |
| --- | --- | --- |
| 1. Z3 5.4.2 and Python Baker oracle | The [runner](../../formal/z3/verify.sh) checks 22 SMT queries (17 UNSAT proofs and 5 SAT witnesses) with a 5-second per-query timeout. The oracle exhaustively enumerates identifier permutations within its finite corpora. The vectors `4294967299`, `637459092457193373`, and `15472079738653884805` agree across the Python oracle, the Lean `hash64 31` convention, and the Rust hash test. | `Z1` proves the scalar incompatibility and rate noninterference. `Z2` proves the excess properties, including growth equivalence. `Z3` checks the historical conditional score. `Z4` checks standalone gate behavior, comparability, budget admission, percentile indices, interval width, and checked arithmetic. Its SAT cases witness the boundary examples and u32 wrap. `Z5` checks tagged matching, clamping, sliding hashes, predecessor checks, maximal pairs, and deterministic corpus search within the enumerated bounds. [SMT suite](../../formal/z3/evidence_policy.smt2) · [Oracle](../../formal/z3/baker_oracle.py) · [Rust vectors](../../crates/slop/src/clones/tests/oracle.rs) |
| 2. Specular Lite TLA+ / TLC | `SlopSession` generated 5,857,562 states, 1,063,480 distinct. `ClonePipeline` generated 6,738 states, 3,648 distinct. TLC detected all 33 seeded faults across the two models. | `SlopSession` checks diagnostic precedence (`S1`), publication fencing and pre-edit epochs (`S2`), comparability (`S3`), repeatable structural verdicts (`S4`), and progress under weak fairness (`ClaimSettles`). `ClonePipeline` checks bucket isolation and closure (`C1`), retained antichains and same-class subsumption (`C2`), eligible coverage before pruning (`C3`), and deterministic budget behavior, segment bounds, and nonoverlap (`C4`). [SlopSession](../../formal/tla/SlopSession.tla) · [ClonePipeline](../../formal/tla/ClonePipeline.tla) · [Finite bounds](../../formal/README.md#tier-2-verification-inventory) |
| 3. Lean 4.37.1 | 17 public theorems (71 theorems total including private helpers). The recorded run used `lake build` and `lake env leanchecker --fresh HookahFormal`. The proofs use only `propext`, `Classical.choice`, and `Quot.sound`, with zero `sorry`. | `L1` proves parameterized matching and its algorithms for finite sequences, including `prev_eq_iff_bijection`, `clamped_substring_lemma`, `left_signature_equiv`, `rolling_hash_slide_correction`, and `maximal_diagonal_completeness`. `L2` proves half-open union preservation and exact eligible coverage bounds, including `mem_mergeIntervals_iff`, `mergedLen_eq_card_union`, and `eligible_coverage_bound`. `L3` proves Strong Kleene `cfg` soundness under `test = false` and non-test code retention via `evalKleene_sound_true`, `evalKleene_sound_false`, `evalKleene_test_always_false`, and `removal_preserves_non_test_code`. [Baker](../../formal/lean/HookahFormal/Baker.lean) · [Intervals](../../formal/lean/HookahFormal/Intervals.lean) · [CfgKleene](../../formal/lean/HookahFormal/CfgKleene.lean) |

## Verification boundaries

Z3 proves the stated arithmetic and decision predicates under their premises. The Python
oracle checks finite corpora independently of the tagged matcher. TLC checks the configured
state spaces with abstract scanner steps, budget charges, and atomic publication. Its
`Stale` baseline state is explicit in the model. The Rust store reports an expired claim as
`Failed`. Lean proves the finite-sequence and `cfg` theorems for their abstract definitions
without a corpus size bound.

The Rust implementation has a separate obligation to match these specifications. Rust unit
and integration tests cover scanner identities and token and line fidelity, unified source
and test role classification across phases, malformed input, bounded interval allocation and
prefix retention under bucket caps, schema disjointness and session ownership, claim-bound
pre-edit content-digest coherence, asynchronous baseline publication, and live producer-to-editor
wire compatibility (including nullable `max_cc` and `language` fields). Mutation testing checks
the tests' sensitivity to implementation changes. Cold-start benchmarks and live runs check
latency. The formal results do not establish those runtime properties.

## Reproduce locally

Run from the repository root with Z3, Python 3.13, Java 21, the Specular Lite TLC jar, and
Lean 4.37.1 installed. The following commands match the
[formal suite instructions](../../formal/README.md#reproduce-locally).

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
