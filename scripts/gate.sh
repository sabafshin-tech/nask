#!/usr/bin/env bash
# Integrate-gate runner. Runs the quality gates as one command, never reports
# a gate that did not run as a pass, and leaves a result record under
# target/gate/. The step set below is the definition; this script runs it.
#
# The exit status is the verdict and the summary on stdout is the evidence.
# Interface and exit codes: scripts/gate.sh --help

set -u

STEPS="fmt clippy test doc placement audit deny"
KEEP_RUNS=20

usage() {
  cat <<EOF
Usage:
  scripts/gate.sh [-j N] [--skip STEP[,STEP...]] [STEP...]
  scripts/gate.sh --latest
  scripts/gate.sh --help

Run the integrate gate and record the result. The exit status is the verdict:
0 only when every selected step ran and passed. The step set below is the
definition; this script runs it.

Steps (always run in this order):
  fmt        cargo fmt --all -- --check
  clippy     cargo clippy --workspace --all-targets [-j N] -- -D warnings
  test       cargo test --workspace --no-fail-fast [-j N]
  doc        RUSTDOCFLAGS="-D warnings" cargo doc --no-deps [-j N]
  placement  cargo xtask placement     (the placement parity gate; needs node)
  audit      cargo audit
  deny       cargo deny check

Options:
  STEP...        run only the named steps (default: all seven)
  --skip LIST    leave out steps; comma-separated, repeatable
  -j, --jobs N   jobs for the cargo steps that take -j (default: unset;
                 cargo chooses from the machine it runs on)
  --latest       print the newest recorded summary; runs nothing
  -h, --help     print this help

Step results:
  pass         the step ran and exited 0
  fail         the step ran and exited non-zero
  unrunnable   no verdict: the command could not be executed (exit 126 or 127),
               a required tool is missing, or the run was interrupted
  skipped      the step was not selected
  Only pass counts as passing; unrunnable is never a pass.

Exit codes:
  0  every selected step ran and passed
  1  at least one step failed (outranks 3 when both occur)
  2  usage error
  3  no verdict: a required tool is missing or unusable, a step was unrunnable,
     the record could not be written, or --latest found no finished run
  4  busy: another gate run holds the lock (--latest: that run is in progress)
  129, 130, 143  interrupted by SIGHUP, SIGINT or SIGTERM (128 plus the signal)

Record (gitignored, under target/):
  target/gate/latest.summary   summary of the newest run (symlink)
  target/gate/latest.log       full output of the newest run (symlink)
  target/gate/run-*.summary and run-*.log   the $KEEP_RUNS most recent runs
  The summary is what this script prints on stdout. It names the commit, the
  working-tree state, the tool versions and one STEP line per step, and closes
  with a line of this shape:
    DONE fails=<n> verdict=<word> pass=<n> fail=<n> unrunnable=<n> skipped=<n>
         scope=<full|partial> tree=<clean|dirty|unknown> exit=<code> ...
  fails counts every selected step that did not pass. scope=full means all
  six steps were selected. tree=dirty means uncommitted changes were present,
  so the result describes the working tree rather than the commit.

Tools:
  cargo, rustc, rustfmt and clippy come from PATH. When PATH cannot supply
  them, the toolchain pinned in rust-toolchain.toml is used from
  \${RUSTUP_HOME:-\$HOME/.rustup}/toolchains/<channel>-*/bin. cargo-audit and
  cargo-deny must be on PATH (mise install) when the audit and deny steps are
  selected; node must be on PATH when the placement step is selected. Every
  tool the selected steps need is checked before any step runs; a missing
  tool stops the run (exit 3).

One run at a time: a second run is refused (exit 4) while the lock under
target/gate/ is held. flock (util-linux) is required.

Async use:
  Start the script itself as the background or async command, so its exit
  status is the verdict; a wrapper that discards the status hides failures.
  If the call that started it times out, re-attach without re-running:
    scripts/gate.sh --latest   exit 4 while running, else the run's exit code
EOF
}

