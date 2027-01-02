//! Thumb-16 instruction decoder for ARMv6-M / ARMv7-M (`InterpArmM`).

use super::{
    ArmOp, FLAG_EXT_ADD, FLAG_HAS_IMM_CARRY, FLAG_IS_LIT, FLAG_PREINDEX, FLAG_SET_FLAGS,
    FLAG_WRITEBACK, OpKind,
};

/// Decodes a single 16-bit Thumb instruction at `insn_pc` into an `ArmOp`.
///
/// `in_it` indicates whether this instruction is inside an active `IT` block (suppresses
/// condition-flag updates on Thumb-16 ALU ops that become unconditional when `in_it` is true).
/// Returns `(op, ends_block, next_it_state)` where `next_it_state` is `Some(byte)` for `IT`.
pub(crate) fn decode_t16(
    hw: u16,
    insn_pc: u32,
    cond: u8,
    in_it: bool,
) -> (ArmOp, bool, Option<u8>) {
    let mut op = ArmOp {
        kind: OpKind::Udf,
        cond,
        rd: 0,
        rn: 0,
        rm: 0,
        flags: 0,
        shift: 0,
        aux: 0,
        imm: u32::from(hw),
        next_off: 0,
    };
    let set_f = if in_it { 0 } else { FLAG_SET_FLAGS };
    let mut ends_block = false;
    let mut new_it = None;

    match hw >> 12 {
        // 000x: Shift imm, add/sub reg, add/sub imm3
        0x0 | 0x1 => {
            let op_hi = (hw >> 11) & 0x3;
            let rd = (hw & 0x7) as u8;
            let rm = ((hw >> 3) & 0x7) as u8;
            if op_hi < 3 {
                // LSLS / LSRS / ASRS Rd, Rm, #imm5
                let imm5 = ((hw >> 6) & 0x1F) as u8;
                let stype = op_hi as u8; // 0=LSL, 1=LSR, 2=ASR
                let amt = if stype != 0 && imm5 == 0 { 32 } else { imm5 };
                op.kind = OpKind::MovReg;
                op.rd = rd;
                op.rm = rm;
                op.shift = (stype << 6) | amt;
                op.flags = set_f;
            } else {
                // ADD/SUB (3-reg or imm3)
                let rn = rm;
                let is_sub = ((hw >> 9) & 1) != 0;
                let is_imm = ((hw >> 10) & 1) != 0;
                op.rd = rd;
                op.rn = rn;
                op.flags = set_f;
                if is_imm {
                    op.kind = if is_sub {
                        OpKind::SubImm
                    } else {
                        OpKind::AddImm
                    };
                    op.imm = u32::from((hw >> 6) & 0x7);
                } else {
                    op.kind = if is_sub {
                        OpKind::SubReg
                    } else {
                        OpKind::AddReg
                    };
                    op.rm = ((hw >> 6) & 0x7) as u8;
                }
            }
        }
        // 001x: MOVS / CMP / ADDS / SUBS (imm8)
        0x2 | 0x3 => {
            let rdn = ((hw >> 8) & 0x7) as u8;
            let imm8 = u32::from(hw & 0xFF);
            op.rd = rdn;
            op.rn = rdn;
            op.imm = imm8;
            match (hw >> 11) & 0x3 {
                0 => {
                    op.kind = OpKind::MovImm;
                    op.flags = set_f;
                }
                1 => {
                    op.kind = OpKind::CmpImm;
                    op.flags = FLAG_SET_FLAGS;
                }
                2 => {
                    op.kind = OpKind::AddImm;
                    op.flags = set_f;
                }
                _ => {
                    op.kind = OpKind::SubImm;
                    op.flags = set_f;
                }
            }
        }
        // 0100: Data-proc reg, special data + BX/BLX, PC-relative LDR
        0x4 => {
            if (hw & 0xFC00) == 0x4000 {
                let dp = (hw >> 6) & 0xF;
                let rdn = (hw & 0x7) as u8;
                let rm = ((hw >> 3) & 0x7) as u8;
                op.rd = rdn;
                op.rn = rdn;
                op.rm = rm;
                op.flags = set_f;
                match dp {
                    0x0 => op.kind = OpKind::AndReg,
                    0x1 => op.kind = OpKind::EorReg,
                    0x2 => {
                        op.kind = OpKind::ShiftReg;
                        op.aux = 0; // LSL
                    }
                    0x3 => {
                        op.kind = OpKind::ShiftReg;
                        op.aux = 1; // LSR
                    }
                    0x4 => {
                        op.kind = OpKind::ShiftReg;
                        op.aux = 2; // ASR
                    }
                    0x5 => op.kind = OpKind::AdcReg,
                    0x6 => op.kind = OpKind::SbcReg,
                    0x7 => {
                        op.kind = OpKind::ShiftReg;
                        op.aux = 3; // ROR
                    }
                    0x8 => {
                        op.kind = OpKind::TstReg;
                        op.flags = FLAG_SET_FLAGS;
                    }
                    0x9 => {
                        op.kind = OpKind::RsbImm;
                        op.rn = rm;
                        op.imm = 0;
                    }
                    0xA => {
                        op.kind = OpKind::CmpReg;
                        op.flags = FLAG_SET_FLAGS;
                    }
                    0xB => {
                        op.kind = OpKind::CmnReg;
                        op.flags = FLAG_SET_FLAGS;
                    }
                    0xC => op.kind = OpKind::OrrReg,
                    0xD => op.kind = OpKind::Mul,
                    0xE => op.kind = OpKind::BicReg,
                    _ => op.kind = OpKind::MvnReg,
                }
            } else if (hw & 0xFC00) == 0x4400 {
                // Special data instructions and branch/exchange
                let sub = (hw >> 8) & 0x3;
                let rm = ((hw >> 3) & 0xF) as u8;
                let rdn = ((((hw >> 7) & 1) << 3) | (hw & 0x7)) as u8;
                let pc4 = insn_pc.wrapping_add(4);
                match sub {
                    // ADD Rdn, Rm (never sets flags)
                    0 => {
                        if rdn == 15 {
                            op.kind = OpKind::AddPcReg;
                            op.rm = rm;
                            op.imm = pc4;
                            ends_block = true;
                        } else if rm == 15 {
                            op.kind = OpKind::AddImm;
                            op.rd = rdn;
                            op.rn = rdn;
                            op.imm = pc4;
                        } else {
                            op.kind = OpKind::AddReg;
                            op.rd = rdn;
                            op.rn = rdn;
                            op.rm = rm;
                        }
                    }
                    // CMP Rn, Rm (always sets flags)
                    1 => {
                        op.flags = FLAG_SET_FLAGS;
                        if rm == 15 {
                            op.kind = OpKind::CmpImm;
                            op.rn = rdn;
                            op.imm = pc4;
                        } else if rdn == 15 {
                            op.kind = OpKind::CmpImmRev;
                            op.rm = rm;
                            op.imm = pc4;
                        } else {
                            op.kind = OpKind::CmpReg;
                            op.rn = rdn;
                            op.rm = rm;
                        }
                    }
                    // MOV Rd, Rm (never sets flags)
                    2 => {
                        if rdn == 15 {
                            op.kind = OpKind::MovPcReg;
                            op.rm = rm;
                            op.imm = pc4;
                            ends_block = true;
                        } else if rm == 15 {
                            op.kind = OpKind::MovImm;
                            op.rd = rdn;
                            op.imm = pc4;
                        } else {
                            op.kind = OpKind::MovReg;
                            op.rd = rdn;
                            op.rm = rm;
                        }
                    }
                    // BX / BLX Rm
                    _ => {
                        op.kind = OpKind::Bx;
                        op.rm = rm;
                        op.aux = ((hw >> 7) & 1) as u8; // 0 = BX, 1 = BLX
                        ends_block = true;
                    }
                }
            } else {
                // LDR Rt, [PC, #imm8*4]
                let rt = ((hw >> 8) & 0x7) as u8;
                let imm = u32::from(hw & 0xFF) << 2;
                let target = (insn_pc.wrapping_add(4) & !3).wrapping_add(imm);
                op.kind = OpKind::LoadImm;
                op.rd = rt;
                op.rn = 15;
                op.aux = 4; // word
                op.flags = FLAG_IS_LIT;
                op.imm = target;
            }
        }
        // 0101: Load/store register offset
        0x5 => {
            let opcode = (hw >> 9) & 0x7;
            op.rd = (hw & 0x7) as u8;
            op.rn = ((hw >> 3) & 0x7) as u8;
            op.rm = ((hw >> 6) & 0x7) as u8;
            op.shift = 0;
            match opcode {
                0 => {
                    op.kind = OpKind::StoreReg;
                    op.aux = 4; // STR
                }
                1 => {
                    op.kind = OpKind::StoreReg;
                    op.aux = 2; // STRH
                }
                2 => {
                    op.kind = OpKind::StoreReg;
                    op.aux = 0; // STRB
                }
                3 => {
                    op.kind = OpKind::LoadReg;
                    op.aux = 1; // LDRSB
                }
                4 => {
                    op.kind = OpKind::LoadReg;
                    op.aux = 4; // LDR
                }
                5 => {
                    op.kind = OpKind::LoadReg;
                    op.aux = 2; // LDRH
                }
                6 => {
                    op.kind = OpKind::LoadReg;
                    op.aux = 0; // LDRB
                }
                _ => {
                    op.kind = OpKind::LoadReg;
                    op.aux = 3; // LDRSH
                }
            }
        }
        // 0110: LDR/STR imm5*4
        0x6 => {
            let is_load = ((hw >> 11) & 1) != 0;
            op.kind = if is_load {
                OpKind::LoadImm
            } else {
                OpKind::StoreImm
            };
            op.rd = (hw & 0x7) as u8;
            op.rn = ((hw >> 3) & 0x7) as u8;
            op.imm = u32::from((hw >> 6) & 0x1F) << 2;
            op.aux = 4;
        }
        // 0111: LDRB/STRB imm5
        0x7 => {
            let is_load = ((hw >> 11) & 1) != 0;
            op.kind = if is_load {
                OpKind::LoadImm
            } else {
                OpKind::StoreImm
            };
            op.rd = (hw & 0x7) as u8;
            op.rn = ((hw >> 3) & 0x7) as u8;
            op.imm = u32::from((hw >> 6) & 0x1F);
            op.aux = 0;
        }
        // 1000: LDRH/STRH imm5*2
        0x8 => {
            let is_load = ((hw >> 11) & 1) != 0;
            op.kind = if is_load {
                OpKind::LoadImm
            } else {
                OpKind::StoreImm
            };
            op.rd = (hw & 0x7) as u8;
            op.rn = ((hw >> 3) & 0x7) as u8;
            op.imm = u32::from((hw >> 6) & 0x1F) << 1;
            op.aux = 2;
        }
        // 1001: SP-relative LDR/STR
        0x9 => {
            let is_load = ((hw >> 11) & 1) != 0;
            op.kind = if is_load {
                OpKind::LoadImm
            } else {
                OpKind::StoreImm
            };
            op.rd = ((hw >> 8) & 0x7) as u8;
            op.rn = 13;
            op.imm = u32::from(hw & 0xFF) << 2;
            op.aux = 4;
        }
        // 1010: ADR (PC-rel) / ADD Rd, SP, #imm8*4
        0xA => {
            let rd = ((hw >> 8) & 0x7) as u8;
            let imm = u32::from(hw & 0xFF) << 2;
            if ((hw >> 11) & 1) == 0 {
                op.kind = OpKind::MovImm;
                op.rd = rd;
                op.imm = (insn_pc.wrapping_add(4) & !3).wrapping_add(imm);
            } else {
                op.kind = OpKind::AddImm;
                op.rd = rd;
                op.rn = 13;
                op.imm = imm;
            }
        }
        // 1011: Miscellaneous 16-bit instructions
        0xB => decode_misc16(hw, insn_pc, &mut op, &mut ends_block, &mut new_it),
        // 1100: STMIA / LDMIA
        0xC => {
            let is_load = ((hw >> 11) & 1) != 0;
            let rn = ((hw >> 8) & 0x7) as u8;
            let reglist = u32::from(hw & 0xFF);
            op.kind = if is_load { OpKind::Ldm } else { OpKind::Stm };
            op.rn = rn;
            op.aux = 0; // IA
            op.flags = FLAG_WRITEBACK;
            op.imm = reglist;
        }
        // 1101: Conditional B<cc>, UDF, SVC
        0xD => {
            let bcond = ((hw >> 8) & 0xF) as u8;
            if bcond < 0xE {
                let disp = (i32::from((hw & 0xFF) as i8)) << 1;
                op.kind = OpKind::Branch;
                op.cond = bcond;
                op.imm = insn_pc.wrapping_add(4).wrapping_add(disp as u32) & !1;
                ends_block = true;
            } else if bcond == 0xE {
                op.kind = OpKind::Udf;
                op.imm = insn_pc;
                ends_block = true;
            } else {
                op.kind = OpKind::Svc;
                op.aux = (hw & 0xFF) as u8;
                ends_block = true;
            }
        }
        // 1110: Unconditional B (11100) — 11101 is start of 32-bit Thumb-2
        _ => {
            let imm11 = i32::from(hw & 0x7FF);
            let disp = ((imm11 << 21) >> 20) as u32;
            op.kind = OpKind::Branch;
            op.imm = insn_pc.wrapping_add(4).wrapping_add(disp) & !1;
            ends_block = true;
        }
    }

    // Silence unused-constant lint if FLAG_HAS_IMM_CARRY/FLAG_EXT_ADD are only used in decode32.
    let _ = (FLAG_HAS_IMM_CARRY, FLAG_EXT_ADD, FLAG_PREINDEX);

    (op, ends_block, new_it)
}

