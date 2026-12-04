use ardia_state::actions::{Action, NewTab};
use ardia_state::commands::Command;
use ardia_state::model::{TabLayout, TabPin};
use ardia_state::settings::SettingsPatch;
use ardia_state::splits::{PaneDirection, SplitSide};
use ardia_state::windows::{
    CommandBarPlacementState, CommandBarState, NewTabTarget, Popover, WindowKind,
};
use ardia_state::{BrowserState, EntryId, ProfileId, TabId, WindowId};
use ardia_ui::pages::PageKind;
use ardia_ui::{PageCommand, UiHost, UtilityWindowKind};
use serde_json::Value;

use crate::coordinator::{AppCoordinator, ShellEffect};

pub const IDC_VIEW_SOURCE: i32 = 35002;
pub const IDC_PRINT: i32 = 35003;
pub const IDC_SAVE_PAGE: i32 = 35004;
pub const IDC_EMAIL_PAGE_LOCATION: i32 = 35006;
pub const IDC_BASIC_PRINT: i32 = 35007;
pub const IDC_TASK_MANAGER: i32 = 40006;
pub const IDC_CARET_BROWSING_TOGGLE: i32 = 40260;

pub const RELEASE_NOTES_URL: &str = "https://ardia.dev/release-notes";
pub const REPORT_PROBLEM_URL: &str = "https://github.com/ardia-browser/ardia/issues/new";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Ran,
    ForUi,
}

pub const RECENTLY_CLOSED_SHOWN: usize = 10;

pub fn closed_window_title(tabs: usize) -> String {
    match tabs {
        0 => "Window (Pinned Tabs)".to_owned(),
        1 => "Window (1 Tab)".to_owned(),
        count => format!("Window ({count} Tabs)"),
    }
}

pub(crate) fn newest_closed_window_in<'a>(
    state: &'a ardia_state::BrowserState,
    window: Option<&WindowId>,
) -> Option<&'a EntryId> {
    let listed = closed_profile_filter(state, window);
    state
        .closed
        .windows
        .iter()
        .rev()
        .find(|closed| listed(closed.window.profile_id.as_ref(), None))
        .map(|closed| &closed.id)
}

fn closed_profile_filter<'a>(
    state: &'a BrowserState,
    window: Option<&WindowId>,
) -> impl Fn(Option<&ProfileId>, Option<&WindowId>) -> bool + 'a {
    let target = window.and_then(|id| state.window(id.as_str()));
    let every_profile =
        target.is_none_or(|w| w.kind == WindowKind::Incognito || w.profile_id.is_incognito());
    move |profile, closed_in| {
        !profile.is_some_and(ProfileId::is_incognito)
            && (every_profile
                || target.is_some_and(|w| state.lists_closed_in(w, profile, closed_in)))
    }
}

pub fn recently_closed_in(
    state: &BrowserState,
    window: Option<&WindowId>,
) -> Vec<(EntryId, String)> {
    let listed = closed_profile_filter(state, window);
    let mut entries: Vec<(ardia_state::Millis, EntryId, String)> = Vec::new();
    for closed in state.closed.tabs.iter() {
        let profile = &closed.tab.profile_id;
        if !listed(Some(profile), Some(&closed.window_id)) {
            continue;
        }
        let title = if closed.tab.title.is_empty() {
            let mut shown = ardia_state::tabs::Tab::new(
                TabId::new(closed.id.as_str()),
                closed.window_id.clone(),
                profile.clone(),
                &closed.tab.url,
                0,
            );
            shown.custom_title = closed.tab.custom_title.clone();
            shown.label()
        } else {
            closed.tab.title.clone()
        };
        entries.push((closed.closed_at, closed.id.clone(), title));
    }
    for closed in state.closed.windows.iter() {
        let profile = closed.window.profile_id.as_ref();
        if !listed(profile, None) {
            continue;
        }
        entries.push((
            closed.closed_at,
            closed.id.clone(),
            closed_window_title(closed.tabs.len()),
        ));
    }
    entries.sort_by_key(|(at, _, _)| std::cmp::Reverse(*at));
    entries
        .into_iter()
        .take(RECENTLY_CLOSED_SHOWN)
        .map(|(_, id, title)| (id, title))
        .collect()
}

pub const RECENTLY_CLOSED_GROUPS_SHOWN: usize = 10;

fn tabs_word(count: usize) -> String {
    if count == 1 {
        "1 Tab".to_owned()
    } else {
        format!("{count} Tabs")
    }
}

pub fn recently_closed_groups_in(
    state: &BrowserState,
    window: Option<&WindowId>,
) -> Vec<(EntryId, String)> {
    let target = window.and_then(|id| state.window(id.as_str()));
    let every_profile = target.is_none_or(|w| w.kind == WindowKind::Incognito);
    let mut groups: Vec<_> = state
        .closed
        .groups
        .iter()
        .filter(|closed| {
            every_profile || target.is_some_and(|w| state.lists_closed_group_in(w, closed))
        })
        .collect();
    groups.sort_by_key(|closed| std::cmp::Reverse(closed.closed_at));
    groups
        .into_iter()
        .take(RECENTLY_CLOSED_GROUPS_SHOWN)
        .map(|closed| {
            (
                closed.id.clone(),
                format!("{} ({})", closed.group.name, tabs_word(closed.tabs.len())),
            )
        })
        .collect()
}

pub fn focused_window(state: &BrowserState) -> Option<WindowId> {
    state
        .focus_order
        .iter()
        .chain(state.window_order.iter().rev())
        .find(|id| state.window(id.as_str()).is_some_and(|w| w.kind.has_tabs()))
        .cloned()
}

fn profile_neighbor(state: &BrowserState, current: &ProfileId, step: isize) -> Option<ProfileId> {
    let order = &state.profile_order;
    let at = order.iter().position(|p| p == current)? as isize;
    let len = order.len() as isize;
    (len > 1).then(|| order[(at + step).rem_euclid(len) as usize].clone())
}

impl AppCoordinator {
    pub fn focused_window(&self) -> Option<WindowId> {
        focused_window(&self.store().snapshot())
    }

    pub fn active_tab(&self) -> Option<TabId> {
        let state = self.store().snapshot();
        let window = focused_window(&state)?;
        state.active_tab(window.as_str()).map(|t| t.id.clone())
    }

    fn chrome_command(
        &self,
        window: Option<WindowId>,
        command: i32,
    ) -> Result<CommandOutcome, String> {
        let state = self.store().snapshot();
        let window = window.ok_or("there's no window")?;
        let profile = state
            .window(window.as_str())
            .map(|w| w.profile_id.clone())
            .ok_or("there's no window")?;
        let (Some(engine), Some(engine_window), Some(engine_profile)) = (
            self.engine(),
            self.engine_window(&window),
            self.engine_profile(&profile),
        ) else {
            return Err("the page isn't open in the engine".into());
        };
        engine
            .execute_chrome_command(engine_window, command, engine_profile)
            .map_err(|e| e.to_string())
            .map(|_| CommandOutcome::Ran)
    }

    fn toggle_setting(&self, key: &str) -> Result<CommandOutcome, String> {
        let current = self
            .store()
            .snapshot()
            .settings
            .get(key)
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        self.dispatch_action(Action::UpdateSettings {
            patch: SettingsPatch::new().set(key, !current),
            from_sync: false,
        })
        .map(|_| CommandOutcome::Ran)
        .map_err(|e| e.to_string())
    }

    fn choose_setting(&self, key: &str, arg: Option<&str>) -> Result<CommandOutcome, String> {
        let value = arg.ok_or_else(|| format!("{key} needs a choice"))?;
        self.dispatch_action(Action::UpdateSettings {
            patch: SettingsPatch::new().set(key, Value::from(value)),
            from_sync: false,
        })
        .map(|_| CommandOutcome::Ran)
        .map_err(|e| e.to_string())
    }

    pub(crate) fn for_ui(
        &self,
        window: Option<WindowId>,
        command: &str,
        arg: Option<&str>,
    ) -> Result<CommandOutcome, String> {
        let window = window.ok_or("there's no window to show it in")?;
        let name = match arg {
            Some(arg) => format!("command:{command}:{arg}"),
            None => format!("command:{command}"),
        };
        self.dispatch_quietly(Action::SetPopover {
            window,
            popover: Some(Popover::Custom(name)),
        });
        Ok(CommandOutcome::ForUi)
    }

    fn toggle_popover(&self, window: WindowId, popover: Popover) -> Result<CommandOutcome, String> {
        let shown = self
            .store()
            .snapshot()
            .window(window.as_str())
            .and_then(|w| w.chrome.popover.clone());
        let next = (shown.as_ref() != Some(&popover)).then_some(popover);
        self.dispatch_quietly(Action::SetPopover {
            window,
            popover: next,
        });
        Ok(CommandOutcome::Ran)
    }

    pub fn copy_text(&self, text: String) {
        self.effect(ShellEffect::Copy(text));
    }

    pub fn diagnostics(&self) -> String {
        let state = self.store().snapshot();
        format!(
            "Ardia {}\nengine: {:?}\nwindows: {}\ntabs: {}\nprofiles: {}\n{}",
            crate::cli::current_app_version(),
            self.backend(),
            state.windows.len(),
            state.tabs.len(),
            state.profiles.len(),
            self.bridge.lock().media.webkit_faults.line()
        )
    }

