# esp32c3-wifi-net

Standalone `no_std` RV32IMC Wi-Fi + TCP/IP (`smoltcp` 0.12) firmware binaries for testing `rsemu`'s ESP32-C3 `WIFI_MAC` (`0x6003_3000`) DMA peripheral, virtual AP/STA 802.11 bridge, NAT, and `--net-fwd` port forwarding.

No heap allocator is used: all DMA descriptors, frame queues, and `smoltcp` socket buffers live in static `.bss`.

## Binaries

- **`sta_http`**:
  1. Associates with virtual AP SSID `rsemu-wifi` on channel 1 (Probe -> Open Auth -> Assoc). Prints `STA:ASSOC_OK`.
  2. Obtains an IPv4 lease via `smoltcp` DHCPv4. Prints `STA:DHCP=<ip>`.
  3. Performs an outbound HTTP `GET /` to `127.0.0.1:<port>` (where `<port>` is read from mailbox `0x3FCD_F800`, defaulting to `18080`). Prints `STA:HTTP_RX=<body>`.
  4. Serves HTTP on TCP port `80` (`Hello from ESP32-C3 STA!\n`) for `--net-fwd`. Prints `STA:SERVED_HTTP`.
  5. Writes `0xCAFE_57A0` to `0x3FCD_F000`.

- **`sta_wpa2`**:
  1. Scans for WPA2-PSK AP `rsemu-wpa2` on channel 1 (verifies RSN IE Tag 48 in Probe Resp) and associates with `RSN_IE_WPA2_CCMP_TLV`.
  2. Executes the IEEE 802.11i EAPOL-Key 4-way handshake (`PBKDF2-HMAC-SHA1`, 4096 iterations, passphrase `secret123`, `PRF-384` PTK, HMAC-SHA1-128 MIC verification). On Deauth or MIC failure, prints `WPA2:DEAUTH`, writes `0xDEAD_24A2` to `0x3FCD_F000`, and halts. On success, prints `WPA2:4WAY_OK`.
  3. Encrypts/decrypts all subsequent `smoltcp` Data frames using CCMP (AES-128-CCM).
  4. Obtains an IPv4 lease via DHCPv4 (`WPA2:DHCP=<ip>`), fetches `http://127.0.0.1:<port>/` from mailbox `0x3FCD_F800` (`WPA2:HTTP_RX=<body>`), serves HTTP on TCP port `80` (`Hello from ESP32-C3 WPA2!\n`, `WPA2:SERVED_HTTP`), and writes `0xCAFE_24A2` to `0x3FCD_F000`.

- **`softap_http`**:
  1. Beacons SSID `ESP32-SoftAP` on channel 1 every 100 ms until the virtual STA joins (handles ProbeReq, Open Auth, AssocReq). Prints `SOFTAP:STA_JOINED`.
  2. Replies to DHCPv4 Discover/Request frames (UDP 68 -> 67) leasing `192.168.4.2/24`, gateway/DNS `192.168.4.1`.
  3. Runs `smoltcp` at `192.168.4.1/24` listening on TCP port `80` (`Hello from ESP32-C3 SoftAP!\n`) for `--net-fwd`. Prints `SOFTAP:SERVED_HTTP`.
  4. Writes `0xCAFE_A900` to `0x3FCD_F000`.

## Build

```sh
cd firmware-tests/esp32c3-wifi-net
cargo build --release
```

Outputs:
- `target/riscv32imc-unknown-none-elf/release/sta_http`
- `target/riscv32imc-unknown-none-elf/release/sta_wpa2`
- `target/riscv32imc-unknown-none-elf/release/softap_http`

## Run with `fw_runner`

STA mode (outbound NAT + inbound forwarded HTTP):

```sh
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --bin firmware-tests/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_http \
  --wifi-ap rsemu-wifi \
  --net-fwd 18081:80
```

WPA2-PSK STA mode (4-way handshake + CCMP + DHCP + outbound NAT + inbound forwarded HTTP):

```sh
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --bin firmware-tests/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_wpa2 \
  --wifi-ap rsemu-wpa2 \
  --wifi-password secret123 \
  --net-fwd 18083:80
```

SoftAP mode (virtual STA + inbound forwarded HTTP):

```sh
cargo run -p rsemu-soc --example fw_runner -- \
  --soc esp32c3 \
  --bin firmware-tests/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/softap_http \
  --wifi-join-ap \
  --net-fwd 18082:80
```

## Memory Mailboxes

| Address | Purpose |
| --- | --- |
| `0x3FCD_F000` | Status result (`0xCAFE_57A0` STA OK, `0xCAFE_24A2` WPA2 OK, `0xDEAD_24A2` WPA2 Deauth, `0xCAFE_A900` SoftAP OK, `0xDEAD_BAD0` panic) |
| `0x3FCD_F800` | Target host HTTP port (`u32`; `0` defaults to `18080`) |
| `0x3FCD_FF00` | Initial stack pointer (`sp`, growing downward) |
