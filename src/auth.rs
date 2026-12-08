//! Saved credentials (`~/.repos-cli/config.json`, the file the PHP version
//! wrote) and the client factory.

use crate::api::{Api, DeviceAuth, GitHost};
use crate::{get, int, text};
use serde_json::{Map, Value};
use std::path::PathBuf;

pub const DEFAULT_PROFILE: &str = "default";

/// Home directory the way the PHP version resolved it: HOME, then USERPROFILE,
/// then HOMEDRIVE+HOMEPATH, then `~`.
fn home() -> String {
    let var = |k: &str| std::env::var(k).ok();
    var("HOME")
        .or_else(|| var("USERPROFILE"))
        .or_else(|| Some(format!("{}{}", var("HOMEDRIVE")?, var("HOMEPATH")?)))
        .unwrap_or_else(|| "~".into())
}

pub fn config_path() -> PathBuf {
    let sep = std::path::MAIN_SEPARATOR;
    PathBuf::from(format!("{}{sep}.repos-cli{sep}config.json", home()))
}

/// host => profile => credential data (token, username, ...).
#[derive(Default, Debug)]
pub struct Credentials {
    hosts: Map<String, Value>,
}

impl Credentials {
    /// Accepts the `{host: {profile: {...}}}` shape and the pre-profile
    /// `{host: {...}}` one, read as the "default" profile (migrated on save).
    pub fn from_value(data: &Value) -> Self {
        let hosts = get(data, "hosts")
            .and_then(Value::as_object)
            .map(|hosts| {
                hosts
                    .iter()
                    .map(|(host, profiles)| {
                        let flat = profiles
                            .as_object()
                            .is_some_and(|p| p.values().all(|v| !v.is_object() && !v.is_array()));
                        let profiles = if flat {
                            let mut m = Map::new();
                            m.insert(DEFAULT_PROFILE.into(), profiles.clone());
                            Value::Object(m)
                        } else {
                            profiles.clone()
                        };
                        (host.clone(), profiles)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { hosts }
    }

    pub fn to_value(&self) -> Value {
        let mut data = Map::new();
        data.insert("hosts".into(), Value::Object(self.hosts.clone()));
        Value::Object(data)
    }

    pub fn is_valid(&self) -> bool {
        !self.hosts.is_empty()
    }

    pub fn for_host(&self, host: GitHost, profile: &str) -> Option<&Map<String, Value>> {
        self.hosts.get(host.value())?.get(profile)?.as_object()
    }

    pub fn profiles_for(&self, host: GitHost) -> Vec<(String, Map<String, Value>)> {
        self.hosts
            .get(host.value())
            .and_then(Value::as_object)
            .map(|p| {
                p.iter()
                    .map(|(name, data)| {
                        (name.clone(), data.as_object().cloned().unwrap_or_default())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn with_host(mut self, host: GitHost, data: &[(&str, String)], profile: &str) -> Self {
        let entry = self
            .hosts
            .entry(host.value())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let data = data
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.clone())))
            .collect();
        entry
            .as_object_mut()
            .expect("just made an object")
            .insert(profile.into(), Value::Object(data));
        self
    }
}

/// The saved credentials; None when the file is missing, malformed or empty.
pub fn load() -> Option<Credentials> {
    let data: Value = serde_json::from_slice(&std::fs::read(config_path()).ok()?).ok()?;
    if !(data.is_object() || data.is_array()) {
        return None;
    }
    let credentials = Credentials::from_value(&data);
    credentials.is_valid().then_some(credentials)
}

pub fn save(credentials: &Credentials) -> std::io::Result<()> {
    let path = config_path();
    if let Some(dir) = path.parent().filter(|d| !d.is_dir()) {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;
    }
    std::fs::write(&path, crate::php_json_pretty(&credentials.to_value()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn save_host(host: GitHost, data: &[(&str, String)], profile: &str) -> Result<(), String> {
    let credentials = load().unwrap_or_default().with_host(host, data, profile);
    save(&credentials).map_err(|e| format!("Could not write {}: {e}", config_path().display()))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `expires_at` for a token response (`time() + expires_in`, or empty).
pub fn expires_at(token: &Value) -> String {
    get(token, "expires_in").map_or(String::new(), |v| (now() + int(v)).to_string())
}

/// A client for the saved credential of a host/profile, refreshing an expired
/// device-flow token first.
pub fn make(host: GitHost, profile: &str) -> Result<Api, String> {
    let field = |data: &Map<String, Value>, key: &str| {
        data.get(key)
            .filter(|v| !v.is_null())
            .map(text)
            .unwrap_or_default()
    };
    let mut data = load()
        .and_then(|c| c.for_host(host, profile).cloned())
        .filter(|d| !d.is_empty())
        .ok_or_else(|| {
            let hint = if profile == DEFAULT_PROFILE {
                String::new()
            } else {
                format!(" (profile '{profile}')")
            };
            format!(
                "Not authenticated with {}{hint}. Run 'auth:{}:login' first.",
                host.label(),
                host.value()
            )
        })?;

    let refresh = field(&data, "refresh_token");
    let expires = field(&data, "expires_at");
    if crate::php_truthy(&refresh)
        && crate::php_truthy(&expires)
        && crate::php_int(&expires) <= now()
    {
        let auth = DeviceAuth::for_host(host)
            .ok_or_else(|| format!("No device flow refresh available for {}.", host.label()))?;
        let token = auth.refresh_token(&refresh)?;
        let fresh = [
            (
                "token",
                get(&token, "access_token").map(text).unwrap_or_default(),
            ),
            (
                "refresh_token",
                get(&token, "refresh_token").map_or(refresh, text),
            ),
            ("expires_at", expires_at(&token)),
        ];
        save_host(host, &fresh, profile)?;
        data = fresh
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.clone())))
            .collect();
    }

    Ok(match host {
        GitHost::Bitbucket => {
            Api::bitbucket(&field(&data, "username"), &field(&data, "app_password"))
        }
        _ => Api::new(host, &field(&data, "token")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_per_host_credentials() {
        let credentials = Credentials::default()
            .with_host(
                GitHost::Github,
                &[("token", "gh-token".into())],
                DEFAULT_PROFILE,
            )
            .with_host(
                GitHost::Bitbucket,
                &[
                    ("username", "alice@example.com".into()),
                    ("app_password", "secret".into()),
                ],
                DEFAULT_PROFILE,
            );
        let restored = Credentials::from_value(&credentials.to_value());
        assert_eq!(
            Value::Object(
                restored
                    .for_host(GitHost::Github, "default")
                    .unwrap()
                    .clone()
            ),
            json!({"token": "gh-token"})
        );
        assert_eq!(
            Value::Object(
                restored
                    .for_host(GitHost::Bitbucket, "default")
                    .unwrap()
                    .clone()
            ),
            json!({"username": "alice@example.com", "app_password": "secret"})
        );
        assert!(restored.for_host(GitHost::Gitlab, "default").is_none());
        assert!(restored.is_valid());
        assert!(!Credentials::default().is_valid());
    }

    #[test]
    fn keeps_named_profiles_apart() {
        let credentials = Credentials::default()
            .with_host(
                GitHost::Github,
                &[("token", "personal".into())],
                DEFAULT_PROFILE,
            )
            .with_host(GitHost::Github, &[("token", "work".into())], "work");
        let names: Vec<String> = credentials
            .profiles_for(GitHost::Github)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["default", "work"]);
        assert_eq!(
            credentials.for_host(GitHost::Github, "work").unwrap()["token"],
            "work"
        );
    }

    #[test]
    fn migrates_a_flat_credential_to_the_default_profile() {
        let restored = Credentials::from_value(&json!({"hosts": {"github": {"token": "legacy"}}}));
        assert_eq!(
            restored.for_host(GitHost::Github, "default").unwrap()["token"],
            "legacy"
        );
    }
}
