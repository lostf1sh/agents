use crate::model::{
    HarnessCategory, HarnessSpec, InstallMethod, InstallSpec, PackageSources, SelfUpdateSpec,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Optional custom URL for `agents registry update`.
    pub registry_url: Option<String>,
    /// Base64 Ed25519 public key that signs `registry_url` (defaults to the official key).
    pub registry_public_key: Option<String>,
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessOverride>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            concurrency: default_concurrency(),
            timeout_secs: default_timeout_secs(),
            exclude: Vec::new(),
            registry_url: None,
            registry_public_key: None,
            harnesses: BTreeMap::new(),
        }
    }
}

fn default_concurrency() -> usize {
    6
}

fn default_timeout_secs() -> u64 {
    180
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessOverride {
    pub name: Option<String>,
    pub category: Option<HarnessCategory>,
    pub aliases: Option<Vec<String>>,
    pub binaries: Option<Vec<String>>,
    pub homepage: Option<String>,
    pub version_args: Option<Vec<String>>,
    pub version_regex: Option<String>,
    pub version_match: Option<String>,
    pub self_update: Option<SelfUpdateSpec>,
    pub plugin_update: Option<Vec<String>>,
    pub packages: Option<PackageSources>,
    pub install: Option<InstallSpec>,
    pub version_cmd: Option<Vec<String>>,
    pub update_cmd: Option<Vec<String>>,
    pub disabled: Option<bool>,
    pub method: Option<InstallMethod>,
    /// Hold the harness at this exact version.
    pub pin: Option<String>,
}

impl HarnessOverride {
    pub fn apply_to(&self, spec: &mut HarnessSpec) {
        if let Some(v) = &self.name {
            spec.name = v.clone();
        }
        if let Some(v) = self.category {
            spec.category = v;
        }
        if let Some(v) = &self.aliases {
            spec.aliases = v.clone();
        }
        if let Some(v) = &self.binaries {
            spec.binaries = v.clone();
        }
        if let Some(v) = &self.homepage {
            spec.homepage = Some(v.clone());
        }
        if let Some(v) = &self.version_args {
            spec.version_args = v.clone();
        }
        if let Some(v) = &self.version_regex {
            spec.version_regex = Some(v.clone());
        }
        if let Some(v) = &self.version_match {
            spec.version_match = Some(v.clone());
        }
        if let Some(v) = &self.self_update {
            spec.self_update = Some(v.clone());
        }
        if let Some(v) = &self.plugin_update {
            spec.plugin_update = Some(v.clone());
        }
        if let Some(p) = &self.packages {
            if p.npm.is_some() {
                spec.packages.npm = p.npm.clone();
            }
            if p.brew_formula.is_some() {
                spec.packages.brew_formula = p.brew_formula.clone();
            }
            if p.brew_cask.is_some() {
                spec.packages.brew_cask = p.brew_cask.clone();
            }
            if p.pypi.is_some() {
                spec.packages.pypi = p.pypi.clone();
            }
            if p.cargo.is_some() {
                spec.packages.cargo = p.cargo.clone();
            }
            if p.github.is_some() {
                spec.packages.github = p.github.clone();
            }
            if p.scoop.is_some() {
                spec.packages.scoop = p.scoop.clone();
            }
            if p.winget.is_some() {
                spec.packages.winget = p.winget.clone();
            }
            if p.needs_postinstall {
                spec.packages.needs_postinstall = true;
            }
        }
        if let Some(i) = &self.install {
            if !i.prefer.is_empty() {
                spec.install.prefer = i.prefer.clone();
            }
            if i.unix_script.is_some() {
                spec.install.unix_script = i.unix_script.clone();
            }
            if i.windows_script.is_some() {
                spec.install.windows_script = i.windows_script.clone();
            }
        }
        if let Some(v) = &self.version_cmd {
            spec.version_cmd = Some(v.clone());
        }
        if let Some(v) = &self.update_cmd {
            spec.update_cmd = Some(v.clone());
        }
        if let Some(v) = &self.pin {
            spec.pin = Some(v.clone());
        }
        if let Some(v) = self.disabled {
            spec.disabled = v;
        }
        if let Some(v) = self.method {
            spec.method_override = Some(v);
        }
    }

    pub fn into_custom_spec(&self, id: &str) -> HarnessSpec {
        let binaries = self
            .binaries
            .clone()
            .unwrap_or_else(|| vec![id.to_string()]);
        HarnessSpec {
            id: id.to_string(),
            name: self.name.clone().unwrap_or_else(|| id.to_string()),
            category: self.category.unwrap_or_default(),
            aliases: self.aliases.clone().unwrap_or_default(),
            binaries,
            homepage: self.homepage.clone(),
            changelog_repo: None,
            version_args: self
                .version_args
                .clone()
                .unwrap_or_else(|| vec!["--version".to_string()]),
            version_regex: self.version_regex.clone(),
            version_match: self.version_match.clone(),
            self_update: self.self_update.clone(),
            plugin_update: self.plugin_update.clone(),
            packages: self.packages.clone().unwrap_or_default(),
            install: self.install.clone().unwrap_or_default(),
            version_cmd: self.version_cmd.clone(),
            uninstall_paths: Vec::new(),
            update_cmd: self.update_cmd.clone(),
            disabled: self.disabled.unwrap_or(false),
            method_override: self.method,
            pin: self.pin.clone(),
        }
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(custom) = env::var("AGENTS_CONFIG")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }

    #[cfg(windows)]
    {
        if let Some(dirs) = directories::ProjectDirs::from("", "", "agents") {
            return dirs.config_dir().join("config.toml");
        }
    }

    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("agents").join("config.toml");
    }

    if let Some(base) = directories::BaseDirs::new() {
        return base
            .home_dir()
            .join(".config")
            .join("agents")
            .join("config.toml");
    }

    PathBuf::from("agents.toml")
}

