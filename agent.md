# agent.md — rsemu 工程开发与协作规范

> 本文档是 `rsemu` 项目的最高工程约束。所有参与开发、重构、固件测试和提单的开发者与 AI Agent 在动手前必须通读并严格遵守。违反本规范的改动不得合入主分支。

---

## 1. 项目定位与当前阶段边界

### 1.1 项目定位
- `rsemu` 是**多架构、多厂商 MCU 仿真器**，通过“可插拔 CPU 后端 + 按 IP 版本组织的片上外设库 + 声明式 SoC 装配 + 通用板级外设”支持大量芯片。
- **首批聚焦范围**：
  - **STM32 系列（ARM Cortex-M）**：Cortex-M0/M0+/M3/M4/M7/M33。
  - **ESP32 系列（RISC-V）**：ESP32-C3 / ESP32-C6 等 RV32 芯片。
- **架构预留范围**（接口须兼容，暂不强求本阶段实现）：
  - 瑞萨 RA 系列（ARM Cortex-M + 厂商 IP/ICU）。
  - Arduino（ATmega AVR 8-bit 未来可接自定义 CPU 后端；UNO R4/Due/Zero 复用 ARM）。
  - 树莓派 Pico / Pico 2（RP2040 / RP2350 MCU，后续扩展多核接口）。
- **明确排除范围**：
  - 树莓派 3/4/5 等运行 Linux 的 MPU 单板机（需 MMU、EL0-EL3、GIC、64-bit ARM 等全系统建模）不在 `rsemu` 定位内。

### 1.2 当前阶段边界
- **当前优先打牢底层 5 层核心引擎、IP 层与 WASM 兼容性**；旧版 CLI/GUI 已移除，后续将基于新架构重写。
- 任何改动均须保持 workspace 与 `wasm32-unknown-unknown` 编译通过。

---

## 2. 强制五层架构与 Crate 职责红线

所有代码必须严格归属以下五层之一，按“由低到高”单向依赖，禁止跨层穿透与循环依赖：

```text
Layer 5: 板级外设层 (rsemu-peripherals)
         ST7789 / SSD1306 / LED / Button / 虚拟串口 / 传感器
         ▲ 仅通过 rsemu-core 的总线 Trait (SpiSlave / I2cSlave / UartDevice / GpioListener 等) 交互

Layer 4: 片上外设 IP 库 (按厂商 + IP 版本拆分)
         ├── rsemu-ip-stm32:  gpio_v1/v2, usart_v1/v2, spi_v1/v2/v3, i2c_v1/v2,
         │                    tim, rcc, dma_v1/v2, adc, exti, pwr, flash ...
         └── rsemu-ip-esp32:  uart, gpio, spi, i2c, systimer, timg, int_matrix,
                              syscon, efuse, wdt, flash_mmu ...
         ▲ 全部实现统一的 `MmioPeripheral` trait

Layer 3: SoC 装配与地址路由层 (rsemu-soc, 由原 rsemu-targets 演进)
         解析 SoC JSON 与 CMSIS SVD (含 <interrupt>)，动态装配 RAM / Flash / MmioPeripheral / 未建模寄存器后备池

Layer 2: 中断与时钟子系统 (rsemu-core 内定义 Trait，各架构/厂商实现)
         InterruptController (ARM NVIC+SysTick / RISC-V PLIC+CLINT / ESP Interrupt Matrix)
         ClockTree (动态 PLL / 分频 / 多时钟域换算)

Layer 1: 可插拔 CPU 执行后端
         ├── rsemu-cpu-interp:  [唯一优先主后端] 纯 Rust、零 unsafe、原生支持 WASM 的 ARM Cortex-M / RV32IMAC / Xtensa 解释器
         └── rsemu-cpu-unicorn: [已弃用/计划移除，不再维护] 历史遗留 Unicorn/QEMU TCG 后端
         ▲ 全部实现统一的 `CpuBackend` trait
```

