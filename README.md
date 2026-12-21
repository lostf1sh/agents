# agents

One CLI to discover, check, install, diagnose, and update all your AI coding agent harnesses (`claude`, `codex`, `opencode`, `omp`, `pi`, `amp`, `agy`, `gemini`, `aider`, `goose`, `hermes`, `grok`, `kilo`, `openclaw`, `herdr`, and 50+ more).

## Install

### Homebrew (macOS & Linux)

```bash
brew install lostf1sh/tap/agents
```

### Cargo

```bash
cargo install --git https://github.com/lostf1sh/agents
```

### Prebuilt binaries (macOS, Linux, Windows)

Download from [GitHub Releases](https://github.com/lostf1sh/agents/releases).

## Usage

```bash
agents update                  # Update all installed harnesses in parallel
agents update claude codex     # Update specific harnesses (or aliases)
agents update --dry-run        # Preview exact commands without running them
agents update -c agent         # Filter by category (agent | openclaw | orchestrator)

agents list                    # Show installed harnesses, versions, and install methods
agents list --all              # Show all 67 built-in harnesses
agents check                   # Check installed harnesses against latest releases

agents install gemini          # Install a harness using the best available method
agents install aider --method uv

agents doctor                  # Detect shadowed duplicates, broken binaries, and PATH issues
agents config init             # Create ~/.config/agents/config.toml
```

All inspection and update commands support `--json`.

## How it works

- **Auto-detects install method** per binary (`standalone`, `brew`, `brew-cask`, `bun`, `npm`, `pnpm`, `yarn`, `uv`, `pipx`, `cargo`, `scoop`, `winget`) by inspecting both the `PATH` entry and its canonical target.
- **Lock-safe parallelism**: standalone updaters run concurrently while package-manager updates sharing a lock (`brew`, `bun`, `npm`, etc.) serialize automatically.
- **Declarative registry**: all 67 built-in harnesses live in [`registry/harnesses.toml`](registry/harnesses.toml) and can be extended or overridden in `~/.config/agents/config.toml`.

## Configuration

Run `agents config init` to generate `~/.config/agents/config.toml` (or set `AGENTS_CONFIG`):

```toml
concurrency = 6
timeout_secs = 180
exclude = ["autolith"]

[harnesses.my-agent]
name = "My Agent"
binaries = ["my-agent"]
update_cmd = ["my-agent", "self-update"]
```
