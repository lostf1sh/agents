use crate::detect::detect_harnesses;
use crate::model::{CommandSpec, DetectedHarness, HarnessSpec};
use crate::runner::run_command;
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::slice;

#[derive(Debug)]
pub struct Installed {
    pub harness: DetectedHarness,
    /// False if the binary works but its directory is missing from PATH.
    pub on_path: bool,
    pub duration_ms: u64,
}

/// Directories installers commonly write to, whether or not the current shell has them on PATH.
fn common_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir();
        for dir in [
            ".local/bin",
            ".bun/bin",
            ".cargo/bin",
            ".opencode/bin",
            ".npm-global/bin",
            ".yarn/bin",
            ".local/share/pnpm",
            "Library/pnpm",
            "AppData/Roaming/npm",
            "AppData/Local/pnpm",
            "scoop/shims",
        ] {
            dirs.push(home.join(dir));
        }
    }
    #[cfg(unix)]
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/home/linuxbrew/.linuxbrew/bin",
    ] {
        dirs.push(PathBuf::from(dir));
    }
    dirs
}

/// Run an install command, then prove the harness is really there and answers `--version`.
pub async fn install_and_verify(
    spec: &HarnessSpec,
    command: &CommandSpec,
    expected_version: Option<&str>,
    timeout_secs: u64,
    path_entries: &[PathBuf],
) -> Result<Installed> {
    let exec = run_command(command, timeout_secs).await;
    if !exec.success {
        // Installers often explain themselves over several lines; keep all of it.
        let output = [&exec.stderr, &exec.stdout]
            .into_iter()
            .find(|text| !text.is_empty());
        match output {
            Some(text) if !exec.timed_out => bail!("{text}"),
            _ => bail!("{}", exec.failure_summary()),
        }
    }

    let mut on_path = true;
    let mut found = detect_harnesses(slice::from_ref(spec), path_entries, true).await;
    if found.is_empty() {
        on_path = false;
        found = detect_harnesses(slice::from_ref(spec), &common_bin_dirs(), true).await;
    }
    let Some(harness) = found.into_iter().next() else {
        bail!(
            "installer succeeded, but no working `{}` was found on PATH or in the usual install directories",
            spec.binaries.join("`/`")
        );
    };

    let path = harness.primary.path.display();
    if let Some(err) = &harness.version_error {
        bail!("installer succeeded, but {path} does not run: {err}");
    }
    if let Some(want) = expected_version
        && harness.version.as_deref() != Some(want)
    {
        let hint = if harness.shadowed.is_empty() {
            ""
        } else {
            " (another copy comes first on PATH; see `agents doctor`)"
        };
        bail!(
            "expected {want}, but {path} reports {}{hint}",
            harness.version.as_deref().unwrap_or("no version")
        );
    }

    Ok(Installed {
        harness,
        on_path,
        duration_ms: exec.duration_ms,
    })
}

/// The directory to add to PATH for a binary found outside it.
pub fn bin_dir(harness: &DetectedHarness) -> &Path {
    harness
        .primary
        .path
        .parent()
        .unwrap_or(&harness.primary.path)
}
