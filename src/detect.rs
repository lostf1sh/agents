use crate::model::{DetectedBinary, DetectedHarness, HarnessSpec, InstallMethod};
use futures::future::join_all;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

/// Normalize path separators to forward slashes for portable substring matching.
fn normalized_lower(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

/// Preserve original case with forward slashes for package name extraction.
fn normalized_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Classify how a binary was installed based on both its PATH entry and canonical target.
pub fn classify_install_method(
    raw_path: &Path,
    resolved_path: &Path,
) -> (InstallMethod, Option<String>) {
    let raw_l = normalized_lower(raw_path);
    let res_l = normalized_lower(resolved_path);
    let res_orig = normalized_path(resolved_path);
    let raw_orig = normalized_path(raw_path);

    // 1. Bun global installs (check before generic node_modules!)
    if raw_l.contains("/.bun/")
        || res_l.contains("/.bun/")
        || res_l.contains("/bun/install/global/")
    {
        let pkg = extract_node_module_package(&res_orig)
            .or_else(|| extract_node_module_package(&raw_orig));
        return (InstallMethod::Bun, pkg);
    }

    // 2. pnpm global installs
    if raw_l.contains("/pnpm/")
        || res_l.contains("/pnpm/")
        || raw_l.contains("/library/pnpm/")
        || res_l.contains("/library/pnpm/")
        || raw_l.contains("/.local/share/pnpm/")
        || res_l.contains("/.local/share/pnpm/")
    {
        let pkg = extract_node_module_package(&res_orig)
            .or_else(|| extract_node_module_package(&raw_orig));
        return (InstallMethod::Pnpm, pkg);
    }

    // 3. Yarn global installs
    if raw_l.contains("/.yarn/")
        || res_l.contains("/.yarn/")
        || raw_l.contains("/yarn/global/")
        || res_l.contains("/yarn/global/")
        || raw_l.contains("/.config/yarn/")
        || res_l.contains("/.config/yarn/")
    {
        let pkg = extract_node_module_package(&res_orig)
            .or_else(|| extract_node_module_package(&raw_orig));
        return (InstallMethod::Yarn, pkg);
    }

    // 4. npm global installs (including /opt/homebrew/lib/node_modules, /usr/local/lib/node_modules,
    //    nvm, fnm, volta, AppData/Roaming/npm). Must be checked BEFORE Homebrew prefix matching!
    if res_l.contains("/node_modules/")
        || raw_l.contains("/node_modules/")
        || raw_l.contains("/appdata/roaming/npm/")
        || res_l.contains("/appdata/roaming/npm/")
    {
        let pkg = extract_node_module_package(&res_orig)
            .or_else(|| extract_node_module_package(&raw_orig));
        return (InstallMethod::Npm, pkg);
    }

    // 5. Homebrew Cask
    if res_l.contains("/caskroom/") || raw_l.contains("/caskroom/") {
        let cask = extract_segment_after(&res_orig, "/Caskroom/")
            .or_else(|| extract_segment_after_ci(&res_orig, "/caskroom/"));
        return (InstallMethod::BrewCask, cask);
    }

    // 6. Homebrew Formula
    if res_l.contains("/cellar/")
        || raw_l.contains("/cellar/")
        || res_l.contains("/homebrew/opt/")
        || raw_l.contains("/homebrew/opt/")
    {
        let formula = extract_segment_after_ci(&res_orig, "/cellar/")
            .or_else(|| extract_segment_after_ci(&res_orig, "/homebrew/opt/"));
        return (InstallMethod::BrewFormula, formula);
    }

    // 7. uv tool installs
    if res_l.contains("/uv/tools/") || raw_l.contains("/uv/tools/") {
        let pkg = extract_segment_after_ci(&res_orig, "/uv/tools/");
        return (InstallMethod::Uv, pkg);
    }

    // 8. pipx installs
    if res_l.contains("/pipx/venvs/") || raw_l.contains("/pipx/venvs/") {
        let pkg = extract_segment_after_ci(&res_orig, "/pipx/venvs/");
        return (InstallMethod::Pipx, pkg);
    }

    // 9. Cargo installs
    if raw_l.contains("/.cargo/bin/") || res_l.contains("/.cargo/bin/") {
        return (InstallMethod::Cargo, None);
    }

    // 10. Windows Scoop / Winget
    if raw_l.contains("/scoop/shims/")
        || res_l.contains("/scoop/apps/")
        || raw_l.contains("/scoop/apps/")
    {
        let pkg = extract_segment_after_ci(&res_orig, "/scoop/apps/");
        return (InstallMethod::Scoop, pkg);
    }
    if raw_l.contains("/winget/") || res_l.contains("/winget/") {
        return (InstallMethod::Winget, None);
    }

    // 11. Standalone / native binary
    (InstallMethod::Standalone, None)
}

pub fn extract_node_module_package(path: &str) -> Option<String> {
    let marker = "/node_modules/";
    let lower = path.to_ascii_lowercase();
    // Use rfind so nested node_modules resolves to the immediate package owning the binary,
    // except skip `.bin` or platform-specific sibling bins if top-level is cleaner.
    let idx = lower.find(marker)?;
    let rest = &path[idx + marker.len()..];
    let mut parts = rest.split('/').filter(|s| !s.is_empty());
    let first = parts.next()?;
    if first.starts_with('@') {
        let second = parts.next()?;
        Some(format!("{first}/{second}"))
    } else if first == ".bin" {
        None
    } else {
        Some(first.to_string())
    }
}

fn extract_segment_after(path: &str, marker: &str) -> Option<String> {
    let idx = path.find(marker)?;
    let rest = &path[idx + marker.len()..];
    rest.split('/').find(|s| !s.is_empty()).map(str::to_string)
}

fn extract_segment_after_ci(path: &str, marker_lower: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find(marker_lower)?;
    let rest = &path[idx + marker_lower.len()..];
    rest.split('/').find(|s| !s.is_empty()).map(str::to_string)
}

pub fn path_entries_from_env() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default()
}

