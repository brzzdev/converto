#!/usr/bin/env sh
# Prints the Homebrew formula for one release: formula.sh <version> <folder with its archives>
set -eu

version="$1"
archives="$2"
repo="https://github.com/brzzdev/converto"
release="$repo/releases/download/v$version"

sum() {
  line="$(sha256sum "$archives/$1")"
  echo "${line%% *}"
}

mac=converto-aarch64-apple-darwin.tar.gz
linux_arm=converto-aarch64-unknown-linux-musl.tar.gz
linux_intel=converto-x86_64-unknown-linux-musl.tar.gz

# Outside the formula, where a missing archive stops the script instead of leaving a gap.
mac_sum="$(sum "$mac")"
linux_arm_sum="$(sum "$linux_arm")"
linux_intel_sum="$(sum "$linux_intel")"

cat <<FORMULA
class Converto < Formula
  desc "Shrink the images and videos in a folder"
  homepage "$repo"
  license "AGPL-3.0-or-later"

  depends_on "ffmpeg"
  depends_on "jpeg-xl"
  depends_on "libheif"
  depends_on "webp"

  on_macos do
    url "$release/$mac"
    sha256 "$mac_sum"

    depends_on arch: :arm64
  end

  on_linux do
    on_arm do
      url "$release/$linux_arm"
      sha256 "$linux_arm_sum"
    end
    on_intel do
      url "$release/$linux_intel"
      sha256 "$linux_intel_sum"
    end
  end

  def install
    bin.install "converto"
    bash_completion.install "completions/converto.bash" => "converto"
    fish_completion.install "completions/converto.fish"
    zsh_completion.install "completions/_converto"
  end

  test do
    assert_match "converto #{version}", shell_output("#{bin}/converto --version")
  end
end
FORMULA
