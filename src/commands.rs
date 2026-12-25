use crate::{CliInstallMethod, run_options};
use agents::changelog::fetch_changelog;
use agents::config::{UserConfig, normalize_version, write_pin};
use agents::detect::{available_package_managers, detect_harnesses};
use agents::doctor::apply_fix;
use agents::history::{self, HistoryAction, HistoryEntry, history_path};
use agents::install::{bin_dir, install_and_verify};
use agents::manifest::Manifest;
use agents::model::{
    CommandSpec, DetectedHarness, HarnessSpec, InstallMethod, UpdateOutcome, UpdateStatus,
};
use agents::planner::{
    MethodChoice, parse_target, plan_install, plan_uninstall, plan_version_change,
};
use agents::registry::{
    DEFAULT_REGISTRY_URL, REGISTRY_PUBLIC_KEY, diff_registries, fetch_registry,
    load_base_registry_from, load_effective_registry, registry_cache_path, resolve_targets,
    store_registry,
};
use agents::runner::{RunEvent, execute_updates};
use agents::ui;
use anyhow::{Context, Result, bail};
use clap::Args;
use console::style;
use std::collections::{BTreeMap, HashSet};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::slice;

/// Everything a command needs to know about this machine and its configuration.
pub struct Machine<'a> {
    pub cfg: &'a UserConfig,
    pub cfg_path: &'a Path,
    pub path_entries: &'a [PathBuf],
}

#[derive(Args)]
pub struct InstallArgs {
    /// Harness ID(s) or aliases to install, optionally with a version (`codex@1.2.3`)
    #[arg(required = true)]
    names: Vec<String>,
    /// Force a specific installation method
    #[arg(short, long, value_enum)]
    method: Option<CliInstallMethod>,
    /// Print the install command without executing it
    #[arg(long)]
    dry_run: bool,
    /// Reinstall even if the harness is already detected on PATH
    #[arg(short, long)]
    force: bool,
    /// Timeout per install command in seconds
    #[arg(long)]
    timeout: Option<u64>,
}

