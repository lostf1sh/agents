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
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Lines};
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

impl ExecOutput {
    /// One-line reason for a failed command.
    pub fn failure_summary(&self) -> String {
        if self.timed_out {
            let base = format!("timed out after {}s", self.duration_ms / 1000);
            let last = [&self.stderr, &self.stdout].into_iter().find_map(|text| {
                text.lines()
                    .rev()
                    .map(clean_progress_line)
                    .find(|l| !l.is_empty())
            });
            return match last {
                Some(line) => format!("{base} (last output: {})", truncate_chars(&line, 80)),
                None => format!("{base} with no output"),
            };
        }
        first_meaningful_line(&self.stderr)
            .or_else(|| first_meaningful_line(&self.stdout))
            .unwrap_or_else(|| match self.exit_code {
                Some(code) => format!("exit status {code}"),
                None => "killed by a signal".to_string(),
            })
    }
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

/// Progress reported while `execute_updates` runs.
#[derive(Debug, Clone, Copy)]
pub enum RunEvent<'a> {
    Started { id: &'a str, command: &'a str },
    Line { id: &'a str, line: &'a str },
    Finished(&'a UpdateOutcome),
}

pub type EventSink<'a> = &'a (dyn Fn(RunEvent<'_>) + Send + Sync);

/// Kills a command and everything it spawned unless disarmed. Killing only the direct child would
/// leave e.g. the `bash` half of `curl ... | bash` running after a timeout.
struct ProcessTreeGuard(Option<u32>);

impl ProcessTreeGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_process_tree(pid);
        }
    }
}

