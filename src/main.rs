mod api;
mod audit;
mod auth;
mod out;

use api::{Api, DeviceAuth, GitHost, Issue, Repo};
use audit::{Finding, RepoAuditor};
use clap::{CommandFactory, Parser, Subcommand};
use out::Out;
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

const REPO_OWNER: &str = "jeffersongoncalves";
const REPO_NAME: &str = "repos-rust";

/// Multi-host bulk git repository manager: clone, pull, list open issues and audit repos on GitHub, GitLab and Bitbucket.
#[derive(Parser)]
#[command(name = "repos", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Do not ask any interactive question
    #[arg(short = 'n', long, global = true)]
    no_interaction: bool,
    /// Force ANSI output
    #[arg(long, global = true, hide = true)]
    ansi: bool,
    /// Disable ANSI output
    #[arg(long, global = true, hide = true)]
    no_ansi: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Audit every repo of an owner: local clone, website, description, default branch, Dependabot setup, CI, release immutability, PHP repos without tests, migration stubs missing from hasMigrations(), exact version pins, README compatibility tables and Dependabot major ignores, starter kit drift, own package majors, changelog-updater-action pins, committed Livewire assets without assets.yml, failing Dependabot PRs, social preview and the product catalog
    Audit(Box<AuditArgs>),
    /// Clone a single repo, or every repo of an owner/org (already-cloned repos are pulled instead)
    Clone {
        /// A git URL, an owner/repo, or a bare owner/org to bulk-clone
        target: String,
        /// github|gitlab|bitbucket (auto-detected from a full URL)
        #[arg(long)]
        host: Option<String>,
        /// Named credential profile to use for the bulk-clone API calls
        #[arg(long, default_value = "default")]
        profile: String,
        /// Destination folder (default: current directory)
        #[arg(long)]
        path: Option<String>,
    },
    /// List open issues for a repo, or across every repo of an owner/org
    Issues {
        /// owner/repo for a single repo, or a bare owner/org for every repo
        target: String,
        /// github|gitlab|bitbucket
        #[arg(long)]
        host: Option<String>,
        /// Named credential profile to use for the API calls
        #[arg(long, default_value = "default")]
        profile: String,
        /// (GitHub bulk search only) org or user
        #[arg(long, default_value = "org")]
        qualifier: String,
    },
    /// Run git pull --all on every repo found one level under a folder
    Pull {
        /// Folder to scan for repos (default: current directory)
        path: Option<String>,
    },
    /// Update the repos CLI to the latest version
    SelfUpdate {
        /// Only check for updates without installing
        #[arg(long)]
        check: bool,
    },
    /// Save Bitbucket credentials (account email and API token)
    #[command(name = "auth:bitbucket:login")]
    AuthBitbucketLogin {
        /// Save under a named profile, to keep multiple Bitbucket credentials side by side
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Save a GitHub personal access token
    #[command(name = "auth:github:login")]
    AuthGithubLogin {
        /// Authenticate via GitHub device flow instead of a personal access token
        #[arg(long)]
        device: bool,
        /// Save under a named profile, to keep multiple GitHub credentials side by side
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Save a GitLab personal access token
    #[command(name = "auth:gitlab:login")]
    AuthGitlabLogin {
        /// Authenticate via GitLab device flow instead of a personal access token
        #[arg(long)]
        device: bool,
        /// Save under a named profile, to keep multiple GitLab credentials side by side
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Show authentication status for every git host
    #[command(name = "auth:show")]
    AuthShow {
        /// Ping each authenticated host to confirm the saved credential still works
        #[arg(long)]
        verify: bool,
    },
}

#[derive(clap::Args)]
struct AuditArgs {
    /// GitHub user or org to audit
    owner: String,
    /// Only github is supported
    #[arg(long, default_value = "github")]
    host: String,
    /// Named credential profile to use for the API calls
    #[arg(long, default_value = "default")]
    profile: String,
    /// Folder that should hold a clone of every repo (default: current directory)
    #[arg(long)]
    path: Option<String>,
    /// Comma-separated checks to run (clone,website,description,branch,dependabot,automerge,ci,immutable,tests,migrations,pinned,compat,dependabot-ignore,kit-drift,stale-own,own-major,changelog,assets,dependabot-prs,social,catalog)
    #[arg(long)]
    only: Option<String>,
    /// Comma-separated checks to skip
    #[arg(long)]
    skip: Option<String>,
    /// Approved dependabot-auto-merge.yml to compare against (automerge check is skipped without it)
    #[arg(long)]
    automerge_template: Option<String>,
    /// Approved stefanzweifel/changelog-updater-action commit, full SHA (changelog check is skipped without it)
    #[arg(long)]
    changelog_updater_sha: Option<String>,
    /// Product catalog (plugins.json) to cross-check against GitHub and Packagist (catalog check is skipped without it)
    #[arg(long)]
    catalog: Option<String>,
    /// Comma-separated vendor/package names the catalog check leaves out (e.g. an app published on Packagist)
    #[arg(long)]
    catalog_ignore: Option<String>,
    /// Only audit repos whose name contains this text
    #[arg(long)]
    filter: Option<String>,
    /// Comma-separated repo names to skip (exact name, case-insensitive)
    #[arg(long)]
    exclude: Option<String>,
    /// Also audit archived repos
    #[arg(long)]
    include_archived: bool,
    /// Also audit forks
    #[arg(long)]
    include_forks: bool,
    /// user or org (search used by the dependabot-prs check)
    #[arg(long, default_value = "user")]
    qualifier: String,
    /// Print the findings as JSON
    #[arg(long)]
    json: bool,
}

/// A command's outcome: Ok(false) is a handled failure (message already
/// printed), Err is an error message the caller prints (HandlesApiErrors).
type Outcome = Result<bool, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cli = match Cli::try_parse_from(expand_command(args)) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            // Like Symfony Console: usage errors exit 1, help/version exit 0.
            return ExitCode::from(u8::from(e.use_stderr()));
        }
    };
    let force_color = match (cli.ansi, cli.no_ansi) {
        (_, true) => Some(false),
        (true, _) => Some(true),
        _ => None,
    };
    let out = Out::new(force_color);
    let Some(command) = cli.command else {
        let _ = Cli::command().print_help();
        return ExitCode::SUCCESS;
    };
    match run(&out, command, !cli.no_interaction) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            out.error(&e);
            ExitCode::FAILURE
        }
    }
}

