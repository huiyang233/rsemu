//! Collapsible right-hand SVD sidebar with live MMIO access heatmap ("哪里被访问亮哪里")
//! plus toggleable full core registers view.

use rune::{Cursor, El, ScrollSpec, col, el, row, spacer, text};

use crate::sim_host::MmioHeat;
use crate::view::theme::{UiCtx, badge, mono, sans, section_title, small_btn};
use crate::{AppState, RightTab, icons};

pub fn right_sidebar(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    // Collapsed slim vertical rail
    if s.settings.right_collapsed {
        return col()
            .key("right-sidebar-collapsed")
            .w(34.0)
            .h_full()
            .padding(6.0)
            .radius(10.0)
            .fill(p.panel)
            .border(1.0, p.border)
            .items_center()
            .gap(10.0)
            .child(
                row()
                    .key("btn-expand-right")
                    .size(22.0, 22.0)
                    .center()
                    .radius(5.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(p.hover)
                    .on_press(|s: &mut AppState| s.toggle_right_sidebar())
                    .child(icons::chevron_left(14.0, p.text_dim)),
            )
            .child(text("SVD").font(mono(9.5, 700.0)).color(p.text_muted));
    }

    let header = row()
        .w_full()
        .center_y()
        .gap(5.0)
        .child(small_btn(
            "right-tab-svd",
            ctx.t("SVD 热力", "SVD Heat"),
            s.right_tab == RightTab::Svd,
            false,
            p,
            |s: &mut AppState| s.right_tab = RightTab::Svd,
        ))
        .child(small_btn(
            "right-tab-regs",
            ctx.t("寄存器", "Core Regs"),
            s.right_tab == RightTab::Regs,
            false,
            p,
            |s: &mut AppState| s.right_tab = RightTab::Regs,
        ))
        .child(spacer())
        .child(
            row()
                .key("btn-collapse-right")
                .size(22.0, 22.0)
                .center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .hover_fill(p.hover)
                .on_press(|s: &mut AppState| s.toggle_right_sidebar())
                .child(icons::chevron_right(14.0, p.text_dim)),
        );

    let body = match s.right_tab {
        RightTab::Svd => svd_panel(s, ctx),
        RightTab::Regs => regs_panel(s, ctx),
    };

    col()
        .key("right-sidebar-expanded")
        .w(292.0)
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(header)
        .child(body)
}

fn heat_colors(heat: MmioHeat, ctx: &UiCtx<'_>) -> (rune::Color, rune::Color, &'static str) {
    let p = ctx.p;
    match heat {
        MmioHeat::Idle => (p.elevated, p.text_muted, ""),
        MmioHeat::Read => (p.green_bg, p.green, "R"),
        MmioHeat::Write => (p.amber_bg, p.amber, "W"),
        MmioHeat::ReadWrite => (p.accent_bg, p.accent, "RW"),
    }
}

fn svd_panel(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let Some(host) = &s.host else {
        return text(ctx.t("无活动芯片", "No active SoC"))
            .font(sans(11.5, 400.0))
            .color(p.text_muted);
    };
    let Some(svd) = &host.svd else {
        return text(ctx.t("该芯片未关联 SVD 文件", "No SVD loaded for this SoC"))
            .font(sans(11.5, 400.0))
            .color(p.text_muted);
    };

    // Legend explaining live heat colors
    let legend = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(badge(
            &format!("● R {}", ctx.t("读", "Read")),
            p.green,
            p.green_bg,
            p.green,
        ))
        .child(badge(
            &format!("● W {}", ctx.t("写", "Write")),
            p.amber,
            p.amber_bg,
            p.amber,
        ))
        .child(badge("● RW", p.accent, p.accent_bg, p.border_active));

    // Peripheral list (accessed peripherals float visually with live glowing dots)
    let mut periph_list = col().w_full().gap(3.0);
    for periph in &svd.peripherals {
        let span = periph
            .registers
            .iter()
            .map(|r| {
                r.address
                    .saturating_sub(periph.base_address)
                    .saturating_add(4)
            })
            .max()
            .unwrap_or(0x400);
        let (heat, _) = host.mmio_periph_heat(periph.base_address, span);
        let (bg, fg, tag) = heat_colors(heat, ctx);
        let selected = periph.name == s.selected_svd_periph;
        let pname = periph.name.clone();
        let first_reg = periph
            .registers
            .first()
            .map(|r| r.name.clone())
            .unwrap_or_default();

        periph_list = periph_list.child(
            row()
                .key(format!("svd-hp-{}", periph.name))
                .w_full()
                .h(24.0)
                .px(7.0)
                .center_y()
                .gap(6.0)
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .fill(if selected { p.accent_bg } else { bg })
                .border(
                    1.0,
                    if selected {
                        p.border_active
                    } else if heat != MmioHeat::Idle {
                        fg
                    } else {
                        p.border
                    },
                )
                .hover_fill(p.hover)
                .on_press(move |s: &mut AppState| s.select_svd_register(&pname, &first_reg))
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(if heat == MmioHeat::Idle { p.border } else { fg }),
                )
                .child(
                    text(&periph.name)
                        .font(mono(
                            10.0,
                            if selected || heat != MmioHeat::Idle {
                                700.0
                            } else {
                                500.0
                            },
                        ))
                        .color(if selected {
                            p.accent
                        } else if heat != MmioHeat::Idle {
                            fg
                        } else {
                            p.text_dim
                        })
                        .single_line(),
                )
                .child(spacer())
                .child(
                    text(if tag.is_empty() { "" } else { tag })
                        .font(mono(9.0, 700.0))
                        .color(fg),
                ),
        );
    }

    // Selected register bitfield card
    let mut reg_detail = col()
        .w_full()
        .padding(8.0)
        .radius(8.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .gap(6.0);

    if let Some(periph) = svd
        .peripherals
        .iter()
        .find(|x| x.name == s.selected_svd_periph)
        .or_else(|| svd.peripherals.first())
        && let Some(reg) = periph
            .registers
            .iter()
            .find(|r| r.name == s.selected_svd_reg)
            .or_else(|| periph.registers.first())
    {
        let addr = reg.address;
        let val = s.cached_svd_val;
        let (rheat, _) = host.mmio_reg_heat(addr);
        let (_, hcolor, htag) = heat_colors(rheat, ctx);
        let stats_text = match host.mmio_access(addr) {
            Some(a) => format!("R:{} W:{}", a.read_count, a.write_count),
            None => "R:0 W:0".to_string(),
        };

        reg_detail = reg_detail
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        text(format!("{} → {}", periph.name, reg.name))
                            .font(mono(10.5, 700.0))
                            .color(p.text)
                            .single_line(),
                    )
                    .child(
                        text(format!("0x{val:08X}"))
                            .font(mono(10.5, 700.0))
                            .color(p.accent),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        text(format!("0x{addr:08X} · {stats_text}"))
                            .font(mono(9.5, 400.0))
                            .color(p.text_muted),
                    )
                    .child(
                        text(if htag.is_empty() { "IDLE" } else { htag })
                            .font(mono(9.5, 700.0))
                            .color(hcolor),
                    ),
            );

        for row_idx in [1u8, 0u8] {
            let mut bit_row = row().w_full().gap(3.0).center_y();
            bit_row = bit_row.child(
                text(format!("{:02}", row_idx * 8 + 7))
                    .font(mono(9.0, 500.0))
                    .color(p.text_muted),
            );
            for offset in (0..8u8).rev() {
                let bit = row_idx * 8 + offset;
                let on = ((val >> bit) & 1) != 0;
                bit_row = bit_row.child(small_btn(
                    format!("svd-bit-{bit}"),
                    if on { "1" } else { "0" },
                    on,
                    false,
                    p,
                    move |s: &mut AppState| s.toggle_svd_bit(addr, bit),
                ));
            }
            reg_detail = reg_detail.child(bit_row);
        }

        let mut chips = row().w_full().gap(3.0).flex_wrap();
        for r in periph.registers.iter().take(10) {
            let (rh, _) = host.mmio_reg_heat(r.address);
            let active = r.name == reg.name;
            let rname = r.name.clone();
            let pname = periph.name.clone();
            let label = match rh {
                MmioHeat::Idle => r.name.clone(),
                MmioHeat::Read => format!("•{} R", r.name),
                MmioHeat::Write => format!("•{} W", r.name),
                MmioHeat::ReadWrite => format!("•{} RW", r.name),
            };
            chips = chips.child(small_btn(
                format!("svd-reg-{}", r.name),
                &label,
                active || rh != MmioHeat::Idle,
                false,
                p,
                move |s: &mut AppState| s.select_svd_register(&pname, &rname),
            ));
        }
        reg_detail = reg_detail.child(chips);
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(legend)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(periph_list),
        )
        .child(reg_detail)
}

fn regs_panel(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let mut grid = col().w_full().gap(4.0);
    if let Some(host) = &s.host {
        for pair in host.telemetry.core_regs.chunks(2) {
            let mut r = row().w_full().gap(4.0);
            for reg in pair {
                r = r.child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .h(24.0)
                        .px(6.0)
                        .center_y()
                        .justify_between()
                        .radius(4.0)
                        .fill(if reg.changed { p.accent_bg } else { p.elevated })
                        .border(
                            1.0,
                            if reg.changed {
                                p.border_active
                            } else {
                                p.border
                            },
                        )
                        .child(text(reg.name).font(mono(9.5, 600.0)).color(if reg.changed {
                            p.accent
                        } else {
                            p.text_muted
                        }))
                        .child(
                            text(format!("{:08X}", reg.value))
                                .font(mono(10.0, 600.0))
                                .color(if reg.changed { p.accent } else { p.text }),
                        ),
                );
            }
            grid = grid.child(r);
        }
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(section_title(
            ctx.t("核心寄存器（变更高亮）", "CORE REGISTERS (CHANGED)"),
            p,
        ))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(grid),
        )
}
