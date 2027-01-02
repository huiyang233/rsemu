# CI 性能基准与防退化测试规划（GitHub Actions）

> 本文档面向独立实施子代理，定义 `rsemu` 在 GitHub Actions Linux 虚拟机与本地开发机上的**低噪声性能基准测试与防退化门禁方案**。
> 本方案与多芯片联动主线解耦，可由独立 Agent 按步骤落地。

---

## 1. 核心目标与背景

在持续演进 CPU 解释器、片上外设、网络协议栈与多芯片联动的过程中，需要尽早发现**无意引入的性能退化**（如热路径隐式堆分配、事件调度过于频繁、锁竞争、同步切片过细等）。

### 为什么不能在 GitHub 虚拟机上直接比“墙钟毫秒数”？
GitHub Actions 免费托管 Runner（`ubuntu-latest`）是共享宿主机的虚拟机：
- **墙钟耗时（Wall-Clock Time）波动通常在 5% ~ 15%**，遇到同宿主机邻居负载高时甚至超过 20%；
- 直接用绝对耗时做 CI 门禁会导致频繁误报，且无法跨本地 Mac / Windows / Linux 机器横向对比。

### 解决方案：三层抗噪声指标体系
采用**“指令数（主导）+ 确定性内部计数（硬门禁）+ 相对比值（本地参考）”**组合：

| 层级 | 指标 | 跨运行/跨机器波动 | 适用环境 | 用途 |
| --- | --- | --- | --- | --- |
| **Layer 1（CI 主指标）** | 宿主机 CPU 指令数 & 估算周期（`iai-callgrind` / `gungraun` via Valgrind） | **< 0.1%** | GitHub Actions (`ubuntu-latest`) | 精准检测每次 PR 是否引入性能退化，不受 VM 邻居噪声影响 |
| **Layer 2（硬门禁）** | 确定性内部计数：堆分配次数/字节、事件触发数、quantum 切片数 | **0%（完全确定）** | CI + 全平台本地 | 零容忍拦截热路径隐式分配与调度风暴 |
| **Layer 3（本地辅助）** | 相对耗时比值（`T_sim / T_ref`）、多芯片扩展效率比、实时倍率 | ~2% ~ 5% | macOS / Windows / Linux 本地 | 本地调优时快速看直观速度与加速比 |

---

## 2. 标准化基准负载（Fixed Workload Suite）

复用 `firmware-tests/prebuilt/` 中已有的、100% 确定性的预编译 ELF（不依赖宿主机外网，固定执行步数或固定虚拟时间上限）：

| 用例 ID | 目标芯片 / 架构 | 固件路径 | 覆盖热点 |
| --- | --- | --- | --- |
| `bench_arm_cpu_rtos` | STM32F407VG (ARM Cortex-M4F) | `firmware-tests/prebuilt/stm32/stm32f407vg/rtos_pendsv_fpu.elf` | ARM 解释器主循环、FPU、SysTick/PendSV 中断切换 |
| `bench_arm_periph_display` | STM32F407VG (ARM Cortex-M4F) | `firmware-tests/prebuilt/stm32/stm32f407vg/display_periph.elf` | SPI/I2C MMIO 路由、板级外设刷屏、EventScheduler |
| `bench_riscv_idf` | ESP32-C3 (RV32IMC) | `firmware-tests/prebuilt/esp32/esp32c3/idf_esp32c3.elf` | RISC-V 解释器、Flash Cache、FreeRTOS 调度 |
| `bench_xtensa_smp` | ESP32-S3 (Xtensa LX7 双核) | `firmware-tests/prebuilt/esp32/esp32s3/smp_sched.elf` | Xtensa Windowed ABI、双核 SMP 切片交替调度 |
| `bench_multi_chip` *(后续接入)* | 双芯片联动拓扑 | *(待多设备联动主线落地后接入)* | 测 `2芯片耗时 / (2 × 单芯片耗时)` 调度额外开销 |

> **注意**：每个基准用例必须限定**固定的虚拟时间或固定目标指令数**（例如跑到指定 `sim_time_ps` 或固定 `max_insns`），保证每次运行执行的固件路径完全一致。

---

## 3. 工程落位与实现设计

遵循 [agent.md](../agent.md) 五层架构与质量规范（零 `unwrap()`、保持 `wasm32-unknown-unknown` 编译通过）：

### 3.1 确定性统计与轻量本地 Runner（全平台）
在 `crates/rsemu-soc` 下新增独立基准入口（如 `crates/rsemu-soc/examples/perf_bench.rs` 或独立 `benches/` target）：
1. **自定义计数分配器（仅限 bench binary，不污染库代码）**：
   - 使用轻量 `CountingAlloc` 包裹 `std::alloc::System`，按阶段记录**稳态仿真期间**（排除 ELF 加载与 `SimMachine` 初始化阶段）的：
     - `alloc_calls`（堆分配次数）
     - `alloc_bytes`（堆分配总字节数）
