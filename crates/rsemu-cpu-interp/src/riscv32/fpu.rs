//! Spec-compliant pure-Rust IEEE-754 binary32 arithmetic for RV32F.
//!
//! Uses integer `u64`/`u128` arithmetic so all five RISC-V rounding modes
//! (`RNE`, `RTZ`, `RDN`, `RUP`, `RMM`) and all accrued exception flags
//! (`NV`, `DZ`, `OF`, `UF`, `NX`) with after-rounding tininess detection are
//! deterministic across native and `wasm32-unknown-unknown` targets with zero
//! `unsafe` code.

/// IEEE-754 / RISC-V canonical quiet NaN for single-precision (`f32`).
pub(crate) const CANONICAL_NAN: u32 = 0x7FC0_0000;

/// Accrued exception flag bits in `fcsr[4:0]` / `fflags`.
pub(crate) const FLAG_NX: u32 = 1 << 0;
pub(crate) const FLAG_UF: u32 = 1 << 1;
pub(crate) const FLAG_OF: u32 = 1 << 2;
pub(crate) const FLAG_DZ: u32 = 1 << 3;
pub(crate) const FLAG_NV: u32 = 1 << 4;

/// RISC-V rounding mode encodings (`frm` / instruction `rm` field).
pub(crate) const RM_RNE: u32 = 0; // Round to Nearest, ties to Even
pub(crate) const RM_RTZ: u32 = 1; // Round towards Zero
pub(crate) const RM_RDN: u32 = 2; // Round Down (towards -inf)
pub(crate) const RM_RUP: u32 = 3; // Round Up (towards +inf)
pub(crate) const RM_RMM: u32 = 4; // Round to Nearest, ties to Max Magnitude
pub(crate) const RM_DYN: u32 = 7; // Select dynamic rounding mode from `frm` CSR

const SIGN_MASK: u32 = 0x8000_0000;
const EXP_MASK: u32 = 0x7F80_0000;
const FRAC_MASK: u32 = 0x007F_FFFF;
const MAX_FINITE_MAG: u32 = 0x7F7F_FFFF;
const INF_MAG: u32 = 0x7F80_0000;

const IMPLICIT_BIT: u32 = 1 << 23;
const ROUND_MASK: u64 = 0x7F; // 7 guard/round/sticky bits below LSB
const ROUND_HALF: u64 = 0x40;

#[inline(always)]
pub(crate) const fn is_nan(x: u32) -> bool {
    (x & EXP_MASK) == EXP_MASK && (x & FRAC_MASK) != 0
}

#[inline(always)]
pub(crate) const fn is_snan(x: u32) -> bool {
    (x & 0x7FC0_0000) == EXP_MASK && (x & 0x003F_FFFF) != 0
}

#[inline(always)]
pub(crate) const fn is_inf(x: u32) -> bool {
    (x & 0x7FFF_FFFF) == INF_MAG
}

#[inline(always)]
pub(crate) const fn is_zero(x: u32) -> bool {
    (x & 0x7FFF_FFFF) == 0
}

/// Resolves an instruction's 3-bit `rm` field against `frm`. Returns `None` for reserved modes.
#[inline(always)]
pub(crate) const fn resolve_rm(insn_rm: u32, fcsr: u32) -> Option<u32> {
    let rm = if insn_rm == RM_DYN {
        (fcsr >> 5) & 0x7
    } else {
        insn_rm & 0x7
    };
    if rm <= RM_RMM { Some(rm) } else { None }
}

/// Unpacks a finite non-zero binary32 into `(sign, unbiased_exp, normalized_mant)` where
/// `2^23 <= normalized_mant < 2^24` and value is `(-1)^sign * normalized_mant * 2^(exp - 23)`.
#[inline(always)]
fn unpack_nonzero(bits: u32) -> (bool, i32, u32) {
    let sign = (bits & SIGN_MASK) != 0;
    let exp_bits = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & FRAC_MASK;
    if exp_bits == 0 {
        let shift = frac.leading_zeros() - 8;
        (sign, -126 - shift as i32, frac << shift)
    } else {
        (sign, exp_bits - 127, frac | IMPLICIT_BIT)
    }
}

#[inline(always)]
const fn shift_right_jam_u64(val: u64, shift: u32) -> u64 {
    if shift == 0 {
        val
    } else if shift >= 64 {
        if val != 0 { 1 } else { 0 }
    } else {
        let sticky = if (val & ((1u64 << shift) - 1)) != 0 {
            1
        } else {
            0
        };
        (val >> shift) | sticky
    }
}

