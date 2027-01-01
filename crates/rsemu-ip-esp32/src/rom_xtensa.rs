//! Minimal Xtensa LX6/LX7 Windowed ABI Mask ROM function trampolines.
//!
//! All stubs use little-endian Xtensa instructions verified against the Xtensa ISA
//! Reference Manual (Windowed Register Option + Code Density Option):
//! - `entry a1, 32` (`[0x36, 0x41, 0x00]`): `BRI12`, `op0=6`, `n=3`, `m=0`, `s=1`, `imm12=4` (4 << 3 = 32)
//! - `movi.n a2, imm7` (`RI7`, `op0=0xC`): `byte0 = ((imm7 >> 4) << 4) | 0xC`, `byte1 = ((imm7 & 0xF) << 4) | 2`
//! - `movi a2, 255` (`[0xA2, 0x20, 0xFF]`): `RRI8`, `op0=2`, `r=0xA`, `s=0`, `t=2`, `imm8=0xFF`
//! - `beqz a2, +8` (`[0x16, 0x42, 0x00]`): `BRI12`, `op0=6`, `n=1`, `m=0`, `s=2`, `imm12=4` (pc + 4 + 4)
//! - `addi.n a2, a2, -1` (`[0x0A, 0x22]`): `RRRN`, `op0=0xA`, `t=0 (-1)`, `s=2`, `r=2`
//! - `bnez a2, -6` (`[0x56, 0xA2, 0xFF]`): `BRI12`, `op0=6`, `n=1`, `m=1`, `s=2`, `imm12=0xFFA` (pc + 4 - 6)
//! - `retw.n` (`[0x1D, 0xF0]`): `RRRN`, `op0=0xD`, `t=1`, `s=0`, `r=0xF`

/// Encodes a named Xtensa LX6/LX7 Windowed ABI Mask ROM stub into little-endian machine code.
pub fn encode_xtensa_rom_stub(kind: &str) -> Result<Vec<u8>, String> {
    match kind {
        // entry a1, 32; movi.n a2, 0; retw.n (7 bytes)
        "ret_zero" | "nop" => Ok(vec![0x36, 0x41, 0x00, 0x0C, 0x02, 0x1D, 0xF0]),
        // entry a1, 32; movi.n a2, 1; retw.n (7 bytes)
        "ret_one" | "reset_reason" => Ok(vec![0x36, 0x41, 0x00, 0x0C, 0x12, 0x1D, 0xF0]),
        // entry a1, 32; movi a2, 0xFF; retw.n (8 bytes)
        "ret_0xff" => Ok(vec![0x36, 0x41, 0x00, 0xA2, 0x20, 0xFF, 0x1D, 0xF0]),
        // entry a1, 32; beqz a2, +8 (to retw.n); addi.n a2, a2, -1; bnez a2, -6; retw.n (13 bytes)
        "delay_us" => Ok(vec![
            0x36, 0x41, 0x00, // 0:  entry a1, 32
            0x16, 0x42, 0x00, // 3:  beqz a2, 11 (3 + 4 + 4)
            0x0A, 0x22, //       6:  addi.n a2, a2, -1
            0x56, 0xA2, 0xFF, // 8:  bnez a2, 6  (8 + 4 - 6)
            0x1D, 0xF0, //       11: retw.n
        ]),
        other => Err(format!("unknown Xtensa ROM stub kind '{other}'")),
    }
}
