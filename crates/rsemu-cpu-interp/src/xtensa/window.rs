//! Xtensa windowed register file (`ar[0..64]`), `ENTRY`, `RETW`, `MOVSP`, `ROTW`, `RFWO`, `RFWU`.

use super::regs::{
    EXCCAUSE_ALLOCA, VEC_WINDOW_OF4, VEC_WINDOW_OF8, VEC_WINDOW_OF12, VEC_WINDOW_UF4,
    VEC_WINDOW_UF8, VEC_WINDOW_UF12, XtensaState,
};

/// 64-entry physical register file with 16 rotating 4-register windows.
pub(crate) struct WindowFile {
    pub ar: [u32; 64],
    pub windowbase: u32,
    pub windowstart: u32,
}

impl WindowFile {
    pub(crate) fn new() -> Self {
        Self {
            ar: [0; 64],
            windowbase: 0,
            windowstart: 1,
        }
    }

    #[inline(always)]
    fn phys_idx(&self, logical: u8) -> usize {
        (((self.windowbase << 2).wrapping_add(u32::from(logical & 0xF))) & 63) as usize
    }

    #[inline(always)]
    pub(crate) fn read_a(&self, logical: u8) -> u32 {
        self.ar[self.phys_idx(logical)]
    }

    #[inline(always)]
    pub(crate) fn write_a(&mut self, logical: u8, val: u32) {
        let idx = self.phys_idx(logical);
        self.ar[idx] = val;
    }

    #[inline(always)]
    pub(crate) fn read_at_base(&self, base: u32, logical: u8) -> u32 {
        let idx = ((((base & 0xF) << 2).wrapping_add(u32::from(logical & 0xF))) & 63) as usize;
        self.ar[idx]
    }

    #[inline(always)]
    pub(crate) fn write_at_base(&mut self, base: u32, logical: u8, val: u32) {
        let idx = ((((base & 0xF) << 2).wrapping_add(u32::from(logical & 0xF))) & 63) as usize;
        self.ar[idx] = val;
    }
}

/// Checks if a colliding window exists among `old_wb+1..=old_wb+callinc+3` (mod 16).
/// Returns `(colliding_wb, overflow_vector_offset)` when a live frame collides.
fn find_overflow(ws: u32, old_wb: u32, callinc: u32) -> Option<(u32, u32)> {
    let mut colliding = None;
    for off in 1..=(callinc + 3) {
        let w = (old_wb.wrapping_add(off)) & 0xF;
        if (ws & (1u32 << w)) != 0 {
            colliding = Some(w);
            break;
        }
    }
    let w = colliding?;
    // Determine colliding frame's call size from the distance to the next live window in `WINDOWSTART`.
    let vec_off = if (ws & (1u32 << ((w + 1) & 0xF))) != 0 {
        VEC_WINDOW_OF4
    } else if (ws & (1u32 << ((w + 2) & 0xF))) != 0 {
        VEC_WINDOW_OF8
    } else {
        VEC_WINDOW_OF12
    };
    Some((w, vec_off))
}

/// Checks if a colliding window exists among `wb+1..=wb+(max_reg>>2)` (mod 16) when an
/// instruction accesses register `a4..a15` with `PS.WOE=1 && !PS.EXCM` (e.g. `and a12, a12, a12`
/// in Xtensa `_xt_context_save` / `xthal_window_spill_nw`).
/// Returns `true` if a Window Overflow exception was taken.
pub(crate) fn check_window_overflow_reg(
    state: &mut XtensaState,
    insn_pc: u32,
    max_reg: u8,
) -> bool {
    let span = u32::from(max_reg >> 2);
    if span == 0 {
        return false;
    }
    let wb = state.win.windowbase & 0xF;
    let ws = state.win.windowstart;
    let mut colliding = None;
    for off in 1..=span {
        let w = (wb.wrapping_add(off)) & 0xF;
        if (ws & (1u32 << w)) != 0 {
            colliding = Some(w);
            break;
        }
    }
    let Some(w) = colliding else {
        return false;
    };
    let vec_off = if (ws & (1u32 << ((w + 1) & 0xF))) != 0 {
        VEC_WINDOW_OF4
    } else if (ws & (1u32 << ((w + 2) & 0xF))) != 0 {
        VEC_WINDOW_OF8
    } else {
        VEC_WINDOW_OF12
    };
    state.epc[0] = insn_pc;
    state.set_ps_owb(wb as u8);
    state.win.windowbase = w;
    state.set_ps_excm(true);
    state.pc = state.vecbase.wrapping_add(vec_off);
    true
}

