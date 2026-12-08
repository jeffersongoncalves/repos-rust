//! `repos audit`: per-repository hygiene checks and the product catalog check.

use crate::api::{Api, ApiResult, Repo};
use crate::{get, text};
use regex_lite::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

pub const CHECKS: [&str; 18] = [
    "clone",
    "website",
    "description",
    "branch",
    "dependabot",
    "automerge",
    "ci",
    "immutable",
    "tests",
    "migrations",
    "pinned",
    "compat",
    "dependabot-ignore",
    "kit-drift",
    "stale-own",
    "own-major",
    "changelog",
    "assets",
];

/// Files every starter kit keeps identical to its FilaKit base: infra and
/// framework config, not the kit's own features.
pub const KIT_SHARED_FILES: [&str; 25] = [
    ".editorconfig",
    ".gitattributes",
    ".github/FUNDING.yml",
    ".github/workflows/assets.yml",
    ".github/workflows/auto-assign.yml",
    ".github/workflows/auto-release-filament.yml",
    ".github/workflows/dependabot-auto-merge.yml",
    ".github/workflows/fix-php-code-style-issues.yml",
    ".github/workflows/phpstan.yml",
    ".github/workflows/tests.yml",
    ".github/workflows/update-changelog.yml",
    "artisan",
    "install.php",
    "phpstan.neon.dist",
    "phpunit.xml",
    "config/blade-icons.php",
    "config/cache.php",
    "config/database.php",
    "config/filesystems.php",
    "config/logging.php",
    "config/mail.php",
    "config/queue.php",
    "config/security-headers.php",
    "config/services.php",
    "config/session.php",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub repo: String,
    pub check: String,
    pub message: String,
}

impl Finding {
    pub fn new(repo: &str, check: &str, message: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            check: check.into(),
            message: message.into(),
        }
    }
}

type Tree = Map<String, Value>;
type Versions = Box<dyn Fn(&str) -> Vec<String>>;

/// Released versions of a package on Packagist (empty when unreachable).
pub fn packagist_versions(package: &str) -> Vec<String> {
    let url = crate::api::resolve(&format!("https://repo.packagist.org/p2/{package}.json"));
    let Ok(mut response) = ureq::get(&url).call() else {
        return vec![];
    };
    let data: Value = response
        .body_mut()
        .with_config()
        .limit(256 * 1024 * 1024)
        .read_json()
        .unwrap_or(Value::Null);
    data.pointer("/packages")
        .and_then(|p| p.get(package))
        .map(crate::values)
        .unwrap_or_default()
        .iter()
        .map(|v| get(v, "version").map(text).unwrap_or_default())
        .collect()
}

pub struct RepoAuditor<'a> {
    client: &'a Api,
    checks: Vec<String>,
    local_path: Option<String>,
    automerge_template: Option<String>,
    changelog_sha: Option<String>,
    released: Versions,
    versions: HashMap<String, Vec<String>>,
    base_trees: HashMap<String, Tree>,
}

impl<'a> RepoAuditor<'a> {
    pub fn new(
        client: &'a Api,
        checks: Vec<String>,
        local_path: Option<String>,
        automerge_template: Option<String>,
        changelog_sha: Option<String>,
    ) -> Self {
        Self {
            client,
            checks,
            local_path,
            automerge_template,
            changelog_sha,
            released: Box::new(packagist_versions),
            versions: HashMap::new(),
            base_trees: HashMap::new(),
        }
    }

    fn runs(&self, check: &str) -> bool {
        self.checks.iter().any(|c| c == check)
    }

    fn versions_of(&mut self, package: &str) -> Vec<String> {
        if !self.versions.contains_key(package) {
            let found = (self.released)(package);
            self.versions.insert(package.to_string(), found);
        }
        self.versions[package].clone()
    }

