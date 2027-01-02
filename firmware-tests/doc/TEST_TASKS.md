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

---

## 3. 通用引擎、板级外设与 CI 门禁清单

> 板级外设（SSD1306 / ST7789 / LED / 按键等）与具体 MCU 芯片解耦，各芯片只要片上 SPI/I2C/GPIO 通过即可通用支持，无需按每颗芯片重复列项，此处仅按外设维度做一次通用端到端验证。

- `[x]` `interp` 纯 Rust 解释器后端（`hal-esp32p4` 与 `idf-esp32c3/c6/h2/s3` 已提升为 `active` 并通过）
- ~~`unicorn` 双引擎一致性对拍~~（已弃用，计划移除，不再维护；默认以 `interp` 纯 Rust 解释器为唯一优先后端）
- `[x]` 板级外设通用验证：`SSD1306` (I2C) 与 `ST7789` (SPI)（已在 STM32 / ESP32 代表芯片上通过）
- `[ ]` 板级外设通用验证：LED / 按键交互（任选 1 颗代表芯片验证即可）
- `[x]` `wasm32-unknown-unknown` 编译验证（`cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features`）
- `[ ]` GitHub Actions 抗噪声性能基准与防退化门禁（详见 `docs/perf-benchmark-ci-plan.md`）
- `[ ]` GitHub Actions 常规 CI（`fmt` / `clippy` / `cargo test` / `wasm32` / 零工具链固件回归）

---

## 4. 多设备 / 多芯片联动固件测试清单

> 本节仅跟踪**真实编译固件的端到端多板卡联动测试**（通过 `fw_runner --topology <file.json>` 与 `run_tests.py` 执行；引擎/外设开发任务见开发规划文档）。  
> 验证子代理发现模拟器与硬件行为不符时，严禁私自修改模拟器代码，须按 `agent.md` §6.2 提 GitHub Issue。

| 联动类别 | 测试用例 / 拓扑场景 | 芯片组合示例 | 状态 |
| --- | --- | --- | :---: |
| **测试框架** | `run_tests.py` 支持 `--topology` 多节点清单调度与哈希校验 | 通用 | `[ ]` |
| **有线串口** | 双机双向 UART 帧交互（请求/应答/CRC 校验、波特率延迟、丢包重传） | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **有线 GPIO** | 跨板 GPIO 输出触发对端 EXTI 外部边沿中断唤醒 `WFI` | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **Wi-Fi LAN** | 双机连入同一 `wifi_lan` 虚拟 AP，DHCP 分配独立 IP 并完成真实 **TCP** 双向收发 | `esp32c3` ↔ `esp32c3` | `[ ]` |
| **Wi-Fi LAN** | 双机经 `wifi_lan` 完成真实 **UDP** 单播与局域网广播互发 | `esp32c3` ↔ `esp32c3` | `[ ]` |
| **Wi-Fi LAN** | 开启 WPA2-PSK 加密的双机 `wifi_lan` TCP/UDP 通信 | `esp32c3` ↔ `esp32c3` | `[ ]` |
| **Wi-Fi 直连** | 经 `wifi_air` 实现 MCU SoftAP ↔ MCU STA 直连通信 / ESP-NOW 广播 | `esp32c3` ↔ `esp32c3` | `[ ]` |
| **SPI 射频 (nRF24)** | 双机真实 SPI 驱动操作 `nrf24l01` 经 `RfMedium` 双向收发 + `IRQ` 中断触发 | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **SPI 射频 (nRF24 ESB)** | Enhanced ShockBurst 硬件自动 ACK（含 `W_ACK_PAYLOAD`）、断连自动重传 `ARC`/`OBSERVE_TX` 与 `MAX_RT` 中断 | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **RF 物理层进阶** | `RfMedium` 同频碰撞丢包、邻频隔离、3D 距离 FSPL RSSI / `RPD` 阈值超距丢包与抓包 JSON 导出 | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **SPI 射频 (SX1262)** | 双机 Sub-GHz LoRa（915MHz）经 `RfMedium` 双向收发 + `DIO1` 中断 | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **SPI 射频 (SX1280)** | 双机 2.4GHz FLRC/LoRa（ELRS 风格）经 `RfMedium` 高频双向收发 + `DIO1` | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **串口透传电台** | 经 `transparent_uart`（SiK / MAVLink 或 CRSF 帧）双机无线透传与 NetID 隔离 | `stm32f407vg` ↔ `esp32c3` | `[ ]` |
| **CAN 总线** | 多节点 DroneCAN 广播联调（待片上 STM32 bxCAN / ESP32 TWAI 建模完成后解锁） | `stm32f407vg` ↔ `stm32g431cb` | `[ ]` |
