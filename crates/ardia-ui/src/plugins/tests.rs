use std::sync::Arc;

use ardia_state::WindowId;
use gpui::{AppContext as _, ParentElement as _, Styled as _, TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use super::model::{
    Anchor, PanelContent, PluginHost, PluginNode, PluginPopover, QuickPickItem, QuickPickOptions,
    QuickPickRequest, SidePanelCard, SidePanelState, SurfaceKind, SurfaceMount, ToolbarEntry,
};
use super::nodes::check_plugin_node;
use super::quick_pick::QuickPickView;
use super::surface::{PluginSurfaceView, SurfaceSpec};
use crate::host::UiHost;
use crate::look::Look;
use crate::mock::MockUiHost;

#[derive(Clone, Debug, PartialEq)]
enum Call {
    Mount(String),
    Unmount(String),
    Fire(String, Vec<Value>),
    Open(String),
    Pick(u64, Option<Vec<String>>),
    Consent(u64, bool),
}

#[derive(Default)]
struct FakePlugins {
    tree: Mutex<Option<PluginNode>>,
    calls: Mutex<Vec<Call>>,
    pick: Mutex<Option<QuickPickRequest>>,
    panel: Mutex<SidePanelState>,
    toolbar: Mutex<Vec<ToolbarEntry>>,
    popover: Mutex<Option<PluginPopover>>,
    command: Mutex<Option<super::model::CommandView>>,
    consent: Mutex<Option<super::model::ConsentRequest>>,
}

impl FakePlugins {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().clone()
    }
}

impl PluginHost for FakePlugins {
    fn window_eligible(&self, _: &WindowId) -> bool {
        true
    }

    fn surface_tree(&self, _: &str, _: &str) -> Option<PluginNode> {
        self.tree.lock().clone()
    }

    fn mount_surface(&self, mount: SurfaceMount) {
        self.calls.lock().push(Call::Mount(mount.view));
    }

    fn unmount_surface(&self, _: &str, instance: &str, _: &WindowId) {
        self.calls.lock().push(Call::Unmount(instance.to_owned()));
    }

    fn fire(
        &self,
        _: &str,
        _: &str,
        _: &WindowId,
        handler: &str,
        args: Vec<Value>,
        _: bool,
    ) -> bool {
        self.calls.lock().push(Call::Fire(handler.to_owned(), args));
        true
    }

    fn open_url(&self, _: &WindowId, url: &str) {
        self.calls.lock().push(Call::Open(url.to_owned()));
    }

    fn resolve_quick_pick(&self, id: u64, picked: Option<Vec<String>>) {
        self.calls.lock().push(Call::Pick(id, picked));
        *self.pick.lock() = None;
    }

    fn quick_pick(&self) -> Option<QuickPickRequest> {
        self.pick.lock().clone()
    }

    fn side_panel(&self, _: &WindowId) -> SidePanelState {
        self.panel.lock().clone()
    }

    fn toolbar_items(&self) -> Vec<ToolbarEntry> {
        self.toolbar.lock().clone()
    }

    fn answer_consent(&self, _: super::model::ConsentOwner, id: u64, confirm: bool) -> bool {
        self.calls.lock().push(Call::Consent(id, confirm));
        *self.consent.lock() = None;
        true
    }
    fn command_view(&self, _: &WindowId) -> Option<super::model::CommandView> {
        self.command.lock().clone()
    }
    fn close_command_view(&self, _: &WindowId) {
        *self.command.lock() = None;
    }
    fn consent(&self) -> Option<super::model::ConsentRequest> {
        self.consent.lock().clone()
    }

    fn popover(&self, _: &WindowId) -> Option<PluginPopover> {
        self.popover.lock().clone()
    }

    fn close_popover(&self, _: &WindowId) {
        *self.popover.lock() = None;
    }

