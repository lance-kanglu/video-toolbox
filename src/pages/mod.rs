//! 各页面的共用排版口径：标题用 `text_base`，说明小字用 `text_xs` 加弱前景色。
//!
//! 带左侧导航的三页 (下载、转换、设置) 共用同一套骨架：导航、右栏滚动容器，以及每一节
//! 「标题 + 说明 + 内容块」的结构都从这里来。三页的区别只剩各自的节数量与内容。

pub mod convert;
pub mod download;
pub mod info;
pub mod settings;

use crate::app::AppView;
use crate::session::ProgressReceiver;
use crate::theme::Palette;
use gpui_kit::component::table::{TableDelegate, TableEvent, TableState};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use gpui_kit_skeuomorph::GradientButton;
use std::cell::RefCell;
use std::rc::Rc;

/// 左侧导航宽度；页面主体按它扣掉自己的可用宽度。
pub(crate) const NAV_WIDTH: f32 = 208.;
/// 深色导航底色：比主体区的 `#0f0f0f` 亮一档。
pub(crate) const NAV_BG_DARK: u32 = 0x191919;

/// 内容区左内边距。
pub(crate) const CONTENT_PAD_LEFT: f32 = 20.;
/// 内容区右内边距：与顶栏右侧 16px 留白等宽。
pub(crate) const CONTENT_PAD_RIGHT: f32 = 16.;
/// 内容区上下内边距：两页一致，右栏第一节标题与导航标题的上缘同高。
pub(crate) const CONTENT_PAD_Y: f32 = 16.;

/// 相邻两节之间的留白：两页共用同一口径，由 `page_body` 统一施加。
pub(crate) const SECTION_GAP: f32 = 20.;
/// 一节内部：标题、说明与各个内容块之间的留白。
pub(crate) const SECTION_ITEM_GAP: f32 = 6.;
/// 一节内部：新的一组内容的第一块留白 (与 `section` 的 6px gap 叠加后为 18px)。
pub(crate) const BLOCK_GAP_FIRST: f32 = 12.;
/// 一节内部：同组后续块，以及按钮 ↔ 表格 / 预览等强关联的留白 (叠加后为 12px)。
pub(crate) const BLOCK_GAP: f32 = 6.;
pub(crate) fn section_title(text: impl Into<SharedString>, palette: Palette) -> AnyElement {
    div()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text)
        .child(text.into())
        .into_any_element()
}

pub(crate) fn section_desc(text: impl Into<SharedString>, palette: Palette) -> AnyElement {
    div()
        .text_xs()
        .text_color(palette.muted)
        .child(text.into())
        .into_any_element()
}

/// 一节：标题 + 说明，内容块由调用方接着 `.child` 上来。
///
/// 只有标题、说明与内容块的间距是统一口径；内容块之间的具体留白由各节自己
/// 用 `mt` 决定，因为「一组路径」「一行三等分下拉菜单」「一张表格」的疏密并不相同。
pub(crate) fn section(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    palette: Palette,
) -> Div {
    v_flex()
        .w_full()
        .gap(px(SECTION_ITEM_GAP))
        .child(section_title(title, palette))
        .child(section_desc(desc, palette))
}

/// 等分列的输入列：标签在上、控件在下，列宽由外层 `flex_1` 分配。
pub(crate) fn field_column(
    label: &'static str,
    palette: Palette,
    control: impl IntoElement,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w(px(0.))
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(control)
        .into_any_element()
}

/// 右栏可用宽度：视口扣掉导航与左右内边距；导航收起时按 0 宽算。
pub(crate) fn content_width(window: &Window, nav_visible: bool) -> Pixels {
    let nav = if nav_visible { px(NAV_WIDTH) } else { px(0.) };
    window.viewport_size().width - nav - px(CONTENT_PAD_LEFT) - px(CONTENT_PAD_RIGHT)
}

/// 一行 `count` 个等分控件的宽度：可用宽度扣掉 `count - 1` 道 gap 再平分。
pub(crate) fn equal_column_width(
    window: &Window,
    nav_visible: bool,
    count: usize,
    gap: f32,
) -> Pixels {
    split_width(content_width(window, nav_visible), count, gap)
}

/// 把一段可用宽度等分为 `count` 列。
///
/// 不设「每列至少 120」这类下限：窄窗口下 3 列的下限之和会超过可用宽度，把控件
/// 裁掉。空间不够时按实际可用宽度等比收缩，只保留 1px 防止零宽。
fn split_width(available: Pixels, count: usize, gap: f32) -> Pixels {
    let gaps = px(gap * count.saturating_sub(1) as f32);
    ((available - gaps).max(px(0.)) / count.max(1) as f32).max(px(1.))
}

