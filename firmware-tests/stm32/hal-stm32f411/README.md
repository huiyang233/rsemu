# hal-stm32f411

Rust `stm32f4xx-hal` cross-variant firmware verification suite for **STM32F411CE** (Cortex-M4F, 512 KB Flash, 128 KB SRAM, no CCMRAM, `hse_hz = 8 MHz` per `configs/soc/stm32f4/stm32f411ce.json`).

## Memory Map & Result Mailbox

- `FLASH`: `0x0800_0000`, `512K`
- `RAM`: `0x2000_0000`, `0x1FF00` (stack starts at `0x2001_FF00`)
- Mailbox at `0x2001_FF00` (16 bytes, `--dump-mem 0x2001FF00:16`):
  - `[0]`: magic (`0xCAFE_F411` PASS, `0xDEAD_<fail_mask>` FAIL, `0xDEAD_FA01` HardFault/DefaultHandler)
  - `[1]`: `stage_mask` (on PASS) or `fail_mask` (on FAIL)
  - `[2]`: extended count 0 (`TIM2` IRQ count for `irq_timer_fpu`, `0` for `hal-stm32f411`)
  - `[3]`: extended count 1 (`EXTI0` IRQ count for `irq_timer_fpu`, `sysclk_hz` for `hal-stm32f411`)

## Build

```powershell
cd firmware-tests\hal-stm32f411
cargo build --release
```

## Run in `fw_runner.exe`

```powershell
# Basic HAL smoke test
..\..\target\release\examples\fw_runner.exe `
  --soc stm32f411ce `
  --bin target\thumbv7em-none-eabihf\release\hal-stm32f411 `
  --backend interp `
  --uart USART1 --uart-rx OK `
  --gpio-watch GPIOA --gpio-in GPIOA:2:1 `
  --spi-loopback SPI1 --spi-xor 0xFF `
  --ssd1306-i2c I2C1 `
  --run-ms 20 `
  --dump-mem 0x2001FF00:16

# TIM2 1 ms IRQ + FPU + EXTI0 (SWIER + post-run --exti 0:rising) + WFI
..\..\target\release\examples\fw_runner.exe `
  --soc stm32f411ce `
  --bin target\thumbv7em-none-eabihf\release\irq_timer_fpu `
  --backend interp `
  --uart USART1 `
  --gpio-watch GPIOA `
  --exti 0:rising `
  --run-ms 50 `
  --dump-mem 0x2001FF00:16

# Isolated TIM2 (vs SysTick / RM0383 2x APB1) + EXTI0 diagnostic (avoids FPU instructions)
..\..\target\release\examples\fw_runner.exe `
  --soc stm32f411ce `
  --bin target\thumbv7em-none-eabihf\release\tim_exti_check `
  --backend interp `
  --uart USART1 `
  --gpio-watch GPIOA `
  --exti 0:rising `
  --run-ms 25 `
  --dump-mem 0x2001FF00:16
```