fn run(out: &Out, command: Command, interactive: bool) -> Outcome {
    match command {
        Command::Audit(args) => audit(out, *args),
        Command::Clone {
            target,
            host,
            profile,
            path,
        } => clone(out, &target, host.as_deref(), &profile, path.as_deref()),
        Command::Issues {
            target,
            host,
            profile,
            qualifier,
        } => issues(out, &target, host.as_deref(), &profile, &qualifier),
        Command::Pull { path } => pull(out, path.as_deref()),
        Command::SelfUpdate { check } => Ok(self_update(out, check)),
        Command::AuthBitbucketLogin { profile } => bitbucket_login(out, &profile, interactive),
        Command::AuthGithubLogin { device, profile } => {
            login(out, GitHost::Github, device, &profile, interactive)
        }
        Command::AuthGitlabLogin { device, profile } => {
            login(out, GitHost::Gitlab, device, &profile, interactive)
        }
        Command::AuthShow { verify } => auth_show(out, verify),
    }
}

/// Symfony-style command abbreviations: `repos a:sh`, `repos iss`, ...
fn expand_command(mut args: Vec<String>) -> Vec<String> {
    let Some(given) = args.get(1).filter(|a| !a.starts_with('-')).cloned() else {
        return args;
    };
    let names: Vec<String> = Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect();
    if names.contains(&given) {
        return args;
    }
    let parts: Vec<String> = given.to_lowercase().split(':').map(String::from).collect();
    let matches: Vec<&String> = names
        .iter()
        .filter(|name| {
            let segments: Vec<&str> = name.split(':').collect();
            segments.len() == parts.len()
                && segments
                    .iter()
                    .zip(&parts)
                    .all(|(s, p)| s.starts_with(p.as_str()))
        })
        .collect();
    if let [only] = matches[..] {
        args[1] = only.clone();
    }
    args
}

