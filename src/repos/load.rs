//! Reading and validating `<home>/repos.json`.

use super::Repo;
use super::disk::{check_on_disk, no_overlap};
use super::select::same;
use crate::agent::Runner;
use crate::config::{ModelFields, check_effort};
use crate::directive::valid_name;
use crate::review::ReviewBackend;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// One `repos.json` entry as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    path: String,
    base_branch: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    linear_teams: Vec<String>,
    #[serde(default)]
    linear_projects: Vec<String>,
    prompt_file: Option<String>,
    #[serde(default)]
    mcp_configs: Vec<String>,
    #[serde(default)]
    commands: BTreeMap<String, super::runs::Command>,
    after_worktree_remove: Option<String>,
    sandbox_image: Option<String>,
    /// Checked by [`crate::host::limits::ceiling`]; a bad one refuses only sandbox runs.
    #[serde(default)]
    sandbox_limits: serde_json::Value,
    /// `claude` or `codex`; serde names any other value.
    runner: Option<Runner>,
    model: Option<String>,
    fallback_model: Option<String>,
    effort: Option<String>,
    /// `github` or `gerrit`; serde names any other value.
    review_backend: Option<ReviewBackend>,
    #[serde(default = "default_git")]
    git: bool,
    #[serde(default)]
    mise_install: bool,
}

fn default_git() -> bool {
    true
}

/// A repository's model fields, with the effort checked here so `repos.json` names the bad
/// value rather than a turn failing later.
fn model_fields(name: &str, entry: &Entry) -> Result<ModelFields> {
    if let Some(effort) = &entry.effort
        && let Err(problem) = check_effort(effort)
    {
        bail!("repo {name:?} effort: {problem}");
    }
    Ok(ModelFields {
        runner: entry.runner,
        model: entry.model.clone(),
        fallback_model: entry.fallback_model.clone(),
        effort: entry.effort.clone(),
    })
}

/// Reads `path`, or returns `None` when it does not exist.
pub fn load(path: &Path, user_home: &Path) -> Result<Option<Vec<Repo>>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let repos = checked(&text, user_home).with_context(|| format!("in {}", path.display()))?;
    for repo in &repos {
        if let Err(e) = &repo.sandbox_limits {
            tracing::error!(
                "settings: repo {:?} in {}: {e}; its sandbox runs are refused",
                repo.name,
                path.display()
            );
        }
    }
    Ok(Some(repos))
}

/// The repositories `text` lists, checked on disk, with their prompt files read.
fn checked(text: &str, user_home: &Path) -> Result<Vec<Repo>> {
    let (mut repos, prompt_files) = parse(text, user_home)?;
    let mut resolved = Vec::new();
    for (repo, prompt_file) in repos.iter_mut().zip(prompt_files) {
        resolved.push(check_on_disk(repo)?);
        if let Some(file) = prompt_file {
            repo.prompt =
                Some(std::fs::read_to_string(&file).with_context(|| {
                    format!("repo {:?} prompt_file {}", repo.name, file.display())
                })?);
        }
    }
    // `parse` compares paths as written; one clone reached through a symlink, or as `/tmp`
    // and `/private/tmp`, only shows up resolved.
    no_overlap(repos.iter().zip(resolved))?;
    Ok(repos)
}

