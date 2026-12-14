#!/usr/bin/env bash
# Puts a copy contrib/backup-state.sh made back as <home>/state.json, keeping the file it
# replaces as state.json.replaced-<UTC time>. See README "Backing up state.json".
#
#   contrib/restore-state.sh            # the newest copy that parses
#   contrib/restore-state.sh <copy>     # that copy
#
# Refuses while /status answers (STATUS_URL): a running instance keeps its state in memory and
# would write it over the restored file. Needs jq.
set -euo pipefail
umask 077
shopt -s nullglob

home=${MOTHERSHIP_HOME:-$HOME/.mothership}
state=$home/state.json
backups=$home/backups
status_url=${STATUS_URL:-http://127.0.0.1:3456/status}

parses() { jq -e 'type == "object"' "$1" >/dev/null 2>&1; }

if curl -fsS -m 5 -o /dev/null "$status_url" 2>/dev/null; then
    echo "mothership answers at $status_url; stop it first (systemctl --user stop mothership)" >&2
    exit 1
fi

if (($#)); then
    pick=$1
else
    pick=
    copies=("$backups"/state-*.json)
    for ((i = ${#copies[@]} - 1; i >= 0; i--)); do
        if parses "${copies[i]}"; then
            pick=${copies[i]}
            break
        fi
    done
    if [[ -z $pick ]]; then
        echo "no copy in $backups parses" >&2
        exit 1
    fi
fi
if ! parses "$pick"; then
    echo "$pick does not parse as JSON" >&2
    exit 1
fi

replaced=
if [[ -e $state ]]; then
    replaced=$state.replaced-$(date -u +%Y%m%dT%H%M%SZ)
    mv "$state" "$replaced"
fi
cp "$pick" "$state.tmp"
mv -f "$state.tmp" "$state"
echo "restored $state from $pick${replaced:+; the file it replaced is $replaced}"
