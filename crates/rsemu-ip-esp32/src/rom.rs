//! Minimal RV32I Mask ROM function trampolines for ESP32 RISC-V targets.
//!
//! Official `esp-hal` binaries invoke a small set of Mask ROM helpers (such as
//! `ets_delay_us`, `ets_update_cpu_frequency`, `rtc_get_reset_reason`, and
//! `rom_i2c_*`) at fixed `IROM_MASK` addresses (`0x4000_xxxx`). Loading tiny
//! RV32I instruction stubs into those addresses lets unmodified `esp-hal`
//! firmware execute cleanly on virtual hardware.

/// Encodes a named ESP32 Mask ROM stub into little-endian RV32IMC machine code.
///
/// `ret_zero` and `ret_one` fit in 4 bytes (two RV32C instructions) so they can safely
/// occupy 4-byte-spaced ROM vector table entries without overlapping neighbors.
pub fn encode_rom_stub(kind: &str) -> Result<Vec<u8>, String> {
    match kind {
        // c.li a0, 0 (0x4501); c.jr ra (0x8082)
        "ret_zero" | "nop" => Ok(vec![0x01, 0x45, 0x82, 0x80]),
        // c.li a0, 1 (0x4505); c.jr ra (0x8082)
        "ret_one" | "reset_reason" => Ok(vec![0x05, 0x45, 0x82, 0x80]),
        // addi a0, zero, 0xff; ret (8 bytes; caller should jump here if slot < 8 bytes)
        "ret_0xff" => Ok([0x0FF0_0513u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // addi a0, zero, 32; ret (8 bytes; default cache line size in bytes)
        "ret_32" => Ok([0x0200_0513u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // ESP32-C3 Cache_Enable_ICache / Cache_Resume_ICache:
        // sets EXTMEM_ICACHE_CTRL.ICACHE_ENABLE (0x600C_4000 |= 1), clears ICACHE_CTRL1 (0x600C_4004 = 0), returns 0.
        "cache_enable_icache_c3" => Ok([
            0x600C_42B7u32, // lui  t0, 0x600c4
            0x0002_A303u32, // lw   t1, 0(t0)
            0x0013_6313u32, // ori  t1, t1, 1
            0x0062_A023u32, // sw   t1, 0(t0)
            0x0002_A223u32, // sw   zero, 4(t0)
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 Cache_Disable_ICache / Cache_Suspend_ICache:
        // clears EXTMEM_ICACHE_CTRL.ICACHE_ENABLE (0x600C_4000 &= ~1), returns 0.
        "cache_disable_icache_c3" => Ok([
            0x600C_42B7u32, // lui  t0, 0x600c4
            0x0002_A303u32, // lw   t1, 0(t0)
            0xFFE3_7313u32, // andi t1, t1, -2
            0x0062_A023u32, // sw   t1, 0(t0)
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // beq a0, zero, +12; addi a0, a0, -1; bne a0, zero, -4; ret (16 bytes)
        "delay_us" => Ok([
            0x0005_0663u32,
            0xFFF5_0513u32,
            0xFE05_1EE3u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // uint64_t __udivmoddi4(uint64_t n, uint64_t d, uint64_t *rem_p)
        // Pure RV32I 64-bit restoring unsigned divide/modulo (31 instructions, 124 bytes, no stack).
        "udivmoddi4" => Ok([
            0x0000_0293u32,
            0x0000_0313u32,
            0x0005_0E13u32,
            0x0005_8E93u32,
            0x0400_0393u32,
            0x01FE_DF93u32,
            0x001E_9E93u32,
            0x01FE_5F13u32,
            0x01EE_EEB3u32,
            0x001E_1E13u32,
            0x0013_1313u32,
            0x01F2_DF13u32,
            0x01E3_6333u32,
            0x0012_9293u32,
            0x01F2_E2B3u32,
            0x02D3_6063u32,
            0x00D3_1463u32,
            0x00C2_EC63u32,
            0x00C2_BF33u32,
            0x40C2_82B3u32,
            0x40D3_0333u32,
            0x41E3_0333u32,
            0x001E_6E13u32,
            0xFFF3_8393u32,
            0xFA03_9AE3u32,
            0x0007_0663u32,
            0x0057_2023u32,
            0x0067_2223u32,
            0x000E_0513u32,
            0x000E_8593u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // uint64_t __udivdi3(uint64_t n, uint64_t d) -> sets a4 = 0 and falls into udivmoddi4.
        "udivdi3" => {
            let mut out = 0x0000_0713u32.to_le_bytes().to_vec(); // addi a4, zero, 0
            out.extend(encode_rom_stub("udivmoddi4")?);
            Ok(out)
        }
        // uint64_t __umoddi3(uint64_t n, uint64_t d) -> returns remainder in a0:a1.
        "umoddi3" => {
            // addi sp, sp, -16; addi a4, sp, 0; jal ra, +16(udivmoddi4); lw a0, 0(sp); lw a1, 4(sp); addi sp, sp, 16; ret
            let mut out = Vec::new();
            for w in [
                0xFF01_0113u32, // addi sp, sp, -16
                0x0001_0713u32, // addi a4, sp, 0
                0x00C0_00EFu32, // jal ra, +12 -> actually call with ra saved!
            ] {
                out.extend_from_slice(&w.to_le_bytes());
            }
            // Wait: save ra at sp+8! Do clean 8-word wrapper:
            out.clear();
            let wrap = [
                0xFF01_0113u32, // 0: addi sp, sp, -16
                0x0011_2423u32, // 4: sw ra, 8(sp)
                0x0001_0713u32, // 8: addi a4, sp, 0
                0x0180_00EFu32, // 12: jal ra, +24 -> 36 (udivmoddi4)
                0x0001_2503u32, // 16: lw a0, 0(sp)
                0x0041_2583u32, // 20: lw a1, 4(sp)
                0x0081_2083u32, // 24: lw ra, 8(sp)
                0x0101_0113u32, // 28: addi sp, sp, 16
                0x0000_8067u32, // 32: ret
            ];
            for w in wrap {
                out.extend_from_slice(&w.to_le_bytes());
            }
            out.extend(encode_rom_stub("udivmoddi4")?);
            Ok(out)
        }
        // RV32M 32-bit div/mod stubs (8 bytes each): op=0x33, f7=0x01, rd=a0(10), rs1=a0(10), rs2=a1(11)
        "udivsi3" => Ok([0x02B5_5533u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        "umodsi3" => Ok([0x02B5_7533u32, 0x0000_8067u32] // remu a0, a0, a1; ret
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        "divsi3" => Ok([0x02B5_4533u32, 0x0000_8067u32] // div a0, a0, a1; ret
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        "modsi3" => Ok([0x02B5_6533u32, 0x0000_8067u32] // rem a0, a0, a1; ret
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // void *memset(void *dst, int c, size_t n) (28 bytes)
        "memset" => Ok([
            0x0005_0293u32,
            0x0006_0A63u32,
            0x00B2_8023u32,
            0x0012_8293u32,
            0xFFF6_0613u32,
            0xFE06_18E3u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // void *memcpy(void *dst, const void *src, size_t n) (36 bytes)
        "memcpy" => Ok([
            0x0005_0293u32,
            0x0006_0E63u32,
            0x0005_C303u32,
            0x0062_8023u32,
            0x0012_8293u32,
            0x0015_8593u32,
            0xFFF6_0613u32,
            0xFE06_14E3u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // void *memmove(void *dst, const void *src, size_t n) (88 bytes, overlap-safe)
        "memmove" => Ok([
            0x0406_0A63u32,
            0x02B5_6A63u32,
            0x04B5_0663u32,
            0x00C5_82B3u32,
            0x0255_7463u32,
            0x00C5_02B3u32,
            0x00C5_83B3u32,
            0xFFF2_8293u32,
            0xFFF3_8393u32,
            0x0003_C303u32,
            0x0062_8023u32,
            0xFFF6_0613u32,
            0xFE06_16E3u32,
            0x0000_8067u32,
            0x0005_0293u32,
            0x0005_C303u32,
            0x0062_8023u32,
            0x0012_8293u32,
            0x0015_8593u32,
            0xFFF6_0613u32,
            0xFE06_16E3u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int memcmp(const void *s1, const void *s2, size_t n) (48 bytes)
        "memcmp" => Ok([
            0x0206_0063u32,
            0x0005_4283u32,
            0x0005_C303u32,
            0x0062_9E63u32,
            0x0015_0513u32,
            0x0015_8593u32,
            0xFFF6_0613u32,
            0xFE06_12E3u32,
            0x0000_0513u32,
            0x0000_8067u32,
            0x4062_8533u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int ets_printf(const char *fmt, ...) -> c.li a0, 0; c.jr ra (4 bytes)
        "ets_printf" => Ok(vec![0x01, 0x45, 0x82, 0x80]),
        // char *strcpy(char *dst, const char *src) (28 bytes)
        "strcpy" => Ok([
            0x0005_0293u32, // addi t0, a0, 0
            0x0005_C303u32, // lbu  t1, 0(a1)
            0x0062_8023u32, // sb   t1, 0(t0)
            0x0012_8293u32, // addi t0, t0, 1
            0x0015_8593u32, // addi a1, a1, 1
            0xFE03_18E3u32, // bne  t1, zero, -16
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // char *strncpy(char *dst, const char *src, size_t n) (56 bytes)
        "strncpy" => Ok([
            0x0005_0293u32, // addi t0, a0, 0
            0x0206_0863u32, // beq  a2, zero, +48 (done)
            0x0005_C303u32, // lbu  t1, 0(a1)
            0x0062_8023u32, // sb   t1, 0(t0)
            0x0012_8293u32, // addi t0, t0, 1
            0x0015_8593u32, // addi a1, a1, 1
            0xFFF6_0613u32, // addi a2, a2, -1
            0xFE03_14E3u32, // bne  t1, zero, -24 (copy)
            0x0006_0A63u32, // beq  a2, zero, +20 (done)
            0x0002_8023u32, // sb   zero, 0(t0)
            0x0012_8293u32, // addi t0, t0, 1
            0xFFF6_0613u32, // addi a2, a2, -1
            0xFF1F_F06Fu32, // jal  zero, -16 (pad)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int strncmp(const char *s1, const char *s2, size_t n) (52 bytes)
        "strncmp" => Ok([
            0x0206_0263u32, // beq  a2, zero, +36 (ret_zero)
            0x0005_4283u32, // lbu  t0, 0(a0)
            0x0005_C303u32, // lbu  t1, 0(a1)
            0x0262_9063u32, // bne  t0, t1, +32 (diff)
            0x0002_8A63u32, // beq  t0, zero, +20 (ret_zero)
            0x0015_0513u32, // addi a0, a0, 1
            0x0015_8593u32, // addi a1, a1, 1
            0xFFF6_0613u32, // addi a2, a2, -1
            0xFE1F_F06Fu32, // jal  zero, -32 (loop)
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
            0x4062_8533u32, // sub  a0, t0, t1
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // uint32_t __bswapsi2(uint32_t x) (48 bytes)
        "bswapsi2" => Ok([
            0x0185_1293u32, // slli t0, a0, 24
            0x0185_5313u32, // srli t1, a0, 24
            0x0062_E2B3u32, // or   t0, t0, t1
            0x0105_5313u32, // srli t1, a0, 16
            0x0FF3_7313u32, // andi t1, t1, 0xff
            0x0083_1313u32, // slli t1, t1, 8
            0x0062_E2B3u32, // or   t0, t0, t1
            0x0085_5313u32, // srli t1, a0, 8
            0x0FF3_7313u32, // andi t1, t1, 0xff
            0x0103_1313u32, // slli t1, t1, 16
            0x0062_E533u32, // or   a0, t0, t1
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int __ctzsi2(uint32_t x) -> 32 if x == 0 (44 bytes)
        "ctzsi2" => Ok([
            0x0205_0263u32, // beq  a0, zero, +36 (ret_32)
            0x0000_0293u32, // addi t0, zero, 0
            0x0015_7313u32, // andi t1, a0, 1
            0x0003_1863u32, // bne  t1, zero, +16 (done)
            0x0015_5513u32, // srli a0, a0, 1
            0x0012_8293u32, // addi t0, t0, 1
            0xFF1F_F06Fu32, // jal  zero, -16 (loop)
            0x0002_8513u32, // addi a0, t0, 0
            0x0000_8067u32, // ret
            0x0200_0513u32, // addi a0, zero, 32
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int __ffssi2(int x) -> 1-based LSB index, 0 if x == 0 (44 bytes)
        "ffssi2" => Ok([
            0x0205_0263u32, // beq  a0, zero, +36 (ret_zero)
            0x0010_0293u32, // addi t0, zero, 1
            0x0015_7313u32, // andi t1, a0, 1
            0x0003_1863u32, // bne  t1, zero, +16 (done)
            0x0015_5513u32, // srli a0, a0, 1
            0x0012_8293u32, // addi t0, t0, 1
            0xFF1F_F06Fu32, // jal  zero, -16 (loop)
            0x0002_8513u32, // addi a0, t0, 0
            0x0000_8067u32, // ret
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        other => Err(format!("unknown ESP32 ROM stub kind '{other}'")),
    }
}
