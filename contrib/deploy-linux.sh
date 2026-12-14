#!/usr/bin/env bash
# Rebuilds mothership on Linux and restarts its systemd user service without killing running
# turns, rolling back if the new binary does not answer.
# The macOS counterpart is contrib/deploy.sh; Linux has no TCC, so nothing is signed here.
#
# Every path and name is a variable; override any of them in the environment:
#   MOTHERSHIP_SRC=~/src/mothership MOTHERSHIP_BIN=~/.mothership/bin/mothership contrib/deploy-linux.sh
# FORCE=1 restarts without waiting for idle, killing any running turn. IDLE_TIMEOUT (1800) bounds
# the wait for idle; HOLD_LIMIT (180) bounds how long a drain holds new turns.
set -euo pipefail

src=${MOTHERSHIP_SRC:-$(cd "$(dirname "$0")/.." && pwd)}
bin=${MOTHERSHIP_BIN:-$HOME/.mothership/bin/mothership}
unit=${SYSTEMD_UNIT:-mothership}
status_url=${STATUS_URL:-http://127.0.0.1:3456/status}
idle_timeout=${IDLE_TIMEOUT:-1800}
hold_limit=${HOLD_LIMIT:-180}

# shellcheck source=contrib/wait-idle.sh
source "$(cd "$(dirname "$0")" && pwd)/wait-idle.sh"
# shellcheck source=contrib/swap-binary.sh
source "$(cd "$(dirname "$0")" && pwd)/swap-binary.sh"

cd "$src"
git pull --ff-only
commit=$(git rev-parse --short HEAD)
# Before the build, which overwrites the binary in place when MOTHERSHIP_BIN is its output.
keep_previous
# Reported by `/status` as `commit`, to check below that the new binary is the one answering.
MOTHERSHIP_COMMIT=$commit cargo build --release --locked

# A restart kills running agents, so wait for idle first (see contrib/wait-idle.sh); the EXIT
# trap ends a drain this script leaves behind.
# Only the main process: the agents in the unit's cgroup must not get the signal.
drain() { systemctl --user kill -s USR1 --kill-whom=main "$unit"; }
undrain() { systemctl --user kill -s USR2 --kill-whom=main "$unit"; }
trap '[[ $drained == 1 ]] && undrain' EXIT
if [[ ${FORCE:-} != 1 ]]; then
    wait_idle
fi

restart() { systemctl --user restart "$unit"; }
logs() { echo "journalctl --user -u $unit -n 20"; }
# The new binary may change state.json's layout at start, so the copy is taken while nothing runs;
# see README "Backing up state.json". A failed backup does not stop the deploy.
"$src/contrib/backup-state.sh" || echo "warning: state.json was not backed up before the deploy" >&2
# The new process starts undrained and runs the held turns itself.
drained=restarted
swap_binary target/release/mothership
