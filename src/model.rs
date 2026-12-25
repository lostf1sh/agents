use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessCategory {
    #[default]
    Agent,
    Openclaw,
    Orchestrator,
}

impl HarnessCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Openclaw => "openclaw",
            Self::Orchestrator => "orchestrator",
        }
    }
}

impl fmt::Display for HarnessCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallMethod {
    Standalone,
    BrewFormula,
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
    Script,
    Unknown,
}

impl InstallMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::BrewFormula => "brew",
            Self::BrewCask => "brew-cask",
            Self::Bun => "bun",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Uv => "uv",
            Self::Pipx => "pipx",
            Self::Cargo => "cargo",
            Self::Scoop => "scoop",
            Self::Winget => "winget",
            Self::Script => "script",
            Self::Unknown => "unknown",
        }
    }

    /// The package manager executable this method shells out to, if any.
    pub fn program(&self) -> Option<&'static str> {
        match self {
            Self::BrewFormula | Self::BrewCask => Some("brew"),
            Self::Bun
            | Self::Npm
            | Self::Pnpm
            | Self::Yarn
            | Self::Uv
            | Self::Pipx
            | Self::Cargo
            | Self::Scoop
            | Self::Winget => Some(self.as_str()),
            Self::Standalone | Self::Script | Self::Unknown => None,
        }
    }

    pub fn lock_group(&self) -> LockGroup {
        match self {
            Self::BrewFormula | Self::BrewCask => LockGroup::Brew,
            Self::Bun => LockGroup::Bun,
            Self::Npm => LockGroup::Npm,
            Self::Pnpm => LockGroup::Pnpm,
            Self::Yarn => LockGroup::Yarn,
            Self::Uv => LockGroup::Uv,
            Self::Pipx => LockGroup::Pipx,
            Self::Cargo => LockGroup::Cargo,
            Self::Scoop => LockGroup::Scoop,
            Self::Winget => LockGroup::Winget,
            Self::Standalone | Self::Script | Self::Unknown => LockGroup::None,
        }
    }
}

