# `hal-esp32s3` — Dual-Core ESP32-S3 SMP Smoke Test (`esp-hal 1.2.3`)

Official `esp-hal 1.2.3` dual-core smoke firmware for ESP32-S3 using `CpuControl`, `Stack`,
an atomic `AtomicU32` counter incremented 500× on each core, and `UART0` output.

> **Note:** On hosts without the Espressif Xtensa Rust fork (`espup`), this crate is source-only
> because `xtensa-esp32s3-none-elf` is not distributed with standard `rustup`. On this repo,
> dual-core Xtensa LX7 SMP behavior is continuously tested via
> `cargo test -p rsemu-soc --test esp32s3_smp`.

## Prerequisites (Xtensa Toolchain)

```sh
cargo install espup
espup install --targets esp32s3
# Source the generated environment script (typically $HOME/export-esp.sh)
. "$HOME/export-esp.sh"
```

## Build

```sh
cd firmware-tests/hal-esp32s3
cargo +esp build --release
```

## Run in `rsemu`

If running a binary that exposes an explicit Core 1 entry symbol:

```sh
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32s3 \
  --bin firmware-tests/hal-esp32s3/target/xtensa-esp32s3-none-elf/release/hal-esp32s3 \
  --smp-core1-entry <CORE1_ENTRY_ADDR> \
  --backend interp \
  --uart UART0 \
  --max-insns 2000000
```

Expected output:
- UART0 prints `HAL_S3_SMP:PASS\n`
- Result word at `0x3FCF_F000` equals `0xCAFE_53DC`
