# agents

One CLI to discover, check, install, diagnose, and update all your AI coding agent harnesses (`claude`, `codex`, `opencode`, `omp`, `pi`, `amp`, `agy`, `gemini`, `aider`, `goose`, `hermes`, `grok`, `kilo`, `openclaw`, `herdr`, and 50+ more).

## Install

### Homebrew (macOS & Linux)

```bash
brew install lostf1sh/tap/agents
```

*(Shell completions for zsh, bash, and fish are installed automatically.)*

### Shell script (macOS & Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/lostf1sh/agents/main/scripts/install.sh | bash
```

### Windows (PowerShell or Scoop)

```powershell
# PowerShell
irm https://raw.githubusercontent.com/lostf1sh/agents/main/scripts/install.ps1 | iex

# Scoop (from latest release manifest)
scoop install https://github.com/lostf1sh/agents/releases/latest/download/agents.json
```

### Cargo

```bash
cargo install --git https://github.com/lostf1sh/agents
```

## Usage

```bash
agents update                       # Update all installed harnesses in parallel
agents update --only-outdated       # Check first and skip harnesses confirmed up to date (alias: --fast)
agents update --skip autolith,t3    # Skip slow harnesses for this run
agents update --plugins             # Also update harness plugins/extensions (omp, pi, amp)
agents update claude codex -v       # Update specific harnesses with verbose output
agents update --dry-run             # Preview exact commands without running them
agents update -c agent              # Filter by category (agent | openclaw | orchestrator)

agents list                         # Show installed harnesses, versions, and install methods
agents list --all                   # Show all 67 built-in harnesses
agents check                        # Check installed harnesses against latest releases
agents check --exit-code            # Exit with status 10 if updates are available (for CI, cron, prompts)
agents changelog codex              # Release notes between the installed and the newest version
agents tui                          # Browse, select, and update harnesses in a full-screen UI

agents install gemini               # Install a harness using the best available method
agents install aider --method uv
agents install codex@0.179.0        # Install (or switch to) an exact version
agents uninstall gemini             # Remove a harness, keeping its settings and sessions (--all for every copy)

agents history                      # Version changes made by this tool
agents rollback codex               # Return to the version before the last update
agents rollback codex --pin         # ...and keep the next `agents update` from moving it again
agents pin codex@0.179.0            # Hold at an exact version (default: the installed one)
agents unpin codex

agents export -o agents.toml        # Save the installed set
agents sync agents.toml             # Recreate it on another machine (--exact also matches versions)

agents doctor                       # Detect shadowed duplicates, broken binaries, and PATH issues
agents doctor --fix                 # Interactively fix broken symlinks & duplicate installs (--yes to skip prompts)

agents registry update              # Fetch latest harness definitions and show which commands changed (--dry-run to only look)
agents registry path                # Show active registry source (cached vs built-in)
agents registry clear               # Revert to built-in registry

agents completions zsh              # Generate shell completions (bash | zsh | fish | powershell | elvish)
agents config init                  # Create ~/.config/agents/config.toml
```

`list`, `check`, `update`, `rollback`, `history`, `changelog`, and `doctor` support `--json`.

### Exact versions

`install x@version`, `rollback`, and `pin` work for harnesses installed with npm, bun, pnpm, yarn, uv, pipx, cargo, or winget, and for the standalone builds of Claude Code and OpenCode. Homebrew and other standalone installers only offer the latest version, so for those the command fails and changes nothing. A pin on such a harness still keeps `agents update` from touching it.

Rollback knows the versions that `agents` itself replaced. For anything older, name the version: `agents rollback codex@0.179.0`.

## How it works

- **Auto-detects install method** per binary (`standalone`, `brew`, `brew-cask`, `bun`, `npm`, `pnpm`, `yarn`, `uv`, `pipx`, `cargo`, `scoop`, `winget`) by inspecting both the `PATH` entry and its canonical target.
- **Postinstall-aware**: passes `--trust` to `bun install -g` for packages whose native binaries require postinstall scripts (e.g. `@ampcode/cli`), and verifies `--version` post-update so broken binaries never report false success.
- **Lock-safe parallelism & live streaming**: standalone updaters run concurrently with live per-harness log streaming in spinners; package-manager updates sharing a lock (`brew`, `bun`, `npm`, etc.) serialize automatically.
- **Clean timeouts**: a harness that hits its timeout is stopped together with everything it started, and its last output is reported.
- **Honest version checks**: Homebrew installs are compared with what Homebrew can install, not with an upstream release it does not have yet.
- **Declarative + syncable registry**: 67 built-in harnesses in [`registry/harnesses.toml`](registry/harnesses.toml), updatable on the fly via `agents registry update` and customizable in `~/.config/agents/config.toml`.
- **Signed registry**: downloaded definitions contain commands that run on your machine, so they are only accepted with a valid Ed25519 signature.

## Configuration

Run `agents config init` to generate `~/.config/agents/config.toml` (or set `AGENTS_CONFIG`):

```toml
concurrency = 6
timeout_secs = 180
exclude = ["autolith"]
# registry_url = "https://example.com/harnesses.toml"    # your own registry, with its signature at <url>.sig
# registry_public_key = "<base64 Ed25519 public key>"    # required for your own registry

[harnesses.codex]
pin = "0.179.0"

[harnesses.my-agent]
name = "My Agent"
binaries = ["my-agent"]
update_cmd = ["my-agent", "self-update"]
plugin_update = ["my-agent", "plugins", "update"]
version_cmd = ["install", "{version}"]    # arguments for `my-agent`; enables rollback and pinning for standalone installs
```

Without a signing key, a custom registry can still be loaded with `agents registry update --allow-unsigned`, which shows its commands and asks first.

Version history is stored in `~/.local/state/agents/history.jsonl` (override with `AGENTS_HISTORY`).

## Editing the registry

`registry/harnesses.toml` is signed. After changing it, the maintainer runs `scripts/sign-registry.sh` and commits the updated `.sig`; the test suite fails until the two match.
