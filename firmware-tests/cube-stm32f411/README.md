# cube-stm32f411

Official **STM32Cube HAL + FreeRTOS V11.1.0 (C)** end-to-end firmware verification suite for **STM32F411CE** (Cortex-M4F, 100 MHz PLL from HSE 8 MHz, 512 KB Flash, 128 KB SRAM, no CCMRAM, DMAv2, FPU).

## Memory Map & Result Mailbox

- `FLASH`: `0x0800_0000`, `512K`
- `RAM`: `0x2000_0000`, `0x1FF00` (`_estack = 0x2001_FF00`)
- Mailbox at `0x2001_FF00` (16 bytes, `--dump-mem 0x2001FF00:16`):
  - `[0]`: magic (`0xCAFE_411C` ALL_PASS, `0xDEAD_<fail_mask>` FAIL, `0xDEAD_FA01` HardFault/DefaultHandler)
  - `[1]`: `stage_mask` (`0x0F` on ALL_PASS) or `fail_mask`
  - `[2]`: `tim2_irqs | (rtos_switches << 16)`
  - `[3]`: `adc_raw | (exti0_irqs << 16)`

## Build

```powershell
C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe -S firmware-tests\cube-stm32f411 -B firmware-tests\cube-stm32f411\build -G Ninja -DCMAKE_MAKE_PROGRAM=C:\Tools\ninja\ninja.exe -DARM_TOOLCHAIN_BIN=<path-to-arm-gcc-bin>
C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe --build firmware-tests\cube-stm32f411\build
```

## Run in `fw_runner.exe`

```powershell
target\release\examples\fw_runner.exe `
  --soc stm32f411ce `
  --bin firmware-tests\cube-stm32f411\build\cube_stm32f411.elf `
  --backend interp `
  --uart USART1 --uart-rx OK `
  --gpio-watch GPIOA --gpio-in GPIOA:2:1 `
  --spi-loopback SPI1 --spi-xor 0xFF `
  --ssd1306-i2c I2C1 `
  --adc-in ADC1:1:2048 `
  --exti 0:rising `
  --run-ms 50 `
  --dump-mem 0x2001FF00:16
```
