use ardia_state::Action;
use ardia_state::settings::SettingsPatch;
use gpui::{Bounds, Modifiers, Pixels, TestAppContext, VisualTestContext, px};

use super::support::Browser;
use crate::host::PendingUpdate;
use crate::mock::HostCall;

const LAYOUTS: &[&str] = &["sidebar", "top"];
const SIDEBARS: &[&str] = &["docked", "floating", "hidden"];
const ADDRESS_BARS: &[&str] = &["toolbar", "sidebar"];

fn ready() -> Option<PendingUpdate> {
    Some(PendingUpdate {
        version: "0.2.51 Nightly 2".into(),
        downloaded: true,
    })
}

fn settings(browser: &Browser, cx: &mut TestAppContext, patch: SettingsPatch) {
    browser.act(
        cx,
        Action::UpdateSettings {
            patch,
            from_sync: false,
        },
    );
}

fn with_download(browser: &Browser, cx: &mut TestAppContext) {
    browser.act(
        cx,
        Action::UpsertDownload {
            download: Box::new(ardia_state::downloads::Download {
                id: ardia_state::DownloadId::new("d-1"),
                url: "https://example.com/file.zip".into(),
                filename: "file.zip".into(),
                path: "/tmp/file.zip".into(),
                state: ardia_state::downloads::DownloadState::Finished,
                paused: false,
                dangerous: None,
                received: 10.0,
                total: 10.0,
                speed: 0.0,
                mime_type: "application/zip".into(),
                profile: None,
                off_the_record: None,
                staging: None,
                start_time: None,
                file: None,
                extra: Default::default(),
            }),
        },
    );
}

fn tabs_hidden(browser: &Browser) -> bool {
    !browser.state().sidebar_shown(browser.window.as_str())
}

fn window_size(browser: &Browser, cx: &mut TestAppContext) -> gpui::Size<Pixels> {
    browser
        .handle
        .update(cx, |_, window, _| window.viewport_size())
        .expect("open")
}

fn inside(button: Bounds<Pixels>, size: gpui::Size<Pixels>) -> bool {
    button.origin.x >= px(0.0)
        && button.origin.y >= px(0.0)
        && button.origin.x + button.size.width <= size.width
        && button.origin.y + button.size.height <= size.height
}

fn overlaps(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let shared = a.intersect(&b);
    shared.size.width > px(0.5) && shared.size.height > px(0.5)
}

fn edge_hover(browser: &Browser, cx: &mut TestAppContext, over: bool) {
    browser
        .handle
        .update(cx, |view, window, cx| {
            view.handle(crate::msg::Msg::EdgeHover(over), window, cx)
        })
        .expect("open");
    cx.run_until_parked();
}

fn reveal(browser: &Browser, cx: &mut TestAppContext) {
    for over in [true, false, true] {
        edge_hover(browser, cx, over);
    }
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_mouse_move(gpui::point(px(400.0), px(300.0)), None, Modifiers::none());
    visual.simulate_mouse_move(gpui::point(px(400.0), px(1.0)), None, Modifiers::none());
    visual.run_until_parked();
    browser.redraw(cx);
}

fn settled(browser: &Browser, cx: &mut TestAppContext) -> Option<Bounds<Pixels>> {
    let frame = std::time::Duration::from_millis(16);
    let mut last = None;
    for _ in 0..90 {
        crate::sidebar::motion_clock::advance(frame);
        std::thread::sleep(frame);
        cx.executor().advance_clock(frame);
        browser.redraw(cx);
        let now = browser.bounds(cx, "update-button");
        if now.is_some() && now == last {
            return now;
        }
        last = now;
    }
    last
}

fn conceal(browser: &Browser, cx: &mut TestAppContext) {
    edge_hover(browser, cx, false);
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_mouse_move(gpui::point(px(400.0), px(300.0)), None, Modifiers::none());
    visual.run_until_parked();
}

fn chrome_hidden(browser: &Browser, cx: &mut TestAppContext) -> bool {
    tabs_hidden(browser) && browser.bounds(cx, "toolbar").is_none()
}

