# ESP32-C3 Bare-Metal Verification Firmware Suite

Standalone `no_std` Rust (`riscv32imac-unknown-none-elf`) verification firmware suite for `rsemu --soc esp32c3`.

> **Isolation note**: This directory is an independent Cargo workspace (`[workspace]` in `Cargo.toml`) and is intentionally NOT added to the root repository workspace.

## Toolchain & Build

- Target: `riscv32imac-unknown-none-elf` (with `rustc 1.99.1`)
- Linker script: `linker.ld` (IRAM `0x4038_0000` for `.text`/`.rodata`, DRAM `0x3FC8_0000` for `.data`/`.bss`/stack; `VMA == LMA` so `fw_runner` loads ELF32 segments directly)
- Build:
  ```bash
  ./firmware-tests/esp32c3/build.sh
  ```
- Output ELFs: `target/riscv32imac-unknown-none-elf/release/`

## Firmware Inventory

### Pure TRM-Conformant Verification Firmwares (`01`..`08`)

| Binary | Focus |
| --- | --- |
| `01_boot_mem` | RV32IMAC startup, IRAM/DRAM 8/16/32-bit R/W, `.data`/`.bss`, stack frames, recursive call, RV32M mul/div |
| `02_clock_wdt` | `SYSTEM` clock switching (40MHz XTAL ↔ 80MHz/160MHz PLL) & `RTC_CNTL` WDT write-protect (`0x50D8_3AA1`) |
| `02b_clock_xtal` | Switches to 40MHz XTAL (`cpu_hz=40000000` check) |
| `02c_clock_80mhz` | Switches to 80MHz PLL (`cpu_hz=80000000` check) |
| `03_uart` | UART0 polling TX + baud timing, RX echo (`--uart-rx "Hi!"`), and TX interrupt via `WFI` |
| `04_gpio` | `ENABLE_W1TS`/`W1TC`, `OUT_W1TS`/`W1TC` (`--gpio-watch GPIO`), external `IN` (`--gpio-in`) |
| `05_systimer_irq` | Interrupt Matrix src 37 → line 5, direct `mtvec`, `mstatus.MIE`, `mret`, SYSTIMER 16MHz 1ms periodic + `WFI` |
| `05b_systimer_vectored` | Same as `05_systimer_irq` using vectored `mtvec` (`mode = 1`) |
| `06_timg0` | TIMG0 WDT write-protect (`0x50D8_3AA1`) + Timer0 prescaler/latch/alarm IRQ (src 32 → line 6) |
| `07_spi2` | GPSPI2 `CMD.USR` + `MS_DLEN` + `W0`/`W1` loopback (`--spi-loopback SPI2 --spi-xor 0xFF`) + transfer timing |
| `07b_spi2_st7789` | GPSPI2 driving ST7789 display (`--st7789-spi SPI2 --st7789-cs GPIO:4 --st7789-dc GPIO:3`) |
| `08_i2c0_ssd1306` | I2C0 `COMD` sequence (`RSTART`/`WRITE`/`STOP`) driving SSD1306 (`--ssd1306-i2c I2C0`) |

### Diagnostic Probes (`99*`)

