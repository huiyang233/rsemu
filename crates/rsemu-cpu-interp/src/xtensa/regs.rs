//! Xtensa special registers, `PS` bitfields, exception vectors, and interrupt state.

use super::XtensaProfile;
use super::fpu::FpuState;
use super::window::WindowFile;

// `PS` register bitfields.
pub(crate) const PS_INTLEVEL_MASK: u32 = 0x0000_000F;
pub(crate) const PS_EXCM: u32 = 1 << 4;
pub(crate) const PS_UM: u32 = 1 << 5;
pub(crate) const PS_RING_MASK: u32 = 0x3 << 6;
pub(crate) const PS_OWB_SHIFT: u32 = 8;
pub(crate) const PS_OWB_MASK: u32 = 0xF << PS_OWB_SHIFT;
pub(crate) const PS_CALLINC_SHIFT: u32 = 16;
pub(crate) const PS_CALLINC_MASK: u32 = 0x3 << PS_CALLINC_SHIFT;
pub(crate) const PS_WOE: u32 = 1 << 18;
const PS_WRITABLE: u32 =
    PS_INTLEVEL_MASK | PS_EXCM | PS_UM | PS_RING_MASK | PS_OWB_MASK | PS_CALLINC_MASK | PS_WOE;

// Exception causes (`EXCCAUSE`).
pub(crate) const EXCCAUSE_ILLEGAL: u32 = 0;
pub(crate) const EXCCAUSE_SYSCALL: u32 = 1;
pub(crate) const EXCCAUSE_LEVEL1_INT: u32 = 4;
pub(crate) const EXCCAUSE_ALLOCA: u32 = 5;
pub(crate) const EXCCAUSE_DIV_BY_ZERO: u32 = 6;

// Vector offsets relative to `VECBASE`.
pub(crate) const VEC_WINDOW_OF4: u32 = 0x000;
pub(crate) const VEC_WINDOW_UF4: u32 = 0x040;
pub(crate) const VEC_WINDOW_OF8: u32 = 0x080;
pub(crate) const VEC_WINDOW_UF8: u32 = 0x0C0;
pub(crate) const VEC_WINDOW_OF12: u32 = 0x100;
pub(crate) const VEC_WINDOW_UF12: u32 = 0x140;
pub(crate) const VEC_LEVEL2_INT: u32 = 0x180;
pub(crate) const VEC_LEVEL_STRIDE: u32 = 0x040;
pub(crate) const VEC_NMI: u32 = 0x2C0;
pub(crate) const VEC_USER_EXCEPTION: u32 = 0x340;

// Special Register numbers.
pub(crate) const SR_LBEG: u8 = 0;
pub(crate) const SR_LEND: u8 = 1;
pub(crate) const SR_LCOUNT: u8 = 2;
pub(crate) const SR_SAR: u8 = 3;
pub(crate) const SR_BR: u8 = 4;
pub(crate) const SR_LITBASE: u8 = 5;
pub(crate) const SR_SCOMPARE1: u8 = 12;
pub(crate) const SR_WINDOWBASE: u8 = 72;
pub(crate) const SR_WINDOWSTART: u8 = 73;
pub(crate) const SR_EPC1: u8 = 177;
pub(crate) const SR_EPC7: u8 = 183;
pub(crate) const SR_DEPC: u8 = 192;
pub(crate) const SR_EPS2: u8 = 194;
pub(crate) const SR_EPS7: u8 = 199;
pub(crate) const SR_EXCSAVE1: u8 = 209;
pub(crate) const SR_EXCSAVE7: u8 = 215;
pub(crate) const SR_CPENABLE: u8 = 224;
pub(crate) const SR_INTERRUPT: u8 = 226;
pub(crate) const SR_INTCLEAR: u8 = 227;
pub(crate) const SR_INTENABLE: u8 = 228;
pub(crate) const SR_PS: u8 = 230;
pub(crate) const SR_VECBASE: u8 = 231;
pub(crate) const SR_EXCCAUSE: u8 = 232;
pub(crate) const SR_CCOUNT: u8 = 234;
pub(crate) const SR_PRID: u8 = 235;
pub(crate) const SR_EXCVADDR: u8 = 238;
pub(crate) const SR_CCOMPARE0: u8 = 240;
pub(crate) const SR_CCOMPARE2: u8 = 242;
pub(crate) const SR_MISC0: u8 = 244;
pub(crate) const SR_MISC3: u8 = 247;