pub fn load_config(path: &Path) -> Result<UserConfig> {
    if !path.exists() {
        return Ok(UserConfig::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;
    let mut cfg: UserConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse TOML in {}", path.display()))?;
    for (id, harness) in &mut cfg.harnesses {
        if let Some(pin) = &mut harness.pin {
            *pin = normalize_version(pin)
                .with_context(|| format!("invalid pin for `{id}` in {}", path.display()))?;
        }
    }
    Ok(cfg)
}

/// Validate a user-supplied version and strip a leading `v` (`v1.2.3` -> `1.2.3`).
pub fn normalize_version(raw: &str) -> Result<String> {
    let version = raw.trim();
    let version = version
        .strip_prefix('v')
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(version);
    let valid = version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
    if !valid {
        bail!("`{raw}` is not a valid version (expected something like `1.2.3`)");
    }
    Ok(version.to_string())
}

/// Set (`Some`) or remove (`None`) a harness pin, leaving the rest of config.toml untouched.
/// Returns false if there was nothing to remove.
pub fn write_pin(path: &Path, id: &str, version: Option<&str>) -> Result<bool> {
    let raw = if path.exists() {
        fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?
    } else {
        String::new()
    };
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .with_context(|| format!("failed to parse TOML in {}", path.display()))?;

    let not_a_table = || format!("`harnesses` in {} is not a table", path.display());
    if version.is_some() && !doc.contains_key("harnesses") {
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        doc.insert("harnesses", toml_edit::Item::Table(parent));
    }
    let Some(harnesses) = doc.get_mut("harnesses") else {
        return Ok(false);
    };
    let harnesses = harnesses.as_table_like_mut().with_context(not_a_table)?;
    let key = harnesses
        .iter()
        .map(|(k, _)| k.to_string())
        .find(|k| k.eq_ignore_ascii_case(id))
        .unwrap_or_else(|| id.to_string());

    match version {
        Some(version) => {
            if !harnesses.contains_key(&key) {
                harnesses.insert(&key, toml_edit::Item::Table(toml_edit::Table::new()));
            }
            harnesses
                .get_mut(&key)
                .and_then(|h| h.as_table_like_mut())
                .with_context(not_a_table)?
                .insert("pin", toml_edit::value(version));
        }
        None => {
            let Some(entry) = harnesses.get_mut(&key).and_then(|h| h.as_table_like_mut()) else {
                return Ok(false);
            };
            if entry.remove("pin").is_none() {
                return Ok(false);
            }
            if entry.is_empty() {
                harnesses.remove(&key);
            }
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    fs::write(path, doc.to_string())
        .with_context(|| format!("failed to write config file {}", path.display()))?;
    Ok(true)
}

pub fn starter_config_template() -> &'static str {
    r#"# agents CLI configuration
# Location: ~/.config/agents/config.toml (override with AGENTS_CONFIG)

# Maximum concurrent updates (package-manager locks are serialized automatically)
concurrency = 6

# Timeout per harness update command in seconds
timeout_secs = 180

# Harnesses to skip during `agents update` (still updated if named explicitly)
exclude = []

# Override a built-in harness:
# [harnesses.amp]
# method = "npm"
# disabled = false
# pin = "1.2.3"        # hold at an exact version (or run `agents pin amp@1.2.3`)

# Or define a custom agent harness:
# [harnesses.my-agent]
# name = "My Agent"
# binaries = ["my-agent"]
# version_args = ["--version"]
# update_cmd = ["my-agent", "self-update"]
# [harnesses.my-agent.packages]
# npm = "@example/my-agent"
"#
}

pub fn write_starter_config(path: &Path, force: bool) -> Result<bool> {
    if path.exists() && !force {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    fs::write(path, starter_config_template())
        .with_context(|| format!("failed to write config file {}", path.display()))?;
    Ok(true)
}