#[derive(Args)]
pub struct UninstallArgs {
    /// Harness ID(s) or aliases to uninstall
    #[arg(required = true)]
    names: Vec<String>,
    /// Also remove shadowed copies found later on PATH
    #[arg(long)]
    all: bool,
    /// Print what would be removed without removing it
    #[arg(long)]
    dry_run: bool,
    /// Skip the confirmation prompt
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Args)]
pub struct RollbackArgs {
    /// Harness ID(s) or aliases, optionally with the version to return to (`codex@1.2.3`)
    #[arg(required = true)]
    names: Vec<String>,
    /// Pin to the restored version so the next `agents update` keeps it
    #[arg(long)]
    pin: bool,
    /// Print the rollback command without executing it
    #[arg(long)]
    dry_run: bool,
    /// Timeout per rollback in seconds
    #[arg(long)]
    timeout: Option<u64>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct PinArgs {
    /// Harness ID(s) to pin, at `id@version` or at the currently installed version
    #[arg(required = true)]
    names: Vec<String>,
}

#[derive(Args)]
pub struct UnpinArgs {
    /// Harness ID(s) to unpin
    #[arg(required = true)]
    names: Vec<String>,
}

#[derive(Args)]
pub struct HistoryArgs {
    /// Only show these harness IDs or aliases
    names: Vec<String>,
    /// Maximum number of entries to show
    #[arg(short = 'n', long, default_value_t = 20)]
    limit: usize,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct ExportArgs {
    /// Write to this file instead of stdout
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Args)]
pub struct SyncArgs {
    /// File written by `agents export` (`-` reads stdin)
    file: PathBuf,
    /// Match the exported versions exactly instead of installing the latest ones
    #[arg(long)]
    exact: bool,
    /// Print what would be installed without doing it
    #[arg(long)]
    dry_run: bool,
    /// Timeout per install command in seconds
    #[arg(long)]
    timeout: Option<u64>,
}

#[derive(Args)]
pub struct ChangelogArgs {
    /// Harness ID or alias
    name: String,
    /// Show releases after this version (defaults to the installed version)
    #[arg(long)]
    from: Option<String>,
    /// Show releases up to and including this version (defaults to the newest)
    #[arg(long)]
    to: Option<String>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct RegistryUpdateArgs {
    /// Override registry URL for this sync
    #[arg(long)]
    url: Option<String>,
    /// Show command changes without applying them
    #[arg(long)]
    dry_run: bool,
    /// Accept a registry without a valid signature (asks for confirmation)
    #[arg(long)]
    allow_unsigned: bool,
    /// Skip the confirmation prompt for unsigned registries
    #[arg(short = 'y', long)]
    yes: bool,
}

pub fn confirm(question: &str) -> Result<bool> {
    print!("{} {question} [y/N] ", style("?").cyan().bold());
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Event handler that logs every version change to the history file as soon as it happens.
pub fn history_recorder(action: HistoryAction) -> impl Fn(RunEvent<'_>) + Send + Sync {
    let path = history_path();
    move |event: RunEvent<'_>| {
        if let RunEvent::Finished(outcome) = event
            && let Some(entry) = HistoryEntry::from_outcome(outcome, action)
        {
            history::record(&path, &entry);
        }
    }
}

fn exit_code(any_failed: bool) -> ExitCode {
    if any_failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn print_failure(name: &str, action: &str, error: impl std::fmt::Display) {
    eprintln!(
        "{} Failed to {action} {name}: {error}",
        style("✗").red().bold()
    );
}

/// Resolve `name` / `name@version` arguments against the registry.
fn resolve_versioned(
    registry: &[HarnessSpec],
    names: &[String],
) -> Result<Vec<(HarnessSpec, Option<String>)>> {
    let mut targets: Vec<(HarnessSpec, Option<String>)> = Vec::new();
    for raw in names {
        let (name, version) = parse_target(raw)?;
        let spec = resolve_targets(registry, &[name])?[0];
        if let Some((_, seen)) = targets.iter().find(|(s, _)| s.id == spec.id) {
            if *seen != version {
                bail!("`{}` was requested twice with different versions", spec.id);
            }
            continue;
        }
        targets.push((spec.clone(), version));
    }
    Ok(targets)
}

fn resolve_owned(registry: &[HarnessSpec], names: &[String]) -> Result<Vec<HarnessSpec>> {
    Ok(resolve_targets(registry, names)?
        .into_iter()
        .cloned()
        .collect())
}

async fn detect_one(spec: &HarnessSpec, ctx: &Machine<'_>) -> Option<DetectedHarness> {
    detect_harnesses(slice::from_ref(spec), ctx.path_entries, true)
        .await
        .into_iter()
        .next()
}

/// A fresh install, planned and ready to run.
struct InstallJob<'a> {
    spec: &'a HarnessSpec,
    method: InstallMethod,
    command: CommandSpec,
    version: Option<&'a str>,
    /// Version being replaced, if any.
    previous: Option<String>,
    action: HistoryAction,
}

/// Run and verify one install, reporting the result. Returns false on failure.
async fn run_install(job: InstallJob<'_>, timeout_secs: u64, ctx: &Machine<'_>) -> bool {
    let name = style(&job.spec.name).bold();
    let command = job.command.display_command();
    println!(
        "{} Installing {name} via {} (`{command}`)...",
        style("->").cyan().bold(),
        style(job.method.as_str()).magenta()
    );

    let result = install_and_verify(
        job.spec,
        &job.command,
        job.version,
        timeout_secs,
        ctx.path_entries,
    )
    .await;
    let installed = match result {
        Ok(installed) => installed,
        Err(e) => {
            print_failure(&job.spec.name, "install", format!("{e:#}"));
            return false;
        }
    };

    let version = installed.harness.version.clone();
    println!(
        "{} Installed {name} {} ({:.1}s)",
        style("✓").green().bold(),
        version.as_deref().unwrap_or_default(),
        installed.duration_ms as f64 / 1000.0
    );
    if !installed.on_path {
        println!(
            "{} {} is not on this shell's PATH. Open a new shell or add it to your PATH.",
            style("!").yellow().bold(),
            ui::shorten_home(bin_dir(&installed.harness))
        );
    }
    if job.previous != version {
        let entry = HistoryEntry::new(
            job.action,
            &job.spec.id,
            job.method,
            job.previous,
            version,
            command,
        );
        history::record(&history_path(), &entry);
    }
    true
}

/// Move an installed harness to `version` with the method it was installed with.
async fn change_version(
    detected: DetectedHarness,
    version: &str,
    action: HistoryAction,
    opts: agents::runner::RunOptions,
) -> Result<UpdateOutcome> {
    let plan = plan_version_change(&detected, version)?;
    let mut outcomes =
        execute_updates(vec![(detected, plan)], opts, &history_recorder(action)).await;
    outcomes.pop().context("version change produced no outcome")
}

pub async fn install(args: InstallArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let targets = resolve_versioned(&registry, &args.names)?;
    let available_pms = available_package_managers(ctx.path_entries);
    let forced_method = args.method.map(InstallMethod::from);
    let choice = forced_method.map_or(MethodChoice::Any, MethodChoice::Force);
    let timeout_secs = args.timeout.unwrap_or(ctx.cfg.timeout_secs);

    let mut any_failed = false;
    for (spec, requested) in &targets {
        if let (Some(version), Some(pin)) = (requested, &spec.pin)
            && version != pin
        {
            println!(
                "{} {} is pinned to {pin}; the next `agents update` will return to it. Run `agents pin {}@{version}` to move the pin.",
                style("!").yellow().bold(),
                style(&spec.name).bold(),
                spec.id
            );
        }

        let existing = detect_one(spec, ctx).await;
        let previous = existing.as_ref().and_then(|d| d.version.clone());
        if let Some(found) = existing
            && !args.force
        {
            let location = format!(
                "{} is already installed at {} ({})",
                style(&spec.name).bold(),
                ui::shorten_home(&found.primary.path),
                found.primary.method
            );
            let warn = style("!").yellow().bold();
            match requested {
                Some(version) if found.version.as_ref() == Some(version) => {
                    println!("{} {location} at {version}.", style("·").dim());
                }
                Some(_) if forced_method.is_some_and(|m| m != found.primary.method) => {
                    any_failed = true;
                    println!(
                        "{warn} {location}. Run `agents uninstall {}` first, or use `--force` to add a second copy.",
                        spec.id
                    );
                }
                Some(version) => {
                    let opts = run_options(ctx.cfg, Some(timeout_secs), args.dry_run, false);
                    match change_version(found, version, HistoryAction::Update, opts).await {
                        Ok(outcome) => {
                            any_failed |= outcome.status == UpdateStatus::Failed;
                            if !opts.stream_lines {
                                println!("{}", ui::format_outcome_line(&outcome));
                            }
                        }
                        Err(e) => {
                            any_failed = true;
                            print_failure(&spec.name, "install", format!("{e:#}"));
                        }
                    }
                }
                None => println!(
                    "{warn} {location}. Use `--force` to reinstall or `agents update {}`.",
                    spec.id
                ),
            }
            continue;
        }

        let version = requested.as_deref().or(spec.pin.as_deref());
        let (method, command) = match plan_install(spec, choice, version, &available_pms) {
            Ok(planned) => planned,
            Err(e) => {
                any_failed = true;
                print_failure(&spec.name, "install", format!("{e:#}"));
                continue;
            }
        };
        if args.dry_run {
            print_dry_run(&spec.id, method, &command.display_command());
            continue;
        }
        let job = InstallJob {
            spec,
            method,
            command,
            version,
            previous,
            action: HistoryAction::Install,
        };
        any_failed |= !run_install(job, timeout_secs, ctx).await;
    }
    Ok(exit_code(any_failed))
}

fn print_dry_run(id: &str, method: InstallMethod, command: &str) {
    println!(
        "{} {} ({method}): {command}",
        style("~").cyan().bold(),
        style(id).bold()
    );
}

pub async fn uninstall(args: UninstallArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let targets = resolve_owned(&registry, &args.names)?;
    let detected = detect_harnesses(&targets, ctx.path_entries, true).await;

    let mut any_failed = false;
    for spec in &targets {
        if !detected.iter().any(|d| d.spec.id == spec.id) {
            any_failed = true;
            print_failure(&spec.name, "uninstall", "it is not installed on PATH");
        }
    }

    let mut planned = Vec::new();
    for harness in &detected {
        let shadowed = harness.shadowed.iter().filter(|_| args.all);
        for (idx, bin) in std::iter::once(&harness.primary)
            .chain(shadowed)
            .enumerate()
        {
            let actions = plan_uninstall(&harness.spec, bin)?;
            println!(
                "{} {} {} ({})",
                style("-").red().bold(),
                style(&harness.spec.name).bold(),
                ui::shorten_home(&bin.path),
                bin.method
            );
            for action in &actions {
                println!("    {}", style(action.describe()).dim());
            }
            let version = harness.version.clone().filter(|_| idx == 0);
            planned.push((harness, bin, actions, version));
        }
    }
    if args.dry_run || planned.is_empty() {
        return Ok(exit_code(any_failed));
    }
    if !args.yes {
        if !io::stdin().is_terminal() {
            bail!("`agents uninstall` requires `--yes` in non-interactive mode");
        }
        if !confirm("Remove these? Your settings and sessions are kept.")? {
            println!("{} Nothing removed.", style("-").dim());
            return Ok(exit_code(any_failed));
        }
    }

    let exists = |path: &Path| path.symlink_metadata().is_ok();
    for (harness, bin, actions, version) in planned {
        // One package can own several binaries, so an earlier step may have removed this one.
        if !exists(&bin.path) {
            continue;
        }
        let mut result = Ok(());
        for action in &actions {
            if let Err(e) = apply_fix(action).await {
                result = Err(e);
                break;
            }
        }
        if result.is_ok() && exists(&bin.path) {
            result = Err(anyhow::anyhow!("{} is still there", bin.path.display()));
        }
        if let Err(e) = result {
            any_failed = true;
            print_failure(&harness.spec.name, "uninstall", format!("{e:#}"));
            continue;
        }

        println!(
            "{} Uninstalled {} ({})",
            style("✓").green().bold(),
            style(&harness.spec.name).bold(),
            ui::shorten_home(&bin.path)
        );
        if !bin.broken_symlink && exists(&bin.resolved_path) {
            println!(
                "{} Left {} in place; delete it yourself if nothing else uses it.",
                style("!").yellow().bold(),
                ui::shorten_home(&bin.resolved_path)
            );
        }
        let steps: Vec<String> = actions.iter().map(|a| a.describe()).collect();
        let entry = HistoryEntry::new(
            HistoryAction::Uninstall,
            &harness.spec.id,
            bin.method,
            version,
            None,
            steps.join(" && "),
        );
        history::record(&history_path(), &entry);
        if let Some(next) = harness.shadowed.iter().find(|s| exists(&s.path)) {
            println!(
                "{} Another copy is now active at {} ({}). Use `--all` to remove every copy.",
                style("!").yellow().bold(),
                ui::shorten_home(&next.path),
                next.method
            );
        }
    }
    Ok(exit_code(any_failed))
}

pub async fn rollback(args: RollbackArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let targets = resolve_versioned(&registry, &args.names)?;
    let entries = history::load(&history_path())?;
    let opts = run_options(ctx.cfg, args.timeout, args.dry_run, args.json);

    let mut outcomes = Vec::new();
    let mut any_failed = false;
    for (spec, requested) in &targets {
        let detected = detect_one(spec, ctx).await;
        let current = detected.as_ref().and_then(|d| d.version.as_deref());
        let Some(version) = requested
            .clone()
            .or_else(|| history::rollback_target(&entries, &spec.id, current))
        else {
            any_failed = true;
            print_failure(
                &spec.name,
                "roll back",
                format!(
                    "no earlier version recorded. Name one with `agents rollback {}@<version>`",
                    spec.id
                ),
            );
            continue;
        };
        if current == Some(version.as_str()) {
            eprintln!(
                "{} {} is already at {version}.",
                style("·").dim(),
                style(&spec.name).bold()
            );
            continue;
        }

        let restored = match detected {
            Some(detected) if !detected.primary.broken_symlink => {
                match change_version(detected, &version, HistoryAction::Rollback, opts).await {
                    Ok(outcome) => {
                        if !args.json && !opts.stream_lines {
                            println!("{}", ui::format_outcome_line(&outcome));
                        }
                        let ok = outcome.status != UpdateStatus::Failed;
                        outcomes.push(outcome);
                        ok
                    }
                    Err(e) => {
                        print_failure(&spec.name, "roll back", format!("{e:#}"));
                        false
                    }
                }
            }
            // The bad update took the binary with it: reinstall the way it was installed before.
            _ => {
                if args.json {
                    bail!("{} is not on PATH; roll it back without --json", spec.name);
                }
                let choice = entries
                    .iter()
                    .rfind(|e| e.harness_id == spec.id)
                    .map_or(MethodChoice::Any, |e| MethodChoice::Prefer(e.method));
                let pms = available_package_managers(ctx.path_entries);
                match plan_install(spec, choice, Some(&version), &pms) {
                    Ok((method, command)) if args.dry_run => {
                        print_dry_run(&spec.id, method, &command.display_command());
                        true
                    }
                    Ok((method, command)) => {
                        let job = InstallJob {
                            spec,
                            method,
                            command,
                            version: Some(&version),
                            previous: None,
                            action: HistoryAction::Rollback,
                        };
                        run_install(job, opts.timeout_secs, ctx).await
                    }
                    Err(e) => {
                        print_failure(&spec.name, "roll back", format!("{e:#}"));
                        false
                    }
                }
            }
        };
        if !restored {
            any_failed = true;
            continue;
        }
        if args.dry_run {
            continue;
        }

        if args.pin {
            write_pin(ctx.cfg_path, &spec.id, Some(&version))?;
            eprintln!(
                "{} Pinned {} to {version}. Undo with `agents unpin {}`.",
                style("✓").green().bold(),
                style(&spec.name).bold(),
                spec.id
            );
        } else if spec.pin.as_ref() != Some(&version) {
            eprintln!(
                "{} The next `agents update` will move {} off {version}. Run `agents pin {}` to keep it.",
                style("!").yellow().bold(),
                spec.name,
                spec.id
            );
        }
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcomes)?);
    }
    Ok(exit_code(any_failed))
}