// User Register numbers (`RUR` / `WUR`).
pub(crate) const UR_THREADPTR: u8 = 231;
pub(crate) const UR_FCR: u8 = 232;
pub(crate) const UR_FSR: u8 = 233;

/// Default reset `VECBASE` for ESP32 LX6/LX7.
pub(crate) const DEFAULT_VECBASE: u32 = 0x4000_0000;

/// Architectural state of an Xtensa LX6/LX7 CPU core.
pub(crate) struct XtensaState {
    pub profile: XtensaProfile,
    pub core_id: u32,
    pub pc: u32,
    pub win: WindowFile,
    pub fpu: FpuState,

    // Loop registers.
    pub lbeg: u32,
    pub lend: u32,
    pub lcount: u32,

    // Core special registers.
    pub sar: u32,
    pub br: u32,
    pub litbase: u32,
    pub scompare1: u32,
    pub threadptr: u32,
    pub cpenable: u32,

    // Exception & interrupt state.
    pub epc: [u32; 7],     // EPC1..EPC7 -> index 0..6
    pub eps: [u32; 6],     // EPS2..EPS7 -> index 0..5
    pub excsave: [u32; 7], // EXCSAVE1..EXCSAVE7 -> index 0..6
    pub depc: u32,
    pub interrupt: u32,
    pub intenable: u32,
    pub ps: u32,
    pub vecbase: u32,
    pub exccause: u32,
    pub excvaddr: u32,
    pub ccount: u32,
    pub ccompare: [u32; 3],
    pub misc: [u32; 4],
    pub waiting: bool,
}

impl XtensaState {
    pub(crate) fn new(profile: XtensaProfile, core_id: u32) -> Self {
        Self {
            profile,
            core_id,
            pc: 0,
            win: WindowFile::new(),
            fpu: FpuState::new(),
            lbeg: 0,
            lend: 0,
            lcount: 0,
            sar: 0,
            br: 0,
            litbase: 0,
            scompare1: 0,
            threadptr: 0,
            cpenable: 1,
            epc: [0; 7],
            eps: [0; 6],
            excsave: [0; 7],
            depc: 0,
            interrupt: 0,
            intenable: 0,
            ps: PS_UM | PS_WOE,
            vecbase: DEFAULT_VECBASE,
            exccause: 0,
            excvaddr: 0,
            ccount: 0,
            ccompare: [0; 3],
            misc: [0; 4],
            waiting: false,
        }
    }

    pub(crate) fn reset(&mut self, entry_addr: u32) {
        let profile = self.profile;
        let core_id = self.core_id;
        *self = Self::new(profile, core_id);
        self.pc = entry_addr;
    }

    #[inline(always)]
    pub(crate) fn ps_intlevel(&self) -> u8 {
        (self.ps & PS_INTLEVEL_MASK) as u8
    }

    #[inline(always)]
    pub(crate) fn set_ps_intlevel(&mut self, level: u8) {
        self.ps = (self.ps & !PS_INTLEVEL_MASK) | u32::from(level & 0xF);
    }

    #[inline(always)]
    pub(crate) fn ps_excm(&self) -> bool {
        (self.ps & PS_EXCM) != 0
    }

    #[inline(always)]
    pub(crate) fn set_ps_excm(&mut self, excm: bool) {
        if excm {
            self.ps |= PS_EXCM;
        } else {
            self.ps &= !PS_EXCM;
        }
    }

    #[inline(always)]
    pub(crate) fn ps_woe(&self) -> bool {
        (self.ps & PS_WOE) != 0
    }

    #[inline(always)]
    pub(crate) fn ps_callinc(&self) -> u8 {
        ((self.ps & PS_CALLINC_MASK) >> PS_CALLINC_SHIFT) as u8
    }

