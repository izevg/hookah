#!/usr/bin/env bash
# Reproduces the stop-hook mutation testing demo against a temporary copy of fixture/.
# Usage: samples/demo/run-demo.sh [--save-logs]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/../.." && pwd -P)
fixture="$here/fixture"
logs_dir="$here/logs"
save_logs=0

for arg in "$@"; do
  case "$arg" in
    --save-logs) save_logs=1 ;;
    -h | --help)
      sed -n '2,3p' "$0"
      exit 0
      ;;
    *)
      printf 'unknown argument: %s\n' "$arg" >&2
      exit 1
      ;;
  esac
done

mise_bin="${MISE:-$HOME/.local/bin/mise}"
if [ ! -x "$mise_bin" ] && command -v mise >/dev/null 2>&1; then
  mise_bin=$(command -v mise)
fi

with_tools() {
  local cwd=$PWD
  if [ -x "$mise_bin" ]; then
    # shellcheck disable=SC2016
    (cd "$repo" && "$mise_bin" exec -- sh -c 'cd "$0" && exec "$@"' "$cwd" "$@")
  else
    "$@"
  fi
}

resolve_hookah() {
  if [ -n "${HOOKAH_BIN:-}" ]; then
    printf '%s\n' "$HOOKAH_BIN"
    return
  fi
  if [ -x "$repo/target/release/hookah" ]; then
    printf '%s\n' "$repo/target/release/hookah"
    return
  fi
  if command -v hookah >/dev/null 2>&1; then
    command -v hookah
    return
  fi
  printf 'building hookah release binary (set HOOKAH_BIN to skip)\n' >&2
  with_tools cargo build --release --quiet --manifest-path "$repo/Cargo.toml"
  printf '%s\n' "$repo/target/release/hookah"
}

if ! with_tools cargo mutants --version >/dev/null 2>&1; then
  printf 'error: cargo-mutants is required for this demo (run mise install or cargo install --locked cargo-mutants)\n' >&2
  exit 1
fi