### 2.1 目标 Crate 依赖铁律
| Crate | 职责 | 严禁出现的内容 |
| --- | --- | --- |
| `rsemu-core` | 零 C 依赖、原生 WASM 的微内核：时间引擎、事件调度、`AddressSpace`、核心 Trait（`CpuBackend`、`MmioPeripheral`、`InterruptController`、`ClockTree`、`SpiSlave` 等） | **任何厂商名、芯片型号、固定 MMIO 物理地址（如 `0x40023800`）、硬编码地址分段（如 `< 0x4000_0000`）、C/Unicorn 依赖** |
| `rsemu-cpu-interp` | **[唯一优先主后端]** 纯 Rust、零 `unsafe`、WASM 兼容的 ARM Cortex-M / RV32IMAC / Xtensa 解释器 | 任何片上外设寄存器逻辑、厂商特定时钟/复位 hack |
| `rsemu-cpu-unicorn` | **[已弃用/计划移除，不再维护]** 历史遗留 Unicorn ARM Cortex-M / RISC-V 后端 | 不再新增功能或做一致性对拍 |
| `rsemu-ip-stm32` | STM32 通用 IP 模块（按 IP 版本命名，不按单颗芯片复制粘贴） | 板级外设渲染逻辑、GUI/CLI 依赖、硬编码单一芯片实例地址 |
| `rsemu-ip-esp32` | ESP32 RISC-V 通用 IP 模块 | 同上 |
| `rsemu-svd` | CMSIS SVD 解析器（含寄存器、字段、中断号） | 外设行为模拟、特定芯片补丁逻辑 |
| `rsemu-soc` | 读取 SoC 描述 JSON + SVD 并装配完整 `Machine` | 手写某个芯片独有的大段状态机（行为必须下沉到 IP 层） |
| `rsemu-peripherals` | 通用板级外设（显示屏、LED、按键、传感器等） | **任何厂商 IP、CPU 后端、SoC 配置或 MMIO 寄存器地址依赖** |

---

## 3. 时间模型与性能铁律

目标是**虚拟时间周期与片上时钟树 1:1 严格对齐**，同时保持可接受的实时运行速度。

1. **统一全局虚拟时间轴**：
   - 使用 `u64` 纳秒或皮秒（`VirtualClock`）作为唯一时间基准，严禁仅用单个 CPU 周期计数代替多时钟域时间。
   - **严禁任何时间缩放 hack**（如旧代码中的 `systick_reload_divider = 1024` 必须废弃，禁止引入类似魔数）。
2. **离散事件调度器（`EventScheduler`）**：
   - 基于最小堆调度定时器溢出、DMA 完成、带中断/DMA 的外设传输完成等事件。
   - 严禁主循环每步轮询所有外设。
3. **轮询模式必须使用懒惰时间戳（Lazy Evaluation）**：
   - 当外设处于纯轮询模式（未使能中断且未使能 DMA）时，写入数据只更新内部 `done_ns = now_ns + transfer_ns`，在固件读取状态寄存器时比较 `now_ns >= done_ns` 返回标志位。
   - **严禁**为轮询模式下每个字节向全局 `EventScheduler` 插入事件并打断 CPU 执行。
4. **DMA 批量传输与 `WFI` 休眠快进**：
   - DMA 传输应一次批量搬运数据，仅在半传输（HT）和传输完成（TC）时刻调度事件。
   - CPU 执行 `WFI` 进入休眠时，直接将虚拟时间快进到下一挂起事件点，禁止空转指令。
5. **Unicorn 计周期策略（已弃用，历史记录）**：
   - `rsemu-cpu-unicorn` 已标记弃用并计划移除，不再维护，默认统一以 `rsemu-cpu-interp` 为优先主后端。以下约束仅作存量代码参考：
   - 默认路径使用基本块级计数（`HOOK_BLOCK`）统计执行指令数。
   - **严禁**在默认运行路径挂载每指令 `HOOK_CODE`（仅允许在显式开启的诊断/单步追踪模式下使用）。
   - 固件写入影响中断、时钟或关键定时器的 MMIO 寄存器时，应及时中止当前批次并刷新调度预算。
6. **墙钟限速与虚拟时间解耦**：
   - 提供独立的 `RealTimePacer`，支持两种模式：
     - `AsFastAsPossible`：用于自动化测试与 CI，全速运行且结果 100% 确定可复现。
     - `RealTime`：用于实时观察与屏幕刷新演示，将虚拟时间对齐到宿主机墙钟。
   - 宿主机算力不足时允许肉眼慢放，但**绝不允许破坏虚拟时间比例**。

---

## 4. Rust 编码习惯与质量标准