    #[inline(always)]
    pub(crate) fn set_ps_callinc(&mut self, inc: u8) {
        self.ps = (self.ps & !PS_CALLINC_MASK) | (u32::from(inc & 0x3) << PS_CALLINC_SHIFT);
    }

    #[inline(always)]
    pub(crate) fn ps_owb(&self) -> u8 {
        ((self.ps & PS_OWB_MASK) >> PS_OWB_SHIFT) as u8
    }

    #[inline(always)]
    pub(crate) fn set_ps_owb(&mut self, owb: u8) {
        self.ps = (self.ps & !PS_OWB_MASK) | (u32::from(owb & 0xF) << PS_OWB_SHIFT);
    }

    #[inline(always)]
    pub(crate) fn read_br(&self, idx: u8) -> bool {
        (self.br & (1u32 << (idx & 0xF))) != 0
    }

    #[inline(always)]
    pub(crate) fn write_br(&mut self, idx: u8, val: bool) {
        let mask = 1u32 << (idx & 0xF);
        if val {
            self.br |= mask;
        } else {
            self.br &= !mask;
        }
    }

    /// Converts a `PendingException.priority` (lower = more urgent) to an Xtensa interrupt level `1..=7`.
    #[inline(always)]
    pub(crate) const fn priority_to_level(priority: u8) -> u8 {
        let raw = 15u8.saturating_sub(priority);
        if raw < 1 {
            1
        } else if raw > 7 {
            7
        } else {
            raw
        }
    }

    /// Checks whether the CPU can currently accept an external interrupt with `PendingException.priority`.
    #[inline(always)]
    pub(crate) fn can_accept_priority(&self, priority: u8) -> bool {
        let level = Self::priority_to_level(priority);
        if level >= 7 {
            self.ps_intlevel() < 7
        } else {
            !self.ps_excm() && level > self.ps_intlevel()
        }
    }

    /// Enters a synchronous level-1 exception at `VECBASE + 0x340`.
    pub(crate) fn enter_user_exception(&mut self, cause: u32, epc: u32, excvaddr: u32) {
        self.epc[0] = epc;
        self.exccause = cause;
        self.excvaddr = excvaddr;
        self.set_ps_excm(true);
        self.pc = self.vecbase.wrapping_add(VEC_USER_EXCEPTION);
    }

    /// Enters a hardware interrupt at level `1..=7`.
    pub(crate) fn enter_interrupt_level(&mut self, level: u8, epc: u32) {
        let lvl = level.clamp(1, 7);
        if lvl == 1 {
            self.epc[0] = epc;
            self.exccause = EXCCAUSE_LEVEL1_INT;
            self.set_ps_excm(true);
            self.pc = self.vecbase.wrapping_add(VEC_USER_EXCEPTION);
        } else if lvl <= 6 {
            let idx = (lvl - 1) as usize;
            self.epc[idx] = epc;
            self.eps[idx - 1] = self.ps;
            self.set_ps_intlevel(lvl);
            self.set_ps_excm(true);
            self.pc = self
                .vecbase
                .wrapping_add(VEC_LEVEL2_INT)
                .wrapping_add(u32::from(lvl - 2).wrapping_mul(VEC_LEVEL_STRIDE));
        } else {
            self.epc[6] = epc;
            self.eps[5] = self.ps;
            self.set_ps_intlevel(7);
            self.set_ps_excm(true);
            self.pc = self.vecbase.wrapping_add(VEC_NMI);
        }
    }

