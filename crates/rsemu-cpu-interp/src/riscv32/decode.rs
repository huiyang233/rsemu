//! Compact RV32IMAFC + RV32C instruction decoder for the pure-Rust interpreter.

use super::Riscv32Profile;
use crate::fast_mem::FastMem;

/// Pre-decoded RISC-V RV32IMAC / Zicsr operation tag.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpKind {
    // RV32I ALU register-register
    Add,
    Sub,
    Sll,
    Slt,
    Sltu,
    Xor,
    Srl,
    Sra,
    Or,
    And,
    // RV32I ALU register-immediate
    Addi,
    Slli,
    Slti,
    Sltiu,
    Xori,
    Srli,
    Srai,
    Ori,
    Andi,
    // Upper immediates
    Lui,
    Auipc,
    // Jumps
    Jal,
    Jalr,
    // Branches
    Beq,
    Bne,
    Blt,
    Bge,
    Bltu,
    Bgeu,
    // Loads
    Lb,
    Lh,
    Lw,
    Lbu,
    Lhu,
    // Stores
    Sb,
    Sh,
    Sw,
    // RV32M
    Mul,
    Mulh,
    Mulhsu,
    Mulhu,
    Div,
    Divu,
    Rem,
    Remu,
    // RV32A
    LrW,
    ScW,
    AmoSwapW,
    AmoAddW,
    AmoXorW,
    AmoAndW,
    AmoOrW,
    AmoMinW,
    AmoMaxW,
    AmoMinuW,
    AmoMaxuW,
    // RV32F (for R4 ops `imm = (rs3 << 3) | rm`; for other FP ops `imm = rm` or byte offset)
    Flw,
    Fsw,
    FmaddS,
    FmsubS,
    FnmsubS,
    FnmaddS,
    FaddS,
    FsubS,
    FmulS,
    FdivS,
    FsqrtS,
    FsgnjS,
    FsgnjnS,
    FsgnjxS,
    FminS,
    FmaxS,
    FcvtWS,
    FcvtWuS,
    FcvtSW,
    FcvtSWu,
    FmvXW,
    FmvWX,
    FeqS,
    FltS,
    FleS,
    FclassS,
    // Zicsr (`imm` holds 12-bit CSR address; `rs1` holds source reg or 5-bit `uimm`)
    Csrrw,
    Csrrs,
    Csrrc,
    Csrrwi,
    Csrrsi,
    Csrrci,
    // System / misc
    Fence,
    FenceI,
    Ecall,
    Ebreak,
    Mret,
    Wfi,
    Nop,
    Illegal,
}

/// Compact 12-byte pre-decoded instruction stored in the flat basic-block arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RvOp {
    pub op: OpKind,
    pub rd: u8,
    pub rs1: u8,
    pub rs2: u8,
    pub len: u8,
    pub imm: i32,
}

impl RvOp {
    #[inline(always)]
    pub(crate) const fn new(op: OpKind, rd: u8, rs1: u8, rs2: u8, imm: i32, len: u8) -> Self {
        Self {
            op,
            rd,
            rs1,
            rs2,
            len,
            imm,
        }
    }

    #[inline(always)]
    pub(crate) const fn illegal(bits: u32, len: u8) -> Self {
        Self::new(OpKind::Illegal, 0, 0, 0, bits as i32, len)
    }

    /// Returns `true` if this instruction terminates a basic block.
    #[inline(always)]
    pub(crate) const fn ends_block(self) -> bool {
        match self.op {
            OpKind::Jal
            | OpKind::Jalr
            | OpKind::Beq
            | OpKind::Bne
            | OpKind::Blt
            | OpKind::Bge
            | OpKind::Bltu
            | OpKind::Bgeu
            | OpKind::FenceI
            | OpKind::Ecall
            | OpKind::Ebreak
            | OpKind::Mret
            | OpKind::Wfi
            | OpKind::Illegal
            | OpKind::Csrrw
            | OpKind::Csrrwi => true,
            OpKind::Csrrs | OpKind::Csrrc | OpKind::Csrrsi | OpKind::Csrrci => self.rs1 != 0,
            _ => false,
        }
    }
}

