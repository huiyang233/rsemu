//! Selectable-channel logic analyzer with timestamped ring buffer, start/stop recording,
//! multi-scale timebase zoom (`1 s` .. `1 µs`), VCD/CSV/JSON export, and GPU `rune::Shape`
//! waveform rendering.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rune::Color;
use rune::shape::Shape;

/// Maximum timestamped sample frames retained per channel.
pub const MAX_LOGIC_SAMPLES: usize = 4096;

/// Multi-scale horizontal timebase window for the Logic Analyzer viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeScale {
    S1,
    Ms100,
    #[default]
    Ms10,
    Ms1,
    Us100,
    Us10,
    Us1,
}

impl TimeScale {
    /// All supported timebase scales ordered from widest (`1 s`) to finest (`1 µs`).
    pub const ALL: [Self; 7] = [
        Self::S1,
        Self::Ms100,
        Self::Ms10,
        Self::Ms1,
        Self::Us100,
        Self::Us10,
        Self::Us1,
    ];

    /// Total horizontal viewport span in microseconds.
    pub const fn window_us(self) -> u64 {
        match self {
            Self::S1 => 1_000_000,
            Self::Ms100 => 100_000,
            Self::Ms10 => 10_000,
            Self::Ms1 => 1_000,
            Self::Us100 => 100,
            Self::Us10 => 10,
            Self::Us1 => 1,
        }
    }

    /// Compact human-readable label for toolbar pills and time ruler.
    pub const fn label(self) -> &'static str {
        match self {
            Self::S1 => "1 s",
            Self::Ms100 => "100 ms",
            Self::Ms10 => "10 ms",
            Self::Ms1 => "1 ms",
            Self::Us100 => "100 µs",
            Self::Us10 => "10 µs",
            Self::Us1 => "1 µs",
        }
    }

    /// Stable widget key suffix.
    pub const fn key_suffix(self) -> &'static str {
        match self {
            Self::S1 => "1s",
            Self::Ms100 => "100ms",
            Self::Ms10 => "10ms",
            Self::Ms1 => "1ms",
            Self::Us100 => "100us",
            Self::Us10 => "10us",
            Self::Us1 => "1us",
        }
    }

    /// Zooms in to the next finer timebase (smaller window).
    pub const fn zoom_in(self) -> Self {
        match self {
            Self::S1 => Self::Ms100,
            Self::Ms100 => Self::Ms10,
            Self::Ms10 => Self::Ms1,
            Self::Ms1 => Self::Us100,
            Self::Us100 => Self::Us10,
            Self::Us10 | Self::Us1 => Self::Us1,
        }
    }

    /// Zooms out to the next wider timebase (larger window).
    pub const fn zoom_out(self) -> Self {
        match self {
            Self::S1 | Self::Ms100 => Self::S1,
            Self::Ms10 => Self::Ms100,
            Self::Ms1 => Self::Ms10,
            Self::Us100 => Self::Ms1,
            Self::Us10 => Self::Us100,
            Self::Us1 => Self::Us10,
        }
    }
}

/// Supported waveform export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Vcd,
    Csv,
    Json,
}

impl ExportFormat {
    pub const fn ext(self) -> &'static str {
        match self {
            Self::Vcd => "vcd",
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Vcd => "VCD",
            Self::Csv => "CSV",
            Self::Json => "JSON",
        }
    }
}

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
    pub time_us: u64,
    pub pin: String,
    pub label: String,
}

