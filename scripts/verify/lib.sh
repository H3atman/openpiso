# Shared by coin-insert.sh, client-version.sh, sales-calendar.sh, sales-collections.sh and
# resellers.sh: `. "$here/lib.sh"` after the script's own argument and clock
# checks. Sets the run's endpoints and throwaway secrets, and defines the call
# and expect helpers. Set `call_peek=<bytes>` first to echo more of each body.
out="${OPENPISO_RUN_DIR:?run via openpiso-run.sh}/out"
mkdir -p "$out"
api=http://127.0.0.1:3210
owner=http://127.0.0.1:8080
jar="$out/owner.cookies"
db="$OPENPISO_RUN_DIR/data/org.openpiso.admin/openpiso.db"
# Throwaway secrets guarding a DB that lives only in the run directory.
pin=$(printf '%08d' $(( $(od -An -N4 -tu4 /dev/urandom) % 100000000 )))
pw="pw-$(od -An -N6 -tx1 /dev/urandom | tr -d ' ')"

# call <name> <curl args...>: saves body to <name>.json and status to <name>.status;
# exits unless the status is 2xx.
call() {
  local name=$1 status; shift
  # A transport error leaves status 000, which fails below with the step name.
  status=$(curl -sS -o "$out/$name.json" -w '%{http_code}' "$@") || true
  echo "$status" >"$out/$name.status"
  echo "$name: HTTP $status $(head -c "${call_peek:-300}" "$out/$name.json")"
  if [[ $status != 2?? ]]; then
    echo "FAIL: step $name returned HTTP $status" >&2
    exit 1
  fi
}
owner_get() { call "$@" -b "$jar"; }
owner_mutation() {
  call "$@" -b "$jar" -H "X-CSRF-Token: $csrf" -H "Origin: $owner" -H 'Content-Type: application/json'
}
# owner_status <name> <curl args...>: like owner_mutation but records any status.
owner_status() {
  local name=$1; shift
  curl -sS -o "$out/$name.json" -w '%{http_code}\n' "$@" -b "$jar" -H "X-CSRF-Token: $csrf" \
    -H "Origin: $owner" -H 'Content-Type: application/json' >"$out/$name.status" || true
}
# owner_setup: first-run Owner setup on the fresh database; sets $csrf.
owner_setup() {
  call setup -c "$jar" -H 'Content-Type: application/json' -d "{\"pin\":\"$pin\"}" "$owner/web-admin/setup"
  csrf=$(jq -r .csrf_token "$out/setup.json")
}

# The expect helpers count failures; the script ends with `(( failures > 0 ))`.
failures=0
check() { # check <label> <file> <jq filter> [jq args...]
  local label=$1 file=$2; shift 2
  if jq -e "$@" "$file" >/dev/null; then echo "ok   $label"; else echo "FAIL $label ($file)" >&2; failures=$((failures + 1)); fi
}
# expect_status <label> <status file> <want>: a counted check on a recorded status.
expect_status() {
  local got; got=$(cat "$2")
  if [[ $got == "$3" ]]; then echo "ok   $1 ($3)"; else echo "FAIL $1: expected $3, got $got" >&2; failures=$((failures + 1)); fi
}
# expect_figure <text file> <caption> <value>: a counted check that the first non-empty line after <caption> is <value>.
expect_figure() {
  if awk -v c="$2" -v v="$3" '$0 == c { f = 1; next } f && NF { r = ($0 == v); exit } END { exit !r }' "$1"; then
    echo "ok   $2 shows $3"
  else
    echo "FAIL $2 does not show $3 ($1)" >&2; failures=$((failures + 1))
  fi
}
