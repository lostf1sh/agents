use crate::changelog::ReleaseNotes;
use crate::history::{HistoryAction, HistoryEntry};
use crate::model::{
    CheckResult, DetectedHarness, Diagnostic, HarnessSpec, Severity, UpdateOutcome, UpdateStatus,
};
use crate::registry::RegistryChange;
use console::style;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;

pub fn shorten_home(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir().to_string_lossy();
        if let Some(rest) = s.strip_prefix(home.as_ref()) {
            return format!("~{rest}");
        }
    }
    s.into_owned()
}

pub fn print_list(detected: &[DetectedHarness], all_specs: &[HarnessSpec], show_all: bool) {
    if !show_all && detected.is_empty() {
        println!(
            "{} No supported agent harnesses found on PATH. Run `agents list --all` to see supported harnesses.",
            style("!").yellow().bold()
        );
        return;
    }

    let by_id: HashMap<&str, &DetectedHarness> =
        detected.iter().map(|d| (d.spec.id.as_str(), d)).collect();

    println!(
        "{:<16} {:<22} {:<18} {:<11} {}",
        style("ID").bold().dim(),
        style("NAME").bold().dim(),
        style("VERSION").bold().dim(),
        style("METHOD").bold().dim(),
        style("PATH / NOTES").bold().dim()
    );

    if show_all {
        for spec in all_specs {
            if let Some(d) = by_id.get(spec.id.as_str()) {
                print_detected_row(d);
            } else {
                let cat_tag = if spec.category != crate::model::HarnessCategory::Agent {
                    format!("[{}] ", spec.category)
                } else {
                    String::new()
                };
                println!(
                    "{:<16} {:<22} {:<18} {:<11} {}{}",
                    style(&spec.id).dim(),
                    style(&spec.name).dim(),
                    style("-").dim(),
                    style("not found").dim(),
                    style(cat_tag).dim(),
                    style(spec.homepage.as_deref().unwrap_or("")).dim()
                );
            }
        }
    } else {
        for d in detected {
            print_detected_row(d);
        }
    }
}

fn print_detected_row(d: &DetectedHarness) {
    let ver_cell = if d.primary.broken_symlink {
        format!("{}", style("broken-link").red().bold())
    } else if d.version_error.is_some() {
        format!("{}", style("error").red().bold())
    } else {
        format!(
            "{}",
            style(d.version.as_deref().unwrap_or("unknown")).green()
        )
    };

    let mut notes = shorten_home(&d.primary.path);
    if !d.shadowed.is_empty() {
        notes.push_str(&format!(
            " {}",
            style(format!("(+{} shadowed)", d.shadowed.len())).yellow()
        ));
    }
    if d.spec.disabled {
        notes.push_str(&format!(" {}", style("[excluded]").dim()));
    }
    if let Some(pin) = &d.spec.pin {
        notes.push_str(&format!(" {}", style(format!("[pinned {pin}]")).cyan()));
    }
    if let Some(err) = &d.version_error {
        let short = truncate(err, 52);
        notes.push_str(&format!(" {}", style(format!("({short})")).red()));
    }

    // Pad plain text widths cleanly despite ANSI codes
    let ver_plain_len = if d.primary.broken_symlink {
        "broken-link".len()
    } else if d.version_error.is_some() {
        "error".len()
    } else {
        d.version.as_deref().unwrap_or("unknown").len()
    };
    let ver_pad = 18usize.saturating_sub(ver_plain_len);

    let id_pad = 16usize.saturating_sub(d.spec.id.len());
    let method_str = d.primary.method.as_str();
    let method_pad = 11usize.saturating_sub(method_str.len());
    println!(
        "{}{} {:<22} {}{} {}{} {}",
        style(&d.spec.id).cyan().bold(),
        " ".repeat(id_pad),
        d.spec.name,
        ver_cell,
        " ".repeat(ver_pad),
        style(method_str).magenta(),
        " ".repeat(method_pad),
        notes
    );
}

