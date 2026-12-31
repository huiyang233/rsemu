# STM32F407 Bare-Metal Verification Firmware Suite

Independent verification firmware suite for `rsemu` (`stm32f407`, verified at commit `1c972bd`).

## Toolchain & Runner

- Compiler: `/Applications/ARM/bin/arm-none-eabi-gcc` (`-mcpu=cortex-m4 -mthumb -nostdlib -ffreestanding -O2 -Wall -Wextra`)
- Objcopy: `/Applications/ARM/bin/arm-none-eabi-objcopy`
- Runner: `./target/debug/examples/fw_runner`

## Build

```bash
./firmware-tests/stm32f407/build.sh
```

Note: `diag_*.c` are auxiliary read-before-write / polling diagnostic probes built individually with the same flags to inspect peripheral IP behavior behind `#5` and `#6`.

## Verification Matrix (commit `1c972bd`)

| # | Feature | Firmware | Status | Evidence | Issues |
|---|---|---|---|---|---|
| 1 | Boot, Flash alias (`0x0000_0000`), SRAM, CCM RAM | `01_boot_mem.c` | PASS | `r0=0xcafe0001`, `r1=0`, `r2=4`, `r3=0xa55a1234` | — |
| 2 | RCC F4 PLL (168MHz, APB1=42MHz, APB2=84MHz) + SysTick 1ms + WFI | `02_rcc_systick_wfi.c` | FAIL | `MAP` fault at `pc=0x08000096` (`FLASH_ACR`). With pre-read (`diag_rcc_usart_spi.c`), `cpu_hz=168000000`, `RCC_CFGR=0x940a` | #5, #6, #8 |
| 3 | TIM2 overflow IRQ (IRQ 28, UIF W0C) + PendSV (Exc 14) | `03_tim2_pendsv.c` | FAIL | `PendSV_Handler` never runs (`g_pendsv_cnt=0`), stacked `ret_pc=0x0800010e` loops at `pc=0x080000b4` | #6 |
| 4 | GPIO v2 (`MODER`/`ODR`/`BSRR`/`IDR`) + EXTI0 (`SWIER` + `--exti 0:rising`) | `04_gpio_exti.c` | PARTIAL | `gpio_changes=PA5=1,PA5=0,PA5=1,PA6=1,PA6=0`; fails at `pc=0x08000146` (`NVIC_ISER0` `MAP` fault) | #5, #6 |
| 5 | USART1 v1 polling TX timing + RX echo + TXEIE/TCIE IRQ | `05_usart1.c` | PARTIAL | `MAP` fault at `pc=0x0800019e` (`USART1_BRR`). `diag_rcc_usart_spi.c` passes `PHi` echo + `TXE=0` check, but waits ~390µs instead of ~86.8µs | #5, #6, #8, #10 |
| 6a | SPI1 v1 loopback (`--spi-xor 0xFF`) + BSY timing | `06a_spi1_loopback.c` | PARTIAL | `MAP` fault at `pc=0x080000a4` (`SPI1_CR1`). `diag_rcc_usart_spi.c` passes `r2=0xaaffc35a` + `BSY=1`, but polling stalls 65,536 insns/byte | #5, #8 |
| 6b | ST7789 over SPI1 (`st7789_pixels_written`, `nonzero`, `frame_ready`) | `06b_st7789.c` | PARTIAL | `MAP` fault at `pc=0x08000112`. `diag_st7789_1px.c` passes (`2` pixels, `2` nonzero, `frame_ready=true`), but stalls 65,536 insns/byte | #5, #8 |
| 7 | I2C1 v1 + SSD1306 OLED frame | `07_i2c1_ssd1306.c` | PARTIAL | `MAP` fault at `pc=0x0800018e`. `diag_i2c_ssd1306.c` passes (`bytes=4`, `nonzero=4`, `frame_ready=true`), but stalls per quantum | #5, #8 |
| 8 | DMA2 Stream 0 M2M SRAM copy + TC IRQ (IRQ 56) | `08_dma2_m2m.c` | PARTIAL | `MAP` fault at `pc=0x080001d2` (`NVIC_ISER1`). `diag_dma_adc_poll.c` passes SRAM copy + `TCIF0` W1C, but stalls ~65,536 insns | #5, #6, #8 |
| 9 | ADC1 `SWSTART` (`--adc-in ADC1:5:2345`) + EOC IRQ (IRQ 18) | `09_adc1_swstart.c` | PARTIAL | `MAP` fault at `pc=0x080000e6` (`NVIC_ISER0`). `diag_dma_adc_poll.c` passes `DR=2345` + `EOC` clear on read, but stalls ~65,536 insns | #5, #6, #8 |

## Filed Issues

- [#5](https://github.com/huiyang233/rsemu/issues/5): `[stm32f407/cpu-unicorn] 首次写入未映射 MMIO 页时未调用 map_range_pages 导致 uc_error::MAP 崩溃`
- [#6](https://github.com/huiyang233/rsemu/issues/6): `[stm32f407/cpu-unicorn] handle_exc_return 误判 LR=EXC_RETURN 导致所有 ARM 异常/中断未执行即退栈，且 ICSR 写停止未推进 PC 导致死循环`
- [#8](https://github.com/huiyang233/rsemu/issues/8): `[stm32f407/core-unicorn] emu_start 期间 ctx.now_ps() 冻结且新调度事件未打断量子，导致轮询外设/DMA/ADC 虚耗 65,536 指令量子`
- [#10](https://github.com/huiyang233/rsemu/issues/10): `[stm32f407/fw_runner] --max-insns 模式忽略 StopReason::Fault/Halted，误报 stop_reason=BudgetReached`
