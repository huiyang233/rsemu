//! Top-level shell: collapsible left nav rail (`SoC / Board / Debug / Settings`),
//! SVG transport controls (`▶` green, `⏸` orange, `■` red, `▶|` cyan), tabbed `Debug` view
//! (reusing `components::render_board_canvas`), and collapsible right SVD heatmap sidebar.

mod debug_view;
mod env_view;
mod inspector;
mod logic_view;
mod network_view;
mod peripherals_view;
mod settings_view;
mod soc_view;
pub mod theme;

use rune::{Align, Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, spacer, text, text_input};

use crate::components::render_board_canvas;
use crate::{AppState, ConsoleTab, DebugTab, Section, ToastKind, icons};
use theme::{
    UiCtx, badge, card, format_count, format_time_us, icon_btn, mono, palette, primary_btn, sans,
    secondary_btn, section_title, small_btn, status_color,
};

pub fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
    let p = palette(s.settings.theme);
    let ctx = UiCtx {
        p: &p,
        lang: s.settings.lang,
    };

    let main_content = match s.section {
        Section::Soc => soc_view::soc_library_view(s, &ctx),
        Section::Board => peripherals_view::board_section_view(s, &ctx),
        Section::Environment => env_view::env_view(s, &ctx),
        Section::Debug => debug_section_view(s, &ctx),
        Section::Settings => settings_view::settings_view(s, &ctx),
    };

    let center_col = col()
        .key("center-wrap")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .gap(8.0)
        .child(
            col()
                .key("center-stage")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(main_content),
        );

    let mut body = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .padding(10.0)
        .child(left_nav_rail(s, &ctx))
        .child(center_col);

    if s.section == Section::Debug {
        body = body.child(inspector::right_sidebar(s, &ctx));
    }

    let mut root = col()
        .key("rsemu-root")
        .w_full()
        .h_full()
        .fill(p.bg)
        .on_drop_files(|s: &mut AppState, files, tx| {
            if let Some(first) = files.first() {
                if first.extension().and_then(|e| e.to_str()) == Some("json")
                    && s.section == Section::Soc
                {
                    s.import_soc_path(first.clone());
                } else {
                    s.load_firmware_path(first.clone());
                }
                tx.wake_after(std::time::Duration::from_millis(120));
            }
        })
        .child(toolbar(s, &ctx))
        .child(body);

    // True Position::Absolute top-right card Toast (zero layout shift, auto-hides, click to dismiss).
    if let Some(toast) = &s.toast {
        let (accent, badge_bg) = match toast.kind {
            ToastKind::Success => (p.green, p.green_bg),
            ToastKind::Error => (p.red, p.red_bg),
            ToastKind::Warning => (p.amber, p.amber_bg),
            ToastKind::Info => (p.accent, p.accent_bg),
        };
        let card = row()
            .key("floating-toast")
            .w(300.0)
            .radius(8.0)
            .cursor(Cursor::Pointer)
            .fill(p.panel)
            .hover_fill(p.elevated)
            .border(1.0, accent.alpha(0.55))
            .on_press(|s: &mut AppState| s.dismiss_toast())
            .child(el().w(4.0).h_full().radius(2.0).fill(accent))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .px(11.0)
                    .py(9.0)
                    .gap(4.0)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .gap(6.0)
                            .child(
                                row()
                                    .center_y()
                                    .gap(6.0)
                                    .child(
                                        row()
                                            .size(16.0, 16.0)
                                            .center()
                                            .radius(8.0)
                                            .fill(badge_bg)
                                            .child(el().size(6.0, 6.0).radius(3.0).fill(accent)),
                                    )
                                    .child(
                                        text(&toast.title)
                                            .font(sans(12.0, 700.0))
                                            .color(p.text)
                                            .single_line(),
                                    ),
                            )
                            .child(text("×").font(mono(12.0, 700.0)).color(p.text_muted)),
                    )
                    .child(
                        text(&toast.message)
                            .font(sans(11.0, 400.0))
                            .color(p.text_dim),
                    ),
            )
            .anchored("top-toolbar", Side::Bottom, Align::End, 10.0)
            .anchored_margin(14.0);
        root = root.child(card);
    }

    root
}

