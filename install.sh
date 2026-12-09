#!/bin/sh
# Install prebuilt tui-see, tui-trial, and sibling tui-test binaries from GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/JangMan-J/tui-see/main/install.sh | sh
#
# Environment overrides:
#   TUI_SEE_VERSION       Release tag to install (default: latest release, e.g. v0.1.0)
#   TUI_SEE_INSTALL_DIR   Destination directory (default: $HOME/.local/bin)
#   TUI_SEE_BASE_URL      Override download base URL (for mirrors or local testing)
set -eu

REPO="JangMan-J/tui-see"
INSTALL_DIR="${TUI_SEE_INSTALL_DIR:-$HOME/.local/bin}"

die() {
  printf 'tui-see install: %s\n' "$*" >&2
  exit 1
}

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Linux)  os_part="unknown-linux-gnu" ;;
    Darwin) os_part="apple-darwin" ;;
    MINGW*|MSYS*|CYGWIN*)
      die "native Windows is not supported; run this installer inside WSL2"
      ;;
    *)
      die "unsupported OS: $os"
      ;;
  esac
  case "$arch" in
    x86_64|amd64)  arch_part="x86_64" ;;
    aarch64|arm64) arch_part="aarch64" ;;
    *)
      die "unsupported architecture: $arch"
      ;;
  esac
  printf '%s-%s' "$arch_part" "$os_part"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    die "neither sha256sum nor shasum found"
  fi
}

command -v curl >/dev/null 2>&1 || die "curl is required"
command -v tar >/dev/null 2>&1 || die "tar is required"

target=$(detect_target)

if [ -n "${TUI_SEE_VERSION:-}" ]; then
  tag="$TUI_SEE_VERSION"
  case "$tag" in
    v*) ;;
    *)  tag="v$tag" ;;
  esac
else
  api_url="https://api.github.com/repos/$REPO/releases/latest"
  tag=$(curl -fsSL "$api_url" | sed -nE 's/.*"tag_name"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/p' | head -1)
  [ -n "$tag" ] || die "could not determine latest release tag from $api_url"
fi

base_url="${TUI_SEE_BASE_URL:-https://github.com/$REPO/releases/download/$tag}"
archive="tui-see-${tag}-${target}.tar.gz"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

printf 'Downloading %s...\n' "$archive" >&2
curl -fsSL --retry 3 "$base_url/$archive" -o "$tmp/$archive"
curl -fsSL --retry 3 "$base_url/SHA256SUMS" -o "$tmp/SHA256SUMS"

expected=$(awk -v f="$archive" '$2 == f || $2 == "*" f { print $1; exit }' "$tmp/SHA256SUMS")
[ -n "$expected" ] || die "no SHA-256 entry for $archive in SHA256SUMS"
actual=$(sha256_file "$tmp/$archive")
[ "$actual" = "$expected" ] || die "SHA-256 mismatch for $archive (expected $expected, got $actual)"

mkdir -p "$tmp/extract" "$INSTALL_DIR"
tar -xzf "$tmp/$archive" -C "$tmp/extract"

for bin in tui-see tui-trial tui-test; do
  [ -f "$tmp/extract/$bin" ] || die "archive missing expected binary: $bin"
  install -m 755 "$tmp/extract/$bin" "$INSTALL_DIR/$bin"
done

printf 'Installed tui-see, tui-trial, tui-test (%s) to %s\n' "$tag" "$INSTALL_DIR" >&2
case ":${PATH:-}:" in
  *":$INSTALL_DIR:"*) ;;
  *) printf 'Note: add %s to your PATH.\n' "$INSTALL_DIR" >&2 ;;
esac
printf 'Next: run `tui-see --mcp` to print your MCP client config.\n' >&2