die_usage() {
  printf 'gate: %s\nTry '\''scripts/gate.sh --help'\''.\n' "$1" >&2
  exit 2
}

is_step() {
  case " $STEPS " in
    *" $1 "*) return 0 ;;
  esac
  return 1
}

# --- arguments ---------------------------------------------------------------

jobs=
jobs_set=0
mode=run
wanted=" "
skipped=" "
extras=0

while [ $# -gt 0 ]; do
  case $1 in
    -h | --help)
      usage
      exit 0
      ;;
    --latest)
      mode=latest
      ;;
    -j | --jobs)
      [ $# -ge 2 ] || die_usage "$1 needs a value"
      jobs=$2
      jobs_set=1
      extras=1
      shift
      ;;
    --jobs=*)
      jobs=${1#--jobs=}
      jobs_set=1
      extras=1
      ;;
    -j?*)
      jobs=${1#-j}
      jobs_set=1
      extras=1
      ;;
    --skip)
      [ $# -ge 2 ] || die_usage "--skip needs a list of steps"
      skipped="$skipped${2//,/ } "
      extras=1
      shift
      ;;
    --skip=*)
      list=${1#--skip=}
      skipped="$skipped${list//,/ } "
      extras=1
      ;;
    -*)
      die_usage "unknown option: $1"
      ;;
    *)
      wanted="$wanted$1 "
      extras=1
      ;;
  esac
  shift
done

if [ "$mode" = latest ] && [ "$extras" -ne 0 ]; then
  die_usage "--latest takes no other arguments"
fi

if [ "$jobs_set" -eq 1 ]; then
  case $jobs in
    '' | *[!0-9]* | 0*)
      die_usage "--jobs needs a positive integer, got \"$jobs\""
      ;;
  esac
fi

for name in $wanted $skipped; do
  is_step "$name" || die_usage "unknown step \"$name\" (steps: $STEPS)"
done

SELECTED=""
for step in $STEPS; do
  if [ -n "${wanted// /}" ]; then
    case $wanted in
      *" $step "*) ;;
      *) continue ;;
    esac
  fi
  case $skipped in
    *" $step "*) continue ;;
  esac
  SELECTED="$SELECTED $step"
done
SELECTED=${SELECTED# }
if [ "$mode" = run ] && [ -z "$SELECTED" ]; then
  die_usage "no steps selected: every step was skipped"
fi

die_env() {
  printf 'gate: %s\n' "$1" >&2
  exit 3
}

say() {
  printf '%s\n' "$*" >&2
}

now() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

# Read-only git query; it never takes optional locks and never inherits the
# run lock descriptor, so a helper daemon it starts cannot pin the lock.
git_q() {
  git --no-optional-locks "$@" 2>/dev/null 9>&-
}

# --- repository root ---------------------------------------------------------

script=${BASH_SOURCE[0]}
case $script in
  */*) script_dir=${script%/*} ;;
  *) script_dir=. ;;
esac
ROOT=$(CDPATH='' cd -- "$script_dir/.." && pwd) || die_env "cannot resolve the repository root from $script"
[ -f "$ROOT/Cargo.toml" ] || die_env "$ROOT is not a cargo workspace root (no Cargo.toml)"
cd "$ROOT" || die_env "cannot enter $ROOT"

OUT=$ROOT/target/gate
LOCK=$OUT/lock
CHANNEL=$(sed -n 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/rust-toolchain.toml" 2>/dev/null | head -n 1)

# True when another process holds the run lock.
lock_is_held() {
  command -v flock >/dev/null 2>&1 || return 1
  (flock -w 0.2 -E 99 8) 8>>"$LOCK" 2>/dev/null
  [ $? -eq 99 ]
}

# Print the newest recorded summary without running anything; the exit status
# is the recorded run's status, 4 while it is still running, 3 when it never
# finished or does not exist.
show_latest() {
  local summary=$OUT/latest.summary last code info=""
  [ -e "$summary" ] || die_env "no gate run has been recorded yet (expected $summary)"
  cat "$summary"
  last=$(grep '^DONE ' "$summary" | tail -n 1)
  if [ -n "$last" ]; then
    code=$(printf '%s\n' "$last" | sed -n 's/.* exit=\([0-9][0-9]*\).*/\1/p')
    exit "${code:-3}"
  fi
  if lock_is_held; then
    IFS= read -r info <"$LOCK" || info=""
    printf 'STATE running %s\n' "${info:-holder=unknown}"
    exit 4
  fi
  printf 'STATE aborted: the run ended without a result\n'
  exit 3
}

