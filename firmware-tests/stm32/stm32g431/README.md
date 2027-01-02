# STM32G431 Bare-Metal Verification Suite

Verified against `rsemu` commit `1c972bd` using `/Applications/ARM/bin/arm-none-eabi-gcc` (`10.3.1`, `-mcpu=cortex-m4 -mthumb`) and `target/debug/examples/fw_runner --soc stm32g431`.

## Build

```bash
./firmware-tests/stm32g431/build.sh
```

Outputs `.elf` and `.bin` images under `firmware-tests/stm32g431/build/`.
Each test writes a `test_result_t` mailbox at SRAM `0x20007000` (`magic=0xCAFE0431` on PASS, `0xDEAD0431` on FAIL).

## Run Commands

```bash
RUNNER=target/debug/examples/fw_runner
G=firmware-tests/stm32g431/build

$RUNNER --soc stm32g431 --bin $G/01_boot_rcc_systick.bin --run-ms 15 --dump-mem 0x20007000:64
$RUNNER --soc stm32g431 --bin $G/02_gpio_v2.bin --run-ms 5 --gpio-watch GPIOA --gpio-in GPIOA:2:1 --gpio-in GPIOA:3:0 --gpio-in GPIOB:5:1 --dump-mem 0x20007000:64
$RUNNER --soc stm32g431 --bin $G/03_usart1_v2.bin --run-ms 10 --uart USART1 --uart-rx "G4" --dump-mem 0x20007000:64
$RUNNER --soc stm32g431 --bin $G/04_spi1_v2.bin --run-ms 5 --spi-loopback SPI1 --spi-xor 0xFF --dump-mem 0x20007000:64
$RUNNER --soc stm32g431 --bin $G/05_i2c1_v2_ssd1306.bin --run-ms 10 --ssd1306-i2c I2C1 --dump-mem 0x20007000:64
$RUNNER --soc stm32g431 --bin $G/06_tim2_dma1.bin --run-ms 20 --dump-mem 0x20007000:64 --dump-mem 0x20005100:64
```

## Notes on Verified Issues (`1c972bd`)

- `#1`: `MEM_WRITE_UNMAPPED` does not map MMIO pages on first write (`uc_error::MAP`).
- `#2`: `handle_exc_return` triggers immediately on exception entry (`LR == EXC_RETURN`), preventing all ISRs (`SysTick`, `TIM2`, `DMA1_Ch1`, `USART1`) from executing.
- `#7`: `spi_v2` transmits 16-bit `DR` writes LSB-first even when `CR1.LSBFIRST=0` (MSB-first default).
- `#9`: `DEFAULT_MAX_QUANTUM_INSNS = 65_536` freezes `now_ps` during polling loops, stretching I2C/USART byte times 4–10×.
