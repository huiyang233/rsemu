//! Global virtual time axis (picoseconds) and named multi-domain clock tree.

use std::collections::HashMap;

/// Simulation timestamp in picoseconds (`u64` holds up to ~213 days without overflow).
pub type SimTimePs = u64;

/// Converts nanoseconds to picoseconds (saturating).
#[inline]
pub const fn ns_to_ps(ns: u64) -> SimTimePs {
    ns.saturating_mul(1_000)
}

/// Converts microseconds to picoseconds (saturating).
#[inline]
pub const fn us_to_ps(us: u64) -> SimTimePs {
    us.saturating_mul(1_000_000)
}

/// Converts milliseconds to picoseconds (saturating).
#[inline]
pub const fn ms_to_ps(ms: u64) -> SimTimePs {
    ms.saturating_mul(1_000_000_000)
}

/// Converts a frequency in Hz into a single-cycle period in picoseconds.
///
/// Returns `0` when `hz == 0` (clock disabled / gated).
#[inline]
pub const fn hz_to_period_ps(hz: u64) -> SimTimePs {
    match 1_000_000_000_000u64.checked_div(hz) {
        Some(0) => 1,
        Some(p) => p,
        None => 0,
    }
}

/// Converts a cycle count at `hz` into elapsed picoseconds (saturating).
#[inline]
pub fn cycles_to_ps(cycles: u64, hz: u64) -> SimTimePs {
    if hz == 0 || cycles == 0 {
        return 0;
    }
    let ps = (u128::from(cycles) * 1_000_000_000_000u128) / u128::from(hz);
    ps.min(u128::from(u64::MAX)) as u64
}

/// Converts elapsed picoseconds into whole cycles at `hz` (saturating).
#[inline]
pub fn ps_to_cycles(ps: SimTimePs, hz: u64) -> u64 {
    if hz == 0 || ps == 0 {
        return 0;
    }
    let cycles = (u128::from(ps) * u128::from(hz)) / 1_000_000_000_000u128;
    cycles.min(u128::from(u64::MAX)) as u64
}

/// Global virtual clock with fractional picosecond remainder tracking to prevent long-run drift.
#[derive(Debug, Clone, Default)]
pub struct VirtualClock {
    now_ps: SimTimePs,
    /// Remainder numerator in units of `1 / hz` picoseconds for the active CPU clock domain.
    residual_num: u128,
}

impl VirtualClock {
    /// Creates a virtual clock starting at timestamp `0`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current simulation time in picoseconds.
    #[inline]
    pub fn now_ps(&self) -> SimTimePs {
        self.now_ps
    }

    /// Advances the clock by an exact duration in picoseconds.
    #[inline]
    pub fn advance_ps(&mut self, delta_ps: SimTimePs) {
        self.now_ps = self.now_ps.saturating_add(delta_ps);
    }

    /// Sets the virtual clock directly to `target_ps` if it is ahead of current time.
    #[inline]
    pub fn fast_forward_to(&mut self, target_ps: SimTimePs) {
        if target_ps > self.now_ps {
            self.now_ps = target_ps;
            self.residual_num = 0;
        }
    }

    /// Advances the clock by `cycles` ticks of a clock running at `hz` without cumulative rounding drift.
    pub fn advance_cycles(&mut self, cycles: u64, hz: u64) {
        if cycles == 0 || hz == 0 {
            return;
        }
        let denom = u128::from(hz);
        let numer = self
            .residual_num
            .saturating_add(u128::from(cycles).saturating_mul(1_000_000_000_000u128));
        let whole_ps = (numer / denom).min(u128::from(u64::MAX)) as u64;
        self.residual_num = numer % denom;
        self.now_ps = self.now_ps.saturating_add(whole_ps);
    }

    /// Resets the virtual clock to `0`.
    pub fn reset(&mut self) {
        self.now_ps = 0;
        self.residual_num = 0;
    }
}

/// Named multi-domain clock tree supporting dynamic frequency updates (e.g., PLL reconfiguration).
#[derive(Debug, Clone, Default)]
pub struct ClockTree {
    domains: HashMap<String, u64>,
    generation: u64,
}

impl ClockTree {
    /// Creates an empty clock tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the frequency in Hz for the named clock domain.
    /// Increments `generation` only when the value actually changes.
    pub fn set_hz(&mut self, domain: &str, hz: u64) {
        if let Some(existing) = self.domains.get_mut(domain) {
            if *existing != hz {
                *existing = hz;
                self.generation = self.generation.wrapping_add(1);
            }
        } else {
            self.domains.insert(domain.to_string(), hz);
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Queries the current frequency in Hz for the named domain (returns `0` if unknown).
    #[inline]
    pub fn hz(&self, domain: &str) -> u64 {
        self.domains.get(domain).copied().unwrap_or(0)
    }

    /// Monotonic version counter incremented whenever any clock domain changes frequency.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Iterates over all configured clock domains.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u64)> {
        self.domains.iter().map(|(k, v)| (k.as_str(), *v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_to_ps_and_back() {
        let hz = 168_000_000;
        let ps = cycles_to_ps(168_000, hz);
        assert_eq!(ps, ms_to_ps(1));
        assert_eq!(ps_to_cycles(ps, hz), 168_000);
    }

    #[test]
    fn virtual_clock_no_long_run_drift() {
        let mut clk = VirtualClock::new();
        let hz = 480_000_000; // 2083.333... ps per cycle
        for _ in 0..480_000 {
            clk.advance_cycles(1, hz);
        }
        assert_eq!(clk.now_ps(), ms_to_ps(1));
    }
}
