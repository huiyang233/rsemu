# SoC 功能测试清单

> 本文件仅跟踪 **SoC 级别的功能/外设覆盖进度**（`[x]` 已覆盖且通过 / `[ ]` 待补测或被模拟器缺陷阻塞 / `—` 芯片无此硬件）。  
> 缺陷与失败现场统一在 GitHub Issues 跟踪，不在此重复记录。  
> 一键零编译验证（Windows / macOS / Linux）：`python3 firmware-tests/run_tests.py --suite all --verify-hash`（Windows 若无 `python3` 用 `python`）

---

## 1. STM32 SoC 功能覆盖清单

| 功能模块 | 子项 | `stm32f103c8` | `stm32f407vg` | `stm32f411ce` | `stm32g431cb` |
| --- | --- | :---: | :---: | :---: | :---: |
| **启动与内存** | Flash / SRAM 读写与 `.data`/`.bss` | `[x]` | `[x]` | `[x]` | `[x]` |
| | CCMRAM (`0x1000_0000`) | `—` | `[x]` | `—` | `—` |
| | SRAM Bit-Band | `[x]` | `[x]` | `[ ]` | `—` |
| **时钟** | RCC / PLL 配置与虚拟时间对齐 | `[x]` | `[x]` | `[x]` | `[x]` |
| **中断与调度** | NVIC / SysTick / `WFI` 唤醒 | `[x]` | `[x]` | `[x]` | `[x]` |
| | `BASEPRI` 临界区 | `[x]` | `[x]` | `[x]` | `[x]` |
| | Cortex-M4F FPU（指令 + `0xFFFFFFED` 扩展帧） | `—` | `[x]` | `[x]` | `[x]` |
| | RTOS（`SVC`/`PendSV` + FreeRTOS） | `[x]` | `[x]` | `[x]` | `[x]` |
| | Rust 异步（`embassy-stm32`） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **GPIO / EXTI** | 输出 / 输入注入 / 外部边沿 IRQ | `[x]` | `[x]` | `[x]` | `[x]` |
| **UART** | 轮询收发 / RX IRQ | `[x]` | `[x]` | `[x]` | `[x]` |
| | DMA TX | `[x]` | `[x]` | `[x]` | `[x]` |
| | DMA RX（`_ext.elf` 已写，整包受其他缺陷阻塞） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **SPI** | 主机环回（8-bit） | `[x]` | `[x]` | `[x]` | `[x]` |
| | 16-bit / FIFO / DMA（`_ext.elf` 阻塞：DMA 未按 DRQ 门控） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **I2C** | 主机写 | `[x]` | `[x]` | `[x]` | `[x]` |
| | 多字节读（F411 `_ext.elf` 已写） | `[x]` | `[x]` | `[ ]` | `[x]` |
| | Repeated START / NACK 错误处理（`_ext.elf` 已写） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **TIM** | 更新 IRQ（含 APB ≠ 1 时 2×PCLK 倍频） | `[x]` | `[x]` | `[x]` | `[x]` |
| | PWM 输出占空比（`_ext.elf` 已写） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **DMA** | M2M / M2P（含 HT/TC IRQ） | `[x]` | `[x]` | `[x]` | `[x]` |
| | P2M / Circular 循环模式（`_ext.elf` 阻塞：DMA v1 HT 饥饿） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **ADC** | 单次转换与外部值注入 | `[x]` | `[x]` | `[x]` | `[x]` |
| | 连续转换 + DMA（`_ext.elf` 阻塞：DMA 未等 EOC） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **PWR / Flash** | Sleep/Stop 低功耗 + EXTI 唤醒（F407/F411 阻塞：WFI 误唤醒） | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| | Flash 擦写状态机 | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **板级外设** | SSD1306 (I2C) | `[x]` | `[x]` | `[x]` | `[x]` |
| | ST7789 (SPI) | `[x]` | `[x]` | `[ ]` | `[x]` |
| | LED / 按键交互 | `[ ]` | `[ ]` | `[ ]` | `[ ]` |