2. **仿真内部计数器**：
   - 从 `SimMachine` 的 `QuantumReport` 累计：`total_insns`、`total_events`、`total_interrupts`、`quantum_count`、`sim_time_ps`。
3. **内置标杆归一化（Relative Ratio）**：
   - 运行固定迭代次数的纯 Rust 标杆函数（如 `black_box` 包裹的 FNV/CRC 整型循环）测得 `ref_ns`；
   - 输出 `norm_ratio = sim_wall_ns / ref_ns` 与 `realtime_factor = sim_time_ns / sim_wall_ns`。
4. **JSON 输出与基线对比**：
   - 支持 `--json <out.json>` 导出结构化结果；
   - 支持 `--compare <baseline.json>` 打印前后对比表（含绝对值与变化百分比）。

### 3.2 Linux CI 指令级零噪声基准（`iai-callgrind` / `gungraun`）
1. 仅在 `#[cfg(target_os = "linux")]` 或独立 `dev-dependencies` 中引入 `iai-callgrind`（或 `gungraun`），确保不破坏 macOS / Windows 编译以及 `wasm32-unknown-unknown` 检查。
2. 在 `crates/rsemu-soc/benches/ci_instr_bench.rs` 中将上述固定负载封装为基准函数：
   - **关键点**：把 ELF 加载与 `SimMachine` 装配放在 `setup` 阶段，仅对稳态执行循环计指令数（避免把文件 I/O 计入仿真器热路径）。
   - 指令预算控制在单用例 Valgrind 下运行 **5 ~ 15 秒**（因 Valgrind 约慢 20~50 倍，单用例取 `200_000 ~ 1_000_000` 目标指令即可获得极高信噪比）。

---

## 4. GitHub Actions 工作流规划

新增 `.github/workflows/perf-bench.yml`：

### 4.1 触发条件
- `pull_request`（针对 `main` 分支，涉及 `crates/rsemu-core/**`、`crates/rsemu-cpu-interp/**`、`crates/rsemu-ip-*/**`、`crates/rsemu-net/**`、`crates/rsemu-soc/**`、`crates/rsemu-peripherals/**` 改动时触发）；
- `push` 到 `main` 分支（用于更新基线）；
- `workflow_dispatch`（支持手动触发）。

### 4.2 执行步骤（`ubuntu-latest`）
1. 安装 `valgrind` 与 `iai-callgrind-runner`（可启用 GitHub Actions cache 加速）；
2. **Step A — 确定性指标门禁**：运行 `perf_bench --release --json pr_metrics.json`，与仓库中追踪的基线文件（如 `benchmarks/baseline_deterministic.json`）对比：
   - 若热路径 `alloc_calls` 超出阈值（或新增意外堆分配），直接标记 Warning / Fail；
   - 若 `events_fired` 或 `quantum_count` 异常暴涨（例如 > +5%），标记告警。
3. **Step B — Valgrind 指令数对比**：
   - 在 PR 上分别对 `base`（或缓存的 `main` 基线）与 `head` 运行 `cargo bench --bench ci_instr_bench`；
   - 将每个场景的 **宿主机指令数变化（%）、L1/L2 Cache Miss 变化、估算周期变化** 生成 Markdown 表格，通过 PR Comment 自动回复到 PR 下方。
4. **告警与拦截阈值建议**：
   - 宿主机指令数变化 **< +2%**：正常通过（绿色）；
   - **+2% ~ +5%**：PR 评论黄标提醒，需人工确认是否合理（例如新增了更精确的硬件行为建模）；
   - **> +5%** 或热路径新增堆分配：红标告警（初期设为软告警观察 2 周，稳定后再改为硬门禁）。

---

## 5. 实施里程碑与验收标准

- [ ] **M1 — 确定性基准 Runner**：实现 `perf_bench`（覆盖 ARM / RISC-V / Xtensa 4 个既有固件），输出指令数、事件数、quantum 数、稳态堆分配次数及归一化比值，并支持 `--json` / `--compare`。
- [ ] **M2 — Valgrind 指令级基准**：接入 `iai-callgrind`（或 `gungraun`），确保 `cargo check --workspace` 与 `cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features` 均通过。
- [ ] **M3 — GitHub Actions 集成**：落地 `.github/workflows/perf-bench.yml`，在 `ubuntu-latest` 上验证连续跑 3 次指令数波动 `< 0.5%`，并能在 PR 中输出清晰的对比报告。
- [ ] **M4 — 多芯片扩展接入（联动主线完成后）**：补充 `bench_multi_chip` 用例，持续监控多芯片调度额外开销（目标 `< 5%`）。