/// 「读快照 → 更新界面 → 等下一次进度信号」的轮询循环，下载页与转换页共用。
///
/// `tick` 返回 `false` 表示这一轮之后不再更新；`on_exit` 在循环退出 (含提前退出)
/// 后执行一次，转换页用它兜底释放会话。
pub(crate) fn spawn_progress_loop(
    cx: &mut Context<AppView>,
    mut events: ProgressReceiver,
    mut tick: impl FnMut(&mut AppView, &mut Context<AppView>) -> bool + 'static,
    on_exit: impl FnOnce(&mut AppView, &mut Context<AppView>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        loop {
            // 先读一次当前快照，再等下一次信号；启动与结束时都不会漏。
            let keep_going = this.update(cx, |this, cx| tick(this, cx)).unwrap_or(false);
            if !keep_going {
                break;
            }
            if !events.changed().await {
                break;
            }
        }
        this.update(cx, |this, cx| on_exit(this, cx)).ok();
    })
    .detach();
}

/// 一次可撤销的操作：删除单行，或整表清空。
///
/// 删除与清空的载荷两侧表格各不相同 (信息表还带排序状态)，所以用两个泛型参数。
pub(crate) enum Undo<D, C> {
    Delete(D),
    Clear(C),
}

/// 撤销栈：两处表格共用的「记一次删除 / 清空，再按后进先出恢复」。
pub(crate) struct UndoStack<D, C> {
    actions: Vec<Undo<D, C>>,
}

impl<D, C> Default for UndoStack<D, C> {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
        }
    }
}

impl<D, C> UndoStack<D, C> {
    pub(crate) fn push_delete(&mut self, payload: D) {
        self.actions.push(Undo::Delete(payload));
    }

    pub(crate) fn push_clear(&mut self, payload: C) {
        self.actions.push(Undo::Clear(payload));
    }

    pub(crate) fn pop(&mut self) -> Option<Undo<D, C>> {
        self.actions.pop()
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.actions.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.actions.clear();
    }
}

/// 一对「可用 / 禁用」按钮实体。
///
/// `GradientButton` 的禁用态只在构造时决定，所以每对按钮各建一枚禁用孪生实体，
/// 渲染时按状态挑一个；封装起来，页面不再自己管理两个字段。
pub(crate) struct ButtonPair {
    enabled: Entity<GradientButton>,
    disabled: Entity<GradientButton>,
}

impl ButtonPair {
    /// `make` 会调用两次 (可用版与禁用版)，里面不要做只能发生一次的事。
    pub(crate) fn new(
        cx: &mut Context<AppView>,
        make: impl Fn() -> GradientButton + 'static,
    ) -> Self {
        let make = Rc::new(make);
        let for_enabled = make.clone();
        let for_disabled = make;
        Self {
            enabled: cx.new(move |_| for_enabled()),
            disabled: cx.new(move |_| for_disabled().disabled(true)),
        }
    }

    pub(crate) fn show(&self, enabled: bool) -> Entity<GradientButton> {
        if enabled {
            self.enabled.clone()
        } else {
            self.disabled.clone()
        }
    }
}

/// 表格列宽的共享存储：订阅 `ColumnWidthsChanged`，刷新重建列定义时原样写回。
///
/// 订阅随表格实体存续；表格与应用同寿，不需要额外持有句柄。
pub(crate) fn track_column_widths<T: TableDelegate>(
    cx: &mut Context<AppView>,
    table: &Entity<TableState<T>>,
    widths: Rc<RefCell<Vec<Pixels>>>,
) {
    cx.subscribe(table, move |_, _, event: &TableEvent, _| {
        if let TableEvent::ColumnWidthsChanged(changed) = event {
            *widths.borrow_mut() = changed.clone();
        }
    })
    .detach();
}

/// 带导航页面的右栏状态：滚动位置与当前选中节。
///
/// 每一节都是滚动容器的直接子元素，`scroll_to_top_of_item(index)` 才能按下标定位。
#[derive(Default)]
pub(crate) struct SectionScroll {
    pub(crate) handle: ScrollHandle,
    pub(crate) selected: usize,
}

impl SectionScroll {
    /// 点导航项：记住选中项，并把右栏滚到对应一节的首部。
    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<AppView>) {
        self.selected = index;
        self.handle.scroll_to_top_of_item(index);
        cx.notify();
    }
}

