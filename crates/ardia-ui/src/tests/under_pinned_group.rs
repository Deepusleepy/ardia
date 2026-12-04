use ardia_state::model::TabPin;
use ardia_state::{Action, GroupId, TabId};
use gpui::{
    Bounds, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px,
};

use super::support::{Browser, creep, release, tab_row as row, tab_row_selector as selector};
use super::usage_sharing::sharing_on;
use crate::sidebar::drag::{DropSpot, PIN_ZONE_HYSTERESIS, with_drag};

fn order(browser: &Browser) -> Vec<TabId> {
    browser
        .state()
        .window(browser.window.as_str())
        .map(|w| w.tab_ids.clone())
        .unwrap_or_default()
}

fn at(order: &[TabId], tab: &TabId) -> usize {
    order
        .iter()
        .position(|t| t == tab)
        .unwrap_or_else(|| panic!("{tab:?} is listed in {order:?}"))
}

struct World {
    browser: Browser,
    t: Vec<TabId>,
    group: GroupId,
}

impl World {
    fn new(cx: &mut TestAppContext, pinned_row_first: bool) -> World {
        let browser = Browser::open(cx);
        let t: Vec<TabId> = (0..5)
            .map(|i| browser.new_tab(cx, &format!("https://u{i}.test/")))
            .collect();
        browser.settle_rows(cx);
        if pinned_row_first {
            browser.act(
                cx,
                Action::PinTabs {
                    tabs: vec![t[0].clone()],
                    pin: Some(TabPin::Row),
                },
            );
        }
        browser.act(
            cx,
            Action::GroupTabs {
                tabs: vec![t[1].clone(), t[2].clone()],
                name: "Pinned".into(),
                pinned: true,
            },
        );
        browser.redraw(cx);
        browser.settle_rows(cx);
        let group = browser
            .state()
            .group_of(t[1].as_str())
            .expect("a pinned group")
            .id
            .clone();
        World { browser, t, group }
    }

    fn members(&self) -> Vec<TabId> {
        self.browser
            .state()
            .groups
            .get(&self.group)
            .map(|g| g.tab_ids.clone())
            .unwrap_or_default()
    }

    fn list_top(&self, cx: &mut TestAppContext, leaving: &[&TabId]) -> Pixels {
        let state = self.browser.state();
        order(&self.browser)
            .iter()
            .filter(|id| !leaving.contains(id))
            .filter(|id| state.tab(id.as_str()).is_some_and(|tab| tab.pin.is_none()))
            .filter(|id| state.group_of(id.as_str()).is_none_or(|g| !g.pinned))
            .filter_map(|id| self.browser.bounds(cx, selector(id)))
            .map(|b| b.top())
            .min()
            .expect("an unpinned row")
    }
}

fn spot(browser: &Browser) -> Option<DropSpot> {
    with_drag(browser.window.as_str(), |s| s.spot.clone())
}

fn to(visual: &mut VisualTestContext, at: Point<Pixels>) {
    visual.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    visual.run_until_parked();
}

fn press(browser: &Browser, cx: &mut TestAppContext, from: Point<Pixels>) -> VisualTestContext {
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    visual
}

fn drop_at(
    world: &World,
    cx: &mut TestAppContext,
    tab: &TabId,
    under: Point<Pixels>,
) -> Option<DropSpot> {
    let from = row(&world.browser, cx, tab).center();
    let mut visual = press(&world.browser, cx, from);
    creep(&mut visual, from, under);
    to(&mut visual, under);
    let aimed = spot(&world.browser);
    release(&mut visual, under);
    aimed
}

fn assert_pinned_row_after_group(world: &World, tab: &TabId, aimed: &Option<DropSpot>) {
    let state = world.browser.state();
    assert_eq!(
        state.group_of(tab.as_str()).map(|g| g.id.clone()),
        None,
        "out of the group, spot at release {aimed:?}"
    );
    assert_eq!(
        state.tab(tab.as_str()).and_then(|t| t.pin.clone()),
        Some(TabPin::Row),
        "a pinned row, not sent back to the tab list, spot at release {aimed:?}"
    );
    let order = order(&world.browser);
    let last = world
        .members()
        .last()
        .cloned()
        .expect("the group keeps a row");
    assert_eq!(
        at(&order, tab),
        at(&order, &last) + 1,
        "right after the group"
    );
}