    fn run_toolbar_item(&self, _: &WindowId, plugin: &str, item: &str, anchor: Anchor) {
        let mut open = self.popover.lock();
        if open
            .as_ref()
            .is_some_and(|p| p.plugin == plugin && p.item == item)
        {
            *open = None;
        } else {
            *open = Some(PluginPopover {
                plugin: plugin.into(),
                item: item.into(),
                view: "pop".into(),
                anchor,
            });
        }
    }
}

fn palette() -> crate::look::Palette {
    let state = crate::mock::fresh_state();
    Look::new(&state, "w", gpui::WindowAppearance::Light).p
}

fn open_surface(
    cx: &mut TestAppContext,
    tree: Value,
) -> (
    Arc<FakePlugins>,
    gpui::Entity<PluginSurfaceView>,
    VisualTestContext,
) {
    cx.update(crate::bind_global_keybindings);
    let fake = Arc::new(FakePlugins::default());
    *fake.tree.lock() = Some(check_plugin_node(&tree).expect("a valid tree"));
    let host = MockUiHost::fresh();
    let shared: Arc<dyn UiHost> = host;
    let plugins: Arc<dyn PluginHost> = fake.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        PluginSurfaceView::new(
            shared,
            plugins,
            SurfaceSpec {
                plugin: "notes".into(),
                view: "main".into(),
                kind: SurfaceKind::Command,
                window: WindowId::new("w"),
                context: Map::new(),
            },
            palette(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let visual = cx.clone();
    (fake, view, visual)
}

#[gpui::test]
fn surfaces_mount_render_and_run_actions_and_shortcuts(cx: &mut TestAppContext) {
    let (fake, view, mut cx) = open_surface(
        cx,
        json!({
            "type": "Detail",
            "props": {
                "markdown": "# Hi",
                "actions": {"type": "ActionPanel", "children": [
                    {"type": "Action", "props": {"title": "Open", "url": "https://a.test/", "shortcut": "cmd+shift+o"}},
                    {"type": "Action", "props": {"title": "Copy", "copy": "text", "onAction": {"__handler": "h1"}}}
                ]}
            },
            "children": [{"type": "Button", "props": {"title": "Go", "onPress": {"__handler": "h2"}}}]
        }),
    );
    assert_eq!(fake.calls()[0], Call::Mount("main".into()));
    let ran = view.update(&mut cx, |view, _| {
        assert!(view.has_shortcuts());
        view.run_action(None)
    });
    assert!(!ran);
    let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_keystrokes("cmd-shift-o");
    assert!(fake.calls().contains(&Call::Open("https://a.test/".into())));
    let copy = check_plugin_node(
        &json!({"type": "Action", "props": {"copy": "text", "onAction": {"__handler": "h1"}}}),
    )
    .unwrap();
    view.update(&mut cx, |view, _| {
        assert!(view.run_action(Some(&copy)));
        assert_eq!(view.copied().as_deref(), Some("text"));
    });
    let calls = fake.calls();
    assert!(calls.contains(&Call::Fire("h1".into(), Vec::new())));
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(
        fake.calls()
            .iter()
            .any(|c| matches!(c, Call::Unmount(id) if id.starts_with("main#")))
    );
}

#[gpui::test]
fn an_action_run_by_its_shortcut_is_counted(cx: &mut TestAppContext) {
    let _scope = ardia_telemetry::scope::isolated();
    let dir = std::env::temp_dir().join(format!(
        "ardia-ui-plugin-action-shortcuts-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        dir.join("telemetry.json"),
        json!({"version": 2, "sharing": true, "installId": "11111111-2222-4333-8444-555555555559", "decidedAt": 1, "askDoneAt": 1, "epoch": "plugin-action-shortcuts"}).to_string(),
    )
    .expect("doc");
    let _ = ardia_telemetry::client::start(ardia_telemetry::Config {
        data_dir: dir.clone(),
        info: ardia_telemetry::AppInfo {
            isolated: true,
            ..ardia_telemetry::AppInfo::default()
        },
        url: None,
        poster: None,
        continuing: true,
        launch_props: Map::new(),
    });
    let on = ardia_telemetry::consent_now();
    assert!(on.is_some(), "sharing is on for this test");
    let (fake, view, mut cx) = open_surface(
        cx,
        json!({
            "type": "Detail",
            "props": {
                "markdown": "# Hi",
                "actions": {"type": "ActionPanel", "children": [
                    {"type": "Action", "props": {"title": "Open", "url": "https://a.test/", "shortcut": "cmd+shift+o"}}
                ]}
            }
        }),
    );
    let _ = ardia_telemetry::counts::take(on.as_ref());
    let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_keystrokes("cmd-shift-o");
    assert!(fake.calls().contains(&Call::Open("https://a.test/".into())));
    let counted = ardia_telemetry::counts::take(on.as_ref());
    assert_eq!(counted.get("plugin_action_shortcuts"), Some(&json!(1)));
    cx.update(|window, _| window.remove_window());
    ardia_telemetry::client::stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn forms_submit_their_values(cx: &mut TestAppContext) {
    let (fake, view, mut cx) = open_surface(
        cx,
        json!({
            "type": "Form",
            "props": {"onSubmit": {"__handler": "submit"}},
            "children": [
                {"type": "TextField", "props": {"id": "name", "defaultValue": "Ann"}},
                {"type": "Toggle", "props": {"id": "on"}}
            ]
        }),
    );
    view.update(&mut cx, |view, _| view.submit("root"));
    assert!(fake.calls().contains(&Call::Fire(
        "submit".into(),
        vec![json!({"name": "Ann", "on": false})]
    )));
}

#[gpui::test]
fn quick_pick_resolves_on_enter_and_escape(cx: &mut TestAppContext) {
    cx.update(crate::bind_global_keybindings);
    let fake = Arc::new(FakePlugins::default());
    let plugins: Arc<dyn PluginHost> = fake.clone();
    let request = QuickPickRequest {
        id: 3,
        plugin: "notes".into(),
        plugin_title: None,
        window: WindowId::new("w"),
        items: vec![
            QuickPickItem {
                id: "a".into(),
                title: "Alpha".into(),
                subtitle: None,
                icon: None,
                badge: None,
                keywords: Vec::new(),
                picked: false,
            },
            QuickPickItem {
                id: "b".into(),
                title: "Beta".into(),
                subtitle: None,
                icon: Some("star".into()),
                badge: Some("new".into()),
                keywords: Vec::new(),
                picked: false,
            },
        ],
        options: QuickPickOptions::default(),
    };
    let (_, cx) = cx
        .add_window_view(|window, cx| QuickPickView::new(plugins, request, palette(), window, cx));
    cx.simulate_keystrokes("down enter");
    assert_eq!(fake.calls(), vec![Call::Pick(3, Some(vec!["b".into()]))]);
    cx.simulate_keystrokes("escape");
    assert_eq!(fake.calls().len(), 1);
}

#[gpui::test]
fn no_plugin_host_means_no_layer(cx: &mut TestAppContext) {
    let host = MockUiHost::fresh();
    let shared: Arc<dyn UiHost> = host.clone();
    let window = cx.add_empty_window();
    let layer = window.update(|window, cx| {
        super::plugin_layer(
            &shared,
            &WindowId::new("w"),
            super::LayerFrame::default(),
            palette(),
            window,
            cx,
        )
        .is_some()
    });
    assert!(!layer);
    let fake: Arc<dyn PluginHost> = Arc::new(FakePlugins::default());
    host.set_plugins(Some(fake));
    let _ = cx.new(|_| ());
}

#[gpui::test]
fn the_window_layer_shows_quick_picks_and_side_panels_from_the_host(cx: &mut TestAppContext) {
    let browser = crate::tests::support::Browser::open(cx);
    assert!(browser.bounds(cx, "plugin-layer").is_none());
    let card_before = browser.bounds(cx, "plugin-side-panel");
    assert!(card_before.is_none());
    let fake = Arc::new(FakePlugins::default());
    *fake.pick.lock() = Some(QuickPickRequest {
        id: 9,
        plugin: "notes".into(),
        plugin_title: Some("Notes".into()),
        window: browser.window.clone(),
        items: vec![QuickPickItem {
            id: "a".into(),
            title: "Alpha".into(),
            subtitle: None,
            icon: None,
            badge: None,
            keywords: Vec::new(),
            picked: false,
        }],
        options: QuickPickOptions::default(),
    });
    *fake.panel.lock() = SidePanelState {
        shown: Some(SidePanelCard {
            plugin: "notes".into(),
            panel: "main".into(),
            generation: 1,
            title: "Notes".into(),
            icon: "star".into(),
            content: PanelContent::Missing,
        }),
        retained: Vec::new(),
    };
    let plugins: Arc<dyn PluginHost> = fake.clone();
    browser.host.set_plugins(Some(plugins));
    browser.redraw(cx);
    assert!(browser.bounds(cx, "plugin-quick-pick").is_some());
    std::thread::sleep(std::time::Duration::from_millis(200));
    browser.redraw(cx);
    let panel = browser
        .bounds(cx, "plugin-side-panel")
        .expect("the side panel");
    assert!(f32::from(panel.size.width) > 300.0);
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        fake.calls()
            .contains(&Call::Pick(9, Some(vec!["a".into()])))
    );
    browser.redraw(cx);
    assert!(browser.bounds(cx, "plugin-quick-pick").is_none());
}

#[gpui::test]
fn cancelling_an_install_press_does_not_steal_consent_keyboard_focus(cx: &mut TestAppContext) {
    use super::consent::ConsentView;
    use super::model::{ConsentOwner, ConsentRequest, ConsentVerb};

    cx.update(crate::bind_global_keybindings);
    let fake = Arc::new(FakePlugins::default());
    let plugins: Arc<dyn PluginHost> = fake.clone();
    let request = ConsentRequest {
        id: 1,
        name: "probe".into(),
        hash: "h".into(),
        owner: ConsentOwner::Settings,
        title: None,
        icon: None,
        description: None,
        verb: ConsentVerb::Install,
        changed: false,
        lines: Vec::new(),
    };
    let (_, cx) =
        cx.add_window_view(|window, cx| ConsentView::new(plugins, request, palette(), window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("tab tab");
    cx.run_until_parked();
    let install = cx.debug_bounds("plugin-consent-confirm").expect("Install");
    let out = gpui::point(install.left(), install.top() - gpui::px(20.0));
    cx.simulate_mouse_down(
        install.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(out, Some(gpui::MouseButton::Left), gpui::Modifiers::none());
    cx.simulate_mouse_up(out, gpui::MouseButton::Left, gpui::Modifiers::none());
    assert!(fake.calls().is_empty());
    cx.simulate_keystrokes("tab space");
    cx.run_until_parked();
    assert_eq!(fake.calls(), vec![Call::Consent(1, false)]);
}

#[gpui::test]
fn escape_closes_the_plugin_command_sheet_while_it_has_the_keyboard(cx: &mut TestAppContext) {
    let browser = crate::tests::support::Browser::open(cx);
    let fake = Arc::new(FakePlugins::default());
    *fake.tree.lock() = Some(
        check_plugin_node(&json!({"type": "Detail", "props": {"markdown": "# Hi"}}))
            .expect("a valid tree"),
    );
    *fake.command.lock() = Some(super::model::CommandView {
        plugin: "notes".into(),
        view: "main".into(),
        title: "Notes".into(),
        icon: String::new(),
        command: "open".into(),
    });
    let plugins: Arc<dyn PluginHost> = fake.clone();
    browser.host.set_plugins(Some(plugins));
    browser.redraw(cx);
    assert!(browser.bounds(cx, "plugin-command-sheet").is_some());
    browser.keys(cx, "escape");
    assert!(
        fake.command.lock().is_none(),
        "Escape closes the command sheet"
    );
}

#[gpui::test]
fn escape_cancels_plugin_consent_in_the_browser_window(cx: &mut TestAppContext) {
    use super::model::{ConsentOwner, ConsentRequest, ConsentVerb};

    let browser = crate::tests::support::Browser::open(cx);
    let fake = Arc::new(FakePlugins::default());
    *fake.consent.lock() = Some(ConsentRequest {
        id: 4,
        name: "probe".into(),
        hash: "h".into(),
        owner: ConsentOwner::Window,
        title: None,
        icon: None,
        description: None,
        verb: ConsentVerb::Install,
        changed: false,
        lines: Vec::new(),
    });
    let plugins: Arc<dyn PluginHost> = fake.clone();
    browser.host.set_plugins(Some(plugins));
    browser.redraw(cx);
    assert!(browser.bounds(cx, "plugin-consent").is_some());
    browser.keys(cx, "tab");
    browser.keys(cx, "escape");
    assert_eq!(
        fake.calls(),
        vec![Call::Consent(4, false)],
        "Escape answers Cancel"
    );
}

#[gpui::test]
fn long_consent_lines_wrap_inside_the_sheet(cx: &mut TestAppContext) {
    use super::consent::ConsentView;
    use super::model::{ConsentLine, ConsentOwner, ConsentRequest, ConsentVerb};
    cx.update(crate::bind_global_keybindings);
    let plugins: Arc<dyn PluginHost> = Arc::new(FakePlugins::default());
    let long = "While control is on in Settings, any program you run can fully control Ardia: every tab and page, your signed-in sites and their cookies, and uploads and downloads of any file on this Mac. ".repeat(3);
    let request = ConsentRequest {
        id: 1,
        name: "cli".into(),
        hash: "h".into(),
        owner: ConsentOwner::Settings,
        title: Some("Command Line".into()),
        icon: None,
        description: None,
        verb: ConsentVerb::Install,
        changed: false,
        lines: vec![
            ConsentLine {
                icon: "hand.raised".into(),
                text: long.trim_end().to_owned(),
            },
            ConsentLine {
                icon: "terminal.fill".into(),
                text: "Adds ardia to your PATH".into(),
            },
        ],
    };
    let (_, cx) =
        cx.add_window_view(|window, cx| ConsentView::new(plugins, request, palette(), window, cx));
    cx.run_until_parked();
    let column = cx
        .debug_bounds("plugin-consent-lines")
        .expect("lines shown");
    let first = cx
        .debug_bounds("plugin-consent-line-0")
        .expect("a long line");
    let second = cx
        .debug_bounds("plugin-consent-line-1")
        .expect("a short line");
    assert!(
        first.right() <= column.right() + gpui::px(0.5),
        "{first:?} runs past {column:?}"
    );
    assert!(
        first.size.height >= second.size.height * 3.0,
        "{first:?} didn't wrap; one line is {second:?}"
    );
    assert!(second.top() >= first.bottom());
}

#[gpui::test]
fn a_tall_consent_sheet_fits_the_window_and_scrolls_its_lines(cx: &mut TestAppContext) {
    use super::consent::ConsentView;
    use super::model::{ConsentLine, ConsentOwner, ConsentRequest, ConsentVerb};
    cx.update(crate::bind_global_keybindings);
    let plugins: Arc<dyn PluginHost> = Arc::new(FakePlugins::default());
    let request = ConsentRequest {
        id: 1,
        name: "probe".into(),
        hash: "h".into(),
        owner: ConsentOwner::Settings,
        title: Some("Probe".into()),
        icon: None,
        description: Some("Exercises every public plugin extension point.".into()),
        verb: ConsentVerb::TurnOn,
        changed: false,
        lines: (0..40)
            .map(|n| ConsentLine {
                icon: "puzzlepiece".into(),
                text: format!("Contribution number {n} that the plugin adds to Ardia"),
            })
            .collect(),
    };
    struct Frame(gpui::Entity<ConsentView>);
    impl gpui::Render for Frame {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div().size_full().relative().child(self.0.clone())
        }
    }
    let (_, cx) = cx.add_window_view(|window, cx| {
        Frame(cx.new(|cx| ConsentView::new(plugins, request, palette(), window, cx)))
    });
    let height = 640.0;
    cx.simulate_resize(gpui::size(gpui::px(900.0), gpui::px(height)));
    cx.run_until_parked();
    let sheet = cx.debug_bounds("plugin-consent").expect("the sheet shows");
    let lines = cx
        .debug_bounds("plugin-consent-lines")
        .expect("lines shown");
    assert!(
        sheet.top() >= gpui::px(0.0) && sheet.bottom() <= gpui::px(height),
        "{sheet:?} runs off a {height} pt window"
    );
    assert!(
        sheet.size.height <= gpui::px(height * super::tokens::dialog::SHEET_MAX_HEIGHT + 0.5),
        "{sheet:?} is taller than the old sheet's 90%"
    );
    assert!(
        lines.bottom() + gpui::px(super::tokens::dialog::ACTIONS_TOP + 20.0) <= sheet.bottom(),
        "the buttons have no room under {lines:?} in {sheet:?}"
    );
}

#[gpui::test]
fn the_toolbar_popover_toggles_closes_on_escape_and_follows_its_button(cx: &mut TestAppContext) {
    use crate::tests::support::CLICK_REACH;
    let browser = crate::tests::support::Browser::open(cx);
    let fake = Arc::new(FakePlugins::default());
    *fake.toolbar.lock() = vec![ToolbarEntry {
        key: "notes:status".into(),
        plugin: "notes".into(),
        id: "status".into(),
        title: "Notes".into(),
        icon: Some("star".into()),
        tooltip: None,
        state: Default::default(),
    }];
    let plugins: Arc<dyn PluginHost> = fake.clone();
    browser.host.set_plugins(Some(plugins));
    browser.redraw(cx);
    let button = |cx: &mut TestAppContext| {
        let items = browser
            .bounds(cx, "plugin-toolbar-items")
            .expect("the plugin's toolbar button");
        let side = items.size.height;
        gpui::Bounds::new(items.origin, gpui::size(side, side))
    };
    let click = |cx: &mut TestAppContext, at: gpui::Point<gpui::Pixels>| {
        cx.executor().advance_clock(CLICK_REACH);
        let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
        visual.simulate_click(at, gpui::Modifiers::none());
        visual.run_until_parked();
        browser.redraw(cx);
    };
    let settled_popover = |cx: &mut TestAppContext| {
        for _ in 0..30 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            browser.redraw(cx);
        }
        browser.bounds(cx, "plugin-toolbar-popover")
    };
    let first = button(cx);
    click(cx, first.center());
    assert!(
        fake.popover.lock().is_some(),
        "the button opens its popover"
    );
    let shown = settled_popover(cx).expect("the popover shows");
    assert!(
        (shown.right() - first.right()).abs() < gpui::px(1.0),
        "{shown:?} doesn't hang under {first:?}"
    );

    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    let size = visual.update(|window, _| window.viewport_size());
    visual.simulate_resize(gpui::size(size.width - gpui::px(160.0), size.height));
    visual.run_until_parked();
    browser.redraw(cx);
    let moved = button(cx);
    assert!(
        moved.left() < first.left() - gpui::px(100.0),
        "{moved:?} didn't move"
    );
    let followed = settled_popover(cx).expect("the popover stays open");
    assert!(
        (followed.right() - moved.right()).abs() < gpui::px(1.0),
        "{followed:?} stayed put while its button moved to {moved:?}"
    );

    click(cx, moved.center());
    assert!(
        fake.popover.lock().is_none(),
        "pressing the button again closes its popover"
    );

    click(cx, moved.center());
    assert!(fake.popover.lock().is_some());
    browser.keys(cx, "escape");
    assert!(fake.popover.lock().is_none(), "Escape closes the popover");

    click(cx, moved.center());
    assert!(fake.popover.lock().is_some());
    click(
        cx,
        gpui::point(
            moved.left() - gpui::px(200.0),
            moved.bottom() + gpui::px(200.0),
        ),
    );
    assert!(
        fake.popover.lock().is_none(),
        "a click outside closes the popover"
    );
}

fn themed_hud_glyph(color: &str) -> Option<ardia_theme::theme_file::ThemeRoles> {
    ardia_theme::theme_file::parse_theme_file(
        "t.json",
        &format!(
            r##"{{"dark":{{"hudCloseGlyph":"{color}"}},"light":{{"hudCloseGlyph":"{color}"}}}}"##
        ),
    )
    .roles
}

#[gpui::test]
fn open_plugin_dialogs_and_settings_take_a_new_palette(cx: &mut TestAppContext) {
    use super::overlays::{LayerFrame, PluginLayer};
    cx.update(crate::bind_global_keybindings);
    let fake = Arc::new(FakePlugins::default());
    *fake.pick.lock() = Some(QuickPickRequest {
        id: 3,
        plugin: "notes".into(),
        plugin_title: Some("Notes".into()),
        window: WindowId::new("w"),
        items: Vec::new(),
        options: QuickPickOptions::default(),
    });
    let host = MockUiHost::fresh();
    let plugins: Arc<dyn PluginHost> = fake;
    host.set_plugins(Some(plugins));
    let shared: Arc<dyn UiHost> = host;
    let (layer, cx) = cx.add_window_view(|window, cx| {
        PluginLayer::new(shared.clone(), WindowId::new("w"), palette(), window, cx)
    });
    cx.run_until_parked();
    let before = palette();
    assert_eq!(
        layer.read_with(cx, |layer, cx| layer.dialog_palettes(cx)),
        vec![before]
    );
    let themed = ardia_theme::theme_file::base_theme_here(themed_hud_glyph("#123456"));
    let after = palette();
    drop(themed);
    assert_ne!(before, after);
    layer.update(cx, |layer, cx| {
        layer.set_frame(LayerFrame::default(), after, cx)
    });
    assert_eq!(
        layer.read_with(cx, |layer, cx| layer.dialog_palettes(cx)),
        vec![after],
        "an open quick pick kept its old palette"
    );
}

#[gpui::test]
fn the_settings_window_restyles_when_the_theme_changes(cx: &mut TestAppContext) {
    cx.update(crate::bind_global_keybindings);
    let host = MockUiHost::fresh();
    let shared: Arc<dyn UiHost> = host.clone();
    let settings = cx
        .update(|cx| crate::open_settings_window(shared, cx))
        .expect("settings open")
        .downcast::<crate::settings::SettingsWindowView>()
        .expect("a settings window");
    cx.run_until_parked();
    let glyph = |cx: &mut TestAppContext| {
        settings
            .read_with(cx, |view, _| view.look.p.hud_close_glyph)
            .expect("open")
    };
    let before = glyph(cx);
    let themed = ardia_theme::theme_file::base_theme_here(themed_hud_glyph("#654321"));
    host.host_signal()
        .expect("a signal")
        .emit(crate::host_data::HostTopics::PLUGINS);
    cx.run_until_parked();
    let after = glyph(cx);
    drop(themed);
    assert_ne!(before, after, "Settings kept its old palette");
}