pub async fn pin(args: PinArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    for (spec, requested) in resolve_versioned(&registry, &args.names)? {
        let installed = detect_one(&spec, ctx).await.and_then(|d| d.version);
        let version = match (&requested, &installed) {
            (Some(version), _) => version.clone(),
            (None, Some(version)) => normalize_version(version)?,
            (None, None) => bail!(
                "{} has no readable installed version; use `agents pin {}@<version>`",
                spec.name,
                spec.id
            ),
        };
        write_pin(ctx.cfg_path, &spec.id, Some(&version))?;
        println!(
            "{} Pinned {} to {version}",
            style("✓").green().bold(),
            style(&spec.name).bold()
        );
        if let Some(installed) = installed.filter(|i| *i != version) {
            println!(
                "{} {installed} is installed. Run `agents update {}` to move to {version}.",
                style("->").cyan().bold(),
                spec.id
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn unpin(args: UnpinArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    for spec in resolve_owned(&registry, &args.names)? {
        if write_pin(ctx.cfg_path, &spec.id, None)? {
            println!(
                "{} Unpinned {}",
                style("✓").green().bold(),
                style(&spec.name).bold()
            );
        } else {
            println!("{} {} is not pinned.", style("·").dim(), spec.name);
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn show_history(args: HistoryArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let ids: HashSet<String> = if args.names.is_empty() {
        HashSet::new()
    } else {
        resolve_owned(&registry, &args.names)?
            .into_iter()
            .map(|s| s.id)
            .collect()
    };
    let newest_first: Vec<HistoryEntry> = history::load(&history_path())?
        .into_iter()
        .rev()
        .filter(|e| ids.is_empty() || ids.contains(&e.harness_id))
        .take(args.limit)
        .collect();
    if args.json {
        println!("{}", serde_json::to_string_pretty(&newest_first)?);
    } else {
        ui::print_history(&newest_first, history::now());
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn export(args: ExportArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let detected = detect_harnesses(&registry, ctx.path_entries, true).await;
    let manifest = Manifest::from_detected(&detected);
    let toml = manifest.to_toml()?;
    match args.output {
        Some(path) => {
            std::fs::write(&path, toml)
                .with_context(|| format!("failed to write {}", path.display()))?;
            eprintln!(
                "{} Exported {} harnesses to {}",
                style("✓").green().bold(),
                manifest.harnesses.len(),
                path.display()
            );
        }
        None => print!("{toml}"),
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn sync(args: SyncArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let raw = if args.file.as_os_str() == "-" {
        let mut raw = String::new();
        io::stdin().read_to_string(&mut raw)?;
        raw
    } else {
        std::fs::read_to_string(&args.file)
            .with_context(|| format!("failed to read {}", args.file.display()))?
    };
    let manifest = Manifest::parse(&raw)?;
    let registry = load_effective_registry(ctx.cfg)?;
    let pms = available_package_managers(ctx.path_entries);
    let opts = run_options(ctx.cfg, args.timeout, args.dry_run, false);

    let (mut done, mut present, mut failed) = (0usize, 0usize, 0usize);
    for entry in &manifest.harnesses {
        let Some(spec) = registry.iter().find(|h| h.id == entry.id) else {
            failed += 1;
            print_failure(
                &entry.id,
                "sync",
                "unknown harness. Copy its definition to this machine's config.toml",
            );
            continue;
        };
        let version = entry
            .pin
            .as_deref()
            .or(entry.version.as_deref().filter(|_| args.exact));

        let ok = match detect_one(spec, ctx).await {
            Some(found) if !found.primary.broken_symlink => {
                let wanted = version.filter(|v| found.version.as_deref() != Some(*v));
                let Some(wanted) = wanted else {
                    present += 1;
                    save_synced_pin(entry.pin.as_deref(), spec, args.dry_run, ctx)?;
                    continue;
                };
                match change_version(found, wanted, HistoryAction::Update, opts).await {
                    Ok(outcome) => {
                        if !opts.stream_lines {
                            println!("{}", ui::format_outcome_line(&outcome));
                        }
                        outcome.status != UpdateStatus::Failed
                    }
                    Err(e) => {
                        print_failure(&spec.name, "sync", format!("{e:#}"));
                        false
                    }
                }
            }
            _ => {
                let choice = entry.method.map_or(MethodChoice::Any, MethodChoice::Prefer);
                match plan_install(spec, choice, version, &pms) {
                    Ok((method, command)) if args.dry_run => {
                        print_dry_run(&spec.id, method, &command.display_command());
                        true
                    }
                    Ok((method, command)) => {
                        let job = InstallJob {
                            spec,
                            method,
                            command,
                            version,
                            previous: None,
                            action: HistoryAction::Install,
                        };
                        run_install(job, opts.timeout_secs, ctx).await
                    }
                    Err(e) => {
                        print_failure(&spec.name, "sync", format!("{e:#}"));
                        false
                    }
                }
            }
        };
        if ok {
            done += 1;
            save_synced_pin(entry.pin.as_deref(), spec, args.dry_run, ctx)?;
        } else {
            failed += 1;
        }
    }

    let verb = if args.dry_run { "planned" } else { "changed" };
    println!(
        "\n{} {done} {verb}, {present} already in place, {failed} failed.",
        style("Summary:").bold()
    );
    Ok(exit_code(failed > 0))
}

/// Carry a pin over from a manifest once the harness really is at that version.
fn save_synced_pin(
    pin: Option<&str>,
    spec: &HarnessSpec,
    dry_run: bool,
    ctx: &Machine<'_>,
) -> Result<()> {
    if let Some(pin) = pin
        && !dry_run
        && spec.pin.as_deref() != Some(pin)
    {
        write_pin(ctx.cfg_path, &spec.id, Some(pin))?;
    }
    Ok(())
}

pub async fn changelog(args: ChangelogArgs, ctx: &Machine<'_>) -> Result<ExitCode> {
    let registry = load_effective_registry(ctx.cfg)?;
    let spec = resolve_targets(&registry, slice::from_ref(&args.name))?[0];
    let Some(repo) = spec
        .changelog_repo
        .as_ref()
        .or(spec.packages.github.as_ref())
    else {
        bail!(
            "{} has no GitHub releases to read. See {}",
            spec.name,
            spec.homepage.as_deref().unwrap_or("its homepage")
        );
    };
    let from = match args.from {
        Some(from) => normalize_version(&from)?,
        None => detect_one(spec, ctx)
            .await
            .and_then(|d| d.version)
            .with_context(|| {
                format!(
                    "{} has no readable installed version; pass `--from <version>`",
                    spec.name
                )
            })?,
    };
    let to = args.to.as_deref().map(normalize_version).transpose()?;
    let changelog = fetch_changelog(repo, &from, to.as_deref()).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&changelog.releases)?);
    } else {
        ui::print_changelog(&spec.name, &from, &changelog.releases);
    }
    if changelog.omitted > 0 {
        eprintln!(
            "{} {} older release(s) after {from} not shown. Use `--to` to read them, or see https://github.com/{repo}/releases",
            style("!").yellow().bold(),
            changelog.omitted
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Fetch the registry, refusing unsigned ones, and refresh the cache before another command runs.
pub async fn refresh_registry(cfg: &UserConfig, quiet: bool) -> Result<()> {
    let url = cfg.registry_url.as_deref().unwrap_or(DEFAULT_REGISTRY_URL);
    let key = cfg
        .registry_public_key
        .as_deref()
        .unwrap_or(REGISTRY_PUBLIC_KEY);
    let cache = registry_cache_path();
    let (current, _) = load_base_registry_from(&cache)?;
    let fetched = fetch_registry(url, Some(key)).await?;
    store_registry(&fetched, &cache)?;
    if !quiet {
        eprint!(
            "{}",
            ui::format_registry_changes(&diff_registries(&current, &fetched.harnesses))
        );
        eprintln!(
            "{} Synced {} harnesses to {}",
            style("✓").green().bold(),
            fetched.harnesses.len(),
            cache.display()
        );
    }
    Ok(())
}

pub async fn registry_update(args: RegistryUpdateArgs, cfg: &UserConfig) -> Result<ExitCode> {
    let url = args
        .url
        .as_deref()
        .or(cfg.registry_url.as_deref())
        .unwrap_or(DEFAULT_REGISTRY_URL);
    let key = cfg
        .registry_public_key
        .as_deref()
        .unwrap_or(REGISTRY_PUBLIC_KEY);
    let cache = registry_cache_path();
    let (current, _) = load_base_registry_from(&cache)?;
    let fetched = fetch_registry(url, (!args.allow_unsigned).then_some(key)).await?;

    let changes = diff_registries(&current, &fetched.harnesses);
    print!("{}", ui::format_registry_changes(&changes));
    if args.dry_run {
        let harnesses: BTreeMap<&str, ()> = changes
            .iter()
            .map(|c| (c.harness_id.as_str(), ()))
            .collect();
        println!(
            "{} {} harness(es) would change; nothing was written.",
            style("~").cyan().bold(),
            harnesses.len()
        );
        return Ok(ExitCode::SUCCESS);
    }
    if args.allow_unsigned && !args.yes {
        if !io::stdin().is_terminal() {
            bail!("an unsigned registry requires `--yes` in non-interactive mode");
        }
        if !confirm("This registry is not signed. Trust the commands above?")? {
            println!("{} Registry unchanged.", style("-").dim());
            return Ok(ExitCode::SUCCESS);
        }
    }
    store_registry(&fetched, &cache)?;
    println!(
        "{} Synced {} harnesses from {url} -> {}",
        style("✓").green().bold(),
        fetched.harnesses.len(),
        cache.display()
    );
    Ok(ExitCode::SUCCESS)
}
