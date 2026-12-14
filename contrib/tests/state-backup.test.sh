#!/usr/bin/env bash
# Runs contrib/backup-state.sh and contrib/restore-state.sh in a scratch MOTHERSHIP_HOME with a
# fake clock and a stopped instance, and checks that copies rotate, that a broken state.json is
# not copied, and that the README's restore puts the last good copy back.
set -euo pipefail

contrib=$(cd "$(dirname "$0")/.." && pwd)
failures=0
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export MOTHERSHIP_HOME=$dir/home KEEP=3
state=$MOTHERSHIP_HOME/state.json
mkdir -p "$MOTHERSHIP_HOME" "$dir/bin"

# Each `date` call is a second later, so every copy gets its own name. `curl` finds nothing
# listening unless `answering` is set, as when mothership runs.
echo 0 >"$dir/clock"
cat >"$dir/bin/date" <<'FAKE'
#!/usr/bin/env bash
n=$(($(<"$FAKE_DIR/clock") + 1))
echo "$n" >"$FAKE_DIR/clock"
printf '20261214T0000%02dZ\n' "$n"
FAKE
cat >"$dir/bin/curl" <<'FAKE'
#!/usr/bin/env bash
[[ -n ${answering:-} ]] || exit 7
FAKE
chmod +x "$dir/bin/date" "$dir/bin/curl"
export FAKE_DIR=$dir PATH=$dir/bin:$PATH

check() {
    if [[ $2 == "$3" ]]; then
        echo "ok   $1"
    else
        echo "FAIL $1: want $3, got $2"
        failures=$((failures + 1))
    fi
}
copies() { (cd "$MOTHERSHIP_HOME/backups" && echo state-*.json); }

"$contrib/backup-state.sh"
check "no state.json, no copy" "$(ls "$MOTHERSHIP_HOME")" ""

for n in 1 2 3 4; do
    echo "{\"n\":$n}" >"$state"
    "$contrib/backup-state.sh"
done
"$contrib/backup-state.sh"
check "only the newest KEEP copies stay, an unchanged one is not added" "$(copies)" \
    "state-20261214T000002Z.json state-20261214T000003Z.json state-20261214T000004Z.json"
check "copies are private" "$(stat -c %a "$MOTHERSHIP_HOME/backups/state-20261214T000004Z.json" 2>/dev/null ||
    stat -f %Lp "$MOTHERSHIP_HOME/backups/state-20261214T000004Z.json")" 600

# A write cut short, then an empty file: neither is copied, and the good copies stay.
printf '{"n":5,"sess' >"$state"
result=0
"$contrib/backup-state.sh" 2>/dev/null || result=$?
: >"$state"
"$contrib/backup-state.sh" 2>/dev/null || result=$((result + $?))
check "a broken state.json fails the backup" "$result" 2
check "a broken state.json is not copied" "$(copies)" \
    "state-20261214T000002Z.json state-20261214T000003Z.json state-20261214T000004Z.json"

result=0
answering=1 "$contrib/restore-state.sh" >/dev/null 2>&1 || result=$?
check "the restore refuses while mothership answers" "$result:$(wc -c <"$state" | tr -d ' ')" 1:0

# A copy damaged on disk is skipped for the one before it.
echo '{"n":' >"$MOTHERSHIP_HOME/backups/state-20261214T000004Z.json"
"$contrib/restore-state.sh" >/dev/null
check "the restore puts the newest copy that parses back" "$(<"$state")" '{"n":3}'
check "the replaced file is kept" "$(cat "$MOTHERSHIP_HOME"/state.json.replaced-*)" ""

"$contrib/restore-state.sh" "$MOTHERSHIP_HOME/backups/state-20261214T000002Z.json" >/dev/null
check "the restore takes a named copy" "$(<"$state")" '{"n":2}'

if ((failures)); then
    echo "$failures failed" >&2
    exit 1
fi
