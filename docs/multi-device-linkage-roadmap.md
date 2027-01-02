# 多设备 / 多芯片联动架构与 CLI 测试规划

> 本文档定义 `rsemu` **多芯片协同仿真（Multi-Machine）与通用互联介质层** 的五层架构设计、CLI 拓扑配置协议、典型飞控/物联网无线模块通用建模方案与分阶段里程碑。
> **当前阶段范围**：优先打通核心引擎、介质层与 CLI（`fw_runner` + `run_tests.py`），**暂不修改 `rsemu-ui`**，但所有状态与抓包接口均保持 `Send`、纯 Rust 与 WASM 兼容，便于后续 UI 直接接入。

---

## 1. 核心设计理念：芯片无关，介质通用，协议交给固件

在 `rsemu` 既有的五层架构下，多芯片联动的本质不是“为某两颗芯片写死交互”，而是将**通信拆分为三层解耦的抽象**：

```text
[固件协议层]  TCP/UDP / HTTP / MAVLink / CRSF / SBUS / MSP / Modbus / 自定义协议
              ▲ 完全由真实 MCU 固件自身实现，仿真器零感知
------------------------------------------------------------------------
[外设/前端层] 片上 UART / CAN / Wi-Fi MAC  |  板级 SPI 射频芯片 (nRF24 / SX1262 / SX1280)
              ▲ 仅实现 rsemu-core 总线 Trait，与具体 MCU 型号无关
------------------------------------------------------------------------
[虚拟介质层]  UartLink / GpioWire / CanBus / RfMedium (通用射频空间) / WifiLanMedium (L2 交换)
              ▲ 统一处理路由、空中耗时 (airtime)、丢包/延迟/RSSI、抓包记录
------------------------------------------------------------------------
[多机调度层]  MultiMachine (确定性虚拟时间同步切片推进多颗 SimMachine)
```

**收益**：
- 只要介质层和 CLI 拓扑配通，**任何芯片都能任意混搭**（STM32 ↔ STM32、STM32 ↔ ESP32、ESP32 ↔ ESP32）；
- 仿真器只模拟物理线缆、总线和射频芯片的硬件语义，**上层协议（TCP/UDP、MAVLink、CRSF、ESP-NOW 等）100% 跑真实固件代码**。

---

## 2. 飞控与嵌入式常用无线模块盘点与通用化建模

飞控（Betaflight / ArduPilot / PX4 / DIY 四轴）及物联网设备常用的无线与互联模块，按硬件接口可归为 **四大类**，均可收敛到少数几个通用介质抽象上：

### 2.1 UART 串口直连与无线透传类（最通用、落地最快）
| 常见飞控/嵌入式模块 | 典型协议 | 物理接口 | 通用建模方式 |
| --- | --- | --- | --- |
| **SiK / 3DR / Holybro 数传电台** | MAVLink | UART（双向透传） | 直接复用 `UartLink`（可选增加空中延迟/丢包/半双工约束） |
| **ELRS / TBS Crossfire 接收机** | CRSF | UART（高速双向帧） | 同上：一端飞控 MCU，一端遥控/发射机 MCU 跑真实 CRSF 协议 |
| **FrSky SBUS / FlySky IBUS** | SBUS / IBUS | UART（单向/半双工） | 同上（`UartLink` 支持单向或全双工） |
| **EBYTE E22/E32 LoRa 串口模块** | 透明串口 / 定点传输 | UART + `AUX/M0/M1` GPIO | `UartLink` + 可选 `TransparentRadio` 包装（按信道/地址过滤） |
| **飞控 ↔ 伴随计算机 / Wi-Fi 模组** | MAVLink / MSP / AT 指令 | UART 直连 | `UartLink` 交叉直连（TX↔RX） |

> **通用性结论**：这一整类模块在总线层**全都是 UART**。只要实现通用的 `UartLink`（支持虚拟时间延迟、可选丢包率、可选信道透传过滤），无需为每个具体品牌模块重写底层，直接跑真实固件协议即可。

### 2.2 SPI 裸射频芯片类（统一挂在通用 `RfMedium` 上）
| 常见芯片 | 频段 / 调制 | 典型场景 | 硬件接口 |
| --- | --- | --- | --- |
| **nRF24L01+ / Si24R1** | 2.4GHz GFSK | DIY 小型飞控、遥控器、低成本无线传感 | `SpiSlave` + `CE` / `IRQ` GPIO |
| **SX1280** | 2.4GHz LoRa / FLRC | **ExpressLRS (ELRS) 2.4GHz 硬件核心** | `SpiSlave` + `BUSY` / `DIO1` GPIO |
| **SX1262 / SX1278** | Sub-GHz (433/868/915MHz) LoRa | ELRS 900MHz、远程飞控数传、Meshtastic | `SpiSlave` + `BUSY` / `DIO0/1` GPIO |
| **CC2500 / A7105** | 2.4GHz | 传统多协议高频头 | `SpiSlave` + `GDO` GPIO |

