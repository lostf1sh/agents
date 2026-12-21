use crate::model::{CommandSpec, DetectedHarness, HarnessSpec, InstallMethod, UpdatePlan};
use anyhow::{Result, bail};
use std::collections::HashSet;

pub fn plan_update(detected: &DetectedHarness) -> Result<UpdatePlan> {
    let spec = &detected.spec;
    let method = detected.primary.method;
    let bin = detected.primary.path.to_string_lossy().to_string();

    // 1. User-specified custom update_cmd always wins.
    if let Some(custom) = &spec.update_cmd
        && let Some((program, args)) = custom.split_first()
    {
        return Ok(UpdatePlan {
            harness_id: spec.id.clone(),
            harness_name: spec.name.clone(),
            method,
            current_version: detected.version.clone(),
            command: CommandSpec::direct(program.clone(), args.to_vec()),
            lock_group: format!("{:?}", method.lock_group()),
        });
    }

    // 2. If harness explicitly prefers its own self-updater even when installed via a package manager
    //    (e.g. `omp update`), use it — while still keeping the PM lock group to avoid concurrent PM locks.
    if let Some(self_upd) = &spec.self_update
        && self_upd.prefer_over_pm
    {
        return Ok(UpdatePlan {
            harness_id: spec.id.clone(),
            harness_name: spec.name.clone(),
            method,
            current_version: detected.version.clone(),
            command: CommandSpec::direct(bin, self_upd.args.clone()),
            lock_group: format!("{:?}", method.lock_group()),
        });
    }

    // 3. Match detected install method.
    let npm_pkg = detected
        .primary
        .detected_package
        .as_deref()
        .or(spec.packages.npm.as_deref());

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
        InstallMethod::Bun => {
            let pkg = npm_pkg.ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot update {} via bun: unknown npm package name",
                    spec.name
                )
            })?;
            let mut args = vec!["install".into(), "-g".into()];
            if spec.packages.needs_postinstall {
                args.push("--trust".into());
            }
            args.push(format!("{pkg}@latest"));
            CommandSpec::direct("bun", args)
        }
        InstallMethod::Npm => {
            let pkg = npm_pkg.ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot update {} via npm: unknown npm package name",
                    spec.name
                )
            })?;
            CommandSpec::direct(
                "npm",
                vec!["install".into(), "-g".into(), format!("{pkg}@latest")],
            )
        }
        InstallMethod::Pnpm => {
            let pkg = npm_pkg.ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot update {} via pnpm: unknown npm package name",
                    spec.name
                )
            })?;
            CommandSpec::direct(
                "pnpm",
                vec!["add".into(), "-g".into(), format!("{pkg}@latest")],
            )
        }
        InstallMethod::Yarn => {
            let pkg = npm_pkg.ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot update {} via yarn: unknown npm package name",
                    spec.name
                )
            })?;
            CommandSpec::direct(
                "yarn",
                vec!["global".into(), "add".into(), format!("{pkg}@latest")],
            )
        }
        InstallMethod::BrewFormula => {
            let formula = spec
                .packages
                .brew_formula
                .as_deref()
                .or(detected.primary.detected_package.as_deref())
                .ok_or_else(|| {
                    anyhow::anyhow!("cannot update {} via brew: unknown formula name", spec.name)
                })?;
            CommandSpec::direct("brew", vec!["upgrade".into(), formula.into()])
        }
        InstallMethod::BrewCask => {
            let cask = spec
                .packages
                .brew_cask
                .as_deref()
                .or(detected.primary.detected_package.as_deref())
                .ok_or_else(|| {
                    anyhow::anyhow!("cannot update {} via brew: unknown cask name", spec.name)
                })?;
            CommandSpec::direct("brew", vec!["upgrade".into(), "--cask".into(), cask.into()])
        }
        InstallMethod::Uv => {
            let pkg = spec
                .packages
                .pypi
                .as_deref()
                .or(detected.primary.detected_package.as_deref())
                .ok_or_else(|| {
                    anyhow::anyhow!("cannot update {} via uv: unknown PyPI package", spec.name)
                })?;
            CommandSpec::direct("uv", vec!["tool".into(), "upgrade".into(), pkg.into()])
        }
        InstallMethod::Pipx => {
            let pkg = spec
                .packages
                .pypi
                .as_deref()
                .or(detected.primary.detected_package.as_deref())
                .ok_or_else(|| {
                    anyhow::anyhow!("cannot update {} via pipx: unknown PyPI package", spec.name)
                })?;
            CommandSpec::direct("pipx", vec!["upgrade".into(), pkg.into()])
        }
        InstallMethod::Cargo => {
            let crate_name = spec.packages.cargo.as_deref().ok_or_else(|| {
                anyhow::anyhow!("cannot update {} via cargo: unknown crate name", spec.name)
            })?;
            CommandSpec::direct("cargo", vec!["install".into(), crate_name.into()])
        }
        InstallMethod::Scoop => {
            let pkg = spec
                .packages
                .scoop
                .as_deref()
                .or(detected.primary.detected_package.as_deref())
                .unwrap_or(&spec.id);
            CommandSpec::direct("scoop", vec!["update".into(), pkg.into()])
        }
        InstallMethod::Winget => {
            let pkg = spec.packages.winget.as_deref().ok_or_else(|| {
                anyhow::anyhow!("cannot update {} via winget: unknown package id", spec.name)
            })?;
            CommandSpec::direct("winget", vec!["upgrade".into(), "--id".into(), pkg.into()])
        }
    };

    Ok(UpdatePlan {
        harness_id: spec.id.clone(),
        harness_name: spec.name.clone(),
        method,
        current_version: detected.version.clone(),
        command,
        lock_group: format!("{:?}", method.lock_group()),
    })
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
    requested_method: Option<InstallMethod>,
    available_pms: &HashSet<String>,
) -> Result<(InstallMethod, CommandSpec)> {
    let candidates: Vec<InstallMethod> = if let Some(m) = requested_method {
        vec![m]
    } else if !spec.install.prefer.is_empty() {
        spec.install.prefer.clone()
    } else {
        vec![
            InstallMethod::Script,
            InstallMethod::BrewFormula,
            InstallMethod::BrewCask,
            InstallMethod::Bun,
            InstallMethod::Npm,
            InstallMethod::Uv,
            InstallMethod::Pipx,
            InstallMethod::Cargo,
        ]
    };

    for method in candidates {
        if let Some(cmd) =
            build_install_command(spec, method, available_pms, requested_method.is_some())
        {
            return Ok((method, cmd));
        }
    }

    bail!(
        "no supported installation method available for {} on this machine. Check available package managers or specify --method.",
        spec.name
    )
}

