#!/usr/bin/env zsh
set -euo pipefail

ARCH=$(uname -m)
OS=$(uname -s)
if [[ "$OS" != "Linux" ]]; then
  print -u2 "chaty installer targets Linux (detected: $OS)."
  exit 1
fi

print "Installing Chaty for Linux ($ARCH) into user-local directories..."

if ! command -v cargo >/dev/null 2>&1; then
  if [[ -x "$HOME/.cargo/bin/cargo" ]]; then
    export PATH="$HOME/.cargo/bin:$PATH"
  else
    print -u2 "Error: Rust/Cargo not found. Install rustup first: https://rustup.rs"
    exit 1
  fi
fi

mkdir -p "$HOME/.local/bin"
mkdir -p -m 0700 "$HOME/.config/chaty/themes" "$HOME/.local/share/chaty" "$HOME/.cache/chaty"

cargo build --release --locked 2>/dev/null || cargo build --release

install -m 0755 target/release/chaty "$HOME/.local/bin/chaty"

for theme_file in themes/*.toml; do
  dest="$HOME/.config/chaty/themes/${theme_file:t}"
  if [[ ! -e "$dest" ]]; then
    install -m 0600 "$theme_file" "$dest"
  fi
done

if [[ ":$PATH:" != *":$HOME/.local/bin:"* ]]; then
  print ""
  print "Add ~/.local/bin to your Zsh PATH by adding this to ~/.zshrc:"
  print '  export PATH="$HOME/.local/bin:$PATH"'
fi

print ""
print "Installed: $HOME/.local/bin/chaty"
"$HOME/.local/bin/chaty" version
"$HOME/.local/bin/chaty" doctor