pub fn find_duplicate_path_entries(entries: &[PathBuf]) -> Vec<(PathBuf, usize)> {
    let mut counts: HashMap<PathBuf, usize> = HashMap::new();
    let mut order: Vec<PathBuf> = Vec::new();
    for entry in entries {
        if entry.as_os_str().is_empty() {
            continue;
        }
        let c = counts.entry(entry.clone()).or_insert_with(|| {
            order.push(entry.clone());
            0
        });
        *c += 1;
    }
    order
        .into_iter()
        .filter_map(|p| {
            let count = counts[&p];
            (count > 1).then_some((p, count))
        })
        .collect()
}

fn candidate_filenames(binary_name: &str) -> Vec<OsString> {
    #[cfg(windows)]
    {
        let pathext =
            env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD;.PS1".to_string());
        let lower = binary_name.to_ascii_lowercase();
        let has_ext = pathext
            .split(';')
            .filter(|e| !e.is_empty())
            .any(|e| lower.ends_with(&e.to_ascii_lowercase()));
        if has_ext {
            return vec![OsString::from(binary_name)];
        }
        let mut names = vec![OsString::from(binary_name)];
        for ext in pathext.split(';').filter(|e| !e.is_empty()) {
            names.push(OsString::from(format!(
                "{binary_name}{}",
                ext.to_ascii_lowercase()
            )));
            names.push(OsString::from(format!("{binary_name}{ext}")));
        }
        names
    }
    #[cfg(not(windows))]
    {
        vec![OsString::from(binary_name)]
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Find all distinct installations of `binary_names` along `path_entries`.
/// Exact duplicate canonical targets (e.g. same dir listed twice on PATH) are deduplicated,
/// while distinct canonical installations (e.g. bun + npm) are preserved in PATH precedence order.
pub fn find_binaries_in_paths(
    binary_names: &[String],
    path_entries: &[PathBuf],
    method_override: Option<InstallMethod>,
) -> Vec<DetectedBinary> {
    let mut found = Vec::new();
    let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
    let mut seen_raw: HashSet<PathBuf> = HashSet::new();

    for dir in path_entries {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for bin_name in binary_names {
            for candidate_name in candidate_filenames(bin_name) {
                let full_path = dir.join(&candidate_name);
                if !seen_raw.insert(full_path.clone()) {
                    continue;
                }

                // Check symlink_metadata first so we also catch broken symlinks
                let Ok(sym_meta) = fs::symlink_metadata(&full_path) else {
                    continue;
                };

                if sym_meta.file_type().is_symlink() && fs::metadata(&full_path).is_err() {
                    let target = fs::read_link(&full_path).unwrap_or_else(|_| full_path.clone());
                    let (detected_method, pkg) = classify_install_method(&full_path, &target);
                    found.push(DetectedBinary {
                        binary_name: bin_name.clone(),
                        path: full_path,
                        resolved_path: target,
                        method: method_override.unwrap_or(detected_method),
                        detected_package: pkg,
                        broken_symlink: true,
                    });
                    continue;
                }

                if !is_executable_file(&full_path) {
                    continue;
                }

                let resolved = fs::canonicalize(&full_path).unwrap_or_else(|_| full_path.clone());
                if !seen_canonical.insert(resolved.clone()) {
                    continue;
                }

                let (detected_method, pkg) = classify_install_method(&full_path, &resolved);
                found.push(DetectedBinary {
                    binary_name: bin_name.clone(),
                    path: full_path,
                    resolved_path: resolved,
                    method: method_override.unwrap_or(detected_method),
                    detected_package: pkg,
                    broken_symlink: false,
                });
            }
        }
    }

    found
}

/// Detect which package managers are available on PATH.
pub fn available_package_managers(path_entries: &[PathBuf]) -> HashSet<String> {
    let tools = [
        "brew", "bun", "npm", "pnpm", "yarn", "uv", "pipx", "cargo", "scoop", "winget", "curl",
    ];
    let mut available = HashSet::new();
    for tool in tools {
        let found = find_binaries_in_paths(&[tool.to_string()], path_entries, None);
        if found.iter().any(|b| !b.broken_symlink) {
            available.insert(tool.to_string());
        }
    }
    available
}

/// Extract a clean version token from typical CLI `--version` output.
pub fn parse_version(output: &str, custom_regex: Option<&str>) -> Option<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(pattern) = custom_regex
        && let Ok(re) = Regex::new(pattern)
        && let Some(caps) = re.captures(trimmed)
    {
        if let Some(m) = caps.get(1) {
            return Some(m.as_str().trim_start_matches('v').to_string());
        }
        if let Some(m) = caps.get(0) {
            return Some(m.as_str().trim_start_matches('v').to_string());
        }
    }

    static SEMVER_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bv?(\d+\.\d+\.\d+(?:[-+][0-9a-zA-Z.-]+)?)\b").expect("valid regex")
    });

    if let Some(caps) = SEMVER_RE.captures(trimmed)
        && let Some(m) = caps.get(1)
    {
        return Some(m.as_str().to_string());
    }

    // Fallback: two-part version like 2026.12
    static SHORT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bv?(\d+\.\d+)\b").expect("valid regex"));
    if let Some(caps) = SHORT_RE.captures(trimmed)
        && let Some(m) = caps.get(1)
    {
        return Some(m.as_str().to_string());
    }

    None
}

