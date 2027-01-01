//! Selectable-channel logic analyzer ring buffer and GPU `rune::Shape` waveform renderer.

use std::collections::{HashMap, VecDeque};

use rune::Color;
use rune::shape::Shape;

pub const MAX_LOGIC_SAMPLES: usize = 96;

/// Per-channel edge trigger mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriggerMode {
    #[default]
    None,
    Rising,
    Falling,
}

impl TriggerMode {
    pub const fn cycle(self) -> Self {
        match self {
            Self::None => Self::Rising,
            Self::Rising => Self::Falling,
            Self::Falling => Self::None,
        }
    }

    pub const fn glyph(self) -> &'static str {
        match self {
            Self::None => "·",
            Self::Rising => "↑",
            Self::Falling => "↓",
        }
    }
}

/// Overlay marker emitted by emulator protocol adapters onto a specific pin lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoEvent {
    pub sample_index: usize,
    pub pin: String,
    pub label: String,
}

/// Stores sampled digital/analog pin histories plus zero-cost protocol event markers.
#[derive(Debug, Clone)]
pub struct LogicAnalyzer {
    pub channels: HashMap<String, VecDeque<f32>>,
    pub triggers: HashMap<String, TriggerMode>,
    pub events: Vec<ProtoEvent>,
    pub show_proto_overlay: bool,
    pub sample_seq: usize,
}

impl Default for LogicAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

/// Visual styling passed to `LogicAnalyzer::build_lane_shape`.
#[derive(Debug, Clone, Copy)]
pub struct LaneStyle {
    pub stroke: Color,
    pub grid: Color,
    pub event: Color,
    pub is_analog: bool,
    pub show_events: bool,
}

impl LogicAnalyzer {
    pub fn new() -> Self {
        Self {
            channels: HashMap::new(),
            triggers: HashMap::new(),
            events: Vec::new(),
            show_proto_overlay: true,
            sample_seq: 0,
        }
    }

    pub fn clear(&mut self) {
        self.channels.clear();
        self.events.clear();
        self.sample_seq = 0;
    }

    /// Pushes one snapshot of pin values (`0.0..=1.0`) and optional protocol marker.
    pub fn record(&mut self, values: &[(&str, f32)], event: Option<(&str, &str)>) {
        self.sample_seq = self.sample_seq.saturating_add(1);
        for &(pin, v) in values {
            let buf = self.channels.entry(pin.to_string()).or_default();
            buf.push_back(v.clamp(0.0, 1.0));
            if buf.len() > MAX_LOGIC_SAMPLES {
                buf.pop_front();
            }
        }
        if let Some((pin, label)) = event {
            self.events.push(ProtoEvent {
                sample_index: self.sample_seq,
                pin: pin.to_string(),
                label: label.to_string(),
            });
            if self.events.len() > 24 {
                self.events.remove(0);
            }
        }
    }

    pub fn cycle_trigger(&mut self, pin: &str) {
        let entry = self.triggers.entry(pin.to_string()).or_default();
        *entry = entry.cycle();
    }

    pub fn trigger(&self, pin: &str) -> TriggerMode {
        self.triggers.get(pin).copied().unwrap_or_default()
    }

    /// Renders a single channel's waveform lane into a crisp vector `Shape`.
    pub fn build_lane_shape(
        samples: &[f32],
        event_rel_positions: &[f32],
        size: [f32; 2],
        style: LaneStyle,
    ) -> Shape {
        let w = size[0].max(10.0);
        let h = size[1].max(16.0);
        let mut shape = Shape::new();

        // Subtle horizontal baseline grid
        shape = shape.rect([0.0, h * 0.5, w, 1.0], style.grid);

        // Optional protocol event highlight bands
        if style.show_events {
            for &frac in event_rel_positions {
                let x = (frac.clamp(0.0, 1.0)) * w;
                shape = shape.rect([x, 4.0, 16.0_f32.min(w - x), h - 8.0], style.event);
            }
        }

        if samples.len() < 2 {
            let y = if style.is_analog { h - 8.0 } else { h * 0.72 };
            return shape.stroke([[0.0, y], [w, y]], 2.0, style.stroke);
        }

        let step = w / (samples.len() - 1) as f32;
        let y_hi = 7.0;
        let y_lo = h - 7.0;
        let mut pts = Vec::with_capacity(samples.len() * 2);

        for (i, &val) in samples.iter().enumerate() {
            let x = i as f32 * step;
            let y = if style.is_analog {
                y_lo - val.clamp(0.0, 1.0) * (y_lo - y_hi)
            } else if val >= 0.5 {
                y_hi
            } else {
                y_lo
            };
            if i > 0 && !style.is_analog {
                let prev_y = if samples[i - 1] >= 0.5 { y_hi } else { y_lo };
                if (prev_y - y).abs() > 0.5 {
                    pts.push([x, prev_y]);
                }
            }
            pts.push([x, y]);
        }

        shape.stroke(pts, 2.0, style.stroke)
    }
}