fn resolve_host(option: Option<&str>, target: Option<&str>) -> Result<GitHost, String> {
    if let Some(option) = option.filter(|o| php_truthy(o)) {
        return GitHost::from_value(&option.to_lowercase())
            .ok_or_else(|| format!("Unknown host '{option}'. Use github, gitlab, or bitbucket."));
    }
    if let Some(host) = target
        .and_then(parse_remote)
        .and_then(|(host, _, _)| GitHost::from_remote_domain(&host))
    {
        return Ok(host);
    }
    Err("Could not determine the git host. Pass --host=github|gitlab|bitbucket.".into())
}

/// A git remote URL as (host, owner, repo): `git@host:owner/repo(.git)`,
/// `ssh://git@host[:port]/owner/repo(.git)`, `https://[user@]host/owner/repo(.git)`.
fn parse_remote(url: &str) -> Option<(String, String, String)> {
    use std::sync::LazyLock;
    static SCP: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
        regex_lite::Regex::new(r"^(?:ssh://)?[^@/]+@([^/:]+):([^/]+)/(.+?)(?:\.git)?/?$").unwrap()
    });
    static URL: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
        regex_lite::Regex::new(
            r"^(?:ssh|https?)://(?:[^@/]+@)?([^/:]+)(?::\d+)?/([^/]+)/(.+?)(?:\.git)?/?$",
        )
        .unwrap()
    });
    let url = php_trim(url);
    let caps = SCP.captures(url).or_else(|| URL.captures(url))?;
    Some((caps[1].into(), caps[2].into(), caps[3].into()))
}

