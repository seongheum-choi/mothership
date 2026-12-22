# mothership

An agent deployer. mothership runs Claude Code agents for Linear agent sessions and Zulip conversations, across one or more repositories. Each Linear issue gets its own git worktree, and the agent's progress goes back to wherever the request came from.

Inspired by [Cyrus](https://github.com/cyrusagents/cyrus) (Apache-2.0); the home directory read restrictions follow its approach. This is an independent implementation in Rust.

Licensed under the [Apache License 2.0](LICENSE).

## How it works

| Surface | Request | Workspace | What the requester sees |
| --- | --- | --- | --- |
| Linear | Agent session created on an issue (delegation or @mention) or on a pull request in Linear's review, or a prompt in it | `<WORKTREES_DIR>/<ISSUE-ID>` on Linear's `branchName`, cut from the issue's [repository](#repositories); a non-git repository's own directory; for a session on a pull request, `<WORKTREES_DIR>/<ISSUE-ID>-pr<n>` on its head branch | Agent activities: which repository and why, thoughts, tool actions, progress lines, final response |
| GitHub | A review, review comment or PR comment that mentions the agent on a pull request | The pull request's session's worktree | The pull request's Linear session continues, or one is opened for it; the agent answers on GitHub with `gh` |
| Gerrit | A review that mentions the agent on a change whose topic is a Linear issue's key | The newest session of that issue | The Linear session continues; the agent answers on Gerrit with `gerrit-reply` |
| Zulip | @mention in a channel, or a direct message to the outgoing-webhook bot | `<home>/zulip-workspaces/<thread>`; every repository is read-only | :eyes: on receipt, then the reply and :check: |

- **One conversation, one worker:** turns run back to back, and each one resumes the same Claude session (`--resume`), or Codex thread.
- **Prompts during a turn:** a prompt that arrives while the agent works goes straight into the running process (`--input-format stream-json`), and Claude folds it into the current turn. Input closes at the turn's result, so anything later starts the next turn.
- **PR feedback:** `POST /github-webhook` takes the GitHub App's `pull_request_review` (submitted, with text), `pull_request_review_comment` (created) and `issue_comment` (created, on a PR) events, checked against `X-Hub-Signature-256`. Only comments and reviews whose `author_association` is `OWNER`, or whose author is in `GITHUB_TRUSTED_LOGINS`, are heard, only when their text mentions the agent's GitHub account (`@<GITHUB_MENTION_LOGIN>`, in any letter case), and only on same-repository PRs in the origins of the git repositories in `repos.json`; a repeated `X-GitHub-Delivery` id is answered 200 and dropped. Each pull request has its own session: the one a mention opened for it, else the newest Linear session recorded on its head branch that no other pull request opened. A branch stacked on a session's (`acme-593-3` on `acme-593`) is not that session's. That session gets the author, file and lines, URLs and the text quoted in a `<github_comment>` block as a prompt, and posts its results in Linear as usual. The agent replies with `gh-reply` (installed in its own `<home>/gh-reply` directory and put first on agents' `PATH`; it refuses an empty reply), which appends `<!-- mothership -->`; text with that marker is dropped, as are comments by bots (`type: Bot`). A session that gets 10 GitHub prompts within an hour is stopped and told so in Linear, and further GitHub feedback for it waits for the hour to pass. `issue_comment` events carry no branch, so the server looks the PR up with `gh api`. A pull request no session owns gets one: the first Linear issue its description links (`https://linear.app/<workspace>/issue/ACME-593`), or else the one its head branch is named after (`acme-593-3`, `alice/acme-593-fix` → `ACME-593`), gets a new session from `agentSessionCreateOnIssue` with the pull request as its external URL, titled `PR #<n>: <title>`. The session records the pull request, works in a worktree of its own (`<WORKTREES_DIR>/<identifier>-pr<n>`) on the head branch, and starts with the issue and the feedback; Linear's `created` webhook for it starts nothing. When no issue is found, mothership answers on the pull request that it found none, with the marker, and opens nothing; it answers so once per pull request: when the pull request's comments (`gh pr view --json comments`) already hold that marked answer, a new mention is only logged, so the answer survives a restart without being stored. Linking an issue or renaming the branch and mentioning the agent again opens the session. Feedback on a closed session's pull request is still only logged. With `GITHUB_WEBHOOK_SECRET` set, startup fails when no git repository has a GitHub origin or `<home>/gh-reply` cannot be written.
- **Sessions on a pull request:** a session opened on a pull request in Linear's review (such as its merge conflict button) carries no issue. Mothership takes the first `https://github.com/<owner>/<repo>/pull/<n>` URL in the `<pull-request-context>` block of its prompt context, looks the pull request up with `gh api`, and records the session on the issue its description links or its head branch names, as for a GitHub mention: a worktree of its own (`<WORKTREES_DIR>/<identifier>-pr<n>`) on the head branch, and the pull request's GitHub feedback comes to it. The issue's state is left as it is. Replies continue it from that record. When the pull request already has an open session (one a mention opened for it, or one on its head branch), mothership answers with that session's issue instead of opening a second. This needs GitHub feedback set up (`GITHUB_WEBHOOK_SECRET`), and the pull request must be a same-repository one in a git repository's origin.
- **Events not handled:** an agent session event that starts nothing, such as a session on a pull request with no issue found, a reply in such a session, or an action other than `created` and `prompted`, is logged (`[<session>] not started: <reason>`) and answered in the session with the reason as an error activity. Three events start nothing and are only logged: a `created` for a session already started (one mothership opened itself, or a redelivery), a `prompted` for a reply `mothership session reply` posted, which its running turn already has, and an event without `agentSession.id`, which names no session to answer. A stop signal starts nothing either: it stops the running turn, whose end is reported as stopped, or is answered as stopped when no turn runs.
- **Pull request links:** when a Linear turn ends, every GitHub pull request URL (`https://github.com/<owner>/<repo>/pull/<n>`) in its final response or interim thoughts, with fragment and query dropped, is added to the session's external URLs (`agentSessionUpdate` `addedExternalUrls`, labelled `<owner>/<repo>#<n>`), so the session shows the link and Linear can tie the session to the pull request once it is synced. With `GERRIT_URL` set, Gerrit change URLs under it (`<GERRIT_URL>/c/<project>/+/<n>`, patch set and file dropped) are added the same way, labelled `<project>/+/<n>`. Tool inputs are not searched, since they name pull requests the agent reads as often as ones it opens. Each URL is sent once per session and recorded in `state.json`; a failed update is logged, does not affect the turn, and is retried at the next turn that mentions the URL.
- **Gerrit:** in a repository whose `review_backend` in `repos.json` is `gerrit`, or that sets none under `REVIEW_BACKEND=gerrit`, issue sessions are told to commit with a `Change-Id`, push with `git push origin HEAD:refs/for/<base>%topic=<issue key>`, and amend and push again for a new patch set. Agents may not edit a clone's `.git/hooks/`, so install Gerrit's `commit-msg` hook in each main clone yourself (`curl -Lo .git/hooks/commit-msg <GERRIT_URL>/tools/hooks/commit-msg && chmod +x .git/hooks/commit-msg`); worktrees share it. For an HTTPS origin under `GERRIT_URL`, use the usual `git push origin HEAD:refs/for/…`. SSH origins still use SSH keys. `gerrit-reply <change> <patch-set> [<comment-id> <path> [<line>] | --new <path> <line>]` (installed in its own `<home>/gerrit-reply` directory, first on agents' `PATH`; it needs `jq` and `curl` and refuses an empty reply) posts the text on stdin to `POST /a/changes/<encoded-project>~<change>/revisions/<patch-set>/review` with `tag: mothership`: with a comment id, as a reply in that comment's thread that resolves it (`unresolved: false`); with `--new`, as a new comment on that line of the file, left unresolved (`unresolved: true`) so a question or a point stays open; else as a review message. With `GERRIT_URL` set, startup fails when `<home>/gerrit-reply` cannot be written. Without `GERRIT_URL`, startup and a reload that changes the repository list log a warning naming the git repositories that review in Gerrit.
- **Gerrit access** — Mothership starts a loopback proxy on a private port, separate from the webhook listener. A turn whose configured main clone has a Gerrit origin gets `GERRIT_URL`, `MOTHERSHIP_GERRIT_PROXY` and a random bearer token in `MOTHERSHIP_GERRIT_TOKEN`. With `<home>/allowed-domains` present, the Gerrit host must be listed for the turn to get access. Git's `GIT_CONFIG_COUNT` entries rewrite the Gerrit URL prefix to the proxy with `insteadOf` and supply the token in a URL-scoped HTTP header. The saved origin stays unchanged. Mothership uses a separate read-only token for its own fetches. The proxy attaches HTTP Basic credentials only to requests to the configured Gerrit server and refuses redirects. Use the final HTTPS URL without embedded credentials. Deploy the updated `unshipped-work` hook with the binary.
  - **Scope** — The turn token covers one project, selected from the main clone's origin. Anyone who can reach the proxy with that token can fetch the project, post tagged replies to its changes and look up its non-abandoned patch sets by commit. A push must target `refs/for/*` and cannot delete refs. The proxy checks the whole command list before streaming the pack. It rejects compressed or signed push commands and command lists over 1 MiB. Other REST endpoints and votes in review JSON are refused. The only allowed `%` options are `topic=<value>`, `wip`, `ready`, `private`, `hashtag=<value>` and `m=<message>`. The proxy rejects all `git push -o` options. The token can affect other issues in the same project. It expires when the turn and its host runs end. Requests already accepted can finish. Keep live tokens out of logs.
  - Pushes from shallow clones return HTTP 403 because the proxy rejects `shallow <sha>` lines. Use a full clone to push.
  - **Linux networking** — Claude Bash bypasses its HTTP proxy for `127.0.0.1`, which belongs to Bash's isolated network namespace. The gateway listens on `127.0.0.2` so Git and curl go through Claude's HTTP proxy. For turns with access, mothership adds this address to Claude's network allowlist. The list works by host, so other services listening on that address or all interfaces may also be reachable. Restricted Codex and host runs use their own loopback bridge to `gerrit.sock`.
  - **Isolation** — Store `GERRIT_HTTP_PASSWORD` in `<home>/.env` or a systemd credential. Avoid process environment settings such as systemd `Environment=` or a launchd plist because the same user can see them with `ps eww` on macOS. If the password is inherited, mothership passes it through an anonymous pipe and re-executes itself with the variable removed before starting any workers. It also ignores that key in `AGENT_ENV`. It writes no password to Git config, credential stores or wrapper files. Sandbox read rules cover the instance's `.env` and systemd credentials. Hooks and MCP servers running outside the OS sandbox still require trust. A process with the service user's unrestricted file access could read that user's original secret files. Keep credentials out of clone URLs, global helpers and other files open to agents.
- **Gerrit feedback:** with `GERRIT_TRUSTED_EMAILS` set, mothership polls Gerrit's REST API as the agent's account every `GERRIT_POLL_SECONDS` (`GET /a/changes/?q=owner:self -age:<since the last poll>&o=MESSAGES&o=DETAILED_ACCOUNTS`, with `GERRIT_UPLOAD_USERNAME`'s changes too when it is set), so it needs no hook on the server, no public URL and no shared secret. Each change message on the agent's own changes written since the last poll is a review, heard as the webhook's are below. How far the poll got is kept in `state.json`, so reviews posted while mothership is down are heard once it is back; the first poll of a fresh `state.json` only marks where to start. While Gerrit fails, the wait between polls doubles, up to 16 intervals, and each failure is logged as a warning. With `GERRIT_WEBHOOK_TOKEN` set as well, `POST /gerrit-webhook` takes Gerrit's `comment-added` event as JSON, in the shape `gerrit stream-events` prints it, with `Authorization: Bearer <GERRIT_WEBHOOK_TOKEN>`; a wrong or missing token is answered 401. Mothership reads `type`, `change.project`, `change.topic`, `change.number`, `change.url`, `patchSet.number`, `author.email` (and `name`, `username`) and `comment`; other event types are answered 200 and dropped. The webhooks plugin cannot send a token or sign its requests, so a `comment-added` hook (the hooks plugin) is what posts them. The poll and the webhook record each change message they hear in `state.json`, so a review both of them see starts one turn. Only reviews whose author's email is in `GERRIT_TRUSTED_EMAILS` are heard, never those of the agent's account (`GERRIT_USERNAME`), only on projects that are the `origin` of a git repository in `repos.json` (an origin on `GERRIT_URL`'s host: `https://host/a/<project>`, `https://host/<project>.git` or `ssh://user@host:29418/<project>`), and only on changes with a topic. The topic picks the newest Linear session of the issue with that key in that repository, so every layer of a stack, all pushed with the issue's key, reaches the issue's newest session; a closed session's reviews are logged and ignored. Mothership then reads the review's message and comments as the agent's account (`GET /a/changes/<n>/messages` and `/comments`): the message the poll found, or for an event the author's message with its text, and the author's comments stamped the same second. The review is heard only when its message or one of those comments mentions `@<GERRIT_MENTION>` (`@name` or `@name@domain`, in any letter case); a message tagged `mothership` is the agent's own and is dropped. The session gets the message and each comment quoted in a `<gerrit_comment>` block, each with the `gerrit-reply` command that answers it, and the same cap as GitHub, counted apart from it: 10 Gerrit prompts within an hour stop it and pause Gerrit feedback for it until the hour passes.
- **Stop:** a Linear stop signal kills the agent's whole process group.
- **Start watchdog:** an agent that announces no session (`system:init`, or Codex's `thread.started`) within `AGENT_START_TIMEOUT` is killed with its process tree, and the turn fails with an error that links [the macOS privacy section](#agent-does-not-start-macos-privacy-prompts), so a hang shows up in minutes rather than as a silent session.
- **Background work:** a Claude turn that ends while background tasks it started (`Agent` calls, background `Bash`) still run keeps its agent and its input open, so Claude Code wakes the agent when they finish and its next answer reaches the session without anyone prompting it. Claude Code reports the running tasks in `background_tasks_changed`; with input closed, Claude Code 2.1.304 stops a background agent still running ten minutes in and exits. In Linear the wait shows as the session's plan (`agentSessionUpdate`'s `plan`, a technology preview): one step, `Waiting for N background task(s) to finish before the agent exits.`, `inProgress` while the agent waits, then `completed` once an answer comes after the tasks finished, or `canceled` with the reason when the wait ends first: after `AGENT_BACKGROUND_TIMEOUT` the input closes anyway, and an agent that is stopped or exits leaves the wait too. When the plan cannot be set, the same text goes out as an ephemeral thought. Prompts that arrive meanwhile join the running agent. An agent kept open this way may answer several times; each answer is reported except one that repeats the last reported answer word for word without answering a new prompt, and the service log numbers every answer and says why it came (`answer 2 of the agent, unasked: woken by its background work`, `to 1 prompt(s) that joined it`, `unasked and the same as the last: not reported again`).
- **Closed issues:** when an issue moves to a completed or canceled state or is deleted, its running sessions stop and its worktree under `WORKTREES_DIR` is removed from the session's own repository, ignored files such as `.env` or `build/` included; the branch stays, and a worktree with uncommitted changes is kept with a warning. After each worktree it removes, mothership runs the repository's `after_worktree_remove`, if it has one, to clean up what the worktree kept outside it, such as its databases. A worktree that an open session of another issue records (a stacked branch) or that a new prompt reopened meanwhile stays. A non-git repository's directory is never removed. GitHub feedback on a closed session's PR is logged and ignored until the session is prompted again in Linear. When the app is unassigned or undelegated, running sessions stop with a note and the worktree stays. This needs the Linear app's `Issue` data-change and app notification webhooks.
- **Worktrees:** a new branch is cut from `origin/<BASE_BRANCH>` with no upstream, so a bare `git push` never targets the base branch. An existing local or remote branch is continued, and an existing checkout is reused. An issue's existing `<WORKTREES_DIR>/<ISSUE-ID>` is reused when it is a worktree of the session's repository, cut from its main clone or from another clone with the same `origin`; when a worktree of another repository holds it, as when two sessions of one issue work in different repositories, the session gets `<WORKTREES_DIR>/<ISSUE-ID>-<repository name>` instead. Only one agent runs per worktree at a time.
- **Home directory:** agents may read only their workspace, their repository's main clone (every repository's, in Zulip), and plugin directories. Every other entry under `$HOME` gets a `Read` deny rule, except the paths in `SANDBOX_READ`, `SANDBOX_WRITE` and `SANDBOX_SKIP_DENY` and the progress directory. Claude Code applies deny rules under `bypassPermissions` too. An `Edit` deny rule, which Claude Code applies to every file-editing tool, covers every entry of `MOTHERSHIP_HOME` except the session's own workspace, the progress directory and `SANDBOX_WRITE`, so an agent cannot change `.env`, `repos.json`, `modes/`, `plugins/` or another session's worktree for later sessions. `$CREDENTIALS_DIRECTORY`, where systemd puts the [credentials](#secrets-in-systemd-credentials) mothership reads, gets a `Read` deny rule whatever `SANDBOX_READ` says, so an agent cannot read the other Claude tokens there. The sandbox folds `Edit` deny rules into Bash's writes too, and a commit from a worktree writes the clone's `.git` (objects, refs, the worktree's own index under `worktrees/`), so the session's clone keeps its `.git` editable except `config`, `hooks/` and the other worktrees' metadata. dotenv loaders (diesel's, for one) read the first `.env` above the working directory and fail on one they may not read, so at startup mothership puts an empty, readable `.env` in `WORKTREES_DIR` and `<home>/repos` when they are inside `MOTHERSHIP_HOME`; the search stops there before it reaches mothership's own `.env`.
- **Bash sandbox:** Bash runs in Claude Code's sandbox (Seatbelt on macOS, bubblewrap on Linux), which enforces the deny rules on every process it starts and allows writes only to the working directory, `SANDBOX_WRITE` and the session's own directory under `<home>/progress`. Commands cannot opt out of it, and `CLAUDE_CODE_OAUTH_TOKEN` is hidden from Bash. Its limits:
  - Without Seatbelt (macOS) or bubblewrap and socat (Linux), the session fails (`failIfUnavailable`) rather than run unconfined.
  - The sandbox judges a symlink by its target, so `SANDBOX_READ` and `SANDBOX_WRITE` list each path's resolved target next to it, as read at startup. A path that does not exist yet is resolved through its nearest existing ancestor, so `/tmp/corgi` also gets `/private/tmp/corgi`.
  - The Read, Edit and Write tools, hooks and MCP servers run outside it; only the deny rules bind them, and nothing stops the Edit and Write tools from writing in `$HOME` outside `MOTHERSHIP_HOME`.
  - Bash cannot write the names Claude Code's sandbox protects inside the working directory: shell rc files, `.gitconfig`, `.gitmodules`, `.ripgreprc`, `.mcp.json`, `.vscode/`, `.idea/`, `.git/hooks/`, and in `.claude/` its `settings.json`, `settings.local.json`, `launch.json`, `hooks/`, `skills/`, `commands/` and `agents/`, new or existing. The rest of `.claude/` stays writable to Bash: `CLAUDE.md`, `rules/`, `plugins/`, `mcp.json`, `worktrees/` and any other new file there (measured on Linux). No setting lifts this. On macOS it holds at any depth, and on Linux only for the first few levels, which is why a command can pass on Linux and fail on macOS. `SANDBOX_WRITE` paths outside the working directory are not affected. So a `CARGO_HOME` inside the workspace cannot unpack a crate that ships `.gitmodules` (`wasi 0.11`: `failed to unpack … .gitmodules … Operation not permitted`). Keep it at its default `~/.cargo` with `~/.cargo/registry,~/.cargo/git` in `SANDBOX_WRITE`. [Host runs](#host-runs) refuse the same names except `.idea`, and all of `.claude/` rather than those parts of it (`PROTECTED_DIRS` in `src/host/seatbelt.rs`), so they help only with an `.idea` inside the workspace, as `pnpm install` can write; a `git` run may also write the workspace's `.claude/`, held to what `origin`'s default branch has there.
  - The other `AGENT_ENV` values, such as `GH_TOKEN`, are visible to Bash.
  - Network: direct connections are blocked and everything goes through the sandbox's proxy, which under `bypassPermissions` lets any host through. With a `<home>/allowed-domains` file (one host per line, `*.` for subdomains, `#` comments; read every turn) the proxy refuses every other host, and the command fails with `host is not on the allow list`; local ports stay reachable. [`contrib/allowed-domains`](contrib/allowed-domains) is Claude Code on the web's Trusted list to start from. The same list binds [host runs](#host-runs), `after_worktree_remove` and [Codex](#codex) turns, through mothership's own egress proxy (see [Host runs](#host-runs)); WebFetch, MCP servers and hooks still reach any host, and a host it allows, such as `github.com` or `*.amazonaws.com`, can still carry data out. Without the file, startup warns that every one of them, Bash included, reaches any host.
  - `gh` cannot reach the keyring or read `~/.config/gh`, so it needs `GH_TOKEN` in `AGENT_ENV`, and a config directory of its own: see [sandbox host setup](#sandbox-host-setup).
- **Hooks:** Claude Code runs hooks outside the sandbox, and reads them from the `hooks:` frontmatter of skills, commands and agents too, files a session can write: a skill a `.claude/skills/` link points to under `.agents/`, or a nested `<dir>/.claude/skills/`, which loads once the agent reads a file in `<dir>`. So mothership starts Claude Code with the managed setting `strictPluginOnlyCustomization: ["hooks"]` (passed with `--managed-settings`, as an embedding host), under which only plugin and managed hooks run. The hooks of the settings files a session cannot write, `~/.claude/settings.json` and the workspace's `.claude/settings.json` and `.claude/settings.local.json`, are copied each turn into a plugin of their own in `<home>/settings-hooks/<session>/`, which agents can neither read nor edit, so they keep running. A project agent's frontmatter hooks never run under `claude -p` anyway. If the host has managed settings of its own (`/etc/claude-code/managed-settings.json`, an MDM policy, server-managed settings), Claude Code drops mothership's unless they set `parentSettingsBehavior` to `"merge"`, or lock hooks themselves. `tests/claude/skill-hooks.test.sh` checks this against the installed Claude Code (2.1.346 when written) and is skipped where `claude` is missing.
- **Host runs:** what the sandbox keeps Bash from starting, mothership runs for the session; see [Host runs](#host-runs).
- **Progress:** every agent process gets `MOTHERSHIP_PROGRESS_FILE`, in the session's directory `<home>/progress/<session>/`, which only that session writes. Other sessions' directories are denied as the turn's rules are made, so a session that starts later is not hidden from a turn already running. Lines that tools or skills append to it, from any depth of the process tree, show up in Linear as thoughts. Long-running skill workflows use it to report their phases.
- **Temporary files:** `TMPDIR` and `CLAUDE_CODE_TMPDIR` are the session's own directory, named by 16 hex digits of the session key's SHA-256 so it has a fixed length however long the key (a Zulip topic) is: `/tmp/ms-<uid>/<hash>` on macOS, `<home>/session-tmp/<hash>` elsewhere. Only that session may read or write it; other sessions' directories, and on macOS Claude Code's shared `/tmp/claude-<uid>`, are denied to the Read tool, the edit tools and Bash, by both `/tmp` and `/private/tmp` paths. mothership makes each directory `0700` and refuses one that is a link or another user's. They replace any `TMPDIR` that `AGENT_ENV` forwards. The path is short for what Claude Code makes in it: its sandbox's bridge sockets (`srt-mux-<pid>-<n>.sock`) fail the sandbox and the turn past `sun_path` (104 bytes on macOS, 108 on Linux), and on macOS Claude Code gives Bash `<CLAUDE_CODE_TMPDIR>/claude-<uid>` as `TMPDIR` only while that is at most 44 bytes, the shared `/tmp/claude-<uid>` past it, which `<home>/session-tmp/<hash>` always is. Startup fails when the directory would cross either limit (`MOTHERSHIP_ALLOW_LONG_TMPDIR` makes that a warning and keeps `<home>/session-tmp` on macOS too, for a `claude` that makes no sockets, such as the integration tests' fake, whose sandbox cannot write `/tmp`). macOS `/usr/bin/mktemp` without a template ignores `TMPDIR` and uses `/var/folders`, which the sandbox blocks; use `mktemp -p "$TMPDIR"` or a template such as `mktemp "$TMPDIR/x.XXXXXX"`. [Host runs](#host-runs) get a directory of their own instead.
- **Environment:** `MOTHERSHIP_AGENT` (the `AGENT_NAME` setting) and `MOTHERSHIP_SURFACE` (`linear` or `zulip`) let hooks and skills tell where they run. The keys named in `AGENT_ENV` are forwarded on top, so secrets like `CLAUDE_CODE_OAUTH_TOKEN` can live only in `<home>/.env` or a systemd credential instead of the daemon config.

Agents run as `claude -p --input-format stream-json --output-format stream-json`. The `--settings` deny rules, `--mcp-config` (Linear's hosted MCP through mothership's `/linear/mcp` on `BIND`, which adds the app token current at each request so a turn outlives a token refresh, plus `MCP_CONFIGS`), and `--plugin-dir` for each plugin are generated per turn.

## Extending

| To add | Where |
| --- | --- |
| A chat or tracker (Slack, GitHub issues) | Implement `session::Surface`, whose `place` returns the `session::Place` its turns run in (the worker makes it a `Launch` with `Place::launch`), and add its routes in `app/router.rs` |
| A tunnel (ngrok, ...) | A `tunnel::Tunnel` variant and its command |
| A review system | A `review::ReviewBackend` variant for its instructions, and a module in `review/` beside `github/` and `gerrit/` that finds the session its feedback continues and hands it to `review::intake::submit` |
| An agent runtime | An `agent::Runner` variant and a module in `src/agent/` that builds its command line and turns its output into `agent::Event`s |
| Skills for every session | Drop a Claude Code plugin directory into `<home>/plugins/`; it loads on the next turn |
| A working mode picked by Linear labels | A [`<home>/modes/<name>.md`](#modes) file |
| A personal bot only its owner can call | `LINEAR_TRUSTED_USERS` and `ZULIP_TRUSTED_EMAILS`; see [Who can call the agent](#who-can-call-the-agent) |

### Bundled plugins

`plugins/` holds plugins that ship with mothership. None load until installed, by copying or symlinking the directory into `<home>/plugins/`:

```sh
mkdir -p ~/.mothership/plugins
ln -s "$PWD/plugins/unshipped-work" ~/.mothership/plugins/   # run from the mothership checkout
```

| Plugin | What it does |
| --- | --- |
| `unshipped-work` | Stop hook. In an issue worktree with uncommitted tracked changes or commits no remote has, the agent's first Stop is sent back to commit and push, or to say why the work stays unshipped. The second Stop always passes. Directories that are not linked worktrees, such as Zulip workspaces, are left alone. With `GERRIT_URL` set, where a push to `refs/for/*` leaves no remote branch, a commit counts as pushed when Gerrit has it as a patch set of a change that is not abandoned (`GET /a/changes/?q=project:<encoded-project>+commit:<sha>+-is:abandoned` through the turn proxy), so an amended commit not pushed again still sends the agent back; an unreachable Gerrit counts as not pushed. |

## Settings

Settings come from the process environment, [systemd credentials](#secrets-in-systemd-credentials) or `<home>/.env`, and the first of these that has a key wins. `<home>` is `~/.mothership` unless `MOTHERSHIP_HOME` says otherwise.

| Key | Default | |
| --- | --- | --- |
| `BASE_URL` | required | Public URL; the OAuth redirect is `<BASE_URL>/callback` |
| `LINEAR_CLIENT_ID`, `LINEAR_CLIENT_SECRET`, `LINEAR_WEBHOOK_SECRET` | required | |
| `REPO_PATH` | required without `repos.json` | Main clone that worktrees are cut from; ignored when [`<home>/repos.json`](#repositories) exists |
| `LINEAR_TRUSTED_USERS` | | Comma-separated Linear user ids or emails who may [call the agent](#who-can-call-the-agent); unset, anyone in the workspace can |
| `LINEAR_WORKSPACE` | recommended | The Linear workspace (URL key or ID) this instance serves; startup, `/callback` and token refresh refuse a token from any other. Unset, the first workspace to install the app is pinned |
| `BIND` | `127.0.0.1:3456` | |
| `AGENT_NAME` | `mothership` | Exported as `MOTHERSHIP_AGENT` |
| `CLAUDE_CODE_OAUTH_TOKENS` | | Comma-separated Claude tokens in priority order. A nonempty list takes precedence over `CLAUDE_CODE_OAUTH_TOKEN`. Claude receives only the selected value under the singular name. Leave the list out of `AGENT_ENV`. See [Claude usage limit](#claude-usage-limit) |
| `AGENT_ENV` | | Comma-separated keys whose values (from the environment, credentials or `.env`) are forwarded into every agent process, e.g. `CLAUDE_CODE_OAUTH_TOKEN`; a listed key with no value is warned about at startup |
| `SANDBOX_READ` | | Comma-separated home paths (files or directories, `~/` allowed) every agent may read besides its workspace and repositories, e.g. `~/.gitconfig,~/.rustup,~/.cargo`. Symlink targets are added; home itself is refused at startup. Without it, git config and toolchains under `$HOME` are unreadable and `git commit` and `cargo` fail Git also needs the targets of any `[include]` in `~/.gitconfig`, and a mise-managed toolchain needs `~/.config/mise` and `~/.local/share/mise` here plus `~/.local/state/mise` and `~/.cache/mise` in `SANDBOX_WRITE`. |
| `SANDBOX_WRITE` | | Comma-separated paths Bash may write, and every agent may read, besides the working directory, e.g. `~/.cargo/registry,~/.cargo/git`. Symlink targets are added; home itself is refused at startup |
| `SANDBOX_SKIP_DENY` | | Comma-separated entries directly under home (`~/Documents,~/Desktop`) that get no deny rule, for macOS hosts where the [privacy approval](#agent-does-not-start-macos-privacy-prompts) cannot be given. The trade-off: the Read tool, and every command in Bash, can then read everything in those folders. Paths are not resolved, and anything deeper than one level is refused at startup |
| `HOST_SANDBOX` | `/usr/bin/sandbox-exec` on macOS, `/usr/bin/bwrap` elsewhere | What confines [host runs](#host-runs) and [Codex](#codex) turns; read at startup. A file named `bwrap` runs them under bubblewrap, any other under `sandbox-exec`. When it is not a file, host runs are off: sessions get no `MOTHERSHIP_RUNS` and no list of the repository's `commands`; Codex turns fail and Claude Code's usage limit no longer moves turns to Codex; and startup warns |
| `CONTAINER_RUNTIME` | `nerdctl` | The CLI that starts [sandbox runs](#sandbox-runs)' containers: nerdctl on rootless containerd (Linux) or colima's containerd (macOS); another Docker-compatible CLI works too. Looked for on mothership's `PATH`; read at startup. Of mothership's environment it gets only `PATH`, `HOME`, `XDG_RUNTIME_DIR`, `CONTAINERD_ADDRESS`, `CONTAINERD_NAMESPACE`, `CONTAINERD_SNAPSHOTTER`, `NERDCTL_TOML`, `DOCKER_HOST`, `DOCKER_CONTEXT` and `DOCKER_CONFIG` |
| `CONTAINER_START` | | A shell command that starts the runtime, e.g. `colima start`. Before a [sandbox run](#sandbox-runs) mothership asks `<CONTAINER_RUNTIME> info`; when that fails it runs this with `/bin/sh -c` in its own environment, outside any sandbox, and waits up to 3 minutes for it, once for runs that arrive together. A start that fails or takes longer answers the run with an error. Unset, the runtime is never started; read at startup |
| `CONTAINER_STOP` | | A shell command that stops the runtime, e.g. `colima stop`, run like `CONTAINER_START` once no sandbox run has needed the runtime for `CONTAINER_IDLE`. Only a runtime mothership started is stopped, never one the operator started, and a run that arrives meanwhile keeps it up. A runtime mothership started before a restart counts as the operator's |
| `CONTAINER_IDLE` | `1800` | Seconds after the last sandbox run before `CONTAINER_STOP` runs |
| `AGENT_START_TIMEOUT` | `120` | Seconds an agent may run without announcing its session before it is killed and the turn fails |
| `AGENT_BACKGROUND_TIMEOUT` | `7200` | Seconds an agent that answered may keep running for its [background work](#how-it-works) before its input closes |
| `BASE_BRANCH` | `main` | Ignored when `repos.json` exists |
| `WORKTREES_DIR` | `<home>/worktrees` | |
| `AGENT_RUNNER` | `claude` | `claude` or [`codex`](#codex); anything else is warned about and runs Claude Code. Read again before every turn, so a change applies to the next turn without a restart. A repository, a mode, a label or a message can choose another; see [Model and effort](#model-and-effort) |
| `CODEX_BIN` | `codex` | The Codex CLI, for `AGENT_RUNNER=codex` and [host runs](#host-runs). A name without a `/` is looked for on the `PATH` an agent runs with — the one `AGENT_ENV` forwards, or mothership's own when it forwards none, behind the `gh-reply` and `gerrit-reply` directories — so it is found where the turn will run it; an absolute path, or one starting with `~/` for your home, is taken as it is. Either must be an executable file, and any other relative path with a `/` is refused at startup. Under launchd that `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin`, and a `PATH` in `.env` loses to it, so give the path (`~/.local/bin/codex` for the standalone installer) |
| `MISE_BIN` | `mise` | The mise that installs a repository's tools for [`mise_install`](#mise-tools), found on mothership's own `PATH`; a name or an absolute path, like `CODEX_BIN` |
| `CLAUDE_BIN`, `CLAUDE_MODEL`, `CLAUDE_FALLBACK_MODEL` | `claude`, `opus`, `sonnet` | `CLAUDE_BIN` is found like `CODEX_BIN`, and a turn runs what that finds. On macOS with the native installer, point `CLAUDE_BIN` at `~/.local/share/claude/ClaudeCode.app/Contents/MacOS/claude`; launched through `~/.local/bin/claude`, privacy prompts name a version number ("2.1.x") that changes with every update |
| `CLAUDE_EFFORT` | | The effort for every turn: one of the [effort levels](#model-and-effort); unset (or anything else, which is warned about) leaves it off. Like `CLAUDE_MODEL` and `CLAUDE_FALLBACK_MODEL`, it applies from the next turn without a restart; see [Model and effort](#model-and-effort) |
| `CHAT_PERMISSION_MODE` | `auto` | Issue sessions always use `bypassPermissions` |
| `MCP_CONFIGS` | | Comma-separated extra MCP config files, for every repository |
| `REVIEW_BACKEND` | `github` | `github` or [`gerrit`](#how-it-works): what issue sessions are told to do with finished work, in repositories without their own `review_backend` |
| `APPEND_SYSTEM_PROMPT_FILE` | | Replaces the review backend's instructions in issue sessions of git repositories without their own `prompt_file` |
| `GITHUB_WEBHOOK_SECRET` | | Turns on GitHub PR feedback (`POST /github-webhook`); the GitHub App's webhook secret |
| `GITHUB_MENTION_LOGIN` | required with `GITHUB_WEBHOOK_SECRET` | The agent's GitHub login (`acme-bot`); PR feedback that does not mention `@<login>` is ignored |
| `GITHUB_TRUSTED_LOGINS` | | Comma-separated GitHub logins heard besides the repository owner. On an organisation repository GitHub reports even the owner's own account as `MEMBER`, so list it here |
| `GITHUB_APP_CLIENT_ID`, `GITHUB_APP_CLIENT_SECRET` | | A GitHub App whose user access token agents get as `GH_TOKEN`; see [GitHub auth](#github-auth) |
| `GERRIT_URL` | | Turns on [Gerrit](#how-it-works) (`https://gerrit.example.com`): the local proxy and `gerrit-reply` |
| `GERRIT_USERNAME`, `GERRIT_HTTP_PASSWORD` | required with `GERRIT_URL` | The agent's Gerrit account and its HTTP password (Settings → HTTP Credentials). Mothership uses them for the proxy and review feedback. The password is never forwarded to agents |
| `GERRIT_UPLOAD_USERNAME`, `GERRIT_UPLOAD_PASSWORD` | `GERRIT_USERNAME`'s | A second account and its HTTP password that pushes sign in with, so it uploads and owns the agent's changes; replies, fetches and polling keep `GERRIT_USERNAME`. Commits need its email as committer. Set the password in `<home>/.env` or a systemd credential: startup refuses it in the process environment |
| `GERRIT_TRUSTED_EMAILS` | required with `GERRIT_WEBHOOK_TOKEN` | Comma-separated account emails whose reviews are heard; turns on [Gerrit feedback](#how-it-works) by polling (see [Hearing Gerrit reviews](#hearing-gerrit-reviews)) |
| `GERRIT_POLL_SECONDS` | `60` | How often Gerrit feedback polls the agent's changes |
| `GERRIT_WEBHOOK_TOKEN` | | Also takes reviews through `POST /gerrit-webhook`; the bearer token the `comment-added` hook sends |
| `GERRIT_MENTION` | `GERRIT_USERNAME` | What a review writes after `@` to address the agent; reviews that mention nobody by it are ignored |
| `ZULIP_SITE`, `ZULIP_BOT_EMAIL`, `ZULIP_API_KEY`, `ZULIP_WEBHOOK_TOKEN` | | Turn on Zulip (`POST /zulip-webhook`) |
| `ZULIP_TRUSTED_EMAILS` | | Comma-separated sender emails the Zulip bot [answers](#who-can-call-the-agent); unset, it answers anyone |
| `CLOUDFLARE_TOKEN`, `CLOUDFLARED_BIN` | | Supervise a remotely-managed Cloudflare tunnel |
| `LINEAR_ACCESS_TOKEN`, `LINEAR_REFRESH_TOKEN` | | Seed tokens, used only while `state.json` has none |

State (Linear tokens, and each conversation's repository, workspace and Claude session id or Codex thread id) is kept in `<home>/state.json` with mode 0600.

### Repositories

`<home>/repos.json` lists the repositories one mothership works on. Without it, `REPO_PATH` and `BASE_BRANCH` describe a single repository, named after its directory. One mothership serves one Linear workspace, so each instance (each `MOTHERSHIP_HOME`) has its own `repos.json`. The file is read at startup, and a mistake in it stops startup: overlapping or nested paths, a `git` entry whose path is not the top of a git repository, a missing `prompt_file` or `mcp_configs` file.

```json
[
  {
    "name": "mothership",
    "path": "~/src/mothership",
    "base_branch": "main",
    "labels": ["backend"],
    "linear_teams": ["EN"],
    "linear_projects": ["Mothership"],
    "prompt_file": "~/.mothership/prompts/mothership.md",
    "mcp_configs": ["~/.mothership/mcp/github.json"],
    "model": "opus",
    "effort": "high"
  },
  { "name": "notes", "path": "~/notes/notes", "git": false, "linear_projects": ["Notes"] }
]
```

| Field | Default | |
| --- | --- | --- |
| `name` | required | Letters, digits, `-`, `_`, `.`; unique |
| `path` | required | Main clone (absolute or `~/`), or the directory a non-git repository works in |
| `base_branch` | `main` | New issue branches start from `origin/<base_branch>`; not allowed with `"git": false` |
| `labels`, `linear_teams`, `linear_projects` | | Route issues here. Each value matches a name (case-insensitive) or an id, and a project's slug or a team's key (`EN`). No value may be claimed by two repositories |
| `prompt_file` | | Replaces the review backend's instructions (and `APPEND_SYSTEM_PROMPT_FILE`); in a non-git repository it follows the no-commit instructions |
| `mcp_configs` | | MCP config files added for sessions here, after `MCP_CONFIGS` |
| `commands` | | Shell commands by name (letters, digits, `-`, `_`) that mothership runs for a session outside its sandbox, under the same rules; each value is the command, or `{"command": "…", "when": "…"}` to tell the agent when to use it; see [Host runs](#host-runs) |
| `after_worktree_remove` | | A shell command mothership runs with `/bin/sh -c` after it removes one of this repository's worktrees for a [closed issue](#how-it-works), with the removed worktree's path in `MOTHERSHIP_REMOVED_WORKTREE` (`scripts/worktree-db.sh prune`). It runs in the main clone, never in the removed worktree, whose files the agent wrote, under `HOST_SANDBOX` like a [host run](#host-runs): `SANDBOX_READ` and `SANDBOX_WRITE`, the main clone writable, the agents' `AGENT_ENV`, the network held to `<home>/allowed-domains` when it exists and Unix sockets refused, so a database is reached over TCP (`localhost:5432`), not its socket, and on Linux only while `<home>/allowed-domains` is missing: with it, a run on Linux has a network namespace of its own, so no local port is reachable, while one on macOS still reaches every localhost port (see [Host runs](#host-runs)). It is killed after 10 minutes. A failure, a timeout or a missing `HOST_SANDBOX` is logged as a warning and changes nothing else; a worktree that stays gets none. A blank value stops startup |
| `sandbox_image` | | The image [sandbox runs](#sandbox-runs) start their containers from, built beforehand by the operator; without it the repository's sandbox runs are refused |
| `sandbox_limits` | | The most this repository's [sandbox runs](#sandbox-runs) may ask for, as an object with any of `memory_mb`, `cpus`, `pids`, `file_size_mb`, `disk_mb` and `timeout_secs`; each one left out keeps the instance ceiling. A value that is not a number above 0 is logged as an error at startup and on reload, and the repository's sandbox runs are refused |
| `runner`, `model`, `fallback_model`, `effort` | `AGENT_RUNNER`, `CLAUDE_MODEL`, `CLAUDE_FALLBACK_MODEL`, `CLAUDE_EFFORT` | For sessions in this repository; see [Model and effort](#model-and-effort). A `runner` other than `claude` or `codex`, or an `effort` that is not one of the [effort levels](#model-and-effort), stops startup, and a reload keeps the previous list |
| `review_backend` | `REVIEW_BACKEND` | `github` or `gerrit`: which review backend's instructions this repository's issue sessions get. Any other value stops startup, and a reload keeps the previous list. With `GERRIT_URL` set, a git repository reviewing in Gerrit whose main clone's `origin` is no project under `GERRIT_URL` does the same, and one whose `commit-msg` hook (`git rev-parse --git-path hooks/commit-msg`) is missing or not executable is warned about; see [Moving a repository to Gerrit](#moving-a-repository-to-gerrit) |
| `git` | `true` | `false`: no worktree; sessions work in `path` directly, and only one turn runs there at a time while other sessions' turns wait; they are told not to commit or open pull requests |
| `mise_install` | `false` | `true`: install the tools the default branch's mise config pins, outside every sandbox, whenever mothership fetches that branch; see [mise tools](#mise-tools). Not allowed with `"git": false` |

A Linear session picks its repository when it starts and keeps it for every later turn. The first rule that matches decides:

1. `[repo=<name>]` in the @mention or reply, then in the issue description
2. A label: `repo:<name>`, or one listed in `labels`
3. The issue's project
4. The issue's team

A directive inside backticks or a fenced code block is quoted, not given, and is ignored; this holds for `[runner=…]`, `[model=…]` and `[effort=…]` too.

With a single repository none of this is read: every session works there, as before `repos.json`.

The project, team and labels come from a GraphQL lookup, because webhook payloads carry none of them. The session's first thought names the repository and the rule. If no rule decides, a `[repo=…]` or `repo:` label names an unknown repository, the lookup fails, or one rule points at two repositories, the session asks and waits. Replies that do not settle it are kept, except one whose `[model=…]` or `[effort=…]` is refused, which is meant to be sent again corrected. Webhooks are handled concurrently, so replies sent moments apart are usually, but not always, taken in the order they were sent. A reply carrying `[repo=<name>]` starts the work, with the issue context it was created with and every reply kept until then; it is read before the description, so it also corrects a wrong `[repo=…]` there.

A session that started before `repos.json` keeps the repository its worktree was cut from; if that worktree is gone, it goes to the git repository whose main clone has the branch the worktree was first cut on, when exactly one does, ahead of anything on the issue, and is otherwise routed like a new session; either way its worktree is cut again on that branch. That branch is recorded only when the worktree is cut, so a branch the agent switched to later, such as a stacked one, is not where it resumes. A session whose repository has been removed from `repos.json` stops with an error instead of starting over somewhere else.

#### Moving a repository to Gerrit

mothership changes neither a clone's `origin` nor its hooks: worktrees share the main clone's config, so move them in this order, between turns:

1. Point the main clone at Gerrit, with no credentials in the URL: `git -C <main clone> remote set-url origin <GERRIT_URL>/a/<project>`. mothership's Gerrit proxy signs in for it.
2. Install Gerrit's `commit-msg` hook where git looks for it, `core.hooksPath` included. When the repository has its own hook installer, run it again after this, so it keeps Gerrit's hook alongside its own:

   ```sh
   hook=$(git -C <main clone> rev-parse --path-format=absolute --git-path hooks/commit-msg)
   curl -fsSLo "$hook" <GERRIT_URL>/tools/hooks/commit-msg && chmod +x "$hook"
   ```

3. With `GERRIT_WEBHOOK_TOKEN` set, add the project to `MOTHERSHIP_PROJECTS` in the mothership hook on the Gerrit server, so its events reach mothership; mothership cannot see that list. The poll needs nothing here.
4. In `repos.json`, set `"review_backend": "gerrit"` and change a `push` command to push for review, for instance `"push": "git push origin HEAD:refs/for/$MOTHERSHIP_BASE%topic=$MOTHERSHIP_ISSUE"`. The reload checks the origin from step 1 and keeps the previous list if it is not under `GERRIT_URL`.

mothership leaves the worktrees of sessions already running as they are: they share the main clone's config, so their next fetch and push go to Gerrit too.

#### Hearing Gerrit reviews

To hear reviews on your agent's changes, nothing is set up on the Gerrit server: mothership polls with the agent's own account. Give the agent a Gerrit account of its own, create its HTTP password under Settings → HTTP Credentials, and put these in `<home>/.env`:

```sh
GERRIT_URL=https://gerrit.example.com
GERRIT_USERNAME=<the agent's username>
GERRIT_HTTP_PASSWORD=<its HTTP password>
GERRIT_TRUSTED_EMAILS=<your email>,<teammates' emails>
# Optional: what reviewers write after @ (default GERRIT_USERNAME) and how often to poll.
GERRIT_MENTION=<the agent's username>
GERRIT_POLL_SECONDS=60
```

The agent's account must be able to see reviewers' emails, which `GERRIT_TRUSTED_EMAILS` is checked against. Startup logs `gerrit: polling reviews every 60s`. A review is heard when a trusted reviewer mentions `@<GERRIT_MENTION>` on a change the agent pushed with its issue key as topic.

### mise tools

A host command such as `mise exec -- cargo lambda build` installs a tool the repository's mise config added or bumped before it runs, and fails: neither the agent's sandbox nor a host run may write mise's install directory (`~/.local/share/mise/installs`), and opening it to them would let an agent plant a binary that people and later runs execute unconfined. With `"mise_install": true`, mothership installs those tools itself whenever it fetches the repository's default branch: when it cuts a worktree, and at each `git` request.

- **Config:** `mise.toml`, `.mise.toml`, `.tool-versions` and `mise.lock` at the top of the default branch, read at the commit `origin` serves now, through mothership's own copy of `origin` (the one `git` requests use). Never the clone's refs or working tree or a worktree, which the agent writes: a config there could point mise's `github:` backend at any binary. Nested configs (`.config/mise.toml`, `mise/config.toml`, a subdirectory's own) and links are not covered.
- **Run:** those files are written to `<home>/mise/<repo name>` (mode 700), and `mise install` runs there unconfined with mothership's own environment (not `AGENT_ENV`), `MISE_TRUSTED_CONFIG_PATHS` naming that directory and `MISE_CACHE_DIR` at `<home>/mise-cache` rather than `~/.cache/mise`, which sessions may write. It installs what the reviewed default branch pins, as the operator would by hand, so `mise exec` finds it and runs it in place. One install runs at a time per repository, killed after 15 minutes, in the background: the worktree and the turn do not wait for it.
- **Skipped:** when the config's hash is the one last installed, kept per repository in `state.json` (`mise_installed`). A failure is logged as a warning with the end of mise's output and tried again at the next fetch.

### Modes

A mode changes how a Linear session works: `<home>/modes/<name>.md` holds instructions for the system prompt, with optional YAML frontmatter. `contrib/modes/` has examples (`implement`, `research`, `debug`); copy or symlink the ones you want into `<home>/modes/`.

```markdown
---
labels: [Research]
runner: claude
model: opus
fallback_model: sonnet
effort: medium
permission_mode: dontAsk
deny:
  - Edit
  - Bash(git push:*)
---
Answer the question in the issue; do not change anything.
```

| Field | Default | |
| --- | --- | --- |
| `labels` | | Linear label names that turn the mode on, case-insensitive |
| `runner`, `model`, `fallback_model`, `effort` | the repository's, then `AGENT_RUNNER`, `CLAUDE_MODEL`, `CLAUDE_FALLBACK_MODEL`, `CLAUDE_EFFORT` | For the session's turns; see [Model and effort](#model-and-effort). A `runner` other than `claude` or `codex`, or an `effort` that is not one of the [effort levels](#model-and-effort), fails the mode file |
| `permission_mode` | `bypassPermissions` | Claude Code `--permission-mode` |
| `deny` | | Claude Code permission deny rules, added to the home directory ones |

Deny rules are a safety net, not a guarantee: a Bash command such as `sed -i` or `git -c user.name=x commit` gets past `Edit` and `Bash(git commit:*)`. For a read-only mode, use `permission_mode: dontAsk`. It refuses every tool call that Claude Code does not judge read-only, including Linear MCP tools and reads outside the worktree; the final reply still reaches the Linear session. `plan` is not enough: in `-p` sessions it refuses MCP writes but lets Bash change files (Claude Code 2.1.293).

A session picks its mode when it starts, from the labels of the same GraphQL lookup repository routing uses, and keeps it for every later turn; the first thought names the mode and the label. An issue with no mode label works as without modes. When labels pick two modes, or a mode file does not parse, the session says so and waits; a reply after fixing the labels or the file starts it. Every mode file is read to pick one, so a single file that does not parse stops every new Linear session, labelled or not, until it is fixed. Mode files are read again every turn, so edits apply without a restart, and a file that no longer parses fails the turn rather than running it without the mode.

The repository's instructions (the review backend's, `prompt_file`, or a `"git": false` repository's no-commit rule) come after the mode's and still decide how work is delivered, so a mode cannot bring commits or pull requests back into a non-git repository. Mode files say how to work, not how to deliver.

### Reloading settings

Before each Linear, Zulip or GitHub event is routed, mothership compares the modification times of `<home>/repos.json` and `<home>/.env` with the last ones it saw. When either changed, it reads the repository list again (`repos.json`, or `REPO_PATH`/`BASE_BRANCH` without it), so the next session can be routed to a repository added in the meantime, and with GitHub feedback on it resolves the repositories' origins again. A list that no longer loads is logged as a warning (`keeping the current repositories`) and the one in effect stays; the warning repeats only after the file changes again. Turns already running keep the list they started with. Every other `.env` key is read once at startup: when one changes in `.env`, the log names it (not its value) with `restart mothership to apply it`, and the old value stays in effect. A key the process environment or a credential sets is not reported, since both win over `.env`. Credentials change only when the unit restarts, so nothing watches them.

### Model and effort

The runner and each of `--model`, `--fallback-model` and `--effort` are decided on their own by the narrowest scope that sets them, so `[model=sonnet]` keeps the effort as it was:

| | runner | `--model` | `--fallback-model` | `--effort` |
| --- | --- | --- | --- | --- |
| 1. the session's messages | `[runner=…]` | `[model=…]` | | `[effort=…]` |
| 2. the issue's labels | `runner:<name>` | `model:<name>` | | `effort:<level>` |
| 3. its mode | `runner` | `model` | `fallback_model` | `effort` |
| 4. its repository | `runner` | `model` | `fallback_model` | `effort` |
| 5. the instance | `AGENT_RUNNER` | `CLAUDE_MODEL` | `CLAUDE_FALLBACK_MODEL` | `CLAUDE_EFFORT` |

With no scope setting the effort, no `--effort` is passed and Claude Code picks. A scope may set any level some runner takes: Claude Code takes `low`, `medium`, `high`, `xhigh` and `max`, and Codex those and `ultra`. When the turn's runner does not take the chosen level (`ultra` on Claude Code), the turn runs with the instance's `CLAUDE_EFFORT` if the runner takes that, or with none, and its first thought says so: `` `ultra` (from your message) is not an effort level for claude; use one of low, medium, high, xhigh, max. ``. The level is checked before a usage limit moves the turn to Codex, so such a turn runs on Codex without it too. `--fallback-model` is passed as written, so a mode's or a repository's `fallback_model` may list several models separated by commas, which Claude Code 2.1.331 tries in order. A Zulip session has neither labels, a mode nor a repository, so its messages and the instance decide.

A `runner:<name>`, `model:<name>` or `effort:<level>` label is read once, when the session starts, from the same lookup the mode and the repository come from, and the prefix is matched case-insensitively (`Model:sonnet` works) while the value is passed as written, so a `runner:` label needs `claude` or `codex` and an `effort:` label one of the lowercase levels (`effort: HIGH` is ignored). Because nothing looks an issue's labels up on an instance with no mode files, model labels are only read where `<home>/modes` has at least one file. Unlike a mode label, a mistake here never stops the session: a label with no value, a `runner:` that is not `claude` or `codex`, an `effort:` that is not one of the levels, and a prefix two labels carry are each logged as ignored, and that field falls through to the mode, the repository and the instance. Mode labels and these prefixed labels are separate, so `model:sonnet` or `runner:codex` does not make a `research` mode ambiguous.

Write `[runner=codex]`, `[model=sonnet]`, `[effort=high]`, or any of them together, anywhere in the @mention that starts a Linear session, in a reply to it, or in a Zulip message; `[runner=default]`, `[model=default]` and `[effort=default]` drop the session's choice again. One in the starting mention applies to the first turn; one in a reply that joins a running turn applies from the next turn, which still resumes the same conversation. A runner other than `claude` or `codex`, or an effort that is not one of the levels, is answered with an error and runs no turn; a reply refused this way is dropped rather than kept for a session that waits for its repository or mode, so send it again corrected. A model name is passed to Claude Code as written: if the turn on it fails, the error shows in the session and the session goes back to the model it had.

`CLAUDE_MODEL`, `CLAUDE_FALLBACK_MODEL` and `CLAUDE_EFFORT` are read from `.env` again before every turn, so a change applies to the next turn without a restart; a mode's and a repository's values are read again every turn too. `GET /status` shows the instance defaults in effect as `runner`, `model`, `fallback_model` and `effort`, and the commit the binary was built from as `commit` (set by `contrib/deploy.sh`, `null` otherwise).

When a turn's runner or models differ from the session's previous turn, or anything but the instance defaults decided them on its first turn, the turn's first thought says each value and where it came from: `Model: sonnet, effort: high (from your message)`, `Model: haiku (repo \`notes\`), effort: medium (mode \`research\`)`, or `Runner: codex (label \`runner:codex\`), model: opus, effort: default (instance default)`. The runner is named only when something other than the instance chose it or it changed since the previous turn, and the fallback model only when a mode or a repository set it. A first turn on the instance defaults alone says nothing.

### Codex

With `AGENT_RUNNER=codex`, or a session whose [runner scope](#model-and-effort) chose Codex (`[runner=codex]`, a `runner:codex` label, a mode's or a repository's `runner: codex`), each turn runs `codex exec --json --skip-git-repo-check --sandbox danger-full-access --cd <workspace> -` under `HOST_SANDBOX` (checked against Codex 0.160, 0.162 and 0.172) with the prompt on stdin, and its JSONL becomes the same thoughts, actions and response as Claude Code's: `reasoning` and `agent_message` items are thoughts, `command_execution` is a `Bash` action, `file_change` an `Edit` action per file, `mcp_tool_call` an `mcp__<server>__<tool>` action, and the last agent message before `turn.completed` is the response. `turn.failed`, or the output ending after an `error` event without a result, fails the turn; `turn.completed`'s token usage is logged. The `thread.started` id is kept where a Claude session id would be, and the next turn runs `codex exec … resume <thread_id> -`.

- **System prompt:** what Claude Code gets through `--append-system-prompt` (the session's instructions, its mode's prompt, the repository's delivery rules) goes in as `-c developer_instructions=…`.
- **Model and effort:** the turn's model is passed as `-m` unless it names a Claude model (`fable`, `opus`, `sonnet`, `haiku`, `claude-…`, so also the `CLAUDE_MODEL` default); then Codex runs the model its own config picks. Set a Codex model with `[model=…]`, a `model:` label, a mode's `model` or the repository's `model`. The effort is passed as `-c model_reasoning_effort=…`. There is no fallback model.
- **Prompts during a turn:** `codex exec` reads its prompt to the end of stdin and takes nothing more, so a prompt that arrives while it works waits for the turn to end and starts the next one, which resumes the thread.
- **Switching runners:** each session keeps one conversation per runner. A turn on a runner the session has not used yet starts a new conversation there; one on a runner it used before resumes that runner's conversation.

- **Sandbox:** Codex runs under the same rules as a [host run](#host-runs)'s Codex, made from the turn's settings with Codex's home and binary readable: it reads only what the session's Claude Code may read (no notes, `~/.ssh`, `~/.config/gh` or `<home>/.env`), and writes only the workspace, the clone's `.git`, `SANDBOX_WRITE`, the session's directory and Codex's state. Its own sandbox cannot start inside that one, so it is off. Nothing outside the sandbox can be asked to act for it either, as for a host run: no Unix socket (bubblewrap's seccomp filter), and on macOS no `launchctl`, `open` or `osascript`. Without the `HOST_SANDBOX` file, a Codex turn fails instead of running unconfined, and a turn that hits Claude Code's usage limit does not move to Codex. Its environment is a host run's: `AGENT_ENV` and the `MOTHERSHIP_*` values without `CLAUDE_CODE_OAUTH_TOKEN`, `DBUS_SESSION_BUS_ADDRESS` and `SSH_AUTH_SOCK`, over `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LC_ALL` and `PATH`, and nothing else of mothership's. `TMPDIR` is the session's own directory (see [Temporary files](#how-it-works)), since `/tmp` is not writable.
- **Network:** like Claude Code's Bash, a Codex turn is held to `<home>/allowed-domains` when the file exists, as a host run is (see [Host runs](#host-runs)). Codex itself goes out through the same proxy, so the list must hold its API's hosts (`api.openai.com`, `chatgpt.com`, `auth.openai.com`; [`contrib/allowed-domains`](contrib/allowed-domains) has them).
- **Codex's state:** on Linux, each session has its own `sessions`, logs, caches and other directories Codex writes, in `<home>/codex/<session>/`, mounted in Codex's home, so one session cannot read or change another's threads; Codex finds a thread to resume from its file there. A thread a session started before this kept its file in Codex's own `sessions`, so resuming it fails with `no rollout found`. On macOS, Seatbelt cannot move paths, so every session's Codex shares Codex's `sessions` and logs. Either way, Codex and its commands can read Codex's login.

Limits of this first version:

- `codex exec` never asks for approval (it has no `-a`).
- `CHAT_PERMISSION_MODE` and a mode's `permission_mode` do not apply; of a mode's `deny`, only rules naming absolute paths (`Read(//…)`, `Edit(//…)`) do, through the sandbox.
- No Linear MCP, `MCP_CONFIGS`, repository `mcp_configs` or `<home>/plugins`; configure MCP servers and skills in Codex's own config (`~/.codex`).
- `CLAUDE_FALLBACK_MODEL` does not apply, and `CLAUDE_CODE_OAUTH_TOKEN` is irrelevant; Codex uses its own login.

#### When Codex reports unfinished work

A [non-interactive Codex turn](https://developers.openai.com/codex/noninteractive/) can complete with an answer like “rebuild incomplete”. Mothership waits for `turn.completed` even if Codex sends several `agent_message` items. It returns the last message and does not check the work or automatically ask Codex to continue.

Look for `[<session>] codex usage:` followed by `turn answered after` in the service log. That pair shows Codex reported completion. For `turn failed` or `turn stopped`, check the reason on that line. The start watchdog ends at `thread.started`. Mothership sets no time, tool call count or total output size limit on the running Codex turn. The one-hour timeout for separate [host runs](#host-runs) does not apply.

After a switch from Claude, include the current branch, remaining steps and a way to verify each one. Codex gets the current turn's prompts and the worktree, but has its own conversation history. For a stack rewrite, ask it to rebuild and test one layer at a time, reporting each new commit and the next layer as it goes. If it stops early, reply in the same session with the next layer and its checks. Use `[runner=codex]` to stay on that thread even after Claude's limit resets.

For complex work, try `[effort=high]` if the model supports it. This changes reasoning effort without guaranteeing completion. In [Codex configuration](https://developers.openai.com/codex/config-reference/), `model_auto_compact_token_limit` determines when to compact history and `tool_output_token_limit` controls how much of each tool result goes into history. Neither sets a turn deadline.

#### Host runs

A Claude Code session cannot start Codex from Bash: its sandbox keeps Codex's binary and login (`~/.codex`) out of reach, and Codex's own sandbox cannot start inside another Seatbelt sandbox. Some setup fails there too: Claude Code's sandbox refuses writes to any `.idea` directory, so `pnpm install` fails on a dependency that ships one. So mothership runs these for the session. The agent writes a request into `$MOTHERSHIP_RUNS`, its session's directory `<home>/progress/<session>/`, as a file renamed into place once whole:

```json
{"kind": "codex", "prompt": "…", "schema": {"type": "object"}, "effort": "high", "model": "gpt-5.5"}
{"kind": "command", "name": "pnpm-install"}
{"kind": "sandbox", "command": "cargo test --offline", "limits": {"memory_mb": 2048, "timeout_secs": 600}, "artifacts": ["report.json"]}
{"kind": "git", "op": "rebase"}
{"kind": "git", "op": "rebase", "base": "lower", "update_refs": true}
{"kind": "git", "op": "switch", "branch": "lower"}
{"kind": "git", "op": "reset"}
```

- **Codex:** `codex exec --sandbox danger-full-access -C <workspace>` with the prompt on stdin. `schema` is passed as `--output-schema`, `effort` (`low`, `medium`, `high`, `xhigh`, `max` or `ultra`) as `model_reasoning_effort`, `model` as `--model`. The result is the final message, parsed as JSON when a `schema` shaped it.
- **Command:** one of the repository's `commands` in `repos.json`, a map of names to shell commands (`{"pnpm-install": "cd client && pnpm install --frozen-lockfile"}`), run with `/bin/sh -c` in the workspace and the run's environment, which names the Linear issue in `MOTHERSHIP_ISSUE` and the repository's `base_branch` in `MOTHERSHIP_BASE` and carries the turn's [Gerrit grant](#how-it-works) but never the Gerrit password, whose `PATH` is the one `AGENT_ENV` forwards or else mothership's own (under launchd, only the system directories), so a command names tools such as mise by their path (`cd client && /opt/homebrew/bin/mise exec -- pnpm install --frozen-lockfile`). The result is the last 20 lines of its output, stderr interleaved, and the path of `<id>.log` next to the request, which holds the output up to its last mebibyte. The session's system prompt lists the repository's commands. A value may instead be an object, `{"command": "scripts/push.sh", "when": "Instead of git push in Bash: its pre-push hook needs the network"}`, whose `when` the prompt shows as given next to the name, so the agent knows when to run it; a blank `when`, or a field other than these two, stops startup, and a reload keeps the previous list.
- **Sandbox:** the repository's code in a disposable container rather than under `HOST_SANDBOX`; see [Sandbox runs](#sandbox-runs).
- **Git** requests let a session change branches in its worktree when the two sides differ under `.claude/`. Bash cannot write the settings, hooks, skills, commands or agents there (see [the sandbox](#how-it-works)), and every other host run may not write any of it. Run an ordinary `git commit --amend` in Bash. If a previous checkout reported write errors, check `git status` before staging anything. Git can move HEAD even when it fails to update protected files.
  - `switch` takes a pushed `branch`. It creates a missing local branch at the fetched commit. An existing local branch keeps its commits, including unpushed amendments, and its `.claude/` must match the pushed copy. Use plain `git switch` between local layers with identical settings and hooks.
  - `rebase` replays the current branch onto `origin/<base_branch>`. An optional `base` names another pushed branch, for example `lower` for `origin/lower`. Supply plain branch names without the remote prefix for both operations.
  - To restack a linear stack, start on its top branch and request `rebase` with `"update_refs": true` before switching layers. Git's `--update-refs` moves **all local branches pointing at replayed commits**, including unrelated ones, except branches checked out in other worktrees. Check the affected branches first. Push the updated layers separately.
  - `reset` runs `git reset --hard` to the fetched `origin/<current branch>`.

  No other git arguments are taken. What lands in `.claude/` runs unconfined in the next turn (settings, hooks, skills), so it may come only from the default branch as `origin` serves it now, never from anything the session can write, the clone's refs and objects included:
  - mothership keeps a repository of its own per `origin` under `<home>/host-runs/upstream`, which no session or run can write, made with commits and trees only and fetched into by one request at a time; the commits and `.claude` trees it compares come only from there;
  - every operation requires the target's `.claude` to match the default branch tip or the current worktree, so it can neither bring a change in nor roll a newer deny rule or hook back; `rebase` is refused when any commit it replays touches `.claude` in any letter case; a branch with a `.claude` in other letter case, a link or a submodule in `.claude`, or a tracked file Claude Code keeps there (`settings.local.json`, `.cc-writes`, `worktrees`) is refused too; a person must restack those;
  - a first run under the session's own rules fetches the branch into the clone and checks; its refusal is only advisory, since it runs on objects the session can write, and the check after the second run is what holds `.claude`; a second, purely local run then switches, rebases or resets with only the workspace's top `.claude` writable besides, but not what Claude Code keeps there. It gets git's own binary (from `git --exec-path`, not the macOS shim) through `env -i` with `PATH=/usr/bin:/bin`, no system or global git config (`GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_GLOBAL=/dev/null`; the committer is passed as it would be outside), `GIT_COMMON_DIR` set to the main clone's `.git`, replace refs off, and hooks, fsmonitor, auto maintenance, submodules, LFS filters and every transport off; a clone with `extensions.worktreeConfig` is refused. On macOS that run may not start a process at all (`deny process-fork`); on Linux whatever it starts dies with it. It still reads the clone's own config, so a filter or merge driver the clone's config defines (other than LFS) for a path the branch's attributes mark still runs, on Linux only;
  - afterwards, whatever git's exit status, `.claude/` must be as it was before, or exactly the target's `.claude` (the same paths, digests and executable bits, no links) beside what Claude Code keeps there, each the same file or directory as before. Otherwise mothership rebuilds it in place from the tree it read: it removes everything but Claude Code's own entries and writes the tree's files, every call relative to a directory handle opened without following a link and every link removed as itself, so nothing the session swaps in meanwhile leads it outside `.claude`. It answers with an error naming each difference. The same check runs again before the next `git` run (a newer run's tree then replaces the older one, which is never settled again) and when the turn stops the run or ends, taking Claude Code's own files as they are by then. When `.claude` cannot be rebuilt, the turn stops and the workspace is marked broken in `<home>/broken/<hash of the workspace path>`: every later turn there is refused with the reason, which reaches the surface, until a person checks `.claude/` and removes that file. Past 64 MiB or 10,000 entries `.claude` counts as different, and one that large before the run is refused.

  A rebase that stops on a conflict answers with its output as an error; the session resolves it and runs `git rebase --continue` itself, which no longer touches `.claude/`. The result shows the last 20 lines of both runs' output and the path of `<id>.log`. When Git reports branches moved by `--update-refs`, the result puts that report first and applies the line limit to the remaining output. The session's system prompt says when to ask for these. Only the top `.claude/` opens: one deeper in the tree stays protected. Other untracked files in `.claude/` are removed when it is rebuilt.

While the turn lasts, mothership takes one request at a time and writes `<id>.out.json` next to it, either `{"result": …}` or `{"error": "…"}`. Each run's start and end show up as thoughts. A run runs in a process group of its own; the group is killed when the run exits, and the whole tree too when the turn ends or is stopped (before the workspace is released) or after an hour.

Every run happens under `HOST_SANDBOX` with rules made from the turn's own settings: on macOS as `sandbox-exec -p <profile>` with a Seatbelt profile, on Linux as `bwrap <mounts> -- <program>` (see [On Linux](#on-linux) for where the two differ):

- the `Read` deny rules deny reading, matched as written and as resolved, globs included;
- writing is allowed only in the workspace and the clone's `.git` (neither under a mode's bare `Edit` rule), `SANDBOX_WRITE`, the session's directory, `/dev` and the run's own directory under `<home>/host-runs`, which is also its `TMPDIR`; not the rest of `/private/tmp` or `/private/var/folders`, where runs could reach each other's files;
- a Codex run may also write Codex's state in `CODEX_HOME`: sessions, logs, caches, state databases and a refreshed login, but not its config, hooks, rules, skills, memories or plugins;
- the `Edit` deny rules deny writing again inside those (the clone's `config` and `hooks`, other worktrees), and so do the names Claude Code's sandbox never lets Bash write (shell rc files, `.gitconfig`, `.envrc`, `.npmrc`, `.mcp.json`, `.git/hooks`, `.claude/`, `.vscode/` and the rest), but for `.idea`;
- signals reach only processes in the same sandbox;
- nothing outside the sandbox can be asked to run something for it: no Unix socket can be connected to (the user's service manager, D-Bus, Docker, ssh-agent, tmux), but mDNSResponder on macOS, and on macOS neither launchd (`launchctl`), LaunchServices (`open`) nor Apple Events (`osascript`, `osacompile`, `automator`) can be used; `DBUS_SESSION_BUS_ADDRESS` and `SSH_AUTH_SOCK` are left out of a run's environment;
- the network stays open, as through Claude Code's proxy under `bypassPermissions`, unless `<home>/allowed-domains` exists. Then a run reaches no host directly, only mothership's egress proxy, which `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` (each in lower case too) and `NODE_USE_ENV_PROXY=1` point it at, with `NO_PROXY` for localhost. The proxy reads the file again for each connection, takes `CONNECT` and plain `http://` requests, and lets through only hosts on the list, matched as Bash's are (`*.example.com` for the hosts under `example.com`, not `example.com` itself). Any other host is answered `403 Host Not On The Allow List`, with a body that names it (curl and git show only the `403`); a tool that ignores the proxy variables fails to resolve or connect at once. A host on the list is reached only at a public address: one that resolves to a loopback, unspecified, link-local (cloud metadata's `169.254.169.254` among them), private, carrier-grade NAT or multicast address is answered `403 Internal Address`, unless the list names that very host by its address or as `localhost`, so a name cannot lead a run to mothership's own `BIND` port or the local network. A plain `http://` request goes out with the `Host` its URL names, whatever `Host` the client sent, so a CDN on the list cannot carry it to another site behind it. The proxy holds at most 256 connections at once for all runs together, closing new ones until one ends, and closes a connection on which neither side sends anything for 5 minutes. On macOS the profile lets a run connect only to localhost, where the proxy listens, so a test suite reaches the server or database it starts itself. Every other service listening on the Mac's localhost is reachable too: a database, a SOCKS proxy or a browser's remote debugging port, and one that forwards connections carries a run past `allowed-domains`. So is mothership's own `BIND` port, since Seatbelt cannot express "every localhost port but one" beside a deny of every other address: tried on macOS 27.2, a `deny` of `localhost:<port>` or `*:<port>` after the `allow` of `localhost:*` denies every localhost port, the `deny` before it, `require-not` and `remote tcp` deny either all of them or not that one, and a port range is a profile error. Every route on `BIND` checks its caller instead: the webhooks their signature or token, the Linear MCP proxy its secret, the Linear install `state` and an empty token store, and `/status`, which answers only callers on this machine, a run among them, gives read-only state (the running turns' issues and workspaces, the model defaults, missing CLIs), no secret. DNS still resolves through mDNSResponder, so a run can still send data out in the names it looks up. On Linux, see below;
- a run cannot reach an SSH remote: it has no `SSH_AUTH_SOCK` and can connect to no Unix socket, so ssh-agent's keys are out of reach, and SSH ignores the proxy variables, so with `<home>/allowed-domains` it cannot connect at all. A `git` run therefore fetches only from an HTTPS `origin`.

Only a Codex run can read Codex's home and binary; a command runs under the session's own read rules. A run's environment is the agent's (`AGENT_ENV` and the `MOTHERSHIP_*` values) without what the settings hide from Bash (`CLAUDE_CODE_OAUTH_TOKEN`) and without `DBUS_SESSION_BUS_ADDRESS` and `SSH_AUTH_SOCK`, over `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LC_ALL` and `PATH`; nothing else of mothership's.

A session can only ask in its own directory. Neither the session nor a run can remove, rename or swap for a link a directory they write in (the session's directory, the workspace, a run's own directory), nor move a `.git` aside, since a sandbox may not touch the directory it writes in and the profile pins these. A `SANDBOX_WRITE` path itself can be made, removed and renamed, as Bash can under Claude Code's sandbox, so a tool may use one as its lock directory (Playwright's `~/Library/Caches/ms-playwright/__dirlock`); on Linux it cannot (see below). mothership reads a request or a final message only as a plain file with no other link, of at most a mebibyte, opened without following a link or waiting on a FIFO, and writes its answer fresh under a name nobody can guess before renaming it into place, so nothing a session or a run plants leads mothership elsewhere.

What stays exposed: a Codex run and every command it runs can read Codex's login, since the sandbox cannot tell Codex from its commands; on macOS, Codex runs of all sessions share Codex's session history; on macOS, a process that leaves both the run's tree and its group (`setsid`) outlives it; and a global `AGENTS.md` in Codex's home that links outside what the session may read is not read. Services listening on loopback TCP stay reachable while the network is open: Docker's TCP socket where it is enabled, a browser's remote debugging port, and mothership's own HTTP server on `BIND`; on macOS, with `<home>/allowed-domains` too. On macOS, launchd and Apple Events are kept out of reach only by refusing to run `launchctl`, `open`, `osascript`, `osacompile` and `automator` from their paths: a copy of one, or Apple Events sent from Python (ctypes) or Swift, still reach launchd's loaded jobs and other applications, since Apple Events get through even with every `mach-lookup` denied. Without the `HOST_SANDBOX` file, host runs and [Codex](#codex) turns are off: sessions get no `MOTHERSHIP_RUNS`, so workflows that would ask for a Codex run do that step another way, and a request written anyway is answered with an error.

##### On Linux

bubblewrap confines with mounts: `/` read-only, the directories a run may write bound writable over it, what the `Edit` rules and protected names cover bound read-only again inside those, and what the `Read` rules deny behind an empty read-only directory (or `/dev/null` for a file). It needs unprivileged user namespaces, which Arch and most distributions allow. Where it differs from Seatbelt:

- Mounts follow links, so a rule counts for the path it resolves to, and a rule naming nothing that exists confines nothing. Rules with globs (`Read(//**/.env)`) have nothing to mount and are skipped.
- Each `SANDBOX_WRITE` path is a mount point of its own, so a run cannot remove or rename it, and one that does not exist when the run starts has nothing to mount, so a run cannot create it either: a tool that makes and removes its lock directory (Playwright's `__dirlock`) fails with `EPERM`. Add the directory above it to `SANDBOX_WRITE` instead.
- Protected names and `.git`s are looked for three levels deep under each directory a run may write, and only among what exists when the run starts: a run can create a missing `.envrc` or `.vscode/`, but not change one that is there. The workspace's own `.claude` is the exception: when it is missing, an empty read-only one stands in for the run, and bubblewrap leaves that empty directory behind. Each one found is a mount point, so a `.git` cannot be moved aside either.
- The run has a PID namespace of its own: signals reach only its processes, and nothing it started, `setsid` or not, outlives it.
- A seccomp filter, passed to `bwrap --seccomp` through `/bin/sh`, makes `socket(AF_UNIX, …)` fail with `EPERM`, which covers abstract sockets that no mount can hide, and so does every `io_uring` call, whose socket operation seccomp never sees, and every call from a 32-bit or x32 process. It exists for x86_64 and aarch64; elsewhere a run or a Codex turn is refused. mothership writes it at startup into `<home>/host-runs`, where no session or run may write. `/run/user` and Docker's socket are hidden as well. What needs a Unix socket fails in a run or a Codex turn: Python's `multiprocessing` with the `forkserver` start method, `logger` and anything else writing to syslog's `/dev/log`, and signing through gpg-agent or ssh-agent (`git commit -S`).
- With `<home>/allowed-domains` there, the run starts inside a second, outer `bwrap --unshare-net`, so its network is a namespace of its own with nothing but a loopback. Between the two, outside the inner sandbox's seccomp filter and PID namespace, mothership's own binary (`mothership egress-bridge`) listens on that loopback's port 3128 and hands each connection on to the proxy's Unix socket `<home>/host-runs/egress.sock`; the run cannot signal or trace it. Unlike on macOS, no port on the machine's own localhost is reachable, `BIND` or another service's, while one the run opens itself is. The run has no resolver of its own either, so DNS too goes only through the proxy. For a turn with Gerrit access the bridge also relays the local Gerrit port to `<home>/host-runs/gerrit.sock`. Each listener relays at most 256 connections at once. The outer `bwrap` makes the inner one a nested user namespace, which unprivileged user namespaces allow.
- For a Codex run, Codex's home is an empty directory that goes with the run, with the home's entries mounted back in: `installation_id` and `auth.json` (a refreshed login must reach the home) writable, links as links, the rest read-only. `sessions`, logs, caches and Codex's other working directories are the session's own, from `<home>/codex/<session>/`, shared with its [Codex](#codex) turns and no other session. The state databases, `history.jsonl`, the models cache and the global state are left out, so each run starts its own; a database shared with Codex outside the run would be corrupted by a journal kept inside it. Whatever else a run writes there is gone after it, so it cannot leave config, rules or skills for later runs.

##### Sandbox runs

A security audit has to run the code it audits, which the Bash sandbox cannot do safely, and Bash cannot start a sandbox of its own inside Claude Code's (`sandbox_apply: Operation not permitted`), nor limit memory or processes. For a repository with a `sandbox_image` in `repos.json`, a `sandbox` request runs its `command` with `/bin/sh -c` in a fresh container started through `CONTAINER_RUNTIME`; for any other repository it is refused. The container:

- has no network but its own loopback (`--network none`), so a database it starts listens there and nothing else is reached;
- has a read-only root, the workspace mounted read-only at `/work` (its working directory), and a fresh tmpfs at `/scratch`, the only place it can write: `/dev/shm` and `/dev/mqueue` are empty read-only mounts in its private IPC namespace (POSIX shared memory and message queues fail; System V shared memory works, and Postgres's `initdb` picks it), `/dev` belongs to root, and it runs as `nobody` (`65534:65534`) with every capability dropped and `no-new-privileges`;
- gets the request's `limits`, each at most the repository's ceiling and the ceiling when left out: `memory_mb` (4096, with no swap), `cpus` (2), `pids` (512), `file_size_mb` (1024, the largest file a process may write), `disk_mb` (2048, the size of `/scratch`) and `timeout_secs` (1800); a value over the ceiling refuses the request;
- sees its image's environment and `HOME=/scratch/home`, `TMPDIR=/scratch/tmp`, `XDG_CACHE_HOME=/scratch/cache` and `CARGO_TARGET_DIR=/scratch/target`, nothing of mothership's, the session's or the agent's;
- gets nothing else of the host: no home directory, credentials, the session's directory, `.git`, or sockets, containerd's included; the image is never pulled (`--pull never`).

The answer is `{"result": {"exit": <code, or null when it timed out>, "timed_out": …, "output": <last 20 lines>, "log": <path of id.log>, "artifacts": {<name>: <path>}, "skipped": {<name>: <why>}}}`, a non-zero exit included. `artifacts` names plain files at the top of `/scratch` (at most 32); each one that is a regular file of at most 16 MiB, within 64 MiB for all of them, is copied to `<id>.artifact.<name>` next to the request, and the rest are listed in `skipped` with why. Nothing else leaves `/scratch`: the container is removed after the run, after a timeout, and when the turn ends or is stopped. A process left in the background that still holds the command's output keeps the run open until its timeout, so a database is started with its output sent to a file (`pg_ctl start -l /scratch/pg.log`). `{"error": …}` means it could not run: no `sandbox_image`, no runtime, no image, or a container that did not start; the agent should treat that as having no sandbox.

The values above are the instance's ceiling. A repository whose builds need more raises its own with `sandbox_limits` in `repos.json`; the keys are the request's, and each one left out keeps the instance's value:

```json
{"name": "alese", "path": "~/src/alese", "sandbox_image": "mothership-sandbox/alese:1",
 "sandbox_limits": {"memory_mb": 8192, "disk_mb": 12288, "timeout_secs": 3600}}
```

`/scratch` is a tmpfs, so what is written there counts against memory too: a build whose `target` takes most of `disk_mb` needs `memory_mb` to match, or the kernel kills it. A value that is not a number above 0 is logged as an error at startup and whenever `repos.json` is read again, and that repository's sandbox requests are refused until it is fixed; the system prompt no longer offers its sandbox.

The image is the operator's: it holds what the code needs offline, built beforehand by someone trusted, since nothing is downloaded during a run (a Rust toolchain and a crate cache for the repository's `Cargo.lock`, a pnpm store, Postgres for tests that need a database). It needs `/bin/sh`, `mkdir`, `head` and `sleep`, and everything a run uses must be readable by `nobody`.

Every instance runs containers through nerdctl on a containerd that runs as mothership's own user, never through a daemon whose socket is root's: a user in the `docker` group, or with any root-owned socket's group, is as good as root.

- **Linux:** install nerdctl's full bundle (nerdctl, containerd, rootlesskit, BuildKit, CNI plugins) and set up rootless containerd as mothership's user with `containerd-rootless-setuptool.sh install`, and BuildKit with `containerd-rootless-setuptool.sh install-buildkit` to build the image (`nerdctl build -t <sandbox_image> .`). Leave `CONTAINER_RUNTIME` at `nerdctl`. The limits need cgroup v2 with the controllers delegated to the user's systemd instance: memory and pids are by default; for `cpus`, add `Delegate=cpu cpuset io memory pids` in `/etc/systemd/system/user@.service.d/delegate.conf`. Keep the service user lingering (`loginctl enable-linger`) so containerd runs while nobody is logged in.
- **macOS:** start colima with containerd rather than Docker, `colima start --runtime containerd`, and put its `nerdctl` on the `PATH` with `colima nerdctl install`; no Docker CLI is needed. Build the image inside the VM with `colima nerdctl -- build -t <sandbox_image> .`. The workspace must be under a directory colima mounts into the VM (the home directory by default). To keep the VM's memory free between audits, set `CONTAINER_START=colima start` and `CONTAINER_STOP=colima stop` in `.env`: mothership starts colima when a sandbox run finds it down and stops it after `CONTAINER_IDLE` without runs. Without them, a sandbox run while colima is not running answers with an error. The VM's memory (`colima start --memory <GiB>`, 2 GiB by default) must be larger than the largest `memory_mb` of any repository, with room for containerd and anything else running in the VM; otherwise a run is killed by the VM's own out-of-memory killer before it reaches its limit.

#### Claude usage limit

Keep the existing `CLAUDE_CODE_OAUTH_TOKEN` and `AGENT_ENV` settings for one account. For multiple accounts, set `CLAUDE_CODE_OAUTH_TOKENS=primary-token,backup-token` separately for each instance and restart it. The process environment takes precedence over a [systemd credential](#secrets-in-systemd-credentials) named `CLAUDE_CODE_OAUTH_TOKENS`, which takes precedence over the instance's `.env`. The list ignores blanks and repeated tokens. Even if listed in `AGENT_ENV`, the list itself never reaches an agent. Bash, Codex and host runs get neither the list nor the selected token.

Each Claude turn starts with the first account whose limit has expired or has no recorded limit. Claude Code retries and tries `CLAUDE_FALLBACK_MODEL` itself first. Only a failed `result` with `api_error: "usage_limit_reached"` triggers a switch. The preceding `assistant` event supplies the reset time in `api_error_params.rate_limit_info.resetsAt`. The next attempt announces the account number, resumes the same Claude conversation with `--resume` and retries the same prompts, including any added mid-turn. Each token gets at most one attempt per turn. A refusal without a reset time skips that token only for the current turn.

When all accounts are limited, the turn retries on Codex. Later turns use Codex until the earliest reset, then return to the first available Claude account. Each runner keeps its own conversation. A message pinning `[runner=claude]` still allows account changes. If no account succeeds, a pinned turn fails and the next turn tries Claude again. This also applies when `CODEX_BIN` or `HOST_SANDBOX` is unavailable. A session pinned with `[runner=codex]` stays on Codex.

`state.json` stores reset times by token fingerprint so reordering tokens preserves their limits. An existing single-account reset applies to the first account on upgrade. Concurrent reports for one token keep the later reset. `GET /status` lists `claude_accounts` in priority order, each with an `account` number starting at 1 and `limited_until` in Unix seconds or `null` when available. While the instance default moves from Claude to Codex, `runner` is `codex` and `claude_limited_until` is the earliest reset.

## Linear auth

Open `<BASE_URL>/oauth/authorize` to install the app with `actor=app`. It works only while no token is stored, because the endpoint is public. To install again, clear `linear` in `state.json` and restart. Tokens refresh by themselves when Linear rejects them.

One instance serves one Linear workspace, and its repository settings belong to that instance, so run a separate instance per workspace (a company one and a personal one, say). At startup, and whenever a token is stored or refreshed, mothership asks Linear which workspace the token belongs to and pins it. Webhooks whose `organizationId` is not the pinned workspace get `403` and a warning naming the organizations and the event type, never the body. Until a token is stored, every webhook is refused. Set `LINEAR_WORKSPACE` so that a stray install from the wrong workspace cannot become the pinned one; mothership warns at startup when it is unset.

## Who can call the agent

Every agent runs on its instance owner's machine, Claude account and `GH_TOKEN`, so on a Linear workspace or Zulip shared with other people's bots, a personal instance should answer only its owner. By default anyone can call it, which suits an instance a team shares.

- **Linear:** with `LINEAR_TRUSTED_USERS` set, a session created by someone it does not list, by delegation or @mention, starts no agent and gets the response "This agent only works for its owner."; a reply in any session by someone it does not list is ignored, with one response saying so, and a running turn carries on. What counts is who called the agent (the session's `creator`, the reply's `agentActivity.user`), not who created the issue. A session Linear names no creator for, as when automation started it, is refused; sessions mothership opens itself for a pull request are not checked, since GitHub feedback has its own list. A session opened on a pull request in Linear's review is checked like any other.
- **Zulip:** with `ZULIP_TRUSTED_EMAILS` set, a message whose `sender_email` it does not list gets the same short answer, no :eyes: and no agent.
- Entries match in any letter case, the answers never name who is listed, and each refusal is logged with the session key and the person's id (`[<key>] refused a session from Linear user <id>`), never their email. Both lists are read at startup.

To find your own Linear user id, run `{ viewer { id } }` with a personal API key (Settings → Account → Security & Access): `curl -s https://api.linear.app/graphql -H "Authorization: <key>" -H 'Content-Type: application/json' -d '{"query":"{ viewer { id } }"}'`; or list your email instead.

## GitHub auth

A fine-grained PAT can be limited to some repositories but has no Checks permission, so `gh pr checks` and a bare `gh pr view` fail with it. A GitHub App's user access token acts as the user who logged in (pull requests stay theirs, `--author @me` works) and is limited to the repositories the app is installed on and the app's permissions, Checks included.

1. In the instance's GitHub App, turn on **Enable Device Flow**, give it the repository permissions agents need (Contents, Pull requests, Checks, Actions, Issues…), and install it on the repositories they work in only.
2. Set `GITHUB_APP_CLIENT_ID` and `GITHUB_APP_CLIENT_SECRET` (a client secret from the app's page; GitHub asks for it to refresh tokens) in `.env` and restart.
3. With no login stored, startup logs `GitHub App login: open https://github.com/login/device and enter XXXX-XXXX`. Enter the code there, signed in as the account agents should act as, within the 15 minutes the code lasts. An unused code is not renewed: restart to get a new one.

The token and its refresh token are kept in `state.json` (`github_user`). Before each turn, a token with less than four hours left of its eight is refreshed, and the turn's `GH_TOKEN` is the user token, in place of the one `AGENT_ENV` forwards. When there is no login yet or a refresh fails, the turn keeps `AGENT_ENV`'s `GH_TOKEN` (the PAT), so keep it there as the fallback. A refresh token GitHub refuses (expired after six months unused, or revoked) is dropped, and the next start asks for a login again.

## Tunnel

Any tunnel that forwards to `BIND` works. With `CLOUDFLARE_TOKEN` set, mothership runs `cloudflared tunnel run` itself and restarts it 5 seconds after it exits. The tunnel's hostname → `http://localhost:<port>` route is configured in the Cloudflare dashboard.

## Operating on macOS (launchd)

[`contrib/launchd/mothership.plist`](contrib/launchd/mothership.plist) is a user-agent template: it logs to `~/.mothership/logs/`, restarts the binary (`RunAtLoad`, `KeepAlive`, `ThrottleInterval`), runs it at `ProcessType=Standard`, and carries only `PATH` in `EnvironmentVariables`. Secrets stay in `~/.mothership/.env`. Edit every `/Users/YOU` path and the binary path first — launchd does not expand `~`.

launchd runs the job and every process it starts (agents, host runs, the browsers their tests open) at the job's `ProcessType`. `Background` confines them to efficiency cores and coalesces their timers, so a browser test suite that takes 20 seconds by hand takes two minutes and trips its own timeouts. A Mac installed from an older template that still says `Background` needs the key changed to `Standard` in `~/Library/LaunchAgents/com.mothership.agent.plist` and the job reloaded with `launchctl bootout` and `launchctl bootstrap`; `kickstart -k` keeps the loaded plist.

```sh
cp contrib/launchd/mothership.plist ~/Library/LaunchAgents/com.mothership.agent.plist
mkdir -p ~/.mothership/logs

# Install and start (fails if already loaded; to reload after edits, bootout first)
launchctl bootstrap gui/$UID ~/Library/LaunchAgents/com.mothership.agent.plist

# Restart in place
launchctl kickstart -k gui/$UID/com.mothership.agent

# Logs
tail -f ~/.mothership/logs/mothership.out.log ~/.mothership/logs/mothership.err.log

# Remove
launchctl bootout gui/$UID/com.mothership.agent
```

Before a restart, check the server is not mid-turn, or `kickstart -k` will kill a running agent:

```sh
curl -s localhost:3456/status   # restart only when this reports {"status":"idle"}
```

`status` alone says only whether anything runs; `sessions` lists each running turn with its `workspace` (for Linear, the worktree's name, which is the issue identifier; `null` for Zulip, whose workspace is named after a topic or DM), `turn_secs` since it started, `quiet_secs` since its agent last sent an event, and the `background_tasks` it still runs. A turn whose `quiet_secs` keeps growing is the one to look at. `/status` answers only requests from this machine: it returns 404 to a peer that is not loopback and to a request carrying a header a tunnel or proxy adds (`Forwarded`, `X-Forwarded-For`, `X-Forwarded-Host`, `CF-Connecting-IP`, `Tailscale-Funnel-Request`; ngrok, Tailscale serve and Funnel, and Cloudflare all set `X-Forwarded-For`). A tunnel connects from loopback too, so the peer alone would not tell it apart. `missing_bins` names each setting whose CLI the instance needs and cannot find, looked for as [Settings](#settings) describes: `CLAUDE_BIN` always, `CODEX_BIN` while `AGENT_RUNNER` is `codex`, `MISE_BIN` while a repository has `mise_install`. mothership logs an error when one goes missing, at startup or at any later look before an event, and a turn that fails to spawn Claude Code names `CLAUDE_BIN`. It needs no token, since `contrib/deploy*.sh` read it. A proxy that strips all of those headers makes it public again, so session ids and Zulip workspace names are still left out.

### Following a Linear session from the command line

`mothership session status <issue>` lists agent sessions newest first. Each entry shows its Linear status, what mothership is running or holding, where `reply` would go, and the latest `response`, `error` or `elicitation` across all activity pages.

`mothership session reply <issue> < reply.md` sends the text to the newest session this instance knows on the issue. With `--dry-run` it shows the target and sends nothing. An empty reply or an issue with no session of this instance gives a non-zero exit.

When the session has a thread, mothership posts the reply under its root comment. For a session without a thread, such as a delegation, it records the text as a `thought` activity labeled `CLI reply` in that session. Both appear under the agent’s identity in Linear. After Linear accepts the comment or activity, mothership submits the original text to the same session. It never posts a top-level comment or opens a second session.

Both ask the instance running in `MOTHERSHIP_HOME` through its socket `<home>/cli.sock` (mode 0600), never over HTTP, so the tunnel cannot reach them. Arguments are read before anything else, so `mothership --help` and the `session` commands leave a running instance alone, and unknown arguments print the usage and exit 2.

To restart without killing work while sessions overlap, drain first: `launchctl kill SIGUSR1 gui/$UID/com.mothership.agent` (or `kill -USR1`) makes new turns wait for the restart instead of starting, and `/status` reports `"draining":true`. Prompts that arrive meanwhile go on to a turn that is still running as usual; a Linear session with no running turn keeps its prompt in `state.json`, is told "mothership is restarting for an update; this turn starts as soon as it is back.", and runs it when mothership starts again. `SIGUSR2` ends the drain without a restart and runs the held turns at once. Zulip chat turns are short and keep starting while it drains.

On Linux, run it as a systemd user service instead — see [`contrib/systemd/mothership.service`](contrib/systemd/mothership.service), whose header lists the matching `systemctl --user` commands. [`contrib/deploy-linux.sh`](contrib/deploy-linux.sh) pulls, builds, waits for idle the same way and drains with `systemctl --user kill -s USR1 --kill-whom=main` (only the main process, so the agents in the unit's cgroup get no signal), replaces `~/.mothership/bin/mothership`, restarts the unit and checks the commit `/status` reports, rolling back if it does not (see [Deploying without killing turns](#deploying-without-killing-turns)). Linux has no privacy prompts, so nothing is signed. Install the [state.json backup](#backing-up-statejson) and the [health check](#health-check) beside it.

### Secrets in systemd credentials

On Linux, secrets can move out of the plain-text `<home>/.env` into systemd credentials. A unit's `LoadCredentialEncrypted=KEY:<file>` (or `LoadCredential=` for an unencrypted file) puts the value in `$CREDENTIALS_DIRECTORY/KEY` for the service alone, and mothership reads each file there as the setting of its name, its surrounding whitespace dropped. The process environment still wins over a credential and a credential over `.env`, so an instance with `.env` only runs as before, and a key can move one at a time. Agents cannot read the directory (see [Home directory](#how-it-works)); they receive the selected Claude token and the secrets forwarded by `AGENT_ENV`. macOS's launchd has no counterpart, so a Mac keeps its secrets in `.env`.

To move a key, here `CLAUDE_CODE_OAUTH_TOKEN`, from `.env` to a credential encrypted for your user (systemd 256 or later):

```sh
mkdir -p ~/.config/credstore.encrypted
systemd-ask-password "CLAUDE_CODE_OAUTH_TOKEN:" | systemd-creds encrypt --user \
  --name=CLAUDE_CODE_OAUTH_TOKEN - ~/.config/credstore.encrypted/CLAUDE_CODE_OAUTH_TOKEN.cred
systemctl --user edit mothership   # add under [Service]:
#   LoadCredentialEncrypted=CLAUDE_CODE_OAUTH_TOKEN:%h/.config/credstore.encrypted/CLAUDE_CODE_OAUTH_TOKEN.cred
systemctl --user restart mothership
```

`--name` must match the name before the `:` in the unit, which systemd checks when it decrypts. Once the service runs with the credential, delete the key's line from `.env`. A changed credential needs a restart (or a deploy) to apply. The repository list and model defaults that [reload](#reloading-settings) from `.env` can come from a credential too, but then they no longer reload, since the credential wins over every later `.env`.

### Backing up state.json

[`contrib/backup-state.sh`](contrib/backup-state.sh) copies `<home>/state.json` to `<home>/backups/state-<UTC time>.json` (mode 0600), on this machine only. It runs every hour from `mothership-backup.timer` and in `contrib/deploy-linux.sh` just before the new binary starts, so a copy taken before a release that changes the file's layout is always there. A copy identical to the newest one is not kept, and only the 48 newest stay (`KEEP`): 48 changes, at least two days back. A `state.json` that does not parse (cut short, empty, edited by hand) is not copied; the run exits 1 and the copies before it stay. Both scripts need `jq`.

```sh
install -m 755 contrib/backup-state.sh ~/.mothership/bin/
cp contrib/systemd/mothership-backup.{service,timer} ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now mothership-backup.timer
```

To go back to a copy, after mothership refuses to start on a broken `state.json` or after a release changed it wrongly:

```sh
systemctl --user stop mothership
contrib/restore-state.sh            # the newest copy that parses; or name one: contrib/restore-state.sh ~/.mothership/backups/state-….json
systemctl --user start mothership
```

`contrib/restore-state.sh` refuses while `/status` answers (`STATUS_URL`), since the running instance would write the state it holds over the copy. It keeps the file it replaces as `state.json.replaced-<UTC time>`. After a release that changed the file wrongly, put `~/.mothership/bin/mothership.prev` back as the binary before starting, or the same release changes the copy again. Linear and GitHub tokens refreshed since the copy was taken may be refused, since a refresh replaces them; Linear's then needs the app installed again ([Linear auth](#linear-auth)), and GitHub's asks for a login at the next start. `contrib/tests/state-backup.test.sh` checks the rotation, the refusal of a broken file and this restore.

### Health check

`mothership-health.timer` starts `mothership-health.service` every minute, which asks `/status` and, when it does not answer within 10 seconds, logs `mothership does not answer at <url>` at error priority and fails. A deploy's restart takes a few seconds and can fail one check. It only detects; nothing is sent to anyone.

```sh
cp contrib/systemd/mothership-health.{service,timer} ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now mothership-health.timer
journalctl --user -u mothership-health -p err   # the failed checks
```

Set `STATUS_URL` in the unit when `BIND` is not `127.0.0.1:3456`. `contrib/tests/health-check.test.sh` runs its command against a port nothing listens on.

### Deploying without killing turns

`contrib/deploy.sh` and `contrib/deploy-linux.sh` share their wait in [`contrib/wait-idle.sh`](contrib/wait-idle.sh), so both follow one rule: a drain holds new turns only briefly. The script waits undrained, polling `/status`, until it reports idle; only then does it drain and look again, and restarts if still idle. A turn that started just before the drain gets `HOLD_LIMIT` seconds (default 180) to finish; past that the script sends `SIGUSR2`, the held turns start, and it waits for idle again. `IDLE_TIMEOUT` (default 1800) bounds the whole wait: past it the script exits without restarting and without holding anything. A long turn therefore delays the deploy, not other people's prompts; an instance that is never idle is not deployed until it is, or with `FORCE=1`. `contrib/tests/wait-idle.test.sh` checks the rule against a fake `/status`.

Both swap the binary through [`contrib/swap-binary.sh`](contrib/swap-binary.sh), so a new binary that does not start does not leave the instance down. The binary in place is kept as `<bin>.prev` before `cargo build`, so `.prev` is the binary that ran before the deploy even when `MOTHERSHIP_BIN` is the build output (`<src>/target/release/mothership`) itself. If `/status` does not report the new commit within 30 seconds, the script puts `<bin>.prev` back, restarts again and exits 1, saying whether the previous commit answers again or the instance is down. Either way the failure names where the new binary's last log lines are: `tail -n 20` of launchd's `StandardErrorPath` on macOS, `journalctl --user -u <unit> -n 20` on Linux. A new binary that answers but reports `missing_bins` is kept, with a warning naming them: the cause is `.env` or the machine, so the previous binary would fail the same way. `contrib/tests/swap-binary.test.sh` checks both the normal deploy and the rollback against a fake service, also with the binary built in place.

### Agent does not start (macOS privacy prompts)

**Symptom:** every session's agent hangs at start: the process is alive at 0% CPU with no output, no transcript, no sockets and no children, and after `AGENT_START_TIMEOUT` the session fails with `The agent did not start within …`. The same command run over ssh works.

**Cause:** the deny rules name `~/Desktop`, `~/Documents` and `~/Downloads`, and Claude Code touches each rule's path. Those folders are protected by macOS privacy controls (TCC). A background process in the GUI launchd domain gets a permission dialog for them, and the call blocks until someone answers it; over ssh there is no UI, so the access is refused at once and the agent carries on. TCC attributes the access to the launchd job's responsible process, the mothership binary, so the dialog is named `mothership`.

**Fix:** approve it once, before the first session:

1. Sign the binary with a fixed identity (next section), or every rebuild is a new program to TCC and asks again.
2. Start mothership under launchd, send it one session, and answer the dialog on the Mac's screen (Screen Sharing works). Alternatively grant the binary Full Disk Access, or Files and Folders → Desktop, Documents and Downloads, in System Settings → Privacy & Security.

A hung agent continues by itself once the dialog is answered. Where nobody can approve it, list the folders in `SANDBOX_SKIP_DENY`, which leaves them readable to agents.

**Checking:** a one-shot LaunchAgent (no `KeepAlive`) whose program runs `launchctl managername` prints `Aqua` when it is in the GUI domain. Running the agent's `claude` command line from it hangs, and the same command without `--settings` works; adding the deny rules back one at a time shows which folder asks.

### Signing and deploying

TCC remembers an approval by the program's identifier and signing certificate. `cargo build` leaves an ad-hoc linker signature with an identifier like `mothership-<hash>` that changes every build (`codesign -dv` shows it), so sign with a self-signed code-signing certificate instead. Create it once, from a GUI session (a locked keychain cannot be unlocked over ssh):

```sh
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Mothership Dev" \
  -keyout dev.key -out dev.crt -addext basicConstraints=critical,CA:TRUE \
  -addext keyUsage=digitalSignature -addext extendedKeyUsage=codeSigning
# -legacy is for OpenSSL 3, whose default p12 encryption macOS cannot import; drop it with /usr/bin/openssl (LibreSSL)
openssl pkcs12 -export -inkey dev.key -in dev.crt -out dev.p12 -legacy
security create-keychain mothership.keychain-db        # choose a password
security import dev.p12 -k mothership.keychain-db -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -k <password> mothership.keychain-db
trash dev.key dev.p12
```

`security find-identity -v` lists no *valid* identity for a self-signed certificate; that is expected. `codesign` still signs with it, and TCC compares the certificate, not its trust. Keep all three extensions: LibreSSL adds none by default, and with only `extendedKeyUsage` `find-identity` still lists the certificate but `codesign` answers `Mothership Dev: no identity found`.

[`contrib/deploy.sh`](contrib/deploy.sh) then pulls, builds, signs (`codesign -s "Mothership Dev" -i mothership`), waits for `/status` to report idle and drains then (see [Deploying without killing turns](#deploying-without-killing-turns); `FORCE=1` skips the wait and kills running turns), replaces the binary, kickstarts the agent and fails unless `/status` then reports the commit it built, putting the previous binary back first. Its paths, launchd label and keychain are variables at the top of the script; put the keychain password in `~/.mothership/.keychain-pw` (mode 0600) to run it unattended. The first signed binary needs the approval once; later rebuilds keep it. If the first session after a deploy hangs, check the signature with `codesign -dv` first. After the certificate itself changes, launchd may refuse the new binary: `launchctl print gui/$(id -u)/<label>` shows `job state = spawn failed` and `last exit code = 78: EX_CONFIG`. Reload the job with `launchctl bootout gui/$(id -u)/<label>` and `launchctl bootstrap gui/$(id -u) <plist>`.

With the native installer, `CLAUDE_BIN` pointing at the `ClaudeCode.app` bundle (see [Settings](#settings)) gives Claude Code its own stable identity for its own prompts; the folder dialog is still attributed to mothership.

### Sandbox host setup

The Bash sandbox blocks some things a development host relies on. What has been needed so far:

- **gh:** `~/.config/gh/hosts.yml` holds a plain-text token, so do not open `~/.config/gh`. Give agents a config directory without it: copy `config.yml` to `~/.mothership/gh`, set `GH_CONFIG_DIR=~/.mothership/gh` in `.env`, list `GH_CONFIG_DIR` and `GH_TOKEN` in `AGENT_ENV`, and add the directory to `SANDBOX_WRITE`.
- **gh extensions:** `gh` finds extensions such as `gh stack` under `~/.local/share/gh/extensions`; add that directory to `SANDBOX_READ`. Reading is enough to run one; only `gh extension install` and `upgrade` write there.
- **Temporary files:** nothing to set up: each session gets [its own `TMPDIR`](#how-it-works) (the sandbox blocks `/var/folders` and `/tmp`). Setting `TMPDIR` does not make a bare `mktemp` work on macOS, as earlier versions of this section said: `/usr/bin/mktemp` without a template still goes to `/var/folders`, so give it `-p "$TMPDIR"` or a template. An instance set up before that, with a shared `TMPDIR=~/.mothership/tmp` in `.env` and `AGENT_ENV` and the directory in `SANDBOX_WRITE`, should drop `TMPDIR` from `AGENT_ENV` and `.env` and `~/.mothership/tmp` from `SANDBOX_WRITE`, then restart. While the directory is in `SANDBOX_WRITE`, every session can still read and write the files in it, though none puts its own there any more.
- **mise:** each new worktree's `mise.toml` is untrusted, and the shims stop with `Config files … are not trusted`. Trust the worktree and clone directories once in `~/.config/mise/config.toml`: `[settings]` `trusted_config_paths = ["~/.mothership/worktrees", "~/.mothership/repos"]`.
- **Symlinked directories:** symlink targets are resolved only for the listed path itself, not for symlinks inside a listed directory. If `~/.claude/skills/x` links to `~/settings/ai/skills/x`, list the target directory (`~/settings/ai/skills`) in `SANDBOX_READ` as well, or the skill's scripts fail with `operation not permitted`.
- **corgi:** the `cargo` shim hands `build`, `test` and the like to [corgi](https://github.com/ConradIrwin/corgi) in a workspace with a `corgi.toml`. Add its store (`/Users/Shared/corgi`) to `SANDBOX_WRITE`, and `/tmp/corgi` too: corgi creates `/tmp/corgi/target-tmp` (`CARGO_TARGET_TMPDIR`) before it runs a test binary, so without it every `cargo test` fails with `run tests "<crate>"` `Operation not permitted (os error 1)`, and `scripts/check.sh` with it. corgi's warning that Seatbelt is unavailable is expected inside the agent's sandbox, which still confines the build. `CORGI_SHIM=0` runs plain cargo instead.
- **Other paths seen so far:** `~/.gitignore_global` (or whatever `core.excludesfile` names) in `SANDBOX_READ`, or git warns on every command; `~/.cache/node` in `SANDBOX_WRITE` for corepack.


## Develop

See [AGENTS.md](AGENTS.md) for the code standards.

```sh
mise install          # Rust 1.100 (mise.toml)
scripts/check.sh      # fmt, clippy (pedantic, warnings are errors), unused dependencies, tests
git config core.hooksPath .githooks   # run the check before every commit
cargo run
```

[`.cargo/config.toml`](.cargo/config.toml) sets a dependency cooldown: `cargo update` and new dependencies resolve only to crate versions published at least 7 days ago (`registry.global-min-publish-age`). Versions already in `Cargo.lock` are kept; `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow` overrides it for one command, e.g. for an urgent security release.

`cargo test` includes [`tests/integration`](tests/integration), which runs the built binary against local stand-ins for Linear (through `LINEAR_API_URL` and `LINEAR_MCP_URL`), Zulip, GitHub webhooks, `claude` and `gh`. `cargo test --test integration -- <name>` runs only the scenarios whose name contains `<name>`; a failed one keeps its directory and prints the end of mothership's log.

The [sandbox run](#sandbox-runs) tests in `src/host/sandbox/container.rs` start real containers through `nerdctl` (`MOTHERSHIP_TEST_CONTAINER_RUNTIME` names another CLI) from a local `busybox` image (`MOTHERSHIP_TEST_SANDBOX_IMAGE` names another), and print `skipped:` and pass where the runtime or the image is out of reach, as inside the Bash sandbox; `nerdctl pull busybox` before running them. On CI (`CI` set) they fail instead of skipping; CI runs them through the runner's Docker with the image pinned in its workflow.

An agent working on mothership inside the Bash sandbox cannot pass the scenarios that check a process tree is killed (`linear_stop_kills_the_agent`, `linear_agent_that_never_starts_is_stopped`, `sigterm_stops_running_agents`), since the sandbox blocks signalling those processes; CI is the gate for them.

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs `scripts/check.sh` with the same toolchain and a gitleaks secret scan on every pull request and every push to `main`.
