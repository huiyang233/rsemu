//! Thumb-2 (32-bit) instruction decoder for ARMv7-M / ARMv7E-M (`InterpArmM`).

use super::{
    ArmOp, FLAG_EXT_ADD, FLAG_HAS_IMM_CARRY, FLAG_IMM_CARRY, FLAG_IS_LIT, FLAG_PREINDEX,
    FLAG_SET_FLAGS, FLAG_WRITEBACK, OpKind,
};

/// Expands a Thumb-2 12-bit modified immediate (`i:imm3:imm8`).
///
/// Returns `(imm32, carry_out_opt)` where `Some(c)` indicates bit 31 overrides `C` on logical ops.
#[inline]
pub(crate) fn thumb_expand_imm_c(imm12: u16) -> (u32, Option<bool>) {
    let top = (imm12 >> 10) & 0x3;
    let imm8 = u32::from(imm12 & 0xFF);
    if top == 0 {
        let val = match (imm12 >> 8) & 0x3 {
            0 => imm8,
            1 => (imm8 << 16) | imm8,
            2 => (imm8 << 24) | (imm8 << 8),
            _ => imm8.wrapping_mul(0x0101_0101),
        };
        (val, None)
    } else {
        let unrot = 0x80u32 | u32::from(imm12 & 0x7F);
        let rot = u32::from((imm12 >> 7) & 0x1F);
        let val = unrot.rotate_right(rot);
        (val, Some((val >> 31) != 0))
    }
}

/// Decodes a 32-bit Thumb-2 instruction (`hw1` at `insn_pc`, `hw2` at `insn_pc + 2`).
///
/// Returns `(op, ends_block)`.
pub(crate) fn decode_t32(hw1: u16, hw2: u16, insn_pc: u32, cond: u8) -> (ArmOp, bool) {
    let mut op = ArmOp {
        kind: OpKind::Udf,
        cond,
        rd: 0,
        rn: 0,
        rm: 0,
        flags: 0,
        shift: 0,
        aux: 0,
        imm: insn_pc,
        next_off: 0,
    };
    let mut ends_block = false;

    match hw1 >> 9 {
        // 1110100: LDM/STM/PUSH/POP/LDRD/STRD/LDREX/STREX/TBB/TBH
        0b1110100 => decode_ls_multi_dual_excl(hw1, hw2, insn_pc, &mut op, &mut ends_block),
        // 1110101: Data-processing (shifted register)
        0b1110101 => decode_dp_shifted(hw1, hw2, &mut op, &mut ends_block),
        // 1110110, 1110111, 1111110, 1111111: Coprocessor / VFP (FPv4-SP / VFPv4)
        0b1110110 | 0b1110111 | 0b1111110 | 0b1111111 => {
            let cp = (hw2 >> 8) & 0xF;
            if cp == 10 || cp == 11 {
                op.kind = OpKind::Vfp;
                op.imm = (u32::from(hw1) << 16) | u32::from(hw2);
            } else {
                ends_block = true;
            }
        }
        // 11110xx: Data-processing (modified imm / plain binary imm) or Branches & misc control
        0b1111000..=0b1111011 => {
            if (hw2 & 0x8000) != 0 {
                decode_branch_misc(hw1, hw2, insn_pc, &mut op, &mut ends_block);
            } else if (hw1 & 0x0200) == 0 {
                decode_dp_mod_imm(hw1, hw2, &mut op, &mut ends_block);
            } else {
                decode_dp_plain_imm(hw1, hw2, insn_pc, &mut op);
            }
        }
        // 1111100: Single data item loads/stores
        0b1111100 => decode_single_ls(hw1, hw2, insn_pc, &mut op, &mut ends_block),
        // 1111101: Data-processing (register), multiply, long multiply, divide
        0b1111101 => decode_dp_reg_mul_div(hw1, hw2, insn_pc, &mut op, &mut ends_block),
        _ => {
            ends_block = true;
        }
    }

    (op, ends_block)
}