hookah_bin=$(resolve_hookah)
case "$hookah_bin" in
  /*) ;;
  *) hookah_bin="$PWD/$hookah_bin" ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
work_real=$(cd "$work" && pwd -P)
demo_root="$work_real/demo-project"
mkdir -p "$demo_root"
cp -R "$fixture/." "$demo_root/"

export HOOKAH_BASELINE_FOREGROUND=1
export HOOKAH_NO_UPDATE=1
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

git_cmd() {
  git -c user.name=demo -c user.email=demo@example.invalid -c core.autocrlf=false "$@"
}

(
  cd "$demo_root"
  git init -q -b main
  git add -A
  git_cmd commit -q -m "pristine"
)

normalize_output() {
  local text
  text=$(cat)
  text=${text//$'\r'/}
  text=${text//"$demo_root"/<demo-root>}
  text=${text//"$work"/<demo-root>}
  printf '%s\n' "$text"
}

stop_code=0
capture_stop_hook() {
  local out_file=$1
  local payload
  payload=$(printf '{"hook_event_name":"Stop","stop_hook_active":false,"cwd":"%s"}' "$demo_root")
  stop_code=0
  (
    cd "$demo_root"
    printf '%s' "$payload" | with_tools "$hookah_bin" hook claude
  ) >"$work/stdout" 2>"$work/stderr" || stop_code=$?
  {
    printf 'command: hookah hook claude (Stop payload)\n'
    printf 'exit: %d\n' "$stop_code"
    printf '%s\n' '--- stdout'
    cat "$work/stdout"
    printf '%s\n' '--- stderr'
    cat "$work/stderr"
  } | normalize_output >"$out_file"
}

# Only edit lines inside the inline #[cfg(test)] module so hookah classifies
# src/lib.rs as a test edit and invokes cargo-mutants against it.
cat <<'EOF' >"$demo_root/src/lib.rs"
/// Returns the discount percentage for an order based on subtotal and account age.
///
/// Orders of at least 10,000 cents from accounts at least 12 months old receive 10%.
/// All other orders receive 0%.
pub fn discount_percent(order_cents: u64, loyalty_months: u32) -> u8 {
    if order_cents < 10_000 || loyalty_months < 12 {
        0
    } else {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::discount_percent;

    #[test]
    fn small_new_order_gets_no_discount() {
        let actual = discount_percent(0, 0);
        assert_eq!(actual, 0);
    }

    #[test]
    fn eligible_order_gets_discount() {
        let actual = discount_percent(25_000, 24);
        assert_eq!(actual, 10);
    }
}
EOF

printf 'Step 1: running cargo test with weak interior-only test\n'
step1_code=0
(
  cd "$demo_root"
  with_tools cargo test
) >"$work/stdout" 2>"$work/stderr" || step1_code=$?
{
  printf 'command: cargo test\n'
  printf 'exit: %d\n' "$step1_code"
  printf '%s\n' '--- stdout'
  cat "$work/stdout"
  printf '%s\n' '--- stderr'
  cat "$work/stderr"
} | normalize_output >"$work/without-hookah.log"

if [ "$step1_code" -ne 0 ]; then
  cat "$work/without-hookah.log" >&2
  printf 'FAIL: expected cargo test to pass in step 1, got exit %d\n' "$step1_code" >&2
  exit 1
fi
printf '  exit %d (cargo test passed despite missing boundary checks)\n' "$step1_code"

printf 'Step 2: running hookah stop hook against the same weak test\n'
capture_stop_hook "$work/with-hookah-caught.log"
step2_code=$stop_code
if [ "$step2_code" -ne 2 ]; then
  cat "$work/with-hookah-caught.log" >&2
  printf 'FAIL: expected hookah stop hook to exit 2, got exit %d\n' "$step2_code" >&2
  exit 1
fi
if ! grep -q '\[mutation\] mutant survived:' "$work/with-hookah-caught.log"; then
  cat "$work/with-hookah-caught.log" >&2
  printf 'FAIL: expected surviving mutant findings in step 2 output\n' >&2
  exit 1
fi
printf '  exit %d (hookah caught surviving mutants)\n' "$step2_code"

cat <<'EOF' >"$demo_root/src/lib.rs"
/// Returns the discount percentage for an order based on subtotal and account age.
///
/// Orders of at least 10,000 cents from accounts at least 12 months old receive 10%.
/// All other orders receive 0%.
pub fn discount_percent(order_cents: u64, loyalty_months: u32) -> u8 {
    if order_cents < 10_000 || loyalty_months < 12 {
        0
    } else {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::discount_percent;

    #[test]
    fn small_new_order_gets_no_discount() {
        let actual = discount_percent(0, 0);
        assert_eq!(actual, 0);
    }

    #[test]
    fn eligible_order_gets_discount() {
        let actual = discount_percent(25_000, 24);
        assert_eq!(actual, 10);
    }

    #[test]
    fn exact_minimum_order_and_loyalty_gets_discount() {
        let actual = discount_percent(10_000, 12);
        assert_eq!(actual, 10);
    }

    #[test]
    fn order_below_minimum_gets_no_discount() {
        let actual = discount_percent(9_999, 12);
        assert_eq!(actual, 0);
    }

    #[test]
    fn loyalty_below_minimum_gets_no_discount() {
        let actual = discount_percent(10_000, 11);
        assert_eq!(actual, 0);
    }
}
EOF

printf 'Step 3: running hookah stop hook after adding boundary assertions\n'
capture_stop_hook "$work/with-hookah-fixed.log"
step3_code=$stop_code
if [ "$step3_code" -ne 0 ]; then
  cat "$work/with-hookah-fixed.log" >&2
  printf 'FAIL: expected hookah stop hook to exit 0 after fix, got exit %d\n' "$step3_code" >&2
  exit 1
fi
printf '  exit %d (all mutants killed)\n' "$step3_code"

if [ "$save_logs" -eq 1 ]; then
  mkdir -p "$logs_dir"
  cp "$work/without-hookah.log" "$logs_dir/without-hookah.log"
  cp "$work/with-hookah-caught.log" "$logs_dir/with-hookah-caught.log"
  cp "$work/with-hookah-fixed.log" "$logs_dir/with-hookah-fixed.log"
  printf 'saved logs to %s\n' "$logs_dir"
fi