> **通用性结论**：
> - 各射频芯片的 **SPI 寄存器状态机** 必须按官方 Datasheet 各自实现（放到 `rsemu-peripherals`，仅依赖 `rsemu-core` Trait）；
> - 但它们共享同一个**通用虚拟射频介质 `RfMedium`**！每款射频芯片只需构造通用数据包 `RfPacket` 投递给 `RfMedium`：
>   ```rust
>   pub struct RfPacket {
>       pub sender_id: usize,
>       pub freq_hz: u64,          // 中心频率（如 2_402_000_000 Hz）
>       pub modulation: RfModulation, // Gfsk / Lora / Flrc / Transparent
>       pub sync_word: Vec<u8>,    // 同步字 / 管道地址（如 nRF24 5-byte addr 或 LoRa SyncWord）
>       pub payload: Vec<u8>,
>       pub tx_power_dbm: i8,
>       pub sent_at_ps: SimTimePs,
>       pub airtime_ps: SimTimePs, // 空中传输耗时，决定接收端到达时刻
>   }
>   ```
> - `RfMedium` 统一负责**同频/同调制匹配、按 `sent_at_ps + airtime_ps` 准时送达、冲突/丢包/RSSI/SNR 模拟**。后续新增 `SX1280` 或 `SX1262` 时，只需写寄存器前端，零改动接入多机网络。

### 2.3 片上 Wi-Fi / IP 网络类（TCP / UDP / ESP-NOW）
- 适用于 **ESP32-C3 / C6 / S3** 等自带 Wi-Fi MAC 的芯片；
- 升级 `rsemu-net`：
  1. **`VirtualAp` 多 STA 支持**：将现有单 `associated_sta` 重构为 `HashMap<[u8; 6], StaSession>`，每台 STA 拥有独立的关联状态、WPA2 握手与 CCMP 密钥；
  2. **`Gateway` 地址池 + L2 虚拟交换机**：DHCP 按池分配（`10.10.0.2`、`10.10.0.3`...）；目的 MAC 命中同局域网其他节点时直接二层转发，发往网关/外网的才进 `smoltcp`；
  3. **直连与广播模式**：支持 **ESP32-A (SoftAP) ↔ ESP32-B (STA)** 直连，以及 **ESP-NOW** 无连接 802.11 帧广播；
  4. 支持纯用户态、无宿主机网卡依赖、确定性运行且兼容 WASM。

### 2.4 飞控机载有线总线类（顺手复用架构）
- **CAN / DroneCAN (UAVCAN)**：基于 `rsemu-core::CanNode` 实现 `VirtualCanBus` 多节点广播总线（飞控 ↔ 电调 / GPS / 空速计）。
- **GPIO 对连线**：`GpioWire`，一端输出引脚变化直接触发另一端输入引脚（可触发 EXTI 中断）。

---

## 3. 五层架构落位

严格遵守 [agent.md](../agent.md) 单向依赖红线：

```text
Layer 5: 介质与板级射频外设层
         ├── rsemu-peripherals:
         │   ├── link_uart.rs:    UartCrossLink / TransparentRadio (支持延迟、丢包、统计)
         │   ├── link_gpio.rs:    GpioWire (跨节点引脚映射)
         │   ├── link_can.rs:     VirtualCanBus (多节点 CAN 广播)
         │   ├── rf_medium.rs:    通用虚拟射频介质 RfMedium + RfPacket + 信道衰减/丢包模型
         │   └── nrf24l01.rs:     nRF24L01+ (SpiSlave + GpioListener，接入 RfMedium)
         │       (后续扩展: sx1262.rs / sx1280.rs)
         └── rsemu-net:
             ├── virtual_ap.rs:   升级为多 STA 会话表
             ├── gateway.rs:      DHCP 地址池 + L2 虚拟交换机
             └── wifi_switch.rs:  多节点共享 WifiMedium 适配器（支持 AP 模式与 SoftAP 直连）

Layer 3: SoC 与多机拓扑装配层 (rsemu-soc)
         ├── topology.rs:         解析多设备拓扑 JSON（nodes + links + assertions）
         └── examples/fw_runner.rs: 新增 `--topology <path.json>` 模式，驱动 MultiMachine

Layer 2/1: 核心运行时 (rsemu-core)
         └── multi_sim.rs:        MultiMachine 确定性时间片协调器
             ├── 持有 Vec<SimNode { name, machine }>
             ├── 按可配置同步窗口 sync_quantum_ps（默认如 100us）交替推进各节点
             ├── 所有节点均 WFI 时，直接将全局虚拟时间快进到全网最早的下一个唤醒事件
             └── 零修改单芯片 SimMachine 热路径（单芯片 0 性能损耗）
```

