#!/usr/bin/env bash
# Installs tapas from a GitHub release, on Linux or macOS.
#
#   bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)"           # latest
#   bash -c "$(curl -fsSL https://tapas.softlol.com/install.sh)" _ 1.3.0   # a version
#
# Environment:
#   TAPAS_INSTALL_DIR  where to put the binary. Defaults to /usr/local/bin when it is writable,
#                      and to ~/.local/bin otherwise.
set -euo pipefail

repo="xjunior/tapas"

fail() {
  echo "install.sh: $*" >&2
  exit 1
}

# Prints the release tag to install, such as v1.3.0. The argument may be "1.3.0" or "v1.3.0".
resolve_tag() {
  local version="${1:-}"
  if [ -n "$version" ]; then
    echo "v${version#v}"
    return
  fi
  local url
  url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${repo}/releases/latest")" ||
    fail "could not look up the latest release"
  echo "${url##*/}"
}

# Prints the Rust target of this machine, such as x86_64-unknown-linux-musl.
detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$arch" in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) fail "unsupported architecture: $arch" ;;
  esac
  case "$os" in
    Linux) echo "${arch}-unknown-linux-musl" ;;
    Darwin) echo "${arch}-apple-darwin" ;;
    *) fail "unsupported system: $os" ;;
  esac
}

# Prints the directory to install into.
install_dir() {
  if [ -n "${TAPAS_INSTALL_DIR:-}" ]; then
    echo "$TAPAS_INSTALL_DIR"
  elif [ -w /usr/local/bin ]; then
    echo /usr/local/bin
  else
    echo "$HOME/.local/bin"
  fi
}

# Checks that the checksum file next to the archive matches it.
verify() {
  local dir="$1" archive="$2"
  if command -v sha256sum >/dev/null; then
    (cd "$dir" && sha256sum -c "${archive}.sha256" >/dev/null)
  else
    (cd "$dir" && shasum -a 256 -c "${archive}.sha256" >/dev/null)
  fi
}

main() {
  [ "$#" -le 1 ] || fail "usage: install.sh [version]"
  command -v curl >/dev/null || fail "curl is required"
  command -v sha256sum >/dev/null || command -v shasum >/dev/null ||
    fail "sha256sum or shasum is required to check the download"

  local tag target name base dest
  tag="$(resolve_tag "${1:-}")"
  target="$(detect_target)"
  name="tapas-${tag}-${target}"
  base="https://github.com/${repo}/releases/download/${tag}"
  dest="$(install_dir)"

  # Global, so the EXIT trap can still read it after main returns.
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT

  echo "Installing tapas ${tag#v} for ${target} into ${dest}"
  curl -fsSL -o "$work/${name}.tar.gz" "${base}/${name}.tar.gz" ||
    fail "could not download ${name}.tar.gz, does release ${tag} exist?"
  curl -fsSL -o "$work/${name}.tar.gz.sha256" "${base}/${name}.tar.gz.sha256" ||
    fail "could not download the checksum for ${name}.tar.gz"
  verify "$work" "${name}.tar.gz" || fail "checksum mismatch for ${name}.tar.gz"

  tar -xzf "$work/${name}.tar.gz" -C "$work" --strip-components=1 "${name}/tapas"
  mkdir -p "$dest"
  install -m 755 "$work/tapas" "$dest/tapas"

  "$dest/tapas" --version
  case ":$PATH:" in
    *":$dest:"*) ;;
    *) echo "Add ${dest} to your PATH to run tapas." ;;
  esac
}

main "$@"