#[gpui::test]
fn a_row_dragged_up_under_the_last_pinned_group_becomes_a_pinned_row_after_it(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, false);
    let (browser, t) = (&world.browser, &world.t);
    let last = row(browser, cx, &t[2]);
    let list_top = world.list_top(cx, &[]);
    let under = point(last.center().x, list_top - px(8.));
    assert!(under.y > last.bottom() + px(6.), "below the group's rows");
    let aimed = drop_at(&world, cx, &t[4], under);
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    assert_pinned_row_after_group(&world, &t[4], &aimed);
    assert_eq!(world.members(), vec![t[1].clone(), t[2].clone()]);
    browser.settle_rows(cx);
    let moved = row(browser, cx, &t[4]);
    assert!(
        moved.top() > last.bottom() && moved.bottom() < world.list_top(cx, &[&t[4]]),
        "drawn between the group and the tab list"
    );
}

#[gpui::test]
fn a_member_dragged_down_into_the_space_under_its_pinned_group_leaves_it_as_a_pinned_row(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, false);
    let (browser, t) = (&world.browser, &world.t);
    let list_top = world.list_top(cx, &[]);
    let under = point(row(browser, cx, &t[2]).center().x, list_top - px(8.));
    let aimed = drop_at(&world, cx, &t[1], under);
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    assert_pinned_row_after_group(&world, &t[1], &aimed);
    assert_eq!(world.members(), vec![t[2].clone()]);
}

fn drop_from_above(
    cx: &mut TestAppContext,
    on_last: impl FnOnce(Bounds<Pixels>) -> Pixels,
) -> (World, Option<DropSpot>) {
    let world = World::new(cx, true);
    let (browser, t) = (&world.browser, &world.t);
    assert!(
        row(browser, cx, &t[0]).bottom() <= row(browser, cx, &t[1]).top(),
        "the pinned row sits above the group"
    );
    let last = row(browser, cx, &t[2]);
    let at = point(last.center().x, on_last(last));
    let aimed = drop_at(&world, cx, &t[0], at);
    (world, aimed)
}

#[gpui::test]
fn a_pinned_row_above_the_group_let_go_over_its_last_row_still_joins_it(cx: &mut TestAppContext) {
    let (world, aimed) = drop_from_above(cx, |last| last.top() + px(3.));
    let t = &world.t;
    assert_eq!(aimed, Some(DropSpot::BeforeRow(t[2].clone())));
    assert_eq!(
        world.members(),
        vec![t[1].clone(), t[0].clone(), t[2].clone()]
    );
}

#[gpui::test]
fn a_pinned_row_above_the_group_let_go_past_its_last_row_still_lands_after_it(
    cx: &mut TestAppContext,
) {
    let (world, aimed) = drop_from_above(cx, |last| last.bottom() - px(3.));
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    assert_pinned_row_after_group(&world, &world.t[0], &aimed);
}

#[gpui::test]
fn a_one_point_jitter_at_the_boundary_under_a_pinned_group_keeps_the_slot(cx: &mut TestAppContext) {
    let world = World::new(cx, false);
    let (browser, t) = (&world.browser, &world.t);
    let last = row(browser, cx, &t[2]);
    let list_top = world.list_top(cx, &[]);
    let seam = (f32::from(last.bottom()) + f32::from(list_top) - PIN_ZONE_HYSTERESIS) / 2.0;
    let x = last.center().x;
    let y = |dy: f32| point(x, px(seam + dy));
    let from = row(browser, cx, &t[4]).center();
    let mut visual = press(browser, cx, from);
    creep(&mut visual, from, y(2.0));
    to(&mut visual, y(2.0));
    assert_eq!(spot(browser), Some(DropSpot::PinnedEnd), "under the seam");
    to(&mut visual, y(-1.0));
    let tail = Some(DropSpot::AfterRow(t[2].clone()));
    assert_eq!(spot(browser), tail, "over the seam");
    for dy in [1.0, -1.0, 1.0, 2.0, -1.0, 3.0] {
        to(&mut visual, y(dy));
        assert_eq!(spot(browser), tail, "held at {dy:+} pt from the seam");
    }
    to(&mut visual, y(6.0));
    assert_eq!(spot(browser), Some(DropSpot::PinnedEnd), "past the hold");
    for dy in [1.0, 2.0, 1.0] {
        to(&mut visual, y(dy));
        assert_eq!(
            spot(browser),
            Some(DropSpot::PinnedEnd),
            "held at {dy:+} pt from the seam"
        );
    }
    release(&mut visual, y(1.0));
    assert_pinned_row_after_group(&world, &t[4], &Some(DropSpot::PinnedEnd));
}

