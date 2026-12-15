#!/bin/sh
# Installs the newest vegit release on macOS or Linux, for the current user (no sudo).
#
#   curl -fsSL https://raw.githubusercontent.com/VegetaAlpha/vegit/main/install.sh | sh
#
# Downloads the archive for this system from GitHub Releases, checks it against
# SHA256SUMS.txt, puts vegit in ~/.local/bin and adds that folder to your shell's PATH.
# Run it again to update. Pick a version / folder:
#   curl -fsSL …/install.sh | VEGIT_VERSION=v0.1.3 VEGIT_INSTALL_DIR=/somewhere/bin sh

{ # the whole script is read before anything runs (safe with `curl | sh`)
set -eu

repo="VegetaAlpha/vegit"
dir="${VEGIT_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
warn() { printf '\033[33m%s\033[0m\n' "$*"; }
die() { printf '\033[31mvegit install: %s\033[0m\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "curl is needed"
command -v tar >/dev/null 2>&1 || die "tar is needed"

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Darwin)
    # a terminal running under Rosetta reports x86_64 on an Apple Silicon Mac
    if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=arm64; fi
    case "$arch" in
      arm64 | aarch64) target=aarch64-apple-darwin ;;
      x86_64) target=x86_64-apple-darwin ;;
      *) die "no vegit build for macOS on $arch" ;;
    esac ;;
  Linux)
    case "$arch" in
      x86_64 | amd64) target=x86_64-unknown-linux-gnu ;;
      *) die "no vegit build for Linux on $arch yet — build it from source: cargo install --git https://github.com/$repo" ;;
    esac ;;
  *) die "this script is for macOS and Linux (on Windows use install.ps1 — see the README)" ;;
esac

tag="${VEGIT_VERSION:-}"
if [ -z "$tag" ]; then
  # github.com/<repo>/releases/latest redirects to …/tag/<newest tag> (no API rate limit)
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") || die "couldn't reach GitHub"
  tag=${url##*/}
  case "$tag" in v*) ;; *) die "couldn't find the newest release" ;; esac
fi
name="vegit-$tag-$target.tar.gz"
base="https://github.com/$repo/releases/download/$tag"
say "Installing vegit $tag ($target) ..."

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t vegit-install)
trap 'rm -rf "$tmp"' EXIT INT TERM
curl -fsSL -o "$tmp/$name" "$base/$name" || die "couldn't download $base/$name"
curl -fsSL -o "$tmp/SHA256SUMS.txt" "$base/SHA256SUMS.txt" || die "couldn't download SHA256SUMS.txt"

want=$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print tolower($1); exit } }' "$tmp/SHA256SUMS.txt")
[ -n "$want" ] || die "$name is not listed in SHA256SUMS.txt"
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum "$tmp/$name" | awk '{ print tolower($1) }')
elif command -v shasum >/dev/null 2>&1; then
  got=$(shasum -a 256 "$tmp/$name" | awk '{ print tolower($1) }')
else
  die "sha256sum or shasum is needed to check the download"
fi
[ "$want" = "$got" ] || die "checksum mismatch for $name (expected $want, got $got)"

tar -xzf "$tmp/$name" -C "$tmp"
mkdir -p "$dir"
# a new file + rename: a running vegit keeps its old file and nothing is half-written
cp "$tmp/vegit" "$dir/.vegit.new"
chmod 755 "$dir/.vegit.new"
mv -f "$dir/.vegit.new" "$dir/vegit"

if ! "$dir/vegit" --version >/dev/null 2>&1; then
  warn "vegit was installed but doesn't start on this system:"
  "$dir/vegit" --version || true
  [ "$os" = Linux ] && warn "the Linux build needs a recent glibc — or build it from source: cargo install --git https://github.com/$repo"
fi

# PATH: add the folder to the shell's start-up file unless it is already on PATH
case ":$PATH:" in
  *":$dir:"*) on_path=1 ;;
  *) on_path=0 ;;
esac
if [ "$on_path" = 0 ]; then
  sh_name=$(basename "${SHELL:-sh}")
  # written as $HOME/… when it is under the home folder
  case "$dir" in
    "$HOME"/*) shown="\$HOME/${dir#"$HOME"/}" ;;
    *) shown="$dir" ;;
  esac
  line="export PATH=\"$shown:\$PATH\""
  case "$sh_name" in
    zsh) rc="${ZDOTDIR:-$HOME}/.zshrc" ;;
    bash) if [ "$os" = Darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
    fish) rc="$HOME/.config/fish/conf.d/vegit.fish"; line="fish_add_path \"$shown\"" ;;
    *) rc="$HOME/.profile" ;;
  esac
  if [ -f "$rc" ] && grep -qF "$line" "$rc"; then
    : # already there; this terminal just started before it
  else
    mkdir -p "$(dirname "$rc")"
    printf '\n# vegit\n%s\n' "$line" >> "$rc"
    say "Added $dir to your PATH in $rc"
  fi
fi

printf '\033[32mvegit %s is installed in %s\033[0m\n' "$tag" "$dir"

# another vegit earlier on PATH (e.g. Homebrew's) would be the one that runs (when the folder
# was just added, the start-up file puts it first)
other=$(command -v vegit 2>/dev/null || true)
if [ "$on_path" = 1 ] && [ -n "$other" ] && [ "$other" != "$dir/vegit" ]; then
  warn "Another vegit comes first on your PATH: $other — remove it (brew uninstall vegit) or call $dir/vegit"
fi
command -v git >/dev/null 2>&1 || warn "vegit needs git — install it first (macOS: xcode-select --install)"
if [ "$on_path" = 1 ]; then
  say "Run vegit inside a git repository."
else
  say "Open a new terminal, then run vegit inside a git repository."
fi
}
