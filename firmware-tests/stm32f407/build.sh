#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)"
CC="/Applications/ARM/bin/arm-none-eabi-gcc"
OBJCOPY="/Applications/ARM/bin/arm-none-eabi-objcopy"
CFLAGS=(-mcpu=cortex-m4 -mthumb -nostdlib -ffreestanding -O2 -Wall -Wextra -T "$DIR/linker.ld")

mkdir -p "$DIR/build"

TESTS=(
    01_boot_mem
    02_rcc_systick_wfi
    03_tim2_pendsv
    04_gpio_exti
    05_usart1
    06a_spi1_loopback
    06b_st7789
    07_i2c1_ssd1306
    08_dma2_m2m
    09_adc1_swstart
    10_usart_rx0_dma_m2p
    11_i2c1_multibyte_read
    12_gpio_exti_pin_irq
)

for t in "${TESTS[@]}"; do
    echo "Building $t..."
    "$CC" "${CFLAGS[@]}" "$DIR/$t.c" -o "$DIR/build/$t.elf"
    "$OBJCOPY" -O binary "$DIR/build/$t.elf" "$DIR/build/$t.bin"
done

echo "All STM32F407 test firmwares built in $DIR/build/"
