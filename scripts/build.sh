#!/usr/bin/env bash
# ==========================================
# AEGIS COGNITIVE RUNTIME PLATFORM
# PROPRIETARY AND CONFIDENTIAL
# Copyright (c) 2024-2026 Wahyu Nur Iman.
# All rights reserved.
# ==========================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKSPACE_ROOT="$(dirname "$SCRIPT_DIR")"

echo "=========================================="
echo "  CatalystOS Deterministic Build System   "
echo "=========================================="

# 1. Build Userland Programs
echo "[1/3] Building Userland Programs (hello, sh, sessiond, displayd, inputd, demo_app, cpkg)..."
USERLAND_PROJECTS=("hello" "sh" "sessiond" "displayd" "inputd" "demo_app" "cpkg" "objectd" "workspaced" "clipboardd" "terminal" "antigravity" "chrome")
for proj in "${USERLAND_PROJECTS[@]}"; do
    echo "  -> Building userland/$proj..."
    cd "$WORKSPACE_ROOT/userland/$proj"
    cargo build --target x86_64-unknown-none
done

# 2. Build Microkernel
echo "[2/3] Building Catalyst Microkernel..."
cd "$WORKSPACE_ROOT"
cargo build -p catalyst-kernel --target "$WORKSPACE_ROOT/x86_64-catalyst.json"

# 3. Create Bootable Disk Image
echo "[3/3] Generating Bootable BIOS Disk Image..."
kernel="$WORKSPACE_ROOT/target/x86_64-catalyst/debug/catalyst-kernel"
test -s "$kernel"
# mkimage uses the host standard library, never the bare-metal workspace config.
host="$(rustc -vV | sed -n 's/^host: //p')"
test -n "$host"
scratch="$(mktemp -d)"
trap 'rmdir "$scratch"' EXIT
cd "$scratch"
cargo run --target "$host" --manifest-path "$WORKSPACE_ROOT/tools/mkimage/Cargo.toml" --target-dir "$WORKSPACE_ROOT/tools/mkimage/target" -- "$kernel"
test -s "$kernel.img"

echo ">>> CatalystOS Build Complete: target/x86_64-catalyst/debug/catalyst-kernel.img"