fn check(browser: &Browser, cx: &mut TestAppContext, label: &str) {
    browser.redraw(cx);
    browser.settle_rows(cx);
    let at_rest = browser.bounds(cx, "update-button");
    let button = match at_rest {
        Some(button) => button,
        None => {
            assert!(
                chrome_hidden(browser, cx),
                "{label}: the Update button is missing although tabs or a toolbar are shown"
            );
            reveal(browser, cx);
            let shown = settled(browser, cx);
            conceal(browser, cx);
            shown.unwrap_or_else(|| {
                panic!("{label}: with every bar hidden, revealing the tabs shows the Update button")
            })
        }
    };
    let size = window_size(browser, cx);
    assert!(
        inside(button, size),
        "{label}: {button:?} leaves the window {size:?}"
    );
    assert!(
        (f32::from(button.size.height) - crate::sidebar::update_button::HEIGHT).abs() < 0.5,
        "{label}: {button:?} isn't a full-height pill"
    );
    assert!(
        button.size.width >= button.size.height - px(0.5),
        "{label}: {button:?} is too narrow for its label"
    );
    if let Some(downloads) = browser.bounds(cx, "downloads-button") {
        assert!(
            !overlaps(button, downloads),
            "{label}: the Update button {button:?} covers downloads {downloads:?}"
        );
    }
}

#[gpui::test]
fn the_update_button_shows_only_while_an_update_waits(cx: &mut TestAppContext) {
    let browser = Browser::open(cx);
    browser.redraw(cx);
    assert!(browser.bounds(cx, "update-button").is_none());
    browser.host.set_pending_update(ready());
    browser.redraw(cx);
    assert!(browser.bounds(cx, "update-button").is_some());
    browser.click(cx, "update-button");
    assert!(browser.host.calls().contains(&HostCall::InstallUpdate));
    browser.host.set_pending_update(None);
    browser.redraw(cx);
    assert!(browser.bounds(cx, "update-button").is_none());
}

#[gpui::test]
fn the_update_button_fits_every_layout(cx: &mut TestAppContext) {
    let browser = Browser::open(cx);
    browser.host.set_pending_update(ready());
    for downloads in [false, true] {
        if downloads {
            with_download(&browser, cx);
        }
        for layout in LAYOUTS {
            for sidebar in SIDEBARS {
                for minimal in [false, true] {
                    for address in ADDRESS_BARS {
                        for theme in ["light", "dark"] {
                            settings(
                                &browser,
                                cx,
                                SettingsPatch::new()
                                    .set("tabLayout", *layout)
                                    .set("autoHideTabs", *sidebar == "floating")
                                    .set("minimalismMode", minimal)
                                    .set("addressBar", *address)
                                    .set("appearance", theme),
                            );
                            browser.redraw(cx);
                            if (*sidebar == "hidden") != tabs_hidden(&browser) {
                                browser.keys(cx, "cmd-s");
                            }
                            check(
                                &browser,
                                cx,
                                &format!(
                                    "layout={layout} sidebar={sidebar} minimalism={minimal} address={address} theme={theme} downloads={downloads}"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

#[gpui::test]
fn the_update_button_stays_in_a_narrow_window(cx: &mut TestAppContext) {
    let browser = Browser::open(cx);
    browser.host.set_pending_update(ready());
    with_download(&browser, cx);
    for layout in LAYOUTS {
        settings(&browser, cx, SettingsPatch::new().set("tabLayout", *layout));
        for width in [520.0, 760.0] {
            VisualTestContext::from_window(browser.handle.into(), cx)
                .simulate_resize(gpui::size(px(width), px(560.0)));
            check(&browser, cx, &format!("layout={layout} width={width}"));
        }
    }
}

#[gpui::test]
fn the_update_button_shares_a_narrow_sidebar_with_downloads(cx: &mut TestAppContext) {
    let browser = Browser::open(cx);
    browser.host.set_pending_update(ready());
    with_download(&browser, cx);
    for n in 2..=13 {
        browser.act(
            cx,
            Action::CreateProfile {
                name: format!("Profile {n}"),
                color: None,
                icon: None,
            },
        );
    }
    for address in ADDRESS_BARS {
        for width in [160.0, 190.0, 240.0] {
            settings(
                &browser,
                cx,
                SettingsPatch::new()
                    .set("sidebarWidth", width)
                    .set("addressBar", *address),
            );
            let label = format!("sidebar width={width} address={address}");
            check(&browser, cx, &label);
            let button = browser.bounds(cx, "update-button").expect("shown");
            let sidebar = browser
                .bounds(cx, "sidebar")
                .expect("the sidebar is docked");
            assert!(
                button.origin.x >= sidebar.origin.x
                    && button.origin.x + button.size.width <= sidebar.origin.x + sidebar.size.width,
                "{label}: {button:?} leaves the sidebar {sidebar:?}"
            );
            for id in browser.state().profile_order.iter() {
                let dot = browser
                    .bounds(cx, Box::leak(format!("profile-dot:{id}").into_boxed_str()))
                    .expect("every profile shows its dot");
                assert!(
                    !overlaps(dot, button)
                        && dot.origin.x + dot.size.width
                            <= sidebar.origin.x + sidebar.size.width + px(0.5),
                    "{label}: the dot {dot:?} runs under {button:?} or out of {sidebar:?}"
                );
            }
        }
    }
}
