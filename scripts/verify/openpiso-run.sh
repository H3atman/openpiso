#!/usr/bin/env bash
# Runs a command against a real, isolated OpenPiso Admin.
#
#   openpiso-run.sh doctor
#   openpiso-run.sh run [--clock 'YYYY-MM-DD HH:MM:SS'] -- <command...>
#   openpiso-run.sh lock -- <command...>
#   openpiso-run.sh proven
#   openpiso-run.sh all
#
# doctor: read-only readiness check of this checkout and host (tools,
# namespaces, deps, build state and stale frontend bundles, libfaketime, the
# headless browser, disk, kept runs, scripts without a passing ledger record).
# Starts, builds and writes nothing; one ok/warn/FAIL line per check; exits 1
# on any FAIL.
#
# run: takes the heavy lock, builds the debug Admin if needed (frontend bundles
# are rebuilt when missing or older than their sources), starts it in
# private user/net/pid/mount namespaces (own loopback, own /tmp, own session
# bus, Xvfb) with a fresh XDG_DATA_HOME, waits for :3210 and :8080, runs
# <command...> inside the same namespace with OPENPISO_RUN_DIR exported, tears
# everything down, and exits with the command's status. The run directory is
# kept as evidence, and one line is appended to the ledger.
#
# --clock: starts the Admin (and only the Admin) under libfaketime, frozen at
# that local time. The time lives in $OPENPISO_RUN_DIR/clock; a script moves it
# by rewriting that file (temp file, then mv) and the Admin sees the new time on
# its next call. The ledger command carries `--clock <time>`.
#
# lock: runs <command...> under the heavy lock and exits with its status, so
# cargo test and typechecks queue behind runs. Heavy work holds the lock one at
# a time, across every worktree. A command that already runs under the lock
# (run's own, or anything inside it) does not take it again.
#
# all: one `run` of every feature script beside this file (each *.sh except this
# helper and lib.sh), in sorted order, continuing after a failure. A script that
# needs a frozen clock declares it in its header as `# clock: YYYY-MM-DD HH:MM:SS`
# and gets --clock. Ends with one PASS/FAIL line per script and its run directory;
# exits 1 if any failed. Run it as the final check before a PR.
#
# proven: reads the ledger (~/.cache/verify-openpiso/ledger.tsv; one TSV line per
# run: UTC time, checkout sha[+dirty], command, exit status, run directory) and
# prints each command that has passed, then each whose latest run failed.
set -euo pipefail

# The checkout driven is the one you run from; this script lives in the same
# checkout's scripts/verify/, so it matches that checkout's code.
root=$(git rev-parse --show-toplevel)
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cache="$HOME/.cache/verify-openpiso"
# Copy-on-write clone of a built target/, used to seed a checkout that has none.
seed="$cache/target-seed"
binary="${CARGO_TARGET_DIR:-$root/target}/debug/openpiso-admin"
runs="$cache/runs"
ledger="$cache/ledger.tsv"
lock_file="$cache/heavy.lock"
clock=""
faketime_hint="pacman -S libfaketime; or without root: pacman -Sp libfaketime, download it, extract usr/lib/faketime/libfaketime.so.1 to $cache/tools/libfaketime.so.1"
shell_hint="bunx playwright install chromium-headless-shell"

usage() {
  echo "usage: $0 doctor | $0 run [--clock 'YYYY-MM-DD HH:MM:SS'] -- <command...> | $0 lock -- <command...> | $0 proven | $0 all" >&2
  exit 2
}

# Prints the libfaketime path, or fails when neither known location has it.
faketime_lib() {
  local f
  for f in /usr/lib/faketime/libfaketime.so.1 "$cache/tools/libfaketime.so.1"; do
    [[ -f $f ]] && { echo "$f"; return; }
  done
  return 1
}

# stale <package dir>: succeeds when <dir>/dist is missing or any source of the
# package (src, package.json, vite config, index.html) is newer than it.
stale() {
  local dir=$root/$1
  [[ -d $dir/dist ]] || return 0
  [[ -n $(find "$dir/src" "$dir/package.json" "$dir"/vite.config.* "$dir/index.html" -newer "$dir/dist" -print -quit) ]]
}

# The headless shell Playwright installed, newest version; fails when none.
headless_shell() {
  ls -d "$HOME"/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell 2>/dev/null | sort -V | tail -1 | grep .
}

