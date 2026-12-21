use crate::detect::find_duplicate_path_entries;
use crate::model::{
    CommandSpec, DetectedBinary, DetectedHarness, Diagnostic, FixAction, InstallMethod, Severity,
};
use crate::planner::plan_update;
use crate::runner::run_command;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::PathBuf;

pub fn diagnose(detected: &[DetectedHarness], path_entries: &[PathBuf]) -> Vec<Diagnostic> {
    let mut diags = Vec::new();

    for harness in detected {
        let mut primary_remove_scheduled = false;

        if harness.primary.broken_symlink {
            diags.push(Diagnostic {
                severity: Severity::Error,
                code: "BROKEN_SYMLINK".to_string(),
                subject: harness.spec.id.clone(),
                message: format!(
                    "{} is a broken symlink -> {}",
                    harness.primary.path.display(),
                    harness.primary.resolved_path.display()
                ),
                hint: Some(format!(
                    "Remove the dangling symlink (`rm {}`) or reinstall `{}`.",
                    harness.primary.path.display(),
                    harness.spec.id
                )),
                fix: Some(FixAction::RemoveFile {
                    path: harness.primary.path.clone(),
                }),
            });
            primary_remove_scheduled = true;
        } else if let Some(err) = &harness.version_error {
            let mut hint = format!(
                "Reinstall via `agents install {} --force` or check `{}`.",
                harness.spec.id,
                harness.primary.path.display()
            );
            let mut fix = None;
            if !harness.shadowed.is_empty()
                && let Some(cmd) =
                    uninstall_command(&harness.primary, harness.spec.packages.npm.as_deref())
            {
                hint = format!(
                    "Primary `{}` install is broken while another copy exists at {}. Consider removing the broken one: `{}`",
                    harness.primary.method,
                    harness.shadowed[0].path.display(),
                    cmd.display_command()
                );
                fix = Some(FixAction::RunCommand { command: cmd });
                primary_remove_scheduled = true;
            }
            diags.push(Diagnostic {
                severity: Severity::Error,
                code: "BROKEN_BINARY".to_string(),
                subject: harness.spec.id.clone(),
                message: format!(
                    "{} ({}) failed `--version`: {}",
                    harness.primary.path.display(),
                    harness.primary.method,
                    err
                ),
                hint: Some(hint),
                fix,
            });
        }

        if !harness.shadowed.is_empty() {
            let shadowed_desc = harness
                .shadowed
                .iter()
                .map(|s| format!("{} ({})", s.path.display(), s.method))
                .collect::<Vec<_>>()
                .join(", ");

            let primary_broken = harness.primary.broken_symlink || harness.version_error.is_some();
            let target_to_remove = if primary_broken {
                &harness.primary
            } else {
                &harness.shadowed[0]
            };
            let cmd = uninstall_command(target_to_remove, harness.spec.packages.npm.as_deref());
            let hint = cmd
                .as_ref()
                .map(|c| {
                    format!(
                        "Remove the {} installation so PATH resolution is unambiguous (e.g. `{}`).",
                        if primary_broken {
                            "broken primary"
                        } else {
                            "duplicate"
                        },
                        c.display_command()
                    )
                })
                .unwrap_or_else(|| {
                    "Remove one of the duplicate installations to avoid updating the wrong binary."
                        .to_string()
                });

            // Avoid attaching duplicate fix when BROKEN_BINARY/BROKEN_SYMLINK already fixes primary
            let fix = if primary_remove_scheduled {
                None
            } else {
                cmd.map(|command| FixAction::RunCommand { command })
            };

            diags.push(Diagnostic {
                severity: Severity::Warning,
                code: "SHADOWED_INSTALL".to_string(),
                subject: harness.spec.id.clone(),
                message: format!(
                    "Multiple installations found: active {} ({}) shadows {}",
                    harness.primary.path.display(),
                    harness.primary.method,
                    shadowed_desc
                ),
                hint: Some(hint),
                fix,
            });
        }

        if !harness.primary.broken_symlink
            && let Err(e) = plan_update(harness)
        {
            diags.push(Diagnostic {
                severity: Severity::Warning,
                code: "NO_UPDATE_STRATEGY".to_string(),
                subject: harness.spec.id.clone(),
                message: e.to_string(),
                hint: Some(
                    "Add a custom `update_cmd` in `~/.config/agents/config.toml`.".to_string(),
                ),
                fix: None,
            });
        }
    }

    for (dup_dir, count) in find_duplicate_path_entries(path_entries) {
        diags.push(Diagnostic {
            severity: Severity::Info,
            code: "DUPLICATE_PATH".to_string(),
            subject: "PATH".to_string(),
            message: format!("{} appears {} times in PATH", dup_dir.display(), count),
            hint: Some(
                "Deduplicate PATH exports in your shell rc file (e.g. `typeset -U path` in zsh)."
                    .to_string(),
            ),
            fix: None,
        });
    }

    diags
}

pub async fn apply_fix(action: &FixAction) -> Result<String> {
    match action {
        FixAction::RemoveFile { path } => {
            fs::remove_file(path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
            Ok(format!("removed {}", path.display()))
        }
        FixAction::RunCommand { command } => {
            let out = run_command(command, 120).await;
            if out.success {
                Ok(format!("ran `{}`", command.display_command()))
            } else {
                let err = if !out.stderr.is_empty() {
                    out.stderr
                } else {
                    out.stdout
                };
                bail!("`{}` failed: {err}", command.display_command());
            }
        }
    }
}

fn uninstall_command(bin: &DetectedBinary, fallback_npm_pkg: Option<&str>) -> Option<CommandSpec> {
    let pkg = bin.detected_package.as_deref().or(fallback_npm_pkg);
    match bin.method {
        InstallMethod::Bun => {
            pkg.map(|p| CommandSpec::direct("bun", vec!["remove".into(), "-g".into(), p.into()]))
        }
        InstallMethod::Npm => {
            pkg.map(|p| CommandSpec::direct("npm", vec!["uninstall".into(), "-g".into(), p.into()]))
        }
        InstallMethod::Pnpm => {
            pkg.map(|p| CommandSpec::direct("pnpm", vec!["remove".into(), "-g".into(), p.into()]))
        }
        InstallMethod::Yarn => pkg
            .map(|p| CommandSpec::direct("yarn", vec!["global".into(), "remove".into(), p.into()])),
        InstallMethod::BrewFormula => bin
            .detected_package
            .as_deref()
            .map(|p| CommandSpec::direct("brew", vec!["uninstall".into(), p.into()])),
        InstallMethod::BrewCask => bin.detected_package.as_deref().map(|p| {
            CommandSpec::direct("brew", vec!["uninstall".into(), "--cask".into(), p.into()])
        }),
        InstallMethod::Uv => bin
            .detected_package
            .as_deref()
            .map(|p| CommandSpec::direct("uv", vec!["tool".into(), "uninstall".into(), p.into()])),
        InstallMethod::Pipx => bin
            .detected_package
            .as_deref()
            .map(|p| CommandSpec::direct("pipx", vec!["uninstall".into(), p.into()])),
        _ => None,
    }
}
