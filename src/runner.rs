use crate::detect::probe_version;
use crate::model::{CommandSpec, DetectedHarness, LockGroup, UpdateOutcome, UpdatePlan, UpdateStatus};
use crate::ui::format_outcome_line;
use futures::stream::{FuturesUnordered, StreamExt};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::io::Write;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;

#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u64,
}

pub async fn run_command(spec: &CommandSpec, timeout_secs: u64) -> ExecOutput {
    let started = Instant::now();
    let mut cmd = if spec.shell {
        #[cfg(windows)]
        {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", &spec.program]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sh");
            c.args(["-c", &spec.program]);
            c
        }
    } else {
        let mut c = Command::new(&spec.program);
        c.args(&spec.args);
        c
    };

    cmd.stdin(std::process::Stdio::null());
    cmd.env("CI", "1");

    let res = timeout(Duration::from_secs(timeout_secs.max(1)), cmd.output()).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    match res {
        Ok(Ok(output)) => ExecOutput {
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            timed_out: false,
            duration_ms,
        },
        Ok(Err(e)) => ExecOutput {
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: format!("failed to spawn `{}`: {e}", spec.display_command()),
            timed_out: false,
            duration_ms,
        },
        Err(_) => ExecOutput {
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: format!("timed out after {timeout_secs}s"),
            timed_out: true,
            duration_ms,
        },
    }
}

pub async fn execute_updates(
    items: Vec<(DetectedHarness, UpdatePlan)>,
    concurrency: usize,
    timeout_secs: u64,
    dry_run: bool,
    show_progress: bool,
    stream_lines: bool,
) -> Vec<UpdateOutcome> {
    if items.is_empty() {
        return Vec::new();
    }

    if dry_run {
        return items
            .into_iter()
            .map(|(_, plan)| UpdateOutcome {
                harness_id: plan.harness_id,
                harness_name: plan.harness_name,
                method: plan.method,
                command: plan.command.display_command(),
                status: UpdateStatus::DryRun,
                old_version: plan.current_version.clone(),
                new_version: plan.current_version,
                duration_ms: 0,
                message: Some("dry-run (not executed)".to_string()),
                stderr: None,
            })
            .collect();
    }

    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    let lock_map: Arc<Mutex<HashMap<LockGroup, Arc<Mutex<()>>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mp = show_progress.then(MultiProgress::new);
    let spinner_style =
        ProgressStyle::with_template("{spinner:.cyan} {prefix:<12.bold} [{elapsed_precise}] {msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner());

    let mut futs = FuturesUnordered::new();

    for (idx, (detected, plan)) in items.into_iter().enumerate() {
        let sem = Arc::clone(&semaphore);
        let locks = Arc::clone(&lock_map);
        let pb = mp.as_ref().map(|m| {
            let bar = m.add(ProgressBar::new_spinner());
            bar.set_style(spinner_style.clone());
            bar.set_prefix(plan.harness_id.clone());
            bar.set_message("queued...");
            bar.enable_steady_tick(Duration::from_millis(90));
            bar
        });

        futs.push(async move {
            let lock_group = plan.method.lock_group();
            let group_mutex = if lock_group == LockGroup::None {
                None
            } else {
                let mut guard = locks.lock().await;
                Some(
                    guard
                        .entry(lock_group)
                        .or_insert_with(|| Arc::new(Mutex::new(())))
                        .clone(),
                )
            };

            let _pm_guard = match &group_mutex {
                Some(m) => {
                    if let Some(bar) = &pb {
                        bar.set_message(format!("waiting for {} lock...", plan.method));
                    }
                    Some(m.lock().await)
                }
                None => None,
            };

            let _permit = sem.acquire().await.expect("semaphore open");
            let cmd_display = plan.command.display_command();
            if let Some(bar) = &pb {
                bar.set_message(format!("running `{cmd_display}`"));
            }

            let exec = run_command(&plan.command, timeout_secs).await;

            if !exec.success {
                let err_summary = first_meaningful_line(&exec.stderr)
                    .or_else(|| first_meaningful_line(&exec.stdout))
                    .unwrap_or_else(|| {
                        format!(
                            "exit status {}",
                            exec.exit_code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "unknown".into())
                        )
                    });
                if let Some(bar) = pb {
                    bar.finish_with_message(format!("failed: {err_summary}"));
                }
                return (
                    idx,
                    UpdateOutcome {
                        harness_id: plan.harness_id,
                        harness_name: plan.harness_name,
                        method: plan.method,
                        command: cmd_display,
                        status: UpdateStatus::Failed,
                        old_version: plan.current_version,
                        new_version: None,
                        duration_ms: exec.duration_ms,
                        message: Some(err_summary),
                        stderr: (!exec.stderr.is_empty()).then_some(exec.stderr),
                    },
                );
            }

            // Re-probe version after update
            let (new_version, version_err) = probe_version(
                &detected.primary.path,
                &detected.spec.version_args,
                detected.spec.version_regex.as_deref(),
            )
            .await;

            if new_version.is_none()
                && let Some(err) = version_err
            {
                if let Some(bar) = pb {
                    bar.finish_with_message(format!("failed post-check: {err}"));
                }
                return (
                    idx,
                    UpdateOutcome {
                        harness_id: plan.harness_id,
                        harness_name: plan.harness_name,
                        method: plan.method,
                        command: cmd_display,
                        status: UpdateStatus::Failed,
                        old_version: plan.current_version,
                        new_version: None,
                        duration_ms: exec.duration_ms,
                        message: Some(format!("binary still broken after update: {err}")),
                        stderr: None,
                    },
                );
            }

            let status = match (&plan.current_version, &new_version) {
                (Some(old), Some(new)) if old == new => UpdateStatus::UpToDate,
                (Some(_), Some(_)) => UpdateStatus::Updated,
                (None, Some(_)) => UpdateStatus::Updated,
                _ => {
                    let combined = format!("{}\n{}", exec.stdout, exec.stderr).to_ascii_lowercase();
                    if combined.contains("already up to date")
                        || combined.contains("already up-to-date")
                        || combined.contains("is up to date")
                        || combined.contains("already latest")
                        || combined.contains("nothing to upgrade")
                    {
                        UpdateStatus::UpToDate
                    } else {
                        UpdateStatus::Updated
                    }
                }
            };

            let summary = match (&plan.current_version, &new_version, &status) {
                (Some(old), Some(new), UpdateStatus::Updated) => format!("{old} -> {new}"),
                (_, Some(v), UpdateStatus::UpToDate) => format!("up to date ({v})"),
                (None, Some(new), UpdateStatus::Updated) => format!("updated to {new}"),
                _ => "done".to_string(),
            };

            if let Some(bar) = pb {
                bar.finish_with_message(summary.clone());
            }

            (
                idx,
                UpdateOutcome {
                    harness_id: plan.harness_id,
                    harness_name: plan.harness_name,
                    method: plan.method,
                    command: cmd_display,
                    status,
                    old_version: plan.current_version,
                    new_version,
                    duration_ms: exec.duration_ms,
                    message: Some(summary),
                    stderr: None,
                },
            )
        });
    }

    let mut indexed: Vec<(usize, UpdateOutcome)> = Vec::new();
    while let Some((idx, outcome)) = futs.next().await {
        if stream_lines && !show_progress {
            println!("{}", format_outcome_line(&outcome));
            let _ = std::io::stdout().flush();
        }
        indexed.push((idx, outcome));
    }

    indexed.sort_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, o)| o).collect()
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}
