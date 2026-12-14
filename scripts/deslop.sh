#!/usr/bin/env bash
# The architectural lints that must stay at zero: no module cycle, no tangle, no long file, no
# field leak. deslop-please's other lints (wide-directory, shallow-module) still report, so they
# are filtered out here rather than failing the run.
set -euo pipefail
cd "$(dirname "$0")/.."

# deslop-please exits nonzero on any diagnostic, the ones filtered out included; the report decides.
report=$(deslop-please --json) || true
if ! jq -e 'has("diagnostics")' <<<"$report" >/dev/null 2>&1; then
    echo "deslop-please gave no report" >&2
    exit 1
fi
blocking=$(jq -r '.diagnostics[]
    | select(.lint | IN("module-cycle", "tangle", "long-file", "field-leak"))
    | "\(.file):\(.line): \(.lint): \(.message)", (.notes[] | "  \(.)")' <<<"$report")
if [[ -n $blocking ]]; then
    echo "$blocking" >&2
    exit 1
fi