[ "$mode" = latest ] && show_latest

command -v flock >/dev/null 2>&1 || die_env "flock (util-linux) is required to serialise gate runs; install it and retry"

# --- run state -----------------------------------------------------------------

START_TS=$(now)
RUN_T0=$SECONDS
RUN_ID=run-$(date -u +%Y%m%dT%H%M%SZ)-$(printf '%07d' "$$")
LOG=""
SUMMARY=""
HAVE_LOCK=0
DONE_WRITTEN=0
TREE=unknown
N_PASS=0
N_FAIL=0
N_UNR=0
N_SKIP=0
NEXT=0
CHILD=""
CUR_STEP=""
STEP_T0=0

emit() {
  printf '%s\n' "$*" >>"$SUMMARY"
}

is_selected() {
  case " $SELECTED " in
    *" $1 "*) return 0 ;;
  esac
  return 1
}

# row <step> <result> <secs> <exit> [extra fields]
row() {
  local step=$1 result=$2 secs=$3 code=$4 extra=${5:-}
  case $result in
    pass) N_PASS=$((N_PASS + 1)) ;;
    fail) N_FAIL=$((N_FAIL + 1)) ;;
    unrunnable) N_UNR=$((N_UNR + 1)) ;;
    skipped) N_SKIP=$((N_SKIP + 1)) ;;
  esac
  emit "STEP name=$step result=$result secs=$secs exit=$code${extra:+ $extra}"
}

# Report every step from position $1 on: selected ones as unrunnable with
# reason $2, unselected ones as skipped.
emit_rest() {
  local i=0 step
  for step in $STEPS; do
    if [ "$i" -ge "$1" ]; then
      if is_selected "$step"; then
        row "$step" unrunnable 0 - "reason=$2"
      else
        row "$step" skipped 0 - reason=not-selected
      fi
    fi
    i=$((i + 1))
  done
}

# finish <verdict> <exit code>: close the record, print it, and exit.
finish() {
  local fails=$((N_FAIL + N_UNR)) scope=partial
  [ "$SELECTED" = "$STEPS" ] && scope=full
  emit "LOG path=$LOG"
  emit "DONE fails=$fails verdict=$1 pass=$N_PASS fail=$N_FAIL unrunnable=$N_UNR skipped=$N_SKIP scope=$scope tree=$TREE exit=$2 finished=$(now) secs=$((SECONDS - RUN_T0))"
  DONE_WRITTEN=1
  cat "$SUMMARY"
  exit "$2"
}

conclude() {
  if [ "$N_FAIL" -gt 0 ]; then
    finish FAIL 1
  elif [ "$N_UNR" -gt 0 ]; then
    finish UNRUNNABLE 3
  fi
  finish PASS 0
}

# --- lock and record -----------------------------------------------------------

acquire_lock() {
  local info=""
  mkdir -p "$OUT" 2>/dev/null || die_env "cannot create the record directory $OUT"
  if ! exec 9>>"$LOCK"; then
    die_env "cannot open the lock file $LOCK"
  fi
  flock -w 0.5 -E 99 9
  case $? in
    0) ;;
    99)
      IFS= read -r info <"$LOCK" || info=""
      say "gate: busy: another gate run holds the lock"
      say "  holder: ${info:-unknown}"
      say "  follow it with: scripts/gate.sh --latest"
      exit 4
      ;;
    *) die_env "cannot take the lock $LOCK" ;;
  esac
  HAVE_LOCK=1
  : >"$LOCK"
  printf 'pid=%s run=%s started=%s steps=%s\n' "$$" "$RUN_ID" "$START_TS" "${SELECTED// /,}" >&9
}