    fn dismiss_command_bar_to_close(&self, window: WindowId) {
        ardia_telemetry::counts::count("close_tab_menu_dismissed_command_bar");
        if self.gpui_window(&window).is_some() {
            self.effect(ShellEffect::RunCommand {
                window,
                window_number: None,
                command: "closeTab".into(),
                mouse_flags: None,
            });
        } else {
            self.dispatch_quietly(Action::SetCommandBar {
                window,
                state: ardia_state::windows::CommandBarState::default(),
            });
        }
    }

    pub fn run_command(&self, command: &str, arg: Option<&str>) -> Result<CommandOutcome, String> {
        self.run_command_at(command, arg, None, None)
    }

    pub(crate) fn run_command_at(
        &self,
        command: &str,
        arg: Option<&str>,
        target_window: Option<WindowId>,
        target_tab: Option<TabId>,
    ) -> Result<CommandOutcome, String> {
        let mut on_peek = false;
        let outcome = self.run_command_here(command, arg, target_window, target_tab, &mut on_peek);
        if on_peek && matches!(outcome, Ok(CommandOutcome::Ran)) {
            ardia_telemetry::counts::count("peek_page_commands");
        }
        outcome
    }

    fn run_command_here(
        &self,
        command: &str,
        arg: Option<&str>,
        target_window: Option<WindowId>,
        target_tab: Option<TabId>,
        on_peek: &mut bool,
    ) -> Result<CommandOutcome, String> {
        let (command, arg) = match (command.split_once(':'), arg) {
            (Some((name, inline)), None) if !command.starts_with("std:") && !inline.is_empty() => {
                (name, Some(inline))
            }
            _ => (command, arg),
        };
        let ran = Ok(CommandOutcome::Ran);
        let state = self.store().snapshot();
        let window = target_window.or_else(|| focused_window(&state));
        let aimed_elsewhere = target_tab
            .as_ref()
            .filter(|aimed| {
                window
                    .as_ref()
                    .and_then(|w| state.active_tab(w.as_str()))
                    .is_none_or(|active| active.id != **aimed)
            })
            .cloned();
        let untargeted = target_tab.is_none();
        let peek_page = window
            .as_ref()
            .filter(|_| Command::from_key(command).is_some_and(|c| c.acts_on_peek()))
            .and_then(|w| state.shown_peek(w.as_str()))
            .map(|card| card.tab_id.clone());
        *on_peek = untargeted && peek_page.is_some();
        let tab = target_tab.or(peek_page).or_else(|| {
            window
                .as_ref()
                .and_then(|w| state.active_tab(w.as_str()))
                .map(|t| t.id.clone())
        });
        let run_window = window.clone();
        let need_window = || window.clone().ok_or_else(|| "there's no window".to_owned());
        let need_tab = || tab.clone().ok_or_else(|| "there's no tab".to_owned());
        let act = |action: Action| {
            self.dispatch_action(action)
                .map(|_| CommandOutcome::Ran)
                .map_err(|e| e.to_string())
        };
        match command {
            "quit" | "std:quit:" => {
                self.request_quit_from_user();
                ran
            }
            "about" => self.show_about(),
            "std:miniaturizeAll:" => self.arrange_windows(ShellEffect::MinimizeAll),
            "std:arrangeWindowsInFront:" => self.arrange_windows(ShellEffect::ArrangeInFront),
            "toggleKeepOnTop" => self.toggle_keep_on_top(run_window),
            "copyLastFreeze" => {
                self.copy_text(crate::app_commands::NO_FREEZE_RECORDS.to_owned());
                ran
            }
            "videoTour" => self.open_video_tour(run_window),
            "undo" => {
                self.undo_or_reopen_closed_tab();
                ran
            }
            "openSettings" => {
                let profile = run_window
                    .as_ref()
                    .and_then(|w| state.window(w.as_str()))
                    .map(|w| w.profile_id.clone());
                match arg {
                    Some(section) => {
                        let destination =
                            ardia_ui::settings::SettingsDestination::from_section(section, profile);
                        self.effect(ShellEffect::OpenSettings(destination));
                    }
                    None => self.effect(ShellEffect::OpenUtility(UtilityWindowKind::Settings)),
                }
                ran
            }
            "importBrowserData" => {
                self.effect(ShellEffect::OpenUtility(UtilityWindowKind::Import));
                ran
            }
            "showOnboarding" => {
                self.effect(ShellEffect::OpenUtility(UtilityWindowKind::Onboarding));
                ran
            }
            "newTab" => {
                let window = need_window()?;
                let outcome = self
                    .dispatch_action(Action::NewTab {
                        window: window.clone(),
                        tab: NewTab::default(),
                    })
                    .map_err(|e| e.to_string())?;
                if let Some(created) = outcome.tab {
                    self.dispatch_quietly(Action::SetCommandBar {
                        window,
                        state: CommandBarState {
                            open: true,
                            initial_text: String::new(),
                            new_tab: Some(NewTabTarget::Into(created)),
                            placement: CommandBarPlacementState::Centred,
                        },
                    });
                }
                ran
            }
            "newWindow" => {
                self.open_home_window_now(
                    arg.map(ProfileId::new)
                        .filter(|p| state.profile(p.as_str()).is_some()),
                );
                ran
            }
            "newIncognitoWindow" => act(Action::OpenWindow {
                kind: WindowKind::Incognito,
                profile: None,
                url: None,
                frame: None,
            }),
            "newLittleArdia" => act(Action::OpenWindow {
                kind: WindowKind::LittleArdia,
                profile: arg.map(ProfileId::new),
                url: None,
                frame: None,
            }),
            "toggleOpenLinksInLittleArdia" => self.toggle_setting("openLinksInLittleArdia"),
            "closeTab" => {
                let window = need_window()?;
                if untargeted
                    && state
                        .window(window.as_str())
                        .is_some_and(|w| w.chrome.command_bar.open)
                {
                    self.dismiss_command_bar_to_close(window);
                    return ran;
                }
                if untargeted && state.shown_peek(window.as_str()).is_some() {
                    ardia_telemetry::counts::count("close_tab_closed_peek");
                    return act(Action::ClosePeek { window });
                }
                if state
                    .window(window.as_str())
                    .is_some_and(|w| w.kind == WindowKind::LittleArdia)
                {
                    self.request_window_close(window);
                    return ran;
                }
                let tab = need_tab()?;
                let leaves_empty = crate::close_warnings::leaves_empty_window(&state, &tab);
                if leaves_empty {
                    ardia_telemetry::counts::count("close_tab_menu_kept_window");
                }
                act(Action::CloseTabs {
                    tabs: vec![tab],
                    last_closes_window: !leaves_empty,
                })
            }
            "closeAllTabs" => {
                let window = need_window()?;
                let tabs: Vec<TabId> = state
                    .view_tabs(window.as_str(), None)
                    .into_iter()
                    .filter(|t| !t.is_pinned())
                    .map(|t| t.id.clone())
                    .collect();
                act(Action::CloseTabs {
                    tabs,
                    last_closes_window: false,
                })
            }
            "closeWindow" | "std:closeWindow:" => {
                self.request_window_close(need_window()?);
                ran
            }
            "reopenClosedTab" => act(Action::ReopenClosed { window }),
            "reopenClosedWindow" => {
                let entry = newest_closed_window_in(&state, window.as_ref())
                    .cloned()
                    .ok_or("no window was closed")?;
                act(Action::RestoreClosed {
                    id: entry,
                    window: None,
                })
            }
            "restoreClosed" => {
                let id = EntryId::new(arg.ok_or("which entry?")?);
                let offered = recently_closed_in(&state, window.as_ref())
                    .iter()
                    .chain(recently_closed_groups_in(&state, window.as_ref()).iter())
                    .any(|(entry, _)| entry == &id);
                if !offered {
                    return Err("that entry can't be reopened in this window".into());
                }
                act(Action::RestoreClosed { id, window })
            }
            "focusCommandBar" => self.for_ui(run_window, command, arg),
            "toggleSidebar" => act(Action::ToggleSidebar {
                window: need_window()?,
            }),
            "cleanUpTabs" => act(Action::ClearUnpinned {
                window: need_window()?,
            }),
            "undoClearTabs" => {
                let window = need_window()?;
                ardia_ui::sidebar::overflow_menu::note_clear_undone();
                act(Action::UndoClear { window })
            }
            "nextTab" => act(Action::CycleTab {
                window: need_window()?,
                delta: 1,
            }),
            "previousTab" => act(Action::CycleTab {
                window: need_window()?,
                delta: -1,
            }),
            "selectTab" => {
                let n: usize = arg
                    .and_then(|n| n.parse().ok())
                    .filter(|n| *n > 0)
                    .ok_or("which tab?")?;
                act(Action::SelectTabAt {
                    window: need_window()?,
                    index: Some(n - 1),
                })
            }
            "selectLastTab" => act(Action::SelectTabAt {
                window: need_window()?,
                index: None,
            }),
            "togglePin" if arg == Some("tile") => {
                let tab = need_tab()?;
                let pinned_row = state
                    .tab(tab.as_str())
                    .is_some_and(|t| t.pin.as_ref().is_some_and(|pin| !pin.is_tile()));
                if !pinned_row {
                    return ran;
                }
                act(Action::PinTabs {
                    tabs: vec![tab],
                    pin: Some(TabPin::TILE),
                })
            }
            "togglePin" | "togglePinnedRow" => {
                let tab = need_tab()?;
                let current = state.tab(tab.as_str()).and_then(|t| t.pin.clone());
                let wanted = if command == "togglePin" {
                    TabPin::TILE
                } else {
                    TabPin::Row
                };
                let pin = match current {
                    Some(_) if command == "togglePinnedRow" => None,
                    Some(pin) if pin.is_tile() == wanted.is_tile() => None,
                    _ => Some(wanted),
                };
                act(Action::PinTabs {
                    tabs: vec![tab],
                    pin,
                })
            }
            "duplicateTab" => act(Action::DuplicateTab {
                tab: need_tab()?,
                background: false,
            }),
            "newGroupWithTabs" => {
                let window = need_window()?;
                let selected = state
                    .window(window.as_str())
                    .map(|w| w.chrome.selection.clone())
                    .filter(|selection| !selection.is_empty());
                act(Action::GroupTabs {
                    tabs: selected.unwrap_or(vec![need_tab()?]),
                    name: String::new(),
                    pinned: true,
                })
            }
            "closeTabGroup" => {
                let tab = need_tab()?;
                let group = state
                    .group_of(tab.as_str())
                    .map(|g| g.id.clone())
                    .ok_or("the tab isn't in a group")?;
                act(Action::CloseGroup { group })
            }
            "returnToPinnedUrl" => act(Action::ReturnToPinnedUrl { tab: need_tab()? }),
            "moveTabDown" | "moveTabUp" => {
                let window = need_window()?;
                let tab = need_tab()?;
                let ids = state
                    .window(window.as_str())
                    .map(|w| w.tab_ids.clone())
                    .unwrap_or_default();
                let at = ids
                    .iter()
                    .position(|t| *t == tab)
                    .ok_or("the tab isn't listed")?;
                let index = if command == "moveTabDown" {
                    (at + 1).min(ids.len().saturating_sub(1))
                } else {
                    at.saturating_sub(1)
                };
                act(Action::MoveTab { tab, window, index })
            }
            "moveTabToWindow" => {
                let tab = need_tab()?;
                let target = match arg {
                    Some("new") | None => {
                        let outcome = self
                            .dispatch_action(Action::OpenWindow {
                                kind: WindowKind::Main,
                                profile: state.tab(tab.as_str()).map(|t| t.profile_id.clone()),
                                url: None,
                                frame: None,
                            })
                            .map_err(|e| e.to_string())?;
                        outcome.window.ok_or("no window opened")?
                    }
                    Some(id) => WindowId::new(id),
                };
                let blank: Vec<TabId> = self
                    .store()
                    .snapshot()
                    .view_tabs(target.as_str(), None)
                    .into_iter()
                    .filter(|t| t.url.is_empty() && !t.is_pinned() && t.id != tab)
                    .map(|t| t.id.clone())
                    .collect();
                act(Action::MoveTab {
                    tab,
                    window: target,
                    index: usize::MAX,
                })?;
                if !blank.is_empty() && arg.is_none_or(|a| a == "new") {
                    self.dispatch_quietly(Action::CloseTabs {
                        tabs: blank,
                        last_closes_window: false,
                    });
                }
                ran
            }
            "mergeAllWindows" => {
                let target = need_window()?;
                let moving: Vec<TabId> = state
                    .window_order
                    .iter()
                    .filter(|w| **w != target)
                    .filter_map(|w| state.window(w.as_str()))
                    .filter(|w| w.kind == WindowKind::Main)
                    .flat_map(|w| w.tab_ids.clone())
                    .collect();
                for tab in moving {
                    self.dispatch_quietly(Action::MoveTab {
                        tab,
                        window: target.clone(),
                        index: usize::MAX,
                    });
                }
                ran
            }
            "switchProfile" => act(Action::SwitchProfile {
                window: need_window()?,
                profile: ProfileId::new(arg.ok_or("which profile?")?),
            }),
            "nextProfile" | "previousProfile" => {
                let window = need_window()?;
                let current = state
                    .window(window.as_str())
                    .map(|w| w.profile_id.clone())
                    .ok_or("there's no window")?;
                let step = if command == "nextProfile" { 1 } else { -1 };
                let profile =
                    profile_neighbor(&state, &current, step).ok_or("there's one profile")?;
                act(Action::SwitchProfile { window, profile })
            }
            "openSplitPane" | "openSplitPaneBelow"
                if ardia_ui::content::split_view::split_maxed_out(
                    &state,
                    need_window()?.as_str(),
                ) =>
            {
                act(ardia_ui::content::split_view::maxed_out_toast(
                    &need_window()?,
                ))
            }
            "openSplitPane" | "openSplitPaneBelow" => act(Action::OpenSplitPane {
                window: need_window()?,
                side: if command == "openSplitPane" {
                    SplitSide::Right
                } else {
                    SplitSide::Bottom
                },
                url: None,
            }),
            "focusNextPane" | "focusPreviousPane" => act(Action::FocusPane {
                window: need_window()?,
                delta: if command == "focusNextPane" { 1 } else { -1 },
            }),
            "moveSplitPaneLeft" | "moveSplitPaneRight" | "moveSplitPaneUp"
            | "moveSplitPaneDown" => {
                let direction = match command {
                    "moveSplitPaneLeft" => PaneDirection::Left,
                    "moveSplitPaneRight" => PaneDirection::Right,
                    "moveSplitPaneUp" => PaneDirection::Up,
                    _ => PaneDirection::Down,
                };
                act(Action::MovePane {
                    tab: need_tab()?,
                    direction,
                })
            }
            "setTabLayout" => match arg {
                Some("top") => act(Action::SetTabLayout {
                    window: None,
                    layout: TabLayout::Top,
                }),
                Some(side @ ("sidebarLeft" | "sidebarRight")) => {
                    act(Action::SetTabLayout {
                        window: None,
                        layout: TabLayout::Sidebar,
                    })?;
                    let side = if side == "sidebarLeft" {
                        "left"
                    } else {
                        "right"
                    };
                    self.choose_setting("sidebarSide", Some(side))
                }
                _ => Err("which layout?".into()),
            },
            "toggleTabLayout" => {
                let layout = match state.settings.tab_layout {
                    TabLayout::Sidebar => TabLayout::Top,
                    TabLayout::Top => TabLayout::Sidebar,
                };
                act(Action::SetTabLayout {
                    window: None,
                    layout,
                })
            }
            "toggleSidebarSide" => {
                let side = match state.settings.sidebar_side {
                    ardia_state::model::SidebarSide::Left => "right",
                    ardia_state::model::SidebarSide::Right => "left",
                };
                self.choose_setting("sidebarSide", Some(side))
            }
            "toggleMute" => {
                let tab = need_tab()?;
                for action in ardia_state::mute::toggle(&state, &tab, arg == Some("site")) {
                    act(action)?;
                }
                ran
            }
            "downloads" => self.toggle_popover(need_window()?, Popover::Downloads),
            "showHistory" => {
                let window = need_window()?;
                self.open_internal_page(&window, PageKind::History)?;
                ardia_ui::pages::history::request_search_focus(&window);
                self.touch(window);
                self.wake();
                ran
            }
            "manageBookmarks" => self
                .open_internal_page(&need_window()?, PageKind::Bookmarks)
                .map(|()| CommandOutcome::Ran),
            "clearBrowsingData" => {
                let window = need_window()?;
                self.open_internal_page(&window, PageKind::History)?;
                ardia_ui::pages::history::request_clear_data(&window);
                self.touch(window);
                self.wake();
                ran
            }
            "toggleReader" => {
                self.toggle_reader_in(&need_tab()?);
                ran
            }
            "captureFullPage" => {
                self.capture_full_page_in(&need_tab()?);
                ran
            }
            "openFile" => {
                if let Some(window) = window.clone() {
                    if state.shown_peek(window.as_str()).is_some() {
                        let animates = state
                            .window(window.as_str())
                            .is_some_and(|w| w.kind == WindowKind::Main)
                            && self.gpui_window(&window).is_some();
                        if animates {
                            return self.for_ui(run_window, command, arg);
                        }
                        return act(Action::PromotePeek { window });
                    }
                    let little = state
                        .window(window.as_str())
                        .is_some_and(|w| w.kind == WindowKind::LittleArdia);
                    if little {
                        return act(Action::PromoteLittleArdia { window });
                    }
                }
                self.choose_files_to_open(window)
                    .map(|()| CommandOutcome::Ran)
            }
            "reload" => {
                self.reload(need_tab()?, false);
                ran
            }
            "forceReload" => {
                self.reload(need_tab()?, true);
                ran
            }
            "stop" => {
                self.stop_loading(need_tab()?);
                ran
            }
            "back" => {
                self.go_back(need_tab()?);
                ran
            }
            "forward" => {
                self.go_forward(need_tab()?);
                ran
            }
            "inspectElements" | "javaScriptConsole" => {
                let panel = if command == "inspectElements" {
                    ardia_ui::DevToolsPanel::Inspect
                } else {
                    ardia_ui::DevToolsPanel::Console
                };
                self.show_devtools_for(&need_tab()?, panel)
                    .map(|()| CommandOutcome::Ran)
            }
            "devTools" => {
                let tab = need_tab()?;
                let (Some(engine), Some(engine_tab)) = (self.engine(), self.engine_tab(&tab))
                else {
                    return Err("the page isn't open in the engine".into());
                };
                engine
                    .show_devtools(engine_tab)
                    .map(|()| CommandOutcome::Ran)
                    .map_err(|e| e.to_string())
            }
            "toggleDevTools" => {
                self.toggle_devtools(need_tab()?);
                ran
            }
            "findInPage" => {
                need_tab()?;
                self.for_ui(
                    run_window,
                    command,
                    aimed_elsewhere.as_ref().map(TabId::as_str),
                )
            }
            "findAndReplace" | "useSelectionForFind" => self.for_ui(
                run_window,
                command,
                aimed_elsewhere.as_ref().map(TabId::as_str),
            ),
            "findNext" | "findPrevious" => {
                let tab = need_tab()?;
                let query = state
                    .tab(tab.as_str())
                    .map(|t| t.live.find.query.clone())
                    .filter(|query| !query.is_empty())
                    .ok_or("there's nothing to find")?;
                self.find_in_page(tab, query, command == "findNext");
                ran
            }
            "zoomIn" | "zoomOut" | "zoomReset" if !untargeted => {
                let direction = match command {
                    "zoomIn" => 1,
                    "zoomOut" => -1,
                    _ => 0,
                };
                self.zoom_step(need_tab()?, direction);
                ran
            }
            "print" | "printWithSystemDialog" | "savePage" | "viewSource" => {
                let page_command = match command {
                    "print" => PageCommand::Print,
                    "printWithSystemDialog" => PageCommand::PrintWithSystemDialog,
                    "savePage" => PageCommand::SavePage,
                    _ => PageCommand::ViewSource,
                };
                self.run_page_command(&need_tab()?, page_command)
                    .map(|()| CommandOutcome::Ran)
            }
            "emailPageLocation" => self.email_page_location(&need_tab()?),
            "taskManager" => self.chrome_command(run_window, IDC_TASK_MANAGER),
            "caretBrowsing" => self.chrome_command(run_window, IDC_CARET_BROWSING_TOGGLE),
            "cast" => {
                self.show_cast(need_tab()?);
                ran
            }
            "share" => {
                self.share_tab(need_tab()?);
                ran
            }
            "copyUrl" | "copyUrlAsMarkdown" => {
                let tab = need_tab()?;
                let listed = state.tab(tab.as_str()).ok_or("there's no tab")?;
                if listed.url.is_empty() {
                    return Err("the tab has no address".into());
                }
                let text = if command == "copyUrl" {
                    listed.url.clone()
                } else {
                    format!(
                        "[{}]({})",
                        listed.display_title().replace(['[', ']'], ""),
                        listed.url
                    )
                };
                self.copy_text(text);
                ran
            }
            "copyDiagnostics" => {
                self.copy_text(self.diagnostics());
                ran
            }
            "releaseNotes" => self.open_release_notes(run_window),
            "checkForUpdates" => {
                self.check_for_updates_now();
                ran
            }
            "reportProblem" => {
                if crate::report::hub().is_some() {
                    return self.for_ui(run_window, command, arg);
                }
                self.open_in_tab(REPORT_PROBLEM_URL)?;
                ran
            }
            _ => {
                let Some((parsed, _)) = Command::parse_id(command) else {
                    return Err(format!("{command} isn't a command"));
                };
                let spec = parsed.spec();
                if let Some(key) = spec.toggles {
                    return self.toggle_setting(key);
                }
                if let Some(key) = spec.chooses {
                    return self.choose_setting(key, arg);
                }
                match ardia_ui::window::command_home::home(parsed) {
                    ardia_ui::window::command_home::CommandHome::Window => {
                        self.for_ui(run_window, command, arg)
                    }
                    _ => Err(format!("{command} has no handler here")),
                }
            }
        }
    }

