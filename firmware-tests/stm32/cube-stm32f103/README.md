# cube-stm32f103

Official STM32Cube HAL + FreeRTOS V11.1.0 (Cortex-M3) end-to-end verification firmware for `stm32f103c8` in `rsemu`.

## Memory Map
- `FLASH`: `0x0800_0000`, 64 KB
- `RAM`: `0x2000_0000`, `0x4F00` (20,224 bytes; top 256 bytes `0x2000_4F00..0x2000_5000` reserved for mailbox)
- `_estack`: `0x2000_4F00`

## Mailbox Layout (`--dump-mem 0x20004F00:16`)
- `[0]` magic: `0xCAFE0103` (PASS), `0xDEAD<fail_mask>` (FAIL), `0xDEADFA01` (HardFault)
- `[1]` `(stage_mask << 16) | (fail_mask & 0xFFFF)`
- `[2]` `(rtos_switches << 16) | (tim2_irq_count & 0xFFFF)`
- `[3]` `(exti0_irq_count << 16) | (adc_raw & 0xFFFF)`

## Build
```powershell
C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe `
  -S firmware-tests\cube-stm32f103 `
  -B firmware-tests\cube-stm32f103\build `
  -G Ninja `
  -DCMAKE_MAKE_PROGRAM=C:\Tools\ninja\ninja.exe `
  -DARM_TOOLCHAIN_BIN=<path-to-arm-none-eabi-bin>
C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe --build firmware-tests\cube-stm32f103\build
```

## Run
```powershell
target\release\examples\fw_runner.exe `
  --soc stm32f103c8 `
  --bin firmware-tests\cube-stm32f103\build\cube_stm32f103.elf `
  --backend interp `
  --uart USART1 --uart-rx OK `
  --gpio-watch GPIOA --gpio-in GPIOA:2:1 `
  --spi-loopback SPI1 --spi-xor 0xFF `
  --ssd1306-i2c I2C1 `
  --adc-in ADC1:1:2048 `
  --exti 0:rising `
  --run-ms 60 `
  --dump-mem 0x20004F00:16
```
