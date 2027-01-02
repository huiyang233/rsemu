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
        // addi a0, zero, 96; ret (8 bytes; ESP32-H2 CPU frequency in MHz)
        "ret_96" => Ok([0x0600_0513u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // addi a0, zero, 160; ret (8 bytes; ESP32-C3/C6 CPU frequency in MHz)
        "ret_160" => Ok([0x0A00_0513u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // ESP32-C3 intr_matrix_set(cpu_no=a0, model_num=a1, intr_num=a2):
        // *(u32 *)(0x600C_2000 + a1 * 4) = a2; return 0.
        "intr_matrix_set_c3" => Ok([
            0x0025_9293u32, // slli t0, a1, 2
            0x600C_2337u32, // lui  t1, 0x600c2
            0x0062_82B3u32, // add  t0, t0, t1
            0x00C2_A023u32, // sw   a2, 0(t0)
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / ESP32-H2 intr_matrix_set(cpu_no=a0, model_num=a1, intr_num=a2):
        // *(u32 *)(0x6001_0000 + a1 * 4) = a2; return 0.
        "intr_matrix_set_c6" => Ok([
            0x0025_9293u32, // slli t0, a1, 2
            0x6001_0337u32, // lui  t1, 0x60010
            0x0062_82B3u32, // add  t0, t0, t1
            0x00C2_A023u32, // sw   a2, 0(t0)
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ets_intr_lock(): csrci mstatus, 8; ret
        "ets_intr_lock" => Ok([0x3004_7073u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // ets_intr_unlock(): csrsi mstatus, 8; ret
        "ets_intr_unlock" => Ok([0x3004_6073u32, 0x0000_8067u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()),
        // Minimal ets_printf(fmt=a0, ...): writes raw fmt string bytes to UART0 FIFO (0x6000_0000)
        // for early-boot diagnostic visibility, returns 0.
        "ets_printf_uart0" => Ok([
            0x6000_02B7u32, // lui  t0, 0x60000
            0x0005_4303u32, // lbu  t1, 0(a0)
            0x0003_0863u32, // beq  t1, zero, +16
            0x0062_8023u32, // sb   t1, 0(t0)
            0x0015_0513u32, // addi a0, a0, 1
            0xFF1F_F06Fu32, // jal  zero, -16
            0x0000_0513u32, // addi a0, zero, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 esprv_intc_int_enable(mask=a0): *(0x600C_2104) |= a0
        "esprv_int_enable_c3" => Ok([
            0x600C_22B7u32, // lui t0, 0x600c2
            0x1042_A303u32, // lw  t1, 0x104(t0)
            0x00A3_6333u32, // or  t1, t1, a0
            0x1062_A223u32, // sw  t1, 0x104(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 esprv_intc_int_disable(mask=a0): *(0x600C_2104) &= ~a0
        "esprv_int_disable_c3" => Ok([
            0x600C_22B7u32, // lui  t0, 0x600c2
            0x1042_A303u32, // lw   t1, 0x104(t0)
            0xFFF5_4393u32, // xori t2, a0, -1
            0x0073_7333u32, // and  t1, t1, t2
            0x1062_A223u32, // sw   t1, 0x104(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 esprv_intc_int_set_priority(num=a0, prio=a1): *(0x600C_2114 + a0*4) = a1
        "esprv_int_set_priority_c3" => Ok([
            0x0025_1293u32, // slli t0, a0, 2
            0x600C_2337u32, // lui  t1, 0x600c2
            0x0062_82B3u32, // add  t0, t0, t1
            0x10B2_AA23u32, // sw   a1, 0x114(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 esprv_intc_int_set_threshold(thresh=a0): *(0x600C_2194) = a0
        "esprv_int_set_threshold_c3" => Ok([
            0x600C_22B7u32, // lui t0, 0x600c2
            0x18A2_AA23u32, // sw  a0, 0x194(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C3 esprv_intc_int_set_type(num=a0, type=a1): bit a0 of 0x600C_2108
        "esprv_int_set_type_c3" => Ok([
            0x600C_22B7u32, // lui  t0, 0x600c2
            0x1082_A303u32, // lw   t1, 0x108(t0)
            0x0010_0393u32, // addi t2, zero, 1
            0x00A3_93B3u32, // sll  t2, t2, a0
            0x0005_8663u32, // beq  a1, zero, +12
            0x0073_6333u32, // or   t1, t1, t2
            0x00C0_006Fu32, // jal  zero, +12
            0xFFF3_C393u32, // xori t2, t2, -1
            0x0073_7333u32, // and  t1, t1, t2
            0x1062_A423u32, // sw   t1, 0x108(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 esprv_intc_int_enable(mask=a0): *(0x2000_1000) |= a0
        "esprv_int_enable_c6" => Ok([
            0x2000_12B7u32, // lui t0, 0x20001
            0x0002_A303u32, // lw  t1, 0(t0)
            0x00A3_6333u32, // or  t1, t1, a0
            0x0062_A023u32, // sw  t1, 0(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 esprv_intc_int_disable(mask=a0): *(0x2000_1000) &= ~a0
        "esprv_int_disable_c6" => Ok([
            0x2000_12B7u32, // lui  t0, 0x20001
            0x0002_A303u32, // lw   t1, 0(t0)
            0xFFF5_4393u32, // xori t2, a0, -1
            0x0073_7333u32, // and  t1, t1, t2
            0x0062_A023u32, // sw   t1, 0(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 esprv_intc_int_set_priority(num=a0, prio=a1): *(0x2000_1010 + a0*4) = a1
        "esprv_int_set_priority_c6" => Ok([
            0x0025_1293u32, // slli t0, a0, 2
            0x2000_1337u32, // lui  t1, 0x20001
            0x0062_82B3u32, // add  t0, t0, t1
            0x00B2_A823u32, // sw   a1, 0x10(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 esprv_intc_int_set_threshold(thresh=a0): *(0x2000_1090) = a0
        "esprv_int_set_threshold_c6" => Ok([
            0x2000_12B7u32, // lui t0, 0x20001
            0x08A2_A823u32, // sw  a0, 0x90(t0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 esprv_intc_int_set_type(num=a0, type=a1): bit a0 of 0x2000_1004
        "esprv_int_set_type_c6" => Ok([
            0x2000_12B7u32, // lui  t0, 0x20001
            0x0042_A303u32, // lw   t1, 4(t0)
            0x0010_0393u32, // addi t2, zero, 1
            0x00A3_93B3u32, // sll  t2, t2, a0
            0x0005_8663u32, // beq  a1, zero, +12
            0x0073_6333u32, // or   t1, t1, t2
            0x00C0_006Fu32, // jal  zero, +12
            0xFFF3_C393u32, // xori t2, t2, -1
            0x0073_7333u32, // and  t1, t1, t2
            0x0062_A223u32, // sw   t1, 4(t0)
            0x0000_8067u32, // ret
        ]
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
        // div_t div(int numer, int denom) / ldiv: returns quot in a0, rem in a1 (16 bytes)
        "libc_div" => Ok([
            0x02B5_42B3u32, // div  t0, a0, a1
            0x02B5_65B3u32, // rem  a1, a0, a1
            0x0002_8513u32, // addi a0, t0, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // size_t strlen(const char *s) (28 bytes)
        "strlen" => Ok([
            0x0005_0293u32,
            0x0002_C303u32,
            0x0003_0663u32,
            0x0012_8293u32,
            0xFF5F_F06Fu32,
            0x40A2_8533u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int strcmp(const char *s1, const char *s2) (36 bytes)
        "strcmp" => Ok([
            0x0005_4283u32,
            0x0005_C303u32,
            0x0062_9A63u32,
            0x0002_8863u32,
            0x0015_0513u32,
            0x0015_8593u32,
            0xFE9F_F06Fu32,
            0x4062_8533u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int __clzsi2(uint32_t x) (40 bytes)
        "clzsi2" => Ok([
            0x0000_0293u32,
            0x0005_0E63u32,
            0x0005_4863u32,
            0x0015_1513u32,
            0x0012_8293u32,
            0xFF5F_F06Fu32,
            0x0002_8513u32,
            0x0000_8067u32,
            0x0200_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int __popcountsi2(uint32_t x) (32 bytes)
        "popcountsi2" => Ok([
            0x0000_0293u32,
            0x0005_0A63u32,
            0x0015_7313u32,
            0x0062_82B3u32,
            0x0015_5513u32,
            0xFF1F_F06Fu32,
            0x0002_8513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // void *memchr(const void *s, int c, size_t n) (40 bytes)
        "memchr" => Ok([
            0x0FF5_F593u32,
            0x0006_0C63u32,
            0x0005_4283u32,
            0x00B2_8C63u32,
            0x0015_0513u32,
            0xFFF6_0613u32,
            0xFEDF_F06Fu32,
            0x0000_0513u32,
            0x0000_8067u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // char *strchr(const char *s, int c) (36 bytes)
        "strchr" => Ok([
            0x0FF5_F593u32,
            0x0005_4283u32,
            0x00B2_8C63u32,
            0x0002_8663u32,
            0x0015_0513u32,
            0xFF1F_F06Fu32,
            0x0000_0513u32,
            0x0000_8067u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // size_t strnlen(const char *s, size_t maxlen) (36 bytes)
        "strnlen" => Ok([
            0x0005_0293u32,
            0x0005_8C63u32,
            0x0002_C303u32,
            0x0003_0863u32,
            0x0012_8293u32,
            0xFFF5_8593u32,
            0xFEDF_F06Fu32,
            0x40A2_8533u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // void bzero(void *s, size_t n) (24 bytes)
        "bzero" => Ok([
            0x0005_8A63u32,
            0x0005_0023u32,
            0x0015_0513u32,
            0xFFF5_8593u32,
            0xFF1F_F06Fu32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_register(start=a0, size=a1) -> handle
        "multi_heap_register" => Ok([
            0x0200_0293u32,
            0x0255_E463u32,
            0x00B5_0333u32,
            0x0075_0513u32,
            0xFF85_7513u32,
            0x0105_0393u32,
            0x0063_FA63u32,
            0x0075_2023u32,
            0x0065_2223u32,
            0x0005_2423u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_malloc(handle=a0, size=a1) -> ptr
        "multi_heap_malloc" => Ok([
            0x0205_0C63u32,
            0x0205_8A63u32,
            0x0075_8293u32,
            0xFF82_F293u32,
            0x0005_2303u32,
            0x0045_2383u32,
            0x0083_0E13u32,
            0x005E_0EB3u32,
            0x01CE_EC63u32,
            0x01D3_EA63u32,
            0x0053_2023u32,
            0x01D5_2023u32,
            0x000E_0513u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_aligned_alloc_impl_offs(handle=a0, size=a1, align=a2, offs=a3)
        "multi_heap_aligned_alloc_offs" => Ok([
            0x0605_0263u32,
            0x0605_8063u32,
            0x0080_0293u32,
            0x0056_7463u32,
            0x0080_0613u32,
            0x0075_8293u32,
            0xFF82_F293u32,
            0x0005_2303u32,
            0x0045_2383u32,
            0x0083_0E13u32,
            0x00DE_0E33u32,
            0xFFF6_0E93u32,
            0x01DE_0E33u32,
            0xFFFE_CE93u32,
            0x01DE_7E33u32,
            0x40DE_0E33u32,
            0x005E_0EB3u32,
            0x007E_8E93u32,
            0xFF8E_FE93u32,
            0x01CE_EC63u32,
            0x01D3_EA63u32,
            0xFE5E_2C23u32,
            0x01D5_2023u32,
            0x000E_0513u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_aligned_alloc_impl(handle=a0, size=a1, align=a2)
        "multi_heap_aligned_alloc" => {
            let mut out = 0x0000_0693u32.to_le_bytes().to_vec(); // addi a3, zero, 0
            out.extend(encode_rom_stub("multi_heap_aligned_alloc_offs")?);
            Ok(out)
        }
        // ESP32-C6 / H2 ROM multi_heap_realloc(handle=a0, p=a1, size=a2) -> new_p
        "multi_heap_realloc" => Ok([
            0x0605_0463u32,
            0x0606_0263u32,
            0x0076_0293u32,
            0xFF82_F293u32,
            0x0005_2303u32,
            0x0045_2383u32,
            0x0083_0E13u32,
            0x005E_0EB3u32,
            0x05CE_E463u32,
            0x05D3_E263u32,
            0x0053_2023u32,
            0x01D5_2023u32,
            0x0205_8863u32,
            0xFF85_A303u32,
            0x0053_6463u32,
            0x0002_8313u32,
            0x000E_0393u32,
            0x0003_0E63u32,
            0x0005_CE83u32,
            0x01D3_8023u32,
            0x0015_8593u32,
            0x0013_8393u32,
            0xFFF3_0313u32,
            0xFE9F_F06Fu32,
            0x000E_0513u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_free_size / multi_heap_minimum_free_size
        "multi_heap_free_size" => Ok([
            0x0005_0A63u32,
            0x0005_2283u32,
            0x0045_2303u32,
            0x4053_0533u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM multi_heap_get_allocated_size(handle=a0, p=a1)
        "multi_heap_get_allocated_size" => Ok([
            0x0005_8663u32,
            0xFF85_A503u32,
            0x0000_8067u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_set_tick_rate_ops(hal=a0, ops=a1):
        // copies ops->ticks_to_us and ops->us_to_ticks into hal+4 and hal+8.
        "systimer_hal_set_tick_rate_ops" => Ok([
            0x0005_A283u32, // lw  t0, 0(a1)
            0x0045_A303u32, // lw  t1, 4(a1)
            0x0055_2223u32, // sw  t0, 4(a0)
            0x0065_2423u32, // sw  t1, 8(a0)
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_get_counter_value(hal=a0, counter_id=a1) -> u64
        "systimer_hal_get_counter_value" => Ok([
            0x0005_2283u32,
            0x0025_9313u32,
            0x0062_83B3u32,
            0x4000_0E37u32,
            0x01C3_A223u32,
            0x0035_9313u32,
            0x0062_83B3u32,
            0x0403_A583u32,
            0x0443_A503u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_get_time(hal=a0, counter_id=a1) -> u64 us
        "systimer_hal_get_time" => Ok([
            0x0005_2283u32,
            0x0025_9313u32,
            0x0062_83B3u32,
            0x4000_0E37u32,
            0x01C3_A223u32,
            0x0035_9313u32,
            0x0062_83B3u32,
            0x0403_A583u32,
            0x0443_A503u32,
            0x0045_5513u32,
            0x01C5_9E13u32,
            0x01C5_6533u32,
            0x0045_D593u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_set_alarm_period(hal=a0, alarm_id=a1, period_us=a2)
        "systimer_hal_set_alarm_period" => Ok([
            0x0005_2283u32,
            0x0180_0313u32,
            0x40B3_0333u32,
            0x0010_0393u32,
            0x0063_93B3u32,
            0x0002_AE03u32,
            0xFFF3_CE93u32,
            0x01DE_7E33u32,
            0x01C2_A023u32,
            0x0025_9313u32,
            0x0062_8333u32,
            0x0343_2E03u32,
            0xFC00_0EB7u32,
            0x01DE_7E33u32,
            0x0046_1613u32,
            0x00CE_6E33u32,
            0x03C3_2A23u32,
            0x0010_0E93u32,
            0x05D3_2823u32,
            0x0002_AE03u32,
            0x007E_6E33u32,
            0x01C2_A023u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_set_alarm_target(hal=a0, alarm_id=a1, lo=a2, hi=a3)
        "systimer_hal_set_alarm_target" => Ok([
            0x0005_2283u32,
            0x0180_0313u32,
            0x40B3_0333u32,
            0x0010_0393u32,
            0x0063_93B3u32,
            0x0002_AE03u32,
            0xFFF3_CE93u32,
            0x01DE_7E33u32,
            0x01C2_A023u32,
            0x0046_9693u32,
            0x01C6_5E93u32,
            0x01D6_E6B3u32,
            0x0046_1613u32,
            0x0035_9313u32,
            0x0062_8333u32,
            0x00D3_2E23u32,
            0x02C3_2023u32,
            0x0025_9313u32,
            0x0062_8333u32,
            0x0010_0E93u32,
            0x05D3_2823u32,
            0x0002_AE03u32,
            0x007E_6E33u32,
            0x01C2_A023u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_select_alarm_mode(hal=a0, alarm_id=a1, mode=a2)
        "systimer_hal_select_alarm_mode" => Ok([
            0x0005_2283u32,
            0x0025_9313u32,
            0x0062_8333u32,
            0x0343_2383u32,
            0x4000_0E37u32,
            0x0006_0663u32,
            0x01C3_E3B3u32,
            0x00C0_006Fu32,
            0xFFFE_4E13u32,
            0x01C3_F3B3u32,
            0x0273_2A23u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_enable_alarm_int(hal=a0, alarm_id=a1)
        "systimer_hal_enable_alarm_int" => Ok([
            0x0005_2283u32,
            0x0642_A303u32,
            0x0010_0393u32,
            0x00B3_93B3u32,
            0x0073_6333u32,
            0x0662_A223u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_enable_counter(hal=a0, counter_id=a1)
        "systimer_hal_enable_counter" => Ok([
            0x0005_2283u32,
            0x01E0_0313u32,
            0x40B3_0333u32,
            0x0010_0393u32,
            0x0063_93B3u32,
            0x0002_AE03u32,
            0x007E_6E33u32,
            0x01C2_A023u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // ESP32-C6 / H2 ROM systimer_hal_connect_alarm_counter(hal=a0, alarm_id=a1, counter_id=a2)
        "systimer_hal_connect_alarm_counter" => Ok([
            0x0005_2283u32,
            0x0025_9313u32,
            0x0062_8333u32,
            0x0343_2383u32,
            0x8000_0E37u32,
            0x0006_0663u32,
            0x01C3_E3B3u32,
            0x00C0_006Fu32,
            0xFFFE_4E13u32,
            0x01C3_F3B3u32,
            0x0273_2A23u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int _fflush_r(struct _reent *ptr, FILE *fp) -> flush fp->_bf._base..fp->_p via fp->_write.
        "newlib_fflush_r" => Ok([
            0x0405_8A63u32,
            0x0005_A283u32,
            0x0105_A303u32,
            0x4062_83B3u32,
            0x0470_5263u32,
            0x0285_AE03u32,
            0x020E_0E63u32,
            0xFF01_0113u32,
            0x0011_2023u32,
            0x00B1_2223u32,
            0x0061_2423u32,
            0x0205_A583u32,
            0x0003_0613u32,
            0x0003_8693u32,
            0x000E_00E7u32,
            0x0001_2083u32,
            0x0041_2583u32,
            0x0081_2303u32,
            0x0101_0113u32,
            0x0065_A023u32,
            0x0005_A423u32,
            0x0000_0513u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int __swsetup_r(struct _reent *ptr, FILE *fp) -> mark fp as __SWR|__SNBF (0x0A) so
        // newlib's _vfprintf_r/__sfvwrite_r dispatches directly to fp->_write (VFS UART).
        "newlib_swsetup_r" => Ok([
            0x00C5_D283u32, // lhu t0, 12(a1)
            0x00A2_E293u32, // ori t0, t0, 0x0A
            0x0055_9623u32, // sh t0, 12(a1)
            0x0000_0513u32, // li a0, 0
            0x0000_8067u32, // ret
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // int printf(const char *fmt, ...) -> formatted output directly to UART0 FIFO (0x6000_0000).
        // Supports %s, %c, %d/%ld/%lld, %u/%lu/%llu, %x/%lx/%X, width/zero-padding, %%.
        "printf_uart0" => Ok([
            0xFC01_0113u32,
            0x02B1_2223u32,
            0x02C1_2423u32,
            0x02D1_2623u32,
            0x02E1_2823u32,
            0x02F1_2A23u32,
            0x0301_2C23u32,
            0x0311_2E23u32,
            0x0081_2823u32,
            0x0091_2A23u32,
            0x0121_2C23u32,
            0x0131_2E23u32,
            0x0005_0413u32,
            0x0241_0493u32,
            0x6000_0937u32,
            0x0000_0993u32,
            0x0004_4283u32,
            0x1802_8A63u32,
            0x0014_0413u32,
            0x0250_0713u32,
            0x00E2_8863u32,
            0x0059_0023u32,
            0x0019_8993u32,
            0xFE5F_F06Fu32,
            0x0000_0313u32,
            0x0000_0393u32,
            0x0000_0E13u32,
            0x0004_4283u32,
            0x1602_8463u32,
            0x0014_0413u32,
            0x0300_0713u32,
            0x00E2_9863u32,
            0x0003_9663u32,
            0x0010_0313u32,
            0xFE5F_F06Fu32,
            0xFD02_8713u32,
            0x00A0_0793u32,
            0x00F7_7863u32,
            0x02F3_83B3u32,
            0x00E3_83B3u32,
            0xFCDF_F06Fu32,
            0x06C0_0713u32,
            0x00E2_9663u32,
            0x001E_0E13u32,
            0xFBDF_F06Fu32,
            0x0250_0713u32,
            0x00E2_9863u32,
            0x0059_0023u32,
            0x0019_8993u32,
            0xF7DF_F06Fu32,
            0x0630_0713u32,
            0x00E2_9C63u32,
            0x0004_AE83u32,
            0x0044_8493u32,
            0x01D9_0023u32,
            0x0019_8993u32,
            0xF61F_F06Fu32,
            0x0730_0713u32,
            0x02E2_9463u32,
            0x0004_AE83u32,
            0x0044_8493u32,
            0xF40E_86E3u32,
            0x000E_C703u32,
            0xF407_02E3u32,
            0x00E9_0023u32,
            0x0019_8993u32,
            0x001E_8E93u32,
            0xFEDF_F06Fu32,
            0x0020_0713u32,
            0x00EE_4C63u32,
            0x0074_8493u32,
            0xFF84_F493u32,
            0x0004_AE83u32,
            0x0084_8493u32,
            0x00C0_006Fu32,
            0x0004_AE83u32,
            0x0044_8493u32,
            0x00A0_0F13u32,
            0x0640_0713u32,
            0x00E2_9E63u32,
            0x020E_D663u32,
            0x02D0_0713u32,
            0x00E9_0023u32,
            0x0019_8993u32,
            0x41D0_0EB3u32,
            0x0180_006Fu32,
            0x0780_0713u32,
            0x00E2_8663u32,
            0x0580_0713u32,
            0x00E2_9463u32,
            0x0100_0F13u32,
            0x0000_0F93u32,
            0x03EE_F733u32,
            0x03EE_DEB3u32,
            0x00A0_0793u32,
            0x00F7_4663u32,
            0x0577_0713u32,
            0x0080_006Fu32,
            0x0307_0713u32,
            0x01F1_07B3u32,
            0x00E7_8023u32,
            0x001F_8F93u32,
            0xFC0E_9CE3u32,
            0x027F_D063u32,
            0x0200_0713u32,
            0x0003_0463u32,
            0x0300_0713u32,
            0x00E9_0023u32,
            0x0019_8993u32,
            0xFFF3_8393u32,
            0xFE5F_F06Fu32,
            0xE80F_82E3u32,
            0xFFFF_8F93u32,
            0x01F1_07B3u32,
            0x0007_C703u32,
            0x00E9_0023u32,
            0x0019_8993u32,
            0xFE9F_F06Fu32,
            0x0009_8513u32,
            0x0101_2403u32,
            0x0141_2483u32,
            0x0181_2903u32,
            0x01C1_2983u32,
            0x0401_0113u32,
            0x0000_8067u32,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()),
        // void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *))
        // Pure RV32IM in-place insertion sort (49 instructions, 196 bytes).
        "qsort" => Ok([
            0xFE01_0113u32,
            0x0011_2023u32,
            0x0081_2223u32,
            0x0091_2423u32,
            0x0121_2623u32,
            0x0131_2823u32,
            0x0141_2A23u32,
            0x0151_2C23u32,
            0x0005_0413u32,
            0x0005_8493u32,
            0x0006_0913u32,
            0x0006_8993u32,
            0x0010_0A13u32,
            0x069A_5663u32,
            0x000A_0A93u32,
            0x040A_8E63u32,
            0xFFFA_8293u32,
            0x0322_82B3u32,
            0x0054_0533u32,
            0x0125_05B3u32,
            0x0009_80E7u32,
            0x04A0_5263u32,
            0xFFFA_8293u32,
            0x0322_82B3u32,
            0x0054_0533u32,
            0x0125_05B3u32,
            0x0000_0293u32,
            0x0322_D263u32,
            0x0005_4303u32,
            0x0005_C383u32,
            0x0075_0023u32,
            0x0065_8023u32,
            0x0015_0513u32,
            0x0015_8593u32,
            0x0012_8293u32,
            0xFE1F_F06Fu32,
            0xFFFA_8A93u32,
            0xFA9F_F06Fu32,
            0x001A_0A13u32,
            0xF99F_F06Fu32,
            0x0001_2083u32,
            0x0041_2403u32,
            0x0081_2483u32,
            0x00C1_2903u32,
            0x0101_2983u32,
            0x0141_2A03u32,
            0x0181_2A83u32,
            0x0201_0113u32,
            0x0000_8067u32,
        ]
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
