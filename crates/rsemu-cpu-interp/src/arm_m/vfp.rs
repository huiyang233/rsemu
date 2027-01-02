//! FPv4-SP / VFPv4 (ARM Cortex-M4F) instruction execution for `InterpArmM`.
//!
//! Covers Thumb-2 encodings with `hw1 >> 9` in `0b1110110 | 0b1110111 | 0b1111110 | 0b1111111`
//! and coprocessor field `cp == 10` (single-precision `f32`) or `cp == 11` (double-precision `f64`).

use super::exec::ExecState;

/// Decodes a single-precision (`is_dp == false`) or double-precision (`is_dp == true`)
/// register index from `(vd, d)`.
#[inline(always)]
fn vreg_idx(v: u16, bit: u16, is_dp: bool) -> usize {
    if is_dp {
        (((bit & 1) << 4) | (v & 0xF)) as usize
    } else {
        (((v & 0xF) << 1) | (bit & 1)) as usize
    }
}

#[inline(always)]
fn read_d_bits(st: &ExecState<'_, '_>, d_idx: usize) -> Result<u64, String> {
    if d_idx >= 16 {
        return Err(format!("VFP double register D{d_idx} out of range"));
    }
    let lo = u64::from(st.s[d_idx * 2]);
    let hi = u64::from(st.s[d_idx * 2 + 1]);
    Ok((hi << 32) | lo)
}

#[inline(always)]
fn write_d_bits(st: &mut ExecState<'_, '_>, d_idx: usize, bits: u64) -> Result<(), String> {
    if d_idx >= 16 {
        return Err(format!("VFP double register D{d_idx} out of range"));
    }
    st.s[d_idx * 2] = bits as u32;
    st.s[d_idx * 2 + 1] = (bits >> 32) as u32;
    Ok(())
}

#[inline(always)]
fn read_f32(st: &ExecState<'_, '_>, s_idx: usize) -> f32 {
    f32::from_bits(st.s[s_idx & 31])
}

#[inline(always)]
fn write_f32(st: &mut ExecState<'_, '_>, s_idx: usize, val: f32) {
    st.s[s_idx & 31] = val.to_bits();
}

#[inline(always)]
fn read_f64(st: &ExecState<'_, '_>, d_idx: usize) -> Result<f64, String> {
    Ok(f64::from_bits(read_d_bits(st, d_idx)?))
}

#[inline(always)]
fn write_f64(st: &mut ExecState<'_, '_>, d_idx: usize, val: f64) -> Result<(), String> {
    write_d_bits(st, d_idx, val.to_bits())
}

#[inline(always)]
fn expand_imm_f32(imm8: u8) -> f32 {
    let a = u32::from((imm8 >> 7) & 1);
    let b = (imm8 >> 6) & 1;
    let not_b = u32::from(b ^ 1);
    let rep = if b != 0 { 0x1Fu32 } else { 0 };
    let cdefgh = u32::from(imm8 & 0x3F);
    f32::from_bits((a << 31) | (not_b << 30) | (rep << 25) | (cdefgh << 19))
}

#[inline(always)]
fn expand_imm_f64(imm8: u8) -> f64 {
    let a = u64::from((imm8 >> 7) & 1);
    let b = (imm8 >> 6) & 1;
    let not_b = u64::from(b ^ 1);
    let rep = if b != 0 { 0xFFu64 } else { 0 };
    let cdefgh = u64::from(imm8 & 0x3F);
    f64::from_bits((a << 63) | (not_b << 62) | (rep << 54) | (cdefgh << 48))
}

#[inline(always)]
fn round_f64(val: f64, rmode: u32) -> f64 {
    match rmode {
        0 => val.round_ties_even(),
        1 => val.ceil(),
        2 => val.floor(),
        _ => val.trunc(),
    }
}

#[inline(always)]
fn set_fpscr_cmp(st: &mut ExecState<'_, '_>, ord: Option<std::cmp::Ordering>) {
    let nzcv = match ord {
        Some(std::cmp::Ordering::Less) => 0x8000_0000,
        Some(std::cmp::Ordering::Equal) => 0x6000_0000,
        Some(std::cmp::Ordering::Greater) => 0x2000_0000,
        None => 0x3000_0000,
    };
    st.fpscr = (st.fpscr & 0x0FFF_FFFF) | nzcv;
}