fn build_install_command(
    spec: &HarnessSpec,
    method: InstallMethod,
    available_pms: &HashSet<String>,
    force_method: bool,
) -> Option<CommandSpec> {
    let has = |pm: &str| force_method || available_pms.contains(pm);

    match method {
        InstallMethod::Script | InstallMethod::Standalone => {
            let script = platform_install_script(spec)?;
            #[cfg(not(windows))]
            if !has("curl") && script.contains("curl") {
                return None;
            }
            Some(CommandSpec::shell_script(script))
        }
        InstallMethod::BrewFormula => {
            let formula = spec.packages.brew_formula.as_deref()?;
            has("brew").then(|| CommandSpec::direct("brew", vec!["install".into(), formula.into()]))
        }
        InstallMethod::BrewCask => {
            let cask = spec.packages.brew_cask.as_deref()?;
            has("brew").then(|| {
                CommandSpec::direct("brew", vec!["install".into(), "--cask".into(), cask.into()])
            })
        }
        InstallMethod::Bun => {
            let pkg = spec.packages.npm.as_deref()?;
            has("bun").then(|| {
                let mut args = vec!["install".into(), "-g".into()];
                if spec.packages.needs_postinstall {
                    args.push("--trust".into());
                }
                args.push(pkg.into());
                CommandSpec::direct("bun", args)
            })
        }
        InstallMethod::Npm => {
            let pkg = spec.packages.npm.as_deref()?;
            has("npm").then(|| {
                CommandSpec::direct("npm", vec!["install".into(), "-g".into(), pkg.into()])
            })
        }
        InstallMethod::Pnpm => {
            let pkg = spec.packages.npm.as_deref()?;
            has("pnpm")
                .then(|| CommandSpec::direct("pnpm", vec!["add".into(), "-g".into(), pkg.into()]))
        }
        InstallMethod::Yarn => {
            let pkg = spec.packages.npm.as_deref()?;
            has("yarn").then(|| {
                CommandSpec::direct("yarn", vec!["global".into(), "add".into(), pkg.into()])
            })
        }
        InstallMethod::Uv => {
            let pkg = spec.packages.pypi.as_deref()?;
            has("uv").then(|| {
                CommandSpec::direct("uv", vec!["tool".into(), "install".into(), pkg.into()])
            })
        }
        InstallMethod::Pipx => {
            let pkg = spec.packages.pypi.as_deref()?;
            has("pipx").then(|| CommandSpec::direct("pipx", vec!["install".into(), pkg.into()]))
        }
        InstallMethod::Cargo => {
            let crate_name = spec.packages.cargo.as_deref()?;
            has("cargo")
                .then(|| CommandSpec::direct("cargo", vec!["install".into(), crate_name.into()]))
        }
        InstallMethod::Scoop => {
            let pkg = spec.packages.scoop.as_deref()?;
            has("scoop").then(|| CommandSpec::direct("scoop", vec!["install".into(), pkg.into()]))
        }
        InstallMethod::Winget => {
            let pkg = spec.packages.winget.as_deref()?;
            has("winget").then(|| {
                CommandSpec::direct("winget", vec!["install".into(), "--id".into(), pkg.into()])
            })
        }
        InstallMethod::Unknown => None,
    }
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
