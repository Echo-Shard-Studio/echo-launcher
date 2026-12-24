//! The studio's components, from `DA/DESIGN.md`. `tokens.rs` is copied from there.
//! Text and controls are sized in rems, which follow the system's text scaling.

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::{Arc, LazyLock};

use gpui_kit::prelude::*;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use crate::tokens::*;

const TITLE_FONT: &str = "Mona Sans Expanded";
const TEXT_FONT: &str = "Mona Sans";

pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../fonts/MonaSansExpanded-ExtraBold.ttf")),
        Cow::Borrowed(include_bytes!("../fonts/MonaSans-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../fonts/MonaSans-SemiBold.ttf")),
    ]
}

/// Gives the text inputs of the interface library our colours.
pub fn init(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.foreground = rgb(TEXT).into();
    theme.muted_foreground = rgb(QUIET).into();
    theme.caret = rgb(GLINT).into();
    theme.selection = rgb(ECHO_DEEP).into();
    theme.background = rgb(DEEP).into();
}

/// The window: the logo, what goes at its right, and the content below.
pub fn screen(corner: impl IntoElement, content: impl IntoElement, window: &mut Window, cx: &App) -> Div {
    static LOGO: LazyLock<Arc<Image>> =
        LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Svg, include_bytes!("../images/Logo-OnDark.svg").to_vec())));
    window.set_rem_size(px(16. * cx.text_scale_factor()));
    div()
        .size_full()
        .relative()
        .flex()
        // The header is drawn last, over a picture that fills the window.
        .flex_col_reverse()
        .bg(rgb(DEEP))
        .text_color(rgb(TEXT))
        .font_family(TEXT_FONT)
        .text_size(rems(1.))
        .line_height(relative(1.5))
        .child(content)
        .child(
            div()
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .min_h(px(72.))
                .px(px(56.))
                .child(img(LOGO.clone()).id("logo").role(Role::Image).aria_label("Echo Shard").w(px(194.)).h(px(32.)))
                .child(corner),
        )
}

thread_local! {
    /// How far the open page is scrolled, by title, and the control last brought into view.
    static PAGE: RefCell<(SharedString, ScrollHandle, Option<ElementId>)> = RefCell::default();
}

/// Scrolls the page when the keyboard moves to a control that is out of view.
fn reveal(id: ElementId) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            PAGE.with_borrow_mut(|(_, scroll, revealed)| {
                if revealed.as_ref() == Some(&id) {
                    return;
                }
                *revealed = Some(id);
                let (view, margin) = (scroll.bounds(), px(MD_PX));
                let above = (view.top() + margin - bounds.top()).max(px(0.));
                let below = (bounds.bottom() + margin - view.bottom()).max(px(0.));
                // Controls outside the page, such as those of the header, never scroll it.
                let inside = bounds.left() >= view.left() && bounds.top() - scroll.offset().y >= view.top();
                if inside && above + below > px(0.) {
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, (offset.y + above - below).min(px(0.))));
                    window.on_next_frame(|window, _| window.refresh());
                }
            });
        },
        |_, (), _, _| (),
    )
    .absolute()
    .inset_0()
}

/// Content under a title, aligned to the left edge.
pub fn page(title: impl Into<SharedString>) -> Stateful<Div> {
    let title = title.into();
    let scroll = PAGE.with_borrow_mut(|page| {
        // Another page starts at its top.
        if page.0 != title {
            *page = (title.clone(), ScrollHandle::new(), None);
        }
        page.1.clone()
    });
    div()
        .id("page")
        .track_scroll(&scroll)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(56.))
        .pt(px(XL_PX + MD_PX))
        .pb(px(XL_PX))
        .child(heading(title, 36.).line_height(relative(1.15)).mb(px(LG_PX)))
}

