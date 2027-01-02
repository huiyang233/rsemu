# rsemu

`rsemu` is a multi-architecture, pure-Rust MCU emulator covering **ARM Cortex-M**, **RISC-V (RV32IMC/IMAC)**, and **Xtensa (LX6/LX7 dual-core SMP)** with pluggable peripherals, a user-space virtual Wi-Fi/TCP-IP stack, and a native GPU-rendered hardware workbench ([Rune](https://github.com/anomalyco/rune)). Core emulator crates are zero-`unsafe` (interpreter path) and `wasm32-unknown-unknown` compatible.

[中文文档](README_zh.md)

## Key Features

- **Multi-architecture CPU backends**
  - Pure-Rust `rsemu-cpu-interp` supporting ARM Cortex-M0+/M3/M4, RISC-V RV32IMC/IMAC, and Xtensa LX6/LX7 (Windowed Register ABI, hardware loops, FPU, level interrupts, `WAITI`, and dual-core SMP via `SimMachine::new_smp`).
  - Optional `rsemu-cpu-unicorn` backend for ARM/RISC-V execution.
- **350+ JSON-driven SoC manifests** (`configs/soc/`)
  - Add or customize chips with JSON + CMSIS SVD files — no Rust code changes required.
  - Representative families: **STM32F1 / F4 / G4**, **ESP32-C3 / C6**, and dual-core **ESP32-S3**.
- **Virtual Wi-Fi & Networking** (`rsemu-net` + `rsemu-ip-esp32`)
  - User-space 802.11 virtual medium powered by `smoltcp` (no host TUN/TAP driver required).
  - Supports **STA** and **SoftAP** modes, **Open** and **WPA2-PSK (CCMP / 4-way EAPOL)**, multiple virtual APs, custom gateway/subnet/DHCP lease IP, static DNS overrides, outbound NAT, inbound TCP port forwarding (`127.0.0.1:host -> MCU:port`), live telemetry, deauth/offline simulation, and PCAP export.
- **Hardware Workbench GUI** (`apps/rsemu-ui`)
  - **SoC** manager: vendor-grouped catalog, JSON editor, schema validation, import/export.
  - **Boards** composer: 2-layer board list and visual 3-column peripheral editor with pin-conflict detection.
  - **Environment**: global virtual Wi-Fi AP list (Open / WPA2-PSK), custom IP/gateway/subnet, NAT, SoftAP, port forwarding, and DNS overrides.
  - **Debug**: live SVD MMIO access heatmap, register view, disassembly with breakpoints, memory hexdump, multi-channel logic analyzer, conditional **Network** debug tab (packet capture, TCP sessions, HTTP probe, PCAP export), and dual-tab **`UART` | `GDB Log`** console with a lightweight non-blocking **GDB RSP server (`127.0.0.1:3333`)** and interactive console commands (`help`, `info reg`, `info break`, `b`, `d`, `c`, `si`, `pause`, `reset`, `x`).
  - Persists preferences (`theme`, `lang`, sidebars, `last_project`, `last_board`, `last_firmware`, and virtual Wi-Fi environment) in `configs/ui_settings.json`.

## Ready-to-Run Boards

| Board Config | SoC | Arch | Default Firmware |
|--------------|-----|------|------------------|
| `configs/boards/stm32f407-devkit.json` | STM32F407 | Cortex-M4 | `hal-stm32f4` |
| `configs/boards/esp32c3-devkit.json` | ESP32-C3 | RV32IMC | `hal-esp32c3` |
| `configs/boards/esp32c3-wifi-net.json` | ESP32-C3 | RV32IMC | `esp32c3-wifi-net` (`sta_http`) |
| `configs/boards/esp32c6-tft-encoder.json` | ESP32-C6 | RV32IMAC | `hal-esp32c6` |
| `configs/boards/esp32s3-devkit.json` | ESP32-S3 | Xtensa LX7×2 | `firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin` |

## Supported Board Peripherals

| Peripheral | Bus | Notes |
|------------|-----|-------|
| SSD1306 | I2C | 128×64 monochrome OLED |
| ST7789 / ILI9341 | SPI + GPIO | Color TFT LCD (e.g. 240×240, 240×320) |
| LED | GPIO | Active-high/low status indicator |
| Push Button | GPIO | Interactive input injection |
| KY-040 Rotary Encoder | GPIO | Quadrature CLK/DT + push switch SW |
| ADC Potentiometer | ADC | Analog input injection (0–4095) |
| UART Console | UART/USART | Bidirectional serial terminal |
| SPI Flash | SPI | External flash storage |
| SPI Loopback | SPI | Configurable XOR loopback slave |
| TMP102 | I2C | Temperature sensor |
| I2C EEPROM | I2C | Shared-bus I2C memory |

## GUI Workbench

```bash
cargo run -p rsemu-ui
```

Open **Boards**, pick `esp32s3-devkit` or `esp32c3-wifi-net`, and click **Debug** → **Run to PASS** (or `▶`) to inspect UART output, live **GDB Log** output, LED/GPIO transitions, and virtual Wi-Fi packets in the **Network** tab. Click the top-right `GDB :3333` badge to jump straight to the **GDB Log** console tab.

## CLI Runner (`fw_runner`)

Run any firmware headless via `rsemu-soc`'s `fw_runner` example:

```bash
# ESP32-S3 Xtensa LX7 demo (UART + GPIO0 LED + 802.11 Probe Req)
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32s3 \
  --fw firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin \
  --uart UART0 \
  --wifi-ap rsemu-wifi \
  --run-ms 5

# ESP32-C3 Wi-Fi STA (WPA2-PSK) with custom gateway/IP and port forwarding
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --fw firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_wpa2 \
  --uart UART0 \
  --wifi-ap rsemu-wpa2 \
  --wifi-pass secretpass \
  --wifi-gw 192.168.77.1 \
  --wifi-ip 192.168.77.50 \
  --net-fwd 18080:80 \
  --run-ms 50
```

Common flags: `--soc`, `--fw` / `--bin`, `--backend`, `--load-addr`, `--run-ms`, `--max-insns`, `--uart`, `--uart-rx`, `--spi-loopback`, `--st7789-spi`, `--ssd1306-i2c`, `--gpio-watch`, `--gpio-in`, `--adc-in`, `--dump-mem`, `--wifi-ap`, `--wifi-pass`, `--wifi-gw`, `--wifi-ip`, `--wifi-join-ap`, `--net-fwd`.

To regenerate the ESP32-S3 demo binary:

```bash
python3 firmware-tests/esp32/esp32s3/gen_demo_bin.py
```

## Workspace Layout

```
crates/rsemu-core          — Core traits, memory/address space, scheduler, SMP SimMachine, WifiMedium
crates/rsemu-cpu-interp    — Pure-Rust interpreters (ARM Cortex-M, RISC-V RV32, Xtensa LX6/LX7)
crates/rsemu-cpu-unicorn   — Optional Unicorn CPU backend
crates/rsemu-ip-stm32      — STM32F1 / F4 / G4 peripheral IP models
crates/rsemu-ip-esp32      — ESP32-C3 / C6 / S3 peripheral IP models (Wi-Fi MAC, RNG, ROM stubs, dual-core INTC)
crates/rsemu-net           — Virtual 802.11 AP/STA, WPA2-PSK/CCMP, smoltcp NAT/DHCP/DNS, PCAP, telemetry
crates/rsemu-peripherals   — Board-level devices (SSD1306, ST7789, ILI9341, etc.)
crates/rsemu-svd           — CMSIS SVD register description parser
crates/rsemu-soc           — JSON SoC schema/builder & fw_runner CLI example
apps/rsemu-ui              — Rune GPU hardware workbench (SoC / Boards / Env / Debug / Network / GDB :3333)
configs/soc/               — 350 SoC JSON manifests (STM32 & ESP32 families)
configs/boards/            — Ready-to-run board configs
configs/svd/               — Core CMSIS SVD files
firmware-tests/            — Bare-metal & HAL test firmware suites (STM32, ESP32-C3/C6/S3, Wi-Fi)
```

## Build & Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features
cargo check --target wasm32-unknown-unknown -p rsemu-net --no-default-features
```

## License

MIT