### 4.1 工具链与检查门禁
- 使用 **Rust 2024 Edition**。
- 每次提交前必须通过：
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features`

### 4.2 错误处理
- 库代码统一返回 `Result<T, E>` 并使用 `.map_err(...)` 附带清晰上下文（延续项目约定 `Result<T, String>` 或模块专用错误类型）。
- **非测试代码严禁使用 `unwrap()`、`expect()`、`panic!()`、`todo!()` 崩溃于运行时可恢复输入或固件异常访问**。
- 严禁静默吞掉错误（如 `let _ = ...` 忽略关键状态变更或 I/O 错误）。

### 4.3 并发与安全
- 核心引擎、外设与总线 Trait 要求 `Send`（跨线程共享句柄时要求 `Send + Sync`）。
- 共享状态使用 `Arc<Mutex<_>>` 或明确所有权传递；**禁用 `Rc<RefCell<>>` 和 `static mut`**。
- 尽量避免 `unsafe`；确因 FFI（如 Unicorn 回调）需要使用 `unsafe` 时，必须在紧邻上方写明 `// SAFETY: ...` 不变量说明。

### 4.4 寄存器建模规范
- 每个 IP 模块文件头部必须注释说明：
  - 对应的官方参考手册（STM32 RM / ESP32 TRM）及 IP 版本号。
  - 实现的寄存器偏移表、位域语义及尚未建模的保留功能。
- 必须严格处理访问宽度 `AccessWidth`（8 / 16 / 32-bit）与字节对齐。
- 必须严格区分寄存器位属性：**RW / RO / WO / W1C（写 1 清零）/ W0C（写 0 清零）/ W1S（写 1 置位）/ RC（读清）**。
- 对未建模寄存器或非法位写入，使用 `tracing` 记录**限频**日志（`warn!` / `debug!`），严禁在仿真库中使用 `println!` / `eprintln!`。

### 4.5 模块粒度与文档
- **拒绝上帝文件**：单个 `.rs` 文件建议不超过 **600 行**（现有超长文件重构时按职责拆分）。
- 所有公共 Trait、公共结构体、枚举及关键函数必须编写简洁的 Rustdoc 注释（`///`）。
- 注释写“为什么这样做 / 对应哪条硬件规则”，不写复述代码的废话。

### 4.6 测试组织规范（扁平优先）
1. **默认首选：crate 根目录 `tests/<topic>.rs`**
   - 凡是只依赖 crate 对外 `pub` API 的测试（指令集、外设寄存器、中断/定时器、SoC 装配、双引擎一致性对比等），**一律扁平放到对应 crate 根目录 `tests/` 下，按主题拆文件**（如 `tests/arm_m.rs`、`tests/riscv32.rs`、`tests/peripherals.rs`、`tests/builder.rs`）。
   - 支持 `cargo test --test <topic>` 精准运行，无需新建嵌套子目录或手写 `mod tests;`。
2. **白盒测试（仅当必须访问私有函数/私有字段时）**
   - ≤ ~50 行：直接内联在源码文件底部 `#[cfg(test)] mod tests { ... }`。
   - > ~50 行：目录模块在同目录拆 `tests.rs`（`#[cfg(test)] mod tests;`）；单文件模块在同级拆 `<name>_tests.rs` 并用 `#[cfg(test)] #[path = "<name>_tests.rs"] mod tests;` 挂载。**禁止仅为放测试而新建单文件子目录。**
3. **真实固件端到端测试**
   - 统一存放于仓库根目录 `firmware-tests/` 下，不混入 crate `src/`。

---

## 5. 固件验证与子代理分工规范

### 5.1 固件资产管理（源码 + 预编译成品 + 统一清单）
- `firmware-tests/` 采用**按厂商分组的源码、预编译成品、分片清单与文档一体化**布局，确保未安装交叉编译链的机器也能直接验证模拟器：
  - `firmware-tests/<vendor>/`（如 `stm32/`、`esp32/`）：按厂商归类的裸机 / HAL / SDK 测试固件源码工程。
  - `firmware-tests/manifests/<vendor>.json`：按厂商拆分的机器可读清单（如 `stm32.json`、`esp32.json`），登记全部用例的 `id`、`soc`、`prebuilt`、`source_dir`、`build_output`、`sha256`、`args`、`expect` 与 `status`/`issue`。
  - `firmware-tests/prebuilt/<vendor>/<soc>/*.elf`：经 `--strip-debug` 精简后的最终可运行 ELF（仅保留程序段与符号表，**严禁**使用 `--strip-all` 以免破坏加载器依赖的节头）。
  - `firmware-tests/run_tests.py`：唯一跨平台统一测试入口脚本（纯 Python 3 标准库，支持 Windows / macOS / Linux；支持 `--suite`、`--filter`、`--backend`、`--verify-hash`、`--include-blocked`、`--build-runner`、`--rebuild`、`--sync-prebuilt`）。
  - `firmware-tests/doc/`：`TEST_TASKS.md` 仅维护 **SoC 级别的功能/外设覆盖清单**（`[x]`/`[ ]`）；缺陷与失败现场统一在 GitHub Issues 跟踪，不再保留静态测试报告 Markdown。