/// Decodes a single instruction from `mem` at `pc`. Returns `None` if unmapped.
#[inline]
pub(crate) fn fetch_and_decode(mem: &FastMem, pc: u32, profile: Riscv32Profile) -> Option<RvOp> {
    let hw = mem.fetch_u16(pc)?;
    if (hw & 0x3) != 0x3 {
        Some(decode_compressed(hw, profile))
    } else {
        let word = if let Some(w) = mem.fast_load_u32(pc) {
            w
        } else {
            let hi = mem.fetch_u16(pc.wrapping_add(2))?;
            u32::from(hw) | (u32::from(hi) << 16)
        };
        Some(decode_32(word, profile))
    }
}

#[inline(always)]
const fn creg(bits: u16) -> u8 {
    ((bits & 0x7) + 8) as u8
}

#[inline(always)]
const fn ci_imm6(h: u16) -> i32 {
    let raw = (((h >> 12) & 0x1) << 5) | ((h >> 2) & 0x1F);
    ((raw as i32) << 26) >> 26
}

#[inline(always)]
const fn cj_imm(h: u16) -> i32 {
    let raw = (((h >> 12) & 0x1) << 11)
        | (((h >> 11) & 0x1) << 4)
        | (((h >> 9) & 0x3) << 8)
        | (((h >> 8) & 0x1) << 10)
        | (((h >> 7) & 0x1) << 6)
        | (((h >> 6) & 0x1) << 7)
        | (((h >> 3) & 0x7) << 1)
        | (((h >> 2) & 0x1) << 5);
    ((raw as i32) << 20) >> 20
}

#[inline(always)]
const fn cb_imm(h: u16) -> i32 {
    let raw = (((h >> 12) & 0x1) << 8)
        | (((h >> 10) & 0x3) << 3)
        | (((h >> 5) & 0x3) << 6)
        | (((h >> 3) & 0x3) << 1)
        | (((h >> 2) & 0x1) << 5);
    ((raw as i32) << 23) >> 23
}

