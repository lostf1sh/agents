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

agents install gemini               # Install a harness using the best available method
agents install aider --method uv

agents doctor                       # Detect shadowed duplicates, broken binaries, and PATH issues
agents doctor --fix                 # Interactively fix broken symlinks & duplicate installs (--yes to skip prompts)

agents registry update              # Fetch latest harness definitions without upgrading the binary
agents registry path                # Show active registry source (cached vs built-in)
agents registry clear               # Revert to built-in registry

agents completions zsh              # Generate shell completions (bash | zsh | fish | powershell | elvish)
agents config init                  # Create ~/.config/agents/config.toml
```

All inspection and update commands support `--json`.

## How it works

- **Auto-detects install method** per binary (`standalone`, `brew`, `brew-cask`, `bun`, `npm`, `pnpm`, `yarn`, `uv`, `pipx`, `cargo`, `scoop`, `winget`) by inspecting both the `PATH` entry and its canonical target.
- **Postinstall-aware**: passes `--trust` to `bun install -g` for packages whose native binaries require postinstall scripts (e.g. `@ampcode/cli`), and verifies `--version` post-update so broken binaries never report false success.
- **Lock-safe parallelism & live streaming**: standalone updaters run concurrently with live per-harness log streaming in spinners; package-manager updates sharing a lock (`brew`, `bun`, `npm`, etc.) serialize automatically.
- **Declarative + syncable registry**: 67 built-in harnesses in [`registry/harnesses.toml`](registry/harnesses.toml), updatable on the fly via `agents registry update` and customizable in `~/.config/agents/config.toml`.

## Configuration

Run `agents config init` to generate `~/.config/agents/config.toml` (or set `AGENTS_CONFIG`):

```toml
concurrency = 6
timeout_secs = 180
exclude = ["autolith"]
# registry_url = "https://raw.githubusercontent.com/lostf1sh/agents/main/registry/harnesses.toml"

[harnesses.my-agent]
name = "My Agent"
binaries = ["my-agent"]
update_cmd = ["my-agent", "self-update"]
plugin_update = ["my-agent", "plugins", "update"]
```
