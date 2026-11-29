#!/bin/sh
# Prints the sharno/homebrew-tap formula for a release: `homebrew-formula.sh <tag> <dist-dir>`,
# where <dist-dir> holds the release archives `ensa-<target>.tar.gz`.
set -eu
tag=$1
dist=$2
base="https://github.com/sharno/ensa/releases/download/$tag"

archive() {
  file="ensa-$1.tar.gz"
  sum=$(shasum -a 256 "$dist/$file" | cut -d' ' -f1)
  printf '      url "%s/%s"\n      sha256 "%s"\n' "$base" "$file" "$sum"
}

cat <<FORMULA
class Ensa < Formula
  desc "Free disk space by deleting what a rebuild or reinstall restores"
  homepage "https://github.com/sharno/ensa"
  version "${tag#v}"
  license "MIT"

  on_macos do
    on_arm do
$(archive aarch64-apple-darwin)
    end
    on_intel do
$(archive x86_64-apple-darwin)
    end
  end

  on_linux do
    on_arm do
$(archive aarch64-unknown-linux-gnu)
    end
    on_intel do
$(archive x86_64-unknown-linux-gnu)
    end
  end

  def install
    bin.install "ensa"
  end

  def caveats
    <<~EOS
      See what ensa would delete with `ensa plan`. To run it daily:
        ensa schedule install
      To seed new git worktrees with their siblings' build output:
        ensa hook install
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ensa --version")
    ENV["XDG_CONFIG_HOME"] = testpath/"config"
    assert_match "cargo-targets", shell_output("#{bin}/ensa list")
  end
end
FORMULA