    pub fn check_for_updates_now(&self) {
        let (scratch, background) = (self.config().scratch, self.config().background);
        crate::updater::with(scratch, background, |updater| updater.check_now());
    }

    fn open_in_tab(&self, url: &str) -> Result<(), String> {
        self.open_in_tab_of(None, url)
    }

    pub(crate) fn open_in_tab_of(&self, window: Option<WindowId>, url: &str) -> Result<(), String> {
        let shown = window.filter(|w| {
            self.store()
                .snapshot()
                .window(w.as_str())
                .is_some_and(|w| w.kind == WindowKind::Main || w.kind == WindowKind::Incognito)
        });
        match shown.or_else(|| self.focused_window()) {
            Some(window) => self
                .dispatch_action(Action::NewTab {
                    window,
                    tab: NewTab {
                        url: Some(url.to_owned()),
                        ..NewTab::default()
                    },
                })
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => self
                .dispatch_action(Action::OpenWindow {
                    kind: WindowKind::Main,
                    profile: None,
                    url: Some(url.to_owned()),
                    frame: None,
                })
                .map(|_| ())
                .map_err(|e| e.to_string()),
        }
    }

    pub(crate) fn share_url(&self, tab: &TabId, url: &str) {
        #[cfg(target_os = "macos")]
        {
            use ardia_engine::macos::dialogs::{ShareItem, share};
            let anchor = self
                .window_of(tab)
                .and_then(|window| self.engine_window(&window))
                .and_then(|window| self.engine()?.window_host_view(window).ok());
            if let Some(anchor) = anchor {
                let rect = ardia_engine::Rect::new(0.0, 0.0, 1.0, 1.0);
                if let Err(problem) = share(&[ShareItem::Url(url.to_owned())], &anchor, rect) {
                    log::warn!("the share sheet didn't open: {problem}");
                }
                return;
            }
        }
        let _ = url;
        if let Some(window) = self.window_of(tab) {
            self.dispatch_quietly(Action::SetPopover {
                window,
                popover: Some(Popover::Share),
            });
        }
    }

