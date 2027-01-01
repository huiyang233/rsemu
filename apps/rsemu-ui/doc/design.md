# `rsemu-ui` 设计规范与架构约定

> **定位**：面向嵌入式固件开发与调试的硬件工作台（基于 `anomalyco/rune` + `rsemu-soc` 纯 Rust `CpuEngine::Interp`），支持深色/浅色主题与中英文双语。

---

## 1. 设计原则与视觉规范

1. **按钮层级分明（禁止满屏硬描边空心框）**
   - **主按钮（Primary）**：实心主题色底 + 高对比度白字 + 无边框（每页 1~2 个，如 `新建板子`、`保存`、`导入`）。
   - **次按钮（Secondary）**：柔和浅填充底色，无刺眼彩色边框，悬停微亮。
   - **危险按钮（Danger）**：柔和淡红底，二次确认或悬停才加深，不滥用红框。
   - **标签/徽章（Badge）**：纯展示状态胶囊，与可点击按钮视觉彻底区分。
2. **拒绝伪控件与无解释缩写**
   - 所有选择器必须使用**真实可展开的下拉列表**（显示全部选项，冲突引脚直接标红），禁止“点一下盲跳下一个值”。
   - 每个配置项必须带清晰标签与简洁语义（如 `I2C 地址 (7-bit)`、`极性`、`片选 CS`），**删除所有无关紧要的页脚说明废话**。
3. **主题一致性**
   - 普通 UI 列表项、卡片、输入框一律使用主题语义色（`panel` / `elevated`），严禁将深色终端背景色（`terminal`）用于亮色模式下的普通列表项。
4. **空闲零绘制**
   - 遵循 [SKILL.md](SKILL.md)：停机/空闲时不请求帧；耗时操作不阻塞 UI 线程；底层核心保持 `wasm32-unknown-unknown` 编译通过。

---

## 2. 左侧四栏目导航（左右双侧边栏均可折叠）

- **`SoC`（芯片库）**
  - 按**厂商分组折叠**（`ST / STM32`、`Espressif / ESP32` 等），支持搜索过滤。
  - **导入芯片 JSON**（替代手工新建填写）：支持拖放或指定 JSON 路径，通过 `SocBuilder::load_config_str` 校验后导入 `configs/soc/<family>/<id>.json`。
  - 支持查看/编辑与二次确认删除。
- **`板子`（两层结构：列表 → 编辑器）**
  - **板子列表页**：扫描 `configs/boards/*.json`（目录为空时自动生成默认示例板），支持 `+ 新建板子`、`编辑`、`进入调试`、`删除`。
  - **板子编辑器页**（三栏结构）：
    - 左：**外设库**（按显示 / 输入 / 传感存储 / 通信分类，覆盖全部 10 种后端已建模外设）。
    - 中：**可视化板子画布**（各元器件以独立外观呈现，点击选中，支持排序与实时冲突提示）。
    - 右：**选中元器件属性面板**（真实下拉菜单配置总线/引脚/地址/极性/颜色等 + 探头开关 + 移除）。
    - 顶部：`← 返回列表` | 板子名称 & 主控芯片下拉 | 冲突统计 | `保存` / `保存并返回`。
- **`调试`（双 Tab + 右侧可折叠 SVD 热力栏）**
  - **顶部控制条**：SVG 彩色图标（绿 `▶` 运行、橙 `⏸` 暂停、红 `■` 停止复位、青 `▶|` 单步）+ 速度档位 + GDB 状态。
  - **Tab 1 `工程与概览`**：工程保存/恢复（`*.rsemu.json`）、固件拖放/路径加载、**直接复用板子编辑器同款可视化板子面板**（实时点按交互）、双向 UART 终端。
  - **Tab 2 `调试与波形`**：反汇编（点击设断点）、Memory Hex、逻辑分析仪（自选引脚通道、边沿触发、协议事件叠加）。
  - **右侧可折叠 `SVD` 侧边栏**：**哪里被访问亮哪里**（读=绿 `R`、写=橙 `W`、读写=青 `RW`）+ 可点击翻转位域 + 核心寄存器切换。
- **`设置`**
  - 主题切换（深色 / 浅色）、语言切换（中文 / English）、侧边栏状态，自动持久化至 `configs/ui_settings.json`。

---

## 3. 元器件独立文件架构 (`apps/rsemu-ui/src/components/`)

每种外设单独维护一个 `.rs` 文件，封装自己的**画布外观样式 + 调试态交互 + 属性配置表单**：

| 文件 | 外设 | 后端对应 |
|---|---|---|
| `ssd1306.rs` | SSD1306 OLED (128×64) | `Ssd1306I2c` |
| `st7789.rs` | ST7789 TFT LCD | `St7789` |
| `led.rs` | LED 指示灯（可选颜色/极性） | `Led` / `GpioListener` |
| `button.rs` | 按键（上拉/下拉） | `Button` / `GpioInputHandle` |
| `potentiometer.rs` | ADC 电位器 | `Potentiometer` / `AdcInputHandle` |
| `uart.rs` | UART 串口接口 | `UartDevice` |
| `spi_flash.rs` | SPI Flash 存储 | `SpiFlash` |
| `spi_loopback.rs` | SPI 回环从机 | `LoopbackSpi` |
| `tmp102.rs` | TMP102 I2C 温度传感器 | `Tmp102` |
| `i2c_eeprom.rs` | I2C EEPROM 存储 | `I2cEeprom` |

---

## 4. 工程与验收约束

- 遵循根目录 [agent.md](../../../agent.md)：`#![forbid(unsafe_code)]`，非测试代码禁止 `unwrap()`/`expect()`/`panic!()`，单文件保持模块化简洁。
- 每次改动须通过：
  1. `rune::Runtime` 无头单元测试
  2. 无头 `--snap` 截图视觉验收（深色中文 + 浅色英文全场景）
  3. `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo check --target wasm32-unknown-unknown -p rsemu-soc --no-default-features`。