open_record() {
  local kind log=$OUT/$RUN_ID.log summary=$OUT/$RUN_ID.summary
  if ! { : >"$log" && : >"$summary"; }; then
    die_env "cannot write the record under $OUT"
  fi
  LOG=$log
  SUMMARY=$summary
  for kind in summary log; do
    ln -sf "$RUN_ID.$kind" "$OUT/.latest.$kind.tmp" && mv -f "$OUT/.latest.$kind.tmp" "$OUT/latest.$kind" ||
      die_env "cannot update the latest pointer under $OUT"
  done
  prune_runs
}

# Keep the newest KEEP_RUNS run records; the current run is never removed.
prune_runs() {
  local files total i=0 file
  files=("$OUT"/run-*.summary)
  [ -e "${files[0]}" ] || return 0
  total=${#files[@]}
  for file in "${files[@]}"; do
    [ $((total - i)) -le "$KEEP_RUNS" ] && break
    if [ "$file" != "$SUMMARY" ]; then
      rm -f "$file" "${file%.summary}.log"
    fi
    i=$((i + 1))
  done
}

write_header() {
  local head branch status count=0 line n=0
  head=$(git_q rev-parse HEAD) || head=unknown
  branch=$(git_q rev-parse --abbrev-ref HEAD) || branch=unknown
  if status=$(git_q status --porcelain); then
    if [ -z "$status" ]; then
      TREE=clean
    else
      TREE=dirty
      count=$(printf '%s\n' "$status" | grep -c '')
    fi
  fi
  emit "GATE run=$RUN_ID started=$START_TS"
  emit "REPO root=$ROOT head=${head:-unknown} branch=${branch:-unknown}"
  emit "TREE state=$TREE changed=$count"
  if [ "$TREE" = dirty ]; then
    while IFS= read -r line; do
      n=$((n + 1))
      [ "$n" -le 20 ] && emit "CHANGED $line"
    done <<<"$status"
    [ "$count" -gt 20 ] && emit "CHANGED ... and $((count - 20)) more"
    emit "NOTE tree is dirty: the results describe the working tree, not the commit"
  fi
}

# --- toolchain and preflight ---------------------------------------------------

PROBE_OUT=""
PROBE_LINE=""
PROBE_FAILS=""
PATH_FAILS=""
PATH_CARGO_OK=0
TOOL_LINES=""
RUSTC_LINE=""
RUST_SUB_IDS=""
TOOLCHAIN_SRC=path
CARGO_OK=0
PROBLEMS=0

# probe <id>: run the tool's version command, keeping its output.
probe() {
  case $1 in
    cargo) PROBE_OUT=$(cargo --version 2>&1 </dev/null 9>&-) ;;
    rustc) PROBE_OUT=$(rustc --version 2>&1 </dev/null 9>&-) ;;
    rustfmt) PROBE_OUT=$(cargo fmt --version 2>&1 </dev/null 9>&-) ;;
    clippy) PROBE_OUT=$(cargo clippy --version 2>&1 </dev/null 9>&-) ;;
    cargo-audit) PROBE_OUT=$(cargo audit --version 2>&1 </dev/null 9>&-) ;;
    cargo-deny) PROBE_OUT=$(cargo deny --version 2>&1 </dev/null 9>&-) ;;
    node) PROBE_OUT=$(node --version 2>&1 </dev/null 9>&-) ;;
  esac
}

# check_tool <id>: succeed when the tool answers its version command, and
# remember the answer for the summary.
check_tool() {
  local rc
  probe "$1"
  rc=$?
  PROBE_LINE=${PROBE_OUT%%$'\n'*}
  if [ "$rc" -ne 0 ] || [ -z "$PROBE_LINE" ]; then
    PROBE_LINE="the version probe exited $rc${PROBE_LINE:+: $PROBE_LINE}"
    return 1
  fi
  TOOL_LINES="$TOOL_LINES$1 $PROBE_LINE"$'\n'
  return 0
}

