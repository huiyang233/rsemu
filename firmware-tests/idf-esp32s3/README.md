# `idf-esp32s3` — ESP-IDF v5.4 (C) Dual-Core SMP Verification Firmware

Staged ESP-IDF C test firmware for `rsemu --soc esp32s3` (Xtensa LX7 dual-core SMP, `CONFIG_FREERTOS_UNICORE=n`):
- **Stage 0**: `app_main` entry, `malloc`/`memset`/`free`, `esp_timer_get_time()` + `vTaskDelay(5ms)`.
- **Stage 1**: GPIO8 output + GPIO3 input, UART0 RX `"OK"`, SPI2 polling loopback (XOR `0xFF`).
- **Stage 2**: GPTimer 1 ms alarm IRQ + **FreeRTOS Dual-Core SMP Scheduling**:
  - `xTaskCreatePinnedToCore` on Core 0 and Core 1 (verifying `xPortGetCoreID()`)
  - 2 unpinned `tskNO_AFFINITY` tasks
  - 16-round cross-core `xQueue` ping-pong
  - `portMUX_TYPE` spinlock critical-section counter stress (200×2 = 400)
- **Stage 3**: `esp_random()` + `esp_efuse_mac_get_default()`.

Result mailbox (`RTC_FAST`): `0x600F_FF00` (`[0]=code`, `[1]=stage_mask`, `[2]=fail_mask`; PASS=`0xCAFE_1D53`).

## Build

```powershell
$env:IDF_TOOLS_PATH = "C:\Espressif"
. C:\Espressif\frameworks\esp-idf\export.ps1
cd firmware-tests\idf-esp32s3
idf.py set-target esp32s3
idf.py build
```

## Run in `rsemu`

```powershell
target\release\examples\fw_runner.exe `
  --soc esp32s3 `
  --bin firmware-tests\idf-esp32s3\build\idf_esp32s3.elf `
  --backend interp `
  --uart UART0 --uart-rx OK `
  --gpio-watch GPIO --gpio-in GPIO:3:1 `
  --spi-loopback SPI2 --spi-xor 0xFF `
  --run-ms 50 `
  --dump-mem 0x600FFF00:16
```
