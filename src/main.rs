use agents::check::check_harnesses;
use agents::config::{UserConfig, config_path, load_config, write_starter_config};
use agents::detect::{available_package_managers, detect_harnesses, path_entries_from_env};
use agents::doctor::{apply_fix, diagnose};
use agents::model::{
    Diagnostic, HarnessCategory, InstallMethod, Severity, UpdateOutcome, UpdateStatus,
};
use agents::planner::{plan_install, plan_update};
use agents::registry::{
    DEFAULT_REGISTRY_URL, RegistryOrigin, clear_registry_cache, load_base_registry_from,
    load_effective_registry, registry_cache_path, resolve_targets, sync_registry,
};
use agents::runner::{RunOptions, execute_updates, run_command};
use agents::ui;
use anyhow::Result;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use console::style;
use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "agents",
    version,
    about = "Unified CLI to discover, check, install, diagnose, and update AI coding agent harnesses",
    propagate_version = true
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Update installed agent harnesses (all installed by default)
    Update(UpdateArgs),
    /// List installed (or all supported) agent harnesses
    List(ListArgs),
    /// Check installed agent harnesses against latest published versions
    Check(CheckArgs),
    /// Install one or more agent harnesses
    Install(InstallArgs),
    /// Diagnose shadowed installs, broken binaries, and PATH issues
    Doctor(DoctorArgs),
    /// Manage user configuration (~/.config/agents/config.toml)
    Config(ConfigArgs),
    /// Sync or inspect the cached remote harness registry
    Registry(RegistryArgs),
    /// Generate shell completion scripts
    Completions(CompletionsArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum CliCategory {
    Agent,
    Openclaw,
    Orchestrator,
}

impl From<CliCategory> for HarnessCategory {
    fn from(value: CliCategory) -> Self {
        match value {
            CliCategory::Agent => HarnessCategory::Agent,
            CliCategory::Openclaw => HarnessCategory::Openclaw,
            CliCategory::Orchestrator => HarnessCategory::Orchestrator,
        }
    }
}

#[derive(Args)]
struct UpdateArgs {
    /// Specific harness IDs or aliases to update (defaults to all installed)
    names: Vec<String>,
    /// Filter by category (agent, openclaw, orchestrator)
    #[arg(short = 'c', long, value_enum)]
    category: Option<CliCategory>,
    /// Skip specific harnesses on this run (comma-separated or repeatable)
    #[arg(long, value_delimiter = ',')]
    skip: Vec<String>,
    /// Check remote registries first and skip harnesses confirmed up to date
    #[arg(short = 'o', long, visible_alias = "fast")]
    only_outdated: bool,
    /// Also update harness plugins/extensions where supported (omp, pi, amp)
    #[arg(long)]
    plugins: bool,
    /// Show the exact update commands without running them
    #[arg(long)]
    dry_run: bool,
    /// Maximum concurrent updates (package-manager locks are serialized automatically)
    #[arg(short = 'j', long)]
    concurrency: Option<usize>,
    /// Timeout per harness update in seconds
    #[arg(long)]
    timeout: Option<u64>,
    /// Include harnesses excluded/disabled in config.toml
    #[arg(long)]
    include_disabled: bool,
    /// Refresh remote harness registry before running
    #[arg(long)]
    sync_registry: bool,
    /// Print full stdout/stderr of update commands
    #[arg(short = 'v', long)]
    verbose: bool,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ListArgs {
    /// Show all supported harnesses, including those not installed
    #[arg(short, long)]
    all: bool,
    /// Filter by category (agent, openclaw, orchestrator)
    #[arg(short = 'c', long, value_enum)]
    category: Option<CliCategory>,
    /// Refresh remote harness registry before listing
    #[arg(long)]
    sync_registry: bool,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CheckArgs {
    /// Specific harness IDs or aliases to check (defaults to all installed)
    names: Vec<String>,
    /// Filter by category (agent, openclaw, orchestrator)
    #[arg(short = 'c', long, value_enum)]
    category: Option<CliCategory>,
    /// Refresh remote harness registry before checking
    #[arg(long)]
    sync_registry: bool,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Clone, ValueEnum)]
enum CliInstallMethod {
    Script,
    Brew,
    BrewCask,
    Bun,
    Npm,
    Pnpm,
    Yarn,
    Uv,
    Pipx,
    Cargo,
    Scoop,
    Winget,
}

impl From<CliInstallMethod> for InstallMethod {
    fn from(value: CliInstallMethod) -> Self {
        match value {
            CliInstallMethod::Script => InstallMethod::Script,
            CliInstallMethod::Brew => InstallMethod::BrewFormula,
            CliInstallMethod::BrewCask => InstallMethod::BrewCask,
            CliInstallMethod::Bun => InstallMethod::Bun,
            CliInstallMethod::Npm => InstallMethod::Npm,
            CliInstallMethod::Pnpm => InstallMethod::Pnpm,
            CliInstallMethod::Yarn => InstallMethod::Yarn,
            CliInstallMethod::Uv => InstallMethod::Uv,
            CliInstallMethod::Pipx => InstallMethod::Pipx,
            CliInstallMethod::Cargo => InstallMethod::Cargo,
            CliInstallMethod::Scoop => InstallMethod::Scoop,
            CliInstallMethod::Winget => InstallMethod::Winget,
        }
    }
}

#[derive(Args)]
struct InstallArgs {
    /// Harness ID(s) or aliases to install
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
struct DoctorArgs {
    /// Automatically fix fixable issues (prompts for confirmation unless --yes is passed)
    #[arg(long)]
    fix: bool,
    /// Skip confirmation prompts when running with --fix
    #[arg(short = 'y', long)]
    yes: bool,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ConfigArgs {
    #[command(subcommand)]
    action: ConfigAction,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print the active config file path
    Path,
    /// Write a commented starter config.toml
    Init {
        /// Overwrite existing config file
        #[arg(short, long)]
        force: bool,
    },
    /// Show effective configuration (merged defaults + config.toml)
    Show,
}

#[derive(Args)]
struct RegistryArgs {
    #[command(subcommand)]
    action: RegistryAction,
}

#[derive(Subcommand)]
enum RegistryAction {
    /// Fetch and validate the latest harness registry from GitHub
    Update {
        /// Override registry URL for this sync
        #[arg(long)]
        url: Option<String>,
    },
    /// Show active registry source (cached vs built-in) and cache path
    Path,
    /// Remove the cached remote registry and revert to built-in
    Clear,
}

#[derive(Args)]
struct CompletionsArgs {
    /// Target shell
    #[arg(value_enum)]
    shell: Shell,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{} {err:#}", style("error:").red().bold());
            ExitCode::FAILURE
        }
    }
}

async fn maybe_sync_registry(cfg: &UserConfig, should_sync: bool, quiet: bool) -> Result<()> {
    if !should_sync {
        return Ok(());
    }
    let url = cfg.registry_url.as_deref().unwrap_or(DEFAULT_REGISTRY_URL);
    let cache = registry_cache_path();
    let count = sync_registry(url, &cache).await?;
    if !quiet {
        eprintln!(
            "{} Synced {count} harnesses to {}",
            style("✓").green().bold(),
            cache.display()
        );
    }
    Ok(())
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let cfg_path = config_path();

    if let Commands::Completions(args) = cli.command {
        let mut cmd = Cli::command();
        generate(args.shell, &mut cmd, "agents", &mut io::stdout());
        return Ok(ExitCode::SUCCESS);
    }

    if let Commands::Config(args) = cli.command {
        return handle_config(args, &cfg_path);
    }

    if let Commands::Registry(args) = cli.command {
        let cfg = load_config(&cfg_path).unwrap_or_default();
        return handle_registry(args, &cfg).await;
    }

    if let Commands::Doctor(args) = cli.command {
        return handle_doctor(args, &cfg_path).await;
    }

    let cfg = load_config(&cfg_path)?;
    let path_entries = path_entries_from_env();

    match cli.command {
        Commands::List(args) => {
            maybe_sync_registry(&cfg, args.sync_registry, args.json).await?;
            let registry = load_effective_registry(&cfg)?;
            let filtered_registry: Vec<_> = match args.category {
                Some(cat) => {
                    let c = HarnessCategory::from(cat);
                    registry.into_iter().filter(|h| h.category == c).collect()
                }
                None => registry,
            };
            let detected = detect_harnesses(&filtered_registry, &path_entries, true).await;
            if args.json {
                if args.all {
                    let payload = serde_json::json!({
                        "installed": detected,
                        "registry": filtered_registry,
                    });
                    println!("{}", serde_json::to_string_pretty(&payload)?);
                } else {
                    println!("{}", serde_json::to_string_pretty(&detected)?);
                }
            } else {
                ui::print_list(&detected, &filtered_registry, args.all);
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Check(args) => {
            maybe_sync_registry(&cfg, args.sync_registry, args.json).await?;
            let registry = load_effective_registry(&cfg)?;
            let targets = resolve_targets(&registry, &args.names)?;
            let target_specs: Vec<_> = targets
                .into_iter()
                .filter(|h| args.category.is_none_or(|c| h.category == c.into()))
                .cloned()
                .collect();
            let detected = detect_harnesses(&target_specs, &path_entries, true).await;
            if !args.names.is_empty() && detected.is_empty() {
                anyhow::bail!("none of the requested harnesses are currently installed on PATH");
            }
            let results = check_harnesses(&detected).await;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                ui::print_check(&results);
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Update(args) => {
            maybe_sync_registry(&cfg, args.sync_registry, args.json).await?;
            let registry = load_effective_registry(&cfg)?;
            let explicit_selection = !args.names.is_empty();
            let targets = resolve_targets(&registry, &args.names)?;
            let target_specs: Vec<_> = targets
                .into_iter()
                .filter(|h| args.category.is_none_or(|c| h.category == c.into()))
                .cloned()
                .collect();
            let detected = detect_harnesses(&target_specs, &path_entries, true).await;

            if explicit_selection && detected.is_empty() {
                anyhow::bail!(
                    "none of the requested harnesses are installed. Use `agents install <name>` first."
                );
            }

            // Optional check-first pass for `--only-outdated` / `--fast`
            let outdated_map: HashMap<String, Option<bool>> = if args.only_outdated {
                check_harnesses(&detected)
                    .await
                    .into_iter()
                    .map(|r| (r.harness_id, r.outdated))
                    .collect()
            } else {
                HashMap::new()
            };

            let mut to_run = Vec::new();
            let mut pre_resolved = Vec::new();

            for d in detected {
                if args.skip.iter().any(|s| d.spec.matches_query(s)) {
                    pre_resolved.push(UpdateOutcome {
                        harness_id: d.spec.id,
                        harness_name: d.spec.name,
                        method: d.primary.method,
                        command: String::new(),
                        status: UpdateStatus::Skipped,
                        old_version: d.version,
                        new_version: None,
                        duration_ms: 0,
                        message: Some("skipped via --skip".to_string()),
                        stdout: None,
                        stderr: None,
                        plugins_updated: None,
                    });
                    continue;
                }

                if d.spec.disabled && !explicit_selection && !args.include_disabled {
                    pre_resolved.push(UpdateOutcome {
                        harness_id: d.spec.id,
                        harness_name: d.spec.name,
                        method: d.primary.method,
                        command: String::new(),
                        status: UpdateStatus::Skipped,
                        old_version: d.version,
                        new_version: None,
                        duration_ms: 0,
                        message: Some("excluded in config.toml".to_string()),
                        stdout: None,
                        stderr: None,
                        plugins_updated: None,
                    });
                    continue;
                }

                if d.primary.broken_symlink {
                    pre_resolved.push(UpdateOutcome {
                        harness_id: d.spec.id,
                        harness_name: d.spec.name,
                        method: d.primary.method,
                        command: String::new(),
                        status: UpdateStatus::Failed,
                        old_version: None,
                        new_version: None,
                        duration_ms: 0,
                        message: Some(format!(
                            "broken symlink at {} (run `agents doctor --fix`)",
                            d.primary.path.display()
                        )),
                        stdout: None,
                        stderr: None,
                        plugins_updated: None,
                    });
                    continue;
                }

                if args.only_outdated
                    && !args.plugins
                    && matches!(outdated_map.get(&d.spec.id), Some(Some(false)))
                {
                    let ver = d.version.clone();
                    pre_resolved.push(UpdateOutcome {
                        harness_id: d.spec.id,
                        harness_name: d.spec.name,
                        method: d.primary.method,
                        command: String::new(),
                        status: UpdateStatus::UpToDate,
                        old_version: ver.clone(),
                        new_version: ver,
                        duration_ms: 0,
                        message: Some("up to date (checked)".to_string()),
                        stdout: None,
                        stderr: None,
                        plugins_updated: None,
                    });
                    continue;
                }

                match plan_update(&d) {
                    Ok(plan) => to_run.push((d, plan)),
                    Err(e) => pre_resolved.push(UpdateOutcome {
                        harness_id: d.spec.id,
                        harness_name: d.spec.name,
                        method: d.primary.method,
                        command: String::new(),
                        status: UpdateStatus::Skipped,
                        old_version: d.version,
                        new_version: None,
                        duration_ms: 0,
                        message: Some(e.to_string()),
                        stdout: None,
                        stderr: None,
                        plugins_updated: None,
                    }),
                }
            }

            let concurrency = args.concurrency.unwrap_or(cfg.concurrency);
            let timeout_secs = args.timeout.unwrap_or(cfg.timeout_secs);
            let show_progress = !args.json && !args.dry_run && std::io::stderr().is_terminal();
            let stream_lines = !args.json && !args.dry_run && !show_progress;

            if stream_lines {
                for o in &pre_resolved {
                    println!("{}", ui::format_outcome_line(o));
                }
            }

            let mut outcomes = execute_updates(
                to_run,
                RunOptions {
                    concurrency,
                    timeout_secs,
                    dry_run: args.dry_run,
                    show_progress,
                    stream_lines,
                    update_plugins: args.plugins,
                    verbose: args.verbose,
                },
            )
            .await;
            outcomes.extend(pre_resolved);

            let any_failed = outcomes.iter().any(|o| o.status == UpdateStatus::Failed);
            if args.json {
                println!("{}", serde_json::to_string_pretty(&outcomes)?);
            } else {
                ui::print_update_outcomes(&outcomes, stream_lines, args.verbose);
            }

            Ok(if any_failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Commands::Install(args) => {
            let registry = load_effective_registry(&cfg)?;
            let targets = resolve_targets(&registry, &args.names)?;
            let target_specs: Vec<_> = targets.into_iter().cloned().collect();
            let existing = detect_harnesses(&target_specs, &path_entries, false).await;
            let available_pms = available_package_managers(&path_entries);
            let requested_method = args.method.map(InstallMethod::from);
            let timeout_secs = args.timeout.unwrap_or(cfg.timeout_secs);

            let mut any_failed = false;
            for spec in &target_specs {
                if let Some(found) = existing.iter().find(|e| e.spec.id == spec.id)
                    && !args.force
                {
                    println!(
                        "{} {} is already installed at {} ({}). Use `--force` to reinstall or `agents update {}`.",
                        style("!").yellow().bold(),
                        style(&spec.name).bold(),
                        ui::shorten_home(&found.primary.path),
                        found.primary.method,
                        spec.id
                    );
                    continue;
                }

                let (method, cmd) = plan_install(spec, requested_method, &available_pms)?;
                let cmd_display = cmd.display_command();

                if args.dry_run {
                    println!(
                        "{} {} ({method}): {}",
                        style("~").cyan().bold(),
                        style(&spec.id).bold(),
                        cmd_display
                    );
                    continue;
                }

                println!(
                    "{} Installing {} via {} (`{cmd_display}`)...",
                    style("->").cyan().bold(),
                    style(&spec.name).bold(),
                    style(method.as_str()).magenta()
                );

                let exec = run_command(&cmd, timeout_secs).await;
                if exec.success {
                    println!(
                        "{} Installed {} ({:.1}s)",
                        style("✓").green().bold(),
                        style(&spec.name).bold(),
                        exec.duration_ms as f64 / 1000.0
                    );
                } else {
                    any_failed = true;
                    eprintln!(
                        "{} Failed to install {}: {}",
                        style("✗").red().bold(),
                        spec.name,
                        if !exec.stderr.is_empty() {
                            exec.stderr
                        } else {
                            exec.stdout
                        }
                    );
                }
            }

            Ok(if any_failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Commands::Doctor(_)
        | Commands::Config(_)
        | Commands::Registry(_)
        | Commands::Completions(_) => unreachable!(),
    }
}

fn handle_config(args: ConfigArgs, cfg_path: &std::path::Path) -> Result<ExitCode> {
    match args.action {
        ConfigAction::Path => {
            println!("{}", cfg_path.display());
        }
        ConfigAction::Init { force } => {
            let created = write_starter_config(cfg_path, force)?;
            if created {
                println!(
                    "{} Wrote starter config to {}",
                    style("✓").green().bold(),
                    cfg_path.display()
                );
            } else {
                println!(
                    "{} Config already exists at {} (pass `--force` to overwrite)",
                    style("!").yellow().bold(),
                    cfg_path.display()
                );
            }
        }
        ConfigAction::Show => {
            let cfg = load_config(cfg_path)?;
            println!("{}", toml::to_string_pretty(&cfg)?);
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn handle_registry(args: RegistryArgs, cfg: &UserConfig) -> Result<ExitCode> {
    let cache_path = registry_cache_path();
    match args.action {
        RegistryAction::Update { url } => {
            let target_url = url
                .as_deref()
                .or(cfg.registry_url.as_deref())
                .unwrap_or(DEFAULT_REGISTRY_URL);
            let count = sync_registry(target_url, &cache_path).await?;
            println!(
                "{} Synced {count} harnesses from {} -> {}",
                style("✓").green().bold(),
                target_url,
                cache_path.display()
            );
        }
        RegistryAction::Path => {
            let (specs, origin) = load_base_registry_from(&cache_path)?;
            let source_label = match origin {
                RegistryOrigin::Cache(_) => "cached (remote)",
                RegistryOrigin::Builtin => "built-in",
            };
            println!("cache:  {}", cache_path.display());
            println!("active: {source_label} ({} harnesses)", specs.len());
        }
        RegistryAction::Clear => {
            if clear_registry_cache(&cache_path)? {
                println!(
                    "{} Removed cached registry {}; reverted to built-in.",
                    style("✓").green().bold(),
                    cache_path.display()
                );
            } else {
                println!(
                    "{} No cached registry at {} (already using built-in).",
                    style("·").dim(),
                    cache_path.display()
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn handle_doctor(args: DoctorArgs, cfg_path: &std::path::Path) -> Result<ExitCode> {
    let mut diags = Vec::new();
    let cfg = match load_config(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            diags.push(Diagnostic {
                severity: Severity::Error,
                code: "CONFIG_ERROR".to_string(),
                subject: cfg_path.display().to_string(),
                message: format!("{e:#}"),
                hint: Some("Fix the TOML syntax or run `agents config init --force`.".to_string()),
                fix: None,
            });
            UserConfig::default()
        }
    };

    let registry = load_effective_registry(&cfg)?;
    let path_entries = path_entries_from_env();
    let detected = detect_harnesses(&registry, &path_entries, true).await;
    diags.extend(diagnose(&detected, &path_entries));

    if args.fix {
        let fixable: Vec<_> = diags
            .iter()
            .filter_map(|d| d.fix.as_ref().map(|f| (d, f)))
            .collect();

        if fixable.is_empty() {
            if !args.json {
                ui::print_diagnostics(&diags);
                println!("\n{} Nothing to auto-fix.", style("·").dim());
            } else {
                println!("{}", serde_json::to_string_pretty(&diags)?);
            }
            let has_errors = diags.iter().any(|d| d.severity == Severity::Error);
            return Ok(if has_errors {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            });
        }

        if !args.yes && !io::stdin().is_terminal() {
            anyhow::bail!("`agents doctor --fix` requires `--yes` in non-interactive mode");
        }

        let mut any_fix_failed = false;
        for (diag, action) in fixable {
            let proceed = if args.yes {
                true
            } else {
                print!(
                    "{} [{}] {} — run `{}`? [y/N] ",
                    style("?").cyan().bold(),
                    diag.subject,
                    diag.code,
                    style(action.describe()).bold()
                );
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
            };

            if !proceed {
                println!("{} skipped {}", style("-").dim(), action.describe());
                continue;
            }

            match apply_fix(action).await {
                Ok(msg) => println!(
                    "{} Fixed {}: {msg}",
                    style("✓").green().bold(),
                    diag.subject
                ),
                Err(e) => {
                    any_fix_failed = true;
                    eprintln!(
                        "{} Failed to fix {}: {e:#}",
                        style("✗").red().bold(),
                        diag.subject
                    );
                }
            }
        }

        return Ok(if any_fix_failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }

    let has_errors = diags.iter().any(|d| d.severity == Severity::Error);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&diags)?);
    } else {
        ui::print_diagnostics(&diags);
    }

    Ok(if has_errors {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