fn toolbar(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let soc_label = s.host.as_ref().map_or("-", |h| h.soc_name.as_str());
    let arch_label = s.host.as_ref().map_or("-", |h| h.arch_tag.as_str());
    let status_label = if s.running {
        "RUNNING"
    } else if let Some(h) = &s.host {
        h.telemetry.stop_label.as_str()
    } else {
        "IDLE"
    };
    let dot_c = status_color(p, status_label);

    let play_btn = icon_btn(
        "btn-run",
        ctx.t("运行", "Run"),
        icons::play(15.0, p.green),
        if s.running { p.green_bg } else { p.control },
        p,
        |s: &mut AppState, tx: &mut Tx| s.start_machine(tx),
    );

    let pause_btn = icon_btn(
        "btn-pause",
        ctx.t("暂停", "Pause"),
        icons::pause(15.0, p.amber),
        if !s.running && status_label == "PAUSED" {
            p.amber_bg
        } else {
            p.control
        },
        p,
        |s: &mut AppState| s.pause_machine(),
    );

    let stop_btn = icon_btn(
        "btn-stop",
        ctx.t("停止并复位", "Stop and Reset"),
        icons::stop(14.0, p.red),
        p.control,
        p,
        |s: &mut AppState| s.stop_and_reset(),
    );

    let step_btn = icon_btn(
        "btn-step",
        ctx.t("单步", "Step"),
        icons::step(15.0, p.accent),
        p.control,
        p,
        |s: &mut AppState| {
            s.running = false;
            s.step_once(10_000);
        },
    );

    row()
        .key("top-toolbar")
        .w_full()
        .h(46.0)
        .px(12.0)
        .center_y()
        .gap(8.0)
        .fill(p.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(el().size(8.0, 8.0).radius(4.0).fill(p.accent))
        .child(text("rsemu").font(sans(14.5, 700.0)).color(p.text))
        .child(badge(soc_label, p.accent, p.accent_bg))
        .child(badge(arch_label, p.text_dim, p.control))
        .child(spacer())
        .child(
            row()
                .center_y()
                .gap(5.0)
                .px(9.0)
                .h(24.0)
                .radius(12.0)
                .fill(p.elevated)
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_c))
                .child(
                    text(status_label)
                        .font(mono(10.0, 600.0))
                        .color(dot_c)
                        .single_line(),
                ),
        )
        .child(secondary_btn(
            "btn-speed",
            s.speed.label(),
            false,
            p,
            |s: &mut AppState| s.cycle_speed(),
        ))
        .child(play_btn)
        .child(pause_btn)
        .child(stop_btn)
        .child(step_btn)
        .child({
            let (dot_color, fg, bg) = if s.gdb.is_connected() {
                (p.green, p.green, p.green_bg)
            } else if s.gdb.is_listening() {
                (p.accent, p.accent, p.accent_bg)
            } else {
                (p.text_muted, p.text_muted, p.elevated)
            };
            row()
                .key("btn-gdb-badge")
                .center_y()
                .gap(5.0)
                .px(8.0)
                .h(24.0)
                .radius(12.0)
                .cursor(Cursor::Pointer)
                .fill(bg)
                .hover_fill(p.hover)
                .on_press(|s: &mut AppState| s.open_gdb_console())
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                .child(
                    text(s.gdb.badge_text())
                        .font(mono(10.0, 600.0))
                        .color(fg)
                        .single_line(),
                )
        })
}

