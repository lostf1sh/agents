use crate::config::normalize_version;
use crate::model::{
    CommandSpec, DetectedBinary, DetectedHarness, FixAction, HarnessSpec, InstallMethod,
    UpdateOutcome, UpdatePlan, UpdateStatus,
};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// How strictly an install method was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodChoice {
    /// Use the registry's preference order.
    Any,
    /// Try this method first, then fall back to the registry's preference order.
    Prefer(InstallMethod),
    /// Use this method or fail, even if its package manager was not found on PATH.
    Force(InstallMethod),
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

fn update_plan(detected: &DetectedHarness, command: CommandSpec) -> UpdatePlan {
    let method = detected.primary.method;
    UpdatePlan {
        harness_id: detected.spec.id.clone(),
        harness_name: detected.spec.name.clone(),
        method,
        current_version: detected.version.clone(),
        command,
        lock_group: format!("{:?}", method.lock_group()),
        target_version: None,
        plugins_only: false,
    }
}

/// Split `codex@1.2.3` into a harness query and an optional version. `@latest` means no version.
pub fn parse_target(raw: &str) -> Result<(String, Option<String>)> {
    match raw.split_once('@') {
        None => Ok((raw.to_string(), None)),
        Some((name, "latest")) if !name.is_empty() => Ok((name.to_string(), None)),
        Some((name, version)) if !name.is_empty() => {
            Ok((name.to_string(), Some(normalize_version(version)?)))
        }
        Some(_) => bail!("`{raw}` has no harness name before `@`"),
    }
}

/// Global install command for the npm-compatible package managers.
fn node_install(method: InstallMethod, spec: &HarnessSpec, target: String) -> CommandSpec {
    let (program, mut args) = match method {
        InstallMethod::Bun if spec.packages.needs_postinstall => {
            ("bun", strings(&["install", "-g", "--trust"]))
        }
        InstallMethod::Bun => ("bun", strings(&["install", "-g"])),
        InstallMethod::Pnpm => ("pnpm", strings(&["add", "-g"])),
        InstallMethod::Yarn => ("yarn", strings(&["global", "add"])),
        _ => ("npm", strings(&["install", "-g"])),
    };
    args.push(target);
    CommandSpec::direct(program, args)
}

/// Decide what `agents update` does with one harness: a command to run, or a settled outcome.
pub fn plan_or_resolve(
    detected: DetectedHarness,
    update_plugins: bool,
) -> Result<(DetectedHarness, UpdatePlan), Box<UpdateOutcome>> {
    let resolve = |d, status, msg: String| Err(Box::new(UpdateOutcome::resolved(d, status, msg)));

    if detected.primary.broken_symlink {
        let msg = format!(
            "broken symlink at {} (run `agents doctor --fix`)",
            detected.primary.path.display()
        );
        return resolve(detected, UpdateStatus::Failed, msg);
    }
    if let Some(pin) = detected.held_pin() {
        if update_plugins && let Some(command) = plan_plugin_update(&detected) {
            let mut plan = update_plan(&detected, command);
            plan.plugins_only = true;
            return Ok((detected, plan));
        }
        let msg = format!("pinned at {pin}");
        return resolve(detected, UpdateStatus::Skipped, msg);
    }
    match plan_update(&detected) {
        Ok(plan) => Ok((detected, plan)),
        Err(e) => resolve(detected, UpdateStatus::Skipped, e.to_string()),
    }
}