#[cfg(unix)]
fn kill_process_tree(root: u32) {
    let parents = list_process_parents();
    let mut tree = vec![root];
    let mut next = 0;
    while next < tree.len() {
        let parent = tree[next];
        tree.extend(
            parents
                .iter()
                .filter(|(_, ppid)| *ppid == parent)
                .map(|(pid, _)| *pid),
        );
        next += 1;
    }
    for pid in tree {
        // SAFETY: `kill` takes plain integers; an already-exited pid just returns ESRCH.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

#[cfg(windows)]
fn kill_process_tree(root: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &root.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `(pid, parent pid)` of every running process.
#[cfg(target_os = "linux")]
fn list_process_parents() -> Vec<(u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // `pid (comm) state ppid ...`, where comm itself may contain spaces and parens.
            let ppid = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?;
            Some((pid, ppid.parse().ok()?))
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn list_process_parents() -> Vec<(u32, u32)> {
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

pub async fn run_command(spec: &CommandSpec, timeout_secs: u64) -> ExecOutput {
    run_command_with_callback(spec, timeout_secs, |_| {}).await
}

/// Next line from a pipe, closing the reader once it is exhausted.
async fn next_line<R: AsyncRead + Unpin>(
    reader: &mut Option<Lines<BufReader<R>>>,
) -> Option<String> {
    match reader.as_mut()?.next_line().await {
        Ok(Some(line)) => Some(line),
        _ => {
            *reader = None;
            None
        }
    }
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
    // Declared after `child` so it drops first, while the process tree is still intact.
    let mut tree_guard = ProcessTreeGuard(child.id());

    let mut out_reader = child.stdout.take().map(|p| BufReader::new(p).lines());
    let mut err_reader = child.stderr.take().map(|p| BufReader::new(p).lines());
    let mut out_lines: Vec<String> = Vec::new();
    let mut err_lines: Vec<String> = Vec::new();

    let run = async {
        loop {
            let (line, sink) = tokio::select! {
                line = next_line(&mut out_reader), if out_reader.is_some() => (line, &mut out_lines),
                line = next_line(&mut err_reader), if err_reader.is_some() => (line, &mut err_lines),
                else => break,
            };
            if let Some(line) = line {
                let clean = clean_progress_line(&line);
                if !clean.is_empty() {
                    on_line(&clean);
                }
                sink.push(line);
            }
        }
        child.wait().await
    };
    let result = timeout(Duration::from_secs(timeout_secs.max(1)), run).await;

    let timed_out = result.is_err();
    let mut stderr = err_lines.join("\n").trim().to_string();
    let status = match result {
        Ok(Ok(status)) => {
            tree_guard.disarm();
            Some(status)
        }
        Ok(Err(e)) => {
            if stderr.is_empty() {
                stderr = format!("wait failed: {e}");
            }
            None
        }
        Err(_) => None,
    };

    ExecOutput {
        success: status.is_some_and(|s| s.success()),
        exit_code: status.and_then(|s| s.code()),
        stdout: out_lines.join("\n").trim().to_string(),
        stderr,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn dry_run_outcome(
    detected: &DetectedHarness,
    plan: UpdatePlan,
    update_plugins: bool,
) -> UpdateOutcome {
    let mut command = plan.command.display_command();
    if update_plugins
        && !plan.plugins_only
        && let Some(plug) = plan_plugin_update(detected)
    {
        command = format!("{command} && {}", plug.display_command());
    }
    UpdateOutcome {
        harness_id: plan.harness_id,
        harness_name: plan.harness_name,
        method: plan.method,
        command,
        status: UpdateStatus::DryRun,
        old_version: plan.current_version.clone(),
        new_version: plan.target_version.or(plan.current_version),
        duration_ms: 0,
        message: Some("dry-run (not executed)".to_string()),
        stdout: None,
        stderr: None,
        plugins_updated: None,
        changed: false,
    }
}

/// Run update plans concurrently. `on_event` sees every outcome as soon as it settles, so callers
/// can persist it even if the run is interrupted later.
pub async fn execute_updates(
    items: Vec<(DetectedHarness, UpdatePlan)>,
    opts: RunOptions,
    on_event: EventSink<'_>,
) -> Vec<UpdateOutcome> {
    if items.is_empty() {
        return Vec::new();
    }

    if opts.dry_run {
        return items
            .into_iter()
            .map(|(detected, plan)| dry_run_outcome(&detected, plan, opts.update_plugins))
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
            (
                idx,
                run_plan(&detected, plan, opts, pb.as_ref(), on_event).await,
            )
        });
    }

    let mut indexed: Vec<(usize, UpdateOutcome)> = Vec::new();
    while let Some((idx, outcome)) = futs.next().await {
        on_event(RunEvent::Finished(&outcome));
        if opts.stream_lines && !opts.show_progress {
            println!("{}", format_outcome_line(&outcome));
            let _ = std::io::stdout().flush();
        }
        indexed.push((idx, outcome));
    }

    indexed.sort_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, o)| o).collect()
}

async fn run_plan(
    detected: &DetectedHarness,
    plan: UpdatePlan,
    opts: RunOptions,
    pb: Option<&ProgressBar>,
    on_event: EventSink<'_>,
) -> UpdateOutcome {
    let id = plan.harness_id.as_str();
    let command = plan.command.display_command();
    on_event(RunEvent::Started {
        id,
        command: &command,
    });
    if let Some(bar) = pb {
        bar.set_message(format!("running `{command}`"));
    }

    let exec = run_command_with_callback(&plan.command, opts.timeout_secs, |line| {
        on_event(RunEvent::Line { id, line });
        if let Some(bar) = pb {
            bar.set_message(truncate_chars(line, 68));
        }
    })
    .await;

    // Probe even after a failure: a half-finished update may have replaced or broken the binary.
    let (new_version, version_err) = probe_version(
        &detected.primary.path,
        &detected.spec.version_args,
        detected.spec.version_regex.as_deref(),
    )
    .await;

    let failure = if !exec.success {
        Some(exec.failure_summary())
    } else if new_version.is_none()
        && let Some(err) = version_err
    {
        Some(format!("binary still broken after update: {err}"))
    } else if let Some(want) = &plan.target_version
        && new_version.as_ref() != Some(want)
    {
        Some(format!(
            "expected {want}, but {} reports {}",
            detected.primary.path.display(),
            new_version.as_deref().unwrap_or("no version")
        ))
    } else {
        None
    };

    let changed = new_version != plan.current_version;
    let mut outcome = UpdateOutcome {
        status: UpdateStatus::Failed,
        old_version: plan.current_version,
        new_version,
        duration_ms: exec.duration_ms,
        message: None,
        stdout: None,
        stderr: None,
        plugins_updated: plan.plugins_only.then_some(exec.success),
        changed,
        command,
        harness_id: plan.harness_id,
        harness_name: plan.harness_name,
        method: plan.method,
    };

    if let Some(reason) = failure {
        if let Some(bar) = pb {
            bar.finish_with_message(format!("failed: {reason}"));
        }
        outcome.message = Some(reason);
        outcome.stdout = (!exec.stdout.is_empty()).then_some(exec.stdout);
        outcome.stderr = (!exec.stderr.is_empty()).then_some(exec.stderr);
        return outcome;
    }

    let mut plugin_err_note: Option<String> = None;
    if opts.update_plugins
        && !plan.plugins_only
        && let Some(plugin_cmd) = plan_plugin_update(detected)
    {
        if let Some(bar) = pb {
            bar.set_message(format!(
                "updating plugins (`{}`)...",
                plugin_cmd.display_command()
            ));
        }
        let plug_exec = run_command_with_callback(&plugin_cmd, opts.timeout_secs, |line| {
            on_event(RunEvent::Line {
                id: &outcome.harness_id,
                line,
            });
            if let Some(bar) = pb {
                bar.set_message(format!("plugins: {}", truncate_chars(line, 56)));
            }
        })
        .await;
        outcome.duration_ms += plug_exec.duration_ms;
        outcome.plugins_updated = Some(plug_exec.success);
        if !plug_exec.success {
            plugin_err_note = Some(plug_exec.failure_summary());
        }
    }

    outcome.status = match (&outcome.old_version, &outcome.new_version) {
        (Some(old), Some(new)) if old == new => UpdateStatus::UpToDate,
        (_, Some(_)) => UpdateStatus::Updated,
        _ => {
            let combined = format!("{}\n{}", exec.stdout, exec.stderr).to_ascii_lowercase();
            if [
                "already up to date",
                "already up-to-date",
                "is up to date",
                "already latest",
                "nothing to upgrade",
            ]
            .iter()
            .any(|phrase| combined.contains(phrase))
            {
                UpdateStatus::UpToDate
            } else {
                UpdateStatus::Updated
            }
        }
    };

    let mut summary = match (&outcome.old_version, &outcome.new_version, &outcome.status) {
        (Some(old), Some(new), UpdateStatus::Updated) => format!("{old} -> {new}"),
        (_, Some(v), UpdateStatus::UpToDate) => format!("up to date ({v})"),
        (None, Some(new), UpdateStatus::Updated) => format!("updated to {new}"),
        _ => "done".to_string(),
    };
    match outcome.plugins_updated {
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

    outcome.message = Some(summary);
    outcome.stdout = (opts.verbose && !exec.stdout.is_empty()).then_some(exec.stdout);
    outcome.stderr = (opts.verbose && !exec.stderr.is_empty()).then_some(exec.stderr);
    outcome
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