fn decode_ls_multi_dual_excl(
    hw1: u16,
    hw2: u16,
    insn_pc: u32,
    op: &mut ArmOp,
    ends_block: &mut bool,
) {
    let op2 = (hw1 >> 4) & 0x1F;
    let rn = (hw1 & 0xF) as u8;
    let is_load = (op2 & 1) != 0;
    let wb = (op2 & 2) != 0;
    let pu = (hw1 >> 7) & 0x3; // 00, 01 (IA), 10 (DB), 11

    // Bit 6 == 0 and (pu == 01 || pu == 10): LDMIA/STMIA/LDMDB/STMDB (incl. PUSH.W/POP.W)
    if (hw1 & 0x0040) == 0 && (pu == 1 || pu == 2) {
        let reglist = u32::from(hw2);
        op.kind = if is_load { OpKind::Ldm } else { OpKind::Stm };
        op.rn = rn;
        op.aux = u8::from(pu == 2); // 0=IA, 1=DB
        op.flags = if wb { FLAG_WRITEBACK } else { 0 };
        op.imm = reglist;
        if is_load && (reglist & (1 << 15)) != 0 {
            *ends_block = true;
        }
        return;
    }

    // Exclusive word: 0xE840 (STREX) / 0xE850 (LDREX)
    if pu == 0 && (hw1 & 0x0060) == 0x0040 {
        let rt = ((hw2 >> 12) & 0xF) as u8;
        let imm = u32::from(hw2 & 0xFF) << 2;
        op.rn = rn;
        op.aux = 4; // word
        op.imm = imm;
        if is_load {
            op.kind = OpKind::Ldrex;
            op.rd = rt;
        } else {
            op.kind = OpKind::Strex;
            op.rd = ((hw2 >> 8) & 0xF) as u8; // status Rd
            op.rm = rt; // value Rt
        }
        return;
    }

    // 0xE8C0 / 0xE8D0: STREXB/STREXH / LDREXB/LDREXH / TBB/TBH
    if (hw1 & 0x01E0) == 0x00C0 {
        let op3 = (hw2 >> 4) & 0xF;
        let rt = ((hw2 >> 12) & 0xF) as u8;
        let rd_or_rm = (hw2 & 0xF) as u8;
        if is_load {
            match op3 {
                0 | 1 => {
                    op.kind = OpKind::Tb;
                    op.rn = rn;
                    op.rm = rd_or_rm;
                    op.aux = op3 as u8; // 0=TBB, 1=TBH
                    op.imm = insn_pc.wrapping_add(4);
                    *ends_block = true;
                }
                4 | 5 => {
                    op.kind = OpKind::Ldrex;
                    op.rd = rt;
                    op.rn = rn;
                    op.aux = if op3 == 4 { 0 } else { 2 };
                    op.imm = 0;
                }
                _ => *ends_block = true,
            }
        } else if op3 == 4 || op3 == 5 {
            op.kind = OpKind::Strex;
            op.rd = rd_or_rm;
            op.rm = rt;
            op.rn = rn;
            op.aux = if op3 == 4 { 0 } else { 2 };
            op.imm = 0;
        } else {
            *ends_block = true;
        }
        return;
    }

    // LDRD / STRD (all remaining with bit 6 == 1)
    if (hw1 & 0x0040) != 0 {
        let p = ((hw1 >> 8) & 1) != 0;
        let u = ((hw1 >> 7) & 1) != 0;
        let imm = u32::from(hw2 & 0xFF) << 2;
        let signed_off = if u { imm } else { imm.wrapping_neg() };
        op.kind = if is_load { OpKind::Ldrd } else { OpKind::Strd };
        op.rd = ((hw2 >> 12) & 0xF) as u8; // Rt
        op.aux = ((hw2 >> 8) & 0xF) as u8; // Rt2
        op.rn = rn;
        op.imm = signed_off;
        op.flags = (if p { FLAG_PREINDEX } else { 0 }) | (if wb { FLAG_WRITEBACK } else { 0 });
        return;
    }

    *ends_block = true;
}