/// Executes `ENTRY as, imm12` (framesize = `imm12 << 3`).
/// Returns `true` if a Window Overflow exception was taken (caller must NOT advance `pc`).
pub(crate) fn exec_entry(state: &mut XtensaState, entry_pc: u32, s: u8, imm12: u16) -> bool {
    let callinc = u32::from(state.ps_callinc());
    if callinc == 0 {
        // Non-windowed/fallback: just decrement stack pointer.
        let framesize = u32::from(imm12) << 3;
        let sp_old = state.win.read_a(s);
        state.win.write_a(s, sp_old.wrapping_sub(framesize));
        return false;
    }

    let old_wb = state.win.windowbase & 0xF;
    let new_wb = (old_wb.wrapping_add(callinc)) & 0xF;

    if state.ps_woe()
        && !state.ps_excm()
        && let Some((w, vec_off)) = find_overflow(state.win.windowstart, old_wb, callinc)
    {
        state.epc[0] = entry_pc;
        state.set_ps_owb(old_wb as u8);
        state.win.windowbase = w;
        state.set_ps_excm(true);
        state.pc = state.vecbase.wrapping_add(vec_off);
        return true;
    }

    let sp_old = state.win.read_at_base(old_wb, s);
    let framesize = u32::from(imm12) << 3;
    state.win.windowstart = (state.win.windowstart | (1u32 << new_wb)) & 0xFFFF;
    state.win.windowbase = new_wb;
    state
        .win
        .write_at_base(new_wb, s, sp_old.wrapping_sub(framesize));
    false
}

/// Executes `RETW` / `RETW.N`.
/// Returns `true` if a Window Underflow exception was taken or `pc` was redirected.
pub(crate) fn exec_retw(state: &mut XtensaState, retw_pc: u32) {
    let a0 = state.win.read_a(0);
    let n = (a0 >> 30) & 0x3;
    let ret_addr = (retw_pc & 0xC000_0000) | (a0 & 0x3FFF_FFFF);
    if n == 0 {
        state.pc = ret_addr;
        return;
    }

    let wb = state.win.windowbase & 0xF;
    let new_wb = wb.wrapping_sub(n) & 0xF;

    if state.ps_woe() && !state.ps_excm() && (state.win.windowstart & (1u32 << new_wb)) == 0 {
        let vec_off = match n {
            1 => VEC_WINDOW_UF4,
            2 => VEC_WINDOW_UF8,
            _ => VEC_WINDOW_UF12,
        };
        state.epc[0] = retw_pc;
        state.set_ps_owb(wb as u8);
        state.win.windowbase = new_wb;
        state.set_ps_excm(true);
        state.pc = state.vecbase.wrapping_add(vec_off);
        return;
    }

    state.win.windowstart &= !(1u32 << wb);
    state.win.windowbase = new_wb;
    state.pc = ret_addr;
}

/// Executes `MOVSP at, as`.
/// Returns `true` if an `Alloca` exception was taken.
pub(crate) fn exec_movsp(state: &mut XtensaState, pc: u32, t: u8, s: u8) -> bool {
    if state.ps_woe() && !state.ps_excm() {
        let n = (state.win.read_a(0) >> 30) & 0x3;
        if n != 0 {
            let wb = state.win.windowbase & 0xF;
            let caller_wb = wb.wrapping_sub(n) & 0xF;
            if (state.win.windowstart & (1u32 << caller_wb)) == 0 {
                state.enter_user_exception(EXCCAUSE_ALLOCA, pc, 0);
                return true;
            }
        }
    }
    let val = state.win.read_a(s);
    state.win.write_a(t, val);
    false
}

/// Executes `ROTW imm4` (signed `-8..=7`).
pub(crate) fn exec_rotw(state: &mut XtensaState, imm4: i8) {
    let wb = state.win.windowbase as i32;
    state.win.windowbase = (wb + i32::from(imm4)).rem_euclid(16) as u32;
}

/// Executes `RFWO` (Return From Window Overflow).
pub(crate) fn exec_rfwo(state: &mut XtensaState) {
    let wb = state.win.windowbase & 0xF;
    state.win.windowstart &= !(1u32 << wb);
    state.win.windowbase = u32::from(state.ps_owb());
    state.set_ps_excm(false);
    state.pc = state.epc[0];
}

/// Executes `RFWU` (Return From Window Underflow).
pub(crate) fn exec_rfwu(state: &mut XtensaState) {
    let wb = state.win.windowbase & 0xF;
    state.win.windowstart = (state.win.windowstart | (1u32 << wb)) & 0xFFFF;
    state.win.windowbase = u32::from(state.ps_owb());
    state.set_ps_excm(false);
    state.pc = state.epc[0];
}