    pub fn recently_closed(&self) -> Vec<(EntryId, String)> {
        let state = self.store().snapshot();
        recently_closed_in(&state, focused_window(&state).as_ref())
    }
}

#[cfg(target_os = "macos")]
pub mod native {
    use std::collections::HashSet;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use ardia_engine::Modifiers;
    use ardia_engine::macos::menu::{
        MenuBar, MenuBookmark, MenuBookmarks, MenuContext, MenuEntry, Shortcut, dia_menu_bar,
    };
    use ardia_state::BrowserState;
    use ardia_state::shortcuts::{self, ShortcutMap};

    use super::focused_window;

    fn menu_bookmark_rows(
        tree: &ardia_state::bookmarks::BookmarkTree,
        folder: &str,
        depth: usize,
    ) -> Vec<MenuBookmark> {
        use ardia_state::bookmarks::BookmarkNode;
        tree.children(folder)
            .iter()
            .filter_map(|id| tree.get(id.as_str()))
            .map(|node| match node {
                BookmarkNode::Url { id, title, url, .. } => MenuBookmark {
                    id: id.to_string(),
                    title: if title.is_empty() {
                        url.clone()
                    } else {
                        title.clone()
                    },
                    url: Some(url.clone()),
                    children: None,
                },
                BookmarkNode::Folder { id, title, .. } => MenuBookmark {
                    id: id.to_string(),
                    title: title.clone(),
                    url: None,
                    children: Some(if depth < ardia_state::bookmarks::MAX_BOOKMARK_DEPTH {
                        menu_bookmark_rows(tree, id.as_str(), depth + 1)
                    } else {
                        Vec::new()
                    }),
                },
            })
            .collect()
    }

    pub const RECENT_BOOKMARKS_SHOWN: usize = 5;

    pub fn menu_bookmarks(state: &BrowserState) -> MenuBookmarks {
        use ardia_state::bookmarks::BookmarkNode;
        let window = focused_window(state);
        let profile = crate::menu_marks::bookmark_profile(state, window.as_ref());
        let Some(tree) = state.bookmarks_of(&profile) else {
            return MenuBookmarks::default();
        };
        let (bar, other) = (tree.bar(), tree.other());
        let mut recent: Vec<(ardia_state::Millis, MenuBookmark)> = tree
            .nodes()
            .filter_map(|node| match node {
                BookmarkNode::Url {
                    id,
                    title,
                    url,
                    added_at,
                    ..
                } if tree
                    .ancestors(id.as_str())
                    .iter()
                    .any(|a| *a == bar || *a == other) =>
                {
                    Some((
                        *added_at,
                        MenuBookmark {
                            id: id.to_string(),
                            title: if title.is_empty() {
                                url.clone()
                            } else {
                                title.clone()
                            },
                            url: Some(url.clone()),
                            children: None,
                        },
                    ))
                }
                _ => None,
            })
            .collect();
        recent.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        MenuBookmarks {
            recent: recent
                .into_iter()
                .take(RECENT_BOOKMARKS_SHOWN)
                .map(|(_, row)| row)
                .collect(),
            bar: menu_bookmark_rows(tree, bar.as_str(), 0),
            other: menu_bookmark_rows(tree, other.as_str(), 0),
        }
    }

