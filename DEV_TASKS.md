# rsemu 开发功能总清单（DEV_TASKS）

> 本文件是 `rsemu` **全局开发功能总进度表**（`[x]` 已实现并通过 Rust 单元/集成测试 / `[ ]` 待开发）。  
> - **职责分离**：本文件仅跟踪**模拟器引擎、外设、网络、工具链与 UI 的功能开发**；真实固件的端到端测试清单统一维护在 [firmware-tests/doc/TEST_TASKS.md](firmware-tests/doc/TEST_TASKS.md)；缺陷统一在 GitHub Issues 跟踪。  
> - **提交门禁**：任何开发项标记 `[x]` 前须通过 `cargo fmt --all -- --check`、`cargo clippy`、`cargo test` 与 `wasm32-unknown-unknown` 编译检查（详见 [agent.md](agent.md)）。

---

## 1. 核心引擎与 CPU 后端（`rsemu-core` / `rsemu-cpu-interp`）

- `[x]` 微内核运行时：`VirtualClock`、`EventScheduler`、`AddressSpace`（含 Alias / BitBand / DMA）、`RealTimePacer`
- `[x]` `SimMachine` 单核与确定性双核 SMP 运行时（`new_smp` + `SharedFastMem`）
- `[x]` `MultiMachine` 多板卡确定性时间片协调器与 `LinkMedium` 通用介质 Trait（含全网 WFI 联合快进）
- `[x]` `rsemu-cpu-interp` 纯 Rust 零 `unsafe` 解释器：ARM Cortex-M（Thumb / Thumb-2 / M4F FPU）
- `[x]` `rsemu-cpu-interp` 纯 Rust 零 `unsafe` 解释器：RISC-V RV32IMAC（含 CLIC / PLIC / IntMatrix 适配）
- `[x]` `rsemu-cpu-interp` 纯 Rust 零 `unsafe` 解释器：Xtensa LX6/LX7（Windowed ABI、Zero-Overhead Loop、双核 SMP）
- `[ ]` 移除已弃用的 `rsemu-cpu-unicorn` 遗留后端及 `rsemu-soc` 默认 `unicorn` feature
- `[ ]` 预留架构扩展：RP2040/RP2350 多核、瑞萨 RA、Arduino AVR（按需排期）

---

## 2. 片上外设 IP 库（`rsemu-ip-stm32` / `rsemu-ip-esp32`）

### 2.1 STM32 IP（`rsemu-ip-stm32`）
- `[x]` 核心外设：RCC、GPIO v1/v2、EXTI、NVIC/SCB/SysTick/DWT/FPU、USART v1/v2、SPI v1/v2、I2C v1/v2、TIM、DMA v1/v2、ADC、PWR、Flash
- `[ ]` **STM32 bxCAN / FDCAN** MMIO 外设建模（接入 `rsemu-core::CanNode`）
- `[ ]` 外设语义补强：DMA 按外设 DRQ 门控与 Circular/HT 调度、ADC 连续采样+DMA、TIM PWM 占空比与捕获、I2C Repeated START / NACK、Flash 擦写状态机、低功耗 Stop/WFI 唤醒精度
- `[ ]` USB Device / OTG 外设建模（按需）

### 2.2 ESP32 IP（`rsemu-ip-esp32`）
- `[x]` 核心外设：UART、GPIO、SPI、I2C、TIMG、SYSTIMER、IntMatrix / PLIC_MX / CLIC / Xtensa IntMatrix、PCR/PMU/SYSCON、RNG、eFuse、Extmem/Flash MMU、WDT、Mask ROM Stubs、Wi-Fi MAC & PHY Stub
- `[ ]` **ESP32 TWAI (CAN)** MMIO 外设建模（接入 `rsemu-core::CanNode`）
- `[ ]` 外设语义补强：SPI DMA、SYSTIMER 周期 Alarm、GPIO 边沿脉冲 IRQ、C6/H2 RNG 与 C5/C61 CLIC 路由修复
- `[ ]` 外部 Mask ROM 加载后的 `esp-radio` `libphy`/`libpp` 深度校准对接
- `[ ]` BLE 射频基带建模（延后至 Wi-Fi 与多机联动稳定后立项）

---

## 3. 虚拟网络与 Wi-Fi（`rsemu-net`）

- `[x]` 802.11 帧编解码（管理帧 / Data ↔ Ethernet II）、WPA2-PSK 4 次握手与 AES-CCMP 纯 Rust 实现
- `[x]` `VirtualAp`（多 AP 配置、Beacon/Probe/Auth/Assoc）与 `VirtualSta`（自动接入 MCU SoftAP）
- `[x]` `Gateway`（基于 `smoltcp`：DHCPv4、DNS 覆写、ICMP、可选 `native-net` NAT 与端口转发）与 PCAP 录制
- `[x]` **`WifiLanSwitch`**：多 STA 独立虚拟 AP 会话（Open / WPA2-PSK）、按 MAC 分配 DHCP 地址池、L2 二层交换机（STA ↔ STA 单播直通与广播泛洪，纯用户态、WASM 兼容）
- `[x]` **`WifiAirMedium`**：共享原始 802.11 空中信道（支持 MCU SoftAP ↔ MCU STA 直连与 ESP-NOW）

