#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)"
CC="/Applications/ARM/bin/arm-none-eabi-gcc"
OBJCOPY="/Applications/ARM/bin/arm-none-eabi-objcopy"
OUT="$DIR/build"
mkdir -p "$OUT"

CFLAGS=(-mcpu=cortex-m4 -mthumb -O2 -g -Wall -Wextra -ffreestanding -nostdlib -nostartfiles -fno-builtin)
LDFLAGS=(-T "$DIR/linker.ld" -nostdlib -lgcc)

TESTS=(
  01_boot_rcc_systick
  02_gpio_v2
  03_usart1_v2
  04_spi1_v2
  05_i2c1_v2_ssd1306
  06_tim2_dma1
  07_adc1_g4
)

for t in "${TESTS[@]}"; do
  "$CC" "${CFLAGS[@]}" "$DIR/startup.c" "$DIR/${t}.c" "${LDFLAGS[@]}" -o "$OUT/${t}.elf"
  "$OBJCOPY" -O binary "$OUT/${t}.elf" "$OUT/${t}.bin"
  echo "built $OUT/${t}.bin"
done
