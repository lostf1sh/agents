class Agents < Formula
  desc "Unified CLI to discover, check, install, diagnose, and update AI coding agent harnesses"
  homepage "https://github.com/lostf1sh/agents"
  version "0.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-apple-darwin.tar.gz"
      sha256 "a10e4b09905655d71e42b676d324e1629616cecc3a0e7fe99590f34df44d0067"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-apple-darwin.tar.gz"
      sha256 "061ed0191122b33b47fa8576a6c29f496809de08785f89740984d31f7ec3b9f9"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "556ddca265c81a1980e8b0a3099181feaeba00b766fc3e8e1734b9b93c6c7199"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "6a3391c819be8c3263393b9c74c1bcff10c81c1a383f63d476acbab8344647aa"
    end
  end

  def install
    bin.install "agents"
    generate_completions_from_executable(bin/"agents", "completions")
  end

  test do
    assert_match "agents", shell_output("#{bin}/agents --version")
  end
end