fn left_nav_rail(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let collapsed = s.settings.left_collapsed;
    let width = if collapsed { 48.0 } else { 126.0 };

    let nav_item = |key: &'static str, target: Section, label: &'static str, icon_el: El| -> El {
        let active = s.section == target;
        let mut r = row()
            .key(key)
            .label(label)
            .w_full()
            .h(36.0)
            .px(if collapsed { 0.0 } else { 10.0 })
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .fill(if active { p.accent_bg } else { p.sidebar })
            .hover_fill(if active { p.accent_bg } else { p.hover })
            .on_press(move |s: &mut AppState| s.set_section(target));
        if collapsed {
            r = r.justify_center().child(icon_el);
        } else {
            r = r.child(icon_el).child(
                text(label)
                    .font(sans(12.0, if active { 700.0 } else { 500.0 }))
                    .color(if active { p.accent } else { p.text })
                    .single_line(),
            );
        }
        r
    };

    let c_soc = if s.section == Section::Soc {
        p.accent
    } else {
        p.text_dim
    };
    let c_board = if s.section == Section::Board {
        p.accent
    } else {
        p.text_dim
    };
    let c_env = if s.section == Section::Environment {
        p.accent
    } else {
        p.text_dim
    };
    let c_dbg = if s.section == Section::Debug {
        p.accent
    } else {
        p.text_dim
    };
    let c_set = if s.section == Section::Settings {
        p.accent
    } else {
        p.text_dim
    };

    let collapse_btn = row()
        .key("btn-toggle-left")
        .w_full()
        .h(26.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(p.hover)
        .on_press(|s: &mut AppState| s.toggle_left_sidebar())
        .child(if collapsed {
            icons::chevron_right(14.0, p.text_muted)
        } else {
            icons::chevron_left(14.0, p.text_muted)
        });

    col()
        .key("left-nav-rail")
        .w(width)
        .h_full()
        .padding(7.0)
        .radius(10.0)
        .fill(p.sidebar)
        .gap(5.0)
        .child(collapse_btn)
        .child(nav_item(
            "nav-soc",
            Section::Soc,
            "SoC",
            icons::chip(16.0, c_soc),
        ))
        .child(nav_item(
            "nav-board",
            Section::Board,
            ctx.t("板子", "Boards"),
            icons::board(16.0, c_board),
        ))
        .child(nav_item(
            "nav-env",
            Section::Environment,
            ctx.t("环境", "Env"),
            icons::wifi(16.0, c_env),
        ))
        .child(nav_item(
            "nav-debug",
            Section::Debug,
            ctx.t("调试", "Debug"),
            icons::debug(16.0, c_dbg),
        ))
        .child(spacer())
        .child(nav_item(
            "nav-settings",
            Section::Settings,
            ctx.t("设置", "Settings"),
            icons::settings(16.0, c_set),
        ))
}

fn debug_section_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let has_network = s.host.as_ref().is_some_and(|h| h.has_network);

    let mut tab_bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(secondary_btn(
            "dbg-tab-overview",
            ctx.t("工程与概览", "Project & Overview"),
            s.debug_tab == DebugTab::Overview,
            p,
            |s: &mut AppState| s.debug_tab = DebugTab::Overview,
        ))
        .child(secondary_btn(
            "dbg-tab-debugger",
            ctx.t("调试与波形", "Debug & Logic"),
            s.debug_tab == DebugTab::Debugger,
            p,
            |s: &mut AppState| s.set_debug_tab_debugger(),
        ));
    if has_network {
        tab_bar = tab_bar.child(secondary_btn(
            "dbg-tab-network",
            ctx.t("网络", "Network"),
            s.debug_tab == DebugTab::Network,
            p,
            |s: &mut AppState| s.debug_tab = DebugTab::Network,
        ));
    }
    tab_bar = tab_bar.child(spacer().key("dbg-tab-spacer")).child(
        text(format!("{}: {}", ctx.t("工程", "Project"), s.project_name))
            .key("dbg-tab-project")
            .font(mono(10.5, 500.0))
            .color(p.text_muted),
    );

    let body = match s.debug_tab {
        DebugTab::Overview => debug_overview_tab(s, ctx).key("dbg-body-overview"),
        DebugTab::Debugger => {
            let logic_el = logic_view::logic_panel(s, ctx);
            debug_view::debug_tab_body(s, ctx, logic_el).key("dbg-body-debugger")
        }
        DebugTab::Network if has_network => {
            network_view::network_view(s, ctx).key("dbg-body-network")
        }
        DebugTab::Network => debug_overview_tab(s, ctx).key("dbg-body-overview"),
    };

    col()
        .key("dbg-section-root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(8.0)
        .child(tab_bar.key("dbg-tab-bar"))
        .child(body)
}

fn debug_overview_tab(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    let (insns, vtime, clk, syms) = match &s.host {
        Some(h) => (
            format_count(h.telemetry.total_insns),
            format_time_us(h.telemetry.virtual_time_us),
            format!("{} MHz", h.telemetry.cpu_hz / 1_000_000),
            format!("{} syms", h.symbols.len()),
        ),
        None => ("-".into(), "-".into(), "-".into(), "-".into()),
    };

    let project_card = col()
        .w_full()
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(section_title(ctx.t("工程与固件", "PROJECT & FIRMWARE"), p))
                .child(
                    row()
                        .gap(6.0)
                        .child(secondary_btn(
                            "btn-run-pass",
                            ctx.t("跑至 PASS", "Run to PASS"),
                            false,
                            p,
                            |s: &mut AppState| s.run_demo(),
                        ))
                        .child(secondary_btn(
                            "btn-load-project",
                            ctx.t("打开上次工程", "Load Last"),
                            false,
                            p,
                            |s: &mut AppState, tx: &mut Tx| {
                                s.load_last_project();
                                tx.wake_after(std::time::Duration::from_millis(120));
                            },
                        ))
                        .child(primary_btn(
                            "btn-save-project",
                            ctx.t("保存工程", "Save Project"),
                            p,
                            |s: &mut AppState, tx: &mut Tx| {
                                s.save_project();
                                tx.wake_after(std::time::Duration::from_millis(120));
                            },
                        )),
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
                        .fill(p.elevated)
                        .border(1.0, p.border)
                        .center_y()
                        .child(
                            text_input(&s.fw_path_input, mono(10.5, 400.0).lh(18.0))
                                .key("fw-path-input")
                                .label("Firmware path")
                                .single_line()
                                .grow(1.0)
                                .color(p.text)
                                .placeholder(
                                    ctx.t(
                                        "拖放 .elf/.bin 到窗口或输入路径...",
                                        "Drop .elf/.bin or enter path...",
                                    ),
                                    p.text_muted,
                                )
                                .on_edit(|s: &mut AppState| &mut s.fw_path_input)
                                .on_submit(|s: &mut AppState, _| s.load_firmware_from_input()),
                        ),
                )
                .child(secondary_btn(
                    "btn-load-fw",
                    ctx.t("加载固件", "Load"),
                    false,
                    p,
                    |s: &mut AppState, tx: &mut Tx| {
                        s.load_firmware_from_input();
                        tx.wake_after(std::time::Duration::from_millis(120));
                    },
                )),
        )
        .child(
            row()
                .w_full()
                .gap(16.0)
                .child(stat_inline(ctx.t("指令数", "INSNS"), &insns, p))
                .child(stat_inline(ctx.t("虚拟时间", "VTIME"), &vtime, p))
                .child(stat_inline(ctx.t("主频", "CLK"), &clk, p))
                .child(stat_inline(ctx.t("符号", "SYMS"), &syms, p)),
        );

    let board_panel = match &s.host {
        Some(h) => card(
            p,
            ctx.t("板载外设面板", "BOARD PANEL"),
            render_board_canvas(&h.board, s, ctx, false),
        ),
        None => card(p, ctx.t("板载外设面板", "BOARD PANEL"), col()),
    };

    let is_gdb_tab = s.console_tab == ConsoleTab::Gdb;
    let uart_text = s
        .host
        .as_ref()
        .map(|h| h.telemetry.uart_text.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or(ctx.t("(等待 UART 输出...)", "(waiting for UART TX...)"))
        .to_string();
    let gdb_text = {
        let raw = s.gdb.logs_text();
        if raw.is_empty() {
            ctx.t("(暂无 GDB 调试日志...)", "(no GDB logs yet...)")
                .to_string()
        } else {
            raw
        }
    };

    let console_body_text = if is_gdb_tab { gdb_text } else { uart_text };
    let console_text_color = if is_gdb_tab {
        p.text_dim
    } else {
        p.terminal_text
    };

    let input_bar = if is_gdb_tab {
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
                    .fill(p.elevated)
                    .border(1.0, p.border)
                    .center_y()
                    .child(
                        text_input(&s.gdb_cmd_input, mono(11.0, 400.0).lh(18.0))
                            .key("gdb-cmd-input")
                            .label("GDB command input")
                            .single_line()
                            .grow(1.0)
                            .color(p.text)
                            .placeholder(
                                ctx.t(
                                    "输入 GDB 命令 (help / info reg / b 0x... / c / si / x 0x...)...",
                                    "GDB cmd (help / info reg / b 0x... / c / si / x 0x...)...",
                                ),
                                p.text_muted,
                            )
                            .on_edit(|s: &mut AppState| &mut s.gdb_cmd_input)
                            .on_submit(|s: &mut AppState, tx: &mut Tx| s.send_gdb_command(tx)),
                    ),
            )
            .child(primary_btn(
                "btn-gdb-send",
                ctx.t("执行", "Run"),
                p,
                |s: &mut AppState, tx: &mut Tx| s.send_gdb_command(tx),
            ))
    } else {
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
                    .fill(p.elevated)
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
                                ctx.t("输入命令回车发送...", "Type command & press Enter..."),
                                p.text_muted,
                            )
                            .on_edit(|s: &mut AppState| &mut s.uart_input)
                            .on_submit(|s: &mut AppState, _| s.send_uart_input()),
                    ),
            )
            .child(primary_btn(
                "btn-uart-send",
                ctx.t("发送", "Send"),
                p,
                |s: &mut AppState| {
                    s.send_uart_input();
                },
            ))
    };

    let uart_card = col()
        .w_full()
        .grow(1.0)
        .min_h(110.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    row()
                        .center_y()
                        .gap(6.0)
                        .child(small_btn(
                            "console-tab-uart",
                            ctx.t("串口 UART", "UART"),
                            !is_gdb_tab,
                            false,
                            p,
                            |s: &mut AppState| s.console_tab = ConsoleTab::Uart,
                        ))
                        .child(small_btn(
                            "console-tab-gdb",
                            ctx.t("GDB 日志", "GDB Log"),
                            is_gdb_tab,
                            false,
                            p,
                            |s: &mut AppState| s.console_tab = ConsoleTab::Gdb,
                        )),
                )
                .child(small_btn(
                    "btn-clear-uart",
                    ctx.t("清空", "Clear"),
                    false,
                    false,
                    p,
                    |s: &mut AppState| match s.console_tab {
                        ConsoleTab::Uart => {
                            if let Some(h) = &mut s.host {
                                h.clear_uart();
                            }
                        }
                        ConsoleTab::Gdb => s.gdb.clear_logs(),
                    },
                )),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(6.0)
                .fill(p.terminal)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(
                    text(&console_body_text)
                        .font(mono(11.0, 400.0))
                        .color(console_text_color)
                        .wrap(),
                ),
        )
        .child(input_bar);

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(project_card)
        .child(board_panel)
        .child(uart_card)
}

fn stat_inline(label: &str, value: &str, p: &theme::Palette) -> El {
    row()
        .gap(5.0)
        .center_y()
        .child(text(label).font(mono(9.5, 600.0)).color(p.text_muted))
        .child(text(value).font(mono(11.0, 700.0)).color(p.text))
}
