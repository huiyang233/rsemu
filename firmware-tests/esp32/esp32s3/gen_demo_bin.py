#!/usr/bin/env python3
"""Generate a runnable flat Xtensa LX7 demo binary for ESP32-S3 in rsemu.

Memory layout (loaded at entry_addr = 0x40378000):
  0x40378000: J 0x40378080 (3B) + 1B pad
  0x40378004: 4-byte-aligned literal pool (precedes all L32R instructions)
  0x40378080: Xtensa LX7 executable code
  data area : null-terminated UART strings + 26-byte 802.11 Broadcast Probe Request

Behavior:
  1. Prints boot banner to UART0 (0x60000000)
  2. Enables GPIO0 output and drives GPIO0 HIGH (LED1 ON)
  3. Copies 802.11 wildcard Probe Request to DRAM, arms TX/RX DMA descriptors,
     configures WIFI_MAC (0x60033000), and triggers TX
  4. Prints "ESP32S3_DEMO:PASS\\n"
  5. Enters heartbeat loop: delays, toggles GPIO0, re-triggers Probe Req, prints heartbeat
"""

from pathlib import Path
import struct

ENTRY = 0x40378000
CODE_START = 0x40378080

UART0_FIFO = 0x60000000
GPIO_BASE = 0x60004000
WIFI_MAC_BASE = 0x60033000

TX_DESC_ADDR = 0x3FC90000
TX_BUF_ADDR = 0x3FC90100
RX_DESC_ADDR = 0x3FC90200
RX_BUF_ADDR = 0x3FC90300
SP_INIT = 0x3FCFFFF0

MAC_BYTES = bytes([0x02, 0x00, 0x12, 0x34, 0x56, 0x57])
MAC_LOW = int.from_bytes(MAC_BYTES[0:4], "little")
MAC_HIGH = int.from_bytes(MAC_BYTES[4:6], "little")

PROBE_FRAME = (
    b"\x40\x00\x00\x00"  # Frame Control (Probe Request) + Duration
    + b"\xff" * 6  # Addr1: broadcast DA
    + MAC_BYTES  # Addr2: SA
    + b"\xff" * 6  # Addr3: broadcast BSSID
    + b"\x00\x00"  # Sequence control
    + b"\x00\x00"  # SSID IE: wildcard (len 0)
)
assert len(PROBE_FRAME) == 26

DESC_EOF = 1 << 30
DESC_OWNER = 1 << 31
TX_DESC_WORD0 = len(PROBE_FRAME) | (len(PROBE_FRAME) << 12) | DESC_EOF | DESC_OWNER
RX_DESC_WORD0 = 512 | DESC_OWNER
DELAY_COUNT = 80000

STR_BANNER = b"=== ESP32-S3 Xtensa LX7 Demo ===\n[S3] Boot OK @ 0x40378000\n\0"
STR_LED = b"[S3] GPIO0 LED ON\n\0"
STR_WIFI_PASS = b"[S3] Wi-Fi Probe Req TX sent\nESP32S3_DEMO:PASS\n\0"
STR_HEARTBEAT = b"[S3] heartbeat\n\0"


def enc_j(offset: int) -> bytes:
    imm18 = (offset - 4) & 0x3FFFF
    w = (imm18 << 6) | 0x06
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def enc_l32r(t: int, pc: int, lit_addr: int) -> bytes:
    base = (pc + 3) & ~3
    assert lit_addr < base and (lit_addr & 3) == 0, (
        f"invalid l32r: pc=0x{pc:08x}, lit=0x{lit_addr:08x}"
    )
    imm16 = ((lit_addr - base) >> 2) & 0xFFFF
    w = (imm16 << 8) | (t << 4) | 0x01
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def enc_l8ui(t: int, s: int, imm8: int) -> bytes:
    w = ((imm8 & 0xFF) << 16) | (s << 8) | (t << 4) | 0x02
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def enc_s8i(t: int, s: int, imm8: int) -> bytes:
    w = ((imm8 & 0xFF) << 16) | (4 << 12) | (s << 8) | (t << 4) | 0x02
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def enc_s32i(t: int, s: int, imm8_words: int) -> bytes:
    w = ((imm8_words & 0xFF) << 16) | (6 << 12) | (s << 8) | (t << 4) | 0x02
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def enc_movi_n(s: int, imm: int) -> bytes:
    assert 0 <= imm <= 95
    t = (imm >> 4) & 0x7
    r = imm & 0xF
    w = (r << 12) | (s << 8) | (t << 4) | 0x0C
    return struct.pack("<H", w)


def enc_addi_n(r: int, s: int, imm: int) -> bytes:
    if imm == -1:
        t = 0
    else:
        assert 1 <= imm <= 15
        t = imm
    w = (r << 12) | (s << 8) | (t << 4) | 0x0B
    return struct.pack("<H", w)