#[gpui::test]
fn only_a_drop_up_from_the_list_under_a_pinned_group_is_counted_as_one(cx: &mut TestAppContext) {
    let sharing = sharing_on("under-pinned-group");
    let world = World::new(cx, true);
    let (browser, t) = (&world.browser, &world.t);
    crate::press_telemetry::take_tab_presses();
    let x = row(browser, cx, &t[2]).center().x;
    let list_top = world.list_top(cx, &[]);
    drop_at(&world, cx, &t[4], point(x, list_top - px(8.)));
    browser.settle_rows(cx);
    let list_top = world.list_top(cx, &[]);
    let aimed = drop_at(&world, cx, &t[0], point(x, list_top - px(8.)));
    browser.settle_rows(cx);
    assert_eq!(
        aimed,
        Some(DropSpot::PinnedEnd),
        "the pinned row above went to the pinned end too"
    );
    let sent = crate::press_telemetry::take_tab_presses().expect("tab presses");
    assert_eq!(
        sent.get("drops_gap_under_pinned_group"),
        Some(&serde_json::json!(1))
    );
    assert_eq!(
        sent.get("drops_gap_pinned_row"),
        Some(&serde_json::json!(2))
    );
    drop(sharing);
}

fn group_of(browser: &Browser, cx: &mut TestAppContext, tabs: &[&TabId], pinned: bool) -> GroupId {
    let name = format!("G{}", browser.state().groups.len());
    browser.act(
        cx,
        Action::GroupTabs {
            tabs: tabs.iter().map(|t| (*t).clone()).collect(),
            name: name.clone(),
            pinned,
        },
    );
    browser.redraw(cx);
    browser.settle_rows(cx);
    browser
        .state()
        .groups
        .values()
        .find(|g| g.name == name)
        .map(|g| g.id.clone())
        .expect("the group")
}

fn list_edge(browser: &Browser) -> f32 {
    let profile = browser
        .state()
        .window(browser.window.as_str())
        .map(|w| w.profile_id.as_str().to_owned())
        .expect("the window's profile");
    crate::sidebar::list_motion::section_edge(
        browser.window.as_str(),
        &profile,
        crate::sidebar::list_motion::SectionEdge::ListTop,
    )
    .expect("the tab list's top")
}

fn header_of(browser: &Browser, cx: &mut TestAppContext, first: &TabId) -> Point<Pixels> {
    let head = row(browser, cx, first);
    point(head.center().x, head.top() - head.size.height / 2. - px(2.))
}

fn drag_from(
    browser: &Browser,
    cx: &mut TestAppContext,
    from: Point<Pixels>,
    under: Point<Pixels>,
) -> Option<DropSpot> {
    let settled = under + point(px(0.), px(0.5));
    let mut visual = press(browser, cx, from);
    creep(&mut visual, from, under);
    to(&mut visual, under);
    to(&mut visual, settled);
    let aimed = spot(browser);
    release(&mut visual, settled);
    browser.settle_rows(cx);
    aimed
}

#[gpui::test]
fn a_pinned_group_dragged_down_above_a_list_group_aims_as_on_main(cx: &mut TestAppContext) {
    let browser = Browser::open(cx);
    let t: Vec<TabId> = (0..6)
        .map(|i| browser.new_tab(cx, &format!("https://g{i}.test/")))
        .collect();
    browser.settle_rows(cx);
    let pinned = group_of(&browser, cx, &[&t[0], &t[1]], true);
    let listed = group_of(&browser, cx, &[&t[2], &t[3]], false);
    let header = header_of(&browser, cx, &t[0]);
    let into_list = point(header.x, row(&browser, cx, &t[4]).center().y);
    let under = point(header.x, px(list_edge(&browser) - 3.0));
    let mut visual = press(&browser, cx, header);
    creep(&mut visual, header, into_list);
    creep(&mut visual, into_list, under);
    to(&mut visual, under);
    let aimed = spot(&browser);
    release(&mut visual, under);
    browser.settle_rows(cx);
    let state = browser.state();
    assert_eq!(
        aimed,
        Some(DropSpot::AfterRow(t[2].clone())),
        "the same slot as main"
    );
    assert!(!state.groups[&pinned].pinned, "it leaves the pinned rows");
    assert_eq!(state.groups[&pinned].parent_id, Some(listed));
}

#[gpui::test]
fn a_pinned_row_from_above_let_go_inside_the_old_tail_lands_after_the_group(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true);
    let (browser, t) = (&world.browser, &world.t);
    let last = row(browser, cx, &t[2]);
    let from = row(browser, cx, &t[0]).center();
    let under = point(last.left() - px(6.), last.bottom() - px(14.));
    let mut visual = press(browser, cx, from);
    creep(&mut visual, from, under);
    to(&mut visual, under);
    for dy in [0.5, 1.0, 0.5, 1.0] {
        to(&mut visual, under + point(px(0.), px(dy)));
        if dy > 0.5 {
            assert_eq!(
                spot(browser),
                Some(DropSpot::PinnedEnd),
                "steady at +{dy} pt"
            );
        }
    }
    let aimed = spot(browser);
    release(&mut visual, under + point(px(0.), px(1.0)));
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    assert_pinned_row_after_group(&world, &t[0], &aimed);
}