fn decode_dp_shifted(hw1: u16, hw2: u16, op: &mut ArmOp, ends_block: &mut bool) {
    let opc = (hw1 >> 5) & 0xF;
    let s = ((hw1 >> 4) & 1) != 0;
    let rn = (hw1 & 0xF) as u8;
    let rd = ((hw2 >> 8) & 0xF) as u8;
    let rm = (hw2 & 0xF) as u8;
    let stype = ((hw2 >> 4) & 0x3) as u8;
    let imm5 = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
    // LSR #0 -> #32, ASR #0 -> #32, ROR #0 -> RRX (stype=3, amt=0)
    let amt = if (stype == 1 || stype == 2) && imm5 == 0 {
        32
    } else {
        imm5
    };

    op.rd = rd;
    op.rn = rn;
    op.rm = rm;
    op.shift = (stype << 6) | amt;
    op.flags = if s { FLAG_SET_FLAGS } else { 0 };

    match opc {
        0x0 => {
            if rd == 15 && s {
                op.kind = OpKind::TstReg;
            } else {
                op.kind = OpKind::AndReg;
            }
        }
        0x1 => op.kind = OpKind::BicReg,
        0x2 => {
            if rn == 15 {
                op.kind = OpKind::MovReg;
            } else {
                op.kind = OpKind::OrrReg;
            }
        }
        0x3 => {
            if rn == 15 {
                op.kind = OpKind::MvnReg;
            } else {
                op.kind = OpKind::OrnReg;
            }
        }
        0x4 => {
            if rd == 15 && s {
                op.kind = OpKind::TeqReg;
            } else {
                op.kind = OpKind::EorReg;
            }
        }
        0x6 => {
            if !s && (hw2 & 0x0010) == 0 {
                op.kind = OpKind::Pkh;
                op.aux = ((hw2 >> 5) & 1) as u8; // 0=PKHBT, 1=PKHTB
                op.shift = imm5;
            } else {
                op.kind = OpKind::Udf;
                *ends_block = true;
                return;
            }
        }
        0x8 => {
            if rd == 15 && s {
                op.kind = OpKind::CmnReg;
            } else {
                op.kind = OpKind::AddReg;
            }
        }
        0xA => op.kind = OpKind::AdcReg,
        0xB => op.kind = OpKind::SbcReg,
        0xD => {
            if rd == 15 && s {
                op.kind = OpKind::CmpReg;
            } else {
                op.kind = OpKind::SubReg;
            }
        }
        0xE => op.kind = OpKind::RsbReg,
        _ => {
            op.kind = OpKind::Udf;
            *ends_block = true;
            return;
        }
    }

    // Non-flag-setting PC writes terminate the block.
    if rd == 15
        && !matches!(
            op.kind,
            OpKind::TstReg | OpKind::TeqReg | OpKind::CmnReg | OpKind::CmpReg
        )
    {
        *ends_block = true;
    }
}