# Probe the toolchain tools the selected steps need, with the current PATH.
probe_rust_tools() {
  local id
  PROBE_FAILS=""
  TOOL_LINES=""
  CARGO_OK=0
  if check_tool cargo; then
    CARGO_OK=1
  else
    PROBE_FAILS="cargo|$PROBE_LINE"$'\n'
  fi
  if check_tool rustc; then
    RUSTC_LINE=$PROBE_LINE
  else
    PROBE_FAILS="${PROBE_FAILS}rustc|$PROBE_LINE"$'\n'
  fi
  if [ "$CARGO_OK" -eq 1 ]; then
    for id in $RUST_SUB_IDS; do
      check_tool "$id" || PROBE_FAILS="$PROBE_FAILS$id|$PROBE_LINE"$'\n'
    done
  fi
  [ -z "$PROBE_FAILS" ]
}

# The bin directory of the toolchain pinned in rust-toolchain.toml, if installed.
fallback_bin() {
  local home dir
  [ -n "$CHANNEL" ] || return 0
  home=${RUSTUP_HOME:-${HOME:-}/.rustup}
  for dir in "$home/toolchains/$CHANNEL"-*/bin; do
    if [ -x "$dir/cargo" ]; then
      printf '%s\n' "$dir"
      return 0
    fi
  done
}

# Use PATH when it supplies the whole toolchain; otherwise switch, as a whole,
# to the pinned toolchain so cargo, rustc, rustfmt and clippy always agree.
resolve_toolchain() {
  local fallback saved=$PATH
  probe_rust_tools && return 0
  PATH_FAILS=$PROBE_FAILS
  PATH_CARGO_OK=$CARGO_OK
  fallback=$(fallback_bin)
  if [ -n "$fallback" ]; then
    PATH=$fallback:$PATH
    if probe_rust_tools; then
      TOOLCHAIN_SRC=$fallback
      return 0
    fi
    PATH=$saved
  fi
  PROBE_FAILS=$PATH_FAILS
  CARGO_OK=$PATH_CARGO_OK
  return 1
}

problem() {
  PROBLEMS=$((PROBLEMS + 1))
  emit "PREFLIGHT tool=$1 status=unavailable"
  emit "  detail: $2"
  emit "  fix: $3"
}

report_rust_problems() {
  local entry fix
  if [ -n "$CHANNEL" ]; then
    fix="install the pinned toolchain: rustup toolchain install $CHANNEL --profile minimal --component rustfmt --component clippy (or put its bin directory on PATH; searched ${RUSTUP_HOME:-${HOME:-}/.rustup}/toolchains/$CHANNEL-*/bin)"
  else
    fix="install a Rust toolchain with rustfmt and clippy and put it on PATH (rust-toolchain.toml names no channel)"
  fi
  while IFS= read -r entry; do
    [ -n "$entry" ] || continue
    problem "${entry%%|*}" "${entry#*|}" "$fix"
  done <<<"$PROBE_FAILS"
}

preflight() {
  local step id
  resolve_toolchain || report_rust_problems
  if [ "$CARGO_OK" -eq 1 ]; then
    for step in $SELECTED; do
      case $step in
        audit) id=cargo-audit ;;
        deny) id=cargo-deny ;;
        placement) id=node ;;
        *) continue ;;
      esac
      case $id in
        node)
          check_tool "$id" ||
            problem "$id" "$PROBE_LINE" "install Node (the placement parity gate evaluates the schema pattern in ECMA-262): mise install, or your distribution's nodejs package"
          ;;
        *)
          check_tool "$id" ||
            problem "$id" "$PROBE_LINE" "run mise install in the repository root (mise.toml declares $id), or install it with: cargo install $id --locked"
          ;;
      esac
    done
  fi
  [ "$PROBLEMS" -eq 0 ]
}

pin_state() {
  case $CHANNEL in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *)
      echo unknown
      return
      ;;
  esac
  case $RUSTC_LINE in
    "rustc $CHANNEL "*) echo match ;;
    *) echo mismatch ;;
  esac
}