pub fn plan_update(detected: &DetectedHarness) -> Result<UpdatePlan> {
    let spec = &detected.spec;
    let method = detected.primary.method;
    let bin = detected.primary.path.to_string_lossy().to_string();

    // 1. A pin replaces "latest" as the thing to converge on.
    if let Some(pin) = &spec.pin {
        return plan_version_change(detected, pin);
    }

    // 2. User-specified custom update_cmd wins over every built-in strategy.
    if let Some(custom) = &spec.update_cmd
        && let Some((program, args)) = custom.split_first()
    {
        return Ok(update_plan(
            detected,
            CommandSpec::direct(program.clone(), args.to_vec()),
        ));
    }

    // 3. If harness explicitly prefers its own self-updater even when installed via a package manager
    //    (e.g. `omp update`), use it — while still keeping the PM lock group to avoid concurrent PM locks.
    if let Some(self_upd) = &spec.self_update
        && self_upd.prefer_over_pm
    {
        return Ok(update_plan(
            detected,
            CommandSpec::direct(bin, self_upd.args.clone()),
        ));
    }

    // 4. Match detected install method.
    let detected_pkg = detected.primary.detected_package.as_deref();
    let command = match method {
        InstallMethod::Standalone | InstallMethod::Script | InstallMethod::Unknown => {
            if let Some(self_upd) = &spec.self_update {
                CommandSpec::direct(bin, self_upd.args.clone())
            } else if let Some(script) = platform_install_script(spec) {
                CommandSpec::shell_script(script)
            } else {
                bail!(
                    "{} is installed standalone at {}, but has no known self-update command. Set `update_cmd` in config.toml.",
                    spec.name,
                    detected.primary.path.display()
                );
            }
        }
        InstallMethod::Bun | InstallMethod::Npm | InstallMethod::Pnpm | InstallMethod::Yarn => {
            let pkg = detected_pkg
                .or(spec.packages.npm.as_deref())
                .with_context(|| {
                    format!(
                        "cannot update {} via {method}: unknown npm package name",
                        spec.name
                    )
                })?;
            node_install(method, spec, format!("{pkg}@latest"))
        }
        InstallMethod::BrewFormula => {
            let formula = brew_name(detected).with_context(|| {
                format!("cannot update {} via brew: unknown formula name", spec.name)
            })?;
            CommandSpec::direct("brew", vec!["upgrade".into(), formula])
        }
        InstallMethod::BrewCask => {
            let cask = brew_name(detected).with_context(|| {
                format!("cannot update {} via brew: unknown cask name", spec.name)
            })?;
            CommandSpec::direct("brew", vec!["upgrade".into(), "--cask".into(), cask])
        }
        InstallMethod::Uv => {
            let pkg = spec
                .packages
                .pypi
                .as_deref()
                .or(detected_pkg)
                .with_context(|| {
                    format!("cannot update {} via uv: unknown PyPI package", spec.name)
                })?;
            // `uv tool upgrade` never moves a tool that was installed as `pkg==x.y.z`.
            if uv_has_exact_requirement(&detected.primary) {
                CommandSpec::direct(
                    "uv",
                    strings(&["tool", "install", &format!("{pkg}@latest")]),
                )
            } else {
                CommandSpec::direct("uv", strings(&["tool", "upgrade", pkg]))
            }
        }
        InstallMethod::Pipx => {
            let pkg = spec
                .packages
                .pypi
                .as_deref()
                .or(detected_pkg)
                .with_context(|| {
                    format!("cannot update {} via pipx: unknown PyPI package", spec.name)
                })?;
            CommandSpec::direct("pipx", strings(&["upgrade", pkg]))
        }
        InstallMethod::Cargo => {
            let crate_name = spec.packages.cargo.as_deref().with_context(|| {
                format!("cannot update {} via cargo: unknown crate name", spec.name)
            })?;
            CommandSpec::direct("cargo", strings(&["install", crate_name]))
        }
        InstallMethod::Scoop => {
            let pkg = spec
                .packages
                .scoop
                .as_deref()
                .or(detected_pkg)
                .unwrap_or(&spec.id);
            CommandSpec::direct("scoop", strings(&["update", pkg]))
        }
        InstallMethod::Winget => {
            let pkg = spec.packages.winget.as_deref().with_context(|| {
                format!("cannot update {} via winget: unknown package id", spec.name)
            })?;
            CommandSpec::direct("winget", strings(&["upgrade", "--id", pkg]))
        }
    };

    Ok(update_plan(detected, command))
}

