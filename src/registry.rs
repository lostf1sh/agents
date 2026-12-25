use crate::config::UserConfig;
use crate::model::HarnessSpec;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const BUILTIN_REGISTRY_TOML: &str = include_str!("../registry/harnesses.toml");

pub const DEFAULT_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/lostf1sh/agents/main/registry/harnesses.toml";

/// Ed25519 key whose private half signs `registry/harnesses.toml` (see `scripts/sign-registry.sh`).
pub const REGISTRY_PUBLIC_KEY: &str = "NsJIpXzOxaFJUIZqpMpS1lADu8+bM/IltfztjcDk9S0=";

#[derive(Debug, Deserialize)]
struct RegistryFile {
    harnesses: Vec<HarnessSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryOrigin {
    Builtin,
    Cache(PathBuf),
}

pub fn registry_cache_path() -> PathBuf {
    if let Ok(custom) = env::var("AGENTS_REGISTRY_CACHE")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }

    #[cfg(windows)]
    {
        if let Some(dirs) = directories::ProjectDirs::from("", "", "agents") {
            return dirs.cache_dir().join("registry.toml");
        }
    }

    if let Ok(xdg) = env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("agents").join("registry.toml");
    }

    if let Some(base) = directories::BaseDirs::new() {
        return base
            .home_dir()
            .join(".cache")
            .join("agents")
            .join("registry.toml");
    }

    PathBuf::from("agents-registry.toml")
}

pub fn parse_and_validate_registry(toml_str: &str) -> Result<Vec<HarnessSpec>> {
    let parsed: RegistryFile =
        toml::from_str(toml_str).context("failed to parse harness registry TOML")?;
    if parsed.harnesses.is_empty() {
        bail!("registry contains no harnesses");
    }
    let mut ids = HashSet::new();
    for h in &parsed.harnesses {
        if h.id.trim().is_empty() {
            bail!("registry entry has empty id");
        }
        if !ids.insert(h.id.to_ascii_lowercase()) {
            bail!("registry contains duplicate harness id `{}`", h.id);
        }
        if h.binaries.is_empty() {
            bail!("registry entry `{}` has no binaries", h.id);
        }
        if let Some(path) = h.uninstall_paths.iter().find(|p| !is_deletable_path(p)) {
            bail!(
                "registry entry `{}` has unsafe uninstall path `{path}`",
                h.id
            );
        }
    }
    Ok(parsed.harnesses)
}

/// Uninstall paths are deleted recursively, so they must sit at least two levels below home.
fn is_deletable_path(path: &str) -> bool {
    path.strip_prefix("~/").is_some_and(|rest| {
        let mut parts = Path::new(rest).components();
        parts.clone().all(|c| matches!(c, Component::Normal(_))) && parts.nth(1).is_some()
    })
}

pub fn load_builtin_registry() -> Result<Vec<HarnessSpec>> {
    parse_and_validate_registry(BUILTIN_REGISTRY_TOML)
        .context("failed to parse built-in registry/harnesses.toml")
}

pub fn load_base_registry_from(cache_path: &Path) -> Result<(Vec<HarnessSpec>, RegistryOrigin)> {
    if cache_path.exists()
        && let Ok(raw) = fs::read_to_string(cache_path)
        && let Ok(harnesses) = parse_and_validate_registry(&raw)
    {
        return Ok((harnesses, RegistryOrigin::Cache(cache_path.to_path_buf())));
    }
    Ok((load_builtin_registry()?, RegistryOrigin::Builtin))
}

pub fn load_effective_registry(config: &UserConfig) -> Result<Vec<HarnessSpec>> {
    let cache_path = registry_cache_path();
    load_effective_registry_with_cache(config, &cache_path)
}

pub fn load_effective_registry_with_cache(
    config: &UserConfig,
    cache_path: &Path,
) -> Result<Vec<HarnessSpec>> {
    let (mut harnesses, _) = load_base_registry_from(cache_path)?;

    // Apply exclude list
    for excluded in &config.exclude {
        for spec in &mut harnesses {
            if spec.matches_query(excluded) {
                spec.disabled = true;
            }
        }
    }

    // Apply overrides or append custom harnesses
    for (id, override_spec) in &config.harnesses {
        if let Some(existing) = harnesses.iter_mut().find(|h| h.id.eq_ignore_ascii_case(id)) {
            override_spec.apply_to(existing);
        } else {
            let mut custom = override_spec.into_custom_spec(id);
            if config.exclude.iter().any(|e| custom.matches_query(e)) {
                custom.disabled = true;
            }
            harnesses.push(custom);
        }
    }

    Ok(harnesses)
}

/// A downloaded registry that passed validation but has not been written to the cache yet.
#[derive(Debug)]
pub struct FetchedRegistry {
    pub harnesses: Vec<HarnessSpec>,
    body: String,
}

/// Check a base64 Ed25519 `signature` over `body` against a base64 public key.
pub fn verify_registry_signature(body: &[u8], signature: &str, public_key: &str) -> Result<()> {
    let key = BASE64
        .decode(public_key.trim())
        .context("registry public key is not valid base64")?;
    let signature = BASE64
        .decode(signature.trim())
        .context("registry signature is not valid base64")?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(body, &signature)
        .map_err(|_| anyhow::anyhow!("registry signature does not match its contents"))
}

