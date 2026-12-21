#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Run before every push of this public repository: nothing private may be in it.
#   tools/leak-scan.sh PATTERNS_FILE
# This wrapper runs the published leak-scan binary of corbet-forge/cidx
# (release leakscan-v0.1.0, fetched by version and checksum, never compiled
# here):
#   https://forge.corbet.ch/corbet-forge/cidx/releases/download/leakscan-v0.1.0/leak-scan-v0.1.0-x86_64-unknown-linux-musl
#   SHA-256 dbb045ecc02de2756d988eef45cf8539c3b568f1fddfb6f2552967b219674225
# The binary knows no private value; every pattern comes from the caller's
# file (kept OUTSIDE this repository), in leakscan syntax: one
# "<kind> <regex>" per line. Exit codes pass through unchanged: 0 clean,
# 1 findings, 2 usage or configuration error.
set -eu
cd "$(dirname "$0")/.."
if [ -z "${1:-}" ]; then
  echo "usage: tools/leak-scan.sh PATTERNS_FILE" >&2
  exit 2
fi
BIN=""
if [ -n "${LEAK_SCAN_BIN:-}" ] && [ -x "${LEAK_SCAN_BIN}" ]; then
  BIN=$LEAK_SCAN_BIN
elif command -v leak-scan >/dev/null 2>&1; then
  BIN=$(command -v leak-scan)
elif [ -x tools/.bin/leak-scan-v0.1.0-x86_64-unknown-linux-musl ]; then
  BIN=tools/.bin/leak-scan-v0.1.0-x86_64-unknown-linux-musl
else
  echo "LEAK-SCAN: leak-scan binary not found (set LEAK_SCAN_BIN, put leak-scan on PATH, or vendor tools/.bin/leak-scan-v0.1.0-x86_64-unknown-linux-musl)" >&2
  exit 2
fi
exec "$BIN" --patterns "$1" .
