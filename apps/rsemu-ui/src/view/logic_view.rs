//! Selectable-channel vector Logic Analyzer view powered by `rune::canvas_with`,
//! featuring start/stop recording, VCD/CSV/JSON export, and multi-scale timebase zoom.

use rune::{Color, El, ScrollSpec, canvas_with, col, row, spacer, text};

use crate::AppState;
use crate::board::PeripheralKind;
use crate::logic::{
    ExportFormat, LaneStyle, LogicAnalyzer, TimeScale, TriggerMode, format_time_us,
};
use crate::view::theme::{UiCtx, badge, mono, sans, section_title, small_btn};

pub fn logic_panel(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let Some(host) = &s.host else {
        return col().child(
            text(ctx.t("无活动芯片。", "No active target."))
                .font(sans(12.0, 400.0))
                .color(p.text_muted),
        );
    };

    // Show only pins actually bound to peripherals on the current board (plus any active probes).
    let mut board_pins: Vec<String> = Vec::new();
    for periph in &host.board.peripherals {
        for (pin_name, _) in periph.claimed_pins() {
            if !board_pins.contains(&pin_name) {
                board_pins.push(pin_name);
            }
        }
    }
    for pin_name in &host.board.probes {
        if !board_pins.contains(pin_name) {
            board_pins.push(pin_name.clone());
        }
    }

    let rec_badge = if host.logic.recording {
        badge(
            &format!(
                "{} · {}",
                ctx.t("● 录制中", "● REC"),
                host.logic.sample_count()
            ),
            p.red,
            p.red_bg,
        )
    } else {
        badge(
            &format!(
                "{} · {}",
                ctx.t("■ 已停止", "■ STOPPED"),
                host.logic.sample_count()
            ),
            p.amber,
            p.amber_bg,
        )
    };

    let header_controls = row()
        .gap(4.0)
        .center_y()
        .flex_wrap()
        .child(rec_badge)
        .child(small_btn(
            "logic-btn-record",
            if host.logic.recording {
                ctx.t("■ 停止录制", "■ Stop")
            } else {
                ctx.t("● 开始录制", "● Record")
            },
            host.logic.recording,
            false,
            p,
            |s: &mut AppState| s.toggle_logic_recording(),
        ))
        .child(small_btn(
            "logic-btn-clear",
            ctx.t("清空", "Clear"),
            false,
            true,
            p,
            |s: &mut AppState| s.clear_logic(),
        ))
        .child(small_btn(
            "logic-export-vcd",
            "VCD",
            false,
            false,
            p,
            |s: &mut AppState| s.export_logic(ExportFormat::Vcd),
        ))
        .child(small_btn(
            "logic-export-csv",
            "CSV",
            false,
            false,
            p,
            |s: &mut AppState| s.export_logic(ExportFormat::Csv),
        ))
        .child(small_btn(
            "logic-export-json",
            "JSON",
            false,
            false,
            p,
            |s: &mut AppState| s.export_logic(ExportFormat::Json),
        ))
        .child(small_btn(
            "logic-toggle-proto",
            if host.logic.show_proto_overlay {
                ctx.t("协议: 开", "Proto: ON")
            } else {
                ctx.t("协议: 关", "Proto: OFF")
            },
            host.logic.show_proto_overlay,
            false,
            p,
            |s: &mut AppState| s.toggle_proto_overlay(),
        ));

    // Timebase zoom toolbar (`1 s` .. `1 µs`) + active viewport range
    let active_scale = host.logic.time_scale;
    let (t_start, t_end) = host.logic.viewport_range_us();
    let mut timebase_bar = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .flex_wrap()
        .child(
            text(ctx.t("时间基准:", "Timebase:"))
                .font(mono(10.0, 600.0))
                .color(p.text_muted),
        )
        .child(small_btn(
            "logic-zoom-out",
            "−",
            false,
            false,
            p,
            |s: &mut AppState| s.zoom_logic_out(),
        ))
        .child(small_btn(
            "logic-zoom-in",
            "+",
            false,
            false,
            p,
            |s: &mut AppState| s.zoom_logic_in(),
        ));
    for scale in TimeScale::ALL {
        timebase_bar = timebase_bar.child(small_btn(
            format!("logic-scale-{}", scale.key_suffix()),
            scale.label(),
            active_scale == scale,
            false,
            p,
            move |s: &mut AppState| s.set_logic_time_scale(scale),
        ));
    }
    timebase_bar = timebase_bar.child(spacer()).child(
        text(format!(
            "{} .. {}",
            format_time_us(t_start),
            format_time_us(t_end)
        ))
        .font(mono(9.5, 500.0))
        .color(p.text_dim),
    );

    let mut picker = row().w_full().gap(4.0).center_y().flex_wrap();
    picker = picker.child(
        text(ctx.t("板载引脚探头:", "Board Probes:"))
            .font(mono(10.0, 600.0))
            .color(p.text_muted),
    );
    for pin in &board_pins {
        let active = host.board.probes.iter().any(|x| x == pin);
        let pin_owned = pin.clone();
        picker = picker.child(small_btn(
            format!("logic-pick-{pin}"),
            pin,
            active,
            false,
            p,
            move |s: &mut AppState| s.toggle_probe(&pin_owned),
        ));
    }

    let mut lanes = col().w_full().gap(3.0);
    if host.board.probes.is_empty() {
        lanes = lanes.child(
            col()
                .w_full()
                .h(80.0)
                .center()
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .child(
                    text(ctx.t(
                        "点击上方引脚添加波形通道",
                        "Click a pin chip above to attach a probe",
                    ))
                    .font(sans(11.0, 400.0))
                    .color(p.text_muted),
                ),
        );
    } else {
        // Time ruler header aligned with the waveform canvas column.
        let win_us = active_scale.window_us();
        let ruler = row()
            .w_full()
            .h(18.0)
            .center_y()
            .child(
                row().w(116.0).px(6.0).center_y().child(
                    text(format!("{} / win", active_scale.label()))
                        .font(mono(9.0, 600.0))
                        .color(p.text_muted),
                ),
            )
            .child(
                row()
                    .grow(1.0)
                    .px(4.0)
                    .center_y()
                    .justify_between()
                    .child(
                        text(format_time_us(t_start))
                            .font(mono(8.5, 400.0))
                            .color(p.text_muted),
                    )
                    .child(
                        text(format_time_us(t_start.saturating_add(win_us / 2)))
                            .font(mono(8.5, 400.0))
                            .color(p.text_muted),
                    )
                    .child(
                        text(format_time_us(t_end))
                            .font(mono(8.5, 400.0))
                            .color(p.text_muted),
                    ),
            );
        lanes = lanes.child(ruler);

        let colors = [p.green, p.amber, p.purple, p.accent, Color::srgb(0xEC4899)];
        let timestamps: Vec<u64> = host.logic.timestamps_us.iter().copied().collect();
        let show_proto = host.logic.show_proto_overlay;
        for (idx, pin) in host.board.probes.iter().enumerate() {
            let stroke = colors[idx % colors.len()];
            let is_analog = host.board.peripherals.iter().any(|p| {
                p.kind == PeripheralKind::AdcPot && p.pin.as_deref() == Some(pin.as_str())
            });
            let samples: Vec<f32> = host
                .logic
                .channels
                .get(pin)
                .map(|q| q.iter().copied().collect())
                .unwrap_or_default();
            let event_times: Vec<u64> = host
                .logic
                .events
                .iter()
                .filter(|e| &e.pin == pin)
                .map(|e| e.time_us)
                .collect();
            let ts_clone = timestamps.clone();
            let trig = host.logic.trigger(pin);
            let pin_trig = pin.clone();
            let pin_rm = pin.clone();
            let grid_c = p.border;
            let ev_c = stroke.alpha(0.24);

            lanes = lanes.child(
                row()
                    .key(format!("lane-{pin}"))
                    .w_full()
                    .h(38.0)
                    .radius(5.0)
                    .fill(p.terminal)
                    .border(1.0, p.border)
                    .center_y()
                    .child(
                        row()
                            .w(116.0)
                            .h_full()
                            .px(6.0)
                            .gap(5.0)
                            .center_y()
                            .border_sides([0.0, 1.0, 0.0, 0.0], p.border)
                            .child(small_btn(
                                format!("trig-{pin}"),
                                trig.glyph(),
                                trig != TriggerMode::None,
                                false,
                                p,
                                move |s: &mut AppState| s.cycle_trigger(&pin_trig),
                            ))
                            .child(
                                text(pin)
                                    .font(mono(10.0, 700.0))
                                    .color(stroke)
                                    .single_line(),
                            )
                            .child(spacer())
                            .child(small_btn(
                                format!("rm-probe-{pin}"),
                                "×",
                                false,
                                false,
                                p,
                                move |s: &mut AppState| s.toggle_probe(&pin_rm),
                            )),
                    )
                    .child(
                        canvas_with(move |size, _scale| {
                            LogicAnalyzer::build_lane_shape(
                                &ts_clone,
                                &samples,
                                &event_times,
                                active_scale,
                                size,
                                LaneStyle {
                                    stroke,
                                    grid: grid_c,
                                    event: ev_c,
                                    is_analog,
                                    show_events: show_proto,
                                },
                            )
                        })
                        .grow(1.0)
                        .h_full(),
                    ),
            );
        }
    }

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(6.0)
                .flex_wrap()
                .child(section_title(
                    ctx.t("逻辑分析仪 / 波形", "LOGIC ANALYZER"),
                    p,
                ))
                .child(header_controls),
        )
        .child(timebase_bar)
        .child(picker)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(lanes),
        )
}
