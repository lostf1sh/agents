use agents::check::is_outdated;
use agents::config::{UserConfig, load_config};
use agents::detect::{
    classify_install_method, find_duplicate_path_entries, matches_version_guard, parse_version,
};
use agents::model::{DetectedBinary, DetectedHarness, InstallMethod};
use agents::planner::{MethodChoice, plan_install, plan_plugin_update, plan_update};
use agents::registry::{
    RegistryOrigin, clear_registry_cache, load_base_registry_from, load_builtin_registry,
    load_effective_registry, parse_and_validate_registry, resolve_targets,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[test]
fn builtin_registry_parses_and_resolves_aliases() {
    let reg = load_builtin_registry().expect("builtin registry must parse");
    assert!(
        reg.len() >= 60,
        "expected >=60 harnesses, got {}",
        reg.len()
    );

    // Ensure every harness ID is unique and has at least one binary
    let mut ids = HashSet::new();
    for h in &reg {
        assert!(ids.insert(h.id.clone()), "duplicate harness id: {}", h.id);
        assert!(!h.binaries.is_empty(), "harness {} has no binaries", h.id);
    }

    for expected in [
        "claude", "codex", "agy", "omp", "opencode", "pi", "amp", "autolith", "t3", "herdr",
        "hermes", "grok", "kilo", "openclaw", "aider", "goose", "gemini", "qwen",
    ] {
        assert!(
            reg.iter().any(|h| h.id == expected),
            "missing expected harness {expected}"
        );
    }

    let resolved = resolve_targets(
        &reg,
        &["claude-code".into(), "CODEX".into(), "antigravity".into()],
    )
    .unwrap();
    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].id, "claude");
    assert_eq!(resolved[1].id, "codex");
    assert_eq!(resolved[2].id, "agy");

    assert!(resolve_targets(&reg, &["nonexistent-agent".into()]).is_err());
}

#[test]
fn install_method_classification_cross_platform() {
    // npm global installed under Homebrew prefix must be detected as Npm, NOT BrewFormula
    let (m, pkg) = classify_install_method(
        Path::new("/opt/homebrew/bin/amp"),
        Path::new("/opt/homebrew/lib/node_modules/@ampcode/cli/bin/amp.exe"),
    );
    assert_eq!(m, InstallMethod::Npm);
    assert_eq!(pkg.as_deref(), Some("@ampcode/cli"));

    // Bun global
    let (m, pkg) = classify_install_method(
        Path::new("/Users/u/.bun/bin/omp"),
        Path::new(
            "/Users/u/.bun/install/global/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js",
        ),
    );
    assert_eq!(m, InstallMethod::Bun);
    assert_eq!(pkg.as_deref(), Some("@oh-my-pi/pi-coding-agent"));

    // Homebrew Formula
    let (m, pkg) = classify_install_method(
        Path::new("/opt/homebrew/bin/opencode"),
        Path::new("/opt/homebrew/Cellar/opencode/2.6.0/bin/opencode"),
    );
    assert_eq!(m, InstallMethod::BrewFormula);
    assert_eq!(pkg.as_deref(), Some("opencode"));

    // Homebrew Cask
    let (m, pkg) = classify_install_method(
        Path::new("/opt/homebrew/bin/claude"),
        Path::new("/opt/homebrew/Caskroom/claude-code/2.1.353/claude"),
    );
    assert_eq!(m, InstallMethod::BrewCask);
    assert_eq!(pkg.as_deref(), Some("claude-code"));

    // uv tool
    let (m, pkg) = classify_install_method(
        Path::new("/Users/u/.local/bin/aider"),
        Path::new("/Users/u/.local/share/uv/tools/aider-chat/bin/aider"),
    );
    assert_eq!(m, InstallMethod::Uv);
    assert_eq!(pkg.as_deref(), Some("aider-chat"));

    // pipx
    let (m, pkg) = classify_install_method(
        Path::new("/Users/u/.local/bin/aider"),
        Path::new("/Users/u/Library/Application Support/pipx/venvs/aider-chat/bin/aider"),
    );
    assert_eq!(m, InstallMethod::Pipx);
    assert_eq!(pkg.as_deref(), Some("aider-chat"));

    // Windows npm global
    let (m, _) = classify_install_method(
        Path::new(r"C:\Users\dev\AppData\Roaming\npm\codex.cmd"),
        Path::new(r"C:\Users\dev\AppData\Roaming\npm\codex.cmd"),
    );
    assert_eq!(m, InstallMethod::Npm);

    // Windows Scoop
    let (m, pkg) = classify_install_method(
        Path::new(r"C:\Users\dev\scoop\shims\codex.exe"),
        Path::new(r"C:\Users\dev\scoop\apps\codex\current\codex.exe"),
    );
    assert_eq!(m, InstallMethod::Scoop);
    assert_eq!(pkg.as_deref(), Some("codex"));

    // Standalone native binary
    let (m, pkg) = classify_install_method(
        Path::new("/Users/u/.local/bin/claude"),
        Path::new("/Users/u/.local/share/claude/versions/bundles/2.1.353/claude"),
    );
    assert_eq!(m, InstallMethod::Standalone);
    assert_eq!(pkg, None);
}