/// Executes a decoded VFP/FPv4-SP 32-bit Thumb-2 instruction (`hw1`, `hw2`) at `insn_pc`.
pub(crate) fn exec_vfp(
    st: &mut ExecState<'_, '_>,
    hw1: u16,
    hw2: u16,
    insn_pc: u32,
) -> Result<(), String> {
    let is_dp = ((hw2 >> 8) & 0xF) == 11;

    if (hw1 & 0x0200) == 0 {
        exec_vfp_load_store(st, hw1, hw2, insn_pc, is_dp)
    } else if (hw2 & 0x0010) != 0 {
        exec_vfp_core_xfer(st, hw1, hw2, is_dp)
    } else {
        exec_vfp_dp(st, hw1, hw2, is_dp)
    }
}

fn exec_vfp_load_store(
    st: &mut ExecState<'_, '_>,
    hw1: u16,
    hw2: u16,
    insn_pc: u32,
    is_dp: bool,
) -> Result<(), String> {
    let p = ((hw1 >> 8) & 1) != 0;
    let u = ((hw1 >> 7) & 1) != 0;
    let d = (hw1 >> 6) & 1;
    let w = ((hw1 >> 5) & 1) != 0;
    let l = ((hw1 >> 4) & 1) != 0;
    let rn = (hw1 & 0xF) as usize;
    let vd = (hw2 >> 12) & 0xF;
    let imm8 = u32::from(hw2 & 0xFF);

    // VMOV (two ARM core regs <-> two S-regs or one D-reg): P=0, U=0, W=1
    if !p && !u && w {
        let rt2 = rn;
        let rt = vd as usize;
        let m = (hw2 >> 5) & 1;
        let vm = hw2 & 0xF;
        if is_dp {
            let d_idx = vreg_idx(vm, m, true);
            if l {
                let bits = read_d_bits(st, d_idx)?;
                st.regs[rt] = bits as u32;
                st.regs[rt2] = (bits >> 32) as u32;
            } else {
                let bits = u64::from(st.regs[rt]) | (u64::from(st.regs[rt2]) << 32);
                write_d_bits(st, d_idx, bits)?;
            }
        } else {
            let s_idx = vreg_idx(vm, m, false);
            if s_idx + 1 >= 32 {
                return Err(format!("VFP 2-reg VMOV S{s_idx} out of range"));
            }
            if l {
                st.regs[rt] = st.s[s_idx];
                st.regs[rt2] = st.s[s_idx + 1];
            } else {
                st.s[s_idx] = st.regs[rt];
                st.s[s_idx + 1] = st.regs[rt2];
            }
        }
        return Ok(());
    }

    // VLDR / VSTR: P=1, W=0
    if p && !w {
        let base = if rn == 15 {
            insn_pc.wrapping_add(4) & !3
        } else {
            st.regs[rn]
        };
        let off = imm8 << 2;
        let addr = if u {
            base.wrapping_add(off)
        } else {
            base.wrapping_sub(off)
        };
        if is_dp {
            let d_idx = vreg_idx(vd, d, true);
            if l {
                let lo = st.load_mem(addr, 4)?;
                let hi = st.load_mem(addr.wrapping_add(4), 4)?;
                write_d_bits(st, d_idx, u64::from(lo) | (u64::from(hi) << 32))?;
            } else {
                let bits = read_d_bits(st, d_idx)?;
                st.store_mem(addr, 4, bits as u32)?;
                st.store_mem(addr.wrapping_add(4), 4, (bits >> 32) as u32)?;
            }
        } else {
            let s_idx = vreg_idx(vd, d, false);
            if l {
                st.s[s_idx] = st.load_mem(addr, 4)?;
            } else {
                let val = st.s[s_idx];
                st.store_mem(addr, 4, val)?;
            }
        }
        return Ok(());
    }

    // VLDM / VSTM / VPUSH / VPOP: (P=0, U=1) for IA, (P=1, U=0, W=1) for DB
    if (!p && u) || (p && !u && w) {
        let is_db = p && !u;
        let start = if is_dp {
            vreg_idx(vd, d, true) * 2
        } else {
            vreg_idx(vd, d, false)
        };
        let count = imm8 as usize;
        if start + count > 32 {
            return Err(format!(
                "VFP multi-register transfer out of range: start={start}, count={count}"
            ));
        }
        let base = st.regs[rn];
        let byte_len = imm8 << 2;
        let mut addr = if is_db {
            base.wrapping_sub(byte_len)
        } else {
            base
        };
        for i in 0..count {
            if l {
                st.s[start + i] = st.load_mem(addr, 4)?;
            } else {
                let val = st.s[start + i];
                st.store_mem(addr, 4, val)?;
            }
            addr = addr.wrapping_add(4);
        }
        if w {
            st.regs[rn] = if is_db {
                base.wrapping_sub(byte_len)
            } else {
                base.wrapping_add(byte_len)
            };
        }
        return Ok(());
    }

    Err(format!(
        "unsupported VFP load/store encoding: {hw1:04x} {hw2:04x}"
    ))
}