/// Command that makes a package manager install exactly `version`, replacing any other version.
/// `None` if the method cannot do that (Homebrew, install scripts) or the package is unknown.
fn versioned_package_command(
    spec: &HarnessSpec,
    method: InstallMethod,
    detected_pkg: Option<&str>,
    version: &str,
) -> Option<CommandSpec> {
    let pypi = || spec.packages.pypi.as_deref().or(detected_pkg);
    Some(match method {
        InstallMethod::Bun | InstallMethod::Npm | InstallMethod::Pnpm | InstallMethod::Yarn => {
            let pkg = detected_pkg.or(spec.packages.npm.as_deref())?;
            node_install(method, spec, format!("{pkg}@{version}"))
        }
        InstallMethod::Uv => {
            let requirement = format!("{}=={version}", pypi()?);
            CommandSpec::direct("uv", strings(&["tool", "install", "--force", &requirement]))
        }
        InstallMethod::Pipx => {
            let requirement = format!("{}=={version}", pypi()?);
            CommandSpec::direct("pipx", strings(&["install", "--force", &requirement]))
        }
        InstallMethod::Cargo => {
            let crate_name = spec.packages.cargo.as_deref()?;
            CommandSpec::direct(
                "cargo",
                strings(&["install", crate_name, "--version", version]),
            )
        }
        InstallMethod::Winget => {
            let id = spec.packages.winget.as_deref()?;
            CommandSpec::direct(
                "winget",
                strings(&["install", "--id", id, "--version", version, "--force"]),
            )
        }
        InstallMethod::BrewFormula
        | InstallMethod::BrewCask
        | InstallMethod::Scoop
        | InstallMethod::Standalone
        | InstallMethod::Script
        | InstallMethod::Unknown => return None,
    })
}

/// Plan moving an installed harness to exactly `version` (up or down) with its current method.
pub fn plan_version_change(detected: &DetectedHarness, version: &str) -> Result<UpdatePlan> {
    let spec = &detected.spec;
    let method = detected.primary.method;

    let command = match (&spec.version_cmd, method.program()) {
        (Some(args), None) => Some(CommandSpec::direct(
            detected.primary.path.to_string_lossy(),
            args.iter()
                .map(|a| a.replace("{version}", version))
                .collect(),
        )),
        _ => versioned_package_command(
            spec,
            method,
            detected.primary.detected_package.as_deref(),
            version,
        ),
    };
    let Some(command) = command else {
        bail!(
            "{} was installed via {method}, which cannot switch to a specific version ({version}). \
             Reinstall it with a package manager that can (npm, bun, uv, pipx or cargo), or set `version_cmd` in config.toml.",
            spec.name
        );
    };

    let mut plan = update_plan(detected, command);
    plan.target_version = Some(version.to_string());
    Ok(plan)
}

