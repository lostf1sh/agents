use crate::detect::find_duplicate_path_entries;
use crate::model::{DetectedBinary, DetectedHarness, Diagnostic, InstallMethod, Severity};
use crate::planner::plan_update;
use std::path::PathBuf;

pub fn diagnose(detected: &[DetectedHarness], path_entries: &[PathBuf]) -> Vec<Diagnostic> {
    let mut diags = Vec::new();

    for harness in detected {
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
            });
        } else if let Some(err) = &harness.version_error {
            let mut hint = format!(
                "Reinstall via `agents install {} --force` or check `{}`.",
                harness.spec.id,
                harness.primary.path.display()
            );
            if let Some(remove_cmd) = uninstall_hint(&harness.primary, harness.spec.packages.npm.as_deref())
                && !harness.shadowed.is_empty()
            {
                hint = format!(
                    "Primary `{}` install is broken while another copy exists at {}. Consider removing the broken one: `{remove_cmd}`",
                    harness.primary.method,
                    harness.shadowed[0].path.display()
                );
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
            let hint = uninstall_hint(target_to_remove, harness.spec.packages.npm.as_deref())
                .map(|cmd| {
                    format!(
                        "Remove the {} installation so PATH resolution is unambiguous (e.g. `{cmd}`).",
                        if primary_broken { "broken primary" } else { "duplicate" }
                    )
                })
                .unwrap_or_else(|| {
                    "Remove one of the duplicate installations to avoid updating the wrong binary."
                        .to_string()
                });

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
            });
        }
    }

    for (dup_dir, count) in find_duplicate_path_entries(path_entries) {
        diags.push(Diagnostic {
            severity: Severity::Info,
            code: "DUPLICATE_PATH".to_string(),
            subject: "PATH".to_string(),
            message: format!("{} appears {} times in PATH", dup_dir.display(), count),
            hint: Some("Deduplicate PATH exports in your shell rc file (e.g. `typeset -U path` in zsh).".to_string()),
        });
    }

    diags
}

fn uninstall_hint(bin: &DetectedBinary, fallback_npm_pkg: Option<&str>) -> Option<String> {
    let pkg = bin.detected_package.as_deref().or(fallback_npm_pkg);
    match bin.method {
        InstallMethod::Bun => pkg.map(|p| format!("bun remove -g {p}")),
        InstallMethod::Npm => pkg.map(|p| format!("npm uninstall -g {p}")),
        InstallMethod::Pnpm => pkg.map(|p| format!("pnpm remove -g {p}")),
        InstallMethod::Yarn => pkg.map(|p| format!("yarn global remove {p}")),
        InstallMethod::BrewFormula => bin
            .detected_package
            .as_deref()
            .map(|p| format!("brew uninstall {p}")),
        InstallMethod::BrewCask => bin
            .detected_package
            .as_deref()
            .map(|p| format!("brew uninstall --cask {p}")),
        InstallMethod::Uv => bin
            .detected_package
            .as_deref()
            .map(|p| format!("uv tool uninstall {p}")),
        InstallMethod::Pipx => bin
            .detected_package
            .as_deref()
            .map(|p| format!("pipx uninstall {p}")),
        _ => None,
    }
}