    pub fn audit(&mut self, repo: &Repo) -> ApiResult<Vec<Finding>> {
        let client = self.client;
        let (owner, name) = (repo.owner.as_str(), repo.name.as_str());
        let mut findings = Vec::new();
        let full = repo.full_name();
        let mut add =
            |check: &str, message: String| findings.push(Finding::new(&full, check, message));

        if self.runs("clone")
            && let Some(path) = &self.local_path
            && !crate::is_git_repo(&format!("{path}{}{name}", std::path::MAIN_SEPARATOR))
        {
            add("clone", format!("No local clone in {path}"));
        }

        if self.runs("website")
            && let Some(homepage) = &repo.homepage
            && homepage.to_lowercase().contains("packagist.org")
        {
            add(
                "website",
                format!("Website points to Packagist ({homepage})"),
            );
        }

        if self.runs("description")
            && crate::php_trim(repo.description.as_deref().unwrap_or("")).is_empty()
        {
            add("description", "Empty description".into());
        }

        let mut branches: Option<Vec<String>> = None;
        let mut composers: HashMap<Option<String>, Option<String>> = HashMap::new();
        let mut dependabot: Option<Option<String>> = None;
        let mut tree: Option<Tree> = None;

        macro_rules! version_branches {
            () => {{
                if branches.is_none() {
                    branches = Some(client.list_branches(owner, name)?);
                }
                branches
                    .as_ref()
                    .unwrap()
                    .iter()
                    .filter(|b| is_version_branch(b))
                    .cloned()
                    .collect::<Vec<_>>()
            }};
        }
        macro_rules! composer_at {
            ($ref:expr) => {{
                let key: Option<String> = $ref;
                if !composers.contains_key(&key) {
                    let content =
                        client.file_content(owner, name, "composer.json", key.as_deref())?;
                    composers.insert(key.clone(), content);
                }
                composers[&key].clone()
            }};
        }
        macro_rules! dependabot_yml {
            () => {{
                if dependabot.is_none() {
                    dependabot =
                        Some(client.file_content(owner, name, ".github/dependabot.yml", None)?);
                }
                dependabot.clone().unwrap()
            }};
        }
        macro_rules! tree_of {
            () => {{
                if tree.is_none() {
                    tree = Some(client.tree_shas(owner, name)?);
                }
                tree.clone().unwrap()
            }};
        }

        if self.runs("branch") {
            let list = client.list_branches(owner, name)?;
            let expected = expected_default_branch(&list);
            branches = Some(list);
            if let Some(default) = &repo.default_branch
                && *default != expected
            {
                add(
                    "branch",
                    format!("Default branch is {default}, expected {expected}"),
                );
            }
        }

        if self.runs("dependabot") && dependabot_yml!().is_none() {
            add("dependabot", "Missing .github/dependabot.yml".into());
        }

        if self.runs("automerge")
            && let Some(template) = &self.automerge_template
            && let Some(automerge) = client.file_content(
                owner,
                name,
                ".github/workflows/dependabot-auto-merge.yml",
                None,
            )?
            && !same_content(&automerge, template)
        {
            add(
                "automerge",
                "dependabot-auto-merge.yml differs from the approved template".into(),
            );
        }

        if self.runs("ci")
            && let Some(branch) = &repo.default_branch
        {
            for (run, url) in client.failed_head_runs(owner, name, branch)? {
                add(
                    "ci",
                    format!("{run} failed on the {branch} HEAD commit: {url}"),
                );
            }
        }

        if self.runs("immutable")
            && !repo.archived
            && client.immutable_releases_enabled(owner, name)? == Some(false)
        {
            add("immutable", "Release immutability is disabled".into());
        }

        if self.runs("tests") {
            let missing = self.missing_tests(repo)?;
            if !missing.is_empty() {
                add(
                    "tests",
                    format!("PHP repo without {}", missing.join(" and ")),
                );
            }
        }

        if self.runs("migrations") {
            let unregistered = self.unregistered_migration_stubs(repo)?;
            if !unregistered.is_empty() {
                add(
                    "migrations",
                    format!(
                        "{} migration stub(s) missing from hasMigrations(): {}",
                        unregistered.len(),
                        unregistered.join(", ")
                    ),
                );
            }
        }

        if self.runs("pinned")
            && let Some(composer) = composer_at!(None)
        {
            let pinned = pinned_constraints(&composer);
            if !pinned.is_empty() {
                add(
                    "pinned",
                    format!("composer.json pins exact versions: {}", pinned.join(", ")),
                );
            }
        }

        if self.runs("compat") || self.runs("dependabot-ignore") {
            // N.x branch => (Filament package, major) from that branch's composer.json.
            let mut filament = Vec::new();
            for branch in version_branches!() {
                let composer = composer_at!(Some(branch.clone())).unwrap_or_default();
                if let Some(requirement) = filament_requirement(&composer) {
                    filament.push((branch, requirement));
                }
            }

            if !filament.is_empty() && self.runs("compat") {
                let readme = client
                    .file_content(owner, name, "README.md", None)?
                    .unwrap_or_default();
                for problem in compat_problems(&readme, &filament) {
                    add("compat", problem);
                }
            }

            if !filament.is_empty()
                && self.runs("dependabot-ignore")
                && let Some(yml) = dependabot_yml!()
            {
                for problem in dependabot_ignore_problems(&yml, &filament) {
                    add("dependabot-ignore", problem);
                }
            }
        }

        if (self.runs("kit-drift") || self.runs("stale-own"))
            && let Some(base) = kit_base(name)
        {
            let kit = tree_of!();
            // Every kit is a Laravel app with FilaKit's install.php.
            if kit.contains_key("artisan") && kit.contains_key("install.php") {
                if self.runs("kit-drift") {
                    if !self.base_trees.contains_key(base) {
                        let base_tree = client.tree_shas(owner, base)?;
                        self.base_trees.insert(base.to_string(), base_tree);
                    }
                    let drift = kit_drift(&kit, &self.base_trees[base]);
                    if !drift.is_empty() {
                        add(
                            "kit-drift",
                            format!("differs from {base}: {}", drift.join(", ")),
                        );
                    }
                }

                if self.runs("stale-own") && kit.contains_key("composer.lock") {
                    let lock = client
                        .file_content(owner, name, "composer.lock", None)?
                        .unwrap_or_default();
                    let behind = stale_own_packages(&lock, owner, &mut |p| self.versions_of(p));
                    if !behind.is_empty() {
                        add(
                            "stale-own",
                            format!(
                                "composer.lock is behind your own releases: {}",
                                behind.join(", ")
                            ),
                        );
                    }
                }
            }
        }

        if self.runs("own-major") {
            let version = version_branches!();
            let refs: Vec<Option<String>> = if version.is_empty() {
                vec![None]
            } else {
                version.into_iter().map(Some).collect()
            };
            for branch in refs {
                let Some(composer) = composer_at!(branch.clone()) else {
                    continue;
                };
                let behind = own_major_problems(&composer, owner, &mut |p| self.versions_of(p));
                if !behind.is_empty() {
                    let prefix = branch.map_or(String::new(), |b| format!("{b}: "));
                    add(
                        "own-major",
                        format!(
                            "{prefix}requires an older major of your own packages: {}",
                            behind.join(", ")
                        ),
                    );
                }
            }
        }

        if self.runs("changelog")
            && let Some(sha) = self.changelog_sha.clone()
        {
            // A release runs the workflow of its tag's commit: every tagged branch counts.
            let mut refs: Vec<Option<String>> = vec![repo.default_branch.clone()];
            for branch in version_branches!() {
                if !refs.contains(&Some(branch.clone())) {
                    refs.push(Some(branch));
                }
            }
            for branch in refs {
                let workflow = client
                    .file_content(
                        owner,
                        name,
                        ".github/workflows/update-changelog.yml",
                        branch.as_deref(),
                    )?
                    .unwrap_or_default();
                for problem in changelog_pin_problems(&workflow, &sha) {
                    let label = branch.clone().unwrap_or_else(|| "default branch".into());
                    add("changelog", format!("{label}: {problem}"));
                }
            }
        }

        if self.runs("assets") && lacks_assets_workflow(&tree_of!()) {
            add(
                "assets",
                "Commits public/vendor/livewire without .github/workflows/assets.yml".into(),
            );
        }

        Ok(findings)
    }