/// Parses and validates `repos.json`, also returning each entry's resolved `prompt_file` for
/// the caller to read.
pub(super) fn parse(text: &str, user_home: &Path) -> Result<(Vec<Repo>, Vec<Option<PathBuf>>)> {
    let entries: Vec<Entry> = serde_json::from_str(text)?;
    if entries.is_empty() {
        bail!("no repositories listed");
    }
    let mut repos: Vec<Repo> = Vec::new();
    let mut prompt_files = Vec::new();
    for entry in entries {
        let name = entry.name.trim().to_string();
        if !valid_name(&name) {
            bail!("repo name {name:?} must be letters, digits, '-', '_' or '.'");
        }
        if repos.iter().any(|r| same(&r.name, &name)) {
            bail!("repo name {name:?} is listed twice");
        }
        let resolve = |field: &str, p: &str| {
            expand(p, user_home).with_context(|| format!("repo {name:?} {field}"))
        };
        if !entry.git && entry.base_branch.is_some() {
            bail!("repo {name:?} has a base_branch but \"git\": false; remove one of them");
        }
        if !entry.git && entry.mise_install {
            bail!("repo {name:?} has mise_install but \"git\": false; remove one of them");
        }
        let path = resolve("path", &entry.path)?;
        prompt_files.push(
            entry
                .prompt_file
                .as_deref()
                .map(|p| resolve("prompt_file", p))
                .transpose()?,
        );
        let models = model_fields(&name, &entry)?;
        super::runs::check(
            &name,
            entry.after_worktree_remove.as_deref(),
            entry.sandbox_image.as_deref(),
        )?;
        let (commands, command_whens) = super::runs::commands(&name, entry.commands)?;
        repos.push(Repo {
            path,
            base_branch: entry.base_branch.unwrap_or_else(|| "main".into()),
            labels: entry.labels,
            linear_teams: entry.linear_teams,
            linear_projects: entry.linear_projects,
            prompt: None,
            mcp_configs: entry
                .mcp_configs
                .iter()
                .map(|p| resolve("mcp_configs", p))
                .collect::<Result<_>>()?,
            git: entry.git,
            mise_install: entry.mise_install,
            review: entry.review_backend,
            commands,
            command_whens,
            after_worktree_remove: entry.after_worktree_remove,
            sandbox_image: entry.sandbox_image,
            sandbox_limits: crate::host::limits::ceiling(&entry.sandbox_limits),
            name,
            models,
        });
    }
    no_overlap(repos.iter().map(|r| (r, r.path.clone())))?;
    for (kind, field) in [
        ("label", (|r: &Repo| &r.labels) as fn(&Repo) -> &Vec<String>),
        ("Linear team", |r| &r.linear_teams),
        ("Linear project", |r| &r.linear_projects),
    ] {
        for (i, a) in repos.iter().enumerate() {
            for b in &repos[i + 1..] {
                if let Some(v) = field(a)
                    .iter()
                    .find(|v| field(b).iter().any(|w| same(v, w)))
                {
                    bail!(
                        "{kind} {v:?} is claimed by both {:?} and {:?}",
                        a.name,
                        b.name
                    );
                }
            }
        }
    }
    Ok((repos, prompt_files))
}

