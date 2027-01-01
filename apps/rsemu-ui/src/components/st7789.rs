//! ST7789 SPI TFT color LCD component card & property editor.

use std::collections::HashMap;

use rune::{Color, El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_dropdown, pin_pill};
use crate::view::theme::{UiCtx, mono, sans};

pub fn render_card(
    b: &PeripheralBinding,
    _s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let w = if b.width == 0 { 240 } else { b.width };
    let h = if b.height == 0 { 240 } else { b.height };
    let bus = b.bus.as_deref().unwrap_or("SPI1");
    let cs = b.pin.as_deref().unwrap_or("-");
    let dc = b.secondary_pin.as_deref().unwrap_or("-");

    let inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(&format!("{bus} · {w}×{h}"), ctx)),
        )
        .child(
            col()
                .w_full()
                .h(120.0)
                .center()
                .radius(6.0)
                .fill(p.bezel)
                .border(2.0, Color::srgb(0x1E293B))
                .gap(3.0)
                .child(text("ST7789 TFT").font(mono(11.5, 700.0)).color(p.accent))
                .child(
                    text("RGB565")
                        .font(mono(9.5, 500.0))
                        .color(Color::srgb(0x64748B)),
                ),
        )
        .child(
            text(format!("CS {cs} · DC {dc}"))
                .font(mono(9.5, 500.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        180.0,
        selected,
        has_conflict,
        !interactive,
        ctx,
        inner,
    )
}

pub fn render_props(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    is_riscv: bool,
    conflicts: &HashMap<String, Vec<String>>,
) -> El {
    let cs = b.pin.as_deref().unwrap_or("PB0");
    let dc = b.secondary_pin.as_deref().unwrap_or("PB1");
    col()
        .w_full()
        .gap(8.0)
        .child(bus_dropdown(
            b,
            ctx.t("SPI 总线", "SPI Bus"),
            is_riscv,
            s,
            ctx,
        ))
        .child(pin_dropdown(
            "tft-cs",
            ctx.t("片选引脚 (CS)", "Chip Select (CS)"),
            b,
            cs,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(pin_dropdown(
            "tft-dc",
            ctx.t("数据/命令引脚 (DC)", "Data/Cmd (DC)"),
            b,
            dc,
            true,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(
            text(ctx.t("分辨率: 240×240 RGB565", "Resolution: 240×240 RGB565"))
                .font(sans(10.5, 400.0))
                .color(ctx.p.text_muted),
        )
}