> **Workaround note**: These probes pre-read each 4KB MMIO page (at safe non-FIFO offsets in `99h_probe_fast`) solely to bypass the open `MEM_WRITE_UNMAPPED` bug (#1 / #5) so downstream ESP32-C3 IP blocks can be verified end-to-end. They do NOT replace `01`..`08`.

| Binary | Focus |
| --- | --- |
| `99_probe_mapped` | Combined probe for `01`/`02`/`03` (measures UART 115200 10-bit frame timing) |
| `99b_probe_systimer` | Direct-mode SYSTIMER 1ms periodic IRQ + `WFI` (`--run-ms 5` / `6`) |
| `99c_probe_timg0` | Direct-mode TIMG0 1ms periodic IRQ + `WFI` (`--run-ms 5`) |
| `99d_probe_st7789` | ST7789 init + 32×32 RGB565 red pixel fill via `SPI2` + `GPIO:3`/`GPIO:4` |
| `99e_probe_ssd1306` | SSD1306 init + 256-byte GDDRAM write via `I2C0` |
| `99f_probe_systimer_vec` | Vectored-mode (`mtvec = base | 1`) SYSTIMER 1ms periodic IRQ (`--run-ms 5`) |
| `99g_probe_int_pri` | Interrupt Matrix `PRI_5` (`0x128`) = 5 vs `THRESH` (`0x194`) = 4 |
| `99h_probe_fast` | Fast mailbox probe for UART RX `"Hi!"`, TX IRQ, GPIO W1TS/W1TC/IN, `PRI_1`/`PRI_31`, TIMG0 WDT, SPI2 loopback & timing |

## Verification Summary (Commit `1c972bd`)

| Feature | Pure Firmware | Status | Key Evidence | Issues |
| --- | --- | --- | --- | --- |
| 1. RV32IMAC boot, IRAM/DRAM, `.data`/`.bss`, stack/calls | `01_boot_mem` | PARTIAL | Pure ELF stops on first MMIO `sw` (`0x6000_0010`); probe `99_probe_mapped` passes all 7 boot/mem checks | #1, #5, #10 |
| 2. SYSTEM clock switch & RTC_CNTL WDT protect | `02_clock_wdt`, `02b`, `02c` | PARTIAL | Pure `02b` sets `cpu_hz=40000000` before stopping; probe `99_probe_mapped` passes all 8 clock/WDT checks | #1, #5, #10 |
| 3. UART0 TX/RX polling, baud timing & TX IRQ | `03_uart` | FAIL | Pure stops at `0x6000_0010`; probe `99h` passes RX `"Hi!"` & TX IRQ (`mcause=0x80000004`), but `99` measures TX frame at `6554` ticks = `409.6us` (exp `~86.8us`, 4.7× slow) | #1, #5, #8, #9 |
| 4. GPIO `ENABLE`/`OUT` W1TS/W1TC & external `IN` | `04_gpio` | PARTIAL | Pure stops at first UART write; probe `99h` passes W1TS/W1TC/IN and logs `P02=1,P02=0,P04=1,P04=0` (port char `'0'`) | #1, #5, #14 |
| 5. Interrupt Matrix + `mtvec`/`mret` + SYSTIMER + `WFI` | `05_systimer_irq`, `05b` | FAIL | `99g` gets 0 IRQs (`PRI_5` offset off-by-4); `99h` reads `PRI_31=0` (exp `11`); `99f` vectored storms to `19394` IRQs in 5ms; `99b`/`99g` burn `640k` insns in 5ms (no WFI fast-forward); `99b` gets 4 ticks @ 5ms / 5 ticks @ 6ms | #1, #5, #11, #12, #13 |
| 6. TIMG0 alarm IRQ & WDT write-protect | `06_timg0` | PARTIAL | Pure faults `MAP` at `0x403800b8`; probe `99h` passes WDT lock/unlock/relock; `99c` gets 4 ticks in 5ms with `640101` insns (no WFI fast-forward) | #1, #5, #12, #13 |
| 7a. GPSPI2 loopback XOR `0xFF` | `07_spi2` | FAIL | Pure stops at first UART write; probe `99h` gets correct XOR bytes (`0xBBCCDDEE`/`0x99AA`), but 48-bit @ 1MHz takes `6553` ticks = `409.6us` (exp `48us`, 8.5× slow) | #1, #5, #8, #9 |
| 7b. GPSPI2 + ST7789 display | `07b_spi2_st7789` | FAIL | Pure faults `MAP`; probe `99d` prints `ST7789_PROBE_DONE` but `st7789_pixels_written=0`, `st7789_frame_ready=false` due to `'0'` vs `'O'` port mismatch | #1, #5, #14 |
| 8. I2C0 `COMD` + SSD1306 display | `08_i2c0_ssd1306` | PARTIAL | Pure stops at first UART write; probe `99e` passes 3/3 with `i2c_tx_len=283`, `ssd1306_bytes_written=256`, `ssd1306_nonzero_bytes=240`, `ssd1306_frame_ready=true` | #1, #5 |

## GitHub Issues Filed by This Verifier

- https://github.com/huiyang233/rsemu/issues/11 (`[esp32c3/int_matrix] CPU_INT_PRI_1..31 寄存器偏移错位 4 字节且 PRI_31 写入静默丢失`)
- https://github.com/huiyang233/rsemu/issues/12 (`[esp32c3/int_matrix+peripherals] INT_CLR 未调用 lower_irq 且向量中断模式在 5ms 内触发 19394 次中断风暴`)
- https://github.com/huiyang233/rsemu/issues/13 (`[esp32c3/sim+int_matrix] WFI 休眠快进失效（未达阈值挂起中断仍阻止快进，5ms 消耗 640k 指令）`)
- https://github.com/huiyang233/rsemu/issues/14 (`[esp32c3/gpio+st7789] ESP32-C3 GPIO 端口字符 '0' 与 fw_runner 解析的 'O' 不匹配导致 ST7789 渲染 0 像素`)

Cross-referenced pre-existing open issues (not duplicated): #1, #5 (`MEM_WRITE_UNMAPPED`), #8, #9 (frozen `now_ps` in quantum), #10 (`fw_runner --max-insns` masking `Fault`).
