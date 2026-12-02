#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# The pinned build helper verifies its compiler download and builds both architectures.
# Override COSMO_HOME to reuse a toolchain cache across projects.
export COSMO_HOME="${COSMO_HOME:-$PWD/work/cosmo}"
# Use the official release asset for the compiler pinned by cosmo-build 10.0.0.
# The helper checks its SHA-256 regardless of the download location.
export COSMO_COSMOCC_URL="${COSMO_COSMOCC_URL:-https://github.com/jart/cosmopolitan/releases/download/4.0.2/cosmocc-4.0.2.zip}"
# The nested compiler reads COSMO_RUSTFLAGS, not the host's encoded flags.
# Its pinned parser splits on whitespace, so an unrepresentable prefix fails
# before a build can silently embed a developer's source or dependency paths.
for remap_pair in "$HOME=/user" "${CARGO_HOME:-$HOME/.cargo}=/cargo" "${RUSTUP_HOME:-$HOME/.rustup}=/rustup" "$PWD=/boxen" "$COSMO_HOME=/cosmo"; do
  case "$remap_pair" in
    *[[:space:]]*) printf '%s\n' 'Portable path remapping cannot encode whitespace in source/cache roots with the pinned build helper.' >&2; exit 1 ;;
  esac
  COSMO_RUSTFLAGS="${COSMO_RUSTFLAGS:-} --remap-path-prefix=$remap_pair"
done
export COSMO_RUSTFLAGS
cargo build --locked --release --features ape
test -s target/cosmo/release/boxen.com
printf '%s\n' 'Built target/cosmo/release/boxen.com'