---

## 4. `MultiMachine` 确定性调度策略与性能保障

1. **固定时间窗口交替推进（Barrier Sync）**：
   - 设全局同步步长 `sync_quantum_ps`（默认 `100_000_000` ps = `100 us`，拓扑配置可按需覆盖，如高速 SPI/UART 可调小，纯 TCP/UDP 可设为 `500 us ~ 1 ms`）；
   - 每轮将所有节点推进至 `target_ps = global_ps + sync_quantum_ps`，确保任意两颗芯片的虚拟时间偏差严格 `<= sync_quantum_ps`；
   - 介质（`UartLink` / `RfMedium` / `WifiSwitch`）中的消息携带发送时间戳 `deliver_at_ps`，接收端在虚拟时间到达 `deliver_at_ps` 后才可见，保证**跨运行 100% 确定性**。
2. **全网 WFI 联合快进**：
   - 当所有节点都进入 `StopReason::Wfi` 时，查询所有节点 `next_event_ps` 以及所有介质中最早待投递消息的 `deliver_at_ps`，取最小值直接快进所有节点的 `VirtualClock`，避免空转。
3. **无锁/低锁开销**：
   - 介质句柄采用 `Arc<Mutex<...>>` 满足 `Send` 约束；但在单线程 `MultiMachine` 调度下锁始终无竞争（uncontended fast path），且每个同步片内按需批量收发，额外开销控制在 **< 5%**。

---

## 5. CLI 拓扑配置协议（`fw_runner` + `run_tests.py`）

为保持对现有单芯片测试 100% 向后兼容，新增独立拓扑 JSON 配置，通过 `fw_runner --topology <file.json>` 运行（并接入 `firmware-tests/run_tests.py`）。

### 5.1 拓扑 JSON 示例（双芯片 UART / nRF24 / Wi-Fi 统一表达）

```json
{
  "name": "esp32c3-stm32-nrf24-demo",
  "sync_quantum_us": 100,
  "max_sim_ms": 5000,
  "nodes": [
    {
      "id": "fc",
      "soc": "stm32f407vg",
      "elf": "firmware-tests/prebuilt/multi/fc_nrf24_tx.elf",
      "uart_console": "USART1",
      "peripherals": [
        { "type": "nrf24l01", "id": "radio0", "bus": "SPI1", "ce": "PA4", "irq": "PB0" }
      ]
    },
    {
      "id": "rx",
      "soc": "esp32c3",
      "elf": "firmware-tests/prebuilt/multi/esp_nrf24_rx.elf",
      "uart_console": "UART0",
      "peripherals": [
        { "type": "nrf24l01", "id": "radio0", "bus": "SPI2", "ce": "GPIO4", "irq": "GPIO5" }
      ]
    }
  ],
  "links": [
    {
      "type": "uart",
      "a": { "node": "fc", "uart": "USART2" },
      "b": { "node": "rx", "uart": "UART1" },
      "baud": 115200,
      "loss_rate": 0.0
    },
    {
      "type": "rf",
      "medium": "2.4ghz",
      "endpoints": [
        { "node": "fc", "peripheral": "radio0" },
        { "node": "rx", "peripheral": "radio0" }
      ],
      "loss_rate": 0.0
    }
  ],
  "expect": {
    "fc": { "uart_contains": ["TX_OK"] },
    "rx": { "uart_contains": ["RX_VERIFIED"] }
  }
}
```

> 同样的拓扑格式，将 `links` 换成 `{ "type": "wifi_lan", "ssid": "rsemu-lan", "nodes": ["node_a", "node_b"] }` 即可直接编排双 ESP32 的 TCP/UDP 局域网互通测试；换成 `{ "type": "can", "nodes": [...] }` 即可编排 DroneCAN 多节点测试。

### 5.2 CLI 输出约定
- 每个节点的控制台串口输出按前缀分流打印（如 `[fc] ...`、`[rx] ...`），便于排查双向交互时序；
- 退出时汇总每个节点的指令数、虚拟时间与断言结果，返回标准退出码供 `run_tests.py` 集成。

---

## 6. 开发功能 TASK 清单

