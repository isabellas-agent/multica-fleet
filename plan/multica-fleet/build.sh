#!/usr/bin/env bash
# Compiles the plan to multica-fleet-plan.pdf (typst from nixpkgs; packages fletcher and chronos are fetched on first use).
set -euo pipefail
cd "$(dirname "$0")"
nix shell nixpkgs#typst -c typst compile main.typ multica-fleet-plan.pdf
