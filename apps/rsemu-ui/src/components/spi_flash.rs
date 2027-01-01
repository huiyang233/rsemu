//! SPI Flash storage chip component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_dropdown, pin_pill};
use crate::view::theme::{UiCtx, dropdown_select, mono};

pub fn render_card(
    b: &PeripheralBinding,
    _s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let bus = b.bus.as_deref().unwrap_or("SPI1");
    let cs = b.pin.as_deref().unwrap_or("-");
    let kb = if b.size_kb == 0 { 4096 } else { b.size_kb };

    let inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(bus, ctx)),
        )
        .child(
            text(format!("CS {cs} · {kb} KB"))
                .font(mono(10.0, 500.0))
                .color(p.text_dim),
        )
        .child(
            text("W25Q SPI NOR")
                .font(mono(9.5, 500.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        156.0,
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
    let id = b.id;
    let cs = b.pin.as_deref().unwrap_or("PB12");
    let key = format!("flash-sz-{id}");
    let cur = format!("{} KB", if b.size_kb == 0 { 4096 } else { b.size_kb });
    let opts = vec![
        ("1024 KB".to_string(), None),
        ("4096 KB".to_string(), None),
        ("16384 KB".to_string(), None),
    ];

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
            "flash-cs",
            ctx.t("片选引脚 (CS)", "Chip Select (CS)"),
            b,
            cs,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &key,
            ctx.t("存储容量", "Capacity"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(key.as_str()),
            ctx.p,
            move |s, val| {
                let kb = val
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<u32>().ok())
                    .unwrap_or(4096);
                s.set_editor_size_kb(id, kb);
            },
        ))
}
