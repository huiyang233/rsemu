//! Two-layer `板子` (`Board`) section:
//! - Layer 1 (`BoardList`): add/edit/debug/delete boards from `configs/boards/*.json`.
//! - Layer 2 (`BoardEditor`): Left peripheral library + Center visual board canvas + Right property panel.

use rune::{Cursor, El, ScrollSpec, col, row, spacer, text, text_input};

use crate::board::{PeripheralCategory, PeripheralKind, detect_conflicts};
use crate::components::{render_board_canvas, render_selected_properties};
use crate::view::theme::{
    UiCtx, badge, danger_btn, dropdown_select, mono, primary_btn, sans, secondary_btn,
    section_title,
};
use crate::{AppState, BoardSubPage};

pub fn board_section_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    match s.board_subpage {
        BoardSubPage::List => board_list_view(s, ctx),
        BoardSubPage::Editor => board_editor_view(s, ctx),
    }
}

fn board_list_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    let mut grid = row().w_full().gap(10.0).flex_wrap().items_start();
    for item in &s.boards {
        let name = item.config.name.clone();
        let path_edit = item.path.clone();
        let path_dbg = item.path.clone();
        let path_del = item.path.clone();
        let armed = s.confirm_delete_board.as_deref() == Some(name.as_str());

        let status_pill = if item.conflict_count == 0 {
            badge(
                &format!(
                    "{} {}",
                    item.config.peripherals.len(),
                    ctx.t("个外设", "parts")
                ),
                p.green,
                p.green_bg,
            )
        } else {
            badge(
                &format!("{} {}", item.conflict_count, ctx.t("冲突", "conflicts")),
                p.red,
                p.red_bg,
            )
        };

        let card = col()
            .key(format!("board-card-{name}"))
            .w(290.0)
            .padding(14.0)
            .radius(10.0)
            .fill(p.panel)
            .border(1.0, p.border)
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        text(&item.config.name)
                            .font(sans(13.5, 700.0))
                            .color(p.text)
                            .single_line(),
                    )
                    .child(status_pill),
            )
            .child(row().w_full().gap(6.0).center_y().child(badge(
                &item.config.soc,
                p.accent,
                p.accent_bg,
            )))
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .pt(4.0)
                    .child(primary_btn(
                        format!("board-edit-{name}"),
                        ctx.t("编辑", "Edit"),
                        p,
                        move |s: &mut AppState| s.open_board_editor(&path_edit),
                    ))
                    .child(secondary_btn(
                        format!("board-debug-{name}"),
                        ctx.t("调试", "Debug"),
                        false,
                        p,
                        move |s: &mut AppState| s.load_board_for_debug(&path_dbg),
                    ))
                    .child(spacer())
                    .child(danger_btn(
                        format!("board-del-{name}"),
                        if armed {
                            ctx.t("确认", "Sure?")
                        } else {
                            ctx.t("删除", "Delete")
                        },
                        armed,
                        p,
                        move |s: &mut AppState| s.delete_board(&name, &path_del),
                    )),
            );
        grid = grid.child(card);
    }

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(section_title(ctx.t("板子列表", "BOARDS"), p))
                .child(primary_btn(
                    "btn-new-board",
                    ctx.t("+ 新建板子", "+ New Board"),
                    p,
                    |s: &mut AppState| s.create_new_board(),
                )),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(grid),
        )
}