def enc_beqz_n(s: int, offset: int) -> bytes:
    imm6 = offset - 4
    assert 0 <= imm6 <= 63
    hi2 = (imm6 >> 4) & 0x3
    lo4 = imm6 & 0xF
    w = (lo4 << 12) | (s << 8) | (0b10 << 6) | (hi2 << 4) | 0x0C
    return struct.pack("<H", w)


def enc_bnez_n(s: int, offset: int) -> bytes:
    imm6 = offset - 4
    assert 0 <= imm6 <= 63
    hi2 = (imm6 >> 4) & 0x3
    lo4 = imm6 & 0xF
    w = (lo4 << 12) | (s << 8) | (0b11 << 6) | (hi2 << 4) | 0x0C
    return struct.pack("<H", w)


def enc_xor(r: int, s: int, t: int) -> bytes:
    w = (3 << 20) | (r << 12) | (s << 8) | (t << 4)
    return bytes([w & 0xFF, (w >> 8) & 0xFF, (w >> 16) & 0xFF])


def build_image() -> bytes:
    lit_names = [
        "uart0",
        "gpio",
        "wifi",
        "tx_desc",
        "tx_buf",
        "rx_desc",
        "rx_buf",
        "sp_init",
        "mac_low",
        "mac_high",
        "tx_w0",
        "rx_w0",
        "delay",
        "str_banner",
        "str_led",
        "str_wifi_pass",
        "str_heartbeat",
        "probe_frame",
    ]
    lit_addr = {name: ENTRY + 4 + i * 4 for i, name in enumerate(lit_names)}
    assert ENTRY + 4 + len(lit_names) * 4 <= CODE_START

    # Assemble code twice so data addresses are exact.
    code = bytearray()

    def cur_pc() -> int:
        return CODE_START + len(code)

    def emit(b: bytes) -> None:
        code.extend(b)

    def emit_print(str_lit_name: str) -> None:
        # Uses a3 (src ptr), a4 (byte), expects a2 = UART0_FIFO
        emit(enc_l32r(3, cur_pc(), lit_addr[str_lit_name]))
        loop_pc = cur_pc()
        emit(enc_l8ui(4, 3, 0))  # 3B
        emit(enc_beqz_n(4, 10))  # 2B -> skip 3+2+3=8B to done (+10 from beqz_n)
        emit(enc_s32i(4, 2, 0))  # 3B
        emit(enc_addi_n(3, 3, 1))  # 2B
        jmp_pc = cur_pc()
        emit(enc_j(loop_pc - jmp_pc))  # 3B

    # 1. Initialize SP (a1), UART0 base (a2), GPIO base (a5), WIFI_MAC base (a6), LED state (a12)
    emit(enc_l32r(1, cur_pc(), lit_addr["sp_init"]))
    emit(enc_l32r(2, cur_pc(), lit_addr["uart0"]))
    emit(enc_l32r(5, cur_pc(), lit_addr["gpio"]))
    emit(enc_l32r(6, cur_pc(), lit_addr["wifi"]))
    emit(enc_movi_n(12, 1))  # LED state = 1 (ON)

    # 2. Boot banner
    emit_print("str_banner")

    # 3. Enable GPIO0 output (offset 0x20 = word 8) & drive HIGH (offset 0x04 = word 1)
    emit(enc_movi_n(7, 1))
    emit(enc_s32i(7, 5, 8))
    emit(enc_s32i(12, 5, 1))
    emit_print("str_led")

    # 4. Copy 26-byte 802.11 Broadcast Probe Request from IRAM to DRAM TX buffer
    emit(enc_l32r(3, cur_pc(), lit_addr["probe_frame"]))  # src
    emit(enc_l32r(8, cur_pc(), lit_addr["tx_buf"]))  # dst
    emit(enc_movi_n(9, len(PROBE_FRAME)))  # counter = 26
    copy_pc = cur_pc()
    emit(enc_l8ui(4, 3, 0))
    emit(enc_s8i(4, 8, 0))
    emit(enc_addi_n(3, 3, 1))
    emit(enc_addi_n(8, 8, 1))
    emit(enc_addi_n(9, 9, -1))
    emit(enc_beqz_n(9, 5))  # done -> +5 (skip 3B j)
    emit(enc_j(copy_pc - cur_pc()))

    # 5. Populate TX DMA descriptor (word0, buf_ptr, next=0) at TX_DESC_ADDR
    emit(enc_movi_n(0, 0))
    emit(enc_l32r(10, cur_pc(), lit_addr["tx_desc"]))
    emit(enc_l32r(7, cur_pc(), lit_addr["tx_w0"]))
    emit(enc_s32i(7, 10, 0))
    emit(enc_l32r(7, cur_pc(), lit_addr["tx_buf"]))
    emit(enc_s32i(7, 10, 1))
    emit(enc_s32i(0, 10, 2))

    # 6. Populate RX DMA descriptor (word0, buf_ptr, next=0) at RX_DESC_ADDR
    emit(enc_l32r(11, cur_pc(), lit_addr["rx_desc"]))
    emit(enc_l32r(7, cur_pc(), lit_addr["rx_w0"]))
    emit(enc_s32i(7, 11, 0))
    emit(enc_l32r(7, cur_pc(), lit_addr["rx_buf"]))
    emit(enc_s32i(7, 11, 1))
    emit(enc_s32i(0, 11, 2))

    # 7. Configure WIFI_MAC registers & trigger Probe Req TX
    emit(enc_l32r(7, cur_pc(), lit_addr["mac_low"]))
    emit(enc_s32i(7, 6, 0x040 // 4))
    emit(enc_l32r(7, cur_pc(), lit_addr["mac_high"]))
    emit(enc_s32i(7, 6, 0x044 // 4))
    emit(enc_movi_n(7, 1))
    emit(enc_s32i(7, 6, 0x080 // 4))  # REG_CHANNEL = 1
    emit(enc_movi_n(7, 3))
    emit(enc_s32i(7, 6, 0x014 // 4))  # REG_INT_ENA = TX | RX
    emit(enc_s32i(11, 6, 0x088 // 4))  # REG_RX_BASE = rx_desc
    emit(enc_movi_n(7, 1))
    emit(enc_s32i(7, 6, 0x084 // 4))  # REG_RX_CTRL = ENABLE
    emit(enc_s32i(10, 6, 0x0C4 // 4))  # REG_TX_SLOT0_PLCP0 = tx_desc
    emit(enc_s32i(7, 6, 0x0CC // 4))  # REG_TX_SLOT0_START = TRIGGER

    # 8. Print Wi-Fi status + PASS marker
    emit_print("str_wifi_pass")

    # 9. Heartbeat loop: delay -> toggle GPIO0 -> re-arm TX desc & probe -> print heartbeat
    hb_pc = cur_pc()
    emit(enc_l32r(9, cur_pc(), lit_addr["delay"]))
    dly_pc = cur_pc()
    emit(enc_addi_n(9, 9, -1))
    emit(enc_beqz_n(9, 5))
    emit(enc_j(dly_pc - cur_pc()))

    # Flip GPIO0 LED state (a12 ^= 1)
    emit(enc_movi_n(7, 1))
    emit(enc_xor(12, 12, 7))
    emit(enc_s32i(12, 5, 1))

    # Re-arm TX descriptor and send another Probe Req
    emit(enc_l32r(7, cur_pc(), lit_addr["tx_w0"]))
    emit(enc_s32i(7, 10, 0))
    emit(enc_movi_n(7, 1))
    emit(enc_s32i(7, 6, 0x0CC // 4))

    emit_print("str_heartbeat")
    emit(enc_j(hb_pc - cur_pc()))

    # Place data immediately after code, 4-byte aligned.
    while len(code) % 4 != 0:
        code.append(0)
    data_start = CODE_START + len(code)
    data = bytearray()

    def add_data(blob: bytes) -> int:
        while len(data) % 4 != 0:
            data.append(0)
        addr = data_start + len(data)
        data.extend(blob)
        return addr

    str_banner_addr = add_data(STR_BANNER)
    str_led_addr = add_data(STR_LED)
    str_wifi_pass_addr = add_data(STR_WIFI_PASS)
    str_heartbeat_addr = add_data(STR_HEARTBEAT)
    probe_addr = add_data(PROBE_FRAME)

    lit_values = {
        "uart0": UART0_FIFO,
        "gpio": GPIO_BASE,
        "wifi": WIFI_MAC_BASE,
        "tx_desc": TX_DESC_ADDR,
        "tx_buf": TX_BUF_ADDR,
        "rx_desc": RX_DESC_ADDR,
        "rx_buf": RX_BUF_ADDR,
        "sp_init": SP_INIT,
        "mac_low": MAC_LOW,
        "mac_high": MAC_HIGH,
        "tx_w0": TX_DESC_WORD0,
        "rx_w0": RX_DESC_WORD0,
        "delay": DELAY_COUNT,
        "str_banner": str_banner_addr,
        "str_led": str_led_addr,
        "str_wifi_pass": str_wifi_pass_addr,
        "str_heartbeat": str_heartbeat_addr,
        "probe_frame": probe_addr,
    }

    img = bytearray(0x80)
    img[0:3] = enc_j(CODE_START - ENTRY)
    img[3] = 0
    for name in lit_names:
        off = lit_addr[name] - ENTRY
        struct.pack_into("<I", img, off, lit_values[name])

    img.extend(code)
    img.extend(data)
    return bytes(img)


def main() -> None:
    out_path = Path(__file__).resolve().parent / "build" / "esp32s3_demo.bin"
    out_path.parent.mkdir(parents=True, exist_ok=True)
    blob = build_image()
    out_path.write_bytes(blob)
    print(f"wrote {len(blob)} bytes to {out_path}")


if __name__ == "__main__":
    main()
