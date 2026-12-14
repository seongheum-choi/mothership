#!/usr/bin/env bash
# Runs the command of contrib/systemd/mothership-health.service as systemd would, against a port
# nothing listens on, and checks that it fails with an error-priority line for the journal.
set -euo pipefail

unit=$(cd "$(dirname "$0")/.." && pwd)/systemd/mothership-health.service
# systemd turns `$$` into `$` and drops the outer quotes before sh sees the script.
script=$(sed -n "s/^ExecStart=\/bin\/sh -c '\(.*\)'\$/\1/p" "$unit" | sed 's/\$\$/$/g')

result=0
output=$(STATUS_URL=http://127.0.0.1:9/status /bin/sh -c "$script" 2>&1) || result=$?
if [[ -n $script && $result == 1 && $output == *"<3>mothership does not answer at http://127.0.0.1:9/status"* ]]; then
    echo "ok   a stopped mothership fails the health check with an error"
else
    echo "FAIL health check: exit $result, output: $output" >&2
    exit 1
fi