/// 带导航页面的右栏：整高滚动容器，各节按顺序作为直接子元素排下去。
pub(crate) fn page_body(
    id: &'static str,
    sections: &SectionScroll,
    children: impl IntoIterator<Item = AnyElement>,
) -> AnyElement {
    v_flex()
        .id(id)
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_y_scroll()
        .track_scroll(&sections.handle)
        .pl(px(CONTENT_PAD_LEFT))
        .pr(px(CONTENT_PAD_RIGHT))
        .py(px(CONTENT_PAD_Y))
        .gap(px(SECTION_GAP))
        .children(children)
        .into_any_element()
}

/// 带导航页面的左栏描述：导航项的 id 前缀、导航标题与各条目文案。
///
/// 条目文案与右栏每一节的标题同一套说法，下标一一对应。
pub(crate) struct Nav {
    pub(crate) id: &'static str,
    pub(crate) title: &'static str,
    pub(crate) sections: &'static [&'static str],
}

impl Nav {
    pub(crate) const fn new(
        id: &'static str,
        title: &'static str,
        sections: &'static [&'static str],
    ) -> Self {
        Self {
            id,
            title,
            sections,
        }
    }
}

/// 带导航页面的左栏：标题 + 若干条目，条目下标与右栏每一节一一对应。
pub(crate) fn page_nav(
    nav: &Nav,
    selected: usize,
    palette: Palette,
    dark: bool,
    cx: &mut Context<AppView>,
    on_select: impl Fn(&mut AppView, usize, &mut Context<AppView>) + Clone + 'static,
) -> AnyElement {
    let entries = nav
        .sections
        .iter()
        .copied()
        .enumerate()
        .map(|(index, label)| {
            let on_select = on_select.clone();
            nav_entry(
                nav.id,
                index,
                label,
                palette,
                index == selected,
                cx,
                move |this, cx| on_select(this, index, cx),
            )
        })
        .collect::<Vec<_>>();
    side_nav(nav.title, palette, dark, entries)
}

/// 左侧导航外壳：标题 + 若干条目，浅色取主题灰、深色固定 `#191919`。
pub(crate) fn side_nav(
    title: &'static str,
    palette: Palette,
    dark: bool,
    entries: Vec<AnyElement>,
) -> AnyElement {
    let background: Hsla = if dark {
        rgb(NAV_BG_DARK).into()
    } else {
        palette.muted_bg
    };
    v_flex()
        .w(px(NAV_WIDTH))
        .h_full()
        .flex_shrink_0()
        .bg(background)
        .border_r_1()
        .border_color(palette.border)
        .child(
            div()
                .px(px(16.))
                .pt(px(16.))
                .pb(px(6.))
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text)
                .child(title),
        )
        .child(
            v_flex()
                .flex_1()
                .px(px(8.))
                .pb(px(10.))
                .gap(px(2.))
                .children(entries),
        )
        .into_any_element()
}

/// 导航项：32px 高、12px 横向内边距。
///
/// 未选中、悬停、按下与选中都不铺底色，只换文字颜色：未选中是
/// `muted_foreground`，其余三种状态都是 `accent_foreground`。
pub(crate) fn nav_entry(
    id_name: &'static str,
    index: usize,
    label: &'static str,
    palette: Palette,
    selected: bool,
    cx: &mut Context<AppView>,
    on_click: impl Fn(&mut AppView, &mut Context<AppView>) + 'static,
) -> AnyElement {
    let accent_foreground = palette.accent_foreground;
    div()
        .id((id_name, index))
        .h(px(32.))
        .w_full()
        .flex()
        .items_center()
        .px(px(12.))
        .text_sm()
        .cursor_pointer()
        .text_color(if selected {
            accent_foreground
        } else {
            palette.muted
        })
        .hover(move |this| this.text_color(accent_foreground))
        .active(move |this| this.text_color(accent_foreground))
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::split_width;
    use gpui_kit::px;

    #[test]
    fn narrow_windows_shrink_columns_instead_of_overflowing() {
        // 宽窗口：可用宽度扣掉两道 8px 间隙再三等分。
        let wide = split_width(px(600.), 3, 8.).as_f32();
        assert!((wide - (584. / 3.)).abs() < 0.01, "{wide}");

        // 窄窗口：每列必须小于旧下限 120，否则三列之和会撑破可用宽度。
        let narrow = split_width(px(100.), 3, 8.).as_f32();
        assert!(narrow < 120., "窄窗口不能拿下限撑破整行：{narrow}");
        assert!(narrow > 0.);

        // 极窄时仍保留 1px，避免 0 宽控件。
        assert_eq!(split_width(px(0.), 3, 8.).as_f32(), 1.);
    }
}
