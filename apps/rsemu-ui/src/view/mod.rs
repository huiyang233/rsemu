//! Top-level 5-zone Rune workbench shell for `rsemu-ui`.
//!
//! Connects the toolbar (mode switcher, speed selector, transport controls, GDB badge),
//! collapsible-tab left rail (targets / 349 SoC search / firmware path / SVD tree),
//! center stage router (`Workbench`, `Peripherals`, `Debug`, `Logic`), right inspector,
//! and bottom dock (bidirectional UART console, bus capture table, breakpoints).

mod debug_view;
mod inspector;
mod logic_view;
mod peripherals_view;
mod theme;

use rune::{Cx, El, ScrollSpec, Tx, col, el, row, spacer, text, text_input};

use crate::catalog::filter_catalog;
use crate::sim_host::BoardPreset;
use crate::{AppState, BottomTab, SideTab, ViewMode};
use theme::{
    Palette, action_btn, badge, format_count, format_time_us, mono, palette, sans, section_title,
    small_btn, status_color,
};

pub fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
    let p = palette();

    let center = match s.mode {
        ViewMode::Workbench => col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(10.0)
            .child(peripherals_view::workbench_board_panel(s, &p))
            .child(compact_stats_bar(s, &p)),
        ViewMode::Peripherals => peripherals_view::peripherals_config_panel(s, &p),
        ViewMode::Debug => debug_view::debug_panel(s, &p),
        ViewMode::Logic => logic_view::logic_panel(s, &p),
    };

    let mut center_wrap = col()
        .key("center-wrap")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(8.0);
    if let Some(err) = &s.status_banner {
        center_wrap = center_wrap.child(
            row()
                .key("status-banner")
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(if s.banner_is_error {
                    p.red_bg
                } else {
                    p.accent_bg
                })
                .border(
                    1.0,
                    if s.banner_is_error {
                        p.red
                    } else {
                        p.border_active
                    },
                )
                .justify_between()
                .center_y()
                .child(
                    text(err)
                        .font(mono(10.5, 500.0))
                        .color(if s.banner_is_error { p.red } else { p.accent })
                        .single_line(),
                )
                .child(small_btn(
                    "banner-dismiss",
                    "×",
                    false,
                    false,
                    &p,
                    |s: &mut AppState| {
                        s.status_banner = None;
                    },
                )),
        );
    }
    center_wrap = center_wrap.child(
        col()
            .key("center-stage")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(center),
    );

    let main_row = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .padding(10.0)
        .child(sidebar(s, &p))
        .child(center_wrap)
        .child(inspector::inspector_panel(s, &p));

    col()
        .key("rsemu-root")
        .w_full()
        .h_full()
        .fill(p.bg)
        .on_drop_files(|s: &mut AppState, files, _tx| {
            if let Some(first) = files.first() {
                s.load_firmware_path(first.clone());
            }
        })
        .child(toolbar(s, &p))
        .child(main_row)
        .child(bottom_dock(s, &p))
}

