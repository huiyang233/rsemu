//! Basic single-precision FPU (`fr[0..16]`, `FCR`, `FSR`) and Boolean register helpers.

use super::regs::XtensaState;

/// Single-precision floating-point register file and control/status state.
#[derive(Debug, Clone)]
pub(crate) struct FpuState {
    pub fr: [f32; 16],
    pub fcr: u32,
    pub fsr: u32,
}

impl FpuState {
    pub(crate) fn new() -> Self {
        Self {
            fr: [0.0; 16],
            fcr: 0,
            fsr: 0,
        }
    }
}

/// Executes an `FP0` (`op0=0, op1=10`) instruction.
pub(crate) fn exec_fp0(state: &mut XtensaState, op2: u8, r: u8, s: u8, t: u8) {
    let si = usize::from(s & 0xF);
    let ti = usize::from(t & 0xF);
    let ri = usize::from(r & 0xF);
    match op2 {
        0 => state.fpu.fr[ri] = state.fpu.fr[si] + state.fpu.fr[ti], // ADD.S
        1 => state.fpu.fr[ri] = state.fpu.fr[si] - state.fpu.fr[ti], // SUB.S
        2 => state.fpu.fr[ri] = state.fpu.fr[si] * state.fpu.fr[ti], // MUL.S
        4 => {
            // MADD.S
            let prod = state.fpu.fr[si] * state.fpu.fr[ti];
            state.fpu.fr[ri] += prod;
        }
        5 => {
            // MSUB.S
            let prod = state.fpu.fr[si] * state.fpu.fr[ti];
            state.fpu.fr[ri] -= prod;
        }
        8 => {
            // ROUND.S
            let scaled = state.fpu.fr[si] * scale_pow2(t);
            state.win.write_a(r, f32_to_i32_sat(scaled.round()) as u32);
        }
        9 => {
            // TRUNC.S
            let scaled = state.fpu.fr[si] * scale_pow2(t);
            state.win.write_a(r, f32_to_i32_sat(scaled.trunc()) as u32);
        }
        10 => {
            // FLOOR.S
            let scaled = state.fpu.fr[si] * scale_pow2(t);
            state.win.write_a(r, f32_to_i32_sat(scaled.floor()) as u32);
        }
        11 => {
            // CEIL.S
            let scaled = state.fpu.fr[si] * scale_pow2(t);
            state.win.write_a(r, f32_to_i32_sat(scaled.ceil()) as u32);
        }
        12 => {
            // FLOAT.S
            let val = state.win.read_a(s) as i32;
            state.fpu.fr[ri] = (val as f32) / scale_pow2(t);
        }
        13 => {
            // UFLOAT.S
            let val = state.win.read_a(s);
            state.fpu.fr[ri] = (val as f32) / scale_pow2(t);
        }
        14 => {
            // UTRUNC.S
            let scaled = state.fpu.fr[si] * scale_pow2(t);
            state.win.write_a(r, f32_to_u32_sat(scaled.trunc()));
        }
        15 => match t {
            0 => state.fpu.fr[ri] = state.fpu.fr[si],       // MOV.S
            1 => state.fpu.fr[ri] = state.fpu.fr[si].abs(), // ABS.S
            4 => state.win.write_a(r, state.fpu.fr[si].to_bits()), // RFR
            5 => state.fpu.fr[ri] = f32::from_bits(state.win.read_a(s)), // WFR
            6 => state.fpu.fr[ri] = -state.fpu.fr[si],      // NEG.S
            _ => tracing::debug!(t, "unmodeled Xtensa FP1OP"),
        },
        _ => tracing::debug!(op2, "unmodeled Xtensa FP0 op"),
    }
}

/// Executes an `FP1` (`op0=0, op1=11`) instruction.
pub(crate) fn exec_fp1(state: &mut XtensaState, op2: u8, r: u8, s: u8, t: u8) {
    let si = usize::from(s & 0xF);
    let ti = usize::from(t & 0xF);
    let ri = usize::from(r & 0xF);
    let fs = state.fpu.fr[si];
    let ft = state.fpu.fr[ti];
    match op2 {
        1 => state.write_br(r, fs.is_nan() || ft.is_nan()), // UN.S
        2 => state.write_br(r, fs == ft),                   // OEQ.S
        3 => state.write_br(r, fs.is_nan() || ft.is_nan() || fs == ft), // UEQ.S
        4 => state.write_br(r, fs < ft),                    // OLT.S
        5 => state.write_br(r, fs.is_nan() || ft.is_nan() || fs < ft), // ULT.S
        6 => state.write_br(r, fs <= ft),                   // OLE.S
        7 => state.write_br(r, fs.is_nan() || ft.is_nan() || fs <= ft), // ULE.S
        8 => {
            if state.win.read_a(t) == 0 {
                state.fpu.fr[ri] = fs;
            }
        }
        9 => {
            if state.win.read_a(t) != 0 {
                state.fpu.fr[ri] = fs;
            }
        }
        10 => {
            if (state.win.read_a(t) as i32) < 0 {
                state.fpu.fr[ri] = fs;
            }
        }
        11 => {
            if (state.win.read_a(t) as i32) >= 0 {
                state.fpu.fr[ri] = fs;
            }
        }
        12 => {
            if !state.read_br(t) {
                state.fpu.fr[ri] = fs;
            }
        }
        13 => {
            if state.read_br(t) {
                state.fpu.fr[ri] = fs;
            }
        }
        _ => tracing::debug!(op2, "unmodeled Xtensa FP1 op"),
    }
}

/// Executes boolean register ops (`ANDB`, `ANDBC`, `ORB`, `ORBC`, `XORB`).
pub(crate) fn exec_bool_op(state: &mut XtensaState, op2: u8, r: u8, s: u8, t: u8) {
    let bs = state.read_br(s);
    let bt = state.read_br(t);
    let res = match op2 {
        0 => bs && bt,  // AND.B
        1 => bs && !bt, // ANDBC
        2 => bs || bt,  // OR.B
        3 => bs || !bt, // ORBC
        4 => bs ^ bt,   // XOR.B
        _ => {
            tracing::debug!(op2, "unmodeled Xtensa bool op");
            return;
        }
    };
    state.write_br(r, res);
}

#[inline(always)]
fn scale_pow2(t: u8) -> f32 {
    f32::from_bits((127u32 + u32::from(t & 0xF)) << 23)
}

#[inline(always)]
fn f32_to_i32_sat(v: f32) -> i32 {
    if v.is_nan() {
        0
    } else if v >= i32::MAX as f32 {
        i32::MAX
    } else if v <= i32::MIN as f32 {
        i32::MIN
    } else {
        v as i32
    }
}

#[inline(always)]
fn f32_to_u32_sat(v: f32) -> u32 {
    if v.is_nan() || v <= 0.0 {
        0
    } else if v >= u32::MAX as f32 {
        u32::MAX
    } else {
        v as u32
    }
}