    /// What a PHP repo (composer.json at the root) lacks: a tests/ folder and
    /// a workflow whose file name mentions "test".
    fn missing_tests(&self, repo: &Repo) -> ApiResult<Vec<&'static str>> {
        let root = self.client.list_directory(&repo.owner, &repo.name, "")?;
        if !root.iter().any(|f| f == "composer.json") {
            return Ok(vec![]);
        }
        let mut missing = Vec::new();
        if !root.iter().any(|f| f == "tests") {
            missing.push("a tests/ folder");
        }
        let workflows = self
            .client
            .list_directory(&repo.owner, &repo.name, ".github/workflows")?;
        if !workflows.iter().any(|f| f.to_lowercase().contains("test")) {
            missing.push("a tests workflow");
        }
        Ok(missing)
    }

    /// database/migrations/*.php.stub files the service provider(s) in src/
    /// don't register.
    fn unregistered_migration_stubs(&self, repo: &Repo) -> ApiResult<Vec<String>> {
        let (owner, name) = (&repo.owner, &repo.name);
        let stubs: Vec<String> = self
            .client
            .list_directory(owner, name, "database/migrations")?
            .into_iter()
            .filter(|f| f.ends_with(".php.stub"))
            .collect();
        if stubs.is_empty() {
            return Ok(vec![]);
        }
        let mut sources = Vec::new();
        for file in self.client.list_directory(owner, name, "src")? {
            if file.ends_with("ServiceProvider.php") {
                sources.push(
                    self.client
                        .file_content(owner, name, &format!("src/{file}"), None)?
                        .unwrap_or_default(),
                );
            }
        }
        Ok(unregistered_migrations(&stubs, &sources.join("\n")))
    }
}

fn is_version_branch(branch: &str) -> bool {
    branch
        .strip_suffix(".x")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

static STABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)$").unwrap());

/// Whether a repo commits Livewire's published assets with no assets.yml to
/// catch them going stale.
pub fn lacks_assets_workflow(tree: &Tree) -> bool {
    !tree.contains_key(".github/workflows/assets.yml")
        && tree
            .keys()
            .any(|p| p.starts_with("public/vendor/livewire/"))
}

/// `data_get($yaml, 'jobs.*.steps.*.uses')`.
fn uses_refs(doc: &yaml_rust2::Yaml) -> Vec<String> {
    use yaml_rust2::Yaml;
    let children = |y: &Yaml| -> Vec<Yaml> {
        match y {
            Yaml::Hash(h) => h.values().cloned().collect(),
            Yaml::Array(a) => a.clone(),
            _ => vec![],
        }
    };
    let key = |y: &Yaml, k: &str| -> Option<Yaml> {
        match y {
            Yaml::Hash(h) => h.get(&Yaml::String(k.into())).cloned(),
            _ => None,
        }
    };
    let Some(jobs) = key(doc, "jobs") else {
        return vec![];
    };
    children(&jobs)
        .iter()
        .filter_map(|job| key(job, "steps"))
        .flat_map(|steps| children(&steps))
        .filter_map(|step| key(&step, "uses"))
        .filter_map(|uses| uses.as_str().map(str::to_string))
        .collect()
}

/// The changelog-updater-action references of update-changelog.yml that
/// aren't the approved commit: another SHA, or a floating tag/branch.
pub fn changelog_pin_problems(workflow: &str, approved: &str) -> Vec<String> {
    let docs = match yaml_rust2::YamlLoader::load_from_str(workflow) {
        Ok(docs) => docs,
        Err(e) => return vec![format!("update-changelog.yml is not valid YAML: {e}")],
    };
    let mut refs: Vec<String> = Vec::new();
    for uses in docs.first().map(uses_refs).unwrap_or_default() {
        let uses = crate::php_trim(&uses);
        if let Some((action, reference)) = uses.split_once('@')
            && action.eq_ignore_ascii_case("stefanzweifel/changelog-updater-action")
            && !reference.is_empty()
            && !refs.iter().any(|r| r == reference)
        {
            refs.push(reference.to_string());
        }
    }
    let expected: String = approved.chars().take(7).collect();
    refs.iter()
        .filter_map(|r| {
            if !is_sha(r) {
                Some(format!(
                    "update-changelog.yml uses the floating changelog-updater-action@{r} (expected {expected})"
                ))
            } else if !r.eq_ignore_ascii_case(approved) {
                Some(format!(
                    "update-changelog.yml pins changelog-updater-action {} (expected {expected})",
                    &r[..7]
                ))
            } else {
                None
            }
        })
        .collect()
}

pub fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn require(composer: &str, section: &str) -> Vec<(String, Value)> {
    serde_json::from_str::<Value>(composer)
        .ok()
        .and_then(|v| v.get(section).cloned())
        .map(|r| match r {
            Value::Object(m) => m.into_iter().collect(),
            Value::Array(a) => a
                .into_iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v))
                .collect(),
            Value::Null => vec![],
            other => vec![("0".into(), other)],
        })
        .unwrap_or_default()
}

/// The owner's Filament-agnostic requirements (vendor/* except
/// vendor/filament-*) whose constraint doesn't allow the newest major.
pub fn own_major_problems(
    composer: &str,
    owner: &str,
    released: &mut dyn FnMut(&str) -> Vec<String>,
) -> Vec<String> {
    let prefix = format!("{}/", owner.to_lowercase());
    let split = Regex::new(r"\s*\|\|?\s*").unwrap();
    let mut problems = Vec::new();
    for (package, constraint) in require(composer, "require") {
        let name = package.to_lowercase();
        let Some(constraint) = constraint.as_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || name.starts_with(&format!("{prefix}filament-")) {
            continue;
        }
        let Some(latest) = released(&package)
            .iter()
            .filter_map(|v| STABLE.captures(v).and_then(|c| c[1].parse::<u64>().ok()))
            .max()
        else {
            continue;
        };
        let allowed = Regex::new(&format!(r"^[\^~]?v?{latest}(\.\d+|\.\*)*$")).unwrap();
        if !split
            .split(crate::php_trim(constraint))
            .any(|part| allowed.is_match(part))
        {
            problems.push(format!("{package} {constraint} (latest {latest}.x)"));
        }
    }
    problems
}

/// The FilaKit base of a starter kit, by name; None for the bases themselves
/// and anything not named like a kit.
pub fn kit_base(name: &str) -> Option<&'static str> {
    static BASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^filakit(v\d+)?$").unwrap());
    static KIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(kit|theme)(v(\d+))?$").unwrap());
    if BASE.is_match(name) {
        return None;
    }
    let caps = KIT.captures(name)?;
    Some(match caps.get(3).map(|m| m.as_str()) {
        Some("4") => "filakitv4",
        Some("5") => "filakitv5",
        _ => "filakit",
    })
}

fn version_tuple(v: &str) -> (u64, u64, u64) {
    STABLE
        .captures(v)
        .map(|c| {
            (
                c[1].parse().unwrap_or(0),
                c[2].parse().unwrap_or(0),
                c[3].parse().unwrap_or(0),
            )
        })
        .unwrap_or_default()
}