pub fn print_check(results: &[CheckResult]) {
    if results.is_empty() {
        println!(
            "{} No installed agent harnesses to check.",
            style("!").yellow().bold()
        );
        return;
    }

    let id_w = results
        .iter()
        .map(|r| r.harness_id.len())
        .max()
        .unwrap_or(2)
        .max(10)
        + 2;
    let inst_w = results
        .iter()
        .map(|r| r.installed_version.as_deref().unwrap_or("-").len())
        .max()
        .unwrap_or(9)
        .max(10)
        + 2;
    let lat_w = results
        .iter()
        .map(|r| r.latest_version.as_deref().unwrap_or("-").len())
        .max()
        .unwrap_or(6)
        .max(10)
        + 2;

    println!(
        "{}{}{}{}{}{}{}{}{}",
        style("ID").bold().dim(),
        " ".repeat(id_w.saturating_sub("ID".len())),
        style("INSTALLED").bold().dim(),
        " ".repeat(inst_w.saturating_sub("INSTALLED".len())),
        style("LATEST").bold().dim(),
        " ".repeat(lat_w.saturating_sub("LATEST".len())),
        style("METHOD").bold().dim(),
        " ".repeat(11usize.saturating_sub("METHOD".len())),
        style("STATUS").bold().dim()
    );

    let mut outdated_count = 0usize;
    for r in results {
        let inst = r.installed_version.as_deref().unwrap_or("-");
        let lat = r.latest_version.as_deref().unwrap_or("-");
        let status = match r.outdated {
            Some(true) if r.pinned.is_some() => {
                outdated_count += 1;
                let pin = r.pinned.as_deref().unwrap_or_default();
                format!("{}", style(format!("not at pin {pin}")).yellow().bold())
            }
            Some(false) if r.pinned.is_some() => format!("{}", style("pinned").cyan()),
            Some(true) => {
                outdated_count += 1;
                let src = r
                    .latest_source
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                format!(
                    "{}{}",
                    style("update available").yellow().bold(),
                    style(src).dim()
                )
            }
            Some(false) => format!("{}", style("up to date").green()),
            None => {
                if let Some(err) = &r.error {
                    format!("{}", style(truncate(err, 48)).red())
                } else {
                    format!("{}", style("check via self-update").dim())
                }
            }
        };

        let id_pad = id_w.saturating_sub(r.harness_id.len());
        let method_str = r.method.as_str();
        let method_pad = 11usize.saturating_sub(method_str.len());

        println!(
            "{}{}{:<inst_w$}{:<lat_w$}{}{}{}",
            style(&r.harness_id).cyan().bold(),
            " ".repeat(id_pad),
            inst,
            lat,
            style(method_str).magenta(),
            " ".repeat(method_pad),
            status
        );
    }

    if outdated_count > 0 {
        println!(
            "\n{} {outdated_count} update(s) available. Run `{}` to apply.",
            style("->").cyan().bold(),
            style("agents update").bold()
        );
    }
}

pub fn format_outcome_line(o: &UpdateOutcome) -> String {
    let (icon, detail) = match o.status {
        UpdateStatus::Updated => {
            let ver = match (&o.old_version, &o.new_version) {
                (Some(old), Some(new)) => format!("{old} -> {}", style(new).green().bold()),
                (None, Some(new)) => format!("-> {}", style(new).green().bold()),
                _ => "updated".to_string(),
            };
            (style("✓").green().bold(), ver)
        }
        UpdateStatus::UpToDate => {
            let ver = o
                .new_version
                .as_deref()
                .or(o.old_version.as_deref())
                .unwrap_or("latest");
            (
                style("·").dim(),
                format!("{} ({ver})", style("up to date").dim()),
            )
        }
        UpdateStatus::DryRun => (
            style("~").cyan().bold(),
            format!(
                "{} {}",
                style("would run:").dim(),
                style(&o.command).white()
            ),
        ),
        UpdateStatus::Skipped => (
            style("-").yellow(),
            o.message.clone().unwrap_or_else(|| "skipped".to_string()),
        ),
        UpdateStatus::Failed => (
            style("✗").red().bold(),
            style(o.message.as_deref().unwrap_or("failed"))
                .red()
                .to_string(),
        ),
    };

    let plugin_tag = match o.plugins_updated {
        Some(true) => format!(" {}", style("+ plugins").green()),
        Some(false) => format!(" {}", style("(plugins failed)").yellow()),
        None => String::new(),
    };

    let timing = if o.duration_ms > 0 {
        format!(
            " {}",
            style(format!("({:.1}s)", o.duration_ms as f64 / 1000.0)).dim()
        )
    } else {
        String::new()
    };

    format!(
        "{icon} {:<12} {:<10} {detail}{plugin_tag}{timing}",
        style(&o.harness_id).bold(),
        style(o.method.as_str()).dim()
    )
}

pub fn print_update_outcomes(outcomes: &[UpdateOutcome], already_streamed: bool, verbose: bool) {
    if outcomes.is_empty() {
        println!("{} Nothing to update.", style("!").yellow().bold());
        return;
    }

    let mut updated = 0usize;
    let mut up_to_date = 0usize;
    let mut dry_run = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;

    for o in outcomes {
        match o.status {
            UpdateStatus::Updated => updated += 1,
            UpdateStatus::UpToDate => up_to_date += 1,
            UpdateStatus::DryRun => dry_run += 1,
            UpdateStatus::Skipped => skipped += 1,
            UpdateStatus::Failed => failed += 1,
        }
        if !already_streamed {
            println!("{}", format_outcome_line(o));
        }
        if verbose {
            if let Some(out) = &o.stdout
                && !out.is_empty()
            {
                for line in out.lines() {
                    println!("    {} {line}", style("out:").dim());
                }
            }
            if let Some(err) = &o.stderr
                && !err.is_empty()
            {
                for line in err.lines() {
                    println!("    {} {line}", style("err:").red().dim());
                }
            }
        }
    }

    println!();
    if dry_run > 0 {
        println!(
            "{} Dry run complete: {dry_run} planned, {skipped} skipped.",
            style("Summary:").bold()
        );
    } else {
        println!(
            "{} {updated} updated, {up_to_date} up to date, {skipped} skipped, {failed} failed.",
            style("Summary:").bold()
        );
        if failed > 0 && !verbose {
            println!(
                "{} Re-run with `{}` for full command output.",
                style("tip:").dim(),
                style("--verbose").bold()
            );
        }
    }
}

