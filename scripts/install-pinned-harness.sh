#!/usr/bin/env bash
# Installs the exact Harness this checkout pins, plus its replay model, into an
# isolated prefix for the contract and terminal suites (default: target/pinned).
set -euo pipefail
cd "$(dirname "$0")/.."

prefix="${1:-target/pinned}"
mkdir -p "$prefix"
version=$(jq -r .harness_version distribution/compatibility.json)
npm install --prefix "$prefix" --save-exact --no-audit --no-fund \
  "@deepseek-ai/dsh@$version" "@deepseek-ai/dsh-llm-replay@$version"
npm dedupe --prefix "$prefix" --no-audit --no-fund