fn exec_vfp_core_xfer(
    st: &mut ExecState<'_, '_>,
    hw1: u16,
    hw2: u16,
    is_dp: bool,
) -> Result<(), String> {
    let opc1 = (hw1 >> 5) & 0x7;
    let l = ((hw1 >> 4) & 1) != 0;
    let vn = hw1 & 0xF;
    let rt = ((hw2 >> 12) & 0xF) as usize;
    let n = (hw2 >> 7) & 1;

    if !is_dp {
        match (opc1, vn) {
            // VMOV Sn, Rt / VMOV Rt, Sn
            (0, _) => {
                let s_idx = vreg_idx(vn, n, false);
                if l {
                    st.regs[rt] = st.s[s_idx];
                } else {
                    st.s[s_idx] = st.regs[rt];
                }
                return Ok(());
            }
            // VMSR FPSCR, Rt / VMRS Rt, FPSCR
            (7, 1) => {
                if l {
                    if rt == 15 {
                        st.set_apsr(st.fpscr);
                    } else {
                        st.regs[rt] = st.fpscr;
                    }
                } else {
                    st.fpscr = st.regs[rt];
                }
                return Ok(());
            }
            _ => {}
        }
    } else if (opc1 & 0b110) == 0 {
        // VMOV Dd[x], Rt / VMOV Rt, Dn[x] (opc1[0] selects low/high word, N selects D16+)
        let word_off = (opc1 & 1) as usize;
        let d_idx = vreg_idx(vn, n, true);
        if d_idx >= 16 {
            return Err(format!("VFP double register D{d_idx} out of range"));
        }
        let s_idx = d_idx * 2 + word_off;
        if l {
            st.regs[rt] = st.s[s_idx];
        } else {
            st.s[s_idx] = st.regs[rt];
        }
        return Ok(());
    }

    Err(format!(
        "unsupported VFP core transfer encoding: {hw1:04x} {hw2:04x}"
    ))
}