#[gpui::test]
fn a_list_group_dragged_up_under_the_last_pinned_group_lands_pinned_after_it(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, false);
    let (browser, t) = (&world.browser, &world.t);
    let listed = group_of(browser, cx, &[&t[3], &t[4]], false);
    let header = header_of(browser, cx, &t[3]);
    let under = point(header.x, px(list_edge(browser) - 8.0));
    let aimed = drag_from(browser, cx, header, under);
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    let state = browser.state();
    assert!(state.groups[&listed].pinned, "it joins the pinned rows");
    assert_eq!(state.groups[&listed].parent_id, None, "as its own group");
    let order = order(browser);
    assert!(
        at(&order, &t[3]) > at(&order, &t[2]),
        "after the pinned group"
    );
}

fn let_the_room_open(browser: &Browser, cx: &mut TestAppContext) {
    let frame = std::time::Duration::from_millis(16);
    for _ in 0..90 {
        if crate::sidebar::motion_clock::stepped() {
            crate::sidebar::motion_clock::advance(frame);
        } else {
            std::thread::sleep(frame);
        }
        browser
            .handle
            .update(cx, |_, window, _| window.refresh())
            .expect("open");
    }
}

#[gpui::test]
fn the_pinned_end_gap_opens_above_a_trailing_live_folder_where_the_tab_lands(
    cx: &mut TestAppContext,
) {
    use crate::sidebar::live_folders::rows::fixtures::{folder, pr};
    use crate::sidebar::live_folders::rows::{FetchState, FolderData, FolderKind, Section, Status};
    use crate::sidebar::live_folders::{LiveFeed, publish};
    let browser = Browser::open(cx);
    let t: Vec<TabId> = (0..3)
        .map(|i| browser.new_tab(cx, &format!("https://u{i}.test/")))
        .collect();
    browser.act(
        cx,
        Action::PinTabs {
            tabs: vec![t[0].clone()],
            pin: Some(TabPin::Row),
        },
    );
    let mut live = folder(FolderKind::PullRequests);
    live.profile_id = browser
        .state()
        .window(browser.window.as_str())
        .expect("window")
        .profile_id
        .clone();
    let data = FolderData {
        items: vec![
            pr("1", Section::Authored, None),
            pr("2", Section::Authored, None),
        ],
        status: Some(Status {
            state: FetchState::Idle,
            last_fetch: Some(0),
            error: None,
        }),
        ..FolderData::default()
    };
    publish(LiveFeed {
        folders: vec![(live, data)],
    });
    browser.redraw(cx);
    browser.settle_rows(cx);
    let header = |cx: &mut TestAppContext| {
        browser
            .bounds(cx, "live-folder-header")
            .expect("the Live Folder is drawn")
    };
    let resting = header(cx);
    let pinned = row(&browser, cx, &t[0]);
    let list_top = order(&browser)
        .iter()
        .filter(|id| *id != &t[0])
        .filter_map(|id| browser.bounds(cx, selector(id)))
        .map(|b| b.top())
        .min()
        .expect("an unpinned row");
    let under = point(pinned.center().x, list_top - px(8.));
    let from = row(&browser, cx, &t[2]).center();
    let mut visual = press(&browser, cx, from);
    creep(&mut visual, from, under);
    to(&mut visual, under);
    let aimed = spot(&browser);
    let_the_room_open(&browser, cx);
    let opened = header(cx);
    release(&mut visual, under);
    browser.settle_rows(cx);
    let landed = header(cx);
    let moved = row(&browser, cx, &t[2]);
    publish(LiveFeed::default());
    assert_eq!(aimed, Some(DropSpot::PinnedEnd));
    assert!(
        resting.top() > pinned.bottom(),
        "the Live Folder trails the pinned row"
    );
    assert!(
        moved.bottom() <= landed.top(),
        "the tab lands above the Live Folder"
    );
    assert!(
        opened.top() > resting.top(),
        "the gap opens above the Live Folder, pushing it down"
    );
    assert!(
        (f32::from(opened.top()) - f32::from(landed.top())).abs() <= 1.0,
        "the Live Folder stays put when the drop lands: {opened:?} while dragging, {landed:?} after"
    );
}