- **零环境验证命令（Windows / macOS / Linux）**：
  ```bash
  # Windows 若无 python3 可用 python
  python3 firmware-tests/run_tests.py --suite all --verify-hash
  ```
- **修改测试固件后的强制同步**：任何对 `firmware-tests/` 下测试源码的改动，必须同步执行 `python3 firmware-tests/run_tests.py --rebuild`（或 `--sync-prebuilt`）刷新 `prebuilt/` 与 `manifests/*.json` 中的 `sha256`，并同步更新 `firmware-tests/doc/TEST_TASKS.md`。
- 参考工具链（各平台按 `PATH` 自动发现，Windows/macOS/Linux 亦支持常见默认目录）：
  - ARM C/ASM：`arm-none-eabi-gcc` / `arm-none-eabi-strip`、`cmake` + `ninja` + STM32Cube 源码包
  - Rust 裸机目标：`thumbv7m-none-eabi`、`thumbv7em-none-eabihf`、`riscv32imc-unknown-none-elf`、`riscv32imac-unknown-none-elf`、`cargo +esp`（`xtensa-esp32s3-none-elf`）
  - ESP-IDF：`v5.4.5`（通过 `IDF_PATH` / `IDF_TOOLS_PATH` 指定；Windows 调 `export.bat`，macOS/Linux 调 `export.sh`）

### 5.2 测试固件编写规范（官方 API 优先，裸寄存器须溯源）
1. **官方 SDK / 成熟 HAL 优先**：编写新测试固件时，优先采用官方 SDK 或成熟生态 HAL（STM32Cube HAL + FreeRTOS、ESP-IDF、`esp-hal`、`stm32*xx-hal`、`embassy-*`），**严禁**为了迁就模拟器而手搓魔改或专供仿真器的寄存器序列。
2. **最小化手写 `asm!` 与裸寄存器操作**：除非官方 API 无法覆盖目标底层原语（例如验证特定硬件 FPU 指令、自定义 `SVC`/`PendSV` 异常帧或双核核间启动流程），否则禁止手写汇编或直接读写绝对地址。确需使用 `core::arch::asm!` / 内联汇编时，必须完整声明所有被修改寄存器的 clobber / `out(...)` 约束。
3. **裸寄存器强制手册溯源**：凡是直接操作寄存器地址或汇编指令之处，必须在紧邻注释中写明**官方文档名称、章节号与寄存器名/偏移**，例如：
   - `// RM0090 §30.6.4 USART_CR1 (0x0C)`
   - `// ARMv7-M ARM §B3.2.20 CPACR (0xE000_ED88)`
   - `// ESP32-S3 TRM §19.5`
   以便后续排查时能迅速判定问题是测试固件错误还是模拟器建模偏差。

### 5.3 单芯片功能点验收矩阵
每款被声明支持的芯片，必须由真实编译出的固件逐项验证：
1. **启动与内存**：向量表/复位入口、Flash/SRAM/CCM/IRAM/DRAM 读写与别名映射。
2. **时钟与虚拟时间精度**：RCC/PLL/分频配置、虚拟毫秒与定时器周期误差校验。
3. **中断与低功耗**：外设 IRQ、优先级/嵌套、`WFI` 唤醒与时间快进、RTOS（如 SysTick + PendSV）上下文切换。
4. **GPIO / EXTI**：推挽输出（`ODR` / `BSRR` / 原子置清）、输入注入、外部边沿中断。
5. **UART**：按波特率收发（TX/RX 标志位、轮询与中断模式）、耗时校验。
6. **SPI / I2C 与板级显示**：主从传输时序、状态位、`ST7789` / `SSD1306` 帧缓冲与帧率（FPS）校验。
7. **Timer**：PSC/ARR/CNT 计数、更新事件、中断与基本 PWM 周期。
8. **DMA**：内存到外设 / 外设到内存搬运、HT/TC 中断。
9. **ADC**：单次/连续采样与外部模拟量注入。
10. **ESP32 专项**：RISC-V 中断矩阵（Interrupt Matrix）、`SYSTIMER` / `TIMG`、看门狗（WDT）处理、Flash 映射基础行为。