pub fn print_diagnostics(diags: &[Diagnostic]) {
    if diags.is_empty() {
        println!(
            "{} All installed agent harnesses look healthy.",
            style("✓").green().bold()
        );
        return;
    }

    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut infos = 0usize;
    let mut fixable = 0usize;

    for d in diags {
        let badge = match d.severity {
            Severity::Error => {
                errors += 1;
                style("ERROR").red().bold()
            }
            Severity::Warning => {
                warnings += 1;
                style("WARN ").yellow().bold()
            }
            Severity::Info => {
                infos += 1;
                style("INFO ").cyan()
            }
        };
        let fix_badge = if d.fix.is_some() {
            fixable += 1;
            format!(" {}", style("[fixable]").green())
        } else {
            String::new()
        };
        println!(
            "[{badge}] {} ({}){fix_badge}: {}",
            style(&d.subject).bold(),
            style(&d.code).dim(),
            d.message
        );
        if let Some(hint) = &d.hint {
            println!("        {} {hint}", style("hint:").dim());
        }
    }

    println!(
        "\n{} {errors} error(s), {warnings} warning(s), {infos} info.",
        style("Doctor:").bold()
    );
    if fixable > 0 {
        println!(
            "{} {fixable} issue(s) can be fixed automatically with `{}`.",
            style("->").cyan().bold(),
            style("agents doctor --fix").bold()
        );
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// `5m ago`-style age of a unix timestamp.
fn format_age(at: u64, now: u64) -> String {
    let secs = now.saturating_sub(at);
    match secs {
        0..60 => "just now".to_string(),
        60..3_600 => format!("{}m ago", secs / 60),
        3_600..86_400 => format!("{}h ago", secs / 3_600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

pub fn print_history(newest_first: &[HistoryEntry], now: u64) {
    if newest_first.is_empty() {
        println!("{} No version changes recorded yet.", style("!").yellow());
        return;
    }
    println!(
        "{:<10} {:<16} {:<10} {:<11} {}",
        style("WHEN").bold().dim(),
        style("ID").bold().dim(),
        style("ACTION").bold().dim(),
        style("METHOD").bold().dim(),
        style("VERSION").bold().dim()
    );
    for e in newest_first {
        let from = e.from.as_deref();
        let change = match (e.action, from, e.to.as_deref()) {
            (HistoryAction::Uninstall, from, _) => from.unwrap_or("unknown").to_string(),
            (_, Some(from), Some(to)) => format!("{from} -> {}", style(to).green()),
            (_, None, Some(to)) => style(to).green().to_string(),
            (_, from, None) => {
                format!("{} -> {}", from.unwrap_or("unknown"), style("broken").red())
            }
        };
        println!(
            "{:<10} {:<16} {:<10} {:<11} {change}",
            style(format_age(e.at, now)).dim(),
            style(&e.harness_id).cyan().bold(),
            e.action,
            style(e.method.as_str()).magenta()
        );
    }
}

pub fn print_changelog(name: &str, from: &str, releases: &[ReleaseNotes]) {
    if releases.is_empty() {
        println!(
            "{} No {name} releases found after {from}.",
            style("·").dim()
        );
        return;
    }
    let mut out = String::new();
    for release in releases {
        let date = release
            .published_at
            .as_deref()
            .and_then(|d| d.split('T').next())
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{} {} {}",
            style(format!("{name} {}", release.version)).bold().green(),
            style(date).dim(),
            style(&release.url).dim()
        );
        let notes = if release.notes.is_empty() {
            "(no release notes)"
        } else {
            &release.notes
        };
        for line in notes.lines() {
            // Release notes are remote text; keep escape sequences out of the terminal.
            let line: String = line
                .chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .collect();
            let _ = writeln!(out, "  {line}");
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "{} {} release(s) after {from}.",
        style("Summary:").bold(),
        releases.len()
    );
    // Long enough to be piped into a pager, which may close the pipe before the end.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
}

/// Command changes grouped by harness, one `field: old -> new` pair per change.
pub fn format_registry_changes(changes: &[RegistryChange]) -> String {
    let mut out = String::new();
    let mut current = "";
    for change in changes {
        if change.harness_id != current {
            current = &change.harness_id;
            let _ = writeln!(out, "{}", style(current).cyan().bold());
        }
        let _ = writeln!(out, "  {}", style(&change.field).dim());
        if let Some(old) = &change.old {
            let _ = writeln!(
                out,
                "    {}",
                style(format!("- {}", old.escape_debug())).red()
            );
        }
        if let Some(new) = &change.new {
            let _ = writeln!(
                out,
                "    {}",
                style(format!("+ {}", new.escape_debug())).green()
            );
        }
    }
    out
}