/// An absolute path, or one starting with `~/`. Rebuilt from its components so trailing and
/// doubled slashes are gone: paths are compared, and spliced into sandbox rules.
fn expand(path: &str, user_home: &Path) -> Result<PathBuf> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => user_home.join(rest),
        None => PathBuf::from(path),
    };
    if !path.is_absolute() {
        bail!("path {} must be absolute or start with ~/", path.display());
    }
    Ok(path.components().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/Users/me")
    }

    #[test]
    fn parses_entries_with_defaults() {
        let (repos, prompts) = parse(
            r#"[{"name": "app", "path": "/src/app", "prompt_file": "~/p.md",
                 "mcp_configs": ["/etc/mcp.json"], "commands": {"pnpm-install": "pnpm i",
                 "push": {"command": "scripts/push.sh", "when": "Instead of git push"},
                 "db": {"command": "scripts/db.sh"}},
                 "after_worktree_remove": "scripts/db.sh prune",
                 "sandbox_image": "mothership-sandbox/app:1", "mise_install": true},
                {"name": "lib", "path": "/src/lib/", "base_branch": "trunk"},
                {"name": "notes", "path": "~/notes", "git": false}]"#,
            &home(),
        )
        .unwrap();
        assert_eq!(repos[0].base_branch, "main");
        assert!(repos[0].git);
        assert_eq!(repos[0].mcp_configs, [PathBuf::from("/etc/mcp.json")]);
        assert_eq!(repos[0].commands["pnpm-install"], "pnpm i");
        assert_eq!(repos[0].commands["push"], "scripts/push.sh");
        assert_eq!(repos[0].commands["db"], "scripts/db.sh");
        assert_eq!(
            repos[0].command_whens.iter().collect::<Vec<_>>(),
            [(&"push".to_string(), &"Instead of git push".to_string())]
        );
        assert!(repos[1].commands.is_empty());
        assert_eq!(
            repos[0].after_worktree_remove.as_deref(),
            Some("scripts/db.sh prune")
        );
        assert_eq!(repos[1].after_worktree_remove, None);
        assert_eq!(
            repos[0].sandbox_image.as_deref(),
            Some("mothership-sandbox/app:1")
        );
        assert_eq!(repos[1].sandbox_image, None);
        assert!(repos[0].mise_install);
        assert!(!repos[1].mise_install, "off by default");
        assert_eq!(repos[1].path, PathBuf::from("/src/lib"));
        assert_eq!(repos[1].base_branch, "trunk");
        assert_eq!(repos[2].path, PathBuf::from("/Users/me/notes"));
        assert!(!repos[2].git);
        assert_eq!(prompts, [Some(PathBuf::from("/Users/me/p.md")), None, None]);
        assert_eq!(repos[0].models, ModelFields::default());
    }

    #[test]
    fn reads_model_fields_and_checks_the_effort() {
        let (repos, _) = parse(
            r#"[{"name": "app", "path": "/src/app", "runner": "codex", "model": "sonnet",
                 "fallback_model": "haiku", "effort": "high"}]"#,
            &home(),
        )
        .unwrap();
        assert_eq!(
            repos[0].models,
            ModelFields {
                runner: Some(Runner::Codex),
                model: Some("sonnet".into()),
                fallback_model: Some("haiku".into()),
                effort: Some("high".into()),
            }
        );
        let err = format!(
            "{:#}",
            parse(
                r#"[{"name": "app", "path": "/src/app", "effort": "turbo"}]"#,
                &home()
            )
            .unwrap_err()
        );
        assert!(
            err.contains(r#"repo "app" effort: `turbo` is not an effort level"#),
            "{err}"
        );
        let err = parse(
            r#"[{"name": "app", "path": "/src/app", "runner": "gpt"}]"#,
            &home(),
        );
        assert!(format!("{:#}", err.unwrap_err()).contains("unknown variant `gpt`"));
    }

    #[test]
    fn reads_sandbox_limits_and_keeps_a_repository_whose_limits_are_bad() {
        let (repos, _) = parse(
            r#"[{"name": "a", "path": "/a", "sandbox_limits": {"memory_mb": 8192}},
                {"name": "b", "path": "/b", "sandbox_limits": {"disk_mb": 0}},
                {"name": "c", "path": "/c"}]"#,
            &home(),
        )
        .unwrap();
        let ceiling = crate::host::limits::ceiling(&serde_json::Value::Null).unwrap();
        assert_eq!(repos[0].sandbox_limits.as_ref().unwrap().memory_mb, 8192);
        assert!(
            (repos[1].sandbox_limits.as_ref().unwrap_err()).contains("sandbox_limits.disk_mb"),
            "only its sandbox runs are refused"
        );
        assert_eq!(repos[2].sandbox_limits, Ok(ceiling));
    }

    #[test]
    fn a_repository_review_backend_beats_the_instance_one() {
        let (repos, _) = parse(
            r#"[{"name": "a", "path": "/a", "review_backend": "gerrit"},
                {"name": "b", "path": "/b", "review_backend": "github"},
                {"name": "c", "path": "/c"}]"#,
            &home(),
        )
        .unwrap();
        let backend = |i: usize, instance| repos[i].review_backend(instance);
        assert_eq!(backend(0, ReviewBackend::GitHub), ReviewBackend::Gerrit);
        assert_eq!(backend(1, ReviewBackend::Gerrit), ReviewBackend::GitHub);
        assert_eq!(backend(2, ReviewBackend::GitHub), ReviewBackend::GitHub);
        assert_eq!(backend(2, ReviewBackend::Gerrit), ReviewBackend::Gerrit);
        let err = parse(
            r#"[{"name": "a", "path": "/a", "review_backend": "gitlab"}]"#,
            &home(),
        );
        assert!(format!("{:#}", err.unwrap_err()).contains("unknown variant `gitlab`"));
    }

    #[test]
    fn expand_normalizes_slashes() {
        let expand = |p: &str| expand(p, &home()).unwrap();
        assert_eq!(expand("~/notes/"), PathBuf::from("/Users/me/notes"));
        assert_eq!(expand("/a//b/./c/"), PathBuf::from("/a/b/c"));
        assert_eq!(
            expand("/notes/notes/").display().to_string(),
            "/notes/notes",
            "sandbox rules are built from this text"
        );
    }

    /// Writes `json` (with `{dir}` replaced by a fresh directory) to that directory's
    /// `repos.json` and loads it.
    fn load_in(test: &str, setup: impl Fn(&Path), json: &str) -> Result<Option<Vec<Repo>>> {
        let dir =
            std::env::temp_dir().join(format!("mothership-load-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        setup(&dir);
        let file = dir.join("repos.json");
        std::fs::write(&file, json.replace("{dir}", dir.to_str().unwrap())).unwrap();
        let loaded = load(&file, &home());
        std::fs::remove_dir_all(&dir).unwrap();
        loaded
    }

    #[test]
    fn a_missing_prompt_file_names_the_file_and_the_repo() {
        let error = load_in(
            "prompt",
            |_| {},
            r#"[{"name": "a", "path": "{dir}", "git": false, "prompt_file": "{dir}/p.md"}]"#,
        )
        .unwrap_err();
        let dir =
            std::env::temp_dir().join(format!("mothership-load-prompt-{}", std::process::id()));
        let want = format!(
            "in {}: repo \"a\" prompt_file {}: ",
            dir.join("repos.json").display(),
            dir.join("p.md").display()
        );
        let error = format!("{error:#}");
        assert!(error.starts_with(&want), "{error}");
    }

    #[test]
    fn resolved_paths_must_not_overlap() {
        let link = |dir: &Path| {
            std::fs::create_dir(dir.join("real")).unwrap();
            std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        };
        let error = load_in(
            "overlap",
            link,
            r#"[{"name": "a", "path": "{dir}/real", "git": false},
                {"name": "b", "path": "{dir}/link", "git": false}]"#,
        )
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("/link (resolved ") && error.contains(r#"overlaps repo "a" path"#),
            "the written path and what it resolved to: {error}"
        );
        let repos = load_in(
            "apart",
            |dir| {
                link(dir);
                std::fs::create_dir(dir.join("other")).unwrap();
            },
            r#"[{"name": "a", "path": "{dir}/link", "git": false},
                {"name": "b", "path": "{dir}/other", "git": false}]"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            repos[0].path.ends_with("link"),
            "the path is kept as written"
        );
    }

    #[test]
    fn rejects_invalid_configs() {
        let error = |json: &str| format!("{:#}", parse(json, &home()).unwrap_err());
        assert!(error("[]").contains("no repositories"));
        assert!(error(r#"[{"name": "a"}]"#).contains("path"));
        assert!(error(r#"[{"name": "a", "path": "/a", "lables": []}]"#).contains("unknown field"));
        assert!(error(r#"[{"name": "a b", "path": "/a"}]"#).contains("must be letters"));
        assert!(error(r#"[{"name": "a", "path": "rel"}]"#).contains("must be absolute"));
        for commands in [
            r#"{"a b": "x"}"#,
            r#"{"": "x"}"#,
            r#"{"x": " "}"#,
            r#"{"x": {"command": " ", "when": "y"}}"#,
        ] {
            let json = format!(r#"[{{"name": "a", "path": "/a", "commands": {commands}}}]"#);
            assert!(error(&json).contains("needs a name"), "{commands}");
        }
        assert!(
            error(
                r#"[{"name": "a", "path": "/a", "commands": {"x": {"command": "y", "when": ""}}}]"#
            )
            .contains(r#"command "x" has a blank `when`"#)
        );
        assert!(
            error(
                r#"[{"name": "a", "path": "/a", "commands": {"x": {"command": "y", "if": "z"}}}]"#
            )
            .contains("did not match any variant"),
            "an object with an unknown field"
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a", "after_worktree_remove": " "}]"#)
                .contains("after_worktree_remove is blank")
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a", "prompt_file": "p.md"}]"#)
                .contains(r#"repo "a" prompt_file: path p.md must be absolute"#)
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a", "git": false, "base_branch": "dev"}]"#)
                .contains("base_branch")
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a", "git": false, "mise_install": true}]"#)
                .contains("mise_install")
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a"}, {"name": "b", "path": "/a/"}]"#)
                .contains(r#"repo "b" path /a overlaps repo "a" path /a"#)
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a/b"}, {"name": "b", "path": "/a"}]"#)
                .contains("overlaps"),
            "a repository inside another"
        );
        assert!(
            parse(
                r#"[{"name": "a", "path": "/src/app"}, {"name": "b", "path": "/src/app2"}]"#,
                &home()
            )
            .is_ok(),
            "a shared name prefix is not nesting"
        );
        assert!(
            error(r#"[{"name": "a", "path": "/a"}, {"name": "A", "path": "/b"}]"#)
                .contains("listed twice")
        );
        assert!(
            error(
                r#"[{"name": "a", "path": "/a", "labels": ["x"]},
                    {"name": "b", "path": "/b", "labels": ["X"]}]"#
            )
            .contains(r#"label "x" is claimed by both "a" and "b""#)
        );
        assert!(
            error(
                r#"[{"name": "a", "path": "/a", "linear_teams": ["T"]},
                    {"name": "b", "path": "/b", "linear_teams": ["T"]}]"#
            )
            .contains("Linear team")
        );
        for image in ["", "--privileged", "a b"] {
            let json = format!(r#"[{{"name": "a", "path": "/a", "sandbox_image": "{image}"}}]"#);
            assert!(error(&json).contains("not an image name"), "{image:?}");
        }
    }
}
