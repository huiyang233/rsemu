# STM32F103 Bare-Metal Verification Suite

Verified against `rsemu` commit `1c972bd` using `/Applications/ARM/bin/arm-none-eabi-gcc` (`10.3.1`, `-mcpu=cortex-m3 -mthumb`) and `target/debug/examples/fw_runner --soc stm32f103`.

## Build

```bash
./firmware-tests/stm32f103/build.sh
```

Outputs `.elf` and `.bin` images under `firmware-tests/stm32f103/build/`.
Each test writes a `test_result_t` mailbox at SRAM `0x20004000` (`magic=0xCAFE0103` on PASS, `0xDEAD0103` on FAIL).

## Run Commands

```bash
RUNNER=target/debug/examples/fw_runner
F=firmware-tests/stm32f103/build

$RUNNER --soc stm32f103 --bin $F/01_boot_rcc_systick.bin --run-ms 15 --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/02_gpio_bitband.bin --run-ms 5 --gpio-watch GPIOA --gpio-in GPIOA:2:1 --gpio-in GPIOA:3:0 --gpio-in GPIOB:5:1 --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/03_usart1.bin --run-ms 10 --uart USART1 --uart-rx "OK" --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/04_spi1.bin --run-ms 5 --spi-loopback SPI1 --spi-xor 0xFF --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/05_i2c1_ssd1306.bin --run-ms 10 --ssd1306-i2c I2C1 --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/06_tim2_irq.bin --run-ms 20 --dump-mem 0x20004000:64
$RUNNER --soc stm32f103 --bin $F/07_dma1_m2m.bin --run-ms 10 --dump-mem 0x20004000:64 --dump-mem 0x20003100:64
```

## Notes on Verified Issues (`1c972bd`)

- `#1`: `MEM_WRITE_UNMAPPED` does not map MMIO pages on first write (`uc_error::MAP`).
- `#2`: `handle_exc_return` triggers immediately on exception entry (`LR == EXC_RETURN`), preventing all ISRs (`SysTick`, `TIM2`, `DMA1_Ch1`, `USART1`) from executing.
- `#3`: `AddressSpace::read()` omits peripheral bit-band alias resolution (`0x42210194`).
- `#4`: `spi_v1` drops the upper byte in 16-bit `DFF` mode.
- `#9`: `DEFAULT_MAX_QUANTUM_INSNS = 65_536` freezes `now_ps` during polling loops, stretching I2C/USART byte times 4–10×.