fn board_editor_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let Some(draft) = &s.editing_board else {
        return board_list_view(s, ctx);
    };
    let is_riscv = draft.soc.starts_with("esp32");
    let conflicts = detect_conflicts(&draft.peripherals);

    // Top bar: Back | Name | SoC Dropdown | Conflicts | Save | Save & Exit
    let soc_opts: Vec<(String, Option<String>)> = [
        "stm32f407",
        "stm32f103",
        "stm32g431cb",
        "esp32c3",
        "esp32c6",
        "esp32s3",
    ]
    .into_iter()
    .map(|x| (x.to_string(), None))
    .collect();

    let top_bar = row()
        .w_full()
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .center_y()
        .gap(8.0)
        .child(secondary_btn(
            "board-back",
            ctx.t("← 返回列表", "← Back"),
            false,
            p,
            |s: &mut AppState| s.close_board_editor(),
        ))
        .child(
            row()
                .w(170.0)
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.board_name_input, mono(11.0, 600.0).lh(18.0))
                        .key("board-name-input")
                        .label("Board Name")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .on_edit(|s: &mut AppState| &mut s.board_name_input),
                ),
        )
        .child(badge(&draft.soc, p.accent, p.accent_bg))
        .child(if conflicts.is_empty() {
            badge(ctx.t("0 冲突", "0 Conflicts"), p.green, p.green_bg)
        } else {
            badge(
                &format!("{} {}", conflicts.len(), ctx.t("冲突", "Conflicts")),
                p.red,
                p.red_bg,
            )
        })
        .child(spacer())
        .child(secondary_btn(
            "board-save",
            ctx.t("保存", "Save"),
            false,
            p,
            |s: &mut AppState| s.save_editing_board(false),
        ))
        .child(primary_btn(
            "board-save-exit",
            ctx.t("保存并返回", "Save & Exit"),
            p,
            |s: &mut AppState| s.save_editing_board(true),
        ));

    // Left Column: Categorized Peripheral Library (all 10 real peripherals)
    let mut lib_list = col().w_full().gap(8.0);
    // SoC switcher dropdown right at top of left palette
    lib_list = lib_list.child(dropdown_select(
        "editor-soc",
        ctx.t("主控芯片", "Base SoC"),
        &draft.soc,
        &soc_opts,
        s.open_dropdown.as_deref() == Some("editor-soc"),
        p,
        |s, soc| s.set_editor_soc(soc),
    ));

    for cat in PeripheralCategory::ALL {
        let cat_title = match cat {
            PeripheralCategory::Display => ctx.t("显示与灯珠", "Display"),
            PeripheralCategory::Input => ctx.t("输入控件", "Input"),
            PeripheralCategory::SensorStorage => ctx.t("传感器与存储", "Sensors & Storage"),
            PeripheralCategory::Communication => ctx.t("通信接口", "Communication"),
            PeripheralCategory::Wireless => ctx.t("无线电台", "Wireless RF"),
        };
        let mut group = col().w_full().gap(4.0).child(section_title(cat_title, p));
        for kind in PeripheralKind::ALL
            .into_iter()
            .filter(|k| k.category() == cat)
        {
            let label = ctx.t(kind.title_zh(), kind.title_en());
            group = group.child(
                row()
                    .key(format!("lib-add-{:?}", kind))
                    .w_full()
                    .h(28.0)
                    .px(9.0)
                    .center_y()
                    .justify_between()
                    .radius(6.0)
                    .cursor(Cursor::Pointer)
                    .fill(p.elevated)
                    .hover_fill(p.hover)
                    .on_press(move |s: &mut AppState| s.add_editor_peripheral(kind))
                    .child(
                        text(label)
                            .font(sans(11.5, 500.0))
                            .color(p.text)
                            .single_line(),
                    )
                    .child(text("+").font(mono(12.0, 700.0)).color(p.accent)),
            );
        }
        lib_list = lib_list.child(group);
    }

    let left_palette = col()
        .w(196.0)
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title(ctx.t("外设库", "PERIPHERALS"), p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(lib_list),
        );

    // Center Column: Visual Board Canvas (same visual cards as Debug Overview!)
    let center_canvas = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(10.0)
        .child(section_title(
            ctx.t(
                "板子画布（点击元器件配置）",
                "BOARD CANVAS (CLICK TO CONFIGURE)",
            ),
            p,
        ))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(render_board_canvas(draft, s, ctx, true)),
        );

    // Right Column: Selected Component Property Inspector (with real dropdowns!)
    let right_props = col()
        .w(246.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title(ctx.t("元器件属性", "PROPERTIES"), p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(render_selected_properties(draft, is_riscv, s, ctx)),
        );

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(top_bar)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(10.0)
                .child(left_palette)
                .child(center_canvas)
                .child(right_props),
        )
}
