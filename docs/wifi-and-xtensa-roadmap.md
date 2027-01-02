# Wi-Fi (STA/SoftAP) 与 Xtensa CPU 架构演进规划

本文档定义 `rsemu` 下一阶段两条并行主线的五层架构设计、接口契约与里程碑验收标准：

1. **Track A — ESP32 Wi-Fi（RISC-V ESP32-C3 先行，后续复用到 Xtensa）**：支持 STA 上网、SoftAP 与纯用户态 `smoltcp` 虚拟路由器/NAT/端口转发（`fw_runner` 先行，无需 `utun`/root）。
2. **Track B — Xtensa CPU 后端（LX6/LX7）与 ESP32-S3 单核/双核演进**：纯 Rust、零 `unsafe`、WASM 兼容的 `rsemu-cpu-interp::xtensa` 后端与 ESP32/ESP32-S3 片上外设适配。

蓝牙（BLE）暂缓至 Wi-Fi 与 Xtensa 稳定后独立规划。

---

## 1. 五层架构落位

```text
Layer 5: 虚拟网络媒介层 (rsemu-net, 新增独立 crate)
         ├── ieee80211:   802.11 管理帧 / Data <-> Ethernet II (LLC/SNAP) 编解码
         ├── virtual_ap:  虚拟 AP（102.4ms Beacon / Probe / Open Auth / Assoc）
         ├── virtual_sta: 虚拟 STA（自动连入 MCU SoftAP + DHCP 客户端）
         ├── gateway:     基于 smoltcp 的用户态路由器（ARP / ICMP / DHCP / DNS / TCP&UDP NAT / 端口转发）
         └── pcap:        可选 libpcap 录制（native-net feature）
         ▲ 仅通过 rsemu-core::WifiMedium 与下层通信；native-net feature 关闭时兼容 WASM

Layer 4: 片上外设 IP 库 (rsemu-ip-esp32)
         ├── rng:                Esp32Rng（可配置 DATA 偏移与确定性 PRNG 种子）
         ├── syscon:             Esp32C3System 补齐 CPU_INTR_FROM_CPU_0..3 软中断
         ├── efuse:              默认本地管理 MAC 地址（RD_MAC_SPI_SYS_0/1）
         ├── wifi_mac:           Esp32WifiMac（TX/RX DMA 描述符链表 + 1ms 粗粒度 RX 轮询 + IRQ）
         ├── phy_stub:           Esp32PhyStub（FE/FE2/BB/NRX 校准状态桩）
         ├── xtensa_int_matrix:  ESP32/S3 Xtensa 中断矩阵（最多 100 源 -> 32 中断线）
         └── rom_xtensa:         Xtensa LX6/LX7 Windowed ABI Mask ROM Trampolines
         ▲ 全部实现 MmioPeripheral

Layer 3: SoC 装配与地址路由层 (rsemu-soc)
         ├── schema:  新增 SocArchConfig::Xtensa、IntcConfig::Esp32XtensaIntMatrix
         ├── builder: BoardDevices.wifi、InterpXtensa 装配、Xtensa ROM Stubs、
         │            esp32.rng / esp32.wifi_mac / esp32.phy_stub、GPIO 引脚数推导
         ├── configs/soc/esp32/esp32c3.json: 补齐 TIMG/SYSTIMER/SYSTEM IRQ、MAC eFuse、RNG/WIFI_MAC/PHY
         └── configs/soc/esp32/esp32s3.json: 新增单核 LX7 SoC 清单

Layer 2: 中断与总线 Trait (rsemu-core)
         ├── bus::traits: 新增 WifiRxFrame 与 WifiMedium（零依赖、Send、WASM 兼容）
         └── 统一优先级极性约定：PendingException.priority 越小越紧急
             Xtensa 映射：level = 15 - priority（level ∈ 1..=6）

Layer 1: 可插拔 CPU 执行后端 (rsemu-cpu-interp)
         └── xtensa: 纯 Rust、零 unsafe、WASM 兼容的 LX6/LX7 解释器（复用 FastMem）
             ├── 16/24-bit 变长指令解码
             ├── Windowed Register ABI（64 个 AR、WINDOWBASE/WINDOWSTART、Overflow/Underflow 4/8/12）
             ├── Zero-Overhead Loops（LBEG/LEND/LCOUNT）、SAR、L32R/LITBASE、S32C1I
             ├── 多级中断（Level 1..6）、WAITI -> StopReason::Wfi
             └── 基础单精度 FPU 与 Boolean 指令
```