fn exec_vfp_dp(
    st: &mut ExecState<'_, '_>,
    hw1: u16,
    hw2: u16,
    is_dp: bool,
) -> Result<(), String> {
    let op1_hi = (hw1 >> 7) & 1;
    let d = (hw1 >> 6) & 1;
    let op1_lo = (hw1 >> 4) & 0x3;
    let op1 = (op1_hi << 2) | op1_lo;
    let vn = hw1 & 0xF;
    let vd = (hw2 >> 12) & 0xF;
    let n = (hw2 >> 7) & 1;
    let op3 = (hw2 >> 6) & 1;
    let m = (hw2 >> 5) & 1;
    let vm = hw2 & 0xF;

    let d_idx = vreg_idx(vd, d, is_dp);
    let n_idx = vreg_idx(vn, n, is_dp);
    let m_idx = vreg_idx(vm, m, is_dp);

    // Three-register arithmetic & fused multiply-add ops (op1 = 0..=6)
    if op1 <= 6 {
        if is_dp {
            let a = read_f64(st, n_idx)?;
            let b = read_f64(st, m_idx)?;
            let acc = read_f64(st, d_idx)?;
            let res = match (op1, op3) {
                (0, 0) => acc + a * b,        // VMLA
                (0, 1) => acc - a * b,        // VMLS
                (1, 0) => a * b - acc,        // VNMLS
                (1, 1) => -(acc + a * b),     // VNMLA
                (2, 0) => a * b,              // VMUL
                (2, 1) => -(a * b),           // VNMUL
                (3, 0) => a + b,              // VADD
                (3, 1) => a - b,              // VSUB
                (4, 0) => a / b,              // VDIV
                (5, 0) => a.mul_add(b, -acc), // VFNMS
                (5, 1) => (-a).mul_add(b, -acc), // VFNMA
                (6, 0) => a.mul_add(b, acc),  // VFMA
                (6, 1) => (-a).mul_add(b, acc), // VFMS
                _ => {
                    return Err(format!("unsupported VFP f64 op: {hw1:04x} {hw2:04x}"));
                }
            };
            return write_f64(st, d_idx, res);
        } else {
            let a = read_f32(st, n_idx);
            let b = read_f32(st, m_idx);
            let acc = read_f32(st, d_idx);
            let res = match (op1, op3) {
                (0, 0) => acc + a * b,
                (0, 1) => acc - a * b,
                (1, 0) => a * b - acc,
                (1, 1) => -(acc + a * b),
                (2, 0) => a * b,
                (2, 1) => -(a * b),
                (3, 0) => a + b,
                (3, 1) => a - b,
                (4, 0) => a / b,
                (5, 0) => a.mul_add(b, -acc),
                (5, 1) => (-a).mul_add(b, -acc),
                (6, 0) => a.mul_add(b, acc),
                (6, 1) => (-a).mul_add(b, acc),
                _ => {
                    return Err(format!("unsupported VFP f32 op: {hw1:04x} {hw2:04x}"));
                }
            };
            write_f32(st, d_idx, res);
            return Ok(());
        }
    }

    // VMOV (imm): op1 == 7, op3 == 0
    if op3 == 0 {
        let imm8 = ((vn << 4) | vm) as u8;
        if is_dp {
            return write_f64(st, d_idx, expand_imm_f64(imm8));
        } else {
            write_f32(st, d_idx, expand_imm_f32(imm8));
            return Ok(());
        }
    }

    // Other unary / compare / convert ops: op1 == 7, op3 == 1
    let opc2 = vn;
    let opc3 = n;
    match opc2 {
        // VMOV (reg) / VABS
        0 => {
            if is_dp {
                let bits = read_d_bits(st, m_idx)?;
                let out = if opc3 == 0 {
                    bits
                } else {
                    bits & 0x7FFF_FFFF_FFFF_FFFF
                };
                return write_d_bits(st, d_idx, out);
            } else {
                let bits = st.s[m_idx];
                st.s[d_idx] = if opc3 == 0 { bits } else { bits & 0x7FFF_FFFF };
                return Ok(());
            }
        }
        // VNEG / VSQRT
        1 => {
            if is_dp {
                if opc3 == 0 {
                    let bits = read_d_bits(st, m_idx)?;
                    return write_d_bits(st, d_idx, bits ^ 0x8000_0000_0000_0000);
                } else {
                    let v = read_f64(st, m_idx)?;
                    return write_f64(st, d_idx, v.sqrt());
                }
            } else if opc3 == 0 {
                st.s[d_idx] = st.s[m_idx] ^ 0x8000_0000;
                return Ok(());
            } else {
                write_f32(st, d_idx, read_f32(st, m_idx).sqrt());
                return Ok(());
            }
        }
        // VCMP / VCMPE (register)
        4 => {
            if is_dp {
                let a = read_f64(st, d_idx)?;
                let b = read_f64(st, m_idx)?;
                set_fpscr_cmp(st, a.partial_cmp(&b));
            } else {
                let a = read_f32(st, d_idx);
                let b = read_f32(st, m_idx);
                set_fpscr_cmp(st, a.partial_cmp(&b));
            }
            return Ok(());
        }
        // VCMP / VCMPE (#0.0)
        5 => {
            if is_dp {
                let a = read_f64(st, d_idx)?;
                set_fpscr_cmp(st, a.partial_cmp(&0.0));
            } else {
                let a = read_f32(st, d_idx);
                set_fpscr_cmp(st, a.partial_cmp(&0.0));
            }
            return Ok(());
        }
        // VCVT between single and double (opc2 == 7, opc3 == 1)
        7 if opc3 == 1 => {
            if !is_dp {
                let sd = vreg_idx(vd, d, true);
                let sm = vreg_idx(vm, m, false);
                return write_f64(st, sd, f64::from(read_f32(st, sm)));
            } else {
                let sd = vreg_idx(vd, d, false);
                let sm = vreg_idx(vm, m, true);
                write_f32(st, sd, read_f64(st, sm)? as f32);
                return Ok(());
            }
        }
        // VCVT integer -> float (opc3 == 0: U32, opc3 == 1: S32)
        8 => {
            let sm = vreg_idx(vm, m, false);
            let raw = st.s[sm];
            if is_dp {
                let v = if opc3 != 0 {
                    f64::from(raw as i32)
                } else {
                    f64::from(raw)
                };
                return write_f64(st, d_idx, v);
            } else {
                let v = if opc3 != 0 {
                    (raw as i32) as f32
                } else {
                    raw as f32
                };
                write_f32(st, d_idx, v);
                return Ok(());
            }
        }
        // VCVT fixed-point -> float (0xA signed, 0xB unsigned)
        0xA | 0xB => {
            let is_unsigned = opc2 == 0xB;
            let sx = n != 0;
            let size = if sx { 32u32 } else { 16u32 };
            let frac_bits = size.saturating_sub(u32::from((vm << 1) | m));
            let scale = 2.0f64.powi(frac_bits as i32);
            if is_dp {
                let raw = read_d_bits(st, d_idx)? as u32;
                let v = if is_unsigned {
                    f64::from(if sx { raw } else { raw & 0xFFFF })
                } else {
                    f64::from(if sx {
                        raw as i32
                    } else {
                        (raw as i16) as i32
                    })
                };
                return write_f64(st, d_idx, v / scale);
            } else {
                let raw = st.s[d_idx];
                let v = if is_unsigned {
                    f64::from(if sx { raw } else { raw & 0xFFFF })
                } else {
                    f64::from(if sx {
                        raw as i32
                    } else {
                        (raw as i16) as i32
                    })
                };
                write_f32(st, d_idx, (v / scale) as f32);
                return Ok(());
            }
        }
        // VCVT float -> U32 (0xC) / S32 (0xD)
        0xC | 0xD => {
            let is_signed = opc2 == 0xD;
            let rmode = if opc3 != 0 {
                3 // round towards zero (VCVT)
            } else {
                (st.fpscr >> 22) & 3 // FPSCR.RMode (VCVTR)
            };
            let val = if is_dp {
                read_f64(st, m_idx)?
            } else {
                f64::from(read_f32(st, m_idx))
            };
            let rounded = round_f64(val, rmode);
            let out = if is_signed {
                (rounded as i32) as u32
            } else {
                rounded as u32
            };
            let sd = vreg_idx(vd, d, false);
            st.s[sd] = out;
            return Ok(());
        }
        // VCVT float -> fixed-point (0xE signed, 0xF unsigned)
        0xE | 0xF => {
            let is_unsigned = opc2 == 0xF;
            let sx = n != 0;
            let size = if sx { 32u32 } else { 16u32 };
            let frac_bits = size.saturating_sub(u32::from((vm << 1) | m));
            let scale = 2.0f64.powi(frac_bits as i32);
            let val = if is_dp {
                read_f64(st, d_idx)?
            } else {
                f64::from(read_f32(st, d_idx))
            };
            let scaled = (val * scale).trunc();
            let out = match (is_unsigned, sx) {
                (true, true) => scaled as u32,
                (true, false) => (scaled as u16) as u32,
                (false, true) => (scaled as i32) as u32,
                (false, false) => (scaled as i16) as u32,
            };
            if is_dp {
                return write_d_bits(st, d_idx, u64::from(out));
            } else {
                st.s[d_idx] = out;
                return Ok(());
            }
        }
        _ => {}
    }

    Err(format!(
        "unsupported VFP data-processing encoding: {hw1:04x} {hw2:04x}"
    ))
}