---

## 4. 板级外设与多设备联动（`rsemu-peripherals` / `rsemu-soc`）

### 4.1 通用板级外设（`rsemu-peripherals`）
- `[x]` 显示与交互：ST7789（SPI/并行 FSMC）、SSD1306（I2C）、LED、Button、Potentiometer、VirtualUart、LoopbackSpi、SpiFlash、I2cEeprom、Tmp102、SPI/I2C 总线复用器

### 4.2 多设备互联介质与无线芯片（`rsemu-peripherals::links` / `rf`）
- `[x]` `UartCrossLink`（双向交叉串口、波特率/自定义延迟、确定性丢包注入）
- `[x]` `GpioWire`（跨板 GPIO 连线、逻辑反相）
- `[x]` `VirtualCanBus`（多节点 CAN / DroneCAN 广播总线、比特率传播延迟）
- `[x]` `RfMedium` + `RfPacket`（通用虚拟射频空气：频率/调制/同步字路由、`airtime_ps`、确定性丢包）
- `[x]` `Nrf24l01`（2.4 GHz GFSK SPI 收发器，TX/RX FIFO、`CE`/`CSN`/`IRQ`）
- `[x]` `Sx1262`（Sub-GHz LoRa/FSK SPI 收发器、`DIO1` IRQ）
- `[x]` `Sx1280`（2.4 GHz LoRa/FLRC SPI 收发器、ELRS 2.4GHz 核心、`DIO1` IRQ）
- `[x]` `TransparentRadio`（SiK / 3DR / EBYTE / ELRS 串口透传电台，按频率与 NetID 过滤）
- `[x]` `Nrf24l01` 增强：Enhanced ShockBurst 硬件自动 ACK 帧（含 `W_ACK_PAYLOAD`）、自动重传与 `OBSERVE_TX` / `MAX_RT` 计数（`EN_AA` / `SETUP_RETR` / `MAX_RT`）
- `[x]` `RfMedium` 进阶物理层：同频碰撞检测（`enable_collision`）、3D 距离衰减 FSPL RSSI 与灵敏度阈值（`rx_sensitivity_dbm`）、无线抓包记录与 JSON 导出（`enable_capture`）
- `[ ]` 按需扩展其他飞控/物联网无线芯片（如 `SX1278`、`CC2500`、`A7105`），直接复用 `RfMedium`

### 4.3 声明式装配与 CLI（`rsemu-soc`）
- `[x]` `SocBuilder`（解析 SoC JSON + SVD 动态装配单机 `SimMachine`）
- `[x]` `TopologyBuilder`（直接引用未修改的 `configs/boards/*.json`，支持 `uart`、`gpio`、`rf`、`wifi_lan`、`wifi_air`）
- `[x]` `fw_runner --topology <file.json>` 多板卡 CLI 运行与结构化统计/断言输出
- `[ ]` **概念解耦：SoC → Board（纯硬件，不绑固件）→ Project（单节点/多节点统一，绑定固件与连线，支持节点 `power_on_delay_ms` 与独立复位）**
- `[ ]` **Agent 友好 CLI 模式**（纯 JSON 结构化输出、非交互式条件断点/运行至串口或符号命中、SVD 寄存器位域结构化导出、GPIO/UART/RF 注入与状态快照，方便 AI Agent 自动化调试固件）
- `[ ]` **IDE 调试集成（VS Code / CLion）**：多节点独立 GDB 端口（`:3333` / `:3334`...）、`--gdb-wait` / `--wait-all-gdb` 同步起跑、支持 GDB `load` 热烧录与 All-Stop/单节点暂停切换
- `[ ]` `TopologyBuilder` 接入 `LinkConfig::Can`（待片上 CAN IP 建模完成后打通）

---

## 5. UI 界面（`rsemu-ui`）

- `[x]` `rsemu-ui` 单板仿真、环境配置（多 AP / NAT / 端口转发）与网络调试页
- `[ ]` 网络调试页：支持**开启 / 暂停录制网络包**（动态启停抓包并支持保存/导出 PCAP）
- `[ ]` 逻辑分析仪：支持**开始录制 / 停止录制 / 保存导出**波形数据（如 VCD / CSV / JSON）
- `[ ]` 逻辑分析仪：支持**按时间片（时间基准）缩放查看**（如 `1 s`、`100 ms`、`10 ms`、`1 ms`、`100 us`、`10 us`、`1 us` 等多档时间尺度）
- `[ ]` `rsemu-ui` 多板卡拓扑加载、并行运行与联合控制台/抓包视图（后续阶段）
