//! Where a Linear session works: the repository it is routed to, the worktree cut for it, and
//! that worktree's removal when its issue closes.

use crate::{
    harness::{Ctx, Harness, Setup, eventually, git},
    scenarios::{
        Scenario, argv, body, completed, created, flag, issue, main_clone, prompted, scenarios,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const ALL: &[(&str, Scenario)] = scenarios![
    linear_closed_issue_cleans_up_its_worktree,
    linear_closed_issue_keeps_worktrees_still_in_use,
    linear_routes_between_two_repositories,
    linear_refused_reply_is_not_kept,
    linear_lost_worktree_is_cut_again_where_its_branch_is,
    linear_worktree_with_a_settings_link_is_refused,
];

/// Delegates `issue` as session `sid` and returns the directory its turn ran in.
async fn worked_on(h: &Harness, sid: &str, issue: &Value) -> Result<PathBuf> {
    h.mock.add_issue(issue);
    let context = format!(
        "context of {}",
        issue["identifier"].as_str().unwrap_or_default()
    );
    ensure!(h.linear(created(sid, issue, &context)).await? == 200);
    h.activity(sid, "response", 1).await?;
    let call = h.prompt_with(&context).await?;
    Ok(PathBuf::from(call["cwd"].as_str().context("cwd")?))
}

/// Closing an issue marks its session closed and removes its worktree, keeping the branch.
async fn linear_closed_issue_cleans_up_its_worktree(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(16, "Finish it.");
    let worktree = worked_on(&h, "s16", &issue).await?;
    ensure!(worktree == h.home.join(".mothership/worktrees/SH-16"));
    let main = h.home.join("src/app");

    ensure!(h.linear(completed(&issue)).await? == 200);
    eventually("the worktree to be removed", || {
        (!worktree.exists()).then_some(())
    })
    .await?;
    let session = eventually("the session to be closed", || {
        let session = h.sessions().ok()?["s16"].take();
        (session["closed"] == true && session["workspace"].is_null()).then_some(session)
    })
    .await?;
    ensure!(session["branch"] == "alice/sh-16", "{session}");
    let worktrees = git(&main, &["worktree", "list", "--porcelain"])?;
    ensure!(!worktrees.contains("SH-16"), "{worktrees}");
    ensure!(
        git(&main, &["branch", "--list", "alice/sh-16"])?.contains("alice/sh-16"),
        "the branch stays"
    );
    Ok(())
}

/// Closing issues keeps a worktree another issue's open session works in, a repository
/// without git, and a worktree with uncommitted changes, while an unused one still goes, and
/// only it gets the repository's `after_worktree_remove`, in the main clone.
async fn linear_closed_issue_keeps_worktrees_still_in_use(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        repos: vec![("app", "o/app")],
        folders: vec!["notes"],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let worktrees = h.home.join(".mothership/worktrees");
    let main = h.home.join("src/app");
    std::fs::write(
        h.home.join(".mothership/repos.json"),
        json!([
            {"name": "app", "path": main,
             "after_worktree_remove": "echo \"$MOTHERSHIP_REMOVED_WORKTREE\" >> removed.log"},
            {"name": "notes", "path": h.home.join("src/notes"), "git": false},
        ])
        .to_string(),
    )?;

    let shared = issue(17, "[repo=app] Base.");
    let shared_dir = worked_on(&h, "s17", &shared).await?;
    // A stacked issue on the same branch reuses the checkout git will not make twice.
    let mut stacked = issue(18, "[repo=app] On top.");
    stacked["branchName"] = json!("alice/sh-17");
    ensure!(worked_on(&h, "s18", &stacked).await? == shared_dir);

    let dirty = issue(19, "[repo=app] Half done.");
    let dirty_dir = worked_on(&h, "s19", &dirty).await?;
    std::fs::write(dirty_dir.join("scratch.txt"), "not committed")?;

    let notes = h.home.join("src/notes");
    std::fs::write(notes.join("note.md"), "kept")?;
    let plain = issue(20, "[repo=notes] Tidy up.");
    ensure!(worked_on(&h, "s20", &plain).await? == notes);

    let unused = issue(21, "[repo=app] Done.");
    let unused_dir = worked_on(&h, "s21", &unused).await?;
    ensure!(unused_dir == worktrees.join("SH-21"));

    for issue in [&shared, &dirty, &plain, &unused] {
        ensure!(h.linear(completed(issue)).await? == 200);
    }
    h.logged(&format!(
        "keeping worktree {}: it has uncommitted changes",
        dirty_dir.display()
    ))
    .await?;
    eventually("the unused worktree to be removed", || {
        (!unused_dir.exists()).then_some(())
    })
    .await?;
    let removed = main.join("removed.log");
    let once = format!("{}\n", unused_dir.display());
    eventually("after_worktree_remove to run", || {
        (std::fs::read_to_string(&removed).ok()? == once).then_some(())
    })
    .await?;
    let sessions = eventually("the closed issues' sessions to be closed", || {
        let sessions = h.sessions().ok()?;
        ["s17", "s19", "s20", "s21"]
            .iter()
            .all(|sid| sessions[sid]["closed"] == true)
            .then_some(sessions)
    })
    .await?;

    ensure!(sessions["s18"]["closed"] == false, "{sessions}");
    ensure!(shared_dir == worktrees.join("SH-17") && shared_dir.join(".git").exists());
    ensure!(
        sessions["s17"]["workspace"] == json!(shared_dir),
        "{sessions}"
    );
    ensure!(dirty_dir.join("scratch.txt").exists());
    ensure!(
        sessions["s19"]["workspace"] == json!(dirty_dir),
        "{sessions}"
    );
    ensure!(std::fs::read_to_string(notes.join("note.md"))? == "kept");
    ensure!(
        std::fs::read_to_string(&removed)? == once,
        "only the removed worktree"
    );
    Ok(())
}

/// With two repositories, `[repo=…]` in the issue picks one; without it the session asks,
/// keeps replies that do not pick one, and the reply that does runs the first prompt with all
/// of them.
async fn linear_routes_between_two_repositories(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        repos: vec![("app", "o/app"), ("lib", "o/lib")],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;

    let tagged = issue(3, "Speed it up [repo=lib]");
    h.mock.add_issue(&tagged);
    ensure!(h.linear(created("s3", &tagged, "context of SH-3")).await? == 200);
    h.activity("s3", "response", 1).await?;
    let thought = h.activity("s3", "thought", 1).await?;
    ensure!(
        body(&thought) == "Working in `lib` (`[repo=lib]` in the issue).",
        "{thought}"
    );
    let call = h.prompt_with("context of SH-3").await?;
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(main_clone(cwd)? == h.home.join("src/lib").display().to_string());

    let untagged = issue(4, "No hint here.");
    h.mock.add_issue(&untagged);
    ensure!(
        h.linear(created("s4", &untagged, "context of SH-4"))
            .await?
            == 200
    );
    let question = h.activity("s4", "elicitation", 1).await?;
    ensure!(
        body(&question).starts_with("I can't tell which repository"),
        "{question}"
    );
    ensure!(
        h.linear(prompted("s4", &untagged, "It is the login page."))
            .await?
            == 200
    );
    h.activity("s4", "elicitation", 2).await?;
    ensure!(
        h.prompts_with("context of SH-4").is_empty(),
        "no turn before routing"
    );

    ensure!(
        h.linear(prompted("s4", &untagged, "[repo=app] please"))
            .await?
            == 200
    );
    h.activity("s4", "response", 1).await?;
    let thought = h.activity("s4", "thought", 1).await?;
    ensure!(
        body(&thought) == "Working in `app` (`[repo=app]` in your message).",
        "{thought}"
    );
    let call = h.prompt_with("[repo=app] please").await?;
    let prompt = call["prompt"].as_str().unwrap_or_default();
    ensure!(
        prompt == "context of SH-4\n\nIt is the login page.\n\n[repo=app] please",
        "{prompt:?}"
    );
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(main_clone(cwd)? == h.home.join("src/app").display().to_string());
    Ok(())
}

/// A reply whose directive is refused while the session waits for its repository is not kept,
/// so the corrected reply that starts the work reaches the agent once.
async fn linear_refused_reply_is_not_kept(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        repos: vec![("app", "o/app"), ("lib", "o/lib")],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let issue = issue(33, "No hint here.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s33", &issue, "context of SH-33")).await? == 200);
    h.activity("s33", "elicitation", 1).await?;

    let refused = "[effort=turbo] [repo=app] it is the login page";
    ensure!(h.linear(prompted("s33", &issue, refused)).await? == 200);
    let error = h.activity("s33", "error", 1).await?;
    ensure!(
        body(&error).starts_with("`[effort=turbo]` is not an effort level"),
        "{error}"
    );

    let corrected = "[effort=high] [repo=app] it is the login page";
    ensure!(h.linear(prompted("s33", &issue, corrected)).await? == 200);
    let call = h.prompt_with(corrected).await?;
    let prompt = call["prompt"].as_str().unwrap_or_default();
    ensure!(
        prompt == format!("context of SH-33\n\n{corrected}"),
        "{prompt:?}"
    );
    ensure!(flag(&argv(&call), "--effort")? == "high", "{call}");
    Ok(())
}

