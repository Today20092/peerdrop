#!/bin/sh
# Installs the `peerdrop` command from the newest release, on Linux and macOS:
#
#     curl -fsSL https://github.com/Today20092/peerdrop/releases/latest/download/install.sh | sh
#
# PEERDROP_INSTALL_DIR: where to put it, instead of ~/.local/bin
# PEERDROP_VERSION: another version, such as 0.1.0
# PEERDROP_FROM: a folder of archives as a URL, for tests; needs PEERDROP_VERSION
set -eu

# In a function, so that half a download runs nothing.
main() {
  repo=https://github.com/Today20092/peerdrop
  into=${PEERDROP_INSTALL_DIR:-$HOME/.local/bin}

  case "$(uname -s) $(uname -m)" in
    "Linux x86_64") system=x86_64-unknown-linux-gnu ;;
    "Linux aarch64" | "Linux arm64") system=aarch64-unknown-linux-gnu ;;
    "Darwin arm64") system=aarch64-apple-darwin ;;
    "Darwin x86_64") system=x86_64-apple-darwin ;;
    *)
      tag=${PEERDROP_VERSION:+v$PEERDROP_VERSION}
      stop "there is no archive for $(uname -s) $(uname -m). Use a tag from $repo/releases and build with Rust and a C compiler: cargo install --locked --git $repo --tag ${tag:-TAG} peerdrop-cli"
      ;;
  esac

  version=${PEERDROP_VERSION:-}
  if [ -z "$version" ]; then
    newest=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
    version=${newest##*/v}
  fi
  name=peerdrop-$version-$system
  from=${PEERDROP_FROM:-$repo/releases/download/v$version}

  room=$(mktemp -d)
  trap 'rm -rf "$room"' EXIT
  cd "$room"
  curl -fsSL -o "$name.tar.gz" "$from/$name.tar.gz"
  curl -fsSL -o "$name.tar.gz.sha256" "$from/$name.tar.gz.sha256"
  if command -v sha256sum >/dev/null; then
    sha256sum -c "$name.tar.gz.sha256" >/dev/null
  else
    shasum -a 256 -c "$name.tar.gz.sha256" >/dev/null
  fi || stop "the archive does not match its checksum"
  tar -xzf "$name.tar.gz"
  "$name/peerdrop" --version >/dev/null ||
    stop "the program does not run here. On Linux it needs glibc 2.35 or later. Build it with Rust and a C compiler: cargo install --locked --git $repo --tag v$version peerdrop-cli"

  mkdir -p "$into"
  # A new file under the name, as a running program cannot be written over.
  cp "$name/peerdrop" "$into/.peerdrop-new"
  mv -f "$into/.peerdrop-new" "$into/peerdrop"
  echo "Installed peerdrop $version: $into/peerdrop"
  case ":$PATH:" in
    *":$into:"*) ;;
    *) echo "That folder is not on your PATH. For this shell: export PATH=\"$into:\$PATH\"" ;;
  esac
}

stop() {
  echo "install.sh: $1" >&2
  exit 1
}

main
