use crate::config::UserConfig;
use crate::model::HarnessSpec;
use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const BUILTIN_REGISTRY_TOML: &str = include_str!("../registry/harnesses.toml");

pub const DEFAULT_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/lostf1sh/agents/main/registry/harnesses.toml";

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
    }
    Ok(parsed.harnesses)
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

pub async fn sync_registry(url: &str, cache_path: &Path) -> Result<usize> {
    let client = Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("agents-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTP client")?;

    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to fetch registry from {url}"))?;
    if !resp.status().is_success() {
        bail!("registry fetch failed with HTTP {}", resp.status());
    }
    let body = resp
        .text()
        .await
        .context("failed to read registry response body")?;

    let validated = parse_and_validate_registry(&body)
        .context("remote registry failed validation; local cache unchanged")?;

    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create cache dir {}", parent.display()))?;
    }
    let tmp_path = cache_path.with_extension("toml.tmp");
    fs::write(&tmp_path, &body)
        .with_context(|| format!("failed to write temp registry {}", tmp_path.display()))?;
    fs::rename(&tmp_path, cache_path)
        .with_context(|| format!("failed to replace registry cache {}", cache_path.display()))?;

    Ok(validated.len())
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