# Holds the heavy lock until this process (and anything it started) exits. Says
# once on stderr when it has to wait. OPENPISO_HEAVY_LOCK_HELD marks every
# descendant of a holder, so nested run/lock calls pass straight through.
acquire_lock() {
  [[ -z ${OPENPISO_HEAVY_LOCK_HELD:-} ]] || return 0
  mkdir -p "$cache"
  exec 9>"$lock_file"
  if ! flock -n 9; then
    echo "waiting for the heavy lock ($lock_file); another run or locked command is active" >&2
    flock 9
  fi
  export OPENPISO_HEAVY_LOCK_HELD=1
}

# record <status> <run dir>: appends this run to the ledger. $cmd and $sha are
# set before the build.
record() {
  printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$sha" "$cmd" "$1" "$2" >>"$ledger"
}

# One row per command with a passing record, then the commands whose latest
# record is a failure.
proven() {
  [[ -s $ledger ]] || { echo "ledger empty: $ledger"; return; }
  awk -F'\t' '
    !($3 in seen) { seen[$3] = 1; order[++n] = $3 }
    $4 == 0 { passes[$3]++; pass_ts[$3] = $1; pass_sha[$3] = $2; pass_dir[$3] = $5 }
    { last_status[$3] = $4; last_ts[$3] = $1; last_dir[$3] = $5 }
    END {
      print "PASSED\tcommand\tlast pass (UTC)\tsha\tpasses\tlast run dir"
      for (i = 1; i <= n; i++) { c = order[i]
        if (passes[c]) printf "\t%s\t%s\t%s\t%d\t%s\n", c, pass_ts[c], pass_sha[c], passes[c], pass_dir[c] }
      print "LATEST RECORD FAILED\tcommand\ttime (UTC)\texit\trun dir"
      for (i = 1; i <= n; i++) { c = order[i]
        if (last_status[c] != 0) printf "\t%s\t%s\t%s\t%s\n", c, last_ts[c], last_status[c], last_dir[c] }
    }' "$ledger"
}