/// The owner's packages locked below their newest stable release of the same
/// major.
pub fn stale_own_packages(
    lock: &str,
    owner: &str,
    released: &mut dyn FnMut(&str) -> Vec<String>,
) -> Vec<String> {
    let mut packages = require(lock, "packages");
    packages.extend(require(lock, "packages-dev"));
    let prefix = format!("{}/", owner.to_lowercase());
    let mut behind = Vec::new();
    for (_, package) in packages {
        let name = get(&package, "name").map(text).unwrap_or_default();
        let locked = get(&package, "version").map(text).unwrap_or_default();
        if !name.to_lowercase().starts_with(&prefix) || !STABLE.is_match(&locked) {
            continue;
        }
        let major = version_tuple(&locked).0;
        let mut newest = locked.clone();
        for version in released(&name) {
            if STABLE.is_match(&version)
                && version_tuple(&version).0 == major
                && version_tuple(&version) > version_tuple(&newest)
            {
                newest = version;
            }
        }
        if newest != locked {
            behind.push(format!("{name} {locked} → {newest}"));
        }
    }
    behind
}

/// Shared files whose blob differs from the base's ("(missing)" when the kit
/// lacks one the base has).
pub fn kit_drift(kit: &Tree, base: &Tree) -> Vec<String> {
    KIT_SHARED_FILES
        .iter()
        .filter(|f| base.contains_key(**f) && kit.get(**f) != base.get(**f))
        .map(|f| {
            if kit.contains_key(*f) {
                f.to_string()
            } else {
                format!("{f} (missing)")
            }
        })
        .collect()
}

/// The Filament package a branch's composer.json requires (filament/filament
/// first, else any filament/*) and the major of its constraint.
pub fn filament_requirement(composer: &str) -> Option<(String, u64)> {
    let mut names: Vec<(String, Value)> = require(composer, "require")
        .into_iter()
        .filter(|(n, _)| n.starts_with("filament/"))
        .collect();
    names.sort_by_key(|(n, _)| n != "filament/filament");
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    names.into_iter().find_map(|(name, constraint)| {
        let major = DIGITS.find(constraint.as_str()?)?.as_str().parse().ok()?;
        Some((name, major))
    })
}

/// `(?<![\d.])N(\.x|\.\d+)?(?![\d.])`: the major appears as a version.
fn mentions_major(row: &str, major: u64) -> bool {
    let needle = major.to_string();
    let bytes = row.as_bytes();
    let boundary = |b: Option<&u8>| b.is_none_or(|b| !(b.is_ascii_digit() || *b == b'.'));
    row.match_indices(&needle).any(|(i, _)| {
        if i > 0 && !boundary(bytes.get(i - 1)) {
            return false;
        }
        let rest = &row[i + needle.len()..];
        let rb = rest.as_bytes();
        if boundary(rb.first()) {
            return true;
        }
        if rest.starts_with(".x") && boundary(rb.get(2)) {
            return true;
        }
        if rest.starts_with('.') {
            let digits = rb[1..].iter().take_while(|b| b.is_ascii_digit()).count();
            return digits > 0 && boundary(rb.get(1 + digits));
        }
        false
    })
}

/// The README's compatibility table must list every version branch with the
/// Filament major it requires, and no branch that doesn't exist.
pub fn compat_problems(readme: &str, filament: &[(String, (String, u64))]) -> Vec<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[(.*)\]\(.*\)$").unwrap());
    let mut rows: Vec<(String, String)> = Vec::new();
    for line in readme.replace("\r\n", "\n").split(['\n', '\r']) {
        if !crate::php_trim(line).starts_with('|') {
            if !rows.is_empty() {
                break; // only the first table with version rows
            }
            continue;
        }
        // "**1.x**", "`1.x`" and "[1.x](…/tree/1.x)" are all the 1.x cell, in any column.
        let mut cells: Vec<String> = crate::php_trim(line)
            .split('|')
            .map(|c| {
                let c = crate::php_trim(&c.replace(['*', '`'], "")).to_string();
                crate::php_trim(&LINK.replace(&c, "$1")).to_string()
            })
            .filter(|c| !c.is_empty())
            .collect();
        if let Some(i) = cells.iter().position(|c| is_version_branch(c)) {
            let cell = cells.remove(i);
            if !rows.iter().any(|(b, _)| *b == cell) {
                rows.push((cell, cells.join(" | ")));
            }
        }
    }
    if rows.is_empty() {
        return vec!["README has no compatibility table (version branch → Filament)".into()];
    }
    let mut problems = Vec::new();
    for (branch, (_, major)) in filament {
        match rows.iter().find(|(b, _)| b == branch) {
            None => problems.push(format!(
                "README compatibility table has no row for {branch} (Filament {major})"
            )),
            Some((_, row)) if !mentions_major(row, *major) => problems.push(format!(
                "README says {branch} is for \"{row}\", but its composer.json requires Filament {major}"
            )),
            _ => {}
        }
    }
    for (stale, _) in &rows {
        if !filament.iter().any(|(b, _)| b == stale) {
            problems.push(format!(
                "README compatibility table lists {stale}, which is not a version branch"
            ));
        }
    }
    problems
}

/// Each version branch's composer entry in dependabot.yml must ignore the next
/// major of its Filament package.
pub fn dependabot_ignore_problems(yml: &str, filament: &[(String, (String, u64))]) -> Vec<String> {
    static ENTRY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*-\s*package-ecosystem:").unwrap());
    static COMPOSER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^\s*['"]?composer\b"#).unwrap());
    static TARGET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"target-branch:\s*['"]?([\w./-]+)"#).unwrap());
    let mut entries: HashMap<String, &str> = HashMap::new();
    for block in ENTRY.split(yml) {
        if COMPOSER.is_match(block)
            && let Some(c) = TARGET.captures(block)
        {
            entries.insert(c[1].to_string(), block);
        }
    }

    let mut problems = Vec::new();
    for (branch, (package, major)) in filament {
        let next = major + 1;
        let Some(entry) = entries.get(branch) else {
            problems.push(format!("dependabot.yml has no composer entry for {branch}"));
            continue;
        };
        let at_least_next = Regex::new(&format!(r">=\s*{next}(\D|$)")).unwrap();
        let mut ignored = false;
        for rule in entry.split("dependency-name:").skip(1) {
            let first = rule.trim_start().split('\n').next().unwrap_or_default();
            let name = first.trim_matches([' ', '\'', '"']);
            let covers = name == package
                || (name.ends_with('*') && package.starts_with(name.trim_end_matches('*')));
            if covers && (rule.contains("semver-major") || at_least_next.is_match(rule)) {
                ignored = true;
            }
            // ponytail: a plugin built on another Filament package ignores that package's
            // next major instead; its major isn't known here, so any ">=" on it counts.
            if name != package
                && name.contains("filament")
                && !name.ends_with('*')
                && rule.contains(">=")
            {
                ignored = true;
            }
        }
        if !ignored {
            problems.push(format!(
                "dependabot.yml lets {branch} update {package} to {next}.x: ignore '>={next}.0' on its composer entry"
            ));
        }
    }
    problems
}

