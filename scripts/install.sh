#!/bin/sh
# Copyright (C) 2026 The soramux Authors
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# POSIX single-binary installer for `soramux` + `soramuxd` (with embedded Web UI, ADR 0021).

set -eu

REPO="${SORAMUX_GITHUB_REPO:-keiko233/soramux}"
VERSION="${SORAMUX_VERSION:-latest}"
INSTALL_DIR="${SORAMUX_INSTALL_DIR:-$HOME/.local/bin}"

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux) os_part="unknown-linux-gnu" ;;
    Darwin) os_part="apple-darwin" ;;
    *)
      printf 'Unsupported OS: %s\n' "$os" >&2
      exit 1
      ;;
  esac
  case "$arch" in
    x86_64 | amd64) arch_part="x86_64" ;;
    aarch64 | arm64) arch_part="aarch64" ;;
    *)
      printf 'Unsupported architecture: %s\n' "$arch" >&2
      exit 1
      ;;
  esac
  printf '%s-%s' "$arch_part" "$os_part"
}

verify_sha256() {
  archive_file="$1"
  sums_file="$2"
  expected="$(grep " $(basename "$archive_file")\$" "$sums_file" | awk '{print $1}')"
  if [ -z "$expected" ]; then
    printf 'Missing checksum entry for %s\n' "$archive_file" >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_file" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_file" | awk '{print $1}')"
  else
    printf 'Neither sha256sum nor shasum found; refusing unverified install.\n' >&2
    exit 1
  fi
  if [ "$actual" != "$expected" ]; then
    printf 'SHA-256 mismatch: expected %s, got %s\n' "$expected" "$actual" >&2
    exit 1
  fi
}

main() {
  target="$(detect_target)"
  tmp_dir="$(mktemp -d)"
  trap 'rm -rf "$tmp_dir"' EXIT INT TERM

  if [ "$VERSION" = "latest" ]; then
    tag="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  else
    tag="$VERSION"
  fi
  if [ -z "$tag" ]; then
    printf 'Unable to resolve release tag for %s\n' "$REPO" >&2
    exit 1
  fi

  archive="soramux-${tag}-${target}.tar.gz"
  base_url="https://github.com/${REPO}/releases/download/${tag}"
  curl -fsSL "${base_url}/${archive}" -o "${tmp_dir}/${archive}"
  curl -fsSL "${base_url}/SHA256SUMS" -o "${tmp_dir}/SHA256SUMS"
  verify_sha256 "${tmp_dir}/${archive}" "${tmp_dir}/SHA256SUMS"

  tar -xzf "${tmp_dir}/${archive}" -C "$tmp_dir"
  mkdir -p "$INSTALL_DIR"
  install -m 0755 "${tmp_dir}/soramux-${tag}-${target}/soramux" "${INSTALL_DIR}/soramux"
  install -m 0755 "${tmp_dir}/soramux-${tag}-${target}/soramuxd" "${INSTALL_DIR}/soramuxd"
  printf 'Installed soramux and soramuxd (%s) to %s\n' "$tag" "$INSTALL_DIR"
}

main "$@"