/// Before and around the game: the name and what is happening, over the city.
pub fn welcome(title: impl Into<SharedString>, size: f32, content: impl IntoElement) -> Div {
    static CITY: LazyLock<Arc<Image>> =
        LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Webp, include_bytes!("../images/city.webp").to_vec())));
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_start()
        .justify_center()
        .gap(px(LG_PX))
        .px(px(56.))
        .pb(px(72.))
        // Decoration: it has no name for screen readers. It reaches up behind the header.
        .child(img(CITY.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
        .child(heading(title, size).relative().line_height(relative(1.1)))
        .child(div().relative().child(content))
}

pub fn heading(text: impl Into<SharedString>, size: f32) -> Div {
    div()
        .font_family(TITLE_FONT)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(rems(size / 16.))
        .line_height(relative(1.3))
        .child(text.into())
}

pub fn quiet(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(QUIET)).child(text.into())
}

pub fn error(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(DANGER)).child(text.into())
}

/// A question and its two answers, in place of the screen that raised it.
pub fn dialog(question: impl Into<SharedString>, content: impl IntoElement, cancel: impl IntoElement, action: impl IntoElement) -> Div {
    let question = question.into();
    div().flex_1().flex().items_center().justify_center().px(px(56.)).pb(px(72.)).child(
        div()
            .id("dialog")
            .role(Role::Dialog)
            .aria_label(question.clone())
            .relative()
            .w(rems(30.))
            .p(px(LG_PX))
            .child(cut_by(CUT_LG_PX, SCULK, None))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(LG_PX))
                    .child(div().text_size(rems(1.25)).line_height(relative(1.3)).font_weight(FontWeight::SEMIBOLD).child(question))
                    .child(content)
                    .child(div().flex().justify_end().gap(px(MD_PX)).child(cancel).child(action)),
            ),
    )
}

/// A name, its detail, and one action. Rows after the first have a divider.
pub fn row(index: usize, name: impl IntoElement, detail: impl Into<SharedString>, action: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(MD_PX))
        .min_h(px(64.))
        .when(index > 0, |row| row.border_t(px(UNIT_PX)).border_color(rgb(EDGE)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap(px(12.))
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(quiet(detail).flex_none()),
        )
        .child(action)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    /// Bone. At most one per screen.
    Primary,
    /// Destroys something.
    Danger,
    Secondary,
    Disabled,
}

impl Look {
    pub fn primary_if(primary: bool) -> Self {
        if primary { Self::Primary } else { Self::Secondary }
    }
}

pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    const GROUP: &str = "button";
    let (id, label) = (id.into(), label.into());
    let (focus, focused) = focus(&id, window, cx);
    let focused = focused && look != Look::Disabled;
    let reveal_id = id.clone();
    let (color, hover, text, outline, lip) = match look {
        Look::Primary => (BONE, BONE_HOVER, DEEP, BONE, Some(BONE_LIP)),
        Look::Danger => (DANGER, DANGER_HOVER, DEEP, DANGER, Some(DANGER_LIP)),
        // Edge itself is too dark to be seen as an outline.
        Look::Secondary => (EDGE, EDGE_HOVER, TEXT, RIM, None),
        Look::Disabled => (SCULK, SCULK, QUIET, SCULK, None),
    };
    let face = div()
        .relative()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .px(px(MD_PX))
        .child(cut(color, Some((GROUP, hover))))
        .child(div().relative().child(label.clone()));
    div()
        .id(id)
        .group(GROUP)
        .role(Role::Button)
        .aria_label(label)
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .h(rems(CONTROL_PX / 16.))
        .text_color(rgb(text))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(relative(1.25))
        .whitespace_nowrap()
        .when(look != Look::Disabled, |button| button.track_focus(&focus).cursor_pointer())
        // The focus outline has the shape and colour of the button, one unit away.
        .when(focused, |button| {
            button.child(reveal(reveal_id)).child(cut(outline, None).inset(px(-2. * UNIT_PX))).child(cut(DEEP, None).inset(px(-UNIT_PX)))
        })
        .when_some(lip, |button, lip| {
            // Pressing pushes the face down onto its lip.
            button.pb(px(LIP_PX)).active(|style| style.pt(px(LIP_PX)).pb_0()).child(cut(lip, None).top(px(LIP_PX)))
        })
        .child(face)
}