#[test]
fn version_parsing_and_comparison() {
    assert_eq!(
        parse_version("2.1.353 (Claude Code)", None).as_deref(),
        Some("2.1.353")
    );
    assert_eq!(
        parse_version("codex-cli 0.179.0", None).as_deref(),
        Some("0.179.0")
    );
    assert_eq!(parse_version("omp/19.8.6", None).as_deref(), Some("19.8.6"));
    assert_eq!(
        parse_version("opencode v2.6.0", None).as_deref(),
        Some("2.6.0")
    );
    assert_eq!(parse_version("1.10.0", None).as_deref(), Some("1.10.0"));
    assert_eq!(
        parse_version("0.0.1789243243-g7083db (released 2026-09-12)", None).as_deref(),
        Some("0.0.1789243243-g7083db")
    );

    assert_eq!(is_outdated("1.2.3", "1.2.4"), Some(true));
    assert_eq!(is_outdated("v1.2.4", "1.2.4"), Some(false));
    assert_eq!(is_outdated("2.0.0", "1.9.9"), Some(false));
    assert_eq!(
        is_outdated("0.0.1789243243-g7083db", "0.0.1790000000-gabcdef"),
        Some(true)
    );
}

#[test]
fn update_planner_handles_each_harness_correctly() {
    let reg = load_builtin_registry().unwrap();
    let find_spec = |id: &str| reg.iter().find(|h| h.id == id).unwrap().clone();

    // Standalone claude -> claude update
    let claude = DetectedHarness {
        spec: find_spec("claude"),
        primary: DetectedBinary {
            binary_name: "claude".into(),
            path: PathBuf::from("/usr/local/bin/claude"),
            resolved_path: PathBuf::from("/Users/u/.local/share/claude/claude"),
            method: InstallMethod::Standalone,
            detected_package: None,
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("2.1.0".into()),
        version_error: None,
    };
    let plan = plan_update(&claude).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "/usr/local/bin/claude update"
    );
    assert_eq!(plan.lock_group, "None");

    // Bun-installed omp prefers `omp update` while keeping Bun lock group
    let omp = DetectedHarness {
        spec: find_spec("omp"),
        primary: DetectedBinary {
            binary_name: "omp".into(),
            path: PathBuf::from("/Users/u/.bun/bin/omp"),
            resolved_path: PathBuf::from(
                "/Users/u/.bun/install/global/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js",
            ),
            method: InstallMethod::Bun,
            detected_package: Some("@oh-my-pi/pi-coding-agent".into()),
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("19.8.6".into()),
        version_error: None,
    };
    let plan = plan_update(&omp).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "/Users/u/.bun/bin/omp update"
    );
    assert_eq!(plan.lock_group, "Bun");

    // npm-installed amp must use npm install -g, NOT `amp update` (which updates plugins)
    let amp = DetectedHarness {
        spec: find_spec("amp"),
        primary: DetectedBinary {
            binary_name: "amp".into(),
            path: PathBuf::from("/opt/homebrew/bin/amp"),
            resolved_path: PathBuf::from("/opt/homebrew/lib/node_modules/@ampcode/cli/bin/amp.exe"),
            method: InstallMethod::Npm,
            detected_package: Some("@ampcode/cli".into()),
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("0.0.1".into()),
        version_error: None,
    };
    let plan = plan_update(&amp).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "npm install -g @ampcode/cli@latest"
    );
    assert_eq!(plan.lock_group, "Npm");

    // Homebrew-installed opencode -> brew upgrade
    let opencode = DetectedHarness {
        spec: find_spec("opencode"),
        primary: DetectedBinary {
            binary_name: "opencode".into(),
            path: PathBuf::from("/opt/homebrew/bin/opencode"),
            resolved_path: PathBuf::from("/opt/homebrew/Cellar/opencode/2.6.0/bin/opencode"),
            method: InstallMethod::BrewFormula,
            detected_package: Some("opencode".into()),
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("2.6.0".into()),
        version_error: None,
    };
    let plan = plan_update(&opencode).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "brew upgrade anomalyco/tap/opencode"
    );
    assert_eq!(plan.lock_group, "Brew");
}