#[inline(always)]
const fn shift_right_jam_u128(val: u128, shift: u32) -> u128 {
    if shift == 0 {
        val
    } else if shift >= 128 {
        if val != 0 { 1 } else { 0 }
    } else {
        let sticky = if (val & ((1u128 << shift) - 1)) != 0 {
            1
        } else {
            0
        };
        (val >> shift) | sticky
    }
}

#[inline(always)]
const fn round_increment(sign: bool, lsb: u64, round_bits: u64, rm: u32) -> u64 {
    match rm {
        RM_RNE => {
            if round_bits > ROUND_HALF || (round_bits == ROUND_HALF && (lsb & 1) != 0) {
                1
            } else {
                0
            }
        }
        RM_RTZ => 0,
        RM_RDN => {
            if sign && round_bits != 0 {
                1
            } else {
                0
            }
        }
        RM_RUP => {
            if !sign && round_bits != 0 {
                1
            } else {
                0
            }
        }
        _ => {
            // RM_RMM
            if round_bits >= ROUND_HALF { 1 } else { 0 }
        }
    }
}

#[inline(always)]
const fn overflow_result(sign: bool, rm: u32) -> u32 {
    let s = if sign { SIGN_MASK } else { 0 };
    let mag = match rm {
        RM_RTZ => MAX_FINITE_MAG,
        RM_RDN => {
            if sign {
                INF_MAG
            } else {
                MAX_FINITE_MAG
            }
        }
        RM_RUP => {
            if sign {
                MAX_FINITE_MAG
            } else {
                INF_MAG
            }
        }
        _ => INF_MAG, // RNE, RMM
    };
    s | mag
}

/// Rounds and packs a normalized significand `sig` (`2^30 <= sig < 2^31`) with unbiased `exp`.
///
/// Uses RISC-V's after-rounding tininess rule for `UF`.
fn round_pack_f32(sign: bool, mut exp: i32, sig: u64, rm: u32, flags: &mut u32) -> u32 {
    let s = if sign { SIGN_MASK } else { 0 };

    if exp > 127 {
        *flags |= FLAG_OF | FLAG_NX;
        return overflow_result(sign, rm);
    }

    if exp < -126 {
        // After-rounding tininess: only `exp == -127` can round up across 2^-126.
        let is_tiny = if exp < -127 {
            true
        } else {
            let unshifted_mant = sig >> 7;
            let unshifted_rb = sig & ROUND_MASK;
            let unshifted_inc = round_increment(sign, unshifted_mant, unshifted_rb, rm);
            unshifted_mant + unshifted_inc < (1u64 << 24)
        };
        let shift = (-126 - exp) as u32;
        let sub = shift_right_jam_u64(sig, shift);
        let rb = sub & ROUND_MASK;
        if rb != 0 {
            if is_tiny {
                *flags |= FLAG_UF;
            }
            *flags |= FLAG_NX;
        }
        let mant = sub >> 7;
        let rounded = mant + round_increment(sign, mant, rb, rm);
        // `rounded == 1 << 23` naturally produces biased exp 1 (smallest normal).
        return s | (rounded as u32);
    }

    let rb = sig & ROUND_MASK;
    if rb != 0 {
        *flags |= FLAG_NX;
    }
    let mant = sig >> 7;
    let mut rounded = mant + round_increment(sign, mant, rb, rm);
    if rounded == (1u64 << 24) {
        rounded >>= 1;
        exp += 1;
        if exp > 127 {
            *flags |= FLAG_OF | FLAG_NX;
            return overflow_result(sign, rm);
        }
    }
    let biased = (exp + 127) as u32;
    s | (biased << 23) | ((rounded as u32) & FRAC_MASK)
}

