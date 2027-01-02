# STM32G431CB Cube HAL + FreeRTOS Test Firmware

End-to-end verification firmware for `rsemu` targeting `stm32g431cb` (Cortex-M4F, 170 MHz Boost Range 1, 128 KB Flash, 32 KB SRAM1, v2 peripheral IP generation).

## Stages
- **Stage 0**: Boot / `.data` / `.bss`, FPU math, PWR Boost Range 1 + HSI 16 MHz → PLL 170 MHz + Flash latency, SysTick 1 ms (`HAL_Init` / `HAL_Delay`).
- **Stage 1**: GPIO v2 (`PA1` out, `PA2` in=1), EXTI0 (`SWIER1` + armed for post-run `--exti 0:rising`), USART1(v2) 115200 TX/RX (`"OK"`) + RX IRQ, SPI1(v2) 8-bit loopback XOR `0xFF`, I2C1(v2) SSD1306 `@0x3C`.
- **Stage 2**: FreeRTOS `V11.1.0` (`ARM_CM4F` port, 12 KB heap): `SVC` + `SysTick` + `PendSV` with FPU register integrity across two tasks, priority preemption, `xQueue` (8 msgs order & sum=36), binary semaphore, mutex, software timer, `taskENTER_CRITICAL`, `vTaskDelay(5)`.
- **Stage 3**: TIM2 1 ms update IRQ (≥3 ticks), DMA1 Ch1 M2M + HT/TC IRQ/flags, DMA1 Ch2 M2P to USART1, ADC1(v3) calibration (`ADCAL`) + single conversion (`--adc-in ADC1:1:2048`).

## Result Mailbox (`0x2000_7F00`, 16 bytes)
- `[0]` magic: `0xCAFE_0431` (ALL_PASS), `0xDEAD_<fail_mask>` (FAIL), `0xDEAD_FA01` (HardFault/DefaultHandler), `0xDEAD_BAD0` (RTOS hook fault)
- `[1]` `fail_mask` (or `stage_mask` upper bits)
- `[2]` `(tim2_irq_cnt << 16) | (switch_cnt & 0xFFFF)`
- `[3]` `(exti0_cnt << 16) | (adc_val & 0xFFFF)`

## Build
```powershell
& "C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe" `
  -S firmware-tests\cube-stm32g431 `
  -B firmware-tests\cube-stm32g431\build `
  -G Ninja `
  -DCMAKE_MAKE_PROGRAM="C:\Tools\ninja\ninja.exe" `
  -DARM_TOOLCHAIN_BIN="C:/ArmToolchain/bin"
& "C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe" --build firmware-tests\cube-stm32g431\build
```

## Run
```powershell
target\release\examples\fw_runner.exe `
  --soc stm32g431cb `
  --bin firmware-tests\cube-stm32g431\build\cube_stm32g431.elf `
  --backend interp `
  --uart USART1 --uart-rx OK `
  --gpio-watch GPIOA --gpio-in GPIOA:2:1 `
  --spi-loopback SPI1 --spi-xor 0xFF `
  --ssd1306-i2c I2C1 `
  --adc-in ADC1:1:2048 `
  --exti 0:rising `
  --run-ms 50 `
  --dump-mem 0x20007F00:16
```
