//! Selectable-channel vector Logic Analyzer view powered by `rune::canvas_with`.

use rune::{Color, El, ScrollSpec, canvas_with, col, row, spacer, text};

use crate::AppState;
use crate::board::PeripheralKind;
use crate::logic::{LaneStyle, LogicAnalyzer, TriggerMode};
use crate::view::theme::{UiCtx, mono, sans, section_title, small_btn};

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

    let overlay_btn = small_btn(
        "logic-toggle-proto",
        if host.logic.show_proto_overlay {
            ctx.t("协议事件: 开", "Proto: ON")
        } else {
            ctx.t("协议事件: 关", "Proto: OFF")
        },
        host.logic.show_proto_overlay,
        false,
        p,
        |s: &mut AppState| s.toggle_proto_overlay(),
    );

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
        let colors = [p.green, p.amber, p.purple, p.accent, Color::srgb(0xEC4899)];
        let seq = host.logic.sample_seq;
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
            let event_positions: Vec<f32> = host
                .logic
                .events
                .iter()
                .filter(|e| &e.pin == pin)
                .map(|e| {
                    let delta = seq.saturating_sub(e.sample_index) as f32;
                    1.0 - (delta / samples.len().max(1) as f32).min(1.0)
                })
                .collect();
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
                                &samples,
                                &event_positions,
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
                .child(section_title(
                    ctx.t("逻辑分析仪 / 波形", "LOGIC ANALYZER"),
                    p,
                ))
                .child(overlay_btn),
        )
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