/// Fused multiply-add: computes `a * b + c` with a single IEEE-754 rounding.
pub(crate) fn f32_fma(a: u32, b: u32, c: u32, rm: u32, flags: &mut u32) -> u32 {
    let any_snan = is_snan(a) || is_snan(b) || is_snan(c);
    if any_snan {
        *flags |= FLAG_NV;
    }
    // RISC-V spec: 0 * inf + qNaN must raise NV and return canonical NaN.
    let zero_times_inf = (is_inf(a) && is_zero(b)) || (is_zero(a) && is_inf(b));
    if zero_times_inf {
        *flags |= FLAG_NV;
        return CANONICAL_NAN;
    }
    if is_nan(a) || is_nan(b) || is_nan(c) {
        return CANONICAL_NAN;
    }

    let p_sign = ((a ^ b) & SIGN_MASK) != 0;
    let c_sign = (c & SIGN_MASK) != 0;

    if is_inf(a) || is_inf(b) {
        if is_inf(c) && p_sign != c_sign {
            *flags |= FLAG_NV;
            return CANONICAL_NAN;
        }
        return if p_sign { SIGN_MASK | INF_MAG } else { INF_MAG };
    }
    if is_inf(c) {
        return c;
    }

    if is_zero(a) || is_zero(b) {
        if is_zero(c) {
            return if p_sign == c_sign {
                if p_sign { SIGN_MASK } else { 0 }
            } else if rm == RM_RDN {
                SIGN_MASK
            } else {
                0
            };
        }
        return c;
    }

    let (_, ea, ma) = unpack_nonzero(a);
    let (_, eb, mb) = unpack_nonzero(b);
    let mut p_mant = u128::from(ma) * u128::from(mb); // in [2^46, 2^48)
    let mut p_exp = ea + eb;
    if p_mant >= (1u128 << 47) {
        p_exp += 1;
    } else {
        p_mant <<= 1;
    }
    // Align MSB of product (bit 47) to bit 100.
    let p_sig = p_mant << (100 - 47);

    if is_zero(c) {
        let sig = shift_right_jam_u128(p_sig, 100 - 30) as u64;
        return round_pack_f32(p_sign, p_exp, sig, rm, flags);
    }

    let (_, c_exp, mc) = unpack_nonzero(c);
    // Align MSB of addend (bit 23) to bit 100.
    let c_sig = u128::from(mc) << (100 - 23);

    // Ensure `big` has the larger magnitude.
    let p_bigger = p_exp > c_exp || (p_exp == c_exp && p_sig >= c_sig);
    let (big_sign, mut res_exp, big_sig, small_sign, small_exp, small_sig) = if p_bigger {
        (p_sign, p_exp, p_sig, c_sign, c_exp, c_sig)
    } else {
        (c_sign, c_exp, c_sig, p_sign, p_exp, p_sig)
    };

    let diff = (res_exp - small_exp) as u32;
    let small_shifted = shift_right_jam_u128(small_sig, diff);

    let mut res = if big_sign == small_sign {
        big_sig + small_shifted
    } else {
        big_sig - small_shifted
    };
    if res == 0 {
        return if rm == RM_RDN { SIGN_MASK } else { 0 };
    }

    if res >= (1u128 << 101) {
        res = shift_right_jam_u128(res, 1);
        res_exp += 1;
    } else {
        let lz = res.leading_zeros() - (127 - 100);
        res <<= lz;
        res_exp -= lz as i32;
    }

    let sig = shift_right_jam_u128(res, 100 - 30) as u64;
    round_pack_f32(big_sign, res_exp, sig, rm, flags)
}

#[inline(always)]
pub(crate) fn f32_add(a: u32, b: u32, rm: u32, flags: &mut u32) -> u32 {
    f32_fma(a, 0x3F80_0000, b, rm, flags)
}

#[inline(always)]
pub(crate) fn f32_sub(a: u32, b: u32, rm: u32, flags: &mut u32) -> u32 {
    f32_fma(a, 0x3F80_0000, b ^ SIGN_MASK, rm, flags)
}

#[inline(always)]
pub(crate) fn f32_mul(a: u32, b: u32, rm: u32, flags: &mut u32) -> u32 {
    let prod_zero = (a ^ b) & SIGN_MASK;
    f32_fma(a, b, prod_zero, rm, flags)
}

/// Computes `a / b` with exact IEEE-754 rounding and exception flags.
pub(crate) fn f32_div(a: u32, b: u32, rm: u32, flags: &mut u32) -> u32 {
    if is_snan(a) || is_snan(b) {
        *flags |= FLAG_NV;
    }
    if is_nan(a) || is_nan(b) {
        return CANONICAL_NAN;
    }
    if (is_inf(a) && is_inf(b)) || (is_zero(a) && is_zero(b)) {
        *flags |= FLAG_NV;
        return CANONICAL_NAN;
    }
    let sign = ((a ^ b) & SIGN_MASK) != 0;
    let s = if sign { SIGN_MASK } else { 0 };
    if is_zero(b) {
        *flags |= FLAG_DZ;
        return s | INF_MAG;
    }
    if is_inf(a) {
        return s | INF_MAG;
    }
    if is_zero(a) || is_inf(b) {
        return s;
    }

    let (_, ea, ma) = unpack_nonzero(a);
    let (_, eb, mb) = unpack_nonzero(b);
    let mut exp = ea - eb;
    let mut num = u64::from(ma);
    let den = u64::from(mb);
    if num < den {
        num <<= 1;
        exp -= 1;
    }
    let scaled = num << 30;
    let q = scaled / den;
    let rem = scaled % den;
    let sig = if rem != 0 { q | 1 } else { q };
    round_pack_f32(sign, exp, sig, rm, flags)
}

