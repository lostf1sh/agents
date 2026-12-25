class Agents < Formula
  desc "Unified CLI to discover, check, install, diagnose, and update AI coding agent harnesses"
  homepage "https://github.com/lostf1sh/agents"
  version "0.3.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-apple-darwin.tar.gz"
      sha256 "f8b79ccf00daca4b767bf204628c5a322cd9c9740972002dbbcb0e5fd2a812e8"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-apple-darwin.tar.gz"
      sha256 "79583e2901e85a4c981f942c1bd44eca031e32f7100c086984cd05a092f96238"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "ab8b2fd24bbbe451f08f3f84cd4cdc67fee5c6e60c9dc4aff38781d092b85ac2"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "418ff98fa7232a9622fb7011fce4ba03e0403e4114a8deb8f25311571fd559b3"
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
