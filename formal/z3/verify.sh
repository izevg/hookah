#!/bin/sh
set -eu

cd "$(dirname "$0")/../.."

# Z3 has a per-query timeout. An inconclusive query prints "unknown" and
# cannot match the expected output. The final dot preserves terminal newlines
# through command substitution so that extra or missing lines also fail.
expected_verdicts=$(cat <<'EOF'
unsat
unsat
unsat
unsat
unsat
unsat
unsat
unsat
unsat
unsat
sat
sat
sat
sat
unsat
unsat
unsat
unsat
unsat
sat
unsat
unsat
.
EOF
)
if ! verdicts=$(z3 -in -smt2 < formal/z3/evidence_policy.smt2 && printf .); then
    printf 'Z3 failed.\n%s\n' "$verdicts" >&2
    exit 1
fi
if [ "$verdicts" != "$expected_verdicts" ]; then
    printf 'Z3 verdict mismatch.\n%s' "${verdicts%.}" >&2
    exit 1
fi

expected_counts=$(cat <<'EOF'
406901 93025 328125 234381
98415
2187 7840 2880 4
4294967299 637459092457193373 15472079738653884805
.
EOF
)
if ! counts=$(python3 formal/z3/baker_oracle.py && printf .); then
    printf 'Baker oracle failed.\n%s\n' "$counts" >&2
    exit 1
fi
if [ "$counts" != "$expected_counts" ]; then
    printf 'Baker oracle count mismatch.\n%s' "${counts%.}" >&2
    exit 1
fi

printf 'Z3 verdicts\n%sBaker oracle counts\n%s' "${verdicts%.}" "${counts%.}"
