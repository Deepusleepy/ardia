use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::scale::px;
use ardia_engine::Rect;
use ardia_state::omnibox::url::display_url;
use ardia_state::tabs::Tab;
use ardia_state::{TabId, WindowId};
use gpui::{
    AnyElement, App, Bounds, FontWeight, IntoElement, NativeView, ParentElement, Pixels,
    SharedString, Styled, Window, canvas, div, prelude::*, relative,
};

use crate::look::Palette;
use crate::primitives::controls::spinner;
use crate::primitives::favicon::render_favicon;
use crate::window::chrome::{Chrome, tab_title};

#[derive(Clone, Default)]
pub(crate) struct PageSlots(Rc<RefCell<Vec<(TabId, Rect)>>>);

impl PageSlots {
    pub(crate) fn collect(
        host: &Arc<dyn crate::UiHost>,
        id: &WindowId,
        window: &Window,
        cx: &mut App,
    ) -> Option<Self> {
        if !host.tracks_page_slots() {
            return None;
        }
        let slots = Self::default();
        let frames = slots.clone();
        let host = Arc::clone(host);
        let id = id.clone();
        window.defer(cx, move |_, _| host.page_slots(id, frames.0.take()));
        Some(slots)
    }

    pub(crate) fn measure(&self, tab: &TabId) -> impl IntoElement {
        let slots = self.clone();
        let tab = tab.clone();
        canvas(
            move |bounds, window, _| {
                let bounds = bounds.intersect(&window.content_mask().bounds);
                if let Some(frame) = device_frame(bounds, window.scale_factor()) {
                    slots.0.borrow_mut().push((tab, frame));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }
}

fn device_frame(bounds: Bounds<Pixels>, scale: f32) -> Option<Rect> {
    let snap = |edge: Pixels| {
        let scaled = f32::from(edge) * scale;
        f64::from((scaled.abs() - 0.5).ceil().copysign(scaled))
    };
    let left = snap(bounds.left());
    let top = snap(bounds.top());
    let frame = Rect::new(
        left,
        top,
        snap(bounds.right()) - left,
        snap(bounds.bottom()) - top,
    );
    (frame.is_valid() && frame.width > 0.0 && frame.height > 0.0).then_some(frame)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotCorners {
    pub top: f32,
    pub bottom: f32,
}

impl SlotCorners {
    pub fn native(&self) -> gpui::Corners<gpui::Pixels> {
        gpui::Corners {
            top_left: px(self.top),
            top_right: px(self.top),
            bottom_right: px(self.bottom),
            bottom_left: px(self.bottom),
        }
    }
}

pub fn placeholder(c: &Chrome, tab: &Tab, corners: SlotCorners) -> AnyElement {
    let p: &Palette = c.p;
    let url = SharedString::from(display_url(&tab.url));
    let loading = tab.live.loading;
    div()
        .id(SharedString::from(format!("web-placeholder:{}", tab.id)))
        .debug_selector(|| "web-placeholder".into())
        .size_full()
        .relative()
        .rounded_t(px(corners.top))
        .rounded_b(px(corners.bottom))
        .bg(p.card)
        .overflow_hidden()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .when(loading, |this| {
            this.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h(px(2.))
                    .w(relative(tab.live.progress.clamp(0.05, 1.0)))
                    .bg(p.accent),
            )
        })
        .child(render_favicon(&c.favicon(tab), 32., p))
        .child(
            div()
                .max_w(px(520.))
                .px(px(24.))
                .text_size(px(crate::primitives::tokens::type_size::title()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .truncate()
                .child(tab_title(tab)),
        )
        .child(
            div()
                .max_w(px(520.))
                .px(px(24.))
                .text_size(px(crate::primitives::tokens::type_size::small()))
                .text_color(p.text_tertiary)
                .truncate()
                .child(url),
        )
        .when(loading, |this| this.child(spinner(14., p.text_secondary)))
        .into_any_element()
}

pub fn docked_corners(
    shape: gpui::Corners<gpui::Pixels>,
    rect: ardia_engine::Rect,
    container: [f32; 2],
) -> gpui::Corners<gpui::Pixels> {
    let zero = gpui::px(0.0);
    let width = f64::from(container[0].max(0.0).trunc());
    let height = f64::from(container[1].max(0.0).trunc());
    let left = rect.x <= 0.5;
    let top = rect.y <= 0.5;
    let right = rect.x + rect.width >= width - 0.5;
    let bottom = rect.y + rect.height >= height - 0.5;
    gpui::Corners {
        top_left: if left && top { shape.top_left } else { zero },
        top_right: if right && top { shape.top_right } else { zero },
        bottom_right: if right && bottom {
            shape.bottom_right
        } else {
            zero
        },
        bottom_left: if left && bottom {
            shape.bottom_left
        } else {
            zero
        },
    }
}

pub const DOCKED_DEVTOOLS_SHARE: f32 = 0.38;

pub fn page_area(
    size: (f32, f32),
    layout: Option<ardia_engine::DevToolsLayout>,
) -> (f32, f32, f32, f32) {
    match layout.filter(|layout| layout.devtools.width > 0.0 && layout.devtools.height > 0.0) {
        Some(layout) => (
            layout.page.x as f32,
            layout.page.y as f32,
            layout.page.width as f32,
            layout.page.height as f32,
        ),
        None => (0.0, 0.0, size.0 * (1.0 - DOCKED_DEVTOOLS_SHARE), size.1),
    }
}

pub(crate) fn web_slot(
    c: &Chrome,
    tab: &Tab,
    page: Option<NativeView>,
    devtools: Option<NativeView>,
    devtools_layout: Option<ardia_engine::DevToolsLayout>,
    corners: SlotCorners,
    slots: Option<&PageSlots>,
) -> AnyElement {
    if let Some(internal) = crate::pages::InternalPage::of(&tab.url)
        .and_then(|internal| crate::pages::internal_page(c, tab, &internal))
    {
        return div()
            .size_full()
            .rounded_t(px(corners.top))
            .rounded_b(px(corners.bottom))
            .overflow_hidden()
            .child(internal)
            .into_any_element();
    }
    let Some(page) = page else {
        let page = placeholder(c, tab, corners);
        return if let Some(slots) = slots {
            div()
                .size_full()
                .relative()
                .child(page)
                .child(slots.measure(&tab.id))
                .into_any_element()
        } else {
            page
        };
    };
    if let (Some(devtools), Some(layout)) = (&devtools, devtools_layout)
        && layout.devtools.width > 0.0
        && layout.devtools.height > 0.0
    {
        let dt = layout.devtools;
        let pg = layout.page;
        return div()
            .size_full()
            .relative()
            .rounded_t(px(corners.top))
            .rounded_b(px(corners.bottom))
            .overflow_hidden()
            .child(
                div()
                    .id(SharedString::from(format!("devtools-pane:{}", tab.id)))
                    .debug_selector(|| "devtools-pane".into())
                    .absolute()
                    .left(gpui::px(dt.x as f32))
                    .top(gpui::px(dt.y as f32))
                    .w(gpui::px(dt.width as f32))
                    .h(gpui::px(dt.height as f32))
                    .child(devtools.clone()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("page-pane:{}", tab.id)))
                    .debug_selector(|| "page-pane".into())
                    .absolute()
                    .left(gpui::px(pg.x as f32))
                    .top(gpui::px(pg.y as f32))
                    .w(gpui::px(pg.width as f32))
                    .h(gpui::px(pg.height as f32))
                    .when_some(slots, |pane, slots| pane.child(slots.measure(&tab.id)))
                    .child(page),
            )
            .into_any_element();
    }
    div()
        .size_full()
        .flex()
        .rounded_t(px(corners.top))
        .rounded_b(px(corners.bottom))
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .when_some(slots, |pane, slots| pane.child(slots.measure(&tab.id)))
                .child(page),
        )
        .when_some(devtools, |this, devtools| {
            this.child(
                div()
                    .flex_none()
                    .w(relative(DOCKED_DEVTOOLS_SHARE))
                    .h_full()
                    .border_l(px(1.))
                    .border_color(c.p.divider)
                    .child(devtools),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_slots_snap_both_edges_at_fractional_dpi() {
        let bounds = Bounds::from_corners(
            gpui::point(gpui::px(1.0), gpui::px(17.0)),
            gpui::point(gpui::px(101.5), gpui::px(250.0)),
        );
        assert_eq!(
            device_frame(bounds, 1.0),
            Some(Rect::new(1.0, 17.0, 100.0, 233.0))
        );
        assert_eq!(
            device_frame(bounds, 1.5),
            Some(Rect::new(1.0, 25.0, 151.0, 350.0))
        );
        assert_eq!(device_frame(bounds, f32::NAN), None);
    }

    #[gpui::test]
    fn desktop_page_slots_follow_sidebar_resize_split_and_visibility(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::tests::support::Browser;
        use ardia_state::Action;
        use ardia_state::model::{Orientation, TabLayout};
        let browser = Browser::open_with(cx, |host| host.enable_page_slots());
        let size = |cx: &gpui::TestAppContext, width, height| {
            gpui::VisualTestContext::from_window(browser.handle.into(), cx)
                .simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
        };
        let frames = |cx: &mut gpui::TestAppContext| {
            browser.redraw(cx);
            browser.host.measured_page_slots()
        };
        size(cx, 1150.0, 820.0);
        let visual = gpui::VisualTestContext::from_window(browser.handle.into(), cx);
        visual.simulate_scale_factor_change(1.0);
        let first = browser.active();
        let open = frames(cx);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].0, first);
        visual.simulate_scale_factor_change(2.0);
        let scaled = frames(cx);
        assert_eq!(scaled.len(), 1);
        assert_eq!(scaled[0].0, first);
        assert!((scaled[0].1.width - 2.0 * open[0].1.width).abs() <= 2.0);
        assert!((scaled[0].1.height - 2.0 * open[0].1.height).abs() <= 2.0);
        visual.simulate_scale_factor_change(1.0);
        browser.act(
            cx,
            Action::ToggleSidebar {
                window: browser.window.clone(),
            },
        );
        browser
            .handle
            .update(cx, |view, _, _| view.dock.snap(0.0))
            .unwrap();
        let closed = frames(cx);
        assert!(closed[0].1.width > open[0].1.width);
        browser.act(
            cx,
            Action::UpdateSettings {
                patch: ardia_state::settings::SettingsPatch::new().set("autoHideTabs", true),
                from_sync: false,
            },
        );
        let auto_hidden = frames(cx);
        browser.act(
            cx,
            Action::SetSidebarPeeking {
                window: browser.window.clone(),
                peeking: true,
            },
        );
        assert_eq!(frames(cx), auto_hidden);
        size(cx, 980.0, 730.0);
        let resized = frames(cx);
        assert!(resized[0].1.width < auto_hidden[0].1.width);
        assert!(resized[0].1.height < auto_hidden[0].1.height);
        browser.act(
            cx,
            Action::ToggleSidebar {
                window: browser.window.clone(),
            },
        );
        browser.act(
            cx,
            Action::SetTabLayout {
                window: Some(browser.window.clone()),
                layout: TabLayout::Top,
            },
        );
        let top = frames(cx);
        assert_ne!(top, resized);
        let second = browser.new_tab(cx, "https://second.example/");
        assert_eq!(
            frames(cx)
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>(),
            vec![second.clone()]
        );
        browser.act(
            cx,
            Action::SplitTabs {
                tabs: vec![first.clone(), second.clone()],
                orientation: Orientation::Horizontal,
            },
        );
        let horizontal = frames(cx);
        assert_eq!(horizontal.len(), 2);
        assert_ne!(horizontal[0].1.x, horizontal[1].1.x);
        browser.act(
            cx,
            Action::RemoveFromSplit {
                tab: second.clone(),
            },
        );
        browser.act(
            cx,
            Action::SplitTabs {
                tabs: vec![first, second],
                orientation: Orientation::Vertical,
            },
        );
        let vertical = frames(cx);
        assert_eq!(vertical.len(), 2);
        assert_ne!(vertical[0].1.y, vertical[1].1.y);
    }

    #[test]
    fn docked_corners_round_only_outer_edges() {
        let shape = gpui::Corners {
            top_left: gpui::px(10.0),
            top_right: gpui::px(10.0),
            bottom_right: gpui::px(12.0),
            bottom_left: gpui::px(12.0),
        };
        let z = gpui::px(0.0);
        let bottom_page = docked_corners(
            shape,
            ardia_engine::Rect {
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 400.0,
            },
            [1000.0, 700.0],
        );
        assert_eq!(bottom_page.top_left, gpui::px(10.0));
        assert_eq!(bottom_page.top_right, gpui::px(10.0));
        assert_eq!(bottom_page.bottom_left, z);
        assert_eq!(bottom_page.bottom_right, z);

        let left_page = docked_corners(
            shape,
            ardia_engine::Rect {
                x: 320.0,
                y: 0.0,
                width: 680.0,
                height: 700.0,
            },
            [1000.0, 700.0],
        );
        assert_eq!(left_page.top_left, z);
        assert_eq!(left_page.bottom_left, z);
        assert_eq!(left_page.top_right, gpui::px(10.0));
        assert_eq!(left_page.bottom_right, gpui::px(12.0));

        let right_page = docked_corners(
            shape,
            ardia_engine::Rect {
                x: 0.0,
                y: 0.0,
                width: 680.0,
                height: 700.0,
            },
            [1000.0, 700.0],
        );
        assert_eq!(right_page.top_left, gpui::px(10.0));
        assert_eq!(right_page.bottom_left, gpui::px(12.0));
        assert_eq!(right_page.top_right, z);
        assert_eq!(right_page.bottom_right, z);

        let scaled_bottom_devtools = docked_corners(
            shape,
            ardia_engine::Rect {
                x: 0.0,
                y: 400.0,
                width: 1000.0,
                height: 300.0,
            },
            [1000.9, 700.9],
        );
        assert_eq!(scaled_bottom_devtools.top_left, z);
        assert_eq!(scaled_bottom_devtools.top_right, z);
        assert_eq!(scaled_bottom_devtools.bottom_left, gpui::px(12.0));
        assert_eq!(scaled_bottom_devtools.bottom_right, gpui::px(12.0));
    }
}