/// Text that opens something.
pub fn link(id: impl Into<ElementId>, label: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let (id, label) = (id.into(), label.into());
    let (focus, focused) = focus(&id, window, cx);
    let reveal_id = id.clone();
    div()
        .id(id)
        .role(Role::Link)
        .aria_label(label.clone())
        .relative()
        .track_focus(&focus)
        .cursor_pointer()
        .hover(|style| style.underline())
        // Rows clip what sticks out, so the outline is a line under the text.
        .when(focused, |link| link.child(reveal(reveal_id)).underline().text_decoration_color(rgb(RIM)).text_decoration_2())
        .child(div().truncate().child(label))
}

/// Acts at once: there is nothing to confirm.
pub fn switch(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let id = id.into();
    let (focus, focused) = focus(&id, window, cx);
    let reveal_id = id.clone();
    div()
        .id(id)
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(on.into())
        .relative()
        .flex_none()
        .w(rems(3.))
        .h(rems(1.5))
        .track_focus(&focus)
        .cursor_pointer()
        .when(focused, |switch| switch.child(reveal(reveal_id)).child(cut(GLINT, None).inset(px(-2. * UNIT_PX))).child(cut(DEEP, None).inset(px(-UNIT_PX))))
        .child(cut(RIM, None))
        .child(cut(if on { ECHO_DEEP } else { DEEP }, None).inset(px(UNIT_PX)))
        .child(
            div()
                .absolute()
                .top(rems(0.25))
                .size(rems(1.))
                .map(|thumb| if on { thumb.right(rems(0.25)) } else { thumb.left(rems(0.25)) })
                .child(cut(if on { BONE } else { RIM }, None)),
        )
}

/// Choices of which one is current. `choose` gives the click its action.
pub fn tabs<T: Copy + PartialEq + 'static>(
    id: &str,
    tabs: impl IntoIterator<Item = (T, String)>,
    current: T,
    window: &mut Window,
    cx: &mut App,
    choose: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let tabs = tabs.into_iter().enumerate().map(|(index, (tab, label))| {
        let id = ElementId::from((SharedString::from(id.to_owned()), index));
        let (focus, focused) = focus(&id, window, cx);
        let (selected, choose, reveal_id) = (tab == current, choose.clone(), id.clone());
        div()
            .id(id)
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(selected)
            .relative()
            .py(px(SM_PX))
            .track_focus(&focus)
            .cursor_pointer()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if selected { TEXT } else { QUIET }))
            .hover(|style| style.text_color(rgb(TEXT)))
            .when(focused, |tab| tab.child(reveal(reveal_id)).child(cut(RIM, None).left(px(-4. * UNIT_PX)).right(px(-4. * UNIT_PX))).child(cut(DEEP, None).inset(px(UNIT_PX)).left(px(-3. * UNIT_PX)).right(px(-3. * UNIT_PX))))
            .when(selected, |tab| tab.child(div().absolute().left_0().right_0().bottom_0().h(px(UNIT_PX)).bg(rgb(BONE))))
            .child(div().relative().child(label))
            .on_click(move |_, window, cx| choose(tab, window, cx))
    });
    let tabs: Vec<_> = tabs.collect();
    div().id(id.to_owned()).role(Role::TabList).flex().flex_none().gap(px(LG_PX)).children(tabs)
}

