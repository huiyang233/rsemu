#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"
cargo build --release --target riscv32imac-unknown-none-elf

OUT_DIR="target/riscv32imac-unknown-none-elf/release"
echo "Built ESP32-C3 verification ELFs in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"/0* | grep -v '\.d$' || true
