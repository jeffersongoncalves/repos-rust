use base64::Engine;
use mockito::{Matcher, Mock, Server, ServerGuard};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A fresh directory per call (a counter: clocks are too coarse for parallel tests).
fn tmp() -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "repos-rust-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

struct Run {
    code: i32,
    out: String,
}

fn repos_in(root: &Path, server: Option<&ServerGuard>, args: &[&str], stdin: &str) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_repos"));
    cmd.args(args)
        .current_dir(root.join("work"))
        .env("HOME", root.join("home"))
        .env("NO_COLOR", "1")
        .env("COLUMNS", "80")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    match server {
        Some(s) => cmd.env("REPOS_TEST_BASE_URL", s.url()),
        // Nothing listens there: any accidental network call fails fast.
        None => cmd.env("REPOS_TEST_BASE_URL", "http://127.0.0.1:9"),
    };
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    Run {
        code: out.status.code().unwrap(),
        out: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

fn repos(root: &Path, server: &ServerGuard, args: &[&str]) -> Run {
    repos_in(root, Some(server), args, "")
}

fn login(root: &Path, config: Value) {
    let dir = root.join("home").join(".repos-cli");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

fn github_login(root: &Path) {
    login(
        root,
        json!({"hosts": {"github": {"default": {"token": "t"}}}}),
    );
}

fn mock(server: &mut ServerGuard, path: &str, status: usize, body: Value) -> Mock {
    server
        .mock("GET", path)
        .match_query(Matcher::Any)
        .with_status(status)
        .with_header("content-type", "application/json")
        .with_body(body.to_string())
        .create()
}

fn content(text: &str) -> Value {
    json!({"content": base64::engine::general_purpose::STANDARD.encode(text)})
}

fn not_found() -> Value {
    json!({"message": "Not Found"})
}

const GH: &str = "/api.github.com";

fn owner_repos(server: &mut ServerGuard, login: &str, repos: Value) {
    mock(server, &format!("{GH}/user"), 200, json!({"login": login}));
    if login == "acme" {
        mock(server, &format!("{GH}/user/repos"), 200, repos);
    } else {
        mock(server, &format!("{GH}/orgs/acme/repos"), 404, not_found());
        mock(server, &format!("{GH}/users/acme/repos"), 200, repos);
    }
}

fn json_out(run: &Run) -> Vec<Value> {
    serde_json::from_str::<Value>(&run.out)
        .unwrap_or_else(|_| panic!("not JSON: {}", run.out))
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn audits_an_owner_and_fails_when_there_are_findings() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "someone-else",
        json!([
            {"name": "clean", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": "ok"},
            {"name": "messy", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": ""},
            {"name": "old", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "archived": true}
        ]),
    );
    let run = repos(
        &root,
        &server,
        &[
            "audit",
            "acme",
            "--only=description,website",
            "--json",
            "--no-interaction",
        ],
    );
    assert_eq!(run.code, 1, "{}", run.out);
    assert!(run.out.contains("\"repo\": \"acme/messy\""), "{}", run.out);
    assert!(!run.out.contains("acme/old"));
    assert_eq!(json_out(&run).len(), 1);
}

#[test]
fn skips_excluded_repos() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([
            {"name": "legacy", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": ""},
            {"name": "Other", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": ""}
        ]),
    );
    let run = repos(
        &root,
        &server,
        &[
            "audit",
            "acme",
            "--only=description",
            "--exclude=LEGACY, other",
            "--json",
        ],
    );
    assert_eq!(run.code, 0, "{}", run.out);
    assert_eq!(run.out.trim(), "[]");
}

#[test]
fn reports_a_repo_it_could_not_audit_and_keeps_going() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([
            {"name": "flaky", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": "x"},
            {"name": "fine", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": "x"}
        ]),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/flaky/contents/.github/dependabot.yml"),
        403,
        json!({"message": "Forbidden"}),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/fine/contents/.github/dependabot.yml"),
        200,
        content("version: 2"),
    );
    let run = repos(
        &root,
        &server,
        &["audit", "acme", "--only=dependabot", "--json"],
    );
    assert_eq!(run.code, 1);
    let findings = json_out(&run);
    assert_eq!(
        findings,
        [json!({"repo": "acme/flaky", "check": "error", "message": "Could not audit: Forbidden"})]
    );
}

#[test]
fn reports_every_problem_of_a_neglected_repo() {
    let root = tmp();
    github_login(&root);
    let template = root.join("automerge.yml");
    std::fs::write(&template, "name: automerge").unwrap();
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([{
            "name": "filament-widget", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main",
            "description": "", "homepage": "https://packagist.org/packages/acme/filament-widget"
        }]),
    );
    let repo = format!("{GH}/repos/acme/filament-widget");
    mock(
        &mut server,
        &format!("{repo}/branches"),
        200,
        json!([{"name": "main"}, {"name": "1.x"}, {"name": "2.x"}]),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/.github/dependabot.yml"),
        404,
        not_found(),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/.github/workflows/dependabot-auto-merge.yml"),
        200,
        content("merges: everything"),
    );
    mock(
        &mut server,
        &format!("{repo}/actions/runs"),
        200,
        json!({"workflow_runs": [
            {"name": "Tests", "head_sha": "h2", "conclusion": "failure", "html_url": "https://ci/run/1"},
            {"name": "PHPStan", "head_sha": "h2", "conclusion": "success", "html_url": "https://ci/run/2"}
        ]}),
    );
    mock(
        &mut server,
        &format!("{repo}/immutable-releases"),
        200,
        json!({"enabled": false}),
    );
    mock(
        &mut server,
        &format!("{repo}/contents"),
        200,
        json!([{"name": "composer.json"}, {"name": "src"}]),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/.github/workflows"),
        200,
        json!([{"name": "pint.yml"}]),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/database/migrations"),
        200,
        json!([{"name": "create_a_table.php.stub"}, {"name": "add_b_to_a_table.php.stub"}]),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/src"),
        200,
        json!([{"name": "WidgetServiceProvider.php"}, {"name": "Widget.php"}]),
    );
    mock(
        &mut server,
        &format!("{repo}/contents/src/WidgetServiceProvider.php"),
        200,
        content("->hasMigrations(['create_a_table'])"),
    );
    server
        .mock("GET", format!("{repo}/contents/composer.json").as_str())
        .match_query(Matcher::Missing)
        .with_body(content(r#"{"require":{"acme/security-headers":"1.0"}}"#).to_string())
        .create();
    server
        .mock("GET", format!("{repo}/contents/composer.json").as_str())
        .match_query(Matcher::UrlEncoded("ref".into(), "1.x".into()))
        .with_body(content(r#"{"require":{"filament/filament":"^3.0","acme/lib":"^1.0","acme/filament-x":"^1.0"}}"#).to_string())
        .create();
    server
        .mock("GET", format!("{repo}/contents/composer.json").as_str())
        .match_query(Matcher::UrlEncoded("ref".into(), "2.x".into()))
        .with_body(content(r#"{"require":{"filament/filament":"^4.0"}}"#).to_string())
        .create();
    mock(
        &mut server,
        &format!("{repo}/contents/README.md"),
        200,
        content("| Branch | Filament |\n|---|---|\n| 1.x | 3.x |\n| 2.x | 3.x |"),
    );
    mock(
        &mut server,
        &format!("{repo}/git/trees/HEAD"),
        200,
        json!({"tree": [{"type": "blob", "path": "public/vendor/livewire/manifest.json", "sha": "a"}]}),
    );
    mock(
        &mut server,
        "/repo.packagist.org/p2/acme/lib.json",
        200,
        json!({"packages": {"acme/lib": [{"version": "2.0.0"}, {"version": "1.0.0"}]}}),
    );

    let run = repos(
        &root,
        &server,
        &[
            "audit",
            "acme",
            "--skip=dependabot-prs,social,catalog,changelog",
            &format!("--automerge-template={}", template.display()),
            &format!("--path={}", root.join("work").display()),
            "--json",
        ],
    );
    assert_eq!(run.code, 1, "{}", run.out);
    let findings = json_out(&run);
    let checks: Vec<&str> = findings
        .iter()
        .map(|f| f["check"].as_str().unwrap())
        .collect();
    assert_eq!(
        checks,
        [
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
            "own-major",
            "assets"
        ]
    );
    let message = |i: usize| findings[i]["message"].as_str().unwrap().to_string();
    assert_eq!(message(3), "Default branch is main, expected 2.x");
    assert!(message(6).contains("https://ci/run/1"));
    assert_eq!(
        message(8),
        "PHP repo without a tests/ folder and a tests workflow"
    );
    assert_eq!(
        message(9),
        "1 migration stub(s) missing from hasMigrations(): add_b_to_a_table"
    );
    assert_eq!(
        message(10),
        "composer.json pins exact versions: acme/security-headers 1.0"
    );
    assert_eq!(
        message(11),
        "README says 2.x is for \"3.x\", but its composer.json requires Filament 4"
    );
    assert_eq!(
        message(12),
        "1.x: requires an older major of your own packages: acme/lib ^1.0 (latest 2.x)"
    );
    assert_eq!(
        message(13),
        "Commits public/vendor/livewire without .github/workflows/assets.yml"
    );
}

#[test]
fn prints_a_table_and_a_summary_without_json() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([{"name": "messy", "owner": {"login": "acme"}, "ssh_url": "s", "description": ""}]),
    );
    let run = repos(&root, &server, &["audit", "acme", "--only=description"]);
    assert_eq!(run.code, 1);
    assert!(
        run.out
            .contains("| Check       | Repo       | Problem           |"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("| description | acme/messy | Empty description |"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("  INFO  Audited 1 repos — description: 1."),
        "{}",
        run.out
    );
}

#[test]
fn lists_failing_dependabot_prs_and_social_previews() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(&mut server, "acme", json!([]));
    mock(
        &mut server,
        &format!("{GH}/search/issues"),
        200,
        json!({"items": [
            {"number": 4, "title": "Bump typescript", "html_url": "https://pr/4", "repository_url": "https://api.github.com/repos/acme/ext"},
            {"number": 7, "title": "Bump actions", "html_url": "https://pr/7", "repository_url": "https://api.github.com/repos/acme/lib"}
        ]}),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/ext/pulls/4"),
        200,
        json!({"head": {"sha": "aaa"}}),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/ext/commits/aaa/check-runs"),
        200,
        json!({"check_runs": [{"conclusion": "success"}, {"conclusion": "failure"}]}),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/lib/pulls/7"),
        200,
        json!({"head": {"sha": "bbb"}}),
    );
    mock(
        &mut server,
        &format!("{GH}/repos/acme/lib/commits/bbb/check-runs"),
        200,
        json!({"check_runs": [{"conclusion": "skipped"}]}),
    );
    server
        .mock("POST", format!("{GH}/graphql").as_str())
        .match_body(Matcher::PartialJson(json!({"variables": {"cursor": null}})))
        .with_body(
            json!({"data": {"repositoryOwner": {"repositories": {
                "pageInfo": {"hasNextPage": true, "endCursor": "c1"},
                "nodes": [{"name": "styled", "isArchived": false, "usesCustomOpenGraphImage": true}, {"name": "plain", "isArchived": false, "usesCustomOpenGraphImage": false}]
            }}}})
            .to_string(),
        )
        .create();
    server
        .mock("POST", format!("{GH}/graphql").as_str())
        .match_body(Matcher::PartialJson(json!({"variables": {"cursor": "c1"}})))
        .with_body(
            json!({"data": {"repositoryOwner": {"repositories": {
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "nodes": [{"name": "retired", "isArchived": true, "usesCustomOpenGraphImage": false}, {"name": "bare", "isArchived": false, "usesCustomOpenGraphImage": false}]
            }}}})
            .to_string(),
        )
        .create();
    let run = repos(
        &root,
        &server,
        &["audit", "acme", "--only=dependabot-prs,social", "--json"],
    );
    assert_eq!(
        json_out(&run),
        [
            json!({"repo": "acme/ext", "check": "dependabot-prs", "message": "PR #4 failing: https://pr/4"}),
            json!({"repo": "acme/plain", "check": "social", "message": "Public repo without a custom social preview image"}),
            json!({"repo": "acme/bare", "check": "social", "message": "Public repo without a custom social preview image"}),
        ]
    );
}

#[test]
fn checks_changelog_pins_on_every_version_branch() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([{"name": "lib", "owner": {"login": "acme"}, "ssh_url": "s", "default_branch": "main", "description": "x"}]),
    );
    let sha = "f".repeat(40);
    let workflow = |r: &str| {
        content(&format!(
            "jobs:\n  update:\n    steps:\n      - uses: stefanzweifel/changelog-updater-action@{r}\n"
        ))
    };
    mock(
        &mut server,
        &format!("{GH}/repos/acme/lib/branches"),
        200,
        json!([{"name": "1.x"}, {"name": "2.x"}, {"name": "3.x"}, {"name": "fix/y"}, {"name": "main"}]),
    );
    let path = format!("{GH}/repos/acme/lib/contents/.github/workflows/update-changelog.yml");
    for (branch, status, body) in [
        ("main", 200, workflow(&sha)),
        ("1.x", 200, workflow(&"a".repeat(40))),
        ("2.x", 200, workflow("v1")),
        ("3.x", 404, not_found()),
    ] {
        server
            .mock("GET", path.as_str())
            .match_query(Matcher::UrlEncoded("ref".into(), branch.into()))
            .with_status(status)
            .with_body(body.to_string())
            .create();
    }
    let run = repos(
        &root,
        &server,
        &[
            "audit",
            "acme",
            "--only=changelog",
            &format!("--changelog-updater-sha={sha}"),
            "--json",
        ],
    );
    let messages: Vec<String> = json_out(&run)
        .iter()
        .map(|f| f["message"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        messages,
        [
            "1.x: update-changelog.yml pins changelog-updater-action aaaaaaa (expected fffffff)",
            "2.x: update-changelog.yml uses the floating changelog-updater-action@v1 (expected fffffff)",
        ]
    );
}

#[test]
fn rejects_bad_options() {
    let root = tmp();
    github_login(&root);
    let mut server = Server::new();
    owner_repos(&mut server, "acme", json!([]));

    let run = repos(&root, &server, &["audit", "acme", "--only=spelling"]);
    assert_eq!(run.code, 1);
    assert!(
        run.out
            .contains("  ERROR  Unknown check 'spelling'. Available: clone, website,"),
        "{}",
        run.out
    );

    let run = repos(
        &root,
        &server,
        &["audit", "acme", "--changelog-updater-sha=f7c43fe"],
    );
    assert_eq!(run.code, 1);
    assert!(
        run.out
            .contains("must be a full 40-character commit SHA, got: f7c43fe"),
        "{}",
        run.out
    );

    let run = repos(&root, &server, &["audit", "acme", "--host=gitlab"]);
    assert!(
        run.out
            .contains("  ERROR  audit only supports --host=github."),
        "{}",
        run.out
    );
}

#[test]
fn audits_the_catalog() {
    let root = tmp();
    github_login(&root);
    let catalog = root.join("plugins.json");
    std::fs::write(
        &catalog,
        json!({"filament": {"plugins": [{"title": "OK", "package": "acme/ok"}, {"title": "Gone", "package": "acme/gone"}]}}).to_string(),
    )
    .unwrap();
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([{"name": "ok", "owner": {"login": "acme"}, "ssh_url": "s", "description": "x"}]),
    );
    mock(
        &mut server,
        "/packagist.org/packages/list.json",
        200,
        json!({"packageNames": ["acme/ok", "acme/forgotten", "acme/website"]}),
    );
    let run = repos(
        &root,
        &server,
        &[
            "audit",
            "acme",
            "--only=catalog",
            &format!("--catalog={}", catalog.display()),
            "--catalog-ignore=acme/website",
            "--json",
        ],
    );
    let messages: Vec<String> = json_out(&run)
        .iter()
        .map(|f| f["message"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        messages,
        [
            "Gone: no GitHub repo acme/gone",
            "Gone: not published on Packagist",
            "Published on Packagist but missing from the catalog",
        ]
    );
}

#[test]
fn needs_a_login() {
    let root = tmp();
    let server = Server::new();
    let run = repos(&root, &server, &["audit", "acme"]);
    assert_eq!(run.code, 1);
    assert!(
        run.out
            .contains("  ERROR  Not authenticated with GitHub. Run 'auth:github:login' first."),
        "{}",
        run.out
    );
    let run = repos(
        &root,
        &server,
        &["issues", "acme", "--host=gitlab", "--profile=work"],
    );
    assert!(
        run.out.contains(
            "Not authenticated with GitLab (profile 'work'). Run 'auth:gitlab:login' first."
        ),
        "{}",
        run.out
    );
    let run = repos(&root, &server, &["issues", "acme"]);
    assert!(
        run.out
            .contains("Could not determine the git host. Pass --host=github|gitlab|bitbucket."),
        "{}",
        run.out
    );
}

#[test]
fn shows_and_verifies_saved_credentials() {
    let root = tmp();
    login(
        &root,
        json!({"hosts": {
            "github": {"token": "legacy"},
            "bitbucket": {"default": {"username": "a@b.c", "app_password": "p"}, "work": {"username": "w@b.c", "app_password": "q"}}
        }}),
    );
    let mut server = Server::new();
    let run = repos(&root, &server, &["auth:show"]);
    assert_eq!(run.code, 0);
    assert!(
        run.out
            .contains("| GitHub    | default | authenticated     | -       |"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("| GitLab    | -       | not authenticated | -       |"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("| Bitbucket | work    | authenticated     | w@b.c   |"),
        "{}",
        run.out
    );
    assert!(run.out.contains("  Config Path ."), "{}", run.out);
    assert!(!run.out.contains("legacy"));

    mock(
        &mut server,
        &format!("{GH}/user"),
        200,
        json!({"login": "jeff"}),
    );
    mock(
        &mut server,
        "/api.bitbucket.org/2.0/user",
        401,
        json!({"error": {"message": "Unauthorized"}}),
    );
    let run = repos(&root, &server, &["auth:show", "--verify"]);
    assert!(
        run.out
            .contains("| GitHub    | default | valid                  | jeff    |"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("| Bitbucket | work    | invalid (Unauthorized) | w@b.c   |"),
        "{}",
        run.out
    );
}

#[test]
fn saves_a_token_after_checking_it() {
    let root = tmp();
    let mut server = Server::new();
    server
        .mock("GET", format!("{GH}/user").as_str())
        .match_header("authorization", "Bearer ghp_secret")
        .with_body(json!({"login": "jeff"}).to_string())
        .create();
    let run = repos_in(
        &root,
        Some(&server),
        &["auth:github:login", "--profile=work"],
        "ghp_secret\n",
    );
    assert_eq!(run.code, 0, "{}", run.out);
    let path = root.join("home").join(".repos-cli").join("config.json");
    assert!(
        run.out.contains(&format!(
            "  INFO  Authenticated as jeff (profile 'work'). Saved to {}.",
            path.display()
        )),
        "{}",
        run.out
    );
    assert!(!run.out.contains("ghp_secret"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\n    \"hosts\": {\n        \"github\": {\n            \"work\": {\n                \"token\": \"ghp_secret\"\n            }\n        }\n    }\n}"
    );

    let run = repos_in(&root, Some(&server), &["auth:github:login", "-n"], "");
    assert_eq!(run.code, 1);
    assert!(run.out.contains("  ERROR  Required."), "{}", run.out);
}

#[test]
fn logs_in_with_the_device_flow() {
    let root = tmp();
    let mut server = Server::new();
    server
        .mock("POST", "/gitlab.com/oauth/authorize_device")
        .with_body(json!({"device_code": "dev", "user_code": "ABCD-1234", "verification_uri": "https://gitlab.com/oauth/device", "interval": 0}).to_string())
        .create();
    server
        .mock("POST", "/gitlab.com/oauth/token")
        .with_status(400)
        .with_body(json!({"error": "authorization_pending"}).to_string())
        .expect(1)
        .create();
    server
        .mock("POST", "/gitlab.com/oauth/token")
        .with_body(
            json!({"access_token": "glpat", "refresh_token": "glrt", "expires_in": 7200})
                .to_string(),
        )
        .create();
    mock(
        &mut server,
        "/gitlab.com/api/v4/user",
        200,
        json!({"username": "jeff"}),
    );
    let run = repos(&root, &server, &["auth:gitlab:login", "--device"]);
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(
        run.out
            .contains("  INFO  Open https://gitlab.com/oauth/device and enter code: ABCD-1234."),
        "{}",
        run.out
    );
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("home/.repos-cli/config.json")).unwrap(),
    )
    .unwrap();
    let profile = &saved["hosts"]["gitlab"]["default"];
    assert_eq!(profile["token"], "glpat");
    assert_eq!(profile["refresh_token"], "glrt");
    assert!(
        profile["expires_at"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap()
            > 0
    );
}

#[test]
fn refreshes_an_expired_device_token() {
    let root = tmp();
    login(
        &root,
        json!({"hosts": {"github": {"default": {"token": "old", "refresh_token": "r1", "expires_at": "1"}}}}),
    );
    let mut server = Server::new();
    server
        .mock("POST", "/github.com/login/oauth/access_token")
        .match_body(Matcher::UrlEncoded("refresh_token".into(), "r1".into()))
        .with_body(json!({"access_token": "new", "expires_in": 28800}).to_string())
        .create();
    server
        .mock("GET", format!("{GH}/search/issues").as_str())
        .match_query(Matcher::Any)
        .match_header("authorization", "Bearer new")
        .with_body(json!({"items": [{"number": 3, "title": "Broken", "user": {"login": "bob"}, "updated_at": "2024-01-02T03:04:05Z", "repository_url": "https://api.github.com/repos/acme/lib"}]}).to_string())
        .create();
    let run = repos(&root, &server, &["issues", "acme", "--host=github"]);
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(
        run.out
            .contains("| acme/lib | #3 | Broken | bob    | 2024-01-02 03:04 |"),
        "{}",
        run.out
    );
    let saved = std::fs::read_to_string(root.join("home/.repos-cli/config.json")).unwrap();
    assert!(saved.contains("\"refresh_token\": \"r1\""), "{saved}");
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A bare repo with one commit, as a file:// URL.
fn upstream(root: &Path, name: &str) -> String {
    let src = root.join(format!("{name}-src"));
    std::fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "-q"]);
    std::fs::write(src.join("README.md"), "hi").unwrap();
    git(&src, &["add", "."]);
    git(
        &src,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    let bare = root.join(format!("{name}.git"));
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    format!(
        "file:///{}",
        bare.display()
            .to_string()
            .replace('\\', "/")
            .trim_start_matches('/')
    )
}

#[test]
fn pulls_every_repo_under_a_folder() {
    let root = tmp();
    let url = upstream(&root, "ok");
    let work = root.join("work");
    git(&work, &["clone", "-q", &url, "repo-ok"]);
    std::fs::create_dir_all(work.join("repo-bad")).unwrap();
    git(&work.join("repo-bad"), &["init", "-q"]);
    std::fs::create_dir_all(work.join("not-a-repo")).unwrap();

    let run = repos_in(&root, None, &["pull"], "");
    assert_eq!(run.code, 1, "{}", run.out);
    assert!(run.out.contains("  repo-bad ...."), "{}", run.out);
    assert!(run.out.contains("FAIL"), "{}", run.out);
    assert!(run.out.contains("DONE"), "{}", run.out);
    assert!(
        run.out.contains("  INFO  2 repos processed, 1 failed."),
        "{}",
        run.out
    );

    let run = repos_in(
        &root,
        None,
        &["pull", root.join("home").to_str().unwrap()],
        "",
    );
    assert_eq!(run.code, 0);
    assert!(
        run.out
            .contains("  WARN  No git repositories found directly under"),
        "{}",
        run.out
    );
}

#[test]
fn clones_one_repo_or_every_repo_of_an_owner() {
    let root = tmp();
    let one = upstream(&root, "one");
    let two = upstream(&root, "two");

    let dest = root.join("work").join("single");
    std::fs::create_dir_all(&dest).unwrap();
    let run = repos_in(
        &root,
        None,
        &["clone", &one, &format!("--path={}", dest.display())],
        "",
    );
    assert_eq!(run.code, 0);
    assert!(
        run.out.contains(&format!("  Cloning {one} ")),
        "{}",
        run.out
    );
    assert!(dest.join(".git").is_dir());

    let run = repos_in(&root, None, &["clone", "acme/x"], "");
    assert!(
        run.out.contains("Could not determine the git host"),
        "{}",
        run.out
    );

    github_login(&root);
    let mut server = Server::new();
    owner_repos(
        &mut server,
        "acme",
        json!([
            {"name": "one", "owner": {"login": "acme"}, "ssh_url": one},
            {"name": "two", "owner": {"login": "acme"}, "ssh_url": two}
        ]),
    );
    let all = root.join("work").join("all");
    std::fs::create_dir_all(&all).unwrap();
    let args = [
        "clone",
        "acme",
        "--host=github",
        &format!("--path={}", all.display()),
    ];
    let run = repos(&root, &server, &args);
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(all.join("one/.git").is_dir() && all.join("two/.git").is_dir());
    // Running it again pulls instead of cloning.
    let run = repos(&root, &server, &args);
    assert_eq!(run.out.matches("DONE").count(), 2, "{}", run.out);
}
