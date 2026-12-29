#!/usr/bin/env bash
# Installs the tools converto runs on macOS. Unpacking a kept copy of their packages takes seconds,
# where Homebrew takes a minute.
#
# homebrew.sh key             prints a key that changes with any package's version, the runner's image, or this script
# homebrew.sh install [COPY]  installs from the copy, or without it if there is none
# homebrew.sh keep COPY       keeps a copy of what is installed
set -euo pipefail

tools=(ffmpeg jpeg-xl libheif webp)
# The hint left out here says that these are the declared dependencies, which are the ones wanted.
dependencies="$(HOMEBREW_NO_ENV_HINTS=1 brew deps --union "${tools[@]}")"
# shellcheck disable=SC2207 # Homebrew's names have no spaces.
packages=($(printf '%s\n' "${tools[@]}" "$dependencies" | sort -u))
prefix="$(brew --prefix)"

# Homebrew warns about any that are already installed and up to date.
install_needed() {
  local current
  current="$(comm -23 <(brew list --formula -1 | sort) <(brew outdated --formula --quiet | sort))"
  comm -23 <(printf '%s\n' "${packages[@]}") <(echo "$current") | xargs brew install
}

install_from() {
  gtar --extract --zstd --file "$1" --directory "$prefix" &&
    install_needed &&
    [ -z "$(brew missing "${tools[@]}")" ]
}

case "$1" in
key)
  versions="$(brew info --json=v2 --formula "${packages[@]}" |
    jq --compact-output '.formulae[] | [.name, .versions.stable, .revision, .bottle.stable.rebuild]')"
  hash="$(cat - "$0" <<< "$versions" | shasum | cut -d ' ' -f 1)"
  echo "homebrew-${ImageOS:?}-${ImageVersion:?}-$hash"
  ;;
install)
  if [ ! -f "${2:-}" ]; then
    # Every package by name, or Homebrew leaves the image's older ones as they are.
    install_needed
  elif ! install_from "$2"; then
    echo "::warning::The kept Homebrew packages are damaged or incomplete"
    brew reinstall "${packages[@]}"
  fi
  ;;
keep)
  cd "$prefix"
  kegs=("${packages[@]/#/Cellar/}")
  links=()
  for keg in "${kegs[@]}"; do
    links+=(-o -lname "*/$keg/*")
  done
  find bin etc include lib opt sbin share var/homebrew/linked -type l \( "${links[@]:1}" \) -print0 |
    gtar --create --zstd --file "$2" --null --files-from - "${kegs[@]}"
  ;;
esac
