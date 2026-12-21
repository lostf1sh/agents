use crate::detect::parse_version;
use crate::model::{CheckResult, DetectedHarness, InstallMethod};
use futures::future::join_all;
use reqwest::Client;
use semver::Version;
use serde_json::Value;
use std::time::Duration;

fn build_http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent(format!("agents-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("reqwest client")
}

/// Compare two version strings: returns `Some(true)` if `latest > installed`,
/// `Some(false)` if up-to-date or newer locally, `None` if incomparable.
pub fn is_outdated(installed: &str, latest: &str) -> Option<bool> {
    let i_clean = installed.trim().trim_start_matches('v');
    let l_clean = latest.trim().trim_start_matches('v');

    if i_clean == l_clean {
        return Some(false);
    }

    if let (Ok(iv), Ok(lv)) = (Version::parse(i_clean), Version::parse(l_clean)) {
        return Some(lv > iv);
    }

    // Strip build/prerelease suffixes if base numeric semver differs
    if let (Some(ib), Some(lb)) = (parse_base_semver(i_clean), parse_base_semver(l_clean))
        && ib != lb
    {
        return Some(lb > ib);
    }

    // Fallback: exact string difference (e.g. timestamped builds like 0.0.1789243243-g7083db)
    Some(i_clean != l_clean)
}

fn parse_base_semver(s: &str) -> Option<Version> {
    let base = s.split(['-', '+']).next()?;
    Version::parse(base).ok()
}

async fn fetch_npm_latest(client: &Client, pkg: &str) -> Result<String, String> {
    let url = format!("https://registry.npmjs.org/{pkg}/latest");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("npm request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("npm registry returned {}", resp.status()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid npm JSON: {e}"))?;
    body.get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "missing version field in npm response".to_string())
}

async fn fetch_pypi_latest(client: &Client, pkg: &str) -> Result<String, String> {
    let url = format!("https://pypi.org/pypi/{pkg}/json");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("PyPI request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("PyPI returned {}", resp.status()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid PyPI JSON: {e}"))?;
    body.pointer("/info/version")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "missing info.version in PyPI response".to_string())
}

async fn fetch_github_latest(client: &Client, repo: &str) -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Ok(token) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN"))
        && !token.trim().is_empty()
    {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GitHub request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API returned {}", resp.status()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid GitHub JSON: {e}"))?;
    let tag = body
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing tag_name in GitHub response".to_string())?;
    Ok(parse_version(tag, None).unwrap_or_else(|| tag.trim_start_matches('v').to_string()))
}

async fn fetch_crates_latest(client: &Client, crate_name: &str) -> Result<String, String> {
    let url = format!("https://crates.io/api/v1/crates/{crate_name}");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("crates.io request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("crates.io returned {}", resp.status()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid crates.io JSON: {e}"))?;
    body.pointer("/crate/max_stable_version")
        .or_else(|| body.pointer("/crate/newest_version"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "missing version in crates.io response".to_string())
}

enum SourceKind<'a> {
    Npm(&'a str),
    Pypi(&'a str),
    GitHub(&'a str),
    Crates(&'a str),
}

fn preferred_sources(detected: &DetectedHarness) -> Vec<SourceKind<'_>> {
    let mut sources = Vec::new();
    let pkgs = &detected.spec.packages;
    let npm_pkg = detected
        .primary
        .detected_package
        .as_deref()
        .filter(|_| {
            matches!(
                detected.primary.method,
                InstallMethod::Npm | InstallMethod::Bun | InstallMethod::Pnpm | InstallMethod::Yarn
            )
        })
        .or(pkgs.npm.as_deref());

    match detected.primary.method {
        InstallMethod::Npm | InstallMethod::Bun | InstallMethod::Pnpm | InstallMethod::Yarn => {
            if let Some(p) = npm_pkg {
                sources.push(SourceKind::Npm(p));
            }
            if let Some(r) = pkgs.github.as_deref() {
                sources.push(SourceKind::GitHub(r));
            }
        }
        InstallMethod::Uv | InstallMethod::Pipx => {
            if let Some(p) = pkgs.pypi.as_deref() {
                sources.push(SourceKind::Pypi(p));
            }
            if let Some(r) = pkgs.github.as_deref() {
                sources.push(SourceKind::GitHub(r));
            }
        }
        InstallMethod::Cargo => {
            if let Some(c) = pkgs.cargo.as_deref() {
                sources.push(SourceKind::Crates(c));
            }
            if let Some(r) = pkgs.github.as_deref() {
                sources.push(SourceKind::GitHub(r));
            }
        }
        _ => {
            if let Some(r) = pkgs.github.as_deref() {
                sources.push(SourceKind::GitHub(r));
            }
            if let Some(p) = npm_pkg {
                sources.push(SourceKind::Npm(p));
            }
            if let Some(p) = pkgs.pypi.as_deref() {
                sources.push(SourceKind::Pypi(p));
            }
            if let Some(c) = pkgs.cargo.as_deref() {
                sources.push(SourceKind::Crates(c));
            }
        }
    }

    sources
}

pub async fn check_harnesses(detected: &[DetectedHarness]) -> Vec<CheckResult> {
    let client = build_http_client();
    let futs = detected.iter().map(|d| {
        let client = client.clone();
        async move {
            let sources = preferred_sources(d);
            let mut latest_version = None;
            let mut latest_source = None;
            let mut last_error = None;

            for src in sources {
                let (label, res) = match src {
                    SourceKind::Npm(pkg) => ("npm", fetch_npm_latest(&client, pkg).await),
                    SourceKind::Pypi(pkg) => ("pypi", fetch_pypi_latest(&client, pkg).await),
                    SourceKind::GitHub(repo) => {
                        ("github", fetch_github_latest(&client, repo).await)
                    }
                    SourceKind::Crates(c) => ("crates.io", fetch_crates_latest(&client, c).await),
                };
                match res {
                    Ok(v) => {
                        latest_version = Some(v);
                        latest_source = Some(label.to_string());
                        last_error = None;
                        break;
                    }
                    Err(e) => last_error = Some(e),
                }
            }

            let outdated = match (&d.version, &latest_version) {
                (Some(inst), Some(lat)) => is_outdated(inst, lat),
                _ => None,
            };

            CheckResult {
                harness_id: d.spec.id.clone(),
                harness_name: d.spec.name.clone(),
                method: d.primary.method,
                path: d.primary.path.clone(),
                installed_version: d.version.clone(),
                latest_version,
                latest_source,
                outdated,
                error: d.version_error.clone().or(last_error),
            }
        }
    });

    join_all(futs).await
}
