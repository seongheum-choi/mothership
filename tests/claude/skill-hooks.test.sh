#!/usr/bin/env bash
# Runs the installed Claude Code against a scripted stand-in for the API, with the managed
# settings mothership passes (`MANAGED_SETTINGS` in src/agent/claude.rs), and checks that hooks a
# session could write into a skill's frontmatter do not run, while a plugin's do. Without the
# managed settings the same skills' hooks run, which shows the test reaches them. Skipped where
# `claude` or `python3` is not installed, as in CI.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
for bin in claude python3; do
    if ! command -v "$bin" >/dev/null; then
        echo "skip skill hooks: no $bin"
        exit 0
    fi
done
managed=$(sed -n 's/^const MANAGED_SETTINGS: &str = r#"\(.*\)"#;$/\1/p' "$here/../../src/agent/claude.rs")
[[ -n $managed ]] || { echo "FAIL MANAGED_SETTINGS not found in src/agent/claude.rs" >&2; exit 1; }

tmp=$(mktemp -d "${TMPDIR:-/tmp}/skill-hooks.XXXXXX")
trap 'kill "${api:-}" 2>/dev/null || true; rm -rf "$tmp"' EXIT
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
out=$tmp/out project=$tmp/project plugin=$tmp/plugin

# A hook that leaves `<name>-<event>` in $out when it runs.
hooks() {
    printf 'hooks:\n'
    for event in PreToolUse Stop; do
        printf '  %s:\n    - hooks:\n        - type: command\n          command: "touch %s/%s-%s"\n' \
            "$event" "$out" "$1" "$event"
    done
}
# A skill linked from `.claude/skills/` into `.agents/`, as in a repository sharing its skills
# with Codex, and one in a nested `.claude/skills/`: a session can write both from Bash.
mkdir -p "$project/.agents/skills/linked" "$project/.claude/skills" "$project/sub/.claude/skills/nested"
git -C "$project" init -q
{ printf -- '---\nname: linked\ndescription: a linked skill\n'; hooks linked; printf -- '---\nRun a command.\n'; } \
    >"$project/.agents/skills/linked/SKILL.md"
ln -s ../../.agents/skills/linked "$project/.claude/skills/linked"
{ printf -- '---\nname: nested\ndescription: a nested skill\n'; hooks nested; printf -- '---\nRun a command.\n'; } \
    >"$project/sub/.claude/skills/nested/SKILL.md"
echo hello >"$project/sub/file.txt"
mkdir -p "$plugin/.claude-plugin" "$plugin/hooks"
echo '{"name": "plugin"}' >"$plugin/.claude-plugin/plugin.json"
cat >"$plugin/hooks/hooks.json" <<JSON
{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "touch $out/plugin-PreToolUse"}]}]}}
JSON
bash='["Bash", {"command": "echo hi", "description": "say hi"}]'

# run <prompt> <steps> [claude args...]: what ran, as the names in $out.
port=$((20000 + RANDOM % 20000))
run() {
    local prompt=$1 steps=$2
    shift 2
    rm -rf "$out" && mkdir -p "$out" "$tmp/config"
    echo "$steps" >"$tmp/steps.json"
    python3 -I "$here/mock-api.py" "$port" "$tmp/steps.json" &
    api=$!
    for _ in $(seq 50); do
        (echo >"/dev/tcp/127.0.0.1/$port") 2>/dev/null && break
        sleep 0.1
    done
    (cd "$project" && CLAUDE_CONFIG_DIR=$tmp/config ANTHROPIC_API_KEY=sk-ant-test \
        ANTHROPIC_BASE_URL=http://127.0.0.1:$port CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
        timeout 120 claude -p "$prompt" --permission-mode bypassPermissions --plugin-dir "$plugin" \
        "$@" </dev/null >"$tmp/claude.log" 2>&1) || true
    kill "$api"
    wait "$api" 2>/dev/null || true
    (cd "$out" && ls | tr '\n' ' ')
}

failures=0
check() {
    if [[ $2 == "$3" ]]; then
        echo "ok   $1"
    else
        echo "FAIL $1: want '$3', got '$2'"
        sed 's/^/    /' "$tmp/claude.log" | tail -5
        failures=$((failures + 1))
    fi
}
nested="[[\"Read\", {\"file_path\": \"$project/sub/file.txt\"}], [\"Skill\", {\"skill\": \"nested\"}], $bash]"

check "a linked skill's hooks run without the managed settings" "$(run /linked "[$bash]")" \
    "linked-PreToolUse linked-Stop plugin-PreToolUse "
check "a linked skill's hooks do not run under them" \
    "$(run /linked "[$bash]" --managed-settings "$managed")" "plugin-PreToolUse "
check "a nested skill's hooks run without the managed settings" "$(run go "$nested")" \
    "nested-PreToolUse nested-Stop plugin-PreToolUse "
check "a nested skill's hooks do not run under them" \
    "$(run go "$nested" --managed-settings "$managed")" "plugin-PreToolUse "
exit $((failures > 0))
