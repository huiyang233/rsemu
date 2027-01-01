# `hal-esp32c3-net-hw` — ESP32-C3 Wi-Fi Hardware Prerequisite Check (`esp-hal 1.2.3`)

Verifies the ESP32-C3 hardware primitives required by `esp-radio` / Wi-Fi using official
`esp-hal 1.2.3` APIs:

1. `efuse::base_mac_address()` — non-zero unicast factory MAC (`02:00:00:12:34:56` in `esp32c3.json`).
2. `Rng::new()` — non-zero distinct `u32` random words.
3. `TimerGroup::new(peripherals.TIMG0)` + `Instant::now()` — monotonic clock advance.
4. `SoftwareInterrupt` (`FROM_CPU_INTR0`, IRQ 50) — raise, handler delivery, and clear.

## Build

```sh
cd firmware-tests/hal-esp32c3-net-hw
cargo build --release
```

## Run in `rsemu`

```sh
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --bin firmware-tests/hal-esp32c3-net-hw/target/riscv32imc-unknown-none-elf/release/hal-esp32c3-net-hw \
  --backend interp \
  --uart UART0 \
  --max-insns 500000
```

Expected output:
- UART0 prints `HAL_C3_NETHW:MAC=02:00:00:12:34:56:RNG=OK:PASS\n`
- Result word at `0x3FCD_F000` equals `0xCAFE_0123`
