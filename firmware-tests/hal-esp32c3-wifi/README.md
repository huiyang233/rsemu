# hal-esp32c3-wifi (M1 Probe Firmware)

Minimal `esp-hal 1.2.3` + `esp-alloc 0.11.0` + `esp-rtos 0.4.0` + `esp-radio 1.0.0-beta.1` probe firmware for ESP32-C3 Wi-Fi bring-up (Milestone M1).

## Build

```bash
cd firmware-tests/hal-esp32c3-wifi
cargo build --release
```

## Run in `rsemu`

```bash
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --bin firmware-tests/hal-esp32c3-wifi/target/riscv32imc-unknown-none-elf/release/hal-esp32c3-wifi \
  --backend interp \
  --uart UART0 \
  --wifi-ap rsemu-wifi \
  --max-insns 2000000
```

## M1 Bring-Up Notes

- Toolchain & versions (Rust 1.99.1 compatible):
  - `esp-hal = "1.2.3"`, `esp-alloc = "0.11.0"`, `esp-rtos = "0.4.0"`, `esp-radio = "1.0.0-beta.1"`
  - `configs/soc/esp32c3.json` is now synced with `configs/soc/esp32/esp32c3.json`, and `fw_runner` resolves family subdirs first, so `--soc esp32c3` works directly.
- Verified progress with `--backend interp --uart UART0 --wifi-ap rsemu-wifi --max-insns 2000000`:
  - `WIFI_M1:INIT` ✅
  - `WIFI_M1:RTOS_OK` ✅ (`esp_alloc` 64 KB heap + `TIMG0` + `FROM_CPU_INTR0` IRQ 50 spin-wait in `SoftwareInterrupt<0>::raise` passed!)
  - Enters `esp_radio::wifi::WifiController::new()` -> `esp_wifi_init_internal()` (`0x4201aaf4`) -> `wdev_funcs_init()` (`0x42017c10`).
  - ELF scan shows closed-source `esp-radio` calls **167 ESP32-C3 Mask ROM functions** (e.g. `esp_pp_rom_version_get`, `ppTxPkt`, `lmacRxDone`, `rom_phy_*`, `libgcc` soft-float).
  - External Mask ROM loading is supported via `fw_runner --rom <esp32c3_rom.bin>` (loads directly into `IROM_MASK` and bypasses synthetic `rom_stubs`), alongside WDEV compatibility aliases (`REG_WDEV_SYS_TIME` + `0x098..0x0A0`/`0xC44..0xC4C`) and 7 added RV32I/C ROM stubs.
- For immediate end-to-end Wi-Fi STA + SoftAP + user-space NAT + `--net-fwd` testing without a Mask ROM dump, see `firmware-tests/esp32c3-wifi-net/` (`sta_http` and `softap_http`).