/// Integer square root `floor(sqrt(n))` using digit-by-digit bit shifts (exact, no floats).
fn isqrt_u64(n: u64) -> u64 {
    let mut op = n;
    let mut res = 0u64;
    let mut one = 1u64 << 62;
    while one > op {
        one >>= 2;
    }
    while one != 0 {
        if op >= res + one {
            op -= res + one;
            res = (res >> 1) + one;
        } else {
            res >>= 1;
        }
        one >>= 2;
    }
    res
}

/// Computes `sqrt(a)` with exact IEEE-754 rounding and exception flags.
pub(crate) fn f32_sqrt(a: u32, rm: u32, flags: &mut u32) -> u32 {
    if is_snan(a) {
        *flags |= FLAG_NV;
        return CANONICAL_NAN;
    }
    if is_nan(a) {
        return CANONICAL_NAN;
    }
    if is_zero(a) {
        return a; // sqrt(-0.0) == -0.0
    }
    if (a & SIGN_MASK) != 0 {
        *flags |= FLAG_NV;
        return CANONICAL_NAN;
    }
    if is_inf(a) {
        return INF_MAG;
    }

    let (_, mut ea, ma) = unpack_nonzero(a);
    let mut ma_scaled = u64::from(ma);
    if (ea & 1) != 0 {
        ma_scaled <<= 1;
        ea -= 1;
    }
    let exp = ea / 2;
    let radicand = ma_scaled << 37;
    let q = isqrt_u64(radicand);
    let rem = radicand - q * q;
    let sig = if rem != 0 { q | 1 } else { q };
    round_pack_f32(false, exp, sig, rm, flags)
}

#[inline(always)]
const fn f32_order_key(x: u32) -> u32 {
    if (x & SIGN_MASK) != 0 {
        !x
    } else {
        x ^ SIGN_MASK
    }
}

/// Implements `FMIN.S` (`is_max == false`) and `FMAX.S` (`is_max == true`).
pub(crate) fn f32_minmax(a: u32, b: u32, is_max: bool, flags: &mut u32) -> u32 {
    if is_snan(a) || is_snan(b) {
        *flags |= FLAG_NV;
    }
    let a_nan = is_nan(a);
    let b_nan = is_nan(b);
    if a_nan && b_nan {
        return CANONICAL_NAN;
    }
    if a_nan {
        return b;
    }
    if b_nan {
        return a;
    }
    let ka = f32_order_key(a);
    let kb = f32_order_key(b);
    if is_max {
        if ka > kb { a } else { b }
    } else if ka < kb {
        a
    } else {
        b
    }
}

/// Implements `FEQ.S`.
pub(crate) fn f32_eq(a: u32, b: u32, flags: &mut u32) -> u32 {
    if is_snan(a) || is_snan(b) {
        *flags |= FLAG_NV;
    }
    if is_nan(a) || is_nan(b) {
        return 0;
    }
    if (is_zero(a) && is_zero(b)) || a == b {
        1
    } else {
        0
    }
}

/// Implements `FLT.S`.
pub(crate) fn f32_lt(a: u32, b: u32, flags: &mut u32) -> u32 {
    if is_nan(a) || is_nan(b) {
        *flags |= FLAG_NV;
        return 0;
    }
    if is_zero(a) && is_zero(b) {
        return 0;
    }
    u32::from(f32_order_key(a) < f32_order_key(b))
}

/// Implements `FLE.S`.
pub(crate) fn f32_le(a: u32, b: u32, flags: &mut u32) -> u32 {
    if is_nan(a) || is_nan(b) {
        *flags |= FLAG_NV;
        return 0;
    }
    if is_zero(a) && is_zero(b) {
        return 1;
    }
    u32::from(f32_order_key(a) <= f32_order_key(b))
}

/// Implements `FCLASS.S` (10-bit one-hot mask).
pub(crate) const fn f32_classify(a: u32) -> u32 {
    let sign = (a & SIGN_MASK) != 0;
    let exp = (a >> 23) & 0xFF;
    let frac = a & FRAC_MASK;
    match (sign, exp, frac) {
        (true, 0xFF, 0) => 1 << 0,               // -inf
        (true, 1..=0xFE, _) => 1 << 1,           // -normal
        (true, 0, f) if f != 0 => 1 << 2,        // -subnormal
        (true, 0, 0) => 1 << 3,                  // -0.0
        (false, 0, 0) => 1 << 4,                 // +0.0
        (false, 0, f) if f != 0 => 1 << 5,       // +subnormal
        (false, 1..=0xFE, _) => 1 << 6,          // +normal
        (false, 0xFF, 0) => 1 << 7,              // +inf
        (_, 0xFF, f) if f < 0x40_0000 => 1 << 8, // sNaN
        _ => 1 << 9,                             // qNaN
    }
}