> 本节仅跟踪**模拟器与外设功能开发进度**（每项功能均包含对应的 Rust 单元测试与集成测试，且须通过 `clippy` 与 `wasm32-unknown-unknown` 门禁）。  
> 真实固件的端到端回归测试任务统一维护在 [firmware-tests/doc/TEST_TASKS.md](../firmware-tests/doc/TEST_TASKS.md)。

### 6.1 已完成功能（`[x]`）

- **核心多机运行时（`rsemu-core`）**
  - `[x]` `LinkMedium` 通用介质同步 Trait（虚拟时间同步 + 全局 WFI 唤醒时间查询）
  - `[x]` `MultiMachine` 确定性时间片协调器（含全网 WFI 联合快进、`SimMachine::run_until_ps` 屏障限幅）
  - `[x]` `CanNode` 公共 Trait 导出

- **有线互联介质（`rsemu-peripherals::links`）**
  - `[x]` `UartCrossLink`（双向交叉互联、波特率/自定义延迟、确定性丢包注入、收发统计）
  - `[x]` `GpioWire`（跨板 GPIO 引脚连线、逻辑反相、延迟绑定目标输入句柄）
  - `[x]` `VirtualCanBus`（多节点 CAN / DroneCAN 广播总线、比特率传播延迟、屏蔽自回环）

- **多机 Wi-Fi / 网络介质（`rsemu-net`）**
  - `[x]` `WifiLanSwitch`（多 STA 独立虚拟 AP 会话，支持 Open 与 WPA2-PSK/CCMP、按 MAC 分配 DHCP 地址池、L2 二层交换机单播直通与广播泛洪）
  - `[x]` `WifiAirMedium`（共享原始 802.11 空中信道，支持 MCU SoftAP ↔ MCU STA 直连与 ESP-NOW）

- **通用射频空气与无线外设（`rsemu-peripherals::rf`）**
  - `[x]` `RfMedium` + `RfPacket`（统一虚拟射频空间：频率/调制/同步字路由、空中耗时 `airtime_ps`、确定性丢包）
  - `[x]` `Nrf24l01`（2.4 GHz GFSK SPI 收发器，3 级 TX/RX FIFO、`CE`/`CSN`/`IRQ` 引脚语义）
  - `[x]` `Sx1262`（Sub-GHz LoRa/FSK SPI 收发器、256B 缓冲区、LoRa SyncWord、`DIO1` IRQ）
  - `[x]` `Sx1280`（2.4 GHz LoRa/FLRC SPI 收发器、ELRS 2.4GHz 核心、FLRC 4-byte SyncWord、`DIO1` IRQ）
  - `[x]` `TransparentRadio`（SiK / 3DR / EBYTE / ELRS 串口透传电台，按 `freq_hz` + `net_id` 过滤）

- **多板卡拓扑装配与 CLI（`rsemu-soc`）**
  - `[x]` `TopologyConfig` / `TopologyBuilder`（直接引用未修改的独立 `configs/boards/*.json`，支持 `uart`、`gpio`、`rf`（`nrf24l01`/`sx1262`/`sx1280`/`transparent_uart`）、`wifi_lan`、`wifi_air`）
  - `[x]` `fw_runner --topology <file.json>` CLI 运行模式与结构化统计/断言输出

### 6.2 待开发功能（`[ ]`）

- **片上 CAN 外设 IP 补齐与拓扑接入**
  - `[ ]` `rsemu-ip-stm32` 实现 STM32 bxCAN / FDCAN MMIO 外设并接入 `CanNode`
  - `[ ]` `rsemu-ip-esp32` 实现 ESP32 TWAI (CAN) MMIO 外设并接入 `CanNode`
  - `[ ]` `rsemu-soc::topology` 新增 `LinkConfig::Can`，将多板卡片上 CAN 接入 `VirtualCanBus`

- **无线外设与介质能力扩展（按需）**
  - `[ ]` `Nrf24l01` 补齐 Enhanced ShockBurst 自动重传与硬件自动 ACK 帧（`EN_AA` / `SETUP_RETR` / `MAX_RT`）
  - `[ ]` `RfMedium` 进阶物理层建模（同频碰撞检测、距离/衰减 RSSI 计算、可选抓包导出）
  - `[ ]` 按需新增更多飞控/物联网射频芯片前端（如 `SX1278`、`CC2500`、`A7105`），直接复用 `RfMedium`

- **UI 多板卡联动支持（后续阶段）**
  - `[ ]` `rsemu-ui` 支持加载拓扑 JSON、多板卡并行运行与控制台/抓包联合观察视图
