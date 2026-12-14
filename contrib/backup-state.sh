#!/usr/bin/env bash
# Copies <home>/state.json into <home>/backups/ as state-<UTC time>.json and keeps the KEEP (48)
# newest copies. Run hourly by contrib/systemd/mothership-backup.timer and by
# contrib/deploy-linux.sh before a new binary starts; contrib/restore-state.sh puts one back.
#
# A copy identical to the newest one is not kept, so the copies span 48 changes, not 48 hours.
# A state.json that does not parse is not kept either: the script exits 1, which the timer's
# unit logs as failed, and the copies before it stay. Needs jq.
set -euo pipefail
umask 077
shopt -s nullglob

home=${MOTHERSHIP_HOME:-$HOME/.mothership}
state=$home/state.json
backups=$home/backups
keep=${KEEP:-48}

# Nothing to back up before the first start.
[[ -e $state ]] || exit 0
mkdir -p "$backups"

copy=$backups/state-$(date -u +%Y%m%dT%H%M%SZ).json
# Checks the copy, not state.json, which mothership may replace in between.
cp "$state" "$copy.tmp"
if ! jq -e 'type == "object"' "$copy.tmp" >/dev/null 2>&1; then
    rm -f "$copy.tmp"
    echo "$state does not parse as JSON, so it was not backed up; see README \"Backing up state.json\" to restore a copy" >&2
    exit 1
fi

copies=("$backups"/state-*.json)
if ((${#copies[@]})) && cmp -s "$copy.tmp" "${copies[${#copies[@]} - 1]}"; then
    rm -f "$copy.tmp"
    exit 0
fi
mv -f "$copy.tmp" "$copy"

# The names sort by time, oldest first.
copies=("$backups"/state-*.json)
if ((${#copies[@]} > keep)); then
    rm -f -- "${copies[@]:0:${#copies[@]}-keep}"
fi