/// A labelled box around a text input, which draws no box of its own.
pub fn field(label: impl Into<SharedString>, input: impl IntoElement, focused: bool) -> Div {
    let label = label.into();
    let reveal_id = ElementId::from(label.clone());
    div().child(div().font_weight(FontWeight::SEMIBOLD).mb(px(SM_PX)).child(label)).child(
        div()
            .relative()
            .when(focused, |field| field.child(reveal(reveal_id)).child(cut(GLINT, None).inset(px(-2. * UNIT_PX))).child(cut(DEEP, None).inset(px(-UNIT_PX))))
            .child(cut(RIM, None))
            .child(cut(DEEP, None).inset(px(UNIT_PX)))
            .child(div().relative().min_h(rems(CONTROL_PX / 16.)).flex().items_center().child(input)),
    )
}

/// The handle that keeps the keyboard focus of a control, and whether to show it.
fn focus(id: &ElementId, window: &mut Window, cx: &mut App) -> (FocusHandle, bool) {
    let focus = window.use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let focused = focus.is_focused(window) && window.last_input_was_keyboard();
    (focus, focused)
}

/// One character of a code. `current` is where the next one goes, or the last one.
pub fn slot(letter: Option<char>, current: bool) -> Div {
    let (outline, fill) = match (letter, current) {
        (Some(_), true) => (GLINT, ECHO_DEEP),
        (Some(_), false) => (ECHO_DEEP, ECHO_DEEP),
        (None, true) => (GLINT, SCULK),
        (None, false) => (EDGE, SCULK),
    };
    div()
        .relative()
        .flex_none()
        .w(rems(3.))
        .h(rems(3.75))
        .flex()
        .items_center()
        .justify_center()
        .child(cut(outline, None))
        .child(cut(fill, None).inset(px(UNIT_PX)))
        .children(letter.map(|letter| heading(letter.to_string(), 24.).line_height(relative(1.)).relative()))
}

/// The slots of a code, split in two halves when it has eight characters.
pub fn slots(slots: Vec<Div>) -> Div {
    let halves = slots.len() == 8;
    div()
        .flex()
        .gap(px(XS_PX))
        .children(slots.into_iter().enumerate().map(|(index, slot)| slot.when(halves && index == 4, |slot| slot.ml(px(MD_PX)))))
}

pub fn progress(name: impl Into<SharedString>, fraction: f32) -> impl IntoElement {
    let fraction = fraction.clamp(0., 1.);
    div()
        .id("progress")
        .role(Role::ProgressIndicator)
        .aria_label(name)
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .aria_numeric_value(f64::from(fraction * 100.).round())
        .h(px(XS_PX))
        .bg(rgb(EDGE))
        .child(div().h_full().w(relative(fraction)).bg(rgb(GLINT)))
}

/// Fills the parent, less one square notch at the top right and one at the bottom left.
fn cut(color: u32, hover: Option<(&'static str, u32)>) -> Div {
    cut_by(CUT_PX, color, hover)
}

fn cut_by(notch: f32, color: u32, hover: Option<(&'static str, u32)>) -> Div {
    let notch = px(notch);
    let piece = || {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bg(rgb(color))
            .when_some(hover, |piece, (group, hover)| piece.group_hover(group, |style| style.bg(rgb(hover))))
    };
    div()
        .absolute()
        .inset_0()
        .child(piece().top_0().h(notch).right(notch))
        .child(piece().top(notch).bottom(notch))
        .child(piece().bottom_0().h(notch).left(notch))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Saves a screen as `$ECHO_PICTURES/<name>.png` without opening a window. Needs a graphics driver.
    pub fn picture<V: Render>(name: &str, build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static) {
        let folder = std::path::PathBuf::from(std::env::var("ECHO_PICTURES").unwrap());
        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(gpui_kit::assets::Assets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            init(cx);
            cx.text_system().add_fonts(fonts()).unwrap();
        });
        let window = cx.open_window(size(px(1080.), px(720.)), |window, cx| cx.new(|cx| build(window, cx))).unwrap();
        cx.run_until_parked();
        // The logo is decoded in the background, then drawn.
        cx.update_window(window.into(), |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked();
        cx.capture_screenshot(window.into()).unwrap().save(folder.join(format!("{name}.png"))).unwrap();
    }
}