/// A session from before repository routing whose worktree is gone (here as closed-issue
/// cleanup leaves it: no workspace, the branch kept) goes to the repository that has its
/// branch, ahead of what the issue says, and its worktree is cut again there on that branch.
async fn linear_lost_worktree_is_cut_again_where_its_branch_is(ctx: Ctx) -> Result<()> {
    let issue = issue(40, "Speed it up [repo=app]");
    let setup = Setup {
        repos: vec![("app", "o/app"), ("lib", "o/lib")],
        state: Some(json!({"sessions": {"s40": {
            "issue_id": issue["id"], "identifier": issue["identifier"],
            "title": issue["title"], "url": issue["url"],
            "branch": "alice/sh-40",
        }}})),
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    h.mock.add_issue(&issue);
    let lib = h.home.join("src/lib");
    let work = git(
        &lib,
        &[
            "commit-tree",
            "-m",
            "work so far",
            "-p",
            "HEAD",
            "HEAD^{tree}",
        ],
    )?;
    git(&lib, &["update-ref", "refs/heads/alice/sh-40", work.trim()])?;

    ensure!(h.linear(prompted("s40", &issue, "carry on")).await? == 200);
    let thought = h.activity("s40", "thought", 1).await?;
    ensure!(
        body(&thought)
            == "Working in `lib` (the repository with this session's branch `alice/sh-40`).",
        "{thought}"
    );
    let call = h.prompt_with("carry on").await?;
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(main_clone(cwd)? == lib.display().to_string());
    ensure!(git(cwd, &["branch", "--show-current"])?.trim() == "alice/sh-40");
    ensure!(git(cwd, &["log", "-1", "--format=%s"])?.trim() == "work so far");
    Ok(())
}

/// A worktree cut from a default branch whose `.claude/settings.json` is a link is refused and
/// removed before any agent runs in it; once the link is gone, the next prompt cuts it.
async fn linear_worktree_with_a_settings_link_is_refused(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let main = h.home.join("src/app");
    std::fs::create_dir_all(main.join(".claude"))?;
    std::fs::write(main.join("settings.json"), "{}")?;
    std::os::unix::fs::symlink("../settings.json", main.join(".claude/settings.json"))?;
    git(&main, &["add", "."])?;
    git(&main, &["commit", "-qm", "linked settings"])?;
    git(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    let issue = issue(34, "Set it up.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s34", &issue, "context of SH-34")).await? == 200);
    let error = h.activity("s34", "error", 1).await?;
    let refusal = "`.claude/settings.json` upstream is not a plain file in a `.claude` directory";
    ensure!(body(&error).contains(refusal), "{error}");
    ensure!(h.calls("claude").is_empty(), "no agent ran");
    let worktree = h.home.join(".mothership/worktrees/SH-34");
    ensure!(!worktree.exists(), "the refused worktree is removed");
    let branches = git(&main, &["branch", "--list", "alice/sh-34"])?;
    ensure!(
        branches.is_empty(),
        "and the branch made for it: {branches}"
    );

    git(&main, &["rm", "-q", ".claude/settings.json"])?;
    git(&main, &["commit", "-qm", "plain settings"])?;
    git(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    ensure!(h.linear(prompted("s34", &issue, "Again.")).await? == 200);
    h.activity("s34", "response", 1).await?;
    ensure!(worktree.join(".git").exists());
    ensure!(git(&worktree, &["branch", "--show-current"])? == "alice/sh-34");
    Ok(())
}