/// Converts binary32 to signed 32-bit integer (`FCVT.W.S`).
pub(crate) fn f32_to_i32(a: u32, rm: u32, flags: &mut u32) -> u32 {
    if is_nan(a) {
        *flags |= FLAG_NV;
        return i32::MAX as u32;
    }
    let sign = (a & SIGN_MASK) != 0;
    if is_inf(a) {
        *flags |= FLAG_NV;
        return if sign {
            i32::MIN as u32
        } else {
            i32::MAX as u32
        };
    }
    if is_zero(a) {
        return 0;
    }

    let (mag, inexact) = f32_round_to_u64_mag(a, rm);
    let max_mag = if sign {
        (i32::MAX as u64) + 1
    } else {
        i32::MAX as u64
    };
    if mag > max_mag {
        *flags |= FLAG_NV;
        return if sign {
            i32::MIN as u32
        } else {
            i32::MAX as u32
        };
    }
    if inexact {
        *flags |= FLAG_NX;
    }
    if sign {
        (mag as i32).wrapping_neg() as u32
    } else {
        mag as u32
    }
}

/// Converts binary32 to unsigned 32-bit integer (`FCVT.WU.S`).
pub(crate) fn f32_to_u32(a: u32, rm: u32, flags: &mut u32) -> u32 {
    if is_nan(a) {
        *flags |= FLAG_NV;
        return u32::MAX;
    }
    let sign = (a & SIGN_MASK) != 0;
    if is_inf(a) {
        *flags |= FLAG_NV;
        return if sign { 0 } else { u32::MAX };
    }
    if is_zero(a) {
        return 0;
    }

    let (mag, inexact) = f32_round_to_u64_mag(a, rm);
    if sign {
        if mag > 0 {
            *flags |= FLAG_NV;
            return 0;
        }
        // Negative value rounded to 0 is representable in u32: raise NX only.
        if inexact {
            *flags |= FLAG_NX;
        }
        return 0;
    }
    if mag > u64::from(u32::MAX) {
        *flags |= FLAG_NV;
        return u32::MAX;
    }
    if inexact {
        *flags |= FLAG_NX;
    }
    mag as u32
}

/// Rounds a finite non-zero binary32 magnitude to an integer `u64`, saturating above `2^33`.
fn f32_round_to_u64_mag(a: u32, rm: u32) -> (u64, bool) {
    let (sign, exp, mant) = unpack_nonzero(a);
    if exp >= 33 {
        return (u64::MAX, false);
    }
    // Place binary point at bit 7 (7 rounding bits below integer bit 0).
    let sig_shifted = if exp >= 23 - 7 {
        u64::from(mant) << (exp - (23 - 7)) as u32
    } else {
        let rshift = ((23 - 7) - exp) as u32;
        shift_right_jam_u64(u64::from(mant), rshift)
    };
    let int_part = sig_shifted >> 7;
    let rb = sig_shifted & ROUND_MASK;
    let inc = round_increment(sign, int_part, rb, rm);
    (int_part + inc, rb != 0)
}

/// Converts signed 32-bit integer to binary32 (`FCVT.S.W`).
pub(crate) fn i32_to_f32(val: u32, rm: u32, flags: &mut u32) -> u32 {
    let s = val as i32;
    if s == 0 {
        return 0;
    }
    let sign = s < 0;
    let mag = s.unsigned_abs();
    pack_u32_to_f32(sign, mag, rm, flags)
}

/// Converts unsigned 32-bit integer to binary32 (`FCVT.S.WU`).
pub(crate) fn u32_to_f32(val: u32, rm: u32, flags: &mut u32) -> u32 {
    if val == 0 {
        return 0;
    }
    pack_u32_to_f32(false, val, rm, flags)
}

#[inline(always)]
fn pack_u32_to_f32(sign: bool, mag: u32, rm: u32, flags: &mut u32) -> u32 {
    let lz = mag.leading_zeros();
    let exp = (31 - lz) as i32;
    let sig = if lz >= 1 {
        u64::from(mag) << (lz - 1)
    } else {
        u64::from(mag >> 1) | u64::from(mag & 1)
    };
    round_pack_f32(sign, exp, sig, rm, flags)
}