emit_environment() {
  local line pin
  pin=$(pin_state)
  emit "TOOLCHAIN source=$TOOLCHAIN_SRC pinned=${CHANNEL:-none} rustc=$pin"
  if [ "$pin" = mismatch ]; then
    emit "NOTE rustc does not match the pinned toolchain $CHANNEL: results may differ from CI"
  fi
  while IFS= read -r line; do
    [ -n "$line" ] && emit "TOOL $line"
  done <<<"$TOOL_LINES"
  emit "PLAN jobs=${jobs:-auto} steps=${SELECTED// /,}"
}

# --- steps ---------------------------------------------------------------------

# Test scratch lives under one containment root — `<os temp>/nask-test-env`,
# the Rust test helper's shared parent (crates/nask-core/src/test_support.rs).
# Before the test step, prune aged entries of that root and aged bare `nask-*`
# leftovers beside it (runs from before the convention), so a killed test
# process cannot accumulate scratch without bound. Age-gated (entries older
# than SCRATCH_MAX_AGE_MIN), so a live run's fresh scratch is spared. The root
# is overridable so the stub-based gate tests never touch the real one.
SCRATCH_ROOT=${NASK_TEST_ENV_ROOT:-${TMPDIR:-/tmp}/nask-test-env}
SCRATCH_MAX_AGE_MIN=120

sweep_scratch() {
  local parent root_name
  case $SCRATCH_ROOT in
    */*) parent=${SCRATCH_ROOT%/*} ;;
    *) parent=. ;;
  esac
  root_name=${SCRATCH_ROOT##*/}
  if [ -d "$SCRATCH_ROOT" ]; then
    find "$SCRATCH_ROOT" -mindepth 1 -maxdepth 1 -mmin +"$SCRATCH_MAX_AGE_MIN" -exec rm -rf -- {} + 2>/dev/null
  fi
  if [ -d "$parent" ]; then
    find "$parent" -mindepth 1 -maxdepth 1 -name 'nask-*' ! -name "$root_name" -mmin +"$SCRATCH_MAX_AGE_MIN" -exec rm -rf -- {} + 2>/dev/null
  fi
}

STEP_ARGV=()

step_argv() {
  local jobs_arg=()
  if [ -n "$jobs" ]; then
    jobs_arg=(-j "$jobs")
  fi
  case $1 in
    fmt) STEP_ARGV=(cargo fmt --all -- --check) ;;
    clippy) STEP_ARGV=(cargo clippy --workspace --all-targets "${jobs_arg[@]}" -- -D warnings) ;;
    test) STEP_ARGV=(cargo test --workspace --no-fail-fast "${jobs_arg[@]}") ;;
    doc) STEP_ARGV=(env RUSTDOCFLAGS="-D warnings" cargo doc --no-deps "${jobs_arg[@]}") ;;
    placement) STEP_ARGV=(cargo xtask placement) ;;
    audit) STEP_ARGV=(cargo audit) ;;
    deny) STEP_ARGV=(cargo deny check) ;;
  esac
}

