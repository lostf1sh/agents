use crate::detect::probe_version;
use crate::model::{
    CommandSpec, DetectedHarness, LockGroup, UpdateOutcome, UpdatePlan, UpdateStatus,
};
use crate::planner::plan_plugin_update;
use crate::ui::format_outcome_line;
use console::strip_ansi_codes;
use futures::stream::{FuturesUnordered, StreamExt};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::collections::HashMap;
use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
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

#[derive(Debug, Clone, Copy)]
pub struct RunOptions {
    pub concurrency: usize,
    pub timeout_secs: u64,
    pub dry_run: bool,
    pub show_progress: bool,
    pub stream_lines: bool,
    pub update_plugins: bool,
    pub verbose: bool,
}

pub async fn run_command(spec: &CommandSpec, timeout_secs: u64) -> ExecOutput {
    run_command_with_callback(spec, timeout_secs, |_| {}).await
}

pub async fn run_command_with_callback<F>(
    spec: &CommandSpec,
    timeout_secs: u64,
    mut on_line: F,
) -> ExecOutput
where
    F: FnMut(&str) + Send,
{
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

    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    cmd.env("CI", "1");

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecOutput {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: format!("failed to spawn `{}`: {e}", spec.display_command()),
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let fut = async {
        let mut out_reader = stdout_pipe.map(|p| BufReader::new(p).lines());
        let mut err_reader = stderr_pipe.map(|p| BufReader::new(p).lines());
        let mut out_lines: Vec<String> = Vec::new();
        let mut err_lines: Vec<String> = Vec::new();

        loop {
            match (&mut out_reader, &mut err_reader) {
                (Some(o), Some(e)) => {
                    tokio::select! {
                        res = o.next_line() => match res {
                            Ok(Some(line)) => {
                                let clean = clean_progress_line(&line);
                                if !clean.is_empty() {
                                    on_line(&clean);
                                }
                                out_lines.push(line);
                            }
                            _ => out_reader = None,
                        },
                        res = e.next_line() => match res {
                            Ok(Some(line)) => {
                                let clean = clean_progress_line(&line);
                                if !clean.is_empty() {
                                    on_line(&clean);
                                }
                                err_lines.push(line);
                            }
                            _ => err_reader = None,
                        },
                    }
                }
                (Some(o), None) => match o.next_line().await {
                    Ok(Some(line)) => {
                        let clean = clean_progress_line(&line);
                        if !clean.is_empty() {
                            on_line(&clean);
                        }
                        out_lines.push(line);
                    }
                    _ => out_reader = None,
                },
                (None, Some(e)) => match e.next_line().await {
                    Ok(Some(line)) => {
                        let clean = clean_progress_line(&line);
                        if !clean.is_empty() {
                            on_line(&clean);
                        }
                        err_lines.push(line);
                    }
                    _ => err_reader = None,
                },
                (None, None) => break,
            }
        }

        let status = child.wait().await;
        (status, out_lines.join("\n"), err_lines.join("\n"))
    };

    let res = timeout(Duration::from_secs(timeout_secs.max(1)), fut).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    match res {
        Ok((Ok(status), stdout, stderr)) => ExecOutput {
            success: status.success(),
            exit_code: status.code(),
            stdout: stdout.trim().to_string(),
            stderr: stderr.trim().to_string(),
            timed_out: false,
            duration_ms,
        },
        Ok((Err(e), stdout, stderr)) => ExecOutput {
            success: false,
            exit_code: None,
            stdout: stdout.trim().to_string(),
            stderr: if stderr.is_empty() {
                format!("wait failed: {e}")
            } else {
                stderr.trim().to_string()
            },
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
    opts: RunOptions,
) -> Vec<UpdateOutcome> {
    if items.is_empty() {
        return Vec::new();
    }

    if opts.dry_run {
        return items
            .into_iter()
            .map(|(detected, plan)| {
                let mut cmd = plan.command.display_command();
                if opts.update_plugins
                    && let Some(plug) = plan_plugin_update(&detected)
                {
                    cmd = format!("{cmd} && {}", plug.display_command());
                }
                UpdateOutcome {
                    harness_id: plan.harness_id,
                    harness_name: plan.harness_name,
                    method: plan.method,
                    command: cmd,
                    status: UpdateStatus::DryRun,
                    old_version: plan.current_version.clone(),
                    new_version: plan.current_version,
                    duration_ms: 0,
                    message: Some("dry-run (not executed)".to_string()),
                    stdout: None,
                    stderr: None,
                    plugins_updated: None,
                }
            })
            .collect();
    }

    let semaphore = Arc::new(Semaphore::new(opts.concurrency.max(1)));
    let lock_map: Arc<Mutex<HashMap<LockGroup, Arc<Mutex<()>>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mp = opts.show_progress.then(MultiProgress::new);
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

            let pb_for_cb = pb.clone();
            let exec = run_command_with_callback(&plan.command, opts.timeout_secs, move |line| {
                if let Some(bar) = &pb_for_cb {
                    bar.set_message(truncate_chars(line, 68));
                }
            })
            .await;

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
                        stdout: (!exec.stdout.is_empty()).then_some(exec.stdout),
                        stderr: (!exec.stderr.is_empty()).then_some(exec.stderr),
                        plugins_updated: None,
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
                        stdout: (!exec.stdout.is_empty()).then_some(exec.stdout),
                        stderr: (!exec.stderr.is_empty()).then_some(exec.stderr),
                        plugins_updated: None,
                    },
                );
            }

            let mut total_ms = exec.duration_ms;
            let mut plugins_updated = None;
            let mut plugin_err_note: Option<String> = None;

            if opts.update_plugins
                && let Some(plugin_cmd) = plan_plugin_update(&detected)
            {
                if let Some(bar) = &pb {
                    bar.set_message(format!(
                        "updating plugins (`{}`)...",
                        plugin_cmd.display_command()
                    ));
                }
                let pb_plug = pb.clone();
                let plug_exec =
                    run_command_with_callback(&plugin_cmd, opts.timeout_secs, move |line| {
                        if let Some(bar) = &pb_plug {
                            bar.set_message(format!("plugins: {}", truncate_chars(line, 56)));
                        }
                    })
                    .await;
                total_ms += plug_exec.duration_ms;
                plugins_updated = Some(plug_exec.success);
                if !plug_exec.success {
                    plugin_err_note = first_meaningful_line(&plug_exec.stderr)
                        .or_else(|| first_meaningful_line(&plug_exec.stdout));
                }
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

            let mut summary = match (&plan.current_version, &new_version, &status) {
                (Some(old), Some(new), UpdateStatus::Updated) => format!("{old} -> {new}"),
                (_, Some(v), UpdateStatus::UpToDate) => format!("up to date ({v})"),
                (None, Some(new), UpdateStatus::Updated) => format!("updated to {new}"),
                _ => "done".to_string(),
            };

            match plugins_updated {
                Some(true) => summary.push_str(" + plugins"),
                Some(false) => {
                    let note = plugin_err_note.as_deref().unwrap_or("plugin update failed");
                    summary.push_str(&format!(" (plugins failed: {note})"));
                }
                None => {}
            }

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
                    duration_ms: total_ms,
                    message: Some(summary),
                    stdout: (opts.verbose && !exec.stdout.is_empty()).then_some(exec.stdout),
                    stderr: (opts.verbose && !exec.stderr.is_empty()).then_some(exec.stderr),
                    plugins_updated,
                },
            )
        });
    }

    let mut indexed: Vec<(usize, UpdateOutcome)> = Vec::new();
    while let Some((idx, outcome)) = futs.next().await {
        if opts.stream_lines && !opts.show_progress {
            println!("{}", format_outcome_line(&outcome));
            let _ = std::io::stdout().flush();
        }
        indexed.push((idx, outcome));
    }

    indexed.sort_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, o)| o).collect()
}

fn clean_progress_line(raw: &str) -> String {
    let stripped = strip_ansi_codes(raw);
    stripped
        .split('\r')
        .next_back()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}