    pub fn menu_context(
        state: &BrowserState,
        recently_closed: &[(ardia_state::EntryId, String)],
    ) -> MenuContext {
        use ardia_state::windows::WindowKind;
        let focused = focused_window(state);
        let focused_window = focused.as_ref().and_then(|w| state.window(w.as_str()));
        let current_profile = focused_window.map(|w| w.profile_id.clone());
        let in_private = focused_window.is_some_and(|w| w.kind == WindowKind::Incognito);
        MenuContext {
            app_name: "Ardia".into(),
            profiles: state
                .profile_order
                .iter()
                .filter_map(|id| state.profile(id.as_str()))
                .map(|profile| MenuEntry {
                    id: profile.id.to_string(),
                    title: profile.name.clone(),
                    current: current_profile.as_ref() == Some(&profile.id),
                })
                .collect(),
            windows: if in_private {
                Vec::new()
            } else {
                state
                    .window_order
                    .iter()
                    .filter_map(|id| state.window(id.as_str()))
                    .filter(|w| w.kind == WindowKind::Main && focused.as_ref() != Some(&w.id))
                    .map(|w| MenuEntry {
                        id: w.id.to_string(),
                        title: ardia_ui::popovers::menu_items::window_title(state, w),
                        current: false,
                    })
                    .collect()
            },
            recently_closed: recently_closed
                .iter()
                .map(|(id, title)| MenuEntry {
                    id: id.to_string(),
                    title: title.clone(),
                    current: false,
                })
                .collect(),
            recently_closed_groups: super::recently_closed_groups_in(state, focused.as_ref())
                .into_iter()
                .map(|(id, title)| MenuEntry {
                    id: id.to_string(),
                    title,
                    current: false,
                })
                .collect(),
            extensions: Vec::new(),
            bookmarks: if state.settings.show_bookmarks {
                menu_bookmarks(state)
            } else {
                MenuBookmarks::default()
            },
            bookmarks_hidden: !state.settings.show_bookmarks,
            show_onboarding: cfg!(debug_assertions),
            video_tour: crate::app_commands::video_tour_url().is_some(),
        }
    }

    pub fn signature(context: &MenuContext) -> u64 {
        let mut hasher = DefaultHasher::new();
        context.profiles.hash(&mut hasher);
        context.windows.hash(&mut hasher);
        context.recently_closed.hash(&mut hasher);
        context.recently_closed_groups.hash(&mut hasher);
        context.extensions.hash(&mut hasher);
        context.bookmarks.hash(&mut hasher);
        context.bookmarks_hidden.hash(&mut hasher);
        hasher.finish()
    }

    pub fn marks_signature(marks: &crate::menu_marks::MenuMarks) -> u64 {
        let mut hasher = DefaultHasher::new();
        marks.hash(&mut hasher);
        hasher.finish()
    }

    pub fn apply_marks(bar: &mut MenuBar, marks: &crate::menu_marks::MenuMarks) {
        use ardia_engine::macos::menu::MenuItem;
        fn walk(items: &mut [MenuItem], marks: &crate::menu_marks::MenuMarks) {
            for item in items {
                match item {
                    MenuItem::Command(command) => {
                        let arg = command.arg.as_deref();
                        if marks.is_checked(&command.command, arg) {
                            command.checked = true;
                        }
                        let follows_key_window = command.command == "findInPage" && arg.is_none();
                        if !follows_key_window && marks.is_disabled(&command.command, arg) {
                            command.enabled = false;
                            if crate::menu_marks::HIDDEN_WHEN_DISABLED
                                .contains(&command.command.as_str())
                            {
                                command.hidden = true;
                            }
                        }
                        if let Some(title) = marks.title(&command.command, arg) {
                            command.title = title.to_owned();
                        }
                    }
                    MenuItem::Submenu(menu) => walk(&mut menu.items, marks),
                    _ => {}
                }
            }
        }
        for menu in &mut bar.menus {
            walk(&mut menu.items, marks);
        }
    }

