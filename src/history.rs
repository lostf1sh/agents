use crate::config::normalize_version;
use crate::model::{InstallMethod, UpdateOutcome};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::env;
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Install,
    Update,
    Rollback,
    Uninstall,
}

impl fmt::Display for HistoryAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Rollback => "rollback",
            Self::Uninstall => "uninstall",
        })
    }
}

/// One version change made by this tool. Stored as a JSON line, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix seconds.
    pub at: u64,
    pub harness_id: String,
    pub action: HistoryAction,
    pub method: InstallMethod,
    pub from: Option<String>,
    /// `None` if the harness was removed or its binary stopped working.
    pub to: Option<String>,
    pub command: String,
}

impl HistoryEntry {
    pub fn new(
        action: HistoryAction,
        harness_id: &str,
        method: InstallMethod,
        from: Option<String>,
        to: Option<String>,
        command: String,
    ) -> Self {
        Self {
            at: now(),
            harness_id: harness_id.to_string(),
            action,
            method,
            from,
            to,
            command,
        }
    }

    /// Entry for a finished run, or `None` if it left the installed version alone.
    pub fn from_outcome(outcome: &UpdateOutcome, action: HistoryAction) -> Option<Self> {
        outcome.changed.then(|| {
            Self::new(
                action,
                &outcome.harness_id,
                outcome.method,
                outcome.old_version.clone(),
                outcome.new_version.clone(),
                outcome.command.clone(),
            )
        })
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn history_path() -> PathBuf {
    if let Ok(custom) = env::var("AGENTS_HISTORY")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }

    #[cfg(windows)]
    {
        if let Some(dirs) = directories::ProjectDirs::from("", "", "agents") {
            return dirs.data_local_dir().join("history.jsonl");
        }
    }

    if let Ok(xdg) = env::var("XDG_STATE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("agents").join("history.jsonl");
    }

    if let Some(base) = directories::BaseDirs::new() {
        return base
            .home_dir()
            .join(".local")
            .join("state")
            .join("agents")
            .join("history.jsonl");
    }

    PathBuf::from("agents-history.jsonl")
}

pub fn append(path: &Path, entry: &HistoryEntry) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .with_context(|| format!("failed to write history to {}", path.display()))
}

/// Append without failing the operation that is being recorded.
pub fn record(path: &Path, entry: &HistoryEntry) {
    if let Err(e) = append(path, entry) {
        eprintln!("warning: {e:#}");
    }
}

/// All entries, oldest first. Lines that do not parse (e.g. cut short by a crash) are skipped.
pub fn load(path: &Path) -> Result<Vec<HistoryEntry>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e).with_context(|| format!("failed to read history {}", path.display()));
        }
    };
    Ok(raw
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// Version to roll `harness_id` back to. Repeated rollbacks keep walking further back instead of
/// bouncing between the last two versions.
pub fn rollback_target(
    entries: &[HistoryEntry],
    harness_id: &str,
    current: Option<&str>,
) -> Option<String> {
    let mut previous: Vec<&str> = Vec::new();
    for entry in entries.iter().filter(|e| e.harness_id == harness_id) {
        match entry.action {
            HistoryAction::Install | HistoryAction::Update => {
                previous.extend(entry.from.as_deref());
            }
            HistoryAction::Rollback => {
                if let Some(to) = entry.to.as_deref()
                    && let Some(idx) = previous.iter().rposition(|v| *v == to)
                {
                    previous.truncate(idx);
                }
            }
            HistoryAction::Uninstall => {}
        }
    }
    previous
        .into_iter()
        .rev()
        .filter(|v| Some(*v) != current)
        // `--version` output that is not a version cannot be requested from a package manager.
        .find_map(|v| normalize_version(v).ok())
}
