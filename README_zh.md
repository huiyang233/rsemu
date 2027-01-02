# rsemu

`rsemu` 是一个纯 Rust 多架构 MCU 仿真器，支持 **ARM Cortex-M**、**RISC-V（RV32IMC/IMAC）** 和 **Xtensa（LX6/LX7 双核 SMP）**，提供可插拔板级外设、用户态虚拟 Wi-Fi/TCP-IP 协议栈以及基于 [Rune](https://github.com/anomalyco/rune) 的 GPU 硬件调试工作台。核心仿真 crate（解释器路径）零 `unsafe` 且兼容 `wasm32-unknown-unknown`。

[English](README.md)

## 核心特性

- **多架构 CPU 后端**
  - 纯 Rust `rsemu-cpu-interp`：支持 ARM Cortex-M0+/M3/M4、RISC-V RV32IMC/IMAC 以及 Xtensa LX6/LX7（Windowed Register ABI、硬件循环、FPU、多级中断、`WAITI` 及基于 `SimMachine::new_smp` 的双核 SMP）。
  - 可选 `rsemu-cpu-unicorn` 后端（ARM/RISC-V）。
- **350+ JSON 驱动的 SoC 配置**（`configs/soc/`）
  - 新增或修改芯片只需添加 JSON + CMSIS SVD 文件，无需修改 Rust 代码。
  - 覆盖 **STM32F1 / F4 / G4**、**ESP32-C3 / C6** 以及双核 **ESP32-S3**。
- **虚拟 Wi-Fi 与网络栈**（`rsemu-net` + `rsemu-ip-esp32`）
  - 基于 `smoltcp` 的用户态 802.11 虚拟无线介质（无需本机虚拟网卡/TUN 驱动）。
  - 支持 **STA** / **SoftAP** 模式、**Open** 与 **WPA2-PSK（CCMP / 四次 EAPOL 握手）**、多虚拟热点、自定义网关/子网/分配 IP、静态 DNS、出站 NAT、入站 TCP 端口转发（`127.0.0.1:host -> MCU:port`）、实时遥测、Deauth/模拟断网以及 PCAP 导出。
- **硬件调试工作台 GUI**（`apps/rsemu-ui`）
  - **SoC**：按厂商分组的芯片目录、JSON 编辑器、Schema 校验与导入导出。
  - **板子**：两层结构（板子列表 + 三栏可视化编辑器），带引脚冲突检测。
  - **环境**：全局虚拟 Wi-Fi 热点管理（Open / WPA2-PSK）、自定义 IP/网关/子网、NAT、SoftAP、端口转发与 DNS 记录。
  - **调试**：SVD MMIO 访问热力图、寄存器视图、反汇编与断点、内存十六进制视图、多通道逻辑分析仪、支持网络芯片时自动显示的 **网络** 调试页（抓包、TCP 会话、HTTP 探测、PCAP 导出），以及 **`串口 UART` | `GDB 日志`** 双 Tab 终端（内置非阻塞 **GDB RSP 服务 `127.0.0.1:3333`** 及交互命令 `help`、`info reg`、`info break`、`b`、`d`、`c`、`si`、`pause`、`reset`、`x`）。
  - 自动持久化主题、语言、侧边栏、`last_project`、`last_board`、`last_firmware` 及全局虚拟 Wi-Fi 环境到 `configs/ui_settings.json`。

## 开箱即用的板子配置

| 板子配置 | SoC | 架构 | 默认固件 |
|----------|-----|------|----------|
| `configs/boards/stm32f407-devkit.json` | STM32F407 | Cortex-M4 | `hal-stm32f4` |
| `configs/boards/esp32c3-devkit.json` | ESP32-C3 | RV32IMC | `hal-esp32c3` |
| `configs/boards/esp32c3-wifi-net.json` | ESP32-C3 | RV32IMC | `esp32c3-wifi-net`（`sta_http`） |
| `configs/boards/esp32c6-tft-encoder.json` | ESP32-C6 | RV32IMAC | `hal-esp32c6` |
| `configs/boards/esp32s3-devkit.json` | ESP32-S3 | Xtensa LX7×2 | `firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin` |

## 支持的板级外设

| 外设 | 总线 | 说明 |
|------|------|------|
| SSD1306 | I2C | 128×64 单色 OLED 显示屏 |
| ST7789 / ILI9341 | SPI + GPIO | 彩色 TFT LCD（如 240×240、240×320） |
| LED | GPIO | 高/低电平有效指示灯 |
| 按键 Button | GPIO | 交互式 GPIO 输入注入 |
| KY-040 旋转编码器 | GPIO | 正交 CLK/DT + 按压开关 SW |
| ADC 电位器 | ADC | 模拟量输入注入（0–4095） |
| UART 串口终端 | UART/USART | 双向串口收发终端 |
| SPI Flash | SPI | 外部 Flash 存储器 |
| SPI 回环从机 | SPI | 可配置 XOR 掩码的回环设备 |
| TMP102 | I2C | 温度传感器 |
| I2C EEPROM | I2C | 支持共享 I2C 总线的存储器 |

## 运行 GUI 工作台

```bash
cargo run -p rsemu-ui
```

进入 **板子** 页面选择 `esp32s3-devkit` 或 `esp32c3-wifi-net`，点击 **调试** → **跑至 PASS**（或 `▶`），即可查看串口输出、**GDB 日志**、LED/GPIO 状态和 **网络** 页抓包。点击右上角 `GDB :3333` 徽章可直达 **GDB 日志** Tab。

## 命令行运行（`fw_runner`）

通过 `rsemu-soc` 的 `fw_runner` 示例无界面运行固件：

```bash
# ESP32-S3 Xtensa LX7 演示固件（UART + GPIO0 LED + 802.11 Probe Req）
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32s3 \
  --fw firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin \
  --uart UART0 \
  --wifi-ap rsemu-wifi \
  --run-ms 5

# ESP32-C3 Wi-Fi STA（WPA2-PSK），自定义网关/IP 与端口转发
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

常用参数：`--soc`、`--fw` / `--bin`、`--backend`、`--load-addr`、`--run-ms`、`--max-insns`、`--uart`、`--uart-rx`、`--spi-loopback`、`--st7789-spi`、`--ssd1306-i2c`、`--gpio-watch`、`--gpio-in`、`--adc-in`、`--dump-mem`、`--wifi-ap`、`--wifi-pass`、`--wifi-gw`、`--wifi-ip`、`--wifi-join-ap`、`--net-fwd`。

重新生成 ESP32-S3 演示固件：

```bash
python3 firmware-tests/esp32/esp32s3/gen_demo_bin.py
```

## 工作区结构

```
crates/rsemu-core          — 核心 trait、地址空间、调度器、双核 SMP SimMachine、WifiMedium
crates/rsemu-cpu-interp    — 纯 Rust 解释器（ARM Cortex-M、RISC-V RV32、Xtensa LX6/LX7）
crates/rsemu-cpu-unicorn   — 可选 Unicorn CPU 后端
crates/rsemu-ip-stm32      — STM32F1 / F4 / G4 外设 IP 模型
crates/rsemu-ip-esp32      — ESP32-C3 / C6 / S3 外设 IP 模型（Wi-Fi MAC、RNG、ROM stub、双核 INTC）
crates/rsemu-net           — 虚拟 802.11 AP/STA、WPA2-PSK/CCMP、smoltcp NAT/DHCP/DNS、PCAP、遥测
crates/rsemu-peripherals   — 板级外设（SSD1306、ST7789、ILI9341 等）
crates/rsemu-svd           — CMSIS SVD 寄存器描述解析器
crates/rsemu-soc           — JSON SoC Schema/Builder 与 fw_runner CLI 示例
apps/rsemu-ui              — Rune GPU 硬件工作台（SoC / 板子 / 环境 / 调试 / 网络 / GDB :3333）
configs/soc/               — 350 个 SoC JSON 配置（STM32 与 ESP32 系列）
configs/boards/            — 开箱即用的板子配置
configs/svd/               — 核心 CMSIS SVD 文件
firmware-tests/            — 裸机与 HAL 测试固件（STM32、ESP32-C3/C6/S3、Wi-Fi）
```

## 构建与校验

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features
cargo check --target wasm32-unknown-unknown -p rsemu-net --no-default-features
```

## 许可证

MIT