impl fmt::Display for InstallMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockGroup {
    None,
    Brew,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfUpdateSpec {
    pub args: Vec<String>,
    #[serde(default)]
    pub prefer_over_pm: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackageSources {
    pub npm: Option<String>,
    pub brew_formula: Option<String>,
    pub brew_cask: Option<String>,
    pub pypi: Option<String>,
    pub cargo: Option<String>,
    pub github: Option<String>,
    pub scoop: Option<String>,
    pub winget: Option<String>,
    /// True if npm postinstall scripts are required (e.g. native binary download),
    /// so `bun install -g --trust` is used instead of bare `bun install -g`.
    #[serde(default)]
    pub needs_postinstall: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallSpec {
    #[serde(default)]
    pub prefer: Vec<InstallMethod>,
    pub unix_script: Option<String>,
    pub windows_script: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: HarnessCategory,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub binaries: Vec<String>,
    pub homepage: Option<String>,
    /// GitHub `owner/repo` with release notes, if it differs from `packages.github`. Unlike that
    /// one, it is never used to look up the latest version.
    pub changelog_repo: Option<String>,
    #[serde(default = "default_version_args")]
    pub version_args: Vec<String>,
    pub version_regex: Option<String>,
    /// Optional regex that must match `--version` output to confirm identity
    /// for short/ambiguous binary names (e.g. `cn`, `cs`, `q`).
    pub version_match: Option<String>,
    pub self_update: Option<SelfUpdateSpec>,
    /// Optional arguments passed to the binary to update its plugins/extensions (e.g. `["update", "--plugins"]`).
    pub plugin_update: Option<Vec<String>>,
    #[serde(default)]
    pub packages: PackageSources,
    #[serde(default)]
    pub install: InstallSpec,
    /// Optional arguments passed to a standalone binary to switch to a specific version.
    /// `{version}` is substituted (e.g. `["install", "{version}"]`).
    pub version_cmd: Option<Vec<String>>,
    /// Program directories (`~/...`) deleted when a standalone install living inside them is
    /// uninstalled. Never list config or session data here.
    #[serde(default)]
    pub uninstall_paths: Vec<String>,
    /// Optional custom update command override from user config.
    pub update_cmd: Option<Vec<String>>,
    /// If true, skipped during `agents update` unless explicitly named.
    #[serde(default)]
    pub disabled: bool,
    /// Optional forced install method from user config.
    pub method_override: Option<InstallMethod>,
    /// Version this harness is held at. Only settable from user config.
    #[serde(default, skip_deserializing)]
    pub pin: Option<String>,
}

fn default_version_args() -> Vec<String> {
    vec!["--version".to_string()]
}

impl HarnessSpec {
    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        self.id.eq_ignore_ascii_case(&q)
            || self.name.eq_ignore_ascii_case(&q)
            || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(&q))
            || self.binaries.iter().any(|b| b.eq_ignore_ascii_case(&q))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedBinary {
    pub binary_name: String,
    pub path: PathBuf,
    pub resolved_path: PathBuf,
    pub method: InstallMethod,
    pub detected_package: Option<String>,
    pub broken_symlink: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedHarness {
    pub spec: HarnessSpec,
    /// Primary installation (first on PATH).
    pub primary: DetectedBinary,
    /// Additional installations found later on PATH with different canonical targets.
    pub shadowed: Vec<DetectedBinary>,
    /// Extracted version string, if `--version` succeeded.
    pub version: Option<String>,
    /// Raw error output if `--version` failed.
    pub version_error: Option<String>,
}

impl DetectedHarness {
    /// The pinned version, if this harness is pinned and already sitting on it.
    pub fn held_pin(&self) -> Option<&str> {
        self.spec
            .pin
            .as_deref()
            .filter(|pin| self.version.as_deref() == Some(*pin))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub shell: bool,
}

impl CommandSpec {
    pub fn direct(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            shell: false,
        }
    }

    pub fn shell_script(script: impl Into<String>) -> Self {
        Self {
            program: script.into(),
            args: Vec::new(),
            shell: true,
        }
    }

    pub fn display_command(&self) -> String {
        if self.shell || self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePlan {
    pub harness_id: String,
    pub harness_name: String,
    pub method: InstallMethod,
    pub current_version: Option<String>,
    pub command: CommandSpec,
    pub lock_group: String,
    /// Exact version the command must produce; `None` means "whatever is latest".
    pub target_version: Option<String>,
    /// True if `command` only updates plugins and leaves the harness itself alone.
    pub plugins_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Updated,
    UpToDate,
    DryRun,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateOutcome {
    pub harness_id: String,
    pub harness_name: String,
    pub method: InstallMethod,
    pub command: String,
    pub status: UpdateStatus,
    pub old_version: Option<String>,
    pub new_version: Option<String>,
    pub duration_ms: u64,
    pub message: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    #[serde(default)]
    pub plugins_updated: Option<bool>,
    /// True if the installed version is different (or the binary broke) after the command ran.
    #[serde(default)]
    pub changed: bool,
}

impl UpdateOutcome {
    /// Outcome for a harness settled without running any command.
    pub fn resolved(
        detected: DetectedHarness,
        status: UpdateStatus,
        message: impl Into<String>,
    ) -> Self {
        Self {
            harness_id: detected.spec.id,
            harness_name: detected.spec.name,
            method: detected.primary.method,
            command: String::new(),
            new_version: (status == UpdateStatus::UpToDate)
                .then(|| detected.version.clone())
                .flatten(),
            status,
            old_version: detected.version,
            duration_ms: 0,
            message: Some(message.into()),
            stdout: None,
            stderr: None,
            plugins_updated: None,
            changed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub harness_id: String,
    pub harness_name: String,
    pub method: InstallMethod,
    pub path: PathBuf,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub latest_source: Option<String>,
    /// Version the harness is pinned to. When set, `outdated` compares against the pin.
    pub pinned: Option<String>,
    pub outdated: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FixAction {
    RemoveFile { path: PathBuf },
    RemoveDir { path: PathBuf },
    RunCommand { command: CommandSpec },
}

impl FixAction {
    pub fn describe(&self) -> String {
        match self {
            Self::RemoveFile { path } => format!("rm {}", path.display()),
            Self::RemoveDir { path } => format!("rm -r {}", path.display()),
            Self::RunCommand { command } => command.display_command(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub subject: String,
    pub message: String,
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<FixAction>,
}