/// Stores timestamped digital/analog pin histories plus zero-cost protocol event markers.
#[derive(Debug, Clone)]
pub struct LogicAnalyzer {
    pub timestamps_us: VecDeque<u64>,
    pub channels: HashMap<String, VecDeque<f32>>,
    pub triggers: HashMap<String, TriggerMode>,
    pub events: Vec<ProtoEvent>,
    pub show_proto_overlay: bool,
    pub recording: bool,
    pub time_scale: TimeScale,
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
            timestamps_us: VecDeque::new(),
            channels: HashMap::new(),
            triggers: HashMap::new(),
            events: Vec::new(),
            show_proto_overlay: true,
            recording: true,
            time_scale: TimeScale::default(),
            sample_seq: 0,
        }
    }

    pub fn clear(&mut self) {
        self.timestamps_us.clear();
        self.channels.clear();
        self.events.clear();
        self.sample_seq = 0;
    }

    pub fn toggle_recording(&mut self) -> bool {
        self.recording = !self.recording;
        self.recording
    }

    pub fn set_time_scale(&mut self, scale: TimeScale) {
        self.time_scale = scale;
    }

    pub fn zoom_in(&mut self) {
        self.time_scale = self.time_scale.zoom_in();
    }

    pub fn zoom_out(&mut self) {
        self.time_scale = self.time_scale.zoom_out();
    }

    pub fn sample_count(&self) -> usize {
        self.timestamps_us.len()
    }

    /// Returns `(t_start_us, t_end_us)` for the active viewport window.
    pub fn viewport_range_us(&self) -> (u64, u64) {
        let t_end = self.timestamps_us.back().copied().unwrap_or(0);
        let t_start = t_end.saturating_sub(self.time_scale.window_us());
        (t_start, t_end)
    }

    /// Pushes one timestamped snapshot of pin values (`0.0..=1.0`) and optional protocol marker.
    /// Does nothing when recording is stopped.
    pub fn record(&mut self, time_us: u64, values: &[(&str, f32)], event: Option<(&str, &str)>) {
        if !self.recording {
            return;
        }
        let ts = match self.timestamps_us.back().copied() {
            Some(prev) if time_us < prev => prev,
            _ => time_us,
        };
        self.sample_seq = self.sample_seq.saturating_add(1);
        self.timestamps_us.push_back(ts);
        if self.timestamps_us.len() > MAX_LOGIC_SAMPLES {
            self.timestamps_us.pop_front();
        }
        let target_len = self.timestamps_us.len();

        for &(pin, v) in values {
            let buf = self.channels.entry(pin.to_string()).or_default();
            // Backfill newly added channels so every channel stays aligned with `timestamps_us`.
            while buf.len() + 1 < target_len {
                buf.push_back(v.clamp(0.0, 1.0));
            }
            buf.push_back(v.clamp(0.0, 1.0));
            while buf.len() > MAX_LOGIC_SAMPLES {
                buf.pop_front();
            }
        }
        if let Some((pin, label)) = event {
            self.events.push(ProtoEvent {
                sample_index: self.sample_seq,
                time_us: ts,
                pin: pin.to_string(),
                label: label.to_string(),
            });
            if self.events.len() > 256 {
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

    /// Exports the recorded waveform for `pins` (or all recorded channels if `pins` is empty)
    /// into standard IEEE 1364 VCD format (openable in GTKWave / PulseView / Surfer).
    pub fn export_vcd(&self, pins: &[String]) -> String {
        let active_pins = self.resolved_export_pins(pins);
        let mut out = String::new();
        out.push_str("$version rsemu Logic Analyzer $end\n");
        out.push_str("$timescale 1us $end\n");
        out.push_str("$scope module board $end\n");

        let mut ids: Vec<(String, String)> = Vec::with_capacity(active_pins.len());
        for (idx, pin) in active_pins.iter().enumerate() {
            let sym = vcd_symbol(idx);
            let _ = writeln!(out, "$var wire 1 {sym} {pin} $end");
            ids.push((pin.clone(), sym));
        }
        out.push_str("$upscope $end\n");
        out.push_str("$enddefinitions $end\n");

        if self.timestamps_us.is_empty() || ids.is_empty() {
            return out;
        }

        let mut prev_bits: Vec<Option<u8>> = vec![None; ids.len()];
        for (sample_idx, &t_us) in self.timestamps_us.iter().enumerate() {
            let mut changes = String::new();
            for (ch_idx, (pin, sym)) in ids.iter().enumerate() {
                let val = self
                    .channels
                    .get(pin)
                    .and_then(|q| q.get(sample_idx))
                    .copied()
                    .unwrap_or(0.0);
                let bit = u8::from(val >= 0.5);
                if prev_bits[ch_idx] != Some(bit) {
                    prev_bits[ch_idx] = Some(bit);
                    let _ = writeln!(changes, "{bit}{sym}");
                }
            }
            if !changes.is_empty() {
                let _ = writeln!(out, "#{t_us}");
                out.push_str(&changes);
            }
        }
        out
    }

    /// Exports the recorded waveform as CSV (`time_us,<pin1>,<pin2>,...`).
    pub fn export_csv(&self, pins: &[String]) -> String {
        let active_pins = self.resolved_export_pins(pins);
        let mut out = String::from("time_us");
        for pin in &active_pins {
            out.push(',');
            out.push_str(pin);
        }
        out.push('\n');

        for (sample_idx, &t_us) in self.timestamps_us.iter().enumerate() {
            let _ = write!(out, "{t_us}");
            for pin in &active_pins {
                let val = self
                    .channels
                    .get(pin)
                    .and_then(|q| q.get(sample_idx))
                    .copied()
                    .unwrap_or(0.0);
                let _ = write!(out, ",{val:.4}");
            }
            out.push('\n');
        }
        out
    }

    /// Exports the recorded waveform and protocol events as structured JSON.
    pub fn export_json(&self, pins: &[String]) -> Result<String, String> {
        let active_pins = self.resolved_export_pins(pins);
        let mut channels_map = serde_json::Map::new();
        for pin in &active_pins {
            let samples: Vec<f32> = self
                .channels
                .get(pin)
                .map(|q| q.iter().copied().collect())
                .unwrap_or_default();
            channels_map.insert(pin.clone(), serde_json::json!(samples));
        }
        let events_json: Vec<serde_json::Value> = self
            .events
            .iter()
            .filter(|e| active_pins.contains(&e.pin))
            .map(|e| {
                serde_json::json!({
                    "sample_index": e.sample_index,
                    "time_us": e.time_us,
                    "pin": e.pin,
                    "label": e.label,
                })
            })
            .collect();
        let doc = serde_json::json!({
            "format": "rsemu-logic-v1",
            "timescale": "us",
            "time_scale": self.time_scale.label(),
            "timestamps_us": self.timestamps_us.iter().copied().collect::<Vec<_>>(),
            "channels": channels_map,
            "events": events_json,
        });
        serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("failed to serialize logic JSON: {e}"))
    }

    /// Writes exported waveform data to `path` in the requested `format`.
    pub fn save_export(
        &self,
        path: &Path,
        format: ExportFormat,
        pins: &[String],
    ) -> Result<usize, String> {
        let content = match format {
            ExportFormat::Vcd => self.export_vcd(pins),
            ExportFormat::Csv => self.export_csv(pins),
            ExportFormat::Json => self.export_json(pins)?,
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
        fs::write(path, content)
            .map_err(|e| format!("failed to write '{}': {e}", path.display()))?;
        Ok(self.timestamps_us.len())
    }

    fn resolved_export_pins(&self, pins: &[String]) -> Vec<String> {
        if !pins.is_empty() {
            return pins.to_vec();
        }
        let mut keys: Vec<String> = self.channels.keys().cloned().collect();
        keys.sort();
        keys
    }

    /// Renders a single channel's waveform lane into a crisp vector `Shape` scaled to `time_scale`.
    pub fn build_lane_shape(
        timestamps_us: &[u64],
        samples: &[f32],
        event_times_us: &[u64],
        time_scale: TimeScale,
        size: [f32; 2],
        style: LaneStyle,
    ) -> Shape {
        let w = size[0].max(10.0);
        let h = size[1].max(16.0);
        let mut shape = Shape::new();

        // Subtle horizontal baseline grid + 5 vertical time-division gridlines.
        shape = shape.rect([0.0, h * 0.5, w, 1.0], style.grid);
        let div_grid = style.grid.alpha(0.55);
        for d in 1..5 {
            let x = (d as f32 / 5.0) * w;
            shape = shape.rect([x, 2.0, 1.0, h - 4.0], div_grid);
        }

        let n = samples.len().min(timestamps_us.len());
        let window_us = time_scale.window_us().max(1);
        let t_end = timestamps_us.get(n.saturating_sub(1)).copied().unwrap_or(0);
        let t_start = t_end.saturating_sub(window_us);

        // Optional protocol event highlight bands mapped onto the timebase window.
        if style.show_events && n >= 2 {
            for &ev_t in event_times_us {
                if ev_t >= t_start && ev_t <= t_end {
                    let frac = (ev_t - t_start) as f32 / window_us as f32;
                    let x = (frac.clamp(0.0, 1.0)) * w;
                    shape = shape.rect([x, 4.0, 12.0_f32.min(w - x), h - 8.0], style.event);
                }
            }
        }

        if n < 2 {
            let y = if style.is_analog { h - 8.0 } else { h * 0.72 };
            return shape.stroke([[0.0, y], [w, y]], 2.0, style.stroke);
        }

        let y_hi = 7.0;
        let y_lo = h - 7.0;
        let map_y = |val: f32| -> f32 {
            if style.is_analog {
                y_lo - val.clamp(0.0, 1.0) * (y_lo - y_hi)
            } else if val >= 0.5 {
                y_hi
            } else {
                y_lo
            }
        };

        // Check if timestamps actually span a non-zero duration; if all identical, space evenly.
        let t_first = timestamps_us[0];
        let use_time_axis = t_end > t_first;

        let mut pts: Vec<[f32; 2]> = Vec::with_capacity(n.min(512) * 2);
        if !use_time_axis {
            let step = w / (n - 1) as f32;
            for (i, &val) in samples.iter().take(n).enumerate() {
                let x = i as f32 * step;
                let y = map_y(val);
                if i > 0 && !style.is_analog {
                    let prev_y = map_y(samples[i - 1]);
                    if (prev_y - y).abs() > 0.5 {
                        pts.push([x, prev_y]);
                    }
                }
                pts.push([x, y]);
            }
            return shape.stroke(pts, 2.0, style.stroke);
        }

        // Find the first index inside [t_start, t_end] and carry the preceding level to x = 0.0.
        let first_in = timestamps_us[..n].partition_point(|&t| t < t_start);
        let mut prev_y: Option<f32> = None;
        if first_in > 0 {
            let y0 = map_y(samples[first_in - 1]);
            pts.push([0.0, y0]);
            prev_y = Some(y0);
        }

        for i in first_in..n {
            let t = timestamps_us[i];
            let x = ((t.saturating_sub(t_start)) as f32 / window_us as f32).clamp(0.0, 1.0) * w;
            let y = map_y(samples[i]);
            if let Some(py) = prev_y
                && !style.is_analog
                && (py - y).abs() > 0.5
            {
                pts.push([x, py]);
            }
            pts.push([x, y]);
            prev_y = Some(y);
        }

        // Extend final level to the right edge if the latest sample sits before `w`.
        if let Some(last) = pts.last().copied()
            && last[0] < w - 0.5
        {
            pts.push([w, last[1]]);
        }

        if pts.len() < 2 {
            let y = prev_y.unwrap_or(h * 0.72);
            return shape.stroke([[0.0, y], [w, y]], 2.0, style.stroke);
        }

        shape.stroke(pts, 2.0, style.stroke)
    }
}

/// Formats a microsecond timestamp concisely for the logic analyzer time ruler.
pub fn format_time_us(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.3} s", us as f64 / 1_000_000.0)
    } else if us >= 1_000 {
        format!("{:.2} ms", us as f64 / 1_000.0)
    } else {
        format!("{us} µs")
    }
}

