#!/bin/sh
# README screenshots: a made-up demo repo → `vegit --snapshot --html` → headless Chrome → PNG.
# Usage: scripts/readme-shots/shoot.sh OUT_DIR   (build first: cargo build --release)
set -e
here=$(cd "$(dirname "$0")" && pwd)
bin=$here/../../target/release/vegit
out=${1:?usage: shoot.sh OUT_DIR}
mkdir -p "$out"; out=$(cd "$out" && pwd)
work=$(cd "$(mktemp -d)" && pwd -P)  # real path: /var is a link to /private/var
mkdir -p "$work/home/projects"
python3 "$here/mkdemo.py" "$work/home/projects"
chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

shot() { # NAME COLSxROWS "keys"
  w=${2%x*}; h=${2#*x}
  # only vegit sees the fake HOME (the top bar shows ~/projects/tideline)
  XDG_CONFIG_HOME=$work/xdg VEGIT_NO_BROWSER=1 HOME=$work/home GIT_CONFIG_GLOBAL=/dev/null \
    "$bin" "$work/home/projects/tideline" --snapshot "$2" --html "$work/$1.html" --keys "$3" > /dev/null
  # mock keychain + own profile: no macOS keychain prompt
  "$chrome" --headless=new --disable-gpu --hide-scrollbars --use-mock-keychain --password-store=basic \
    --user-data-dir="$work/chrome" --no-first-run --force-device-scale-factor=2 \
    --window-size=$((w * 9)),$((h * 19)) --screenshot="$out/$1.png" "file://$work/$1.html" 2> /dev/null
  echo "$out/$1.png"
}

shot log 160x42 "3 <Down> <Down> <Down> <Down> <Down> <Down>"
shot changes 160x34 "2 <Down> <Down> <Down> <Down> <Wait> <Enter> <Wait> <Down> v <Down>"
shot commands 160x40 "3 <Wait> :"
rm -rf "$work"