fn toolbar(s: &AppState, p: &Palette) -> El {
    let soc_label = s.host.as_ref().map_or("No SoC", |h| h.soc_name.as_str());
    let arch_label = s.host.as_ref().map_or("-", |h| h.arch_tag.as_str());
    let status_label = if s.running {
        "RUNNING"
    } else if let Some(h) = &s.host {
        h.telemetry.stop_label.as_str()
    } else {
        "IDLE"
    };
    let dot_c = status_color(p, status_label);

    let brand = row()
        .center_y()
        .gap(8.0)
        .child(el().size(8.0, 8.0).radius(4.0).fill(p.accent))
        .child(text("rsemu").font(sans(14.5, 700.0)).color(p.text))
        .child(badge(soc_label, p.accent, p.accent_bg, p.border_active))
        .child(badge(arch_label, p.text_dim, p.elevated, p.border));

    let modes = row()
        .center_y()
        .gap(4.0)
        .child(action_btn(
            "mode-workbench",
            "Workbench",
            s.mode == ViewMode::Workbench,
            p,
            |s: &mut AppState| {
                s.mode = ViewMode::Workbench;
            },
        ))
        .child(action_btn(
            "mode-peripherals",
            "Peripherals",
            s.mode == ViewMode::Peripherals,
            p,
            |s: &mut AppState| {
                s.mode = ViewMode::Peripherals;
            },
        ))
        .child(action_btn(
            "mode-debug",
            "Debug",
            s.mode == ViewMode::Debug,
            p,
            |s: &mut AppState| {
                s.set_mode_debug();
            },
        ))
        .child(action_btn(
            "mode-logic",
            "Logic",
            s.mode == ViewMode::Logic,
            p,
            |s: &mut AppState| {
                s.mode = ViewMode::Logic;
            },
        ));

    let status_pill = row()
        .center_y()
        .gap(5.0)
        .px(8.0)
        .h(26.0)
        .radius(13.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_c))
        .child(
            text(status_label)
                .font(mono(10.0, 600.0))
                .color(dot_c)
                .single_line(),
        );

    let speed_btn = action_btn(
        "btn-speed",
        s.speed.label(),
        false,
        p,
        |s: &mut AppState| {
            s.speed = s.speed.cycle();
        },
    );

    let run_btn = action_btn(
        "btn-run",
        if s.running { "Pause" } else { "Run" },
        s.running,
        p,
        |s: &mut AppState, tx: &mut Tx| {
            if s.host.is_some() {
                s.running = !s.running;
                if s.running {
                    tx.wake_after(std::time::Duration::from_millis(16));
                }
            }
        },
    );

    let step_btn = action_btn("btn-step", "Step", false, p, |s: &mut AppState| {
        s.running = false;
        s.step_once(10_000);
    });

    let reset_btn = action_btn("btn-reset", "Reset", false, p, |s: &mut AppState| {
        s.reset_machine();
    });

    row()
        .w_full()
        .h(48.0)
        .px(12.0)
        .center_y()
        .gap(10.0)
        .fill(p.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(brand)
        .child(modes)
        .child(spacer())
        .child(status_pill)
        .child(speed_btn)
        .child(run_btn)
        .child(step_btn)
        .child(reset_btn)
        .child(badge("GDB :3333", p.text_muted, p.elevated, p.border))
}

fn sidebar(s: &AppState, p: &Palette) -> El {
    let tabs = row()
        .w_full()
        .gap(4.0)
        .child(small_btn(
            "side-tab-project",
            "Targets",
            s.side_tab == SideTab::Project,
            false,
            p,
            |s: &mut AppState| {
                s.side_tab = SideTab::Project;
            },
        ))
        .child(small_btn(
            "side-tab-soc",
            "349 SoCs",
            s.side_tab == SideTab::SocSearch,
            false,
            p,
            |s: &mut AppState| {
                s.side_tab = SideTab::SocSearch;
            },
        ))
        .child(small_btn(
            "side-tab-svd",
            "SVD",
            s.side_tab == SideTab::SvdTree,
            false,
            p,
            |s: &mut AppState| {
                s.side_tab = SideTab::SvdTree;
            },
        ));

    let body = match s.side_tab {
        SideTab::Project => sidebar_project(s, p),
        SideTab::SocSearch => sidebar_soc_search(s, p),
        SideTab::SvdTree => sidebar_svd_tree(s, p),
    };

    col()
        .w(214.0)
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(tabs)
        .child(body)
}