pub struct VersionProbe {
    pub version: Option<String>,
    pub error: Option<String>,
    pub raw_output: String,
}

/// Probe a binary's version asynchronously with a short timeout.
pub async fn probe_version_detailed(
    binary_path: &Path,
    version_args: &[String],
    version_regex: Option<&str>,
) -> VersionProbe {
    let mut cmd = Command::new(binary_path);
    cmd.args(version_args);
    cmd.env("NO_COLOR", "1");
    cmd.kill_on_drop(true);

    let run = timeout(Duration::from_secs(6), cmd.output()).await;
    match run {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let combined = if stdout.is_empty() {
                stderr.clone()
            } else if stderr.is_empty() {
                stdout.clone()
            } else {
                format!("{stdout}\n{stderr}")
            };

            if output.status.success() {
                let parsed = parse_version(&stdout, version_regex)
                    .or_else(|| parse_version(&stderr, version_regex))
                    .or_else(|| stdout.lines().next().map(|l| l.trim().to_string()))
                    .or_else(|| stderr.lines().next().map(|l| l.trim().to_string()));
                VersionProbe {
                    version: parsed,
                    error: None,
                    raw_output: combined,
                }
            } else {
                let first_err = combined
                    .lines()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim()
                    .to_string();
                let msg = if first_err.is_empty() {
                    format!("exited with status {}", output.status)
                } else {
                    first_err
                };
                VersionProbe {
                    version: None,
                    error: Some(msg),
                    raw_output: combined,
                }
            }
        }
        Ok(Err(e)) => VersionProbe {
            version: None,
            error: Some(format!("failed to execute: {e}")),
            raw_output: String::new(),
        },
        Err(_) => VersionProbe {
            version: None,
            error: Some("version check timed out (6s)".to_string()),
            raw_output: String::new(),
        },
    }
}