/// `(tap, name)` recorded by Homebrew when the binary's keg or cask was installed.
fn brew_receipt(bin: &DetectedBinary) -> Option<(String, String)> {
    let is_named = |p: &Path, want: &str| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(want))
    };
    let (name, receipt) = if bin.method == InstallMethod::BrewCask {
        let cask = bin.resolved_path.ancestors().find(|p| {
            p.parent()
                .is_some_and(|parent| is_named(parent, "Caskroom"))
        })?;
        (cask.file_name()?, cask.join(".metadata"))
    } else {
        let keg = bin.resolved_path.ancestors().find(|p| {
            p.parent()
                .and_then(Path::parent)
                .is_some_and(|cellar| is_named(cellar, "Cellar"))
        })?;
        (keg.parent()?.file_name()?, keg.to_path_buf())
    };
    let raw = fs::read_to_string(receipt.join("INSTALL_RECEIPT.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let tap = json.pointer("/source/tap")?.as_str()?;
    Some((tap.to_string(), name.to_string_lossy().into_owned()))
}

/// Name Homebrew knows this install by: bare for the official taps, `user/tap/name` otherwise.
pub fn brew_name(detected: &DetectedHarness) -> Option<String> {
    if let Some((tap, name)) = brew_receipt(&detected.primary) {
        return Some(match tap.as_str() {
            "homebrew/core" | "homebrew/cask" => name,
            _ => format!("{tap}/{name}"),
        });
    }
    let packages = &detected.spec.packages;
    let from_spec = if detected.primary.method == InstallMethod::BrewCask {
        &packages.brew_cask
    } else {
        &packages.brew_formula
    };
    from_spec
        .clone()
        .or_else(|| detected.primary.detected_package.clone())
}

/// True if uv recorded this tool as `pkg==x.y.z` in the environment that owns `<env>/bin/<tool>`.
fn uv_has_exact_requirement(bin: &DetectedBinary) -> bool {
    let specifier = || {
        let env = bin.resolved_path.parent()?.parent()?;
        let raw = fs::read_to_string(env.join("uv-receipt.toml")).ok()?;
        let receipt: toml::Value = toml::from_str(&raw).ok()?;
        let requirement = receipt.get("tool")?.get("requirements")?.get(0)?;
        Some(requirement.get("specifier")?.as_str()?.to_string())
    };
    specifier().is_some_and(|s| s.starts_with("=="))
}

pub fn platform_install_script(spec: &HarnessSpec) -> Option<String> {
    #[cfg(windows)]
    {
        spec.install.windows_script.clone()
    }
    #[cfg(not(windows))]
    {
        spec.install.unix_script.clone()
    }
}

pub fn plan_install(
    spec: &HarnessSpec,
    choice: MethodChoice,
    version: Option<&str>,
    available_pms: &HashSet<String>,
) -> Result<(InstallMethod, CommandSpec)> {
    let mut candidates: Vec<InstallMethod> = match choice {
        MethodChoice::Force(m) => vec![m],
        MethodChoice::Prefer(m) => vec![m],
        MethodChoice::Any => Vec::new(),
    };
    if !matches!(choice, MethodChoice::Force(_)) {
        if spec.install.prefer.is_empty() {
            candidates.extend([
                InstallMethod::Script,
                InstallMethod::BrewFormula,
                InstallMethod::BrewCask,
                InstallMethod::Bun,
                InstallMethod::Npm,
                InstallMethod::Uv,
                InstallMethod::Pipx,
                InstallMethod::Cargo,
            ]);
        } else {
            candidates.extend(&spec.install.prefer);
        }
    }

    let forced = matches!(choice, MethodChoice::Force(_));
    for method in candidates {
        if let Some(cmd) = build_install_command(spec, method, version, available_pms, forced) {
            return Ok((method, cmd));
        }
    }

    match version {
        Some(version) => bail!(
            "no available installation method can install {} at exactly {version}. Homebrew and install scripts only provide the latest version.",
            spec.name
        ),
        None => bail!(
            "no supported installation method available for {} on this machine. Check available package managers or specify --method.",
            spec.name
        ),
    }
}

fn build_install_command(
    spec: &HarnessSpec,
    method: InstallMethod,
    version: Option<&str>,
    available_pms: &HashSet<String>,
    force_method: bool,
) -> Option<CommandSpec> {
    if let Some(pm) = method.program()
        && !force_method
        && !available_pms.contains(pm)
    {
        return None;
    }

    let packages = &spec.packages;
    if let Some(version) = version {
        return match method {
            InstallMethod::Scoop => {
                let target = format!("{}@{version}", packages.scoop.as_deref()?);
                Some(CommandSpec::direct("scoop", vec!["install".into(), target]))
            }
            _ => versioned_package_command(spec, method, None, version),
        };
    }

    Some(match method {
        InstallMethod::Script | InstallMethod::Standalone => {
            let script = platform_install_script(spec)?;
            #[cfg(not(windows))]
            if !force_method && !available_pms.contains("curl") && script.contains("curl") {
                return None;
            }
            CommandSpec::shell_script(script)
        }
        InstallMethod::BrewFormula => CommandSpec::direct(
            "brew",
            strings(&["install", packages.brew_formula.as_deref()?]),
        ),
        InstallMethod::BrewCask => CommandSpec::direct(
            "brew",
            strings(&["install", "--cask", packages.brew_cask.as_deref()?]),
        ),
        InstallMethod::Bun | InstallMethod::Npm | InstallMethod::Pnpm | InstallMethod::Yarn => {
            node_install(method, spec, packages.npm.clone()?)
        }
        InstallMethod::Uv => CommandSpec::direct(
            "uv",
            strings(&["tool", "install", packages.pypi.as_deref()?]),
        ),
        InstallMethod::Pipx => {
            CommandSpec::direct("pipx", strings(&["install", packages.pypi.as_deref()?]))
        }
        InstallMethod::Cargo => {
            CommandSpec::direct("cargo", strings(&["install", packages.cargo.as_deref()?]))
        }
        InstallMethod::Scoop => {
            CommandSpec::direct("scoop", strings(&["install", packages.scoop.as_deref()?]))
        }
        InstallMethod::Winget => CommandSpec::direct(
            "winget",
            strings(&["install", "--id", packages.winget.as_deref()?]),
        ),
        InstallMethod::Unknown => return None,
    })
}

pub fn plan_plugin_update(detected: &DetectedHarness) -> Option<CommandSpec> {
    let args = detected.spec.plugin_update.as_ref()?;
    if args.is_empty() {
        return None;
    }
    Some(CommandSpec::direct(
        detected.primary.path.to_string_lossy().to_string(),
        args.clone(),
    ))
}

/// Package manager command that removes `bin`, or `None` for standalone installs.
pub fn package_uninstall_command(spec: &HarnessSpec, bin: &DetectedBinary) -> Option<CommandSpec> {
    let detected = bin.detected_package.as_deref();
    let packages = &spec.packages;
    let (program, args): (&str, Vec<String>) = match bin.method {
        InstallMethod::Bun => (
            "bun",
            strings(&["remove", "-g", detected.or(packages.npm.as_deref())?]),
        ),
        InstallMethod::Npm => (
            "npm",
            strings(&["uninstall", "-g", detected.or(packages.npm.as_deref())?]),
        ),
        InstallMethod::Pnpm => (
            "pnpm",
            strings(&["remove", "-g", detected.or(packages.npm.as_deref())?]),
        ),
        InstallMethod::Yarn => (
            "yarn",
            strings(&["global", "remove", detected.or(packages.npm.as_deref())?]),
        ),
        InstallMethod::BrewFormula => ("brew", strings(&["uninstall", detected?])),
        InstallMethod::BrewCask => ("brew", strings(&["uninstall", "--cask", detected?])),
        InstallMethod::Uv => ("uv", strings(&["tool", "uninstall", detected?])),
        InstallMethod::Pipx => ("pipx", strings(&["uninstall", detected?])),
        InstallMethod::Cargo => ("cargo", strings(&["uninstall", packages.cargo.as_deref()?])),
        InstallMethod::Scoop => (
            "scoop",
            strings(&["uninstall", detected.or(packages.scoop.as_deref())?]),
        ),
        InstallMethod::Winget => (
            "winget",
            strings(&["uninstall", "--id", packages.winget.as_deref()?]),
        ),
        InstallMethod::Standalone | InstallMethod::Script | InstallMethod::Unknown => return None,
    };
    Some(CommandSpec::direct(program, args))
}

/// Steps that remove one installed copy. Config and session data are never touched.
pub fn plan_uninstall(spec: &HarnessSpec, bin: &DetectedBinary) -> Result<Vec<FixAction>> {
    let remove_entry = FixAction::RemoveFile {
        path: bin.path.clone(),
    };
    if bin.broken_symlink {
        return Ok(vec![remove_entry]);
    }
    if bin.method.program().is_some() {
        let command = package_uninstall_command(spec, bin).with_context(|| {
            format!(
                "cannot uninstall {} via {}: unknown package name",
                spec.name, bin.method
            )
        })?;
        return Ok(vec![FixAction::RunCommand { command }]);
    }

    let mut actions = vec![remove_entry];
    actions.extend(
        spec.uninstall_paths
            .iter()
            .filter_map(|p| expand_home(p))
            // Only delete a program directory that really holds this copy.
            .filter(|dir| {
                fs::canonicalize(dir).is_ok_and(|real| bin.resolved_path.starts_with(real))
            })
            .map(|path| FixAction::RemoveDir { path }),
    );
    Ok(actions)
}

fn expand_home(path: &str) -> Option<PathBuf> {
    let rest = path.strip_prefix("~/")?;
    Some(directories::BaseDirs::new()?.home_dir().join(rest))
}