/// Decodes a 16-bit RV32C / RV32FC compressed instruction.
pub(crate) fn decode_compressed(h: u16, profile: Riscv32Profile) -> RvOp {
    let funct3 = (h >> 13) & 0x7;
    match h & 0x3 {
        // Quadrant 0
        0 => match funct3 {
            // C.ADDI4SPN: addi rd', x2, nzuimm
            0 => {
                let nzuimm = (((h >> 11) & 0x3) << 4)
                    | (((h >> 7) & 0xF) << 6)
                    | (((h >> 6) & 0x1) << 2)
                    | (((h >> 5) & 0x1) << 3);
                if nzuimm == 0 {
                    RvOp::illegal(u32::from(h), 2)
                } else {
                    RvOp::new(OpKind::Addi, creg(h >> 2), 2, 0, i32::from(nzuimm), 2)
                }
            }
            // C.LW: lw rd', offset(rs1')
            2 => {
                let uimm =
                    (((h >> 10) & 0x7) << 3) | (((h >> 6) & 0x1) << 2) | (((h >> 5) & 0x1) << 6);
                RvOp::new(
                    OpKind::Lw,
                    creg(h >> 2),
                    creg(h >> 7),
                    0,
                    i32::from(uimm),
                    2,
                )
            }
            // C.FLW: flw rd', offset(rs1') (RV32FC)
            3 if profile.has_f() => {
                let uimm =
                    (((h >> 10) & 0x7) << 3) | (((h >> 6) & 0x1) << 2) | (((h >> 5) & 0x1) << 6);
                RvOp::new(
                    OpKind::Flw,
                    creg(h >> 2),
                    creg(h >> 7),
                    0,
                    i32::from(uimm),
                    2,
                )
            }
            // C.SW: sw rs2', offset(rs1')
            6 => {
                let uimm =
                    (((h >> 10) & 0x7) << 3) | (((h >> 6) & 0x1) << 2) | (((h >> 5) & 0x1) << 6);
                RvOp::new(
                    OpKind::Sw,
                    0,
                    creg(h >> 7),
                    creg(h >> 2),
                    i32::from(uimm),
                    2,
                )
            }
            // C.FSW: fsw rs2', offset(rs1') (RV32FC)
            7 if profile.has_f() => {
                let uimm =
                    (((h >> 10) & 0x7) << 3) | (((h >> 6) & 0x1) << 2) | (((h >> 5) & 0x1) << 6);
                RvOp::new(
                    OpKind::Fsw,
                    0,
                    creg(h >> 7),
                    creg(h >> 2),
                    i32::from(uimm),
                    2,
                )
            }
            _ => RvOp::illegal(u32::from(h), 2),
        },
        // Quadrant 1
        1 => match funct3 {
            // C.NOP / C.ADDI
            0 => {
                let rd = ((h >> 7) & 0x1F) as u8;
                if rd == 0 {
                    RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                } else {
                    RvOp::new(OpKind::Addi, rd, rd, 0, ci_imm6(h), 2)
                }
            }
            // C.JAL (RV32 only)
            1 => RvOp::new(OpKind::Jal, 1, 0, 0, cj_imm(h), 2),
            // C.LI
            2 => {
                let rd = ((h >> 7) & 0x1F) as u8;
                if rd == 0 {
                    RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                } else {
                    RvOp::new(OpKind::Addi, rd, 0, 0, ci_imm6(h), 2)
                }
            }
            // C.ADDI16SP / C.LUI
            3 => {
                let rd = ((h >> 7) & 0x1F) as u8;
                if rd == 2 {
                    let raw = (((h >> 12) & 0x1) << 9)
                        | (((h >> 6) & 0x1) << 4)
                        | (((h >> 5) & 0x1) << 6)
                        | (((h >> 3) & 0x3) << 7)
                        | (((h >> 2) & 0x1) << 5);
                    let imm = ((raw as i32) << 22) >> 22;
                    if imm == 0 {
                        RvOp::illegal(u32::from(h), 2)
                    } else {
                        RvOp::new(OpKind::Addi, 2, 2, 0, imm, 2)
                    }
                } else {
                    let imm = ci_imm6(h) << 12;
                    if rd == 0 {
                        RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                    } else if imm == 0 {
                        RvOp::illegal(u32::from(h), 2)
                    } else {
                        RvOp::new(OpKind::Lui, rd, 0, 0, imm, 2)
                    }
                }
            }
            // C.SRLI / C.SRAI / C.ANDI / C.SUB / C.XOR / C.OR / C.AND
            4 => {
                let rd = creg(h >> 7);
                let funct2 = (h >> 10) & 0x3;
                match funct2 {
                    0 => {
                        if (h & (1 << 12)) != 0 {
                            RvOp::illegal(u32::from(h), 2)
                        } else {
                            let shamt = i32::from((h >> 2) & 0x1F);
                            RvOp::new(OpKind::Srli, rd, rd, 0, shamt, 2)
                        }
                    }
                    1 => {
                        if (h & (1 << 12)) != 0 {
                            RvOp::illegal(u32::from(h), 2)
                        } else {
                            let shamt = i32::from((h >> 2) & 0x1F);
                            RvOp::new(OpKind::Srai, rd, rd, 0, shamt, 2)
                        }
                    }
                    2 => RvOp::new(OpKind::Andi, rd, rd, 0, ci_imm6(h), 2),
                    _ => {
                        if (h & (1 << 12)) != 0 {
                            RvOp::illegal(u32::from(h), 2)
                        } else {
                            let rs2 = creg(h >> 2);
                            let op = match (h >> 5) & 0x3 {
                                0 => OpKind::Sub,
                                1 => OpKind::Xor,
                                2 => OpKind::Or,
                                _ => OpKind::And,
                            };
                            RvOp::new(op, rd, rd, rs2, 0, 2)
                        }
                    }
                }
            }
            // C.J
            5 => RvOp::new(OpKind::Jal, 0, 0, 0, cj_imm(h), 2),
            // C.BEQZ
            6 => RvOp::new(OpKind::Beq, 0, creg(h >> 7), 0, cb_imm(h), 2),
            // C.BNEZ
            _ => RvOp::new(OpKind::Bne, 0, creg(h >> 7), 0, cb_imm(h), 2),
        },
        // Quadrant 2
        2 => match funct3 {
            // C.SLLI
            0 => {
                if (h & (1 << 12)) != 0 {
                    RvOp::illegal(u32::from(h), 2)
                } else {
                    let rd = ((h >> 7) & 0x1F) as u8;
                    if rd == 0 {
                        RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                    } else {
                        let shamt = i32::from((h >> 2) & 0x1F);
                        RvOp::new(OpKind::Slli, rd, rd, 0, shamt, 2)
                    }
                }
            }
            // C.LWSP
            2 => {
                let rd = ((h >> 7) & 0x1F) as u8;
                if rd == 0 {
                    RvOp::illegal(u32::from(h), 2)
                } else {
                    let uimm = (((h >> 12) & 0x1) << 5)
                        | (((h >> 4) & 0x7) << 2)
                        | (((h >> 2) & 0x3) << 6);
                    RvOp::new(OpKind::Lw, rd, 2, 0, i32::from(uimm), 2)
                }
            }
            // C.FLWSP: flw rd, offset(x2) (RV32FC; rd == 0 / f0 is valid)
            3 if profile.has_f() => {
                let rd = ((h >> 7) & 0x1F) as u8;
                let uimm =
                    (((h >> 12) & 0x1) << 5) | (((h >> 4) & 0x7) << 2) | (((h >> 2) & 0x3) << 6);
                RvOp::new(OpKind::Flw, rd, 2, 0, i32::from(uimm), 2)
            }
            // C.JR / C.MV / C.EBREAK / C.JALR / C.ADD
            4 => {
                let b12 = (h & (1 << 12)) != 0;
                let rs1 = ((h >> 7) & 0x1F) as u8;
                let rs2 = ((h >> 2) & 0x1F) as u8;
                match (b12, rs2 == 0) {
                    (false, true) => {
                        if rs1 == 0 {
                            RvOp::illegal(u32::from(h), 2)
                        } else {
                            RvOp::new(OpKind::Jalr, 0, rs1, 0, 0, 2)
                        }
                    }
                    (false, false) => {
                        if rs1 == 0 {
                            RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                        } else {
                            RvOp::new(OpKind::Add, rs1, 0, rs2, 0, 2)
                        }
                    }
                    (true, true) => {
                        if rs1 == 0 {
                            RvOp::new(OpKind::Ebreak, 0, 0, 0, 0, 2)
                        } else {
                            RvOp::new(OpKind::Jalr, 1, rs1, 0, 0, 2)
                        }
                    }
                    (true, false) => {
                        if rs1 == 0 {
                            RvOp::new(OpKind::Nop, 0, 0, 0, 0, 2)
                        } else {
                            RvOp::new(OpKind::Add, rs1, rs1, rs2, 0, 2)
                        }
                    }
                }
            }
            // C.SWSP
            6 => {
                let rs2 = ((h >> 2) & 0x1F) as u8;
                let uimm = (((h >> 9) & 0xF) << 2) | (((h >> 7) & 0x3) << 6);
                RvOp::new(OpKind::Sw, 0, 2, rs2, i32::from(uimm), 2)
            }
            // C.FSWSP: fsw rs2, offset(x2) (RV32FC)
            7 if profile.has_f() => {
                let rs2 = ((h >> 2) & 0x1F) as u8;
                let uimm = (((h >> 9) & 0xF) << 2) | (((h >> 7) & 0x3) << 6);
                RvOp::new(OpKind::Fsw, 0, 2, rs2, i32::from(uimm), 2)
            }
            _ => RvOp::illegal(u32::from(h), 2),
        },
        _ => RvOp::illegal(u32::from(h), 2),
    }
}