#[test]
fn install_planner_respects_available_package_managers() {
    let reg = load_builtin_registry().unwrap();
    let aider = reg.iter().find(|h| h.id == "aider").unwrap();

    let pms: HashSet<String> = ["pipx".into(), "brew".into()].into_iter().collect();
    let (method, cmd) = plan_install(aider, MethodChoice::Any, None, &pms).unwrap();
    assert_eq!(method, InstallMethod::Pipx);
    assert_eq!(cmd.display_command(), "pipx install aider-chat");

    let (method, cmd) = plan_install(
        aider,
        MethodChoice::Force(InstallMethod::BrewFormula),
        None,
        &pms,
    )
    .unwrap();
    assert_eq!(method, InstallMethod::BrewFormula);
    assert_eq!(cmd.display_command(), "brew install aider");
}

#[test]
fn config_merges_excludes_overrides_and_custom_harnesses() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_file = dir.path().join("config.toml");
    std::fs::write(
        &cfg_file,
        r#"
concurrency = 3
exclude = ["amp"]

[harnesses.claude]
update_cmd = ["claude", "update", "--channel", "stable"]

[harnesses.my-bot]
name = "My Bot"
binaries = ["my-bot"]
update_cmd = ["my-bot", "upgrade"]
"#,
    )
    .unwrap();

    let cfg: UserConfig = load_config(&cfg_file).unwrap();
    assert_eq!(cfg.concurrency, 3);
    let reg = load_effective_registry(&cfg).unwrap();

    let amp = reg.iter().find(|h| h.id == "amp").unwrap();
    assert!(amp.disabled);

    let claude = reg.iter().find(|h| h.id == "claude").unwrap();
    assert_eq!(
        claude.update_cmd.as_deref(),
        Some(
            &[
                "claude".into(),
                "update".into(),
                "--channel".into(),
                "stable".into()
            ][..]
        )
    );

    let custom = reg.iter().find(|h| h.id == "my-bot").unwrap();
    assert_eq!(custom.name, "My Bot");
}

#[test]
fn duplicate_path_detection_preserves_order() {
    let entries = vec![
        PathBuf::from("/a"),
        PathBuf::from("/b"),
        PathBuf::from("/a"),
        PathBuf::from("/c"),
        PathBuf::from("/a"),
        PathBuf::from("/b"),
    ];
    let dups = find_duplicate_path_entries(&entries);
    assert_eq!(
        dups,
        vec![(PathBuf::from("/a"), 3), (PathBuf::from("/b"), 2)]
    );
}