fn vcd_symbol(index: usize) -> String {
    // Printable ASCII '!' (33) .. '~' (126) = 94 symbols per digit.
    let mut n = index;
    let mut chars = Vec::new();
    loop {
        chars.push((33u8 + (n % 94) as u8) as char);
        n /= 94;
        if n == 0 {
            break;
        }
        n -= 1;
    }
    chars.into_iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_pause_freezes_samples_and_exports_vcd_csv_json() {
        let mut la = LogicAnalyzer::new();
        la.record(0, &[("PA1", 0.0), ("PB6", 1.0)], None);
        la.record(50, &[("PA1", 1.0), ("PB6", 0.0)], Some(("PB6", "I2C")));
        assert_eq!(la.sample_count(), 2);

        // Stop recording -> new samples are ignored.
        assert!(!la.toggle_recording());
        la.record(100, &[("PA1", 0.0), ("PB6", 1.0)], None);
        assert_eq!(la.sample_count(), 2);

        // Resume recording -> new samples are captured again.
        assert!(la.toggle_recording());
        la.record(120, &[("PA1", 0.0), ("PB6", 1.0)], None);
        assert_eq!(la.sample_count(), 3);

        let pins = vec!["PA1".to_string(), "PB6".to_string()];
        let vcd = la.export_vcd(&pins);
        assert!(vcd.contains("$timescale 1us $end"));
        assert!(vcd.contains("$var wire 1 ! PA1 $end"));
        assert!(vcd.contains("$var wire 1 \" PB6 $end"));
        assert!(vcd.contains("#50\n1!\n0\"\n"));

        let csv = la.export_csv(&pins);
        assert!(csv.starts_with("time_us,PA1,PB6\n"));
        assert!(csv.contains("50,1.0000,0.0000\n"));

        let json = la.export_json(&pins).expect("export json");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(parsed["timestamps_us"], serde_json::json!([0, 50, 120]));
        assert_eq!(parsed["events"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn time_scale_zoom_in_and_out_bounds() {
        let mut la = LogicAnalyzer::new();
        assert_eq!(la.time_scale, TimeScale::Ms10);
        la.zoom_in();
        assert_eq!(la.time_scale, TimeScale::Ms1);
        for _ in 0..10 {
            la.zoom_in();
        }
        assert_eq!(la.time_scale, TimeScale::Us1);
        for _ in 0..10 {
            la.zoom_out();
        }
        assert_eq!(la.time_scale, TimeScale::S1);
    }
}