fn sidebar_project(s: &AppState, p: &Palette) -> El {
    let mut presets = col().w_full().gap(4.0);
    for preset in BoardPreset::ALL {
        let active = s
            .host
            .as_ref()
            .is_some_and(|h| h.soc_name == preset.soc_name());
        presets = presets.child(
            row()
                .key(format!("preset-{}", preset.soc_name()))
                .w_full()
                .h(32.0)
                .px(8.0)
                .center_y()
                .justify_between()
                .radius(6.0)
                .cursor(rune::Cursor::Pointer)
                .fill(if active { p.accent_bg } else { p.elevated })
                .border(1.0, if active { p.border_active } else { p.border })
                .hover_fill(if active { p.accent_bg } else { p.hover })
                .on_press(move |s: &mut AppState| s.select_preset(preset))
                .child(
                    text(preset.label())
                        .font(sans(11.5, if active { 600.0 } else { 500.0 }))
                        .color(if active { p.text } else { p.text_dim })
                        .single_line(),
                )
                .child(
                    text(preset.arch_tag())
                        .font(mono(9.5, 500.0))
                        .color(if active { p.accent } else { p.text_muted })
                        .single_line(),
                ),
        );
    }

    let fw_loader = col()
        .w_full()
        .gap(5.0)
        .pt(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
        .child(section_title("LOAD ELF / BIN", p))
        .child(
            row()
                .w_full()
                .h(26.0)
                .px(6.0)
                .radius(5.0)
                .fill(p.terminal)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.fw_path_input, mono(10.0, 400.0).lh(18.0))
                        .key("fw-path-input")
                        .label("Firmware path")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("Drop .elf or paste path", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.fw_path_input)
                        .on_submit(|s: &mut AppState, _| s.load_firmware_from_input()),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(4.0)
                .child(small_btn(
                    "btn-load-fw",
                    "Load File",
                    true,
                    false,
                    p,
                    |s: &mut AppState| {
                        s.load_firmware_from_input();
                    },
                ))
                .child(small_btn(
                    "btn-run-pass-side",
                    "Run Demo",
                    false,
                    false,
                    p,
                    |s: &mut AppState| {
                        s.run_demo();
                    },
                )),
        );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(section_title("REFERENCE BOARDS", p))
        .child(presets)
        .child(fw_loader)
        .child(spacer())
        .child(
            text("Tip: drop an .elf / .bin anywhere on the window.")
                .font(sans(10.5, 400.0))
                .color(p.text_muted)
                .wrap(),
        )
}