run_step() {
  local name=$1 off rc secs result extra=""
  step_argv "$name"
  say "gate: $name ..."
  printf '=== %s :: %s\n' "$name" "${STEP_ARGV[*]}" >>"$LOG"
  off=$(wc -c <"$LOG")
  STEP_T0=$SECONDS
  CUR_STEP=$name
  set -m
  "${STEP_ARGV[@]}" </dev/null >>"$LOG" 2>&1 9>&- &
  CHILD=$!
  set +m
  wait "$CHILD"
  rc=$?
  CHILD=""
  CUR_STEP=""
  secs=$((SECONDS - STEP_T0))
  printf '=== %s exit %s (%ss)\n' "$name" "$rc" "$secs" >>"$LOG"
  case $rc in
    0) result=pass ;;
    126 | 127)
      result=unrunnable
      extra="reason=exit-$rc"
      ;;
    *) result=fail ;;
  esac
  if [ "$name" = test ]; then
    extra="${extra:+$extra }$(tail -c +"$((off + 1))" "$LOG" | awk '/^test result: /{s++; for(i=1;i<=NF;i++){if($i=="passed;")p+=$(i-1); else if($i=="failed;")f+=$(i-1); else if($i=="ignored;")g+=$(i-1)}} END{printf "suites=%d passed=%d failed=%d ignored=%d", s, p, f, g}')"
  fi
  if [ "$result" = fail ]; then
    if [ "$rc" -eq 137 ] || tail -c +"$((off + 1))" "$LOG" | grep -q -e 'ld terminated with signal 9' -e 'signal: 9, SIGKILL'; then
      extra="${extra:+$extra }hint=\"a linker or compiler was killed, likely out of memory; retry with an explicit cap, for example -j 4\""
    fi
  fi
  row "$name" "$result" "$secs" "$rc" "$extra"
  NEXT=$((NEXT + 1))
  say "gate: $name $result (${secs}s)"
}

run_steps() {
  local step
  for step in $STEPS; do
    if is_selected "$step"; then
      if [ "$step" = test ]; then
        emit "SWEEP root=$SCRATCH_ROOT age_min=$SCRATCH_MAX_AGE_MIN"
        printf '=== sweep :: scratch root=%s age_min=%s\n' "$SCRATCH_ROOT" "$SCRATCH_MAX_AGE_MIN" >>"$LOG"
        sweep_scratch
      fi
      run_step "$step"
    else
      row "$step" skipped 0 - reason=not-selected
      NEXT=$((NEXT + 1))
    fi
  done
}

# Stop the running step: its whole process group gets TERM, then KILL after a
# short grace period, so no cargo or test process outlives the gate.
stop_child() {
  local waited=0
  [ -n "$CHILD" ] || return 0
  kill -TERM -- "-$CHILD" 2>/dev/null
  while [ "$waited" -lt 50 ] && kill -0 "$CHILD" 2>/dev/null; do
    sleep 0.1
    waited=$((waited + 1))
  done
  kill -KILL -- "-$CHILD" 2>/dev/null
  wait "$CHILD" 2>/dev/null
  CHILD=""
}

# on_signal <name> <exit code>: stop the step, finalise the record, exit.
on_signal() {
  trap '' HUP INT TERM
  say "gate: received $1, stopping the running step"
  stop_child
  if [ -n "$CUR_STEP" ]; then
    row "$CUR_STEP" unrunnable "$((SECONDS - STEP_T0))" - reason=interrupted
    NEXT=$((NEXT + 1))
    CUR_STEP=""
  fi
  emit_rest "$NEXT" not-run
  finish INTERRUPTED "$2"
}

# Runs on every exit once the lock is held: clears the holder details and,
# when the run ended without a verdict, still leaves a finished record.
cleanup() {
  local status=$?
  if [ "$HAVE_LOCK" -eq 1 ]; then
    : >"$LOCK"
  fi
  if [ -n "$SUMMARY" ] && [ "$DONE_WRITTEN" -eq 0 ]; then
    emit_rest "$NEXT" not-run
    finish ABORTED 3
  fi
  exit "$status"
}

# --- main ----------------------------------------------------------------------

export CARGO_TERM_COLOR=never
is_selected fmt && RUST_SUB_IDS="$RUST_SUB_IDS rustfmt"
is_selected clippy && RUST_SUB_IDS="$RUST_SUB_IDS clippy"

acquire_lock
trap cleanup EXIT
open_record
trap 'on_signal HUP 129' HUP
trap 'on_signal INT 130' INT
trap 'on_signal TERM 143' TERM
say "gate: run $RUN_ID started; log $LOG; follow it with: scripts/gate.sh --latest"
write_header
if ! preflight; then
  emit_rest 0 preflight
  say "gate: cannot run: a required tool is unavailable and nothing was run (see the PREFLIGHT lines)"
  finish UNRUNNABLE 3
fi
emit_environment
run_steps
conclude