/// `<url>.sig`, keeping any query string at the end.
fn signature_url(url: &str) -> String {
    match url.split_once('?') {
        Some((path, query)) => format!("{path}.sig?{query}"),
        None => format!("{url}.sig"),
    }
}

async fn fetch_text(client: &Client, url: &str) -> Result<String> {
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to fetch {url}"))?;
    if !resp.status().is_success() {
        bail!("{url} returned HTTP {}", resp.status());
    }
    resp.text()
        .await
        .with_context(|| format!("failed to read response from {url}"))
}

/// Download and validate a registry. Its install commands get executed later, so it must be signed
/// by `public_key`; `None` skips the check.
pub async fn fetch_registry(url: &str, public_key: Option<&str>) -> Result<FetchedRegistry> {
    let client = Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("agents-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTP client")?;

    let body = fetch_text(&client, url).await?;
    if let Some(key) = public_key {
        let check = match fetch_text(&client, &signature_url(url)).await {
            Ok(signature) => verify_registry_signature(body.as_bytes(), &signature, key),
            Err(e) => Err(e),
        };
        check.context(
            "remote registry is not trusted; local cache unchanged. If it was published minutes ago, retry shortly. \
             For your own registry, set `registry_public_key` or run `agents registry update --allow-unsigned`",
        )?;
    }

    let harnesses = parse_and_validate_registry(&body)
        .context("remote registry failed validation; local cache unchanged")?;
    Ok(FetchedRegistry { harnesses, body })
}

/// Flatten everything in a spec that influences which commands run or files get deleted.
fn executable_fields(spec: &HarnessSpec) -> BTreeMap<String, String> {
    fn flatten(prefix: &str, value: &Value, out: &mut BTreeMap<String, String>) {
        match value {
            Value::Null | Value::Bool(false) => {}
            Value::Array(items) if items.is_empty() => {}
            Value::Array(items) => {
                let items: Vec<String> = items
                    .iter()
                    .map(|i| i.as_str().map_or_else(|| i.to_string(), str::to_string))
                    .collect();
                out.insert(prefix.to_string(), items.join(" "));
            }
            Value::Object(map) => {
                for (key, value) in map {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    flatten(&path, value, out);
                }
            }
            Value::String(s) => {
                out.insert(prefix.to_string(), s.clone());
            }
            other => {
                out.insert(prefix.to_string(), other.to_string());
            }
        }
    }

    let mut value = serde_json::to_value(spec).unwrap_or_default();
    if let Some(map) = value.as_object_mut() {
        for cosmetic in [
            "id",
            "name",
            "category",
            "aliases",
            "homepage",
            "changelog_repo",
        ] {
            map.remove(cosmetic);
        }
    }
    let mut out = BTreeMap::new();
    flatten("", &value, &mut out);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryChange {
    pub harness_id: String,
    pub field: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Field-level differences that change what a registry makes this machine execute.
pub fn diff_registries(old: &[HarnessSpec], new: &[HarnessSpec]) -> Vec<RegistryChange> {
    let index = |specs: &[HarnessSpec]| -> BTreeMap<String, BTreeMap<String, String>> {
        specs
            .iter()
            .map(|s| (s.id.clone(), executable_fields(s)))
            .collect()
    };
    let (old, new) = (index(old), index(new));
    let ids: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();

    let empty = BTreeMap::new();
    let mut changes = Vec::new();
    for id in ids {
        let before = old.get(id).unwrap_or(&empty);
        let after = new.get(id).unwrap_or(&empty);
        let fields: std::collections::BTreeSet<&String> =
            before.keys().chain(after.keys()).collect();
        for field in fields {
            let (o, n) = (before.get(field), after.get(field));
            if o != n {
                changes.push(RegistryChange {
                    harness_id: id.clone(),
                    field: field.clone(),
                    old: o.cloned(),
                    new: n.cloned(),
                });
            }
        }
    }
    changes
}

pub fn store_registry(fetched: &FetchedRegistry, cache_path: &Path) -> Result<()> {
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create cache dir {}", parent.display()))?;
    }
    let tmp_path = cache_path.with_extension("toml.tmp");
    fs::write(&tmp_path, &fetched.body)
        .with_context(|| format!("failed to write temp registry {}", tmp_path.display()))?;
    fs::rename(&tmp_path, cache_path)
        .with_context(|| format!("failed to replace registry cache {}", cache_path.display()))
}

pub fn clear_registry_cache(cache_path: &Path) -> Result<bool> {
    if !cache_path.exists() {
        return Ok(false);
    }
    fs::remove_file(cache_path)
        .with_context(|| format!("failed to remove {}", cache_path.display()))?;
    Ok(true)
}

pub fn resolve_targets<'a>(
    registry: &'a [HarnessSpec],
    names: &[String],
) -> Result<Vec<&'a HarnessSpec>> {
    if names.is_empty() {
        return Ok(registry.iter().collect());
    }

    let mut matched = Vec::new();
    let mut unknown = Vec::new();

    for name in names {
        if let Some(spec) = registry.iter().find(|h| h.matches_query(name)) {
            if !matched.iter().any(|m: &&HarnessSpec| m.id == spec.id) {
                matched.push(spec);
            }
        } else {
            unknown.push(name.as_str());
        }
    }

    if !unknown.is_empty() {
        bail!(
            "unknown harness(es): {}. Run `agents list --all` to see supported names.",
            unknown.join(", ")
        );
    }

    Ok(matched)
}