---

## 2. Track A：Wi-Fi 与用户态网络设计

### 2.1 `rsemu-core::WifiMedium` 契约

- `tx_frame(channel: u8, frame: &[u8])`：MCU Wi-Fi MAC 发送原始 802.11 帧时调用。
- `poll_rx(now_ps: SimTimePs) -> Option<WifiRxFrame>`：由 `Esp32WifiMac` 在开启 RX 时按 1ms 虚拟时间间隔调用，兼作虚拟 AP Beacon / 定时器驱动，禁止每指令轮询。
- `set_channel(channel: u8)` / `set_mac(mac: [u8; 6])` / `reset()`：射频参数与复位同步。

### 2.2 用户态网络模式（免 `sudo` / 免 `utun`）

- **STA 出站上网**：MCU 连入虚拟 AP（默认 `rsemu-wifi`），通过内置 DHCPv4 Server 拿到 `10.10.0.2/24`（网关/DNS `10.10.0.1`）。发往公网或宿主机的 TCP/UDP/DNS 流量由 `smoltcp` 终结，并在 `native-net` feature 下由宿主机 `std::net` 代理转发。
- **本机入站访问（端口转发）**：通过 `--net-fwd <host_port:mcu_port>` 在 `127.0.0.1:<host_port>` 监听，经 `smoltcp` TCP 客户端主动连接 MCU 的 `<mcu_ip>:<mcu_port>`（STA 与 SoftAP 模式通用）。
- **SoftAP 模式**：开启 `--wifi-join-ap` 后，虚拟 STA 监听 MCU SoftAP Beacon，自动完成 Open Auth → Assoc Req → DHCP 申请客户端 IP（如 `192.168.4.2`），随后端口转发可将宿主机流量直达 MCU SoftAP IP（如 `192.168.4.1`）。
- **PCAP 抓包**：可选 `--wifi-pcap <path>` 导出标准 `libpcap` 文件供 Wireshark 分析。

### 2.3 `fw_runner` CLI 规划

| 参数 | 说明 |
| --- | --- |
| `--wifi-ap <ssid>` | 启用内置虚拟 AP，指定 SSID |
| `--wifi-join-ap` | 启用虚拟 STA 自动连入 MCU SoftAP |
| `--net-fwd <host:mcu>` | 可重复，映射 `127.0.0.1:<host>` 到 MCU TCP `<mcu>` |
| `--wifi-pcap <path>` | 录制 802.11 帧到 libpcap 文件 |
| `--realtime` | 切换 `RealTimePacer` 到实时限速模式 |

### 2.4 Wi-Fi 里程碑（ESP32-C3 + `esp-hal`/`esp-radio`/`embassy-net`）