#[cfg(unix)]
#[test]
fn cli_end_to_end_update_doctor_and_exclude() {
    use assert_cmd::Command;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin1 = tmp.path().join("bin1");
    let bin2 = tmp.path().join("bin2");
    std::fs::create_dir_all(&bin1).unwrap();
    std::fs::create_dir_all(&bin2).unwrap();

    // Fake `claude` that bumps its version file from 1.0.0 -> 1.1.0 when `update` is called
    let ver_file = tmp.path().join("claude_ver");
    std::fs::write(&ver_file, "1.0.0").unwrap();
    let claude_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"$(cat '{vf}') (Claude Code)\"\n  exit 0\nfi\nif [ \"$1\" = \"update\" ]; then\n  echo \"1.1.0\" > '{vf}'\n  echo \"Updated claude\"\n  exit 0\nfi\nexit 1\n",
        vf = ver_file.display()
    );
    let claude_path = bin1.join("claude");
    std::fs::write(&claude_path, claude_script).unwrap();
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Shadowed second `claude` in bin2 so doctor flags SHADOWED_INSTALL
    let claude2 = bin2.join("claude");
    std::fs::write(&claude2, "#!/bin/sh\necho '0.9.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude2, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Fake `codex` excluded via config.toml
    let codex_path = bin1.join("codex");
    std::fs::write(&codex_path, "#!/bin/sh\necho 'codex-cli 0.50.0'\n").unwrap();
    std::fs::set_permissions(&codex_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "exclude = [\"codex\"]\n").unwrap();

    // Include bin1 twice to test DUPLICATE_PATH
    let fake_path = format!(
        "{}:{}:{}:/usr/bin:/bin",
        bin1.display(),
        bin1.display(),
        bin2.display()
    );

    // 1. `agents doctor --json` should detect SHADOWED_INSTALL and DUPLICATE_PATH
    let out = Command::cargo_bin("agents")
        .unwrap()
        .args(["doctor", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .output()
        .unwrap();
    assert!(out.status.success());
    let diags: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let codes: Vec<&str> = diags
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.get("code").and_then(|c| c.as_str()))
        .collect();
    assert!(codes.contains(&"SHADOWED_INSTALL"), "codes={codes:?}");
    assert!(codes.contains(&"DUPLICATE_PATH"), "codes={codes:?}");

    // 2. `agents update --json` should update claude 1.0.0 -> 1.1.0 and skip excluded codex
    let out = Command::cargo_bin("agents")
        .unwrap()
        .args(["update", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let outcomes: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let arr = outcomes.as_array().unwrap();

    let claude_res = arr.iter().find(|o| o["harness_id"] == "claude").unwrap();
    assert_eq!(claude_res["status"], "updated");
    assert_eq!(claude_res["old_version"], "1.0.0");
    assert_eq!(claude_res["new_version"], "1.1.0");

    let codex_res = arr.iter().find(|o| o["harness_id"] == "codex").unwrap();
    assert_eq!(codex_res["status"], "skipped");

    // 3. Running `agents update --json` a second time should report claude as up_to_date
    let out2 = Command::cargo_bin("agents")
        .unwrap()
        .args(["update", "claude", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .output()
        .unwrap();
    assert!(out2.status.success());
    let outcomes2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(outcomes2[0]["status"], "up_to_date");

    // 4. `--skip claude` skips claude even when explicitly requested or in full update
    let out3 = Command::cargo_bin("agents")
        .unwrap()
        .args(["update", "--skip", "claude", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .output()
        .unwrap();
    assert!(out3.status.success());
    let outcomes3: serde_json::Value = serde_json::from_slice(&out3.stdout).unwrap();
    let claude_skip = outcomes3
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["harness_id"] == "claude")
        .unwrap();
    assert_eq!(claude_skip["status"], "skipped");
}

#[test]
fn bun_trust_flag_applied_only_for_needs_postinstall() {
    let reg = load_builtin_registry().unwrap();
    let find_spec = |id: &str| reg.iter().find(|h| h.id == id).unwrap().clone();

    // amp has needs_postinstall = true -> bun install -g --trust
    let amp_bun = DetectedHarness {
        spec: find_spec("amp"),
        primary: DetectedBinary {
            binary_name: "amp".into(),
            path: PathBuf::from("/Users/u/.bun/bin/amp"),
            resolved_path: PathBuf::from(
                "/Users/u/.bun/install/global/node_modules/@ampcode/cli/bin/amp.exe",
            ),
            method: InstallMethod::Bun,
            detected_package: Some("@ampcode/cli".into()),
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("0.1.0".into()),
        version_error: None,
    };
    let plan = plan_update(&amp_bun).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "bun install -g --trust @ampcode/cli@latest"
    );
    assert_eq!(
        plan_plugin_update(&amp_bun).unwrap().display_command(),
        "/Users/u/.bun/bin/amp update"
    );

    // codex has needs_postinstall = false -> regular bun install -g
    let codex_bun = DetectedHarness {
        spec: find_spec("codex"),
        primary: DetectedBinary {
            binary_name: "codex".into(),
            path: PathBuf::from("/Users/u/.bun/bin/codex"),
            resolved_path: PathBuf::from(
                "/Users/u/.bun/install/global/node_modules/@openai/codex/bin/codex",
            ),
            method: InstallMethod::Bun,
            detected_package: Some("@openai/codex".into()),
            broken_symlink: false,
        },
        shadowed: vec![],
        version: Some("0.179.0".into()),
        version_error: None,
    };
    let plan = plan_update(&codex_bun).unwrap();
    assert_eq!(
        plan.command.display_command(),
        "bun install -g @openai/codex@latest"
    );
}

#[test]
fn version_match_guard_and_registry_cache_validation() {
    assert!(matches_version_guard(
        "continue-cli 1.2.3",
        Some("(?i)continue")
    ));
    assert!(!matches_version_guard(
        "unrelated-tool 1.2.3",
        Some("(?i)continue")
    ));
    assert!(matches_version_guard("anything", None));

    let dir = tempfile::tempdir().unwrap();
    let cache_file = dir.path().join("registry.toml");

    // Missing cache falls back to built-in
    let (specs, origin) = load_base_registry_from(&cache_file).unwrap();
    assert_eq!(origin, RegistryOrigin::Builtin);
    assert!(specs.len() >= 60);

    // Corrupt cache falls back to built-in cleanly
    std::fs::write(&cache_file, "not valid toml [[[").unwrap();
    let (_, origin) = load_base_registry_from(&cache_file).unwrap();
    assert_eq!(origin, RegistryOrigin::Builtin);

    // Duplicate ID rejected by validator
    let dup_toml = r#"
[[harnesses]]
id = "foo"
name = "Foo"
binaries = ["foo"]

[[harnesses]]
id = "foo"
name = "Foo 2"
binaries = ["foo2"]
"#;
    assert!(parse_and_validate_registry(dup_toml).is_err());

    // Valid cached registry overrides built-in and clears cleanly
    let valid_toml = r#"
[[harnesses]]
id = "custom-cached"
name = "Custom Cached"
binaries = ["custom-cached"]
"#;
    std::fs::write(&cache_file, valid_toml).unwrap();
    let (cached_specs, origin) = load_base_registry_from(&cache_file).unwrap();
    assert_eq!(origin, RegistryOrigin::Cache(cache_file.clone()));
    assert_eq!(cached_specs.len(), 1);
    assert_eq!(cached_specs[0].id, "custom-cached");

    assert!(clear_registry_cache(&cache_file).unwrap());
    assert!(!clear_registry_cache(&cache_file).unwrap());
}

#[cfg(unix)]
#[test]
fn cli_version_match_doctor_fix_plugins_and_completions() {
    use assert_cmd::Command;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();

    // 1. Unrelated `cn` binary must be ignored by Continue's version_match guard
    let fake_cn = bin.join("cn");
    std::fs::write(&fake_cn, "#!/bin/sh\necho 'unrelated-cn 9.9.9'\n").unwrap();
    std::fs::set_permissions(&fake_cn, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 2. Broken symlink for `codex` -> should be detected and auto-removed by `doctor --fix --yes`
    let broken_codex = bin.join("codex");
    symlink(tmp.path().join("does-not-exist"), &broken_codex).unwrap();

    // 3. Fake `pi` supporting both `update --self` and `update --extensions`
    let plug_marker = tmp.path().join("plugins_ran");
    let pi_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"1.10.0\"\n  exit 0\nfi\nif [ \"$1\" = \"update\" ] && [ \"$2\" = \"--self\" ]; then\n  echo \"already up to date\"\n  exit 0\nfi\nif [ \"$1\" = \"update\" ] && [ \"$2\" = \"--extensions\" ]; then\n  touch '{pm}'\n  echo \"extensions updated\"\n  exit 0\nfi\nexit 1\n",
        pm = plug_marker.display()
    );
    let pi_path = bin.join("pi");
    std::fs::write(&pi_path, pi_script).unwrap();
    std::fs::set_permissions(&pi_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    let cache_path = tmp.path().join("registry.toml");
    let fake_path = format!("{}:/usr/bin:/bin", bin.display());

    // `agents list --json` should NOT include fake `cn`, SHOULD include `pi` and broken `codex`
    let list_out = Command::cargo_bin("agents")
        .unwrap()
        .args(["list", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .env("AGENTS_REGISTRY_CACHE", &cache_path)
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["spec"]["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&"continue"),
        "unrelated `cn` should be ignored"
    );
    assert!(ids.contains(&"pi"));
    assert!(ids.contains(&"codex"));

    // `agents doctor --fix --yes` removes the dangling `codex` symlink
    let fix_out = Command::cargo_bin("agents")
        .unwrap()
        .args(["doctor", "--fix", "--yes"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .env("AGENTS_REGISTRY_CACHE", &cache_path)
        .output()
        .unwrap();
    assert!(
        fix_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&fix_out.stderr)
    );
    assert!(!broken_codex.exists() && broken_codex.symlink_metadata().is_err());

    // `agents update pi --plugins --verbose --json` runs both self-update and plugin update
    let upd_out = Command::cargo_bin("agents")
        .unwrap()
        .args(["update", "pi", "--plugins", "--verbose", "--json"])
        .env("PATH", &fake_path)
        .env("AGENTS_CONFIG", &cfg_path)
        .env("AGENTS_HISTORY", tmp.path().join("history.jsonl"))
        .env("AGENTS_REGISTRY_CACHE", &cache_path)
        .output()
        .unwrap();
    assert!(upd_out.status.success());
    let outcomes: serde_json::Value = serde_json::from_slice(&upd_out.stdout).unwrap();
    assert_eq!(outcomes[0]["plugins_updated"], true);
    assert!(plug_marker.exists());

    // `agents completions zsh` generates completion script
    let comp_out = Command::cargo_bin("agents")
        .unwrap()
        .args(["completions", "zsh"])
        .output()
        .unwrap();
    assert!(comp_out.status.success());
    let comp_str = String::from_utf8_lossy(&comp_out.stdout);
    assert!(comp_str.contains("#compdef agents"));
}