    /// Reads an Xtensa Special Register (`RSR`).
    pub(crate) fn read_sr(&self, sr: u8) -> u32 {
        match sr {
            SR_LBEG => self.lbeg,
            SR_LEND => self.lend,
            SR_LCOUNT => self.lcount,
            SR_SAR => self.sar & 0x3F,
            SR_BR => self.br & 0xFFFF,
            SR_LITBASE => self.litbase,
            SR_SCOMPARE1 => self.scompare1,
            SR_WINDOWBASE => self.win.windowbase & 0x0F,
            SR_WINDOWSTART => self.win.windowstart & 0xFFFF,
            SR_EPC1..=SR_EPC7 => self.epc[(sr - SR_EPC1) as usize],
            SR_DEPC => self.depc,
            SR_EPS2..=SR_EPS7 => self.eps[(sr - SR_EPS2) as usize],
            SR_EXCSAVE1..=SR_EXCSAVE7 => self.excsave[(sr - SR_EXCSAVE1) as usize],
            SR_CPENABLE => self.cpenable,
            SR_INTERRUPT => self.interrupt,
            SR_INTCLEAR => 0,
            SR_INTENABLE => self.intenable,
            SR_PS => self.ps,
            SR_VECBASE => self.vecbase,
            SR_EXCCAUSE => self.exccause,
            SR_CCOUNT => self.ccount,
            SR_PRID => {
                if self.core_id == 0 {
                    0x0000_CDCD
                } else {
                    0x0000_ABCD
                }
            }
            SR_EXCVADDR => self.excvaddr,
            SR_CCOMPARE0..=SR_CCOMPARE2 => self.ccompare[(sr - SR_CCOMPARE0) as usize],
            SR_MISC0..=SR_MISC3 => self.misc[(sr - SR_MISC0) as usize],
            _ => {
                tracing::debug!(sr, "unmodeled Xtensa SR read");
                0
            }
        }
    }

    /// Writes an Xtensa Special Register (`WSR`).
    pub(crate) fn write_sr(&mut self, sr: u8, val: u32) {
        match sr {
            SR_LBEG => self.lbeg = val,
            SR_LEND => self.lend = val,
            SR_LCOUNT => self.lcount = val,
            SR_SAR => self.sar = val & 0x3F,
            SR_BR => self.br = val & 0xFFFF,
            SR_LITBASE => self.litbase = (val & !0xFFF) | (val & 1),
            SR_SCOMPARE1 => self.scompare1 = val,
            SR_WINDOWBASE => self.win.windowbase = val & 0x0F,
            SR_WINDOWSTART => self.win.windowstart = val & 0xFFFF,
            SR_EPC1..=SR_EPC7 => self.epc[(sr - SR_EPC1) as usize] = val,
            SR_DEPC => self.depc = val,
            SR_EPS2..=SR_EPS7 => self.eps[(sr - SR_EPS2) as usize] = val,
            SR_EXCSAVE1..=SR_EXCSAVE7 => self.excsave[(sr - SR_EXCSAVE1) as usize] = val,
            SR_CPENABLE => self.cpenable = val,
            SR_INTERRUPT => self.interrupt |= val, // INTSET
            SR_INTCLEAR => self.interrupt &= !val,
            SR_INTENABLE => self.intenable = val,
            SR_PS => self.ps = val & PS_WRITABLE,
            SR_VECBASE => self.vecbase = val & !0x3FF,
            SR_EXCCAUSE => self.exccause = val,
            SR_CCOUNT => self.ccount = val,
            SR_PRID => {} // read-only
            SR_EXCVADDR => self.excvaddr = val,
            SR_CCOMPARE0..=SR_CCOMPARE2 => self.ccompare[(sr - SR_CCOMPARE0) as usize] = val,
            SR_MISC0..=SR_MISC3 => self.misc[(sr - SR_MISC0) as usize] = val,
            _ => {
                tracing::debug!(
                    sr,
                    val = format_args!("0x{val:08x}"),
                    "unmodeled Xtensa SR write"
                );
            }
        }
    }

    /// Reads an Xtensa User Register (`RUR`).
    pub(crate) fn read_ur(&self, ur: u8) -> u32 {
        match ur {
            UR_THREADPTR => self.threadptr,
            UR_FCR => self.fpu.fcr,
            UR_FSR => self.fpu.fsr,
            _ => {
                tracing::debug!(ur, "unmodeled Xtensa UR read");
                0
            }
        }
    }

    /// Writes an Xtensa User Register (`WUR`).
    pub(crate) fn write_ur(&mut self, ur: u8, val: u32) {
        match ur {
            UR_THREADPTR => self.threadptr = val,
            UR_FCR => self.fpu.fcr = val,
            UR_FSR => self.fpu.fsr = val,
            _ => {
                tracing::debug!(
                    ur,
                    val = format_args!("0x{val:08x}"),
                    "unmodeled Xtensa UR write"
                );
            }
        }
    }
}