| 里程碑 | 目标 | 验收标准 |
| --- | --- | --- |
| **M1** | 驱动初始化打通 | **已完成基础与 `--rom` 支持**：`hal-esp32c3-wifi` 已通过 `WIFI_M1:INIT` 与 `WIFI_M1:RTOS_OK`（`esp-rtos` + `FROM_CPU_INTR0`）；统计到闭源 `esp-radio` 实际引用 **167 个 ESP32-C3 Mask ROM 符号**（含 `ppTxPkt`/`lmacRxDone`/`libphy`/`libgcc`）。`rsemu-soc` 与 `fw_runner` 已支持 `--rom <esp32c3_rom.bin>` 直接加载完整 Mask ROM 到 `IROM_MASK`，并补齐 `REG_WDEV_SYS_TIME` / WDEV 兼容别名与 7 个常用 RV32I/C ROM 桩 |
| **M2** | 802.11 MAC DMA 闭环 | **已完成验证**：`esp32c3_wifi_mac_probe_req_receives_virtual_ap_probe_resp` 及 `esp32c3-wifi-net` 真实固件完成 Beacon / Probe / Open Auth / Assoc |
| **M3** | STA 上网 + 本机端口转发 | **已完成验证**：真实 `no_std` RV32IMC `smoltcp` 固件 [sta_http](file:///Users/yanghui/Documents/trae_projects/rsemu/firmware-tests/esp32/esp32c3-wifi-net/src/bin/sta_http.rs) 在 `rsemu` 中完成 DHCPv4 (`10.10.0.2`)、出站用户态 NAT HTTP GET (`HOST_OK_42`) 及入站 `--net-fwd` TCP:80 服务 (`Hello from ESP32-C3 STA!`) |
| **M4** | SoftAP + WPA2-PSK | **已完成验证**：<br>• SoftAP：真实固件 [softap_http](file:///Users/yanghui/Documents/trae_projects/rsemu/firmware-tests/esp32/esp32c3-wifi-net/src/bin/softap_http.rs) 与虚拟 STA 完成 802.11 关联、DHCPv4 (`192.168.4.2`) 及宿主机 `curl` / `--net-fwd` 访问 `192.168.4.1:80`。<br>• WPA2-PSK/CCMP：纯 Rust 零 `unsafe` SHA-1 / HMAC-SHA1 / PBKDF2-4096 / PRF-384 / AES-128 / RFC 3394 Key Wrap / CCMP / EAPOL-Key M1~M4；真实固件 [sta_wpa2](file:///Users/yanghui/Documents/trae_projects/rsemu/firmware-tests/esp32/esp32c3-wifi-net/src/bin/sta_wpa2.rs) 通过正确密码 (`192.168.77.50` 加密 DHCPv4 + NAT + 端口转发) 与错误密码 `Deauth` 拒绝双测试 |
| **M5** | UI 环境设置 & 网络调试页 | **已完成验证**：`rsemu-ui` 新增一级 `环境` 菜单（多 AP CRUD、`Open`/`WPA2-PSK`、自定义网关/子网/租约 IP、NAT、SoftAP 自动接入、端口转发、DNS 映射，持久化至 `configs/ui_settings.json`）、动态 `调试 → 网络` 页面（状态栏 + Deauth/断网模拟/导出 PCAP/清空 + 抓包过滤与 Hex/ASCII + 活跃连接/转发 + 后台线程 HTTP GET 探测），以及 `BoardPreset::Esp32c3Wifi` / `BoardPreset::Esp32s3` |

---

## 3. Track B：Xtensa CPU 与 ESP32-S3 路线

### 3.1 为什么走纯 Rust 解释器

上游 Unicorn 2.x 不支持 Xtensa 架构，因此在 `rsemu-cpu-interp` 中新增纯 Rust、零 `unsafe` 的 `xtensa` 后端，是唯一同时兼容桌面端与 `wasm32-unknown-unknown` 的路线，且直接复用现有 `FastMem` 4KB 两级页表。

### 3.2 ESP32-C3 SVD 核对基址与中断号

- `SYSTEM`: `0x600C_0000`，软中断寄存器 `CPU_INTR_FROM_CPU_0..3` 偏移 `0x28/0x2C/0x30/0x34`，对应中断源 `50, 51, 52, 53`。
- `RNG`: `0x6002_6000`，`DATA` 寄存器偏移 `0xB0`。
- `EFUSE`: `0x6000_8800`，`RD_MAC_SPI_SYS_0/1` 偏移 `0x44/0x48`。
- `TIMG0`: IRQ `32`；`TIMG1`: IRQ `34`；`SYSTIMER`: IRQ `37, 38, 39`；`WIFI_MAC`: IRQ `0`。

### 3.3 后续阶段与已完成里程碑

1. **Phase 2A（已完成）**：`ESP32-S3`（LX7）跑通 Windowed ABI、ROM Stub、UART0、GPIO、定时器，并**直接复用 `Esp32WifiMac` 与 `rsemu-net`** 完成 Probe Req/Resp DMA 闭环。
2. **Phase 2B（已完成并发压测）**：`SimMachine::new_smp` + `SharedFastMem` + 双核 `Esp32XtensaIntMatrix`；[esp32s3_smp.rs](file:///Users/yanghui/Documents/trae_projects/rsemu/crates/rsemu-soc/tests/esp32s3_smp.rs) 4/4 通过（`S32C1I` 自旋锁竞争 400 次、双向 IPI 乒乓 5 轮、双核并发 Windowed ABI 递归、Core 1 暂停/重启 + UART0）。官方 `esp-hal 1.2.3` 固件：[hal-esp32c3-net-hw](file:///Users/yanghui/Documents/trae_projects/rsemu/firmware-tests/esp32/hal-esp32c3-net-hw) 实测通过（`MAC=02:00:00:12:34:56:RNG=OK:PASS`），[hal-esp32s3](file:///Users/yanghui/Documents/trae_projects/rsemu/firmware-tests/esp32/hal-esp32s3) 源码就绪（待安装 `espup` 工具链编译）。
3. **后续增强**：外部 Mask ROM 加载后的闭源 `esp-radio` `libphy`/`libpp` 完整校准对接、ESP32-C6 Wi-Fi 6 / 双核 `esp-hal` ELF 实测。
