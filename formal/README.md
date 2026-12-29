# Formal verification for native slop v2

The models formalize the signed v2 policy against the charter's reviewed revision
`501b834b0b4c6af3c880de0786578bf83bb2b8c8`. The Rust runtime has a separate
refinement obligation.

| Tier | Artifact | Scope |
| --- | --- | --- |
| 1 | [Z3 and Baker oracle](z3/) | Scalar policy, checked arithmetic, and finite independent matching checks |
| 2 | [TLA+ and TLC](tla/) | Bounded session interleavings and resource-limited clone search |
| 3 | [Lean 4](lean/) | Separate lane for general finite-sequence proofs |

## Reproduce locally

Run from the repository root with Z3, Python 3.13, Java 21, and the Specular Lite
TLC jar already available. The recorded run used Z3 5.4.2, Python 3.13.18,
Temurin 21.0.13.1, and TLC revision `52a6ba2` from `tla2tools-1.8.0.jar`.

```sh
set -eu
bash formal/z3/verify.sh

export PATH="$HOME/.local/share/mise/shims:$PATH"
tlc_work=$(mktemp -d)
trap 'rm -rf "$tlc_work"' EXIT
for model in SlopSession ClonePipeline; do
    java -XX:+UseParallelGC -cp "$HOME/.cache/specular-lite/tla2tools-1.8.0.jar" \
        tlc2.TLC -deadlock -workers auto -noGenerateSpecTE \
        -metadir "$tlc_work/$model" \
        -config "formal/tla/$model.cfg" "formal/tla/$model.tla"
done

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
tagged encoding and search. The oracle prints these three lines.

```text
406901 93025 328125 234381
98415
2187 7840 2880 4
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

## Tier 2 verification inventory

| Model | Checked contract | Finite bounds |
| --- | --- | --- |
| `SlopSession` | S1 visible fail-open, with silent Off mode. S2 atomic publication fenced by root, session, and generation, plus the pre-edit epoch check. S3 schema, scope, policy, and per-entity comparability. S4 repeatable verdicts for identical inputs. `ClaimSettles` checks progress separately under weak fairness of read, publish, timeout, or failure. | Two workers, two files with one edit each, generations 1–2, three root/session keys with at most one context switch, v1 and v2 snapshots, nine settings records, and three current-evidence kinds |
| `ClonePipeline` | C1 language and role isolation and production priority. C2 retained antichain and one retained parent covering each subsumed group. C3 coverage of all qualified pair members before display pruning. C4 equivalent paired runs over permuted discovery, identical truncation reasons and balances, no overdraft, no cross-cut pair, and same-file nonoverlap. | Four language/role buckets, 12 file IDs, 13 seed records, three discovery orders, work limits 5/12/26, byte limits 3/7/14, posting caps 5/2/2/2, width and code-line minima of 2, and display cap 1 per bucket |

| Model | Generated states | Distinct states | Depth | Errors |
| --- | ---: | ---: | ---: | ---: |
| `SlopSession` | 2,928,781 | 531,740 | 25 | 0 |
| `ClonePipeline` | 6,714 | 3,636 | 31 | 0 |

### Seeded faults

Each row is a fresh TLC run with a single local edit to a temporary model
copy. The original config and invariants stay enabled. To reproduce, copy the
model and config into a fresh temporary directory, apply the row's edit, and
run the same Java command there with `-workers 1 -fp 0 -seed 0` and the copied
paths. TLC exited 12 and reported the indicated invariant and trace for every
row. Counts describe the search stopped at the counterexample.

| Edit in the temporary copy | Caught by | Generated | Distinct | Depth | Counterexample |
| --- | --- | ---: | ---: | ---: | --- |
| Remove generation equality from `OwnsSlot` | S2 | 43,089 | 13,408 | 8 | Worker 1 publishes generation 1 after timeout and worker 2's generation 2 claim. |
| Remove key equality from `OwnsSlot` | S2 | 38,073 | 11,992 | 8 | Worker 1 publishes into another session's generation 1 claim. |
| Replace the intended-epoch guard in `Publish` with `TRUE` | S2 | 10,047 | 3,594 | 7 | A snapshot containing file epochs `<<1, 0>>` becomes Ready. |
| Delete the version case in `ComparisonReason` | S1 | 389 | 271 | 4 | A legacy snapshot loses its schema failure report at Stop. |
| Require `attempt = 1` in the active branch of the Stop verdict | S4 | 101,625 | 28,655 | 9 | Two Stops with identical inputs give Block then Pass. |
| Change the child-member quantifier in `Subsumes` from universal to existential | C2 | 3,082 | 1,801 | 12 | A group sharing just one covered member loses its independent peer. |
| Move both Test buckets ahead of Source in `RoleOrder` | C1 | 28 | 28 | 2 | The Rust test bucket starts before either source bucket concludes. |
| Copy a later failure into the completed Rust Source status in `CloseBucket` | C1 | 2,692 | 1,597 | 11 | A later cap relabels the completed source bucket. |
| Overwrite `covered` in the Prune branch of `Advance` using `Coverage(Display(kept[b]))` | C3 | 3,082 | 1,801 | 12 | The display limit drops qualified peer coverage. |
| Select the earliest discovered pending ID in `ScanBucket` | C4 | 87 | 86 | 3 | The two runs charge different seeds at the same step. |
| Remove the first member's segment-end cap in `Reach` | C4 | 472 | 346 | 5 | Seed 4 emits a span across file 1's cut. |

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
