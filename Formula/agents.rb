class Agents < Formula
  desc "Unified CLI to discover, check, install, diagnose, and update AI coding agent harnesses"
  homepage "https://github.com/lostf1sh/agents"
  version "0.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_MACOS_ARM64_SHA256"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_MACOS_X64_SHA256"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_LINUX_ARM64_SHA256"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_LINUX_X64_SHA256"
    end
  end

  def install
    bin.install "agents"
  end

  test do
    assert_match "agents", shell_output("#{bin}/agents --version")
  end
end
