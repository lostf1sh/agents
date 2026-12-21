use crate::config::UserConfig;
use crate::model::HarnessSpec;
use anyhow::{Context, Result};
use serde::Deserialize;

const BUILTIN_REGISTRY_TOML: &str = include_str!("../registry/harnesses.toml");

#[derive(Debug, Deserialize)]
struct RegistryFile {
    harnesses: Vec<HarnessSpec>,
}

pub fn load_builtin_registry() -> Result<Vec<HarnessSpec>> {
    let parsed: RegistryFile = toml::from_str(BUILTIN_REGISTRY_TOML)
        .context("failed to parse built-in registry/harnesses.toml")?;
    Ok(parsed.harnesses)
}

pub fn load_effective_registry(config: &UserConfig) -> Result<Vec<HarnessSpec>> {
    let mut harnesses = load_builtin_registry()?;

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
        anyhow::bail!(
            "unknown harness(es): {}. Run `agents list --all` to see supported names.",
            unknown.join(", ")
        );
    }

    Ok(matched)
}