### 5.4 职责隔离铁律
- **开发 Agent**：负责架构实现、IP 建模、单元测试与代码提交。
- **验证子代理**：独立编写测试固件、执行验证脚本、核对硬件行为与预期。
- **严禁验证子代理为了“让测试通过”而私自修改模拟器核心代码、篡改断言或放宽硬件语义校验。** 发现不符必须记录证据并按第 6 节在 GitHub 提 Issue。

---

## 6. Git 提交与 GitHub Issue 协作规范

### 6.1 Git 提交规范
- 采用 **Conventional Commits** 格式：
  - `feat(core): ...` / `feat(ip-stm32): ...` / `feat(ip-esp32): ...` / `feat(cpu-unicorn): ...`
  - `refactor(soc): ...`
  - `fix(ip-stm32): ...`
  - `test(fw-stm32f407): ...` / `test(fw-esp32c3): ...`
  - `docs: ...`
- 提交要求：
  - 粒度原子化，一次提交只做一件事。
  - **严禁**提交 `.DS_Store`、临时 dump 文件或未说明的二进制垃圾。在 `firmware-tests/manifests/*.json` 登记的 `firmware-tests/prebuilt/` 精简成品 ELF 为受控追踪资产，允许入库；`target/`、`firmware-tests/*/*/build/` 与未登记二进制仍严禁提交。
  - **严禁**覆盖或混入工作区中与当前任务无关的他人改动。
  - **严禁** `git push --force` 或重写共享分支历史。

### 6.2 GitHub Issue 提单协议
- 目标仓库：`huiyang233/rsemu`（使用 `gh issue create`）。
- **提单前必须查重**：先执行 `gh issue list --state open` 检查是否已有同类问题。
- **标题格式**：
  ```text
  [<chip>/<module>] <简明问题描述>
  ```
  示例：`[stm32f407/spi_v1] 轮询模式下连续写 DR 后 TXE 标志位未按波特率延迟置位`
- **正文必填模板**（以便后续修复 Agent 自动接单与验收）：
  ```markdown
  ## 目标芯片与模块
  - 芯片：<例如 STM32F407 / ESP32-C3>
  - 模块/IP：<例如 rsemu-ip-stm32::spi_v1>
  - 关联 commit：<git rev-parse --short HEAD>

  ## 复现方式
  - 固件路径：<firmware-tests/...>
  - 构建命令：<...>
  - 运行命令：<...>

  ## 预期硬件行为
  - <结合官方手册 RM/TRM 描述预期寄存器/时序/中断行为>

  ## 实际行为与证据
  - <日志片段、关键寄存器值、PC 地址、虚拟时间偏差等>

  ## 初步定位（可选）
  - <相关文件与行号，如无把握写“待排查”>

  ## 验收标准
  - [ ] 运行上述复现命令后断言全部通过
  - [ ] 不破坏既有 workspace 单元测试与回归固件
  ```

---

## 7. 红线禁令清单（禁止瞎搞条款）

1. **禁止**在 `rsemu-core` 中按芯片名称或固定物理地址写 `if/match` 特判。
2. **禁止**在非测试代码中使用 `unwrap()` / `expect()` / `panic!()` 或静默吞错。
3. **禁止**引入时间缩放 hack（如固定除数伪造 SysTick / 定时器频率）或轮询模式每字节插入全局事件。
4. **禁止**修改公共 Trait 后不编译、不同步更新全部实现方与 workspace。
5. **禁止**验证子代理为凑测试通过而私自修改模拟器代码或弱化硬件断言。
6. **禁止**无复现固件、无实际命令输出验证的“口头验收”。
7. **禁止**直接无参运行 `python3 tools/gen_socs.py` 覆盖 `configs/soc/esp32/*.json`：ESP32 系列芯片数量少，且清单包含大量手工维护的 Mask ROM stub、EXTMEM Flash MMU 窗口、MSPI/Wi-Fi/PHY/SARADC 外设与 eFuse 配置，不适合批量生成覆盖；需要重新生成 STM32 芯片清单时，**必须**传入 `--stm32-only`（`python3 tools/gen_socs.py --stm32-only`）。
