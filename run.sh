#!/usr/bin/env bash
# Start Corral with its data in this folder; with cargo around, build it again when the sources changed.
set -e
cd "$(dirname "$(readlink -f "$0")")"
bin=target/release/corral
if command -v cargo > /dev/null; then
  if [ ! -x "$bin" ] || [ -n "$(find src Cargo.toml Cargo.lock CHANGELOG.md CHANGELOG.it.md -newer "$bin" 2> /dev/null | head -n 1)" ]; then
    cargo build --release --locked
  fi
elif [ ! -x "$bin" ]; then
  # the language Corral would pick (see src/lang.rs)
  case "${CORRAL_LANG:-${LC_ALL:-${LC_MESSAGES:-$LANG}}}" in
    it*) echo "per compilare Corral serve Rust: installalo da https://rustup.rs e rilancia ./run.sh" >&2 ;;
    *) echo "building Corral needs Rust: install it from https://rustup.rs and run ./run.sh again" >&2 ;;
  esac
  exit 1
fi
CORRAL_HOME="${CORRAL_HOME:-$PWD}" exec "$bin" "$@"
