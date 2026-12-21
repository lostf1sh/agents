class Agents < Formula
  desc "Unified CLI to discover, check, install, diagnose, and update AI coding agent harnesses"
  homepage "https://github.com/lostf1sh/agents"
  version "0.2.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-apple-darwin.tar.gz"
      sha256 "f71b731ba39a85638f02e7e2bb30135879884fd4b17ba94d5ebbc9172de8a171"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-apple-darwin.tar.gz"
      sha256 "954bfb4fae7fd4a4143a3c898807e2d1a74f7d4cd6f9d214057e37ae8a0f6930"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "2ee8f8ec20bc99af119d003343d4637efcd8d22f79244fbe45e68b3c7e43237f"
    end
    on_intel do
      url "https://github.com/lostf1sh/agents/releases/download/v#{version}/agents-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "214194b9428413c9dc2fe31aedb2634f7d9d90ff4e80ff1819b2f145c9f410b0"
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