pub async fn probe_version(
    binary_path: &Path,
    version_args: &[String],
    version_regex: Option<&str>,
) -> (Option<String>, Option<String>) {
    let p = probe_version_detailed(binary_path, version_args, version_regex).await;
    (p.version, p.error)
}

pub fn matches_version_guard(raw_output: &str, version_match: Option<&str>) -> bool {
    let Some(pattern) = version_match else {
        return true;
    };
    match Regex::new(pattern) {
        Ok(re) => re.is_match(raw_output),
        Err(_) => true,
    }
}

/// Discover all installed harnesses from the registry concurrently.
pub async fn detect_harnesses(
    specs: &[HarnessSpec],
    path_entries: &[PathBuf],
    probe_versions: bool,
) -> Vec<DetectedHarness> {
    let mut candidates: Vec<(HarnessSpec, DetectedBinary, Vec<DetectedBinary>)> = Vec::new();

    for spec in specs {
        let mut bins = find_binaries_in_paths(&spec.binaries, path_entries, spec.method_override);
        if bins.is_empty() {
            continue;
        }
        let primary = bins.remove(0);
        candidates.push((spec.clone(), primary, bins));
    }

    let futs = candidates
        .into_iter()
        .map(|(spec, primary, shadowed)| async move {
            let needs_probe = probe_versions || spec.version_match.is_some();
            let (version, version_error) = if !needs_probe {
                (None, None)
            } else if primary.broken_symlink {
                (
                    None,
                    Some(format!(
                        "broken symlink -> {}",
                        primary.resolved_path.display()
                    )),
                )
            } else {
                let probe = probe_version_detailed(
                    &primary.path,
                    &spec.version_args,
                    spec.version_regex.as_deref(),
                )
                .await;

                // If `--version` succeeded cleanly but did NOT match the identity guard for
                // short/ambiguous binary names, skip it as an unrelated CLI tool.
                if probe.error.is_none()
                    && !matches_version_guard(&probe.raw_output, spec.version_match.as_deref())
                {
                    return None;
                }

                if probe_versions {
                    (probe.version, probe.error)
                } else {
                    (None, None)
                }
            };

            Some(DetectedHarness {
                spec,
                primary,
                shadowed,
                version,
                version_error,
            })
        });

    join_all(futs).await.into_iter().flatten().collect()
}
