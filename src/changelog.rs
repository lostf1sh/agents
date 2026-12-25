use crate::check::{build_http_client, fetch_github_json};
use crate::detect::parse_version;
use anyhow::{Context, Result, anyhow};
use futures::stream::{self, StreamExt, TryStreamExt};
use reqwest::Client;
use semver::Version;
use serde::{Deserialize, Serialize};

/// Each release costs one request, and GitHub allows 60 per hour without a token.
const MAX_RELEASES: usize = 20;
const CONCURRENT_REQUESTS: usize = 5;
const TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    published_at: Option<String>,
    html_url: String,
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TagRef {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseNotes {
    pub version: String,
    pub published_at: Option<String>,
    pub url: String,
    pub notes: String,
}

#[derive(Debug)]
pub struct Changelog {
    /// Newest first.
    pub releases: Vec<ReleaseNotes>,
    /// Older releases in the range that were left out.
    pub omitted: usize,
}

/// Parse a version for ordering, accepting two-part versions like `2026.12`.
fn comparable(version: &str) -> Option<Version> {
    let version = version.trim().trim_start_matches('v');
    Version::parse(version)
        .or_else(|_| Version::parse(&format!("{version}.0")))
        .ok()
}

/// Split `rust-v1.2.3` into `("rust-v", "1.2.3", version)`.
fn split_tag(tag: &str) -> Option<(&str, String, Version)> {
    let raw = parse_version(tag, None)?;
    let version = comparable(&raw)?;
    Some((&tag[..tag.find(&raw)?], raw, version))
}

/// Tag prefixes used for `version`. Monorepos tag unrelated packages with their own prefixes.
fn prefixes_of<'a>(tags: &'a [String], version: &Version) -> Vec<&'a str> {
    tags.iter()
        .filter_map(|tag| split_tag(tag))
        .filter(|(_, _, v)| v == version)
        .map(|(prefix, _, _)| prefix)
        .collect()
}

/// `(version, tag)` pairs in `(from, to]` with one of `prefixes`, newest first. Prereleases are
/// left out unless an end of the range is itself a prerelease.
pub fn select_tags(
    tags: &[String],
    prefixes: &[&str],
    from: &Version,
    to: Option<&Version>,
) -> Vec<(String, String)> {
    let want_prereleases = !from.pre.is_empty() || to.is_some_and(|t| !t.pre.is_empty());
    let mut selected: Vec<(Version, String, &String)> = tags
        .iter()
        .filter_map(|tag| {
            let (prefix, raw, version) = split_tag(tag)?;
            let wanted = prefixes.contains(&prefix)
                && version > *from
                && to.is_none_or(|t| version <= *t)
                && (want_prereleases || version.pre.is_empty());
            wanted.then_some((version, raw, tag))
        })
        .collect();
    selected.sort_by(|(a, ..), (b, ..)| b.cmp(a));
    selected
        .into_iter()
        .map(|(_, raw, tag)| (raw, tag.clone()))
        .collect()
}

async fn fetch_release(
    client: &Client,
    repo: &str,
    version: String,
    tag: &str,
) -> Result<Option<ReleaseNotes>> {
    let json = fetch_github_json(client, &format!("repos/{repo}/releases/tags/{tag}"))
        .await
        .map_err(|e| anyhow!("{e} ({repo} {tag})"))?;
    // Not every tag has a release.
    let Some(json) = json else {
        return Ok(None);
    };
    let release: GitHubRelease = serde_json::from_value(json)?;
    Ok(Some(ReleaseNotes {
        version,
        published_at: release.published_at,
        url: release.html_url,
        notes: release.body.unwrap_or_default().trim().to_string(),
    }))
}

/// Fetch release notes published after `from`, up to and including `to` (default: newest).
///
/// Lists tags instead of paging through releases: release pages embed every asset, which adds up
/// to tens of megabytes for projects that publish many builds.
pub async fn fetch_changelog(repo: &str, from: &str, to: Option<&str>) -> Result<Changelog> {
    let parse = |v: &str| comparable(v).ok_or_else(|| anyhow!("cannot compare version `{v}`"));
    let from = parse(from)?;
    let to = to.map(parse).transpose()?;

    let client = build_http_client(TIMEOUT_SECS);
    let get = async |path: String| {
        fetch_github_json(&client, &path)
            .await
            .map_err(|e| anyhow!("{e} (repo {repo})"))
    };
    let refs = get(format!("repos/{repo}/git/matching-refs/tags/"))
        .await?
        .with_context(|| format!("GitHub repository {repo} was not found"))?;
    let tags: Vec<String> = serde_json::from_value::<Vec<TagRef>>(refs)?
        .into_iter()
        .map(|tag| tag.name.trim_start_matches("refs/tags/").to_string())
        .collect();

    let mut prefixes = prefixes_of(&tags, &from);
    let latest_tag;
    if prefixes.is_empty() {
        // `from` was never tagged; follow whatever the project calls its latest release.
        let latest = get(format!("repos/{repo}/releases/latest"))
            .await?
            .with_context(|| format!("{repo} has no GitHub releases"))?;
        latest_tag = latest["tag_name"].as_str().unwrap_or_default().to_string();
        prefixes.extend(split_tag(&latest_tag).map(|(prefix, ..)| prefix));
    }

    let mut selected = select_tags(&tags, &prefixes, &from, to.as_ref());
    let omitted = selected.len().saturating_sub(MAX_RELEASES);
    selected.truncate(MAX_RELEASES);
    let releases: Vec<Option<ReleaseNotes>> = stream::iter(&selected)
        .map(|(version, tag)| fetch_release(&client, repo, version.clone(), tag))
        .buffered(CONCURRENT_REQUESTS)
        .try_collect()
        .await?;
    Ok(Changelog {
        releases: releases.into_iter().flatten().collect(),
        omitted,
    })
}
