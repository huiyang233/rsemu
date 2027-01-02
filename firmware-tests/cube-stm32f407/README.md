# cube-stm32f407

Official STM32CubeF4 HAL + FreeRTOS Kernel V11.1.0 (`ARM_CM4F`) end-to-end verification firmware for `rsemu` target `stm32f407vg` (Cortex-M4F, 168 MHz, DMAv2, CCMRAM, Bit-Band, FPU).

## Build (Windows PowerShell 5.1)

Requires:
- `arm-none-eabi-gcc` toolchain (pass `-DARM_TOOLCHAIN_BIN=...` or add to `PATH`)
- CMake (`C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe`)
- Ninja (`C:\Tools\ninja\ninja.exe`)
- STM32Cube SDK clones under `C:\ST\STM32Cube\` (`stm32f4xx_hal_driver`, `cmsis_device_f4`, `CMSIS_5`, `FreeRTOS-Kernel`)

```powershell
& "C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe" -S firmware-tests\cube-stm32f407 -B firmware-tests\cube-stm32f407\build -G Ninja -DCMAKE_MAKE_PROGRAM="C:\Tools\ninja\ninja.exe" -DARM_TOOLCHAIN_BIN="C:\ArmToolchain\bin"
& "C:\Tools\cmake\cmake-3.31.6-windows-x86_64\bin\cmake.exe" --build firmware-tests\cube-stm32f407\build
```

## Verify ELF & Run in `rsemu`

```powershell
arm-none-eabi-readelf -h -l firmware-tests\cube-stm32f407\build\cube_stm32f407.elf
arm-none-eabi-size firmware-tests\cube-stm32f407\build\cube_stm32f407.elf

.\target\release\examples\fw_runner.exe `
  --soc stm32f407vg `
  --bin firmware-tests\cube-stm32f407\build\cube_stm32f407.elf `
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

## Stages & Mailbox Layout (`0x2001_FF00`, 16 bytes)

- **Stage 0**: `.data`/`.bss`, CCMRAM RW (`0x1000_0000`), SRAM Bit-Band (`0x2200_0000`), FPU (`CPACR`, `vmla`/`vdiv`/`vsqrt`), HSE 8 MHz → PLL 168 MHz (APB1=42, APB2=84), `HAL_Delay(1)`.
- **Stage 1**: GPIO (`PA1` out, `PA2` in=1), EXTI0 (`SWIER` + kept armed for post-run `--exti 0:rising`), USART1 115200 TX/RX (`"OK"`) + TXE IRQ, SPI1 loopback XOR `0xFF`, I2C1 SSD1306 `@0x3C`.
- **Stage 2 (FreeRTOS `ARM_CM4F`)**: `SVC` first task, `SysTick` 1 kHz, `PendSV` context switching with concurrent FPU tasks (`s0..s1`, `s16..s18`), high/low priority preemption, `xQueue` (8 msgs, sum=36), binary semaphore & mutex, software timer, `taskENTER_CRITICAL` (`BASEPRI`), `vTaskDelay(5)`.
- **Stage 3**: TIM2 1 ms update IRQ (≥3), DMA2 Stream 0 M2M + HT/TC IRQ, DMA2 Stream 7 ch 4 M2P → USART1 DR, ADC1 ch 1 (`==2048`).
- Mailbox `[0]`: `0xCAFE407C` (PASS) / `0xDEAD_<fail_mask>` (FAIL) / `0xDEADFA01` (HardFault).
