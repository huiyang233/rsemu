# `idf-esp32h2` — ESP-IDF v5.4 (C) Verification Firmware

Staged ESP-IDF C test firmware for `rsemu --soc esp32h2` (96 MHz CPU, 32 MHz XTAL, `PLIC_MX` + `PCR`/`PMU`):
- **Stage 0**: `app_main` entry, `malloc`/`memset`/`free`, `esp_timer_get_time()` + `vTaskDelay(5ms)`.
- **Stage 1**: GPIO8 output + GPIO3 input, UART0 RX `"OK"`, SPI2 polling loopback (XOR `0xFF`), I2C0 write (SSD1306 `@ 0x3C`).
- **Stage 2**: GPTimer 1 ms alarm IRQ (via `PLIC_MX`) + FreeRTOS task/Queue/Semaphore.
- **Stage 3**: `esp_random()` + `esp_efuse_mac_get_default()`.

Result mailbox (`RTC_FAST`): `0x5000_3F00` (`[0]=code`, `[1]=stage_mask`, `[2]=fail_mask`; PASS=`0xCAFE_1D02`).

## Build

```powershell
$env:IDF_TOOLS_PATH = "C:\Espressif"
. C:\Espressif\frameworks\esp-idf\export.ps1
cd firmware-tests\idf-esp32h2
idf.py set-target esp32h2
idf.py build
```

## Run in `rsemu`

```powershell
target\release\examples\fw_runner.exe `
  --soc esp32h2 `
  --bin firmware-tests\idf-esp32h2\build\idf_esp32h2.elf `
  --backend interp `
  --uart UART0 --uart-rx OK `
  --gpio-watch GPIO --gpio-in GPIO:3:1 `
  --spi-loopback SPI2 --spi-xor 0xFF `
  --ssd1306-i2c I2C0 `
  --run-ms 50 `
  --dump-mem 0x50003F00:16
```