fn decode_dp_mod_imm(hw1: u16, hw2: u16, op: &mut ArmOp, ends_block: &mut bool) {
    let opc = (hw1 >> 5) & 0xF;
    let s = ((hw1 >> 4) & 1) != 0;
    let rn = (hw1 & 0xF) as u8;
    let rd = ((hw2 >> 8) & 0xF) as u8;
    let imm12 = (((hw1 >> 10) & 1) << 11) | (((hw2 >> 12) & 0x7) << 8) | (hw2 & 0xFF);
    let (imm32, carry_opt) = thumb_expand_imm_c(imm12);

    op.rd = rd;
    op.rn = rn;
    op.imm = imm32;
    op.flags = if s { FLAG_SET_FLAGS } else { 0 };
    if let Some(c) = carry_opt {
        op.flags |= FLAG_HAS_IMM_CARRY | if c { FLAG_IMM_CARRY } else { 0 };
    }

    match opc {
        0x0 => {
            op.kind = if rd == 15 && s {
                OpKind::TstImm
            } else {
                OpKind::AndImm
            }
        }
        0x1 => op.kind = OpKind::BicImm,
        0x2 => {
            op.kind = if rn == 15 {
                OpKind::MovImm
            } else {
                OpKind::OrrImm
            }
        }
        0x3 => {
            op.kind = if rn == 15 {
                OpKind::MvnImm
            } else {
                OpKind::OrnImm
            }
        }
        0x4 => {
            op.kind = if rd == 15 && s {
                OpKind::TeqImm
            } else {
                OpKind::EorImm
            }
        }
        0x8 => {
            op.kind = if rd == 15 && s {
                OpKind::CmnImm
            } else {
                OpKind::AddImm
            }
        }
        0xA => op.kind = OpKind::AdcImm,
        0xB => op.kind = OpKind::SbcImm,
        0xD => {
            op.kind = if rd == 15 && s {
                OpKind::CmpImm
            } else {
                OpKind::SubImm
            }
        }
        0xE => op.kind = OpKind::RsbImm,
        _ => {
            op.kind = OpKind::Udf;
            *ends_block = true;
            return;
        }
    }

    if rd == 15
        && !matches!(
            op.kind,
            OpKind::TstImm | OpKind::TeqImm | OpKind::CmnImm | OpKind::CmpImm
        )
    {
        *ends_block = true;
    }
}

fn decode_dp_plain_imm(hw1: u16, hw2: u16, insn_pc: u32, op: &mut ArmOp) {
    let op_hi = (hw1 >> 4) & 0x1F;
    let rn = (hw1 & 0xF) as u8;
    let rd = ((hw2 >> 8) & 0xF) as u8;
    let imm12 = (((hw1 >> 10) & 1) << 11) | (((hw2 >> 12) & 0x7) << 8) | (hw2 & 0xFF);

    op.rd = rd;
    op.rn = rn;
    match op_hi {
        // ADDW / ADR (add)
        0x00 => {
            if rn == 15 {
                op.kind = OpKind::MovImm;
                op.imm = (insn_pc.wrapping_add(4) & !3).wrapping_add(u32::from(imm12));
            } else {
                op.kind = OpKind::AddImm;
                op.imm = u32::from(imm12);
            }
        }
        // MOVW
        0x04 => {
            let imm16 = (u32::from(hw1 & 0xF) << 12) | u32::from(imm12);
            op.kind = OpKind::MovImm;
            op.imm = imm16;
        }
        // SUBW / ADR (sub)
        0x0A => {
            if rn == 15 {
                op.kind = OpKind::MovImm;
                op.imm = (insn_pc.wrapping_add(4) & !3).wrapping_sub(u32::from(imm12));
            } else {
                op.kind = OpKind::SubImm;
                op.imm = u32::from(imm12);
            }
        }
        // MOVT
        0x0C => {
            let imm16 = (u32::from(hw1 & 0xF) << 12) | u32::from(imm12);
            op.kind = OpKind::Movt;
            op.imm = imm16 << 16;
        }
        // SSAT (0x10 / 0x12)
        0x10 | 0x12 => {
            let sat_imm = ((hw2 & 0x1F) + 1) as u8;
            let sh = (((hw1 >> 5) & 1) << 6) as u8; // 0=LSL, 1=ASR
            let imm5 = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
            let amt = if sh != 0 && imm5 == 0 { 32 } else { imm5 };
            op.kind = OpKind::Sat;
            op.aux = sat_imm;
            op.shift = sh | amt;
            op.flags = 1; // signed
        }
        // SBFX
        0x14 => {
            let lsb = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
            let width = ((hw2 & 0x1F) + 1) as u8;
            op.kind = OpKind::Bfx;
            op.aux = lsb;
            op.imm = u32::from(width);
            op.flags = 1; // signed
        }
        // BFI / BFC
        0x16 => {
            let lsb = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
            let msb = (hw2 & 0x1F) as u8;
            op.kind = OpKind::Bfi;
            op.aux = lsb;
            op.imm = u32::from(msb);
        }
        // USAT (0x18 / 0x1A)
        0x18 | 0x1A => {
            let sat_imm = (hw2 & 0x1F) as u8;
            let sh = (((hw1 >> 5) & 1) << 6) as u8;
            let imm5 = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
            let amt = if sh != 0 && imm5 == 0 { 32 } else { imm5 };
            op.kind = OpKind::Sat;
            op.aux = sat_imm;
            op.shift = sh | amt;
            op.flags = 0; // unsigned
        }
        // UBFX
        0x1C => {
            let lsb = (((hw2 >> 12) & 0x7) << 2 | ((hw2 >> 6) & 0x3)) as u8;
            let width = ((hw2 & 0x1F) + 1) as u8;
            op.kind = OpKind::Bfx;
            op.aux = lsb;
            op.imm = u32::from(width);
            op.flags = 0; // unsigned
        }
        _ => {
            op.kind = OpKind::Udf;
            op.imm = insn_pc;
        }
    }
}

