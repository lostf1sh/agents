use crate::config::normalize_version;
use crate::model::{DetectedHarness, InstallMethod};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MANIFEST_VERSION: u32 = 1;

/// The set of installed harnesses, portable between machines. It names harnesses but carries no
/// commands, so syncing someone else's file can only run what the local registry defines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    #[serde(default, rename = "harness")]
    pub harnesses: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub id: String,
    pub method: Option<InstallMethod>,
    pub version: Option<String>,
    pub pin: Option<String>,
}

impl Manifest {
    /// Describe everything installed. Broken symlinks are not worth recreating.
    pub fn from_detected(detected: &[DetectedHarness]) -> Self {
        Self {
            version: MANIFEST_VERSION,
            harnesses: detected
                .iter()
                .filter(|d| !d.primary.broken_symlink)
                .map(|d| ManifestEntry {
                    id: d.spec.id.clone(),
                    method: (d.primary.method != InstallMethod::Unknown)
                        .then_some(d.primary.method),
                    version: d.version.as_deref().and_then(|v| normalize_version(v).ok()),
                    pin: d.spec.pin.clone(),
                })
                .collect(),
        }
    }

    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self).context("failed to serialize manifest")?;
        Ok(format!(
            "# Written by `agents export`. Recreate this setup with `agents sync <file>`.\n{body}"
        ))
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let mut manifest: Self = toml::from_str(raw).context("failed to parse manifest TOML")?;
        if manifest.version != MANIFEST_VERSION {
            bail!(
                "manifest version {} is not supported (expected {MANIFEST_VERSION}); update `agents`",
                manifest.version
            );
        }
        for entry in &mut manifest.harnesses {
            for version in [&mut entry.version, &mut entry.pin].into_iter().flatten() {
                *version = normalize_version(version)
                    .with_context(|| format!("invalid version for `{}`", entry.id))?;
            }
        }
        Ok(manifest)
    }
}
