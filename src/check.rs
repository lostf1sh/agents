use crate::detect::parse_version;
use crate::model::{CheckResult, CommandSpec, DetectedHarness, InstallMethod};
use crate::planner::brew_name;
use crate::runner::run_command;
use futures::future::join_all;
use reqwest::{Client, StatusCode};
use semver::Version;
use serde_json::Value;
use std::time::Duration;

pub(crate) fn build_http_client(timeout_secs: u64) -> Client {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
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

/// GET a GitHub REST path (e.g. `repos/o/r/releases/latest`), authenticated if a token is set.
/// `None` means 404.
pub(crate) async fn fetch_github_json(
    client: &Client,
    path: &str,
) -> Result<Option<Value>, String> {
    let url = format!("https://api.github.com/{path}");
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
    if resp.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        if resp
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|left| left == "0")
        {
            return Err("GitHub rate limit reached; set GITHUB_TOKEN to raise it".to_string());
        }
        return Err(format!("GitHub API returned {}", resp.status()));
    }
    resp.json()
        .await
        .map(Some)
        .map_err(|e| format!("invalid GitHub JSON: {:#}", anyhow::Error::from(e)))
}

async fn fetch_github_latest(client: &Client, repo: &str) -> Result<String, String> {
    let body = fetch_github_json(client, &format!("repos/{repo}/releases/latest"))
        .await?
        .ok_or_else(|| "no GitHub releases found".to_string())?;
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

/// Version from a formulae.brew.sh document or one `brew info --json=v2` entry.
pub fn parse_brew_version(entry: &Value) -> Option<String> {
    let version = entry
        .pointer("/versions/stable")
        .or_else(|| entry.get("version"))
        .and_then(Value::as_str)?;
    // Cask versions may carry a build id after a comma: `1.2.3,4567`.
    let version = version.split(',').next()?;
    (version != "latest").then(|| version.to_string())
}

/// Latest version Homebrew itself can install, which often trails the upstream release.
async fn fetch_brew_latest(client: &Client, name: &str, cask: bool) -> Result<String, String> {
    let kind = if cask { "cask" } else { "formula" };
    let body: Value = if name.contains('/') {
        // Third-party taps are not on formulae.brew.sh; ask the local tap checkout.
        let args = ["info", "--json=v2", &format!("--{kind}"), name].map(str::to_string);
        let out = run_command(&CommandSpec::direct("brew", args.to_vec()), 20).await;
        if !out.success {
            return Err(format!("brew info failed: {}", out.failure_summary()));
        }
        serde_json::from_str(&out.stdout).map_err(|e| format!("invalid brew JSON: {e}"))?
    } else {
        let url = format!("https://formulae.brew.sh/api/{kind}/{name}.json");
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Homebrew request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Homebrew API returned {}", resp.status()));
        }
        resp.json()
            .await
            .map_err(|e| format!("invalid Homebrew JSON: {e}"))?
    };
    let entry = body
        .pointer("/formulae/0")
        .or_else(|| body.pointer("/casks/0"))
        .unwrap_or(&body);
    parse_brew_version(entry).ok_or_else(|| format!("Homebrew lists no version for {name}"))
}

enum SourceKind<'a> {
    /// `(name, is_cask)`
    Brew(String, bool),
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
        // No upstream fallback: a version brew cannot install yet is not an available update.
        InstallMethod::BrewFormula | InstallMethod::BrewCask => {
            if let Some(name) = brew_name(detected) {
                let cask = detected.primary.method == InstallMethod::BrewCask;
                sources.push(SourceKind::Brew(name, cask));
            }
        }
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
    let client = build_http_client(8);
    let futs = detected.iter().map(|d| {
        let client = client.clone();
        async move {
            let sources = preferred_sources(d);
            let mut latest_version = None;
            let mut latest_source = None;
            let mut last_error = None;

            for src in sources {
                let (label, res) = match src {
                    SourceKind::Brew(name, cask) => {
                        ("brew", fetch_brew_latest(&client, &name, cask).await)
                    }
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

            let outdated = match (&d.version, &d.spec.pin, &latest_version) {
                (Some(inst), Some(pin), _) => Some(inst != pin),
                (Some(inst), None, Some(lat)) => is_outdated(inst, lat),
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
                pinned: d.spec.pin.clone(),
                outdated,
                error: d.version_error.clone().or(last_error),
            }
        }
    });

    join_all(futs).await
}