doctor() {
  local failed=0 t missing=() avail s name
  ok() { echo "ok    $*"; }
  warn() { echo "warn  $*"; }
  fail() { echo "FAIL  $*"; failed=1; }
  for t in unshare ip dbus-run-session xvfb-run curl jq sqlite3 bun cargo flock; do
    command -v "$t" >/dev/null || missing+=("$t")
  done
  if ((${#missing[@]})); then fail "missing tools: ${missing[*]}"; else ok "required tools present"; fi
  if unshare --user --map-root-user --net true 2>/dev/null; then
    ok "unprivileged user+net namespaces work"
  else
    fail "unshare --user --map-root-user --net true failed (user namespaces disabled?)"
  fi
  if [[ -d $root/node_modules ]]; then ok "node_modules present"; else fail "node_modules missing: run bun install"; fi
  for t in "$binary" "$root/apps/web-admin/dist" "$root/apps/admin/dist"; do
    if [[ -e $t ]]; then ok "present: ${t#"$root/"}"; else warn "missing: ${t#"$root/"} (first run builds: ~1.5 min seeded, ~5 min cold)"; fi
  done
  for t in apps/web-admin apps/admin; do
    if [[ -d $root/$t/dist ]] && stale "$t"; then warn "stale: $t/dist is older than its sources (the next run rebuilds it)"; fi
  done
  if t=$(faketime_lib); then ok "libfaketime for --clock: $t"; else warn "no libfaketime for --clock ($faketime_hint)"; fi
  if t=$(headless_shell); then ok "headless browser for screens: $t"; else warn "no headless browser for screens ($shell_hint)"; fi
  ok "checkout: $root"
  if [[ -d $seed ]]; then ok "build seed present: $seed"; else warn "no build seed yet; the first successful run creates it"; fi
  avail=$(df -BG --output=avail "$root" | tail -1 | tr -dc 0-9)
  if ((avail < 3)); then fail "free space ${avail}G on worktree filesystem (< 3G)"
  elif ((avail < 8)); then warn "free space ${avail}G on worktree filesystem (< 8G)"
  else ok "free space ${avail}G on worktree filesystem"; fi
  if [[ -d $runs ]]; then
    ok "kept runs: $(find "$runs" -mindepth 1 -maxdepth 1 -type d | wc -l) in $runs, $(du -sh "$runs" | cut -f1) total"
  else
    ok "kept runs: none ($runs absent)"
  fi
  if pgrep -x openpiso-admin >/dev/null; then
    warn "openpiso-admin already running on host (runs use a private netns; ports need not be free):"
    pgrep -a -x openpiso-admin | sed 's/^/        /'
  else
    ok "no openpiso-admin running on host"
  fi
  # A new script has no record yet: warn, not FAIL.
  for s in "$here"/*.sh; do
    name=${s##*/}
    [[ $name == "${BASH_SOURCE[0]##*/}" || $name == lib.sh ]] && continue
    if ! awk -F'\t' -v n="$name" '$4 == 0 && ($3 == n || index($3, n " ") == 1) { f = 1 } END { exit !f }' "$ledger" 2>/dev/null; then
      warn "$name: no passing record in the ledger (run it under: run -- $name)"
    fi
  done
  ok "no outside keys or credentials needed"
  return "$failed"
}

# Every feature script through this helper's own `run`, so each gets its own
# Admin, run directory and ledger line. Prints PASS/FAIL per script at the end.
all() {
  local s name clk log status failed=0 summary=()
  local -a clock_args
  log=$(mktemp)
  for s in "$here"/*.sh; do
    name=${s##*/}
    [[ $name == "${BASH_SOURCE[0]##*/}" || $name == lib.sh ]] && continue
    clk=$(sed -n 's/^# clock: //p' "$s")
    clock_args=()
    [[ -z $clk ]] || clock_args=(--clock "$clk")
    echo "== $name"
    status=0
    "${BASH_SOURCE[0]}" run "${clock_args[@]}" -- "$s" >"$log" 2>&1 || status=$?
    cat "$log"
    if ((status == 0)); then summary+=("PASS $name  $(sed -n 's/^run dir: //p' "$log" | tail -1)")
    else summary+=("FAIL $name  $(sed -n 's/^run dir: //p' "$log" | tail -1)"); failed=1; fi
  done
  rm -f "$log"
  echo "== summary"
  printf '%s\n' "${summary[@]}"
  return "$failed"
}

case ${1:-} in
  all) [[ $# -eq 1 ]] || usage; all; exit ;;
  doctor) [[ $# -eq 1 ]] || usage; doctor; exit ;;
  proven) [[ $# -eq 1 ]] || usage; proven; exit ;;
  lock) [[ ${2:-} == -- && $# -ge 3 ]] || usage; shift 2; acquire_lock; exec "$@" ;;
  run)
    shift
    if [[ ${1:-} == --clock ]]; then
      [[ ${2:-} =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}\ [0-9]{2}:[0-9]{2}:[0-9]{2}$ ]] || usage
      clock=$2; shift 2
    fi
    [[ ${1:-} == -- && $# -ge 2 ]] || usage
    shift
    ;;
  *) usage ;;
esac

# The ledger names the command as basename plus arguments (and the clock, which
# makes a clocked run a distinct command), and the sha the checkout under test.
cmd=${1##*/}
if (($# > 1)); then cmd+=" ${*:2}"; fi
if [[ -n $clock ]]; then cmd+=" --clock $clock"; fi
faketime=""
if [[ -n $clock ]]; then
  faketime=$(faketime_lib) || { echo "--clock needs libfaketime: $faketime_hint" >&2; exit 1; }
fi
sha=$(git -C "$root" rev-parse --short HEAD)
if [[ -n $(git -C "$root" status --porcelain) ]]; then sha+="+dirty"; fi

acquire_lock

# Timestamp prefix for sorting; mktemp suffix so same-second runs never collide.
mkdir -p "$runs"
run_dir=$(mktemp -d "$runs/$(date -u +%Y%m%dT%H%M%SZ)-XXXX")
mkdir -p "$run_dir"/{data,config,cache,state,runtime,out}
chmod 700 "$run_dir/runtime"

# Build with the repo's own commands; cargo's no-op build is the "if needed" check.
build() {
  cd "$root"
  ! stale apps/web-admin || bun run build:web-admin
  ! stale apps/admin || bun --filter @openpiso/admin build:frontend
  # Seed a missing target/ from the clone (reflink only, so it costs no space;
  # on a filesystem without reflinks this fails and the build is simply cold).
  if [[ -z ${CARGO_TARGET_DIR:-} && ! -e target && -d $seed ]]; then
    cp -a --reflink=always "$seed" target 2>/dev/null || rm -rf target
  fi
  cargo build -p openpiso-admin || return 1
  if [[ -z ${CARGO_TARGET_DIR:-} && ! -e $seed ]]; then
    cp -a --reflink=always target "$seed" 2>/dev/null || rm -rf "$seed"
  fi
}
if ! build >"$run_dir/build.full.log" 2>&1; then
  tail -40 "$run_dir/build.full.log" >&2
  echo "build failed; run dir: $run_dir" >&2
  record 1 "$run_dir"
  exit 1
fi
tail -3 "$run_dir/build.full.log" >"$run_dir/build.log"
rm "$run_dir/build.full.log"

# Session bus with no service directories, so nothing (portals, kwallet,
# a11y) can be auto-activated onto the host.
cat >"$run_dir/session.conf" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=$run_dir/runtime</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF

# Runs as PID 1 of the private PID namespace: when it exits the kernel kills
# every process left in the namespace (Admin, Xvfb, bus).
inner=$(cat <<'EOS'
set -uo pipefail
ip link set lo up
mount -t tmpfs tmpfs /tmp
unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS DISPLAY
export XDG_DATA_HOME="$OPENPISO_RUN_DIR/data" XDG_CONFIG_HOME="$OPENPISO_RUN_DIR/config" \
  XDG_CACHE_HOME="$OPENPISO_RUN_DIR/cache" XDG_STATE_HOME="$OPENPISO_RUN_DIR/state" \
  XDG_RUNTIME_DIR="$OPENPISO_RUN_DIR/runtime" GTK_USE_PORTAL=0 NO_AT_BRIDGE=1
teardown() { kill -TERM -1 2>/dev/null; sleep 1; kill -KILL -1 2>/dev/null; }
trap teardown EXIT
# With a clock, only the Admin gets libfaketime (env sets it after env itself
# started), reading the frozen time from the clock file on every call.
admin=("$OPENPISO_BINARY")
if [[ -n $OPENPISO_FAKETIME_LIB ]]; then
  admin=(env LD_PRELOAD="$OPENPISO_FAKETIME_LIB" FAKETIME_TIMESTAMP_FILE="$OPENPISO_RUN_DIR/clock" \
    FAKETIME_NO_CACHE=1 FAKETIME_DONT_FAKE_MONOTONIC=1 "$OPENPISO_BINARY")
fi
dbus-run-session --config-file="$OPENPISO_RUN_DIR/session.conf" -- \
  xvfb-run -a "${admin[@]}" >"$OPENPISO_RUN_DIR/app.log" 2>&1 &
app=$!
for _ in $(seq 1 600); do
  if ! kill -0 "$app" 2>/dev/null; then
    echo "Admin exited before readiness" >&2; tail -30 "$OPENPISO_RUN_DIR/app.log" >&2; exit 1
  fi
  curl -fsS -o /dev/null http://127.0.0.1:3210/api/health 2>/dev/null &&
    curl -fsS -o /dev/null http://127.0.0.1:8080/web-admin/session 2>/dev/null && break
  sleep 0.1
done
if ! curl -fsS -o /dev/null http://127.0.0.1:3210/api/health ||
  ! curl -fsS -o /dev/null http://127.0.0.1:8080/web-admin/session; then
  echo "Admin readiness timed out after 60s" >&2; tail -30 "$OPENPISO_RUN_DIR/app.log" >&2; exit 1
fi
"$@"
EOS
)

if [[ -n $clock ]]; then echo "$clock" >"$run_dir/clock"; fi
export OPENPISO_RUN_DIR="$run_dir" OPENPISO_BINARY="$binary" OPENPISO_FAKETIME_LIB="$faketime"
# The Admin's Client Update payload folder: per run, empty, never the one
# beside the shared debug binary.
export OPENPISO_CLIENT_PAYLOAD_DIR="$run_dir/client-update"
set +e
unshare --user --map-root-user --net --mount --pid --fork --kill-child --mount-proc \
  bash -c "$inner" openpiso-run "$@"
status=$?
set -e
record "$status" "$run_dir"
echo "run dir: $run_dir"
exit "$status"