fn sidebar_soc_search(s: &AppState, p: &Palette) -> El {
    let matches = filter_catalog(&s.catalog, &s.soc_search_input.text);
    let mut list = col().w_full().gap(3.0);
    for entry in matches.iter().take(40) {
        let soc_name = entry.name.clone();
        let active = s.host.as_ref().is_some_and(|h| h.soc_name == entry.name);
        list = list.child(
            row()
                .key(format!("soc-{}", entry.name))
                .w_full()
                .h(26.0)
                .px(7.0)
                .center_y()
                .justify_between()
                .radius(5.0)
                .cursor(rune::Cursor::Pointer)
                .fill(if active { p.accent_bg } else { p.terminal })
                .border(1.0, if active { p.border_active } else { p.border })
                .hover_fill(p.hover)
                .on_press(move |s: &mut AppState| s.select_soc_by_name(&soc_name))
                .child(
                    text(&entry.name)
                        .font(mono(10.5, if active { 700.0 } else { 400.0 }))
                        .color(if active { p.accent } else { p.text })
                        .single_line(),
                )
                .child(
                    text(&entry.family)
                        .font(mono(9.0, 400.0))
                        .color(p.text_muted)
                        .single_line(),
                ),
        );
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .h(26.0)
                .px(6.0)
                .radius(5.0)
                .fill(p.terminal)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.soc_search_input, mono(10.5, 400.0).lh(18.0))
                        .key("soc-search-input")
                        .label("Search SoC catalog")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("Search stm32 / esp32...", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.soc_search_input),
                ),
        )
        .child(
            text(format!("{} of {} SoCs", matches.len(), s.catalog.len()))
                .font(mono(9.5, 500.0))
                .color(p.text_muted),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn sidebar_svd_tree(s: &AppState, p: &Palette) -> El {
    let mut list = col().w_full().gap(3.0);
    if let Some(host) = &s.host
        && let Some(svd) = &host.svd
    {
        for periph in &svd.peripherals {
            let active = periph.name == s.selected_svd_periph;
            let pname = periph.name.clone();
            let first_reg = periph
                .registers
                .first()
                .map(|r| r.name.clone())
                .unwrap_or_default();
            list = list.child(
                row()
                    .key(format!("svd-p-{}", periph.name))
                    .w_full()
                    .h(24.0)
                    .px(7.0)
                    .center_y()
                    .justify_between()
                    .radius(4.0)
                    .cursor(rune::Cursor::Pointer)
                    .fill(if active { p.accent_bg } else { p.terminal })
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut AppState| s.select_svd_register(&pname, &first_reg))
                    .child(
                        text(&periph.name)
                            .font(mono(10.0, if active { 700.0 } else { 500.0 }))
                            .color(if active { p.accent } else { p.text_dim })
                            .single_line(),
                    )
                    .child(
                        text(format!("{:08X}", periph.base_address))
                            .font(mono(9.0, 400.0))
                            .color(p.text_muted)
                            .single_line(),
                    ),
            );
        }
    } else {
        list = list.child(
            text("No SVD attached.")
                .font(sans(11.0, 400.0))
                .color(p.text_muted),
        );
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(section_title("PERIPHERALS", p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn compact_stats_bar(s: &AppState, p: &Palette) -> El {
    let (insns, vtime, clk, oled_b, syms) = match &s.host {
        Some(h) => (
            format_count(h.telemetry.total_insns),
            format_time_us(h.telemetry.virtual_time_us),
            format!("{} MHz", h.telemetry.cpu_hz / 1_000_000),
            format!("{} B", h.telemetry.oled_bytes_written),
            format!("{} syms", h.symbols.len()),
        ),
        None => ("-".into(), "-".into(), "-".into(), "-".into(), "-".into()),
    };

    row()
        .w_full()
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .justify_between()
        .center_y()
        .child(stat_chip("INSNS", &insns, p))
        .child(stat_chip("VIRTUAL TIME", &vtime, p))
        .child(stat_chip("CPU CLK", &clk, p))
        .child(stat_chip("OLED WRITES", &oled_b, p))
        .child(stat_chip("ELF SYMBOLS", &syms, p))
}

fn stat_chip(label: &str, value: &str, p: &Palette) -> El {
    col()
        .gap(2.0)
        .child(text(label).font(mono(9.0, 600.0)).color(p.text_muted))
        .child(text(value).font(mono(12.0, 700.0)).color(p.text))
}

fn bottom_dock(s: &AppState, p: &Palette) -> El {
    let header = row()
        .w_full()
        .h(30.0)
        .px(12.0)
        .center_y()
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(small_btn(
            "dock-uart",
            "UART Terminal",
            s.bottom_tab == BottomTab::Uart,
            false,
            p,
            |s: &mut AppState| {
                s.bottom_tab = BottomTab::Uart;
            },
        ))
        .child(small_btn(
            "dock-bus",
            "Bus Capture",
            s.bottom_tab == BottomTab::Bus,
            false,
            p,
            |s: &mut AppState| {
                s.bottom_tab = BottomTab::Bus;
            },
        ))
        .child(small_btn(
            "dock-bp",
            "Breakpoints",
            s.bottom_tab == BottomTab::Breakpoints,
            false,
            p,
            |s: &mut AppState| {
                s.bottom_tab = BottomTab::Breakpoints;
            },
        ))
        .child(spacer())
        .child(small_btn(
            "dock-clear",
            "Clear",
            false,
            false,
            p,
            |s: &mut AppState| {
                if let Some(h) = &mut s.host {
                    match s.bottom_tab {
                        BottomTab::Uart => h.clear_uart(),
                        BottomTab::Bus => h.clear_bus_packets(),
                        BottomTab::Breakpoints => h.breakpoints.clear(),
                    }
                }
            },
        ));

    let body = match s.bottom_tab {
        BottomTab::Uart => dock_uart(s, p),
        BottomTab::Bus => dock_bus(s, p),
        BottomTab::Breakpoints => dock_breakpoints(s, p),
    };

    col()
        .w_full()
        .h(168.0)
        .fill(p.panel)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
        .child(header)
        .child(body)
}

fn dock_uart(s: &AppState, p: &Palette) -> El {
    let uart_text = s
        .host
        .as_ref()
        .map(|h| h.telemetry.uart_text.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or("(waiting for UART TX output...)");

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .gap(6.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(6.0)
                .fill(p.terminal)
                .border(1.0, p.border)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(
                    text(uart_text)
                        .font(mono(11.0, 400.0))
                        .color(if uart_text.starts_with('(') {
                            p.text_muted
                        } else {
                            p.green
                        })
                        .wrap(),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .h(28.0)
                        .px(8.0)
                        .radius(6.0)
                        .fill(p.terminal)
                        .border(1.0, p.border)
                        .center_y()
                        .child(
                            text_input(&s.uart_input, mono(11.0, 400.0).lh(18.0))
                                .key("uart-input")
                                .label("UART RX input")
                                .single_line()
                                .grow(1.0)
                                .color(p.text)
                                .placeholder(
                                    "Type command/bytes & press Enter (e.g. OK)...",
                                    p.text_muted,
                                )
                                .on_edit(|s: &mut AppState| &mut s.uart_input)
                                .on_submit(|s: &mut AppState, _| s.send_uart_input()),
                        ),
                )
                .child(action_btn(
                    "btn-uart-send",
                    "Send",
                    true,
                    p,
                    |s: &mut AppState| {
                        s.send_uart_input();
                    },
                )),
        )
}

fn dock_bus(s: &AppState, p: &Palette) -> El {
    let mut rows = col().w_full().gap(2.0);
    if let Some(host) = &s.host {
        let pkts = host.bus_packet_snapshot(32);
        if pkts.is_empty() {
            rows = rows.child(
                text("(no SPI / I2C / UART / GPIO packets captured yet)")
                    .font(mono(10.5, 400.0))
                    .color(p.text_muted),
            );
        }
        for (i, pkt) in pkts.iter().enumerate() {
            rows = rows.child(
                row()
                    .key(format!("pkt-{i}"))
                    .w_full()
                    .h(21.0)
                    .px(6.0)
                    .gap(10.0)
                    .center_y()
                    .radius(4.0)
                    .fill(p.terminal)
                    .child(text(&pkt.bus).font(mono(10.0, 700.0)).color(p.accent))
                    .child(text(&pkt.dir).font(mono(10.0, 500.0)).color(p.text_dim))
                    .child(
                        text(&pkt.data)
                            .font(mono(10.0, 400.0))
                            .color(p.text)
                            .single_line(),
                    ),
            );
        }
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .scroll(ScrollSpec::default())
        .child(rows)
}

fn dock_breakpoints(s: &AppState, p: &Palette) -> El {
    let mut rows = col().w_full().gap(4.0);
    if let Some(host) = &s.host {
        if host.breakpoints.is_empty() {
            rows = rows.child(
                text("No breakpoints set. Open Debug mode and click any disassembly line, or add a hex address/symbol below.")
                    .font(sans(11.0, 400.0))
                    .color(p.text_muted),
            );
        }
        for bp in &host.breakpoints {
            let addr = bp.addr;
            rows = rows.child(
                row()
                    .key(format!("bp-{addr:08x}"))
                    .w_full()
                    .h(24.0)
                    .px(8.0)
                    .radius(4.0)
                    .fill(p.terminal)
                    .border(1.0, p.border)
                    .center_y()
                    .justify_between()
                    .child(
                        text(format!(
                            "● 0x{addr:08X}  {}",
                            bp.label.as_deref().unwrap_or("")
                        ))
                        .font(mono(10.5, 600.0))
                        .color(p.red),
                    )
                    .child(small_btn(
                        format!("bp-rm-{addr:08x}"),
                        "Remove",
                        false,
                        false,
                        p,
                        move |s: &mut AppState| s.toggle_breakpoint(addr, None),
                    )),
            );
        }
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .gap(6.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .h(26.0)
                        .px(8.0)
                        .radius(5.0)
                        .fill(p.terminal)
                        .border(1.0, p.border)
                        .center_y()
                        .child(
                            text_input(&s.bp_input, mono(10.5, 400.0).lh(18.0))
                                .key("bp-input")
                                .label("Breakpoint address or symbol")
                                .single_line()
                                .grow(1.0)
                                .color(p.text)
                                .placeholder("0x0800077A or symbol name...", p.text_muted)
                                .on_edit(|s: &mut AppState| &mut s.bp_input)
                                .on_submit(|s: &mut AppState, _| s.add_bp_from_input()),
                        ),
                )
                .child(small_btn(
                    "bp-add",
                    "Add BP",
                    true,
                    false,
                    p,
                    |s: &mut AppState| {
                        s.add_bp_from_input();
                    },
                )),
        )
}
