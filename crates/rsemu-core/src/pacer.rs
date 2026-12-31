//! Decoupled wall-clock pacing for real-time visualization vs deterministic full-speed tests.

use std::thread;
use std::time::{Duration, Instant};

use crate::time::SimTimePs;

/// Controls how virtual time relates to host wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PacingMode {
    /// Execute as fast as the host CPU permits (deterministic CI / firmware verification mode).
    #[default]
    AsFastAsPossible,
    /// Throttle host execution so virtual time tracks wall-clock time 1:1 when host is fast enough.
    RealTime,
}

/// Host wall-clock pacer decoupled from virtual hardware timing.
#[derive(Debug)]
pub struct RealTimePacer {
    mode: PacingMode,
    anchor_wall: Instant,
    anchor_sim_ps: SimTimePs,
    last_ratio: f64,
}

impl Default for RealTimePacer {
    fn default() -> Self {
        Self::new(PacingMode::AsFastAsPossible)
    }
}

impl RealTimePacer {
    /// Creates a new pacer in the requested mode.
    pub fn new(mode: PacingMode) -> Self {
        Self {
            mode,
            anchor_wall: Instant::now(),
            anchor_sim_ps: 0,
            last_ratio: 1.0,
        }
    }

    /// Returns the active pacing mode.
    pub fn mode(&self) -> PacingMode {
        self.mode
    }

    /// Changes pacing mode and resets the wall-clock anchor.
    pub fn set_mode(&mut self, mode: PacingMode, now_ps: SimTimePs) {
        self.mode = mode;
        self.reset_anchor(now_ps);
    }

    /// Resets the correlation anchor between wall time and virtual time.
    pub fn reset_anchor(&mut self, now_ps: SimTimePs) {
        self.anchor_wall = Instant::now();
        self.anchor_sim_ps = now_ps;
    }

    /// Sleeps if necessary in `RealTime` mode and updates the observed speed ratio (`sim_time / wall_time`).
    pub fn pace(&mut self, now_ps: SimTimePs) {
        let sim_elapsed_ps = now_ps.saturating_sub(self.anchor_sim_ps);
        let wall_elapsed = self.anchor_wall.elapsed();
        let wall_ps = (wall_elapsed.as_nanos()).saturating_mul(1_000);

        if wall_ps > 0 {
            self.last_ratio = (sim_elapsed_ps as f64) / (wall_ps as f64);
        }

        if self.mode != PacingMode::RealTime {
            return;
        }

        if u128::from(sim_elapsed_ps) > wall_ps {
            let ahead_ps = u128::from(sim_elapsed_ps) - wall_ps;
            let ahead_ns = ahead_ps / 1_000;
            if ahead_ns >= 200_000 {
                // Clamp max single sleep to 50ms to stay responsive to stop/input commands.
                let sleep_ns = ahead_ns.min(50_000_000) as u64;
                thread::sleep(Duration::from_nanos(sleep_ns));
            }
        } else if wall_ps.saturating_sub(u128::from(sim_elapsed_ps)) > 500_000_000_000 {
            // If host fell far behind (>0.5s), re-anchor so a future idle period doesn't burst uncontrollably.
            self.reset_anchor(now_ps);
        }
    }

    /// Returns the most recently computed `virtual_time / wall_time` ratio.
    pub fn speed_ratio(&self) -> f64 {
        self.last_ratio
    }
}
