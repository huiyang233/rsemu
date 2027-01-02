# `hal-esp32h2` — ESP32-H2 Verification Firmware (`esp-hal 1.2.3`)

Standalone `no_std` Rust (`riscv32imac-unknown-none-elf`) verification crate for `rsemu --soc esp32h2` (96 MHz CPU, 32 MHz XTAL, `PLIC_MX` + `PCR`/`PMU`).

## Binaries

- `hal-esp32h2`: GPIO8 output + GPIO3 input, UART0 TX/RX (`"OK"`), SPI2 loopback (XOR `0xFF`), I2C0 write (SSD1306 `@ 0x3C`), `Instant` + `Delay` 2 ms timing check. Result mailbox at `0x4084_0000` (`0xCAFE_00B2` on PASS).
- `irq_timer`: `Instant` + `Delay` 2 ms timing check + `TIMG0` periodic 1 ms alarm IRQ via `PLIC_MX` + `wfi` wake. Result mailbox at `0x4084_0000` (`0xCAFE_B202` on PASS).

## Build

```powershell
cd firmware-tests\hal-esp32h2
cargo build --release
```

## Run in `rsemu`

```powershell
target\release\examples\fw_runner.exe `
  --soc esp32h2 `
  --bin firmware-tests\hal-esp32h2\target\riscv32imac-unknown-none-elf\release\hal-esp32h2 `
  --backend interp `
  --uart UART0 --uart-rx OK `
  --gpio-watch GPIO --gpio-in GPIO:3:1 `
  --spi-loopback SPI2 --spi-xor 0xFF `
  --ssd1306-i2c I2C0 `
  --max-insns 2000000 `
  --dump-mem 0x40840000:8
```