fn decode_misc16(
    hw: u16,
    insn_pc: u32,
    op: &mut ArmOp,
    ends_block: &mut bool,
    new_it: &mut Option<u8>,
) {
    match (hw >> 8) & 0xF {
        // ADD/SUB SP, #imm7*4
        0x0 => {
            let is_sub = ((hw >> 7) & 1) != 0;
            op.kind = if is_sub {
                OpKind::SubImm
            } else {
                OpKind::AddImm
            };
            op.rd = 13;
            op.rn = 13;
            op.imm = u32::from(hw & 0x7F) << 2;
        }
        // CBZ / CBNZ
        0x1 | 0x3 | 0x9 | 0xB => {
            let is_nz = ((hw >> 11) & 1) != 0;
            let i = u32::from((hw >> 9) & 1);
            let imm5 = u32::from((hw >> 3) & 0x1F);
            let off = (i << 6) | (imm5 << 1);
            op.kind = OpKind::Cbz;
            op.rn = (hw & 0x7) as u8;
            op.aux = u8::from(is_nz);
            op.imm = insn_pc.wrapping_add(4).wrapping_add(off) & !1;
            *ends_block = true;
        }
        // SXTH / SXTB / UXTH / UXTB
        0x2 => {
            op.kind = OpKind::Extend;
            op.rd = (hw & 0x7) as u8;
            op.rm = ((hw >> 3) & 0x7) as u8;
            op.shift = 0;
            op.aux = match (hw >> 6) & 0x3 {
                0 => 2, // SXTH
                1 => 0, // SXTB
                2 => 3, // UXTH
                _ => 1, // UXTB
            };
        }
        // PUSH {reglist, LR}
        0x4 | 0x5 => {
            let m = u32::from((hw >> 8) & 1);
            let reglist = u32::from(hw & 0xFF) | (m << 14);
            op.kind = OpKind::Stm;
            op.rn = 13;
            op.aux = 1; // DB
            op.flags = FLAG_WRITEBACK;
            op.imm = reglist;
        }
        // CPSID / CPSIE
        0x6 => {
            if (hw & 0xFFE0) == 0xB660 {
                op.kind = OpKind::Cps;
                op.aux = ((hw >> 4) & 1) as u8; // 0=CPSIE, 1=CPSID
                op.flags = (hw & 0x3) as u8; // bit0 = i (or f? ARM: bit1=i, bit0=f!)
                *ends_block = true;
            } else {
                op.kind = OpKind::Udf;
                op.imm = insn_pc;
                *ends_block = true;
            }
        }
        // REV / REV16 / REVSH
        0xA => {
            op.kind = OpKind::BitOp;
            op.rd = (hw & 0x7) as u8;
            op.rm = ((hw >> 3) & 0x7) as u8;
            op.aux = match (hw >> 6) & 0x3 {
                0 => 0, // REV
                1 => 1, // REV16
                3 => 2, // REVSH
                _ => {
                    op.kind = OpKind::Udf;
                    op.imm = insn_pc;
                    *ends_block = true;
                    0
                }
            };
        }
        // POP {reglist, PC}
        0xC | 0xD => {
            let p = u32::from((hw >> 8) & 1);
            let reglist = u32::from(hw & 0xFF) | (p << 15);
            op.kind = OpKind::Ldm;
            op.rn = 13;
            op.aux = 0; // IA
            op.flags = FLAG_WRITEBACK;
            op.imm = reglist;
            if p != 0 {
                *ends_block = true;
            }
        }
        // BKPT
        0xE => {
            op.kind = OpKind::Bkpt;
            op.aux = (hw & 0xFF) as u8;
            *ends_block = true;
        }
        // IT & Hints
        0xF => {
            let mask = (hw & 0xF) as u8;
            if mask != 0 {
                op.kind = OpKind::Nop;
                *new_it = Some((hw & 0xFF) as u8);
            } else {
                match (hw >> 4) & 0xF {
                    // WFE (2), WFI (3)
                    2 | 3 => {
                        op.kind = OpKind::Wfi;
                        *ends_block = true;
                    }
                    // NOP (0), YIELD (1), SEV (4)
                    _ => op.kind = OpKind::Nop,
                }
            }
        }
        _ => {
            op.kind = OpKind::Udf;
            op.imm = insn_pc;
            *ends_block = true;
        }
    }
}