/// The argument (or the current directory) as a real path when it exists.
fn resolve_path(argument: Option<&str>) -> String {
    let path = match argument.filter(|a| !a.is_empty()) {
        Some(a) => a.to_string(),
        None => std::env::current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    };
    match std::fs::canonicalize(&path) {
        Ok(real) => {
            let real = real.display().to_string();
            real.strip_prefix(r"\\?\")
                .map_or(real.clone(), str::to_string)
        }
        Err(_) => path,
    }
}

pub fn is_git_repo(path: &str) -> bool {
    std::path::Path::new(path).join(".git").is_dir()
}

/// Run git with its output captured (discarded), like Laravel's Process with a
/// 300s timeout; false when it fails or times out.
fn git(args: &[&str], cwd: Option<&str>) -> bool {
    let mut command = std::process::Command::new("git");
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn git_clone(url: &str, destination: &str) -> bool {
    git(&["clone", "--recurse-submodules", url, destination], None)
}

fn git_pull(path: &str) -> bool {
    git(&["pull", "--all", "--recurse-submodules"], Some(path))
}

/// `owner/repo` of a folder's origin remote.
fn origin_name(dir: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let (_, owner, repo) = parse_remote(String::from_utf8_lossy(&output.stdout).trim())?;
    Some(format!("{owner}/{repo}"))
}

fn clone(
    out: &Out,
    target: &str,
    host: Option<&str>,
    profile: &str,
    path: Option<&str>,
) -> Outcome {
    let destination = resolve_path(path);
    if target.contains('/') || target.contains(':') {
        let url = if target.contains("://") || target.starts_with("git@") {
            target.to_string()
        } else {
            let (owner, repo) = target.split_once('/').unwrap_or((target, ""));
            resolve_host(host, None)?.ssh_url(owner, repo)
        };
        out.task(&format!("Cloning {url}"), || git_clone(&url, &destination));
        return Ok(true);
    }

    let host = resolve_host(host, None)?;
    let client = auth::make(host, profile)?;
    let repos = client.list_repos(target).map_err(|e| e.message)?;
    if repos.is_empty() {
        out.warn(&format!(
            "No repositories found for {target} on {}.",
            host.label()
        ));
        return Ok(true);
    }
    for repo in repos {
        let path = format!("{destination}{}{}", std::path::MAIN_SEPARATOR, repo.name);
        out.task(&repo.full_name(), || {
            if is_git_repo(&path) {
                git_pull(&path)
            } else {
                git_clone(&repo.ssh_url, &path)
            }
        });
    }
    Ok(true)
}

fn pull(out: &Out, path: Option<&str>) -> Outcome {
    let root = resolve_path(path);
    let entries = std::fs::read_dir(&root)
        .map_err(|_| format!("The \"{root}\" directory does not exist."))?;
    let mut dirs: Vec<String> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir())
        .map(|e| e.path().display().to_string())
        .filter(|d| is_git_repo(d))
        .collect();
    dirs.sort();

    if dirs.is_empty() {
        out.warn(&format!("No git repositories found directly under {root}."));
        return Ok(true);
    }

    let mut failures = 0;
    for dir in &dirs {
        let label = origin_name(dir).unwrap_or_else(|| {
            std::path::Path::new(dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        if !out.task(&label, || git_pull(dir)) {
            failures += 1;
        }
    }
    out.info(&format!(
        "{} repos processed, {failures} failed.",
        dirs.len()
    ));
    Ok(failures == 0)
}

fn issues(out: &Out, target: &str, host: Option<&str>, profile: &str, qualifier: &str) -> Outcome {
    let host = resolve_host(host, Some(target))?;
    let client = auth::make(host, profile)?;
    let list: Vec<Issue> = if let Some((owner, repo)) = target.split_once('/') {
        client
            .list_open_issues(owner, repo)
            .map_err(|e| e.message)?
    } else if host == GitHost::Github {
        client
            .search_open_issues(target, qualifier)
            .map_err(|e| e.message)?
    } else {
        let mut all = Vec::new();
        for repo in client.list_repos(target).map_err(|e| e.message)? {
            all.extend(
                client
                    .list_open_issues(&repo.owner, &repo.name)
                    .map_err(|e| e.message)?,
            );
        }
        all
    };
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|i| {
            vec![
                i.repo.clone(),
                format!("#{}", i.number),
                i.title.chars().take(60).collect(),
                i.author.clone().unwrap_or_else(|| "-".into()),
                format_date(i.updated_at.as_deref()),
            ]
        })
        .collect();
    out.render_table(&["Repo", "#", "Title", "Author", "Updated"], &rows);
    Ok(true)
}

/// `Y-m-d H:i` of an ISO 8601 timestamp, in its own offset; `-` otherwise.
fn format_date(date: Option<&str>) -> String {
    let Some(date) = date.filter(|d| !d.is_empty()) else {
        return "-".into();
    };
    let b = date.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
    if digits(0..4)
        && b.get(4) == Some(&b'-')
        && digits(5..7)
        && b.get(7) == Some(&b'-')
        && digits(8..10)
        && matches!(b.get(10), Some(b'T' | b' '))
        && digits(11..13)
        && b.get(13) == Some(&b':')
        && digits(14..16)
    {
        return format!("{} {}", &date[..10], &date[11..16]);
    }
    if digits(0..4)
        && b.get(4) == Some(&b'-')
        && digits(5..7)
        && b.get(7) == Some(&b'-')
        && digits(8..10)
        && b.len() == 10
    {
        return format!("{date} 00:00");
    }
    "-".into()
}

fn split_list(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(|s| php_trim(s).to_string())
        .filter(|s| php_truthy(s))
        .collect()
}

fn selected_checks(only: Option<&str>, skip: Option<&str>) -> Result<Vec<String>, String> {
    let all: Vec<&str> = audit::CHECKS
        .iter()
        .copied()
        .chain(["dependabot-prs", "social", "catalog"])
        .collect();
    let (only, skip) = (split_list(only), split_list(skip));
    if let Some(unknown) = only
        .iter()
        .chain(&skip)
        .find(|c| !all.contains(&c.as_str()))
    {
        return Err(format!(
            "Unknown check '{unknown}'. Available: {}",
            all.join(", ")
        ));
    }
    let base: Vec<String> = if only.is_empty() {
        all.iter().map(|c| c.to_string()).collect()
    } else {
        only
    };
    Ok(base.into_iter().filter(|c| !skip.contains(c)).collect())
}

fn audit(out: &Out, a: AuditArgs) -> Outcome {
    if resolve_host(Some(&a.host), None)? != GitHost::Github {
        return Err("audit only supports --host=github.".into());
    }
    let client = auth::make(GitHost::Github, &a.profile)?;
    let checks = selected_checks(a.only.as_deref(), a.skip.as_deref())?;
    let all_repos = client.list_repos(&a.owner).map_err(|e| e.message)?;

    // Name filter + exclusion list; accepts a bare name or an owner/name.
    let filter = a.filter.clone().unwrap_or_default().to_lowercase();
    let excluded: Vec<String> = split_list(a.exclude.as_deref())
        .iter()
        .map(|e| e.to_lowercase())
        .collect();
    let matches = |name: &str| {
        let name = name.rsplit('/').next().unwrap_or(name).to_lowercase();
        (filter.is_empty() || name.contains(&filter)) && !excluded.contains(&name)
    };
    let repos: Vec<&Repo> = all_repos
        .iter()
        .filter(|r| {
            (a.include_archived || !r.archived) && (a.include_forks || !r.fork) && matches(&r.name)
        })
        .collect();

    let template = a.automerge_template.clone().filter(|t| !t.is_empty());
    if let Some(t) = &template
        && !std::path::Path::new(t).is_file()
    {
        return Err(format!("Template not found: {t}"));
    }
    let sha = a.changelog_updater_sha.clone().unwrap_or_default();
    if !sha.is_empty() && !audit::is_sha(&sha) {
        return Err(format!(
            "--changelog-updater-sha must be a full 40-character commit SHA, got: {sha}"
        ));
    }
    let catalog = a.catalog.clone().filter(|c| !c.is_empty());
    if let Some(c) = &catalog
        && !std::path::Path::new(c).is_file()
    {
        return Err(format!("Catalog not found: {c}"));
    }

    let runs = |check: &str| checks.iter().any(|c| c == check);
    let local_path = runs("clone").then(|| resolve_path(a.path.as_deref()));
    let template = template
        .map(|t| String::from_utf8_lossy(&std::fs::read(t).unwrap_or_default()).into_owned());
    let mut auditor = RepoAuditor::new(
        &client,
        checks.clone(),
        local_path,
        template,
        (!sha.is_empty()).then_some(sha),
    );

    let mut findings: Vec<Finding> = Vec::new();
    // stdout must stay pure JSON so the output can be piped.
    let mut progress = (!a.json).then(|| out.progress(repos.len()));
    for repo in &repos {
        match auditor.audit(repo) {
            Ok(found) => findings.extend(found),
            // Keep going: one unreachable repo shouldn't hide the rest of the report.
            Err(e) => findings.push(Finding::new(
                &repo.full_name(),
                "error",
                format!("Could not audit: {e}"),
            )),
        }
        if let Some(p) = progress.as_mut() {
            p.advance();
        }
    }
    if progress.is_some() {
        out.newline(2);
    }

    if runs("dependabot-prs") {
        for (repo, number, _, url) in client
            .failing_dependabot_pulls(&a.owner, &a.qualifier)
            .map_err(|e| e.message)?
        {
            if matches(&repo) {
                findings.push(Finding::new(
                    &repo,
                    "dependabot-prs",
                    format!("PR #{number} failing: {url}"),
                ));
            }
        }
    }

    if runs("social") {
        for name in client
            .repos_without_social_preview(&a.owner)
            .map_err(|e| e.message)?
        {
            if matches(&name) {
                findings.push(Finding::new(
                    &format!("{}/{name}", a.owner),
                    "social",
                    "Public repo without a custom social preview image",
                ));
            }
        }
    }

    if runs("catalog")
        && let Some(path) = &catalog
    {
        let entries: Value = serde_json::from_slice(&std::fs::read(path).unwrap_or_default())
            .ok()
            .filter(|v: &Value| v.is_object() || v.is_array())
            .ok_or_else(|| format!("Catalog is not valid JSON: {path}"))?;
        let ignored: Vec<String> = split_list(a.catalog_ignore.as_deref())
            .iter()
            .map(|e| e.to_lowercase())
            .collect();
        for finding in
            audit::audit_catalog(&entries, &all_repos, &a.owner, &mut audit::packagist_names)?
        {
            if matches(&finding.repo) && !ignored.contains(&finding.repo.to_lowercase()) {
                findings.push(finding);
            }
        }
    }

    report(out, &mut findings, repos.len(), a.json);
    Ok(findings.is_empty())
}

fn report(out: &Out, findings: &mut [Finding], repo_count: usize, as_json: bool) {
    if as_json {
        let list: Vec<Value> = findings
            .iter()
            .map(|f| json!({"repo": f.repo, "check": f.check, "message": f.message}))
            .collect();
        out.line(&php_json_pretty(&Value::Array(list)));
        return;
    }
    findings.sort_by(|a, b| (&a.check, &a.repo).cmp(&(&b.check, &b.repo)));
    let rows: Vec<Vec<String>> = findings
        .iter()
        .map(|f| vec![f.check.clone(), f.repo.clone(), f.message.clone()])
        .collect();
    out.render_table(&["Check", "Repo", "Problem"], &rows);

    let mut by_check: Vec<(String, usize)> = Vec::new();
    for f in findings.iter() {
        match by_check.iter_mut().find(|(c, _)| *c == f.check) {
            Some((_, n)) => *n += 1,
            None => by_check.push((f.check.clone(), 1)),
        }
    }
    let summary = if by_check.is_empty() {
        "no problems".to_string()
    } else {
        by_check
            .iter()
            .map(|(c, n)| format!("{c}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.info(&format!("Audited {repo_count} repos — {summary}."));
}

fn auth_show(out: &Out, verify: bool) -> Outcome {
    let credentials = auth::load();
    let mut rows = Vec::new();
    for host in GitHost::ALL {
        let profiles = credentials
            .as_ref()
            .map(|c| c.profiles_for(host))
            .unwrap_or_default();
        if profiles.is_empty() {
            rows.push(vec![
                host.label().into(),
                "-".into(),
                "<fg=gray>not authenticated</>".into(),
                "-".into(),
            ]);
            continue;
        }
        for (profile, data) in profiles {
            let username = data
                .get("username")
                .filter(|v| !v.is_null())
                .map_or("-".into(), text);
            let (status, account) = if !verify {
                ("<fg=green>authenticated</>".to_string(), username)
            } else {
                match auth::make(host, &profile)
                    .map_err(|_| "request failed".to_string())
                    .and_then(|c| c.current_username().map_err(|e| e.message))
                {
                    Ok(name) => ("<fg=green>valid</>".into(), name),
                    Err(message) => (format!("<fg=red>invalid ({message})</>"), username),
                }
            };
            rows.push(vec![host.label().into(), profile, status, account]);
        }
    }
    out.render_table(&["Host", "Profile", "Status", "Account"], &rows);
    out.two_column("Config Path", &auth::config_path().display().to_string());
    Ok(true)
}

/// Ask until something is given; Err("Required.") without a terminal answer.
fn prompt(label: &str, secret: bool, interactive: bool) -> Result<String, String> {
    if !interactive {
        return Err("Required.".into());
    }
    loop {
        let answer = if secret && std::io::stdin().is_terminal() {
            rpassword::prompt_password(format!("  {label}: ")).map_err(|_| "Required.")?
        } else {
            print!("  {label}: ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            if std::io::stdin()
                .lock()
                .read_line(&mut line)
                .map_err(|_| "Required.")?
                == 0
            {
                return Err("Required.".into());
            }
            line
        };
        let answer = answer.trim().to_string();
        if !answer.is_empty() {
            return Ok(answer);
        }
        println!("  Required.");
    }
}

fn profile_or_default(profile: &str) -> &str {
    if php_truthy(profile) {
        profile
    } else {
        auth::DEFAULT_PROFILE
    }
}

fn authenticated(out: &Out, username: &str, profile: &str) {
    out.info(&format!(
        "Authenticated as {username} (profile '{profile}'). Saved to {}",
        auth::config_path().display()
    ));
}

fn login(out: &Out, host: GitHost, device: bool, profile: &str, interactive: bool) -> Outcome {
    let profile = profile_or_default(profile);
    let failed = |e: String| {
        out.error(&format!(
            "Could not authenticate with {}: {e}",
            host.label()
        ));
        Ok(false)
    };

    if !device {
        let token = prompt(
            &format!("{} personal access token", host.label()),
            true,
            interactive,
        )?;
        let username = match Api::new(host, &token).current_username() {
            Ok(u) => u,
            Err(e) => return failed(e.message),
        };
        auth::save_host(host, &[("token", token)], profile)?;
        authenticated(out, &username, profile);
        return Ok(true);
    }

    let flow = DeviceAuth::for_host(host).expect("device flow host");
    let result = (|| -> Result<(Value, String), String> {
        let device = flow.request_device_code()?;
        let field = |k: &str| get(&device, k).map(text).unwrap_or_default();
        out.info(&format!(
            "Open {} and enter code: {}",
            field("verification_uri"),
            field("user_code")
        ));
        let interval = get(&device, "interval").map_or(0, int);
        let token = flow.poll_for_token(&field("device_code"), interval)?;
        let access = get(&token, "access_token").map(text).unwrap_or_default();
        let username = Api::new(host, &access)
            .current_username()
            .map_err(|e| e.message)?;
        Ok((token, username))
    })();
    let (token, username) = match result {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    auth::save_host(
        host,
        &[
            (
                "token",
                get(&token, "access_token").map(text).unwrap_or_default(),
            ),
            (
                "refresh_token",
                get(&token, "refresh_token").map(text).unwrap_or_default(),
            ),
            ("expires_at", auth::expires_at(&token)),
        ],
        profile,
    )?;
    authenticated(out, &username, profile);
    Ok(true)
}

fn bitbucket_login(out: &Out, profile: &str, interactive: bool) -> Outcome {
    let profile = profile_or_default(profile);
    let username = prompt("Bitbucket account email", false, interactive)?;
    let password = prompt("Bitbucket API token", true, interactive)?;
    let display = match Api::bitbucket(&username, &password).current_username() {
        Ok(d) => d,
        Err(e) => {
            out.error(&format!(
                "Could not authenticate with Bitbucket: {}",
                e.message
            ));
            return Ok(false);
        }
    };
    auth::save_host(
        GitHost::Bitbucket,
        &[("username", username), ("app_password", password)],
        profile,
    )?;
    authenticated(out, &display, profile);
    Ok(true)
}

fn self_update(out: &Out, check: bool) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    out.info(&format!("Current version: <comment>{current}</comment>"));

    let releases = match self_update::backends::github::Update::configure()
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name("repos")
        .current_version(current)
        .build()
        .and_then(|u| u.get_latest_release())
    {
        Ok(r) => r,
        Err(e) => {
            out.error(&format!("Failed to fetch latest release from GitHub: {e}"));
            return false;
        }
    };
    let Some(release) = releases.latest() else {
        out.error("Invalid release data from GitHub.");
        return false;
    };
    let latest = release.version().trim_start_matches('v').to_string();

    if !self_update::version::bump_is_greater(current, &latest).unwrap_or(false) {
        out.info("You are already using the latest version.");
        return true;
    }
    out.info(&format!(
        "A new version is available: <comment>{latest}</comment>"
    ));
    if check {
        return true;
    }

    let target = self_update::get_target();
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let asset_name = format!("{REPO_NAME}-{latest}-{target}.{ext}");
    let Some(asset) = release.assets().iter().find(|a| a.name() == asset_name) else {
        out.error(&format!(
            "Release asset {asset_name} not found in the latest release."
        ));
        return false;
    };

    let tmp = std::env::temp_dir().join(format!("repos_{}", std::process::id()));
    let archive = tmp.join(&asset_name);
    let bin = format!("repos{}", std::env::consts::EXE_SUFFIX);
    let mut error = None;
    let downloaded = out.task("Downloading update", || {
        let result = std::fs::create_dir_all(&tmp)
            .and_then(|_| std::fs::File::create(&archive))
            .map_err(|e| e.to_string())
            .and_then(|mut file| {
                self_update::Download::from_url(asset.download_url())
                    .request_header("Accept", "application/octet-stream")
                    .download_to(&mut file)
                    .map_err(|e| format!("Failed to download the update: {e}"))
            });
        result.map_err(|e| error = Some(e)).is_ok()
    });
    let replaced = downloaded
        && out.task("Replacing binary", || {
            let result = self_update::Extract::from_source(&archive)
                .extract_file(&tmp, &bin)
                .map_err(|e| format!("Failed to extract the update: {e}"))
                .and_then(|_| {
                    self_replace::self_replace(tmp.join(&bin))
                        .map_err(|e| format!("Failed to replace the binary: {e}"))
                });
            result.map_err(|e| error = Some(e)).is_ok()
        });
    let _ = std::fs::remove_dir_all(&tmp);

    if !replaced {
        out.error(&error.unwrap_or_default());
        return false;
    }
    println!();
    out.info(&format!(
        "Successfully updated to <comment>{latest}</comment>."
    ));
    true
}

/// PHP's trim(): spaces, tabs, newlines, NUL and vertical tab.
pub fn php_trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// PHP's `(int)` cast of a string: leading integer, or 0.
pub fn php_int(s: &str) -> i64 {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map_or(s.len(), |(i, _)| i);
    s[..end].parse().unwrap_or(0)
}

/// PHP truthiness of a string: "" and "0" are falsy.
pub fn php_truthy(s: &str) -> bool {
    !matches!(s, "" | "0")
}

/// PHP truthiness of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => php_truthy(s),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `(int)` cast of a decoded JSON value.
pub fn int(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Value::String(s) => php_int(s),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

/// `$value['key'] ?? null`: missing and null are the same thing.
pub fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|v| !v.is_null())
}

/// `foreach ((array) $value as $key => $item)`.
pub fn entries(value: &Value) -> Vec<(String, &Value)> {
    match value {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        Value::Null => vec![],
        other => vec![("0".into(), other)],
    }
}

/// `array_values((array) $value)`.
pub fn values(value: &Value) -> Vec<Value> {
    entries(value).into_iter().map(|(_, v)| v.clone()).collect()
}

/// A scalar the way PHP's `(string)` cast prints it.
pub fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "1".into(),
        Value::Bool(false) | Value::Null => String::new(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => (f as i64).to_string(),
            _ => n.to_string(),
        },
        Value::Array(_) | Value::Object(_) => "Array".into(),
    }
}

/// What PHP's json_decode/json_encode round trip does to a map: an empty one
/// becomes a list.
fn php_normalize(value: &Value) -> Value {
    match value {
        Value::Object(m) if m.is_empty() => Value::Array(vec![]),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), php_normalize(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(php_normalize).collect()),
        other => other.clone(),
    }
}

/// `json_encode($v, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)`: 4-space
/// indent, non-ASCII as `\uXXXX`.
pub fn php_json_pretty(value: &Value) -> String {
    use serde::Serialize;
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    php_normalize(value)
        .serialize(&mut ser)
        .expect("JSON values always serialize");
    let mut s = String::with_capacity(buf.len());
    for c in String::from_utf8(buf)
        .expect("serde_json writes UTF-8")
        .chars()
    {
        if c.is_ascii() {
            s.push(c);
        } else {
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                s.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_remotes() {
        let parts = |u: &str| parse_remote(u).map(|(h, o, r)| format!("{h} {o} {r}"));
        assert_eq!(
            parts("git@github.com:acme/widgets.git").unwrap(),
            "github.com acme widgets"
        );
        assert_eq!(
            parts("https://gitlab.com/acme/widgets").unwrap(),
            "gitlab.com acme widgets"
        );
        assert_eq!(
            parts("ssh://git@bitbucket.org:22/acme/widgets.git").unwrap(),
            "bitbucket.org 22 acme/widgets"
        );
        assert_eq!(parts("acme/widgets"), None);
    }

    #[test]
    fn resolves_hosts_like_the_php_version() {
        assert_eq!(resolve_host(Some("GitLab"), None).unwrap(), GitHost::Gitlab);
        assert_eq!(
            resolve_host(Some("svn"), None).unwrap_err(),
            "Unknown host 'svn'. Use github, gitlab, or bitbucket."
        );
        assert_eq!(
            resolve_host(None, Some("https://bitbucket.org/a/b")).unwrap(),
            GitHost::Bitbucket
        );
        assert!(resolve_host(None, Some("acme/widgets")).is_err());
    }

    #[test]
    fn selects_checks() {
        assert_eq!(
            selected_checks(Some("ci, social"), Some("social")).unwrap(),
            ["ci"]
        );
        assert_eq!(selected_checks(None, None).unwrap().len(), 21);
        assert!(
            selected_checks(Some("spelling"), None)
                .unwrap_err()
                .starts_with("Unknown check 'spelling'. Available: clone, website")
        );
    }

    #[test]
    fn formats_dates_like_php() {
        assert_eq!(
            format_date(Some("2024-01-02T03:04:05Z")),
            "2024-01-02 03:04"
        );
        assert_eq!(
            format_date(Some("2024-01-02T03:04:05.123+00:00")),
            "2024-01-02 03:04"
        );
        assert_eq!(format_date(None), "-");
    }

    #[test]
    fn encodes_json_like_php() {
        let v = json!([{"repo": "a/b", "message": "x → y"}]);
        assert_eq!(
            php_json_pretty(&v),
            "[\n    {\n        \"repo\": \"a/b\",\n        \"message\": \"x \\u2192 y\"\n    }\n]"
        );
        assert_eq!(php_json_pretty(&json!([])), "[]");
    }
}
