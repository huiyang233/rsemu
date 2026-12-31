//! `rsemu-ui`: Rune hardware workbench GUI wired directly to `rsemu-soc` (`CpuEngine::Interp`).
//!
//! Run interactively with `cargo run -p rsemu-ui`, or headlessly with:
//! `cargo run -p rsemu-ui -- --snap out.png --scene demo --settle --size 1120x700 --scale 2`

#![forbid(unsafe_code)]

mod sim_host;
mod view;

use std::time::Duration;

use rune::{AppSpec, Pixels, Tx};

use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH, SimHost};

const STEP_BATCH_INSNS: u64 = 250_000;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

pub struct AppState {
    pub active_preset: BoardPreset,
    pub host: Option<SimHost>,
    pub load_error: Option<String>,
    pub running: bool,
    pub oled_pixels: Pixels,
    oled_rev: u64,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        let mut s = Self {
            active_preset: BoardPreset::Stm32f4,
            host: None,
            load_error: None,
            running: false,
            oled_pixels: Pixels::new(),
            oled_rev: 0,
        };
        s.select_preset(BoardPreset::Stm32f4);
        s
    }

    pub fn select_preset(&mut self, preset: BoardPreset) {
        self.running = false;
        self.active_preset = preset;
        match SimHost::load_preset(preset) {
            Ok(host) => {
                self.oled_rev = u64::MAX;
                self.host = Some(host);
                self.load_error = None;
                self.sync_oled();
            }
            Err(err) => {
                self.host = None;
                self.load_error = Some(err);
            }
        }
    }

    pub fn step_once(&mut self, insns: u64) {
        if let Some(host) = &mut self.host {
            let _keep = host.step_batch(insns);
            self.sync_oled();
        }
    }

    pub fn run_demo(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            host.run_demo_to_pass();
            self.sync_oled();
        }
    }

    pub fn reset_machine(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            match host.reset() {
                Ok(()) => {
                    self.load_error = None;
                    self.sync_oled();
                }
                Err(err) => {
                    self.load_error = Some(err);
                }
            }
        }
    }

    pub fn toggle_button(&mut self) {
        if let Some(host) = &mut self.host {
            let next = !host.button_pressed;
            host.set_button(next);
        }
    }

    fn sync_oled(&mut self) {
        if let Some(host) = &self.host
            && host.telemetry.oled_rev != self.oled_rev
        {
            self.oled_rev = host.telemetry.oled_rev;
            self.oled_pixels
                .set(OLED_WIDTH, OLED_HEIGHT, host.telemetry.oled_rgba.clone());
        }
    }
}

fn poll(s: &mut AppState, _now: f64, tx: &mut Tx) -> bool {
    if !s.running {
        return false;
    }
    let Some(host) = &mut s.host else {
        s.running = false;
        return false;
    };
    let keep = host.step_batch(STEP_BATCH_INSNS);
    s.sync_oled();
    if keep {
        tx.wake_after(FRAME_INTERVAL);
    } else {
        s.running = false;
    }
    true
}

fn scene_demo(s: &mut AppState) {
    s.select_preset(BoardPreset::Stm32f4);
    s.run_demo();
}

fn scene_esp32c3(s: &mut AppState) {
    s.select_preset(BoardPreset::Esp32c3);
    s.run_demo();
}

fn main() {
    rune::run(AppSpec::<AppState> {
        min_size: Some((900.0, 600.0)),
        poll: Some(poll),
        scenes: &[("demo", scene_demo), ("esp32c3", scene_esp32c3)],
        ..AppSpec::new(
            "rsemu — Hardware Workbench",
            (1120.0, 700.0),
            AppState::new,
            view::view,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn workbench_renders_steps_and_switches_presets() {
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(AppState::new(), view::view, (1120.0, 700.0), env);
        rt.frame(0.0);
        assert!(rt.state.host.is_some(), "initial STM32F407 preset loads");
        assert!(rt.find("oled-screen").is_some(), "OLED screen is mounted");

        let (sx, sy) = rt.find("btn-step").unwrap();
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        let insns = rt.state.host.as_ref().unwrap().telemetry.total_insns;
        assert!(insns > 0, "Step advances instructions, got {insns}");

        let (px, py) = rt.find("preset-esp32c3").unwrap();
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_preset, BoardPreset::Esp32c3);
        assert!(rt.state.host.is_some(), "ESP32-C3 preset loads");
    }
}