/// Decodes a 32-bit RV32I / RV32M / RV32A / Zicsr / System instruction.
pub(crate) fn decode_32(w: u32, profile: Riscv32Profile) -> RvOp {
    let opcode = w & 0x7F;
    let rd = ((w >> 7) & 0x1F) as u8;
    let funct3 = (w >> 12) & 0x7;
    let rs1 = ((w >> 15) & 0x1F) as u8;
    let rs2 = ((w >> 20) & 0x1F) as u8;
    let funct7 = (w >> 25) & 0x7F;

    let imm_i = (w as i32) >> 20;
    let imm_s = (((w as i32) >> 25) << 5) | (((w >> 7) & 0x1F) as i32);
    let imm_b = (((w as i32) >> 31) << 12)
        | ((((w >> 7) & 1) as i32) << 11)
        | ((((w >> 25) & 0x3F) as i32) << 5)
        | ((((w >> 8) & 0xF) as i32) << 1);
    let imm_u = (w & 0xFFFF_F000) as i32;
    let imm_j = (((w as i32) >> 31) << 20)
        | ((((w >> 12) & 0xFF) as i32) << 12)
        | ((((w >> 20) & 1) as i32) << 11)
        | ((((w >> 21) & 0x3FF) as i32) << 1);

    match opcode {
        // LUI
        0x37 => RvOp::new(OpKind::Lui, rd, 0, 0, imm_u, 4),
        // AUIPC
        0x17 => RvOp::new(OpKind::Auipc, rd, 0, 0, imm_u, 4),
        // JAL
        0x6F => RvOp::new(OpKind::Jal, rd, 0, 0, imm_j, 4),
        // JALR
        0x67 if funct3 == 0 => RvOp::new(OpKind::Jalr, rd, rs1, 0, imm_i, 4),
        // BRANCH
        0x63 => {
            let op = match funct3 {
                0 => OpKind::Beq,
                1 => OpKind::Bne,
                4 => OpKind::Blt,
                5 => OpKind::Bge,
                6 => OpKind::Bltu,
                7 => OpKind::Bgeu,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, 0, rs1, rs2, imm_b, 4)
        }
        // LOAD
        0x03 => {
            let op = match funct3 {
                0 => OpKind::Lb,
                1 => OpKind::Lh,
                2 => OpKind::Lw,
                4 => OpKind::Lbu,
                5 => OpKind::Lhu,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, rd, rs1, 0, imm_i, 4)
        }
        // STORE
        0x23 => {
            let op = match funct3 {
                0 => OpKind::Sb,
                1 => OpKind::Sh,
                2 => OpKind::Sw,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, 0, rs1, rs2, imm_s, 4)
        }
        // OP-IMM
        0x13 => {
            let op = match funct3 {
                0 => OpKind::Addi,
                1 => {
                    if funct7 != 0 {
                        return RvOp::illegal(w, 4);
                    }
                    return RvOp::new(OpKind::Slli, rd, rs1, 0, i32::from(rs2), 4);
                }
                2 => OpKind::Slti,
                3 => OpKind::Sltiu,
                4 => OpKind::Xori,
                5 => {
                    if funct7 == 0x00 {
                        return RvOp::new(OpKind::Srli, rd, rs1, 0, i32::from(rs2), 4);
                    } else if funct7 == 0x20 {
                        return RvOp::new(OpKind::Srai, rd, rs1, 0, i32::from(rs2), 4);
                    }
                    return RvOp::illegal(w, 4);
                }
                6 => OpKind::Ori,
                _ => OpKind::Andi,
            };
            RvOp::new(op, rd, rs1, 0, imm_i, 4)
        }
        // OP (RV32I + RV32M)
        0x33 => {
            let op = match (funct7, funct3) {
                (0x00, 0) => OpKind::Add,
                (0x20, 0) => OpKind::Sub,
                (0x00, 1) => OpKind::Sll,
                (0x00, 2) => OpKind::Slt,
                (0x00, 3) => OpKind::Sltu,
                (0x00, 4) => OpKind::Xor,
                (0x00, 5) => OpKind::Srl,
                (0x20, 5) => OpKind::Sra,
                (0x00, 6) => OpKind::Or,
                (0x00, 7) => OpKind::And,
                (0x01, 0) => OpKind::Mul,
                (0x01, 1) => OpKind::Mulh,
                (0x01, 2) => OpKind::Mulhsu,
                (0x01, 3) => OpKind::Mulhu,
                (0x01, 4) => OpKind::Div,
                (0x01, 5) => OpKind::Divu,
                (0x01, 6) => OpKind::Rem,
                (0x01, 7) => OpKind::Remu,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, rd, rs1, rs2, 0, 4)
        }
        // AMO (RV32A)
        0x2F if funct3 == 0x2 && profile.has_a() => {
            let op = match (w >> 27) & 0x1F {
                0x02 => OpKind::LrW,
                0x03 => OpKind::ScW,
                0x01 => OpKind::AmoSwapW,
                0x00 => OpKind::AmoAddW,
                0x04 => OpKind::AmoXorW,
                0x0C => OpKind::AmoAndW,
                0x08 => OpKind::AmoOrW,
                0x10 => OpKind::AmoMinW,
                0x14 => OpKind::AmoMaxW,
                0x18 => OpKind::AmoMinuW,
                0x1C => OpKind::AmoMaxuW,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, rd, rs1, rs2, 0, 4)
        }
        // LOAD-FP (FLW)
        0x07 if funct3 == 0x2 && profile.has_f() => RvOp::new(OpKind::Flw, rd, rs1, 0, imm_i, 4),
        // STORE-FP (FSW)
        0x27 if funct3 == 0x2 && profile.has_f() => RvOp::new(OpKind::Fsw, 0, rs1, rs2, imm_s, 4),
        // R4-type RV32F fused multiply-add (fmt == 00 for single-precision)
        0x43 | 0x47 | 0x4B | 0x4F if (funct7 & 0x3) == 0 && profile.has_f() => {
            let rs3 = (w >> 27) & 0x1F;
            let op = match opcode {
                0x43 => OpKind::FmaddS,
                0x47 => OpKind::FmsubS,
                0x4B => OpKind::FnmsubS,
                _ => OpKind::FnmaddS,
            };
            RvOp::new(op, rd, rs1, rs2, ((rs3 << 3) | funct3) as i32, 4)
        }
        // OP-FP (RV32F, fmt == 00 for single-precision)
        0x53 if (funct7 & 0x3) == 0 && profile.has_f() => {
            let op = match funct7 {
                0x00 => OpKind::FaddS,
                0x04 => OpKind::FsubS,
                0x08 => OpKind::FmulS,
                0x0C => OpKind::FdivS,
                0x2C if rs2 == 0 => OpKind::FsqrtS,
                0x10 => match funct3 {
                    0 => OpKind::FsgnjS,
                    1 => OpKind::FsgnjnS,
                    2 => OpKind::FsgnjxS,
                    _ => return RvOp::illegal(w, 4),
                },
                0x14 => match funct3 {
                    0 => OpKind::FminS,
                    1 => OpKind::FmaxS,
                    _ => return RvOp::illegal(w, 4),
                },
                0x50 => match funct3 {
                    0 => OpKind::FleS,
                    1 => OpKind::FltS,
                    2 => OpKind::FeqS,
                    _ => return RvOp::illegal(w, 4),
                },
                0x60 => match rs2 {
                    0 => OpKind::FcvtWS,
                    1 => OpKind::FcvtWuS,
                    _ => return RvOp::illegal(w, 4),
                },
                0x68 => match rs2 {
                    0 => OpKind::FcvtSW,
                    1 => OpKind::FcvtSWu,
                    _ => return RvOp::illegal(w, 4),
                },
                0x70 if rs2 == 0 => match funct3 {
                    0 => OpKind::FmvXW,
                    1 => OpKind::FclassS,
                    _ => return RvOp::illegal(w, 4),
                },
                0x78 if rs2 == 0 && funct3 == 0 => OpKind::FmvWX,
                _ => return RvOp::illegal(w, 4),
            };
            RvOp::new(op, rd, rs1, rs2, funct3 as i32, 4)
        }
        // MISC-MEM (FENCE / FENCE.I)
        0x0F => match funct3 {
            0 => RvOp::new(OpKind::Fence, 0, 0, 0, 0, 4),
            1 => RvOp::new(OpKind::FenceI, 0, 0, 0, 0, 4),
            _ => RvOp::illegal(w, 4),
        },
        // SYSTEM / Zicsr
        0x73 => match funct3 {
            0 => match w {
                0x0000_0073 => RvOp::new(OpKind::Ecall, 0, 0, 0, 0, 4),
                0x0010_0073 => RvOp::new(OpKind::Ebreak, 0, 0, 0, 0, 4),
                0x3020_0073 => RvOp::new(OpKind::Mret, 0, 0, 0, 0, 4),
                0x1050_0073 => RvOp::new(OpKind::Wfi, 0, 0, 0, 0, 4),
                _ => RvOp::illegal(w, 4),
            },
            1 | 2 | 3 | 5 | 6 | 7 => {
                let op = match funct3 {
                    1 => OpKind::Csrrw,
                    2 => OpKind::Csrrs,
                    3 => OpKind::Csrrc,
                    5 => OpKind::Csrrwi,
                    6 => OpKind::Csrrsi,
                    _ => OpKind::Csrrci,
                };
                let csr = ((w >> 20) & 0xFFF) as i32;
                RvOp::new(op, rd, rs1, 0, csr, 4)
            }
            _ => RvOp::illegal(w, 4),
        },
        _ => RvOp::illegal(w, 4),
    }
}