---

## 2. ESP32 SoC 功能覆盖清单

| 功能模块 | 子项 | `esp32c3` | `esp32c6` | `esp32h2` | `esp32s3` | `esp32c2` / `c5` / `c61` / `p4` / `s31` |
| --- | --- | :---: | :---: | :---: | :---: | :---: |
| **启动与内存** | `esp-hal` 启动 / ROM Stubs（`c2`/`c5`/`c61` 固件已写，`p4` 源码已写） | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| **时钟** | PCR / PMU / SYSCON | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| **中断** | IntMatrix / PLIC_MX / Xtensa IntMatrix | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | CLIC 中断路由（`c5`/`c61` 固件已写，TIMG0 IRQ=0） | `—` | `—` | `—` | `—` | `[ ]` |
| **多核 SMP** | Core 1 动态启动 / `PRID` / 双核调度 | `—` | `—` | `—` | `[x]` | `[ ]` |
| **UART** | 轮询收发（含 RX 注入） | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | RX 中断模式（`ext_periph` 已写） | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **GPIO** | 输出 / 输入注入 | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | GPIO 外部边沿 IRQ（`ext_periph` 已写，C3 pulse 阻塞） | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **SPI** | SPI2 主机环回 | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | SPI DMA | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **I2C** | 主机写 | `[x]` | `[x]` | `[x]` | `[ ]` | `[ ]` |
| | 多字节读（`s3/i2c_read` 已通过；`c3`/`c6`/`h2` 已在 `ext_periph`） | `[ ]` | `[ ]` | `[ ]` | `[x]` | `[ ]` |
| **TIMG** | 定时 IRQ | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | WDT 喂狗 / 超时复位（`ext_periph` 已写） | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **SYSTIMER** | 延时基准 | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| | 周期 Alarm IRQ（`ext_periph` 阻塞：`c6`/`h2`/`s3`） | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **RNG / eFuse** | RNG / eFuse MAC 读取（`c6`/`h2` 阻塞：RNG=0） | `[x]` | `[ ]` | `[ ]` | `[x]` | `[ ]` |
| | eFuse 校准字段 | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |
| **Wi-Fi / 网络** | STA / SoftAP / WPA2 / HTTP (`wifi_xtensa` 9/9 通过) | `[x]` | `[ ]` | `—` | `[ ]` | `[ ]` |
| **ESP-IDF** | Flash Cache + FreeRTOS 启动（`#34`/`#45`） | `[x]` | `[x]` | `[x]` | `[x]` | `[ ]` |
| **板级外设** | SSD1306 (I2C)（`s3` 在 `ext_periph`） | `[x]` | `[x]` | `[x]` | `[ ]` | `[ ]` |
| | ST7789 (SPI)（`c3`/`c6`/`h2`/`s3` 已在 `ext_periph`） | `[ ]` | `[ ]` | `[ ]` | `[ ]` | `[ ]` |

---

## 3. 通用引擎与兼容性清单

- `[x]` `interp` 纯 Rust 解释器后端（`hal-esp32p4` 与 `idf-esp32c3/c6/h2/s3` 已提升为 `active` 并通过）
- ~~`unicorn` 双引擎一致性对拍~~（已弃用，计划移除，不再维护；默认以 `interp` 纯 Rust 解释器为唯一优先后端）
- `[ ]` `wasm32-unknown-unknown` 编译验证（`cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features`）
- `[ ]` GitHub Actions 抗噪声性能基准与防退化门禁（详见 [docs/perf-benchmark-ci-plan.md](../../docs/perf-benchmark-ci-plan.md)）
- `[ ]` 多设备/多芯片联动测试框架（详见 [docs/multi-device-linkage-roadmap.md](../../docs/multi-device-linkage-roadmap.md)：UART 互联、双芯片 Wi-Fi/TCP/UDP、通用 `RfMedium` + nRF24/SX1280）