fn decode_branch_misc(hw1: u16, hw2: u16, insn_pc: u32, op: &mut ArmOp, ends_block: &mut bool) {
    let op2 = hw2 & 0xD000;
    let s = u32::from((hw1 >> 10) & 1);
    let j1 = u32::from((hw2 >> 13) & 1);
    let j2 = u32::from((hw2 >> 11) & 1);
    let imm11 = u32::from(hw2 & 0x7FF);

    match op2 {
        // BL (T1)
        0xD000 => {
            let i1 = (!(j1 ^ s)) & 1;
            let i2 = (!(j2 ^ s)) & 1;
            let imm10 = u32::from(hw1 & 0x3FF);
            let raw = (s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1);
            let disp = ((raw as i32) << 7) >> 7;
            op.kind = OpKind::Bl;
            op.imm = insn_pc.wrapping_add(4).wrapping_add(disp as u32) & !1;
            *ends_block = true;
        }
        // B.W (T4)
        0x9000 => {
            let i1 = (!(j1 ^ s)) & 1;
            let i2 = (!(j2 ^ s)) & 1;
            let imm10 = u32::from(hw1 & 0x3FF);
            let raw = (s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1);
            let disp = ((raw as i32) << 7) >> 7;
            op.kind = OpKind::Branch;
            op.imm = insn_pc.wrapping_add(4).wrapping_add(disp as u32) & !1;
            *ends_block = true;
        }
        // B<cc>.W (T3) or Misc control / MRS / MSR / Hints / UDF.W
        0x8000 => {
            let bcond = ((hw1 >> 6) & 0xF) as u8;
            if bcond < 0xE {
                let imm6 = u32::from(hw1 & 0x3F);
                let raw = (s << 20) | (j2 << 19) | (j1 << 18) | (imm6 << 12) | (imm11 << 1);
                let disp = ((raw as i32) << 11) >> 11;
                op.kind = OpKind::Branch;
                op.cond = bcond;
                op.imm = insn_pc.wrapping_add(4).wrapping_add(disp as u32) & !1;
                *ends_block = true;
            } else {
                match hw1 & 0xFFF0 {
                    // MSR (reg)
                    0xF380 => {
                        op.kind = OpKind::Msr;
                        op.rn = (hw1 & 0xF) as u8;
                        op.aux = (hw2 & 0xFF) as u8;
                        op.flags = ((hw2 >> 10) & 0x3) as u8;
                        *ends_block = true;
                    }
                    // Hints: NOP.W, YIELD.W, WFE.W, WFI.W, SEV.W
                    0xF3A0 => {
                        let hint = (hw2 >> 4) & 0xF;
                        if hint == 0 && ((hw2 & 0xF) == 2 || (hw2 & 0xF) == 3) {
                            op.kind = OpKind::Wfi;
                            *ends_block = true;
                        } else {
                            op.kind = OpKind::Nop;
                        }
                    }
                    // CLREX / DSB / DMB / ISB
                    0xF3B0 => {
                        let sub = hw2 & 0x00F0;
                        if sub == 0x0020 {
                            op.kind = OpKind::Clrex;
                        } else {
                            op.kind = OpKind::Nop;
                            if matches!(sub, 0x0040 | 0x0050 | 0x0060) {
                                *ends_block = true;
                            }
                        }
                    }
                    // MRS
                    0xF3E0 => {
                        op.kind = OpKind::Mrs;
                        op.rd = ((hw2 >> 8) & 0xF) as u8;
                        op.aux = (hw2 & 0xFF) as u8;
                    }
                    _ => {
                        op.kind = OpKind::Udf;
                        op.imm = insn_pc;
                        *ends_block = true;
                    }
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

fn decode_single_ls(hw1: u16, hw2: u16, insn_pc: u32, op: &mut ArmOp, ends_block: &mut bool) {
    let size = (hw1 >> 5) & 0x3; // 0=byte, 1=half, 2=word
    let sign = ((hw1 >> 8) & 1) != 0;
    let is_load = ((hw1 >> 4) & 1) != 0;
    let rn = (hw1 & 0xF) as u8;
    let rt = ((hw2 >> 12) & 0xF) as u8;
    let width = match size {
        0 => u8::from(sign),     // 0=u8, 1=s8
        1 => 2 + u8::from(sign), // 2=u16, 3=s16
        _ => 4,                  // 4=u32
    };

    op.rd = rt;
    op.rn = rn;
    op.aux = width;

    // PC-relative literal load (rn == 15)
    if rn == 15 && is_load {
        let u = ((hw1 >> 7) & 1) != 0;
        let imm12 = u32::from(hw2 & 0xFFF);
        let base = insn_pc.wrapping_add(4) & !3;
        op.kind = OpKind::LoadImm;
        op.flags = FLAG_IS_LIT;
        op.imm = if u {
            base.wrapping_add(imm12)
        } else {
            base.wrapping_sub(imm12)
        };
        if rt == 15 {
            *ends_block = true;
        }
        return;
    }

    if (hw1 & 0x0080) != 0 {
        // 12-bit unsigned offset
        op.kind = if is_load {
            OpKind::LoadImm
        } else {
            OpKind::StoreImm
        };
        op.imm = u32::from(hw2 & 0xFFF);
    } else if (hw2 & 0x0800) != 0 {
        // 8-bit immediate with P/U/W (also covers LDRT/STRT when P=1,U=1,W=0,bit10..8=110)
        let p = ((hw2 >> 10) & 1) != 0;
        let u = ((hw2 >> 9) & 1) != 0;
        let w = ((hw2 >> 8) & 1) != 0;
        let imm8 = u32::from(hw2 & 0xFF);
        op.kind = if is_load {
            OpKind::LoadImm
        } else {
            OpKind::StoreImm
        };
        op.imm = if u { imm8 } else { imm8.wrapping_neg() };
        op.flags = (if p { FLAG_PREINDEX } else { 0 }) | (if w { FLAG_WRITEBACK } else { 0 });
    } else {
        // Register offset with optional LSL #0..3
        op.kind = if is_load {
            OpKind::LoadReg
        } else {
            OpKind::StoreReg
        };
        op.rm = (hw2 & 0xF) as u8;
        op.shift = ((hw2 >> 4) & 0x3) as u8;
    }

    if is_load && rt == 15 {
        *ends_block = true;
    }
}

fn decode_dp_reg_mul_div(hw1: u16, hw2: u16, insn_pc: u32, op: &mut ArmOp, ends_block: &mut bool) {
    let rn = (hw1 & 0xF) as u8;
    let rm = (hw2 & 0xF) as u8;

    if (hw1 & 0xFF00) == 0xFA00 {
        let op1 = (hw1 >> 4) & 0xF;
        let op2 = (hw2 >> 4) & 0xF;
        let rd = ((hw2 >> 8) & 0xF) as u8;
        op.rd = rd;
        op.rn = rn;
        op.rm = rm;

        // LSL.W / LSR.W / ASR.W / ROR.W (register shift)
        if op1 <= 7 && op2 == 0 {
            op.kind = OpKind::ShiftReg;
            op.aux = (op1 >> 1) as u8;
            op.flags = if (op1 & 1) != 0 { FLAG_SET_FLAGS } else { 0 };
            return;
        }
        // SXTH / UXTH / SXTB / UXTB / SXTAH / UXTAH / SXTAB / UXTAB
        if op1 <= 5 && (op2 & 0xC) == 0x8 {
            op.kind = OpKind::Extend;
            op.shift = ((op2 & 0x3) * 8) as u8;
            op.aux = match op1 {
                0 => 2, // SXTH
                1 => 3, // UXTH
                4 => 0, // SXTB
                5 => 1, // UXTB
                _ => {
                    op.kind = OpKind::Udf;
                    *ends_block = true;
                    return;
                }
            };
            if rn != 15 {
                op.flags = FLAG_EXT_ADD;
            }
            return;
        }
        // REV.W / REV16.W / RBIT / REVSH.W
        if op1 == 0x9 && (op2 & 0xC) == 0x8 {
            op.kind = OpKind::BitOp;
            op.aux = (op2 & 0x3) as u8; // 0=REV, 1=REV16, 2=RBIT, 3=REVSH
            if op.aux == 2 {
                op.aux = 3; // map RBIT -> 3
            } else if op.aux == 3 {
                op.aux = 2; // map REVSH -> 2
            }
            return;
        }
        // CLZ
        if op1 == 0xB && op2 == 0x8 {
            op.kind = OpKind::BitOp;
            op.aux = 4;
            return;
        }
        op.kind = OpKind::Udf;
        op.imm = insn_pc;
        *ends_block = true;
        return;
    }

    // Multiply / Long multiply / Divide (0xFB00..=0xFBFF)
    let op1 = (hw1 >> 4) & 0x7;
    let op2 = (hw2 >> 4) & 0xF;
    let ra_or_lo = ((hw2 >> 12) & 0xF) as u8;
    let rd_or_hi = ((hw2 >> 8) & 0xF) as u8;
    op.rn = rn;
    op.rm = rm;

    if (hw1 & 0xFF80) == 0xFB00 {
        op.rd = rd_or_hi;
        op.aux = ra_or_lo;
        if op1 == 0 && op2 == 0 {
            op.kind = if ra_or_lo == 15 {
                OpKind::Mul
            } else {
                OpKind::Mla
            };
            return;
        }
        if op1 == 0 && op2 == 1 {
            op.kind = OpKind::Mls;
            return;
        }
        // ARMv7E-M DSP 32-bit multiply family (0xFB10..=0xFB7F, DDI0403E §A7.7).
        if matches!(
            (op1, op2),
            (1, 0..=3) | (2, 0..=1) | (3, 0..=1) | (4, 0..=1) | (5, 0..=1) | (6, 0..=1) | (7, 0)
        ) {
            op.kind = OpKind::DspMul;
            op.shift = ((op1 as u8) << 4) | (op2 as u8);
            return;
        }
    } else if (hw1 & 0xFF80) == 0xFB80 {
        op.rd = ra_or_lo;
        op.aux = rd_or_hi;
        match (op1, op2) {
            (0, 0) => {
                op.kind = OpKind::Smull;
                return;
            }
            (1, 0xF) => {
                op.kind = OpKind::Sdiv;
                op.rd = rd_or_hi;
                return;
            }
            (2, 0) => {
                op.kind = OpKind::Umull;
                return;
            }
            (3, 0xF) => {
                op.kind = OpKind::Udiv;
                op.rd = rd_or_hi;
                return;
            }
            (4, 0) => {
                op.kind = OpKind::Smlal;
                return;
            }
            (6, 0) => {
                op.kind = OpKind::Umlal;
                return;
            }
            _ => {}
        }
    }

    op.kind = OpKind::Udf;
    op.imm = insn_pc;
    *ends_block = true;
}