/// require/require-dev entries pinned to an exact version instead of a range.
pub fn pinned_constraints(composer: &str) -> Vec<String> {
    static PINNED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^v?\d+(\.\d+){0,3}(-(stable|rc|beta|alpha|patch|p)\.?\d*)?(@(stable|rc|beta|alpha|dev))?$").unwrap()
    });
    if !serde_json::from_str::<Value>(composer).is_ok_and(|v| v.is_object() || v.is_array()) {
        return vec![];
    }
    ["require", "require-dev"]
        .iter()
        .flat_map(|section| require(composer, section))
        .filter_map(|(package, constraint)| {
            let constraint = constraint.as_str()?;
            PINNED
                .is_match(crate::php_trim(constraint))
                .then(|| format!("{package} {constraint}"))
        })
        .collect()
}

/// What PHP's tokenizer sees in provider source: string literals and whether
/// `discoversMigrations(` is called, comments ignored.
fn php_strings(source: &str) -> (Vec<String>, bool) {
    let chars: Vec<char> = source.chars().collect();
    let mut strings = Vec::new();
    let mut i = 0;
    let mut last_ident: Option<String> = None;
    let skip_comment = |i: &mut usize| -> bool {
        let c = chars[*i];
        let next = chars.get(*i + 1).copied();
        if c == '/' && next == Some('*') {
            *i += 2;
            while *i < chars.len() && !(chars[*i] == '*' && chars.get(*i + 1) == Some(&'/')) {
                *i += 1;
            }
            *i += 2;
            true
        } else if (c == '/' && next == Some('/')) || (c == '#' && next != Some('[')) {
            while *i < chars.len() && chars[*i] != '\n' {
                *i += 1;
            }
            true
        } else {
            false
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || skip_comment(&mut i) {
            if c.is_whitespace() {
                i += 1;
            }
            continue;
        }
        if c == '(' && last_ident.as_deref() == Some("discoversMigrations") {
            return (strings, true);
        }
        last_ident = None;
        if c == '\'' || c == '"' {
            let start = i + 1;
            let mut j = start;
            let mut interpolated = false;
            while j < chars.len() && chars[j] != c {
                if chars[j] == '\\' {
                    j += 1;
                } else if c == '"'
                    && ((chars[j] == '$'
                        && chars
                            .get(j + 1)
                            .is_some_and(|n| n.is_alphabetic() || *n == '_' || *n == '{'))
                        || (chars[j] == '{' && chars.get(j + 1) == Some(&'$')))
                {
                    interpolated = true;
                }
                j += 1;
            }
            if !interpolated {
                strings.push(chars[start..j.min(chars.len())].iter().collect());
            }
            i = j + 1;
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if !word.starts_with('$') {
                last_ident = Some(word);
            }
        } else {
            i += 1;
        }
    }
    (strings, false)
}

/// Stub names (without .php.stub) that never appear as a string literal in
/// the provider source; none when it calls discoversMigrations().
pub fn unregistered_migrations(stubs: &[String], provider_source: &str) -> Vec<String> {
    let (strings, discovers) = php_strings(provider_source);
    if discovers {
        return vec![];
    }
    // ponytail: any string literal counts, so names passed via a constant are found too.
    let registered: Vec<&str> = strings
        .iter()
        .map(|s| {
            s.strip_suffix(".php.stub")
                .or_else(|| s.strip_suffix(".php"))
                .unwrap_or(s)
        })
        .collect();
    stubs
        .iter()
        .map(|s| s.strip_suffix(".php.stub").unwrap_or(s).to_string())
        .filter(|name| !registered.contains(&name.as_str()))
        .collect()
}

/// Multi-branch packages default to their highest `N.x` branch; everything
/// else to `main`.
pub fn expected_default_branch(branches: &[String]) -> String {
    branches
        .iter()
        .filter(|b| is_version_branch(b))
        .max_by_key(|b| crate::php_int(b))
        .cloned()
        .unwrap_or_else(|| "main".into())
}

/// Compares two files ignoring line endings and surrounding whitespace.
pub fn same_content(a: &str, b: &str) -> bool {
    let normalize = |s: &str| crate::php_trim(&s.replace("\r\n", "\n")).to_string();
    normalize(a) == normalize(b)
}

/// Every object of the catalog with a `title` and a `package`, tagged with its
/// top-level category: (category, title, package, repo).
pub fn catalog_entries(catalog: &Value) -> Vec<(String, String, String, Option<String>)> {
    fn walk(
        node: &Value,
        category: &str,
        entries: &mut Vec<(String, String, String, Option<String>)>,
    ) {
        if !(node.is_object() || node.is_array()) {
            return;
        }
        if let (Some(title), Some(Value::String(package))) =
            (get(node, "title"), get(node, "package"))
        {
            let repo = node.get("repo").and_then(Value::as_str).map(str::to_string);
            entries.push((category.into(), text(title), package.clone(), repo));
            return;
        }
        for child in crate::values(node) {
            walk(&child, category, entries);
        }
    }
    let mut entries = Vec::new();
    for (category, node) in crate::entries(catalog) {
        walk(node, &category, &mut entries);
    }
    entries
}

/// Catalog categories whose `package` is a Composer package.
const PACKAGIST_CATEGORIES: [&str; 6] = [
    "startkit",
    "filament",
    "laravel",
    "laravelZero",
    "cli",
    "cakephp",
];

/// Package names a vendor publishes on Packagist, lowercase.
pub fn packagist_names(vendor: &str) -> Result<Vec<String>, String> {
    let url = crate::api::resolve("https://packagist.org/packages/list.json");
    let data: Value = ureq::get(&url)
        .query("vendor", vendor)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_json()
        .unwrap_or(Value::Null);
    Ok(get(&data, "packageNames")
        .map(crate::values)
        .unwrap_or_default()
        .iter()
        .map(|n| text(n).to_lowercase())
        .collect())
}

/// The `catalog` check: entries without a GitHub repo, with an archived one or
/// not on Packagist, and Packagist packages missing from the catalog.
pub fn audit_catalog(
    catalog: &Value,
    repos: &[Repo],
    owner: &str,
    names: &mut dyn FnMut(&str) -> Result<Vec<String>, String>,
) -> Result<Vec<Finding>, String> {
    let mut cache: HashMap<String, Vec<String>> = HashMap::new();
    let mut published = |vendor: &str| -> Result<Vec<String>, String> {
        if !cache.contains_key(vendor) {
            let found = names(vendor)?;
            cache.insert(vendor.into(), found);
        }
        Ok(cache[vendor].clone())
    };
    let by_name: HashMap<String, &Repo> =
        repos.iter().map(|r| (r.name.to_lowercase(), r)).collect();
    let mut findings = Vec::new();
    let mut catalogued = Vec::new();
    for (category, title, package, repo) in catalog_entries(catalog) {
        let lower = package.to_lowercase();
        catalogued.push(lower.clone());
        let path = repo.unwrap_or_else(|| package.clone()).to_lowercase();
        let (repo_owner, repo_name) = path.split_once('/').unwrap_or((&path, ""));
        if repo_owner == owner.to_lowercase() {
            match by_name.get(repo_name) {
                None => findings.push(Finding::new(
                    &package,
                    "catalog",
                    format!("{title}: no GitHub repo {repo_owner}/{repo_name}"),
                )),
                Some(r) if r.archived => findings.push(Finding::new(
                    &package,
                    "catalog",
                    format!("{title}: GitHub repo is archived"),
                )),
                _ => {}
            }
        }
        let vendor = lower.split('/').next().unwrap_or_default().to_string();
        if PACKAGIST_CATEGORIES.contains(&category.as_str())
            && !published(&vendor)?.contains(&lower)
        {
            findings.push(Finding::new(
                &package,
                "catalog",
                format!("{title}: not published on Packagist"),
            ));
        }
    }
    for package in published(&owner.to_lowercase())? {
        // An archived repo is a package retired on purpose.
        let name = package.split_once('/').map_or("", |(_, n)| n);
        let retired = by_name.get(name).is_some_and(|r| r.archived);
        if !catalogued.contains(&package) && !retired {
            findings.push(Finding::new(
                &package,
                "catalog",
                "Published on Packagist but missing from the catalog",
            ));
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn tree(paths: &[(&str, &str)]) -> Tree {
        paths
            .iter()
            .map(|(p, s)| (p.to_string(), json!(s)))
            .collect()
    }

    #[test]
    fn expects_the_highest_version_branch_else_main() {
        assert_eq!(
            expected_default_branch(&s(&["1.x", "3.x", "2.x", "main"])),
            "3.x"
        );
        assert_eq!(expected_default_branch(&s(&["9.x", "10.x"])), "10.x");
        assert_eq!(expected_default_branch(&s(&["main", "feature/x"])), "main");
        assert_eq!(expected_default_branch(&[]), "main");
    }

    #[test]
    fn lists_unregistered_migration_stubs() {
        let stubs = s(&[
            "create_a_table.php.stub",
            "create_b_table.php.stub",
            "add_c_to_a_table.php.stub",
        ]);
        let provider = "$package->name('x')\n    ->hasMigration('create_a_table')\n    ->hasMigrations([\n        \"create_b_table.php\",\n    ]);";
        let one = s(&["create_a_table.php.stub"]);
        assert_eq!(
            unregistered_migrations(&stubs, provider),
            ["add_c_to_a_table"]
        );
        assert!(
            unregistered_migrations(
                &one,
                "const MIGRATIONS = ['create_a_table'];\n->hasMigrations(static::MIGRATIONS)"
            )
            .is_empty()
        );
        assert!(unregistered_migrations(&one, "$package->discoversMigrations();").is_empty());
        assert!(unregistered_migrations(&one, "$package->discoversMigrations ();").is_empty());
        assert_eq!(
            unregistered_migrations(
                &one,
                "// $package->discoversMigrations();\n/* 'create_a_table' */"
            ),
            ["create_a_table"]
        );
        assert_eq!(
            unregistered_migrations(&one, "$x = 'discoversMigrations()';"),
            ["create_a_table"]
        );
        assert_eq!(unregistered_migrations(&one, ""), ["create_a_table"]);
    }

    #[test]
    fn lists_exact_version_pins() {
        let composer = json!({
            "require": {"php": "^8.2", "acme/a": "1.0", "acme/b": "^2.1", "acme/c": "v3.0.1", "acme/d": "~1.0", "acme/e": "*", "acme/f": "dev-main"},
            "require-dev": {"acme/g": "2.1.3", "acme/h": ">=1.0", "acme/i": "2.1.3-stable", "acme/j": ">=2.1.3-stable", "acme/k": "1.0.0-RC2", "acme/l": "1.0.0-RC1@RC", "acme/m": "^1.0@beta"}
        })
        .to_string();
        assert_eq!(
            pinned_constraints(&composer),
            [
                "acme/a 1.0",
                "acme/c v3.0.1",
                "acme/g 2.1.3",
                "acme/i 2.1.3-stable",
                "acme/k 1.0.0-RC2",
                "acme/l 1.0.0-RC1@RC"
            ]
        );
        assert!(pinned_constraints("{}").is_empty());
        assert!(pinned_constraints("not json").is_empty());
    }

    #[test]
    fn reads_the_filament_requirement() {
        assert_eq!(
            filament_requirement(
                r#"{"require":{"filament/support":"^4.0","filament/filament":"^5.0"}}"#
            ),
            Some(("filament/filament".into(), 5))
        );
        assert_eq!(
            filament_requirement(r#"{"require":{"filament/tables":"~3.2"}}"#),
            Some(("filament/tables".into(), 3))
        );
        assert_eq!(
            filament_requirement(r#"{"require":{"acme/analytics-core":"^2.0"}}"#),
            None
        );
        assert_eq!(filament_requirement(""), None);
    }

    fn filament(rows: &[(&str, u64)]) -> Vec<(String, (String, u64))> {
        rows.iter()
            .map(|(b, m)| (b.to_string(), ("filament/filament".to_string(), *m)))
            .collect()
    }

    #[test]
    fn matches_the_readme_compatibility_table() {
        let f = filament(&[("1.x", 3), ("2.x", 4), ("3.x", 5)]);
        let table = "| Branch | Filament | Package version |\n|---|---|---|\n| **1.x** | 3.x | `^1.0` |\n| 2.x | 4.x | `^2.0` |\n";
        assert!(compat_problems(&format!("{table}| 3.x | 5.x | `^3.0` |"), &f).is_empty());
        assert_eq!(
            compat_problems(table, &f),
            ["README compatibility table has no row for 3.x (Filament 5)"]
        );
        assert_eq!(
            compat_problems(&format!("{table}| 3.x | 4.x | `^3.0` |"), &f),
            ["README says 3.x is for \"4.x | ^3.0\", but its composer.json requires Filament 5"]
        );
        assert_eq!(
            compat_problems(
                &format!("{table}| 3.x | 5.x | `^3.0` |\n| 4.x | 6.x | `^4.0` |"),
                &f
            ),
            ["README compatibility table lists 4.x, which is not a version branch"]
        );
        assert!(compat_problems(
            "| Filament | Branch |\n|---|---|\n| v3 | `1.x` |\n| Filament v4 | [2.x](https://github.com/a/b/tree/2.x) |\n| ^5.0 | 3.x |",
            &f
        )
        .is_empty());
        assert!(compat_problems(
            &format!("{table}| 3.x | 5.x | `^3.0` |\n\n## Options\n\n| Since | Value |\n|---|---|\n| 4.x | on |"),
            &f
        )
        .is_empty());
        assert_eq!(
            compat_problems("# Widget", &f),
            ["README has no compatibility table (version branch → Filament)"]
        );
    }

    #[test]
    fn expects_dependabot_to_ignore_the_next_filament_major() {
        let entry = |branch: &str, ignore: &str| {
            format!(
                "  - package-ecosystem: github-actions\n    target-branch: {branch}\n  - package-ecosystem: composer\n    directory: /\n    target-branch: {branch}\n{ignore}"
            )
        };
        let rule = |name: &str, versions: &str| {
            format!(
                "    ignore:\n      - dependency-name: {name}\n        versions:\n          - '{versions}'\n"
            )
        };
        let f = filament(&[("1.x", 3), ("2.x", 4)]);
        assert!(
            dependabot_ignore_problems(
                &(entry("1.x", &rule("filament/filament", ">=4.0"))
                    + &entry("2.x", &rule("filament/*", ">=5.0"))),
                &f
            )
            .is_empty()
        );
        assert_eq!(
            dependabot_ignore_problems(
                &(entry("1.x", &rule("filament/filament", ">=5.0")) + &entry("2.x", "")),
                &f
            ),
            [
                "dependabot.yml lets 1.x update filament/filament to 4.x: ignore '>=4.0' on its composer entry",
                "dependabot.yml lets 2.x update filament/filament to 5.x: ignore '>=5.0' on its composer entry",
            ]
        );
        let one = filament(&[("1.x", 3)]);
        assert!(
            dependabot_ignore_problems(
                &entry("1.x", &rule("acme/filament-analytics-core", ">=2.0")),
                &one
            )
            .is_empty()
        );
        assert!(dependabot_ignore_problems(
            &entry("1.x", "    ignore:\n      - dependency-name: '*'\n        update-types: ['version-update:semver-major']\n"),
            &one
        )
        .is_empty());
        assert_eq!(
            dependabot_ignore_problems(&entry("1.x", ""), &filament(&[("3.x", 5)])),
            ["dependabot.yml has no composer entry for 3.x"]
        );
    }

    #[test]
    fn finds_the_filakit_base() {
        assert_eq!(kit_base("mfakitv5"), Some("filakitv5"));
        assert_eq!(kit_base("helpdeskkitv4"), Some("filakitv4"));
        assert_eq!(kit_base("editorialthemev3"), Some("filakit"));
        assert_eq!(kit_base("teamkit"), Some("filakit"));
        assert_eq!(kit_base("filakitv5"), None);
        assert_eq!(kit_base("filament-ban"), None);
    }

    #[test]
    fn lists_kit_drift_and_missing_assets_workflows() {
        let base = tree(&[
            ("artisan", "a"),
            ("config/cache.php", "b"),
            ("phpunit.xml", "c"),
            ("app/Models/User.php", "d"),
        ]);
        let kit = tree(&[
            ("artisan", "a"),
            ("config/cache.php", "x"),
            ("app/Models/User.php", "changed"),
        ]);
        assert_eq!(
            kit_drift(&kit, &base),
            ["phpunit.xml (missing)", "config/cache.php"]
        );
        assert!(kit_drift(&base, &base).is_empty());

        let assets = tree(&[(".github/workflows/assets.yml", "a")]);
        assert_eq!(
            kit_drift(&Tree::new(), &assets),
            [".github/workflows/assets.yml (missing)"]
        );
        assert_eq!(
            kit_drift(&tree(&[(".github/workflows/assets.yml", "b")]), &assets),
            [".github/workflows/assets.yml"]
        );
        let livewire = tree(&[("public/vendor/livewire/manifest.json", "m")]);
        assert!(lacks_assets_workflow(&livewire));
        let mut both = livewire.clone();
        both.extend(assets);
        assert!(!lacks_assets_workflow(&both));
        assert!(!lacks_assets_workflow(&tree(&[
            ("public/vendor/livewire-charts/a.js", "x"),
            ("stubs/public/vendor/livewire/a.js", "y")
        ])));
        assert!(!lacks_assets_workflow(&Tree::new()));
    }

    #[test]
    fn lists_own_packages_locked_behind() {
        let lock = json!({
            "packages": [
                {"name": "acme/laravel-a", "version": "1.2.0"},
                {"name": "acme/filament-b", "version": "3.0.1"},
                {"name": "acme/laravel-c", "version": "dev-main"},
                {"name": "other/lib", "version": "1.0.0"}
            ],
            "packages-dev": [{"name": "acme/tool", "version": "v2.0.0"}]
        })
        .to_string();
        let released = |p: &str| -> Vec<String> {
            s(match p {
                "acme/laravel-a" => &["2.0.0", "1.3.1", "1.3.0", "1.2.0", "1.4.0-beta1"],
                "acme/filament-b" => &["3.0.1", "2.9.0"],
                "acme/tool" => &["v2.1.0", "v2.0.0"],
                _ => &[],
            })
        };
        assert_eq!(
            stale_own_packages(&lock, "Acme", &mut |p| released(p)),
            ["acme/laravel-a 1.2.0 → 1.3.1", "acme/tool v2.0.0 → v2.1.0"]
        );
        assert!(stale_own_packages("", "acme", &mut |_| vec![]).is_empty());
    }

    #[test]
    fn flags_own_requirements_below_the_newest_major() {
        let composer = json!({"require": {
            "php": "^8.2", "acme/laravel-a": "^1.0", "acme/laravel-b": "^1.0|^2.0", "acme/laravel-c": "^2.1",
            "acme/filament-core": "^1.0", "acme/unreleased": "^1.0", "other/lib": "^1.0"
        }})
        .to_string();
        let released = |p: &str| -> Vec<String> {
            s(match p {
                "acme/laravel-a" => &["2.0.0", "1.4.0"],
                "acme/laravel-b" => &["2.0.0"],
                "acme/laravel-c" => &["2.1.0", "3.0.0-beta1"],
                "acme/filament-core" => &["3.0.0"],
                _ => &[],
            })
        };
        assert_eq!(
            own_major_problems(&composer, "Acme", &mut |p| released(p)),
            ["acme/laravel-a ^1.0 (latest 2.x)"]
        );
        assert!(own_major_problems("", "acme", &mut |_| s(&["9.0.0"])).is_empty());
    }

    #[test]
    fn flags_stale_and_floating_changelog_pins() {
        let approved = "f".repeat(40);
        let stale = format!("a938690{}", "0".repeat(33));
        let job = |steps: &str| {
            format!(
                "on:\n  release:\n    types: [released]\njobs:\n  update:\n    runs-on: ubuntu-latest\n    steps:\n{steps}"
            )
        };
        let step = |r: &str| {
            job(&format!(
                "      - name: Update Changelog\n        uses: {r}\n"
            ))
            .replace('\n', "\r\n")
        };
        let floating = [
            "update-changelog.yml uses the floating changelog-updater-action@v1 (expected fffffff)",
        ];
        let check = |w: &str| changelog_pin_problems(w, &approved);

        assert!(
            check(&step(&format!(
                "stefanzweifel/changelog-updater-action@{approved} # v1.13.3"
            )))
            .is_empty()
        );
        assert!(
            check(&step(&format!(
                "'stefanzweifel/changelog-updater-action@{}'",
                approved.to_uppercase()
            )))
            .is_empty()
        );
        assert_eq!(
            check(&step(&format!(
                "stefanzweifel/changelog-updater-action@{stale} # v1"
            ))),
            ["update-changelog.yml pins changelog-updater-action a938690 (expected fffffff)"]
        );
        assert_eq!(
            check(&job(
                "      - uses: \"stefanzweifel/changelog-updater-action@v1\"\n"
            )),
            floating
        );
        assert_eq!(
            check(&job(
                "      - { uses: 'stefanzweifel/changelog-updater-action@v1' }\n"
            )),
            floating
        );
        assert_eq!(
            check(&job(
                "      - \"uses\": stefanzweifel/changelog-updater-action@v1\n"
            )),
            floating
        );
        assert!(check(&job("      - run: |\n          cat <<'YAML'\n          - uses: stefanzweifel/changelog-updater-action@v1\n          YAML\n")).is_empty());
        assert_eq!(
            check(&step("stefanzweifel/changelog-updater-action@main")),
            [
                "update-changelog.yml uses the floating changelog-updater-action@main (expected fffffff)"
            ]
        );
        assert!(check(&job("      # - uses: stefanzweifel/changelog-updater-action@v1\n      - uses: stefanzweifel/git-auto-commit-action@v7\n")).is_empty());
        assert!(check("jobs: [")[0].starts_with("update-changelog.yml is not valid YAML: "));
        assert!(check("jobs:\n  update:\n    uses: ./.github/workflows/shared.yml\n").is_empty());
        assert!(check("plain text").is_empty());
        assert!(check("").is_empty());
    }

    #[test]
    fn compares_files_ignoring_line_endings() {
        assert!(same_content("a: 1\r\nb: 2\r\n", "a: 1\nb: 2"));
        assert!(!same_content("a: 1\n", "a: 2\n"));
    }

    fn catalog_repo(name: &str, archived: bool) -> Repo {
        Repo {
            owner: "acme".into(),
            name: name.into(),
            archived,
            ..Repo::default()
        }
    }

    #[test]
    fn flattens_the_catalog() {
        let entries = catalog_entries(&json!({
            "startkit": {"featured": [{"title": "Kit", "package": "acme/kit"}]},
            "cakephp": [{"title": "Cake", "package": "other/cake", "repo": "acme/cake"}]
        }));
        assert_eq!(
            entries,
            [
                ("startkit".into(), "Kit".into(), "acme/kit".into(), None),
                (
                    "cakephp".into(),
                    "Cake".into(),
                    "other/cake".into(),
                    Some("acme/cake".into())
                ),
            ]
        );
    }

    #[test]
    fn audits_the_catalog() {
        let catalog = json!({
            "filament": {"plugins": [
                {"title": "OK", "package": "acme/filament-ok"},
                {"title": "Archived", "package": "acme/filament-archived"},
                {"title": "Gone", "package": "acme/filament-gone"}
            ]},
            "cakephp": [{"title": "Cake", "package": "other/cake", "repo": "acme/cake"}],
            "vscode": [{"title": "Ext", "package": "acme/ext-vscode"}]
        });
        let repos = [
            catalog_repo("filament-ok", false),
            catalog_repo("filament-archived", true),
            catalog_repo("cake", false),
            catalog_repo("ext-vscode", false),
            catalog_repo("retired", true),
        ];
        let findings = audit_catalog(&catalog, &repos, "acme", &mut |vendor| {
            Ok(match vendor {
                "acme" => s(&[
                    "acme/filament-ok",
                    "acme/filament-archived",
                    "acme/forgotten",
                    "acme/retired",
                ]),
                _ => vec![],
            })
        })
        .unwrap();
        let pairs: Vec<(String, String)> =
            findings.into_iter().map(|f| (f.repo, f.message)).collect();
        assert_eq!(
            pairs,
            [
                (
                    "acme/filament-archived".to_string(),
                    "Archived: GitHub repo is archived".to_string()
                ),
                (
                    "acme/filament-gone".into(),
                    "Gone: no GitHub repo acme/filament-gone".into()
                ),
                (
                    "acme/filament-gone".into(),
                    "Gone: not published on Packagist".into()
                ),
                (
                    "other/cake".into(),
                    "Cake: not published on Packagist".into()
                ),
                (
                    "acme/forgotten".into(),
                    "Published on Packagist but missing from the catalog".into()
                ),
            ]
        );
    }
}
