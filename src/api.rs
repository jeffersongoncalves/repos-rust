//! REST clients for GitHub, GitLab and Bitbucket (the PHP HostClient
//! implementations), plus the OAuth device flow.

use crate::{get, int, text, truthy};
use serde_json::{Map, Value, json};
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GitHost {
    Github,
    Gitlab,
    Bitbucket,
}

impl GitHost {
    pub const ALL: [GitHost; 3] = [GitHost::Github, GitHost::Gitlab, GitHost::Bitbucket];

    pub fn value(self) -> &'static str {
        match self {
            GitHost::Github => "github",
            GitHost::Gitlab => "gitlab",
            GitHost::Bitbucket => "bitbucket",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GitHost::Github => "GitHub",
            GitHost::Gitlab => "GitLab",
            GitHost::Bitbucket => "Bitbucket",
        }
    }

    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.value() == value)
    }

    fn remote_domain(self) -> &'static str {
        match self {
            GitHost::Github => "github.com",
            GitHost::Gitlab => "gitlab.com",
            GitHost::Bitbucket => "bitbucket.org",
        }
    }

    pub fn ssh_url(self, owner: &str, repo: &str) -> String {
        format!("git@{}:{owner}/{repo}.git", self.remote_domain())
    }

    pub fn from_remote_domain(domain: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|h| domain.contains(h.remote_domain()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Repo {
    pub owner: String,
    pub name: String,
    pub ssh_url: String,
    pub default_branch: Option<String>,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub archived: bool,
    pub fork: bool,
}

impl Repo {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

pub struct Issue {
    pub number: i64,
    pub title: String,
    pub author: Option<String>,
    pub updated_at: Option<String>,
    pub repo: String,
}

/// An HTTP error (status 0 for network failures), like the PHP ApiException.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// Human-readable message from an error body: `error.message`, `error`,
/// `message`, `errorMessages`, else `HTTP <status>`.
fn error_message(status: u16, body: &Value) -> String {
    let string = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    string(body.get("error").and_then(|e| e.get("message")))
        .or_else(|| string(body.get("error")))
        .or_else(|| string(body.get("message")))
        .or_else(|| {
            body.get("errorMessages")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(text).collect::<Vec<_>>().join("; "))
        })
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| format!("HTTP {status}"))
}

/// `https://host/path`, or `$REPOS_TEST_BASE_URL/host/path` so tests can send
/// every host to one local mock server.
pub fn resolve(url: &str) -> String {
    match std::env::var("REPOS_TEST_BASE_URL") {
        Ok(base) if !base.is_empty() => match url.split_once("://") {
            Some((_, rest)) => format!("{}/{rest}", base.trim_end_matches('/')),
            None => url.to_string(),
        },
        _ => url.to_string(),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into()
}

fn decode(text: &str) -> Value {
    match serde_json::from_str(text) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
        _ => Value::Object(Map::new()),
    }
}

type Query = Vec<(&'static str, String)>;

pub struct Api {
    pub host: GitHost,
    base: String,
    authorization: String,
    agent: ureq::Agent,
}

impl Api {
    pub fn new(host: GitHost, token: &str) -> Self {
        let base = match host {
            GitHost::Github => "https://api.github.com",
            GitHost::Gitlab => "https://gitlab.com/api/v4",
            GitHost::Bitbucket => "https://api.bitbucket.org/2.0",
        };
        Self {
            host,
            base: base.into(),
            authorization: format!("Bearer {token}"),
            agent: agent(),
        }
    }

    pub fn bitbucket(username: &str, password: &str) -> Self {
        use base64::Engine;
        let mut api = Self::new(GitHost::Bitbucket, "");
        api.authorization = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
        );
        api
    }

    fn once(
        &self,
        method: &str,
        path: &str,
        query: &Query,
        body: Option<&Value>,
    ) -> ApiResult<Value> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            resolve(path)
        } else {
            format!("{}/{path}", resolve(&self.base))
        };
        let query = query.iter().map(|(k, v)| (*k, v.as_str()));
        let response = if method == "POST" {
            self.agent
                .post(&url)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .header("Authorization", &self.authorization)
                .query_pairs(query)
                .send(body.map(Value::to_string).unwrap_or_default())
        } else {
            self.agent
                .get(&url)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .header("Authorization", &self.authorization)
                .query_pairs(query)
                .call()
        };
        let failed = |e: ureq::Error| ApiError {
            status: 0,
            message: format!("HTTP request failed: {e}"),
        };
        let mut response = response.map_err(failed)?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_string()
            .map_err(failed)?;
        if status >= 400 {
            let body = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(ApiError {
                status,
                message: error_message(status, &body),
            });
        }
        Ok(decode(&text))
    }

    /// GitHub retries network errors and 5xx a couple of times: a long audit
    /// makes hundreds of calls, and one dropped connection shouldn't fail it.
    fn request(
        &self,
        method: &str,
        path: &str,
        query: &Query,
        body: Option<&Value>,
    ) -> ApiResult<Value> {
        let mut attempt = 1;
        loop {
            match self.once(method, path, query, body) {
                Err(e)
                    if self.host == GitHost::Github
                        && attempt < 3
                        && (e.status == 0 || e.status >= 500) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(500 * attempt));
                    attempt += 1;
                }
                result => return result,
            }
        }
    }

    pub fn get(&self, path: &str, query: Query) -> ApiResult<Value> {
        self.request("GET", path, &query, None)
    }

    fn post(&self, path: &str, body: &Value) -> ApiResult<Value> {
        self.request("POST", path, &vec![], Some(body))
    }

    /// Page-number pagination of a list endpoint (GitHub, GitLab).
    fn paged_list(&self, path: &str, query: Query) -> ApiResult<Vec<Value>> {
        self.pages(path, query, crate::values)
    }

    /// Page-number pagination of a search endpoint (`items`).
    fn search(&self, q: String) -> ApiResult<Vec<Value>> {
        self.pages("search/issues", vec![("q", q)], |page| {
            get(page, "items").map(crate::values).unwrap_or_default()
        })
    }

    fn pages(
        &self,
        path: &str,
        query: Query,
        items: impl Fn(&Value) -> Vec<Value>,
    ) -> ApiResult<Vec<Value>> {
        let mut results = Vec::new();
        for page in 1.. {
            let mut q = query.clone();
            q.push(("per_page", "100".into()));
            if page > 1 {
                q.push(("page", page.to_string()));
            }
            let found = items(&self.get(path, q)?);
            let done = found.len() < 100;
            results.extend(found);
            if done {
                break;
            }
        }
        Ok(results)
    }

    /// Bitbucket's cursor pagination (`values` + an absolute `next` URL).
    fn bitbucket_pages(&self, path: &str, query: Query) -> ApiResult<Vec<Value>> {
        let mut results = Vec::new();
        let (mut path, mut query) = (path.to_string(), query);
        loop {
            let page = self.get(&path, query)?;
            results.extend(get(&page, "values").map(crate::values).unwrap_or_default());
            match page.get("next").and_then(Value::as_str) {
                Some(next) => (path, query) = (next.to_string(), vec![]),
                None => return Ok(results),
            }
        }
    }

    pub fn current_username(&self) -> ApiResult<String> {
        let key = if self.host == GitHost::Github {
            "login"
        } else {
            "username"
        };
        Ok(get(&self.get("user", vec![])?, key)
            .map(text)
            .unwrap_or_default())
    }

    pub fn list_repos(&self, owner: &str) -> ApiResult<Vec<Repo>> {
        match self.host {
            GitHost::Github => self.github_repos(owner),
            GitHost::Gitlab => {
                let ns = encode(owner);
                let data = match self.paged_list(
                    &format!("groups/{ns}/projects"),
                    vec![("include_subgroups", "true".into())],
                ) {
                    Err(e) if e.status == 404 => {
                        self.paged_list(&format!("users/{ns}/projects"), vec![])?
                    }
                    other => other?,
                };
                Ok(data
                    .iter()
                    .map(|p| Repo {
                        owner: owner.into(),
                        name: str_of(p, "path"),
                        ssh_url: str_of(p, "ssh_url_to_repo"),
                        default_branch: get(p, "default_branch").map(text),
                        ..Repo::default()
                    })
                    .collect())
            }
            GitHost::Bitbucket => {
                let data = self.bitbucket_pages(
                    &format!("repositories/{owner}"),
                    vec![("pagelen", "100".into())],
                )?;
                Ok(data
                    .iter()
                    .map(|r| Repo {
                        owner: owner.into(),
                        name: str_of(r, "slug"),
                        ssh_url: r
                            .pointer("/links/clone")
                            .map(crate::values)
                            .unwrap_or_default()
                            .iter()
                            .find(|c| c.get("name").and_then(Value::as_str) == Some("ssh"))
                            .map(|c| str_of(c, "href"))
                            .unwrap_or_default(),
                        default_branch: r
                            .pointer("/mainbranch/name")
                            .filter(|v| !v.is_null())
                            .map(text),
                        ..Repo::default()
                    })
                    .collect())
            }
        }
    }

    fn github_repos(&self, owner: &str) -> ApiResult<Vec<Repo>> {
        // Tokens without user scope (GitHub Actions' GITHUB_TOKEN) can't call
        // /user: fall back to the owner's public listing instead of failing.
        let login = self.current_username().unwrap_or_default();
        let data = if login.eq_ignore_ascii_case(owner) {
            self.paged_list("user/repos", vec![("affiliation", "owner".into())])?
        } else {
            match self.paged_list(&format!("orgs/{owner}/repos"), vec![]) {
                Err(e) if e.status == 404 => {
                    self.paged_list(&format!("users/{owner}/repos"), vec![])?
                }
                other => other?,
            }
        };
        Ok(data
            .iter()
            .map(|r| Repo {
                owner: r
                    .pointer("/owner/login")
                    .filter(|v| !v.is_null())
                    .map_or_else(|| owner.to_string(), text),
                name: str_of(r, "name"),
                ssh_url: str_of(r, "ssh_url"),
                default_branch: get(r, "default_branch").map(text),
                description: get(r, "description").map(text),
                homepage: get(r, "homepage").map(text),
                archived: get(r, "archived").is_some_and(truthy),
                fork: get(r, "fork").is_some_and(truthy),
            })
            .collect())
    }

    pub fn list_open_issues(&self, owner: &str, repo: &str) -> ApiResult<Vec<Issue>> {
        let full = format!("{owner}/{repo}");
        let issue = |number: &str, url_author: &str, updated: &str, i: &Value| Issue {
            number: get(i, number).map(int).unwrap_or(0),
            title: str_of(i, "title"),
            author: i.pointer(url_author).filter(|v| !v.is_null()).map(text),
            updated_at: get(i, updated).map(text),
            repo: full.clone(),
        };
        Ok(match self.host {
            GitHost::Github => self
                .paged_list(
                    &format!("repos/{owner}/{repo}/issues"),
                    vec![("state", "open".into())],
                )?
                .iter()
                .filter(|i| i.get("pull_request").is_none_or(Value::is_null))
                .map(|i| issue("number", "/user/login", "updated_at", i))
                .collect(),
            GitHost::Gitlab => self
                .paged_list(
                    &format!("projects/{}/issues", encode(&full)),
                    vec![("state", "opened".into())],
                )?
                .iter()
                .map(|i| issue("iid", "/author/username", "updated_at", i))
                .collect(),
            GitHost::Bitbucket => match self.bitbucket_pages(
                &format!("repositories/{owner}/{repo}/issues"),
                vec![
                    ("q", "state = \"new\" OR state = \"open\"".into()),
                    ("pagelen", "100".into()),
                ],
            ) {
                // Issue tracker not enabled for this repo.
                Err(_) => vec![],
                Ok(data) => data
                    .iter()
                    .map(|i| issue("id", "/reporter/display_name", "updated_on", i))
                    .collect(),
            },
        })
    }

    /// Open issues across every repo of an org/user in one search (GitHub).
    pub fn search_open_issues(&self, owner: &str, qualifier: &str) -> ApiResult<Vec<Issue>> {
        Ok(self
            .search(format!("{qualifier}:{owner} is:issue is:open"))?
            .iter()
            .map(|i| Issue {
                number: get(i, "number").map(int).unwrap_or(0),
                title: str_of(i, "title"),
                author: i.pointer("/user/login").filter(|v| !v.is_null()).map(text),
                updated_at: get(i, "updated_at").map(text),
                repo: repo_from_url(&str_of(i, "repository_url")),
            })
            .collect())
    }

    pub fn list_branches(&self, owner: &str, repo: &str) -> ApiResult<Vec<String>> {
        Ok(self
            .paged_list(&format!("repos/{owner}/{repo}/branches"), vec![])?
            .iter()
            .map(|b| str_of(b, "name"))
            .collect())
    }

    /// Raw content of a file on the default branch (or on `reference`); None
    /// when it doesn't exist.
    pub fn file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        reference: Option<&str>,
    ) -> ApiResult<Option<String>> {
        use base64::Engine;
        let query = reference.map_or(vec![], |r| vec![("ref", r.to_string())]);
        let file = match self.get(&format!("repos/{owner}/{repo}/contents/{path}"), query) {
            Err(e) if e.status == 404 => return Ok(None),
            other => other?,
        };
        // PHP's base64_decode skips whitespace (GitHub wraps the content).
        let content: String = get(&file, "content")
            .map(text)
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        Ok(base64::engine::general_purpose::STANDARD
            .decode(content)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// Entry names of a folder on the default branch (root when empty); empty
    /// when it doesn't exist or is a file.
    pub fn list_directory(&self, owner: &str, repo: &str, path: &str) -> ApiResult<Vec<String>> {
        let url = format!("repos/{owner}/{repo}/contents/{path}");
        let entries = match self.get(url.trim_end_matches('/'), vec![]) {
            Err(e) if e.status == 404 => return Ok(vec![]),
            other => other?,
        };
        if entries.get("type").is_some_and(|v| !v.is_null()) {
            return Ok(vec![]);
        }
        Ok(crate::values(&entries)
            .iter()
            .map(|e| {
                if e.is_object() {
                    str_of(e, "name")
                } else {
                    String::new()
                }
            })
            .collect())
    }

    /// Every file of the default branch as path => blob SHA, in one call;
    /// empty when the repo is missing or empty.
    pub fn tree_shas(&self, owner: &str, repo: &str) -> ApiResult<Map<String, Value>> {
        let tree = match self.get(
            &format!("repos/{owner}/{repo}/git/trees/HEAD"),
            vec![("recursive", "1".into())],
        ) {
            Err(e) if e.status == 404 || e.status == 409 => return Ok(Map::new()),
            other => other?,
        };
        Ok(get(&tree, "tree")
            .map(crate::values)
            .unwrap_or_default()
            .iter()
            .filter(|e| e.get("type").and_then(Value::as_str) == Some("blob"))
            .map(|e| (str_of(e, "path"), Value::String(str_of(e, "sha"))))
            .collect())
    }

    /// Whether release immutability is on; None when the token can't read it.
    pub fn immutable_releases_enabled(&self, owner: &str, repo: &str) -> ApiResult<Option<bool>> {
        match self.get(&format!("repos/{owner}/{repo}/immutable-releases"), vec![]) {
            Err(e) if e.status == 403 || e.status == 404 => Ok(None),
            Err(e) => Err(e),
            Ok(v) => Ok(Some(get(&v, "enabled").is_some_and(truthy))),
        }
    }

    /// Public, non-archived, non-fork repos still showing GitHub's generated
    /// social preview (GraphQL, 100 repos per call).
    pub fn repos_without_social_preview(&self, owner: &str) -> ApiResult<Vec<String>> {
        let query = "query($owner: String!, $cursor: String) { repositoryOwner(login: $owner) { repositories(first: 100, after: $cursor, ownerAffiliations: OWNER, privacy: PUBLIC, isFork: false) { pageInfo { hasNextPage endCursor } nodes { name isArchived usesCustomOpenGraphImage } } } }";
        let mut names = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let response = self.post(
                "graphql",
                &json!({"query": query, "variables": {"owner": owner, "cursor": cursor}}),
            )?;
            let Some(page) = response
                .pointer("/data/repositoryOwner/repositories")
                .filter(|p| p.is_object() || p.is_array())
            else {
                break;
            };
            for repo in get(page, "nodes").map(crate::values).unwrap_or_default() {
                let archived = get(&repo, "isArchived").is_some_and(truthy);
                let custom = get(&repo, "usesCustomOpenGraphImage").is_none_or(truthy);
                if !archived && !custom {
                    names.push(str_of(&repo, "name"));
                }
            }
            cursor = if page.pointer("/pageInfo/hasNextPage").is_some_and(truthy) {
                page.pointer("/pageInfo/endCursor")
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            if cursor.is_null() {
                break;
            }
        }
        Ok(names)
    }

    /// Failed push runs of the branch's newest commit that has push runs.
    /// Listed without a `status` filter: filtered, GitHub doesn't reliably
    /// return the newest run first.
    pub fn failed_head_runs(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> ApiResult<Vec<(String, String)>> {
        let response = self.get(
            &format!("repos/{owner}/{repo}/actions/runs"),
            vec![
                ("branch", branch.into()),
                ("event", "push".into()),
                ("per_page", "30".into()),
            ],
        )?;
        let runs = get(&response, "workflow_runs")
            .map(crate::values)
            .unwrap_or_default();
        let Some(sha) = runs
            .first()
            .and_then(|r| r.get("head_sha"))
            .and_then(Value::as_str)
        else {
            return Ok(vec![]);
        };
        Ok(runs
            .iter()
            .filter(|r| {
                r.get("head_sha").and_then(Value::as_str) == Some(sha)
                    && failed(r.get("conclusion"))
            })
            .map(|r| (str_of(r, "name"), str_of(r, "html_url")))
            .collect())
    }

    /// Open Dependabot pull requests of an owner whose checks failed:
    /// (repo, number, title, url).
    pub fn failing_dependabot_pulls(
        &self,
        owner: &str,
        qualifier: &str,
    ) -> ApiResult<Vec<(String, i64, String, String)>> {
        let mut failing = Vec::new();
        for item in self.search(format!(
            "{qualifier}:{owner} is:pr is:open author:app/dependabot"
        ))? {
            let repo = repo_from_url(&str_of(&item, "repository_url"));
            let number = get(&item, "number").map(text).unwrap_or_default();
            let pull = self.get(&format!("repos/{repo}/pulls/{number}"), vec![])?;
            let Some(sha) = pull.pointer("/head/sha").filter(|v| !v.is_null()).map(text) else {
                continue;
            };
            let checks = self.get(
                &format!("repos/{repo}/commits/{sha}/check-runs"),
                vec![("per_page", "100".into())],
            )?;
            if get(&checks, "check_runs")
                .map(crate::values)
                .unwrap_or_default()
                .iter()
                .any(|run| failed(run.get("conclusion")))
            {
                failing.push((
                    repo,
                    get(&item, "number").map(int).unwrap_or(0),
                    str_of(&item, "title"),
                    str_of(&item, "html_url"),
                ));
            }
        }
        Ok(failing)
    }
}

fn failed(conclusion: Option<&Value>) -> bool {
    matches!(
        conclusion.and_then(Value::as_str),
        Some("failure" | "timed_out")
    )
}

fn str_of(v: &Value, key: &str) -> String {
    get(v, key).map(text).unwrap_or_default()
}

/// `https://api.github.com/repos/acme/lib` → `acme/lib`.
fn repo_from_url(url: &str) -> String {
    let path = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest.find('/').map_or("", |i| &rest[i..]));
    let path = path.split(['?', '#']).next().unwrap_or_default();
    path.replace("/repos/", "")
        .trim_start_matches('/')
        .to_string()
}

/// PHP's rawurlencode.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// OAuth 2.0 device authorization grant (RFC 8628), GitHub and GitLab.
pub struct DeviceAuth {
    device_code_url: &'static str,
    token_url: &'static str,
    client_id: &'static str,
    scope: &'static str,
}

impl DeviceAuth {
    pub fn for_host(host: GitHost) -> Option<Self> {
        match host {
            GitHost::Github => Some(Self {
                device_code_url: "https://github.com/login/device/code",
                token_url: "https://github.com/login/oauth/access_token",
                client_id: "Ov23liZS6neNvjyr49rt",
                scope: "repo",
            }),
            GitHost::Gitlab => Some(Self {
                device_code_url: "https://gitlab.com/oauth/authorize_device",
                token_url: "https://gitlab.com/oauth/token",
                client_id: "c6a86bd418c9e013bdcc787620a87f285030bddeba2990379c7cf3a39a479dea",
                scope: "read_api",
            }),
            GitHost::Bitbucket => None,
        }
    }

    /// Hosts answer some states with a 4xx (GitLab's authorization_pending),
    /// so the body is read whatever the status.
    fn post(&self, url: &str, data: &[(&str, &str)]) -> Result<Value, String> {
        let mut response = agent()
            .post(&resolve(url))
            .header("Accept", "application/json")
            .send_form(data.iter().copied())
            .map_err(|e| e.to_string())?;
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        Ok(decode(&text))
    }

    pub fn request_device_code(&self) -> Result<Value, String> {
        self.post(
            self.device_code_url,
            &[("client_id", self.client_id), ("scope", self.scope)],
        )
    }

    /// Polls until the user authorizes, or the host reports a terminal error;
    /// honours `slow_down`.
    pub fn poll_for_token(&self, device_code: &str, mut interval: i64) -> Result<Value, String> {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(interval.max(0) as u64));
            let response = self.post(
                self.token_url,
                &[
                    ("client_id", self.client_id),
                    ("device_code", device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
            )?;
            if get(&response, "access_token").is_some() {
                return Ok(response);
            }
            interval = match get(&response, "error").map(text).as_deref() {
                Some("authorization_pending") => interval,
                Some("slow_down") => get(&response, "interval").map_or(interval + 5, int),
                _ => return Err(failure(&response, "Device authorization failed.")),
            };
        }
    }

    pub fn refresh_token(&self, refresh_token: &str) -> Result<Value, String> {
        let response = self.post(
            self.token_url,
            &[
                ("client_id", self.client_id),
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
            ],
        )?;
        if get(&response, "access_token").is_none() {
            return Err(failure(&response, "Could not refresh token."));
        }
        Ok(response)
    }
}

fn failure(response: &Value, default: &str) -> String {
    get(response, "error_description")
        .or_else(|| get(response, "error"))
        .map_or_else(|| default.to_string(), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_remote_domains_and_ssh_urls() {
        assert_eq!(
            GitHost::from_remote_domain("github.com"),
            Some(GitHost::Github)
        );
        assert_eq!(
            GitHost::from_remote_domain("gitlab.com"),
            Some(GitHost::Gitlab)
        );
        assert_eq!(
            GitHost::from_remote_domain("bitbucket.org"),
            Some(GitHost::Bitbucket)
        );
        assert_eq!(GitHost::from_remote_domain("example.com"), None);
        assert_eq!(
            GitHost::Github.ssh_url("acme", "widgets"),
            "git@github.com:acme/widgets.git"
        );
    }

    #[test]
    fn reads_the_repo_from_an_issue_url() {
        assert_eq!(
            repo_from_url("https://api.github.com/repos/acme/ext"),
            "acme/ext"
        );
        assert_eq!(encode("acme/my repo"), "acme%2Fmy%20repo");
    }

    #[test]
    fn extracts_error_messages() {
        assert_eq!(error_message(400, &json!({"error": {"message": "a"}})), "a");
        assert_eq!(
            error_message(404, &json!({"message": "Not Found"})),
            "Not Found"
        );
        assert_eq!(error_message(500, &Value::Null), "HTTP 500");
    }
}