    pub fn availability_signature(
        bar: &MenuBar,
        available: &dyn Fn(&str, Option<&str>) -> bool,
    ) -> u64 {
        let mut hasher = DefaultHasher::new();
        for command in bar.commands() {
            if !available(&command.command, command.arg.as_deref()) {
                command.command.hash(&mut hasher);
                command.arg.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    pub fn apply_availability(bar: &mut MenuBar, available: &dyn Fn(&str, Option<&str>) -> bool) {
        use ardia_engine::macos::menu::MenuItem;
        fn walk(items: &mut [MenuItem], available: &dyn Fn(&str, Option<&str>) -> bool) {
            for item in items {
                match item {
                    MenuItem::Command(command) => {
                        if command.enabled && !available(&command.command, command.arg.as_deref()) {
                            command.enabled = false;
                        }
                    }
                    MenuItem::Submenu(menu) => walk(&mut menu.items, available),
                    _ => {}
                }
            }
        }
        for menu in &mut bar.menus {
            walk(&mut menu.items, available);
        }
    }

    pub fn titled_signature(context: &MenuContext, titles: &[(&str, &str)]) -> u64 {
        let mut hasher = DefaultHasher::new();
        signature(context).hash(&mut hasher);
        titles.hash(&mut hasher);
        hasher.finish()
    }

    pub const TILE_PIN_TITLE: &str = "Move Pinned Tab to Top Apps";

    pub fn add_tile_pin_item(bar: &mut MenuBar, shown: bool) {
        use ardia_engine::macos::menu::MenuItem;
        fn walk(items: &mut Vec<MenuItem>, shown: bool) -> bool {
            let at = items.iter().position(|item| {
                matches!(item, MenuItem::Command(command) if command.command == "togglePin" && command.arg.is_none())
            });
            if let Some(at) = at {
                if let MenuItem::Command(command) = &items[at] {
                    let mut tile = command.clone();
                    tile.title = TILE_PIN_TITLE.to_owned();
                    tile.arg = Some("tile".to_owned());
                    tile.shortcut = None;
                    tile.hidden = !shown;
                    tile.enabled = shown;
                    items.insert(at + 1, MenuItem::Command(tile));
                }
                return true;
            }
            items.iter_mut().any(|item| match item {
                MenuItem::Submenu(menu) => walk(&mut menu.items, shown),
                _ => false,
            })
        }
        for menu in &mut bar.menus {
            if walk(&mut menu.items, shown) {
                return;
            }
        }
    }

    pub fn route_undo(bar: &mut MenuBar) {
        use ardia_engine::macos::menu::{CommandItem, MenuItem};
        fn walk(items: &mut [MenuItem]) -> bool {
            for item in items {
                match item {
                    MenuItem::Standard(standard) if standard.action == "undo:" => {
                        *item = MenuItem::Command(CommandItem {
                            title: standard.title.clone(),
                            command: "undo".to_owned(),
                            arg: None,
                            shortcut: standard.shortcut.clone(),
                            hidden: standard.hidden,
                            alternate: standard.alternate,
                            enabled: true,
                            checked: false,
                        });
                        return true;
                    }
                    MenuItem::Submenu(menu) => {
                        if walk(&mut menu.items) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        for menu in &mut bar.menus {
            if walk(&mut menu.items) {
                return;
            }
        }
    }

    pub fn retitle(bar: &mut MenuBar, titles: &[(&str, &str)]) {
        fn walk(items: &mut [ardia_engine::macos::menu::MenuItem], titles: &[(&str, &str)]) {
            for item in items {
                match item {
                    ardia_engine::macos::menu::MenuItem::Command(command) => {
                        if let Some((_, title)) =
                            titles.iter().find(|(id, _)| *id == command.command)
                        {
                            command.title = (*title).to_owned();
                        }
                    }
                    ardia_engine::macos::menu::MenuItem::Submenu(menu) => {
                        walk(&mut menu.items, titles)
                    }
                    _ => {}
                }
            }
        }
        for menu in &mut bar.menus {
            walk(&mut menu.items, titles);
        }
    }

    pub fn menu_bar(context: &MenuContext) -> MenuBar {
        dia_menu_bar(context)
    }

    fn appkit_shortcut(shortcut: &shortcuts::Shortcut) -> Shortcut {
        let mods = shortcut.modifiers;
        let modifiers = [
            (mods.control, Modifiers::CONTROL),
            (mods.option, Modifiers::OPTION),
            (mods.shift, Modifiers::SHIFT),
            (mods.command, Modifiers::COMMAND),
            (mods.function, Modifiers::FUNCTION),
        ]
        .into_iter()
        .filter_map(|(on, flag)| on.then_some(flag))
        .fold(Modifiers::NONE, Modifiers::union);
        Shortcut::new(&shortcut.key.appkit(), modifiers)
    }

    pub fn apply_shortcuts(bar: &mut MenuBar, map: &ShortcutMap) {
        use ardia_engine::macos::menu::MenuItem;

        fn walk(
            items: &mut Vec<MenuItem>,
            map: &ShortcutMap,
            seen: &mut HashSet<String>,
            listed: &mut HashSet<String>,
        ) {
            let mut aliases = Vec::new();
            for item in items.iter_mut() {
                let (id, primary) = match item {
                    MenuItem::Command(command) => {
                        let id = match (command.command.as_str(), command.arg.as_deref()) {
                            ("quit", None) => "std:quit:".to_owned(),
                            ("closeWindow", None) => "std:closeWindow:".to_owned(),
                            (command, Some(arg)) => format!("{command}:{arg}"),
                            (command, None) => command.to_owned(),
                        };
                        (id, &mut command.shortcut)
                    }
                    MenuItem::Standard(standard) => (
                        standard_shortcut_id(&standard.action),
                        &mut standard.shortcut,
                    ),
                    MenuItem::Submenu(menu) => {
                        walk(&mut menu.items, map, seen, listed);
                        continue;
                    }
                    MenuItem::Separator => continue,
                };
                let Some(keys) = map.bindings_for(&id) else {
                    continue;
                };
                listed.insert(id.clone());
                *primary = keys.first().map(appkit_shortcut);
                if keys.len() > 1 && seen.insert(id) {
                    aliases.extend(keys[1..].iter().map(|key| {
                        let mut alias = item.clone();
                        match &mut alias {
                            MenuItem::Command(command) => {
                                command.shortcut = Some(appkit_shortcut(key));
                                command.hidden = true;
                                command.alternate = false;
                            }
                            MenuItem::Standard(standard) => {
                                standard.shortcut = Some(appkit_shortcut(key));
                                standard.hidden = true;
                                standard.alternate = false;
                            }
                            _ => unreachable!(),
                        }
                        alias
                    }));
                }
            }
            items.extend(aliases);
        }

        let mut seen = HashSet::new();
        let mut listed = HashSet::new();
        for menu in &mut bar.menus {
            walk(&mut menu.items, map, &mut seen, &mut listed);
        }
        let mut taken: Vec<Shortcut> = bar
            .commands()
            .into_iter()
            .filter_map(|item| item.shortcut.clone())
            .chain(
                standard_items(bar)
                    .into_iter()
                    .filter_map(|item| item.shortcut.clone()),
            )
            .collect();
        let mut unlisted = Vec::new();
        let ids: Vec<&str> = map.ids().filter(|id| !listed.contains(*id)).collect();
        for id in ids.into_iter().rev() {
            use ardia_state::commands::Command;
            let Some((command, arg)) = Command::parse_id(id) else {
                continue;
            };
            if command.id().starts_with("std:")
                || (command == Command::TabSwitcher && arg.is_none())
            {
                continue;
            }
            for key in map.bindings(id) {
                let shortcut = appkit_shortcut(key);
                if taken.contains(&shortcut) {
                    continue;
                }
                taken.push(shortcut.clone());
                unlisted.push(MenuItem::Command(ardia_engine::macos::menu::CommandItem {
                    title: command.title(arg).to_owned(),
                    command: command.id().to_owned(),
                    arg: arg.map(str::to_owned),
                    shortcut: Some(shortcut),
                    hidden: true,
                    alternate: false,
                    enabled: true,
                    checked: false,
                }));
            }
        }
        if let Some(menu) = bar.menus.first_mut() {
            menu.items.extend(unlisted);
        }
    }

    pub fn keystroke(shortcut: &Shortcut) -> Option<String> {
        let key = match shortcut.key.as_str() {
            "\u{F700}" => "up".to_owned(),
            "\u{F701}" => "down".to_owned(),
            "\u{F702}" => "left".to_owned(),
            "\u{F703}" => "right".to_owned(),
            "\u{F72C}" => "pageup".to_owned(),
            "\u{F72D}" => "pagedown".to_owned(),
            "\u{8}" | "\u{7F}" => "backspace".to_owned(),
            "\u{D}" => "enter".to_owned(),
            "\u{9}" => "tab".to_owned(),
            "\u{1B}" => "escape".to_owned(),
            " " => "space".to_owned(),
            text => {
                let code = text.chars().next()? as u32;
                if (0xF704..=0xF726).contains(&code) {
                    format!("f{}", code - 0xF704 + 1)
                } else if text.chars().count() == 1 && !text.chars().any(char::is_control) {
                    text.to_lowercase()
                } else {
                    return None;
                }
            }
        };
        let modifiers = Modifiers(shortcut.modifiers);
        let mut out = String::new();
        for (flag, name) in [
            (Modifiers::CONTROL, "ctrl-"),
            (Modifiers::OPTION, "alt-"),
            (Modifiers::SHIFT, "shift-"),
            (Modifiers::COMMAND, "cmd-"),
            (Modifiers::FUNCTION, "fn-"),
        ] {
            if modifiers.contains(flag) {
                out.push_str(name);
            }
        }
        out.push_str(&key);
        Some(out)
    }

    fn standard_shortcut_id(action: &str) -> String {
        match action {
            "arrangeInFront:" => "std:arrangeWindowsInFront:".to_owned(),
            other => format!("std:{other}"),
        }
    }

    pub fn standard_command(action: &str) -> Option<String> {
        use ardia_ui::window::command_home::{CommandHome, home};
        let id = standard_shortcut_id(action);
        let command = ardia_state::commands::Command::from_key(&id)?;
        (home(command) != CommandHome::Platform).then_some(id)
    }

    pub fn standard_items(bar: &MenuBar) -> Vec<&ardia_engine::macos::menu::StandardItem> {
        use ardia_engine::macos::menu::MenuItem;
        fn walk<'a>(
            items: &'a [MenuItem],
            out: &mut Vec<&'a ardia_engine::macos::menu::StandardItem>,
        ) {
            for item in items {
                match item {
                    MenuItem::Standard(standard) => out.push(standard),
                    MenuItem::Submenu(menu) => walk(&menu.items, out),
                    MenuItem::Command(_) | MenuItem::Separator => {}
                }
            }
        }
        let mut out = Vec::new();
        for menu in &bar.menus {
            walk(&menu.items, &mut out);
        }
        out
    }

    pub fn commands_with_keys(bar: &MenuBar) -> Vec<(String, Option<String>, String)> {
        let commands = bar
            .commands()
            .into_iter()
            .filter(|item| item.enabled && item.command != "noop")
            .filter_map(|item| {
                let shortcut = item.shortcut.as_ref()?;
                Some((item.command.clone(), item.arg.clone(), keystroke(shortcut)?))
            });
        let standards = standard_items(bar).into_iter().filter_map(|item| {
            let command = standard_command(&item.action)?;
            Some((command, None, keystroke(item.shortcut.as_ref()?)?))
        });
        commands.chain(standards).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_for_updates_from_the_menu_reaches_the_updater() {
        let store = std::sync::Arc::new(ardia_state::BrowserStore::in_memory(
            BrowserState::from_session(
                ardia_state::persistence::session::SessionData::fresh(Default::default()),
                1_795_000_000_000,
            ),
            ardia_state::ids::IdGen::with_launch("menu-updates"),
        ));
        let engine: std::sync::Arc<dyn ardia_engine::BrowserEngine> =
            std::sync::Arc::new(ardia_engine::MockBrowserEngine::started());
        let app = crate::AppCoordinator::new(
            store,
            engine,
            crate::CoordinatorConfig {
                background: true,
                scratch: true,
                ..crate::CoordinatorConfig::default()
            },
        );
        assert!(matches!(
            app.run_command("checkForUpdates", None),
            Ok(CommandOutcome::Ran)
        ));
    }

    #[test]
    fn menu_zoom_runs_in_the_window_so_the_zoom_bubble_shows() {
        let store = std::sync::Arc::new(ardia_state::BrowserStore::in_memory(
            BrowserState::from_session(
                ardia_state::persistence::session::SessionData::fresh(Default::default()),
                1_795_000_000_000,
            ),
            ardia_state::ids::IdGen::with_launch("menu-zoom"),
        ));
        let engine: std::sync::Arc<dyn ardia_engine::BrowserEngine> =
            std::sync::Arc::new(ardia_engine::MockBrowserEngine::started());
        let app = crate::AppCoordinator::new(store, engine, crate::CoordinatorConfig::default());
        app.start();
        app.pump();
        let window = app.focused_window().expect("a window");
        app.dispatch_action(Action::NewTab {
            window: window.clone(),
            tab: ardia_state::NewTab {
                url: Some("https://zoom.example/".into()),
                ..ardia_state::NewTab::default()
            },
        })
        .expect("a page");
        app.pump();
        for command in ["zoomIn", "zoomOut", "zoomReset"] {
            assert!(
                matches!(app.run_command(command, None), Ok(CommandOutcome::ForUi)),
                "{command} from the menu goes to the window, as the old app's zoomStep reported a user zoom"
            );
            let shown = app
                .store()
                .snapshot()
                .window(window.as_str())
                .and_then(|w| w.chrome.popover.clone());
            assert_eq!(shown, Some(Popover::Custom(format!("command:{command}"))));
            app.dispatch_action(Action::SetPopover {
                window: window.clone(),
                popover: None,
            })
            .expect("cleared");
        }
    }

    #[test]
    fn profiles_cycle_in_both_directions() {
        let mut state = BrowserState::from_session(
            ardia_state::persistence::session::SessionData::fresh(Default::default()),
            1,
        );
        let ids = ardia_state::ids::IdGen::with_launch("menu");
        state
            .apply(
                Action::CreateProfile {
                    name: "Work".into(),
                    color: None,
                    icon: None,
                },
                2,
                &ids,
            )
            .unwrap();
        let first = state.profile_order[0].clone();
        let second = state.profile_order[1].clone();
        assert_eq!(profile_neighbor(&state, &first, 1), Some(second.clone()));
        assert_eq!(profile_neighbor(&state, &first, -1), Some(second.clone()));
        assert_eq!(profile_neighbor(&state, &second, 1), Some(first));
    }

    #[test]
    fn history_lists_the_tab_whose_close_switched_the_window_to_another_profile() {
        let mut state = BrowserState::from_session(
            ardia_state::persistence::session::SessionData::fresh(Default::default()),
            1,
        );
        let ids = ardia_state::ids::IdGen::with_launch("menu-switch");
        let mut now = 1;
        let mut act = |state: &mut BrowserState, action: Action| {
            now += 1_000;
            state.apply(action, now, &ids).expect("the action applies")
        };
        let window = act(
            &mut state,
            Action::OpenWindow {
                kind: WindowKind::Main,
                profile: None,
                url: None,
                frame: None,
            },
        )
        .window
        .expect("a window");
        let personal = state.windows[&window].profile_id.clone();
        act(
            &mut state,
            Action::NewTab {
                window: window.clone(),
                tab: ardia_state::NewTab {
                    url: Some("https://personal.example/".into()),
                    ..ardia_state::NewTab::default()
                },
            },
        );
        let work = act(
            &mut state,
            Action::CreateProfile {
                name: "Work".into(),
                color: None,
                icon: None,
            },
        )
        .profile
        .expect("a profile");
        act(
            &mut state,
            Action::SwitchProfile {
                window: window.clone(),
                profile: work,
            },
        );
        act(
            &mut state,
            Action::NewTab {
                window: window.clone(),
                tab: ardia_state::NewTab {
                    url: Some("https://video.example/".into()),
                    ..ardia_state::NewTab::default()
                },
            },
        );
        let grouped: Vec<TabId> = ["https://one.example/", "https://two.example/"]
            .into_iter()
            .filter_map(|url| {
                act(
                    &mut state,
                    Action::NewTab {
                        window: window.clone(),
                        tab: ardia_state::NewTab {
                            url: Some(url.into()),
                            ..ardia_state::NewTab::default()
                        },
                    },
                )
                .tab
            })
            .collect();
        act(
            &mut state,
            Action::CreateGroup {
                tabs: grouped,
                name: "Trip".into(),
            },
        );
        let group = state
            .groups
            .values()
            .find(|g| g.window_id == window)
            .map(|g| g.id.clone())
            .expect("a group");
        act(&mut state, Action::CloseGroup { group });
        let work_tabs: Vec<TabId> = state
            .view_tabs(window.as_str(), None)
            .iter()
            .map(|t| t.id.clone())
            .collect();
        act(
            &mut state,
            Action::CloseTabs {
                tabs: work_tabs,
                last_closes_window: true,
            },
        );
        assert_eq!(state.windows[&window].profile_id, personal);
        let video = state
            .closed
            .tabs
            .iter()
            .find(|c| c.tab.url == "https://video.example/")
            .map(|c| c.id.clone())
            .expect("the closed video");
        assert!(
            recently_closed_in(&state, Some(&window))
                .iter()
                .any(|(id, _)| *id == video)
        );
        let trip = state
            .closed
            .groups
            .iter()
            .find(|g| g.group.name == "Trip")
            .map(|g| g.id.clone())
            .expect("the closed group");
        assert!(
            recently_closed_groups_in(&state, Some(&window))
                .iter()
                .any(|(id, _)| *id == trip),
            "History's closed groups offer what ⇧⌘T and Clear see"
        );
    }

    fn routed_app() -> std::sync::Arc<crate::AppCoordinator> {
        let store = std::sync::Arc::new(ardia_state::BrowserStore::in_memory(
            BrowserState::from_session(
                ardia_state::persistence::session::SessionData::fresh(Default::default()),
                1_795_000_000_000,
            ),
            ardia_state::ids::IdGen::with_launch("menu-routes"),
        ));
        let engine: std::sync::Arc<dyn ardia_engine::BrowserEngine> =
            std::sync::Arc::new(ardia_engine::MockBrowserEngine::started());
        let app = crate::AppCoordinator::new(
            store,
            engine,
            crate::CoordinatorConfig {
                background: true,
                scratch: true,
                ..crate::CoordinatorConfig::default()
            },
        );
        app.start();
        app.pump();
        let window = app.focused_window().expect("a window");
        app.dispatch_action(Action::NewTab {
            window,
            tab: ardia_state::NewTab {
                url: Some("https://routes.example/".into()),
                ..ardia_state::NewTab::default()
            },
        })
        .expect("a page");
        app.pump();
        app
    }

    fn unrouted(result: &Result<CommandOutcome, String>) -> bool {
        matches!(result, Err(problem) if problem.ends_with("isn't a command") || problem.ends_with("has no handler here"))
    }

    #[test]
    fn every_command_reaches_a_handler_and_app_commands_never_bounce_to_the_window() {
        use ardia_ui::window::command_home::{CommandHome, home};
        let app = routed_app();
        let mut dead = Vec::new();
        let mut bounced = Vec::new();
        for command in Command::ALL.iter().copied() {
            if matches!(command, Command::Quit) || home(command) == CommandHome::Platform {
                continue;
            }
            let id = command.id();
            let result = app.run_command(id, command.spec().variants.first().map(|v| v.arg));
            if unrouted(&result) {
                dead.push(id);
            }
            if home(command) == CommandHome::App && matches!(result, Ok(CommandOutcome::ForUi)) {
                bounced.push(id);
            }
            if let Some(window) = app.focused_window() {
                app.dispatch_quietly(Action::SetPopover {
                    window,
                    popover: None,
                });
            }
            app.pump();
        }
        assert!(dead.is_empty(), "commands with no handler: {dead:?}");
        assert!(
            bounced.is_empty(),
            "app commands sent back to the window, which would loop: {bounced:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn every_menu_item_is_a_command_or_one_the_app_runs_itself() {
        use ardia_engine::macos::menu::MenuContext;
        use ardia_ui::window::command_home::APP_MENU_COMMANDS;
        let bar = native::menu_bar(&MenuContext {
            app_name: "Ardia".into(),
            ..MenuContext::default()
        });
        let app = routed_app();
        let mut missing = Vec::new();
        for item in bar.commands() {
            let id = item.command.as_str();
            if id == "noop" {
                continue;
            }
            let joined = match &item.arg {
                Some(arg) => format!("{id}:{arg}"),
                None => id.to_owned(),
            };
            let known = Command::parse_id(&joined).is_some() || APP_MENU_COMMANDS.contains(&id);
            if !known {
                missing.push(id.to_owned());
                continue;
            }
            if APP_MENU_COMMANDS.contains(&id) && id != "quit" {
                let result = app.run_command(id, item.arg.as_deref());
                if unrouted(&result) {
                    missing.push(id.to_owned());
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "menu items without a handler: {missing:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_tile_pin_item_sits_under_move_to_top_apps_and_hides_when_disabled() {
        use ardia_engine::macos::menu::{MenuContext, MenuItem};
        type Listed = Vec<(String, Option<String>, bool)>;
        fn find(items: &[MenuItem]) -> Option<(usize, Listed)> {
            for item in items {
                if let MenuItem::Submenu(menu) = item
                    && let Some(found) = find(&menu.items)
                {
                    return Some(found);
                }
            }
            let listed: Listed = items
                .iter()
                .filter_map(|item| match item {
                    MenuItem::Command(c) => Some((c.command.clone(), c.arg.clone(), c.hidden)),
                    _ => None,
                })
                .collect();
            listed
                .iter()
                .position(|(command, arg, _)| command == "togglePin" && arg.is_none())
                .map(|at| (at, listed))
        }
        for shown in [false, true] {
            let mut bar = native::menu_bar(&MenuContext::default());
            native::add_tile_pin_item(&mut bar, shown);
            let (at, listed) = bar
                .menus
                .iter()
                .find_map(|menu| find(&menu.items))
                .expect("Move to Top Apps is in the menu bar");
            assert_eq!(
                listed[at + 1],
                ("togglePin".to_owned(), Some("tile".to_owned()), !shown)
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn window_items_reach_the_dispatch_in_the_gpui_menu_and_its_keys() {
        use ardia_engine::macos::menu::MenuContext;
        assert_eq!(
            native::standard_command("performZoom:").as_deref(),
            Some("std:performZoom:")
        );
        assert_eq!(
            native::standard_command("arrangeInFront:").as_deref(),
            Some("std:arrangeWindowsInFront:")
        );
        assert_eq!(native::standard_command("copy:"), None);
        let bar = native::menu_bar(&MenuContext::default());
        let window = crate::shell::gpui_menus(&bar)
            .into_iter()
            .find(|menu| menu.name.as_ref() == "Window")
            .expect("a Window menu");
        let commands: Vec<String> = window
            .items
            .iter()
            .filter_map(|item| match item {
                gpui::MenuItem::Action { action, .. } => action
                    .as_any()
                    .downcast_ref::<crate::shell::MenuCommand>()
                    .map(|c| c.command.clone()),
                _ => None,
            })
            .collect();
        for wanted in [
            "std:performMiniaturize:",
            "std:miniaturizeAll:",
            "std:performZoom:",
            "std:arrangeWindowsInFront:",
        ] {
            assert!(
                commands.iter().any(|c| c == wanted),
                "{wanted} is in the Window menu: {commands:?}"
            );
        }
        let keyed = native::commands_with_keys(&bar);
        assert!(
            keyed
                .iter()
                .any(|(command, _, keys)| command == "std:miniaturizeAll:" && keys == "alt-cmd-m")
        );
        assert!(!keyed.iter().any(|(command, _, _)| command == "std:copy:"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn appkit_shortcuts_become_gpui_keystrokes() {
        use ardia_engine::Modifiers;
        use ardia_engine::macos::menu::Shortcut;
        let shortcut = |key: &str, modifiers: Modifiers| Shortcut::new(key, modifiers);
        assert_eq!(
            native::keystroke(&shortcut("t", Modifiers::COMMAND)).as_deref(),
            Some("cmd-t")
        );
        assert_eq!(
            native::keystroke(&shortcut(
                "\u{F703}",
                Modifiers::OPTION | Modifiers::COMMAND
            ))
            .as_deref(),
            Some("alt-cmd-right")
        );
        assert_eq!(
            native::keystroke(&shortcut("\u{8}", Modifiers::SHIFT | Modifiers::COMMAND)).as_deref(),
            Some("shift-cmd-backspace")
        );
        assert_eq!(
            native::keystroke(&shortcut("\u{F70F}", Modifiers::NONE)).as_deref(),
            Some("f12")
        );
        assert_eq!(
            native::keystroke(&shortcut("-", Modifiers::COMMAND)).as_deref(),
            Some("cmd--")
        );
        let bar = native::menu_bar(&ardia_engine::macos::menu::MenuContext::default());
        let keyed = native::commands_with_keys(&bar);
        assert!(
            keyed
                .iter()
                .any(|(command, _, keys)| command == "newTab" && keys == "cmd-t")
        );
        assert!(
            keyed
                .iter()
                .any(|(command, arg, keys)| command == "selectTab"
                    && arg.as_deref() == Some("1")
                    && keys == "cmd-1")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_menu_commands_keep_their_primary_and_every_resolved_alias() {
        use ardia_engine::macos::menu::MenuContext;
        use ardia_state::shortcuts::{Platform, ShortcutMap, default_sources};

        let map = ShortcutMap::resolve(&default_sources(Platform::Mac, &[]), &Default::default());
        let mut bar = native::menu_bar(&MenuContext::default());
        native::apply_shortcuts(&mut bar, &map);
        assert!(
            bar.shortcut_conflicts().is_empty(),
            "{:?}",
            bar.shortcut_conflicts()
        );
        for id in [
            "back",
            "forward",
            "toggleSidebar",
            "zoomIn",
            "nextTab",
            "previousTab",
            "downloads",
            "focusCommandBar",
            "newTabInGroup",
            "newGroupWithTabs",
            "openSplitPane",
            "openSplitPaneBelow",
            "focusNextPane",
            "focusPreviousPane",
        ] {
            let commands = bar.commands();
            let items: Vec<_> = commands.iter().filter(|item| item.command == id).collect();
            assert!(items.len() > 1, "{id}");
            assert_eq!(items.len(), map.bindings(id).len(), "{id}");
            assert!(!items[0].hidden, "{id}");
            for (index, (item, key)) in items.iter().zip(map.bindings(id)).enumerate() {
                let shortcut = item.shortcut.as_ref().unwrap();
                assert_eq!(shortcut.key, key.key.appkit(), "{id}");
                assert_eq!(
                    native::keystroke(shortcut),
                    ardia_ui::keybindings::keystroke(key),
                    "{id}"
                );
                assert_eq!(item.hidden, index > 0, "{id}");
                assert!(!item.alternate, "{id}");
            }
        }
        let reserved = crate::policy::reserved_chords(&bar);
        for (id, expected) in [("back", false), ("forward", false), ("nextTab", true)] {
            for item in bar.commands().into_iter().filter(|item| item.command == id) {
                let shortcut = item.shortcut.as_ref().unwrap();
                assert_eq!(
                    reserved.contains(&ardia_engine::KeyChord::new(
                        &shortcut.key,
                        ardia_engine::Modifiers(shortcut.modifiers)
                    )),
                    expected,
                    "{id}"
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn custom_keys_replace_aliases_and_can_claim_another_commands_default() {
        use ardia_engine::macos::menu::MenuContext;
        use ardia_state::shortcuts::{
            Platform, Shortcut, ShortcutMap, default_sources, set_override,
        };

        let mut overrides = Default::default();
        for (id, key) in [
            ("back", Some("⌥⌘B")),
            ("forward", None),
            ("downloads", Some("⇧⌘L")),
            ("nextTab", Some("⌥⌘T")),
            ("std:copy:", Some("⌃⌘X")),
        ] {
            set_override(
                &mut overrides,
                id,
                key.and_then(Shortcut::parse_glyphs).as_ref(),
            );
        }
        let mut bar = native::menu_bar(&MenuContext::default());
        native::apply_shortcuts(
            &mut bar,
            &ShortcutMap::resolve(&default_sources(Platform::Mac, &[]), &overrides),
        );
        for (id, expected) in [
            ("back", vec![Some("alt-cmd-b")]),
            ("forward", vec![None]),
            ("downloads", vec![Some("shift-cmd-l")]),
            ("toggleSidebar", vec![Some("cmd-s"), Some("shift-cmd-f")]),
            ("nextTab", vec![Some("alt-cmd-t")]),
            ("newTabInGroup", vec![Some("ctrl-cmd-c")]),
        ] {
            let shortcuts: Vec<_> = bar
                .commands()
                .into_iter()
                .filter(|item| item.command == id)
                .map(|item| item.shortcut.as_ref().and_then(native::keystroke))
                .collect();
            assert_eq!(
                shortcuts.iter().map(Option::as_deref).collect::<Vec<_>>(),
                expected,
                "{id}"
            );
        }
        let copy = native::standard_items(&bar)
            .into_iter()
            .find(|item| item.action == "copy:")
            .unwrap();
        assert_eq!(
            copy.shortcut
                .as_ref()
                .and_then(native::keystroke)
                .as_deref(),
            Some("ctrl-cmd-x")
        );
        assert!(ardia_ui::keybindings::handled_by_platform("std:copy:"));
        assert!(
            bar.shortcut_conflicts().is_empty(),
            "{:?}",
            bar.shortcut_conflicts()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn every_command_reaches_the_menu_bar_once_it_has_a_key() {
        use ardia_engine::macos::menu::MenuContext;
        use ardia_state::shortcuts::{
            Platform, Shortcut, ShortcutMap, default_sources, set_override,
        };

        let sources = default_sources(Platform::Mac, &[ardia_state::ProfileId::new("work")]);
        let key = Shortcut::parse_glyphs("⌃⌥⇧⌘Y").unwrap();
        let keys = ardia_ui::keybindings::keystroke(&key);
        let wrong: Vec<&str> = sources
            .iter()
            .map(|source| source.id.as_str())
            .filter(|id| *id != "tabSwitcher")
            .filter(|id| {
                let mut overrides = Default::default();
                set_override(&mut overrides, id, Some(&key));
                let mut bar = native::menu_bar(&MenuContext::default());
                native::apply_shortcuts(&mut bar, &ShortcutMap::resolve(&sources, &overrides));
                let keyed = |shortcut: &Option<ardia_engine::macos::menu::Shortcut>| {
                    shortcut.as_ref().and_then(native::keystroke) == keys
                };
                let mut rows: Vec<String> = bar
                    .commands()
                    .into_iter()
                    .filter(|item| keyed(&item.shortcut))
                    .map(|item| match (item.command.as_str(), item.arg.as_deref()) {
                        ("quit", None) => "std:quit:".to_owned(),
                        ("closeWindow", None) => "std:closeWindow:".to_owned(),
                        (command, Some(arg)) => format!("{command}:{arg}"),
                        (command, None) => command.to_owned(),
                    })
                    .chain(
                        native::standard_items(&bar)
                            .into_iter()
                            .filter(|item| keyed(&item.shortcut))
                            .map(|item| match item.action.as_str() {
                                "arrangeInFront:" => "std:arrangeWindowsInFront:".to_owned(),
                                action => format!("std:{action}"),
                            }),
                    )
                    .collect();
                rows.dedup();
                rows != [*id]
            })
            .collect();
        assert_eq!(wrong, Vec::<&str>::new());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn duplicate_menu_rows_share_one_hidden_alias_per_key() {
        use ardia_engine::macos::menu::MenuContext;
        use ardia_state::shortcuts::{Platform, Shortcut, ShortcutMap, default_sources};

        let mut sources = default_sources(Platform::Mac, &[]);
        let bookmark = sources
            .iter_mut()
            .find(|source| source.id == "bookmarkPage")
            .unwrap();
        let alias = Shortcut::parse_glyphs("⌃⌘B").unwrap();
        bookmark.keys.extend([alias, alias]);
        let map = ShortcutMap::resolve(&sources, &Default::default());
        let mut bar = native::menu_bar(&MenuContext::default());
        native::apply_shortcuts(&mut bar, &map);
        let items: Vec<_> = bar
            .commands()
            .into_iter()
            .filter(|item| item.command == "bookmarkPage")
            .collect();
        assert_eq!(items.iter().filter(|item| !item.hidden).count(), 2);
        let aliases: Vec<_> = items.iter().filter(|item| item.hidden).collect();
        assert_eq!(aliases.len(), 1);
        assert_eq!(
            aliases[0]
                .shortcut
                .as_ref()
                .and_then(native::keystroke)
                .as_deref(),
            Some("ctrl-cmd-b")
        );
    }
}
