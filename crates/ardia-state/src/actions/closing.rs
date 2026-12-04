use super::*;

pub const CLOSE_ACTIVATED_TAB_ABOVE: &str = "close_activated_tab_above";
pub const CLOSE_TAB_ABOVE_FALLBACKS: &str = "close_tab_above_fallbacks";
pub const CLOSE_ACTIVATED_TAB_BELOW: &str = "close_activated_tab_below";
pub const CLOSE_TAB_BELOW_FALLBACKS: &str = "close_tab_below_fallbacks";

impl Tx<'_> {
    fn close_activation(
        &self,
        w: &BrowserWindow,
        closed: &TabId,
        next: Option<&TabId>,
        gone: &HashSet<TabId>,
    ) -> Option<&'static str> {
        let above = match self.s.settings.after_closing_tab {
            AfterClosingTab::TabAbove => true,
            AfterClosingTab::TabBelow => false,
            AfterClosingTab::PreviouslyActive => return None,
        };
        let split_kept = self.s.split_of(closed.as_str()).is_some_and(|split| {
            split
                .tab_ids()
                .iter()
                .any(|p| !gone.contains(p) && self.s.tabs.contains_key(p))
        });
        if split_kept {
            return None;
        }
        let at = |id: &TabId| w.tab_ids.iter().position(|t| t == id);
        let beside = match (next.and_then(at), at(closed)) {
            (Some(next), Some(closed)) => (next < closed) == above,
            _ => false,
        };
        Some(match (above, beside) {
            (true, true) => CLOSE_ACTIVATED_TAB_ABOVE,
            (true, false) => CLOSE_TAB_ABOVE_FALLBACKS,
            (false, true) => CLOSE_ACTIVATED_TAB_BELOW,
            (false, false) => CLOSE_TAB_BELOW_FALLBACKS,
        })
    }

    pub(super) fn is_asleep(&self, id: &TabId) -> bool {
        self.s
            .tabs
            .get(id)
            .is_some_and(|t| matches!(t.page.kind, PageKind::Asleep | PageKind::Frozen { .. }))
    }

    pub(super) fn successor(
        &self,
        w: &BrowserWindow,
        profile: &ProfileId,
        closed: &TabId,
        gone: &HashSet<TabId>,
    ) -> Option<TabId> {
        if let Some(split) = self.s.split_of(closed.as_str()) {
            let panes = split.tab_ids();
            let eligible: Vec<&TabId> = panes
                .iter()
                .filter(|p| {
                    !gone.contains(*p) && self.s.tabs.get(*p).is_some_and(|t| !t.is_unloaded())
                })
                .collect();
            let other = self.most_recent(self.awake_first(eligible).into_iter());
            if other.is_some() {
                return other;
            }
        }
        let order: Vec<&TabId> = w
            .tab_ids
            .iter()
            .filter(|t| {
                self.s
                    .tabs
                    .get(*t)
                    .is_some_and(|t| &t.profile_id == profile)
            })
            .collect();
        let pinned_closed = self.s.in_pinned_container(closed.as_str());
        let keep = self.keep_top_apps();
        let left: Vec<&TabId> = order
            .iter()
            .copied()
            .filter(|t| !gone.contains(*t))
            .filter(|t| !(keep && self.kept_with_top_app(t)))
            .filter(|t| !self.s.hidden_empty_card(&self.s.tabs[*t]))
            .collect();
        let regular: Vec<&TabId> = left
            .iter()
            .copied()
            .filter(|t| !self.s.in_pinned_container(t.as_str()) || self.s.tabs[*t].holds_page())
            .collect();
        let pool: Vec<&TabId> =
            if self.s.settings.after_closing_tab == AfterClosingTab::PreviouslyActive {
                left.clone()
            } else if !regular.is_empty() || pinned_closed {
                regular
            } else {
                let open: Vec<&TabId> = left
                    .iter()
                    .copied()
                    .filter(|t| !self.s.tabs[*t].is_unloaded())
                    .collect();
                if open.is_empty() { left.clone() } else { open }
            };
        let at = order.iter().position(|t| *t == closed).unwrap_or(0);
        let below: Vec<&TabId> = pool
            .iter()
            .copied()
            .filter(|t| order.iter().position(|o| o == t).unwrap_or(0) > at)
            .collect();
        let above: Vec<&TabId> = pool
            .iter()
            .copied()
            .filter(|t| order.iter().position(|o| o == t).unwrap_or(0) < at)
            .rev()
            .collect();
        match self.s.settings.after_closing_tab {
            AfterClosingTab::TabAbove => above.first().or(below.first()).map(|t| (*t).clone()),
            AfterClosingTab::TabBelow => below.first().or(above.first()).map(|t| (*t).clone()),
            AfterClosingTab::PreviouslyActive => {
                let nearest: Vec<&TabId> = below.iter().chain(above.iter()).copied().collect();
                let awake: Vec<&TabId> = nearest
                    .iter()
                    .copied()
                    .filter(|t| !self.is_asleep(t))
                    .collect();
                let open: Vec<&TabId> = nearest
                    .iter()
                    .copied()
                    .filter(|t| !self.s.tabs[*t].is_unloaded())
                    .collect();
                let pool = if !awake.is_empty() {
                    awake
                } else if !open.is_empty() {
                    open
                } else {
                    nearest
                };
                let seen: Vec<&TabId> = pool
                    .iter()
                    .copied()
                    .filter(|t| !self.s.tabs[*t].unseen)
                    .collect();
                if seen.is_empty() {
                    pool.first().map(|t| (*t).clone())
                } else {
                    seen.iter()
                        .copied()
                        .max_by_key(|t| self.s.tabs[*t].last_active_at)
                        .cloned()
                }
            }
        }
    }

    fn strip_source(
        &self,
        w: &BrowserWindow,
        profile: &ProfileId,
        active: &TabId,
        gone: &HashSet<TabId>,
    ) -> Option<TabId> {
        let detour = w.chrome.strip_detours.get(profile)?;
        let split_pane_survives = self.s.split_of(active.as_str()).is_some_and(|split| {
            let panes = split.tab_ids();
            gone.iter().all(|t| panes.contains(t))
                && panes
                    .iter()
                    .any(|p| !gone.contains(p) && self.s.tabs.contains_key(p))
        });
        if split_pane_survives
            || detour.tab != *active
            || !gone.contains(active)
            || gone.contains(&detour.opener)
            || !crate::strip_mode::returns_to_source(self.s, w.id.as_str())
        {
            return None;
        }
        let source = self.s.tabs.get(&detour.opener)?;
        (source.window_id == w.id
            && source.profile_id == *profile
            && w.tab_ids.contains(&source.id)
            && !self.s.in_pinned_container(source.id.as_str()))
        .then(|| source.id.clone())
    }

    pub(super) fn closed_entry(&self, tab: &Tab, batch: Option<&str>, small: bool) -> ClosedTab {
        let w = self.s.windows.get(&tab.window_id);
        let group = self.s.group_of(tab.id.as_str()).map(|g| g.info());
        let parents = group
            .as_ref()
            .map(|g| {
                groups::ancestors(&self.s.groups, g.id.as_str())
                    .iter()
                    .filter_map(|id| self.s.groups.get(id))
                    .map(|g| g.info())
                    .collect()
            })
            .unwrap_or_default();
        ClosedTab {
            kind: crate::closed::ClosedKind::Tab,
            id: self.ids.entry("ct"),
            tab: tab.snapshot(),
            tab_id: Some(tab.id.clone()),
            restore_from: tab.page.pending_restore().map(str::to_owned),
            close_batch: batch.map(str::to_owned),
            window_id: tab.window_id.clone(),
            index: w
                .and_then(|w| w.tab_ids.iter().position(|t| *t == tab.id))
                .unwrap_or(0),
            profile_index: self
                .s
                .profile_index(&tab.window_id, &tab.profile_id, &tab.id),
            group,
            parents,
            closed_at: self.now,
            pinned_tile: false,
            pin_key: tab.pin_key.clone(),
            small,
            extra: Default::default(),
        }
    }

    pub(super) fn unload_pinned(&mut self, id: &TabId) -> Option<ClosedTab> {
        let tab = self.s.tabs.get(id).cloned()?;
        self.settle_peeks(&HashSet::from([id.clone()]));
        let entry = (tab.page.has_page() && !tab.url.is_empty()).then(|| ClosedTab {
            pinned_tile: true,
            group: None,
            parents: Vec::new(),
            ..self.closed_entry(&tab, None, false)
        });
        let reset = pin_homes::reopens_at_pinned_url(&self.s.settings, &tab);
        let away = pin_homes::away_from_home(&tab);
        if tab.page.has_page() && away {
            self.out.counts.push(if reset {
                (pin_homes::PINNED_CLOSES_BACK_TO_PINNED_URL, 1)
            } else {
                (pin_homes::PINNED_CLOSES_KEPT_LAST_PAGE, 1)
            });
        }
        let home = tab.pinned_url.clone().filter(|_| reset && away);
        let seen = home.as_deref().and_then(|home| {
            self.s.history_of(&tab.profile_id).and_then(|h| {
                h.get(home)
                    .or_else(|| {
                        h.entries()
                            .find(|e| crate::tabs::same_page_key(&e.url, home))
                    })
                    .map(|e| (e.title.clone(), e.favicon.clone()))
            })
        });
        if let Some(t) = self.tab_mut(id) {
            let wake = if home.is_none() {
                t.page
                    .pending_restore()
                    .map(|key| crate::model::restore_id(&TabId::new(key)))
            } else {
                None
            };
            if let Some(home) = home {
                t.url = home;
            }
            if let Some((title, favicon)) = seen {
                t.title = title;
                t.favicon = favicon.or(t.favicon.take());
            }
            t.page = TabPage {
                kind: PageKind::Asleep,
                wake,
                nav: None,
                nav_seq: 0,
                made_by: None,
            };
            t.live = Default::default();
        }
        entry
    }

    fn copy_kept_page(&mut self, kept: &TabId, unloading: &HashSet<TabId>) {
        let Some(kept) = self.s.tabs.get(kept).cloned() else {
            return;
        };
        let copies: Vec<TabId> = self
            .s
            .tabs
            .values()
            .filter(|o| {
                o.id != kept.id
                    && !unloading.contains(&o.id)
                    && o.profile_id == kept.profile_id
                    && o.pin_key() == kept.pin_key()
                    && !o.page.has_page()
                    && o.url != kept.url
            })
            .map(|o| o.id.clone())
            .collect();
        for id in copies {
            let _ = self.edit_tab(&id, Topics::TABS, false, |e| {
                e.url = kept.url.clone();
                e.title = kept.title.clone();
                e.favicon = kept.favicon.clone();
                if matches!(
                    e.page.kind,
                    PageKind::Idle | PageKind::Asleep | PageKind::Frozen { .. }
                ) {
                    e.page.wake = None;
                }
            });
        }
    }

    pub(crate) fn remove_tabs(&mut self, ids: &[TabId], record: bool) -> Vec<ClosedTab> {
        self.remove_tabs_after(ids, record, None)
    }

    pub(super) fn above_group_pick(&self, g: &TabGroup) -> Option<(WindowId, ProfileId, TabId)> {
        let w = self.s.windows.get(&g.window_id)?;
        let was = w.active_tab_ids.get(&g.profile_id)?;
        if !g.tab_ids.contains(was) {
            return None;
        }
        let order: Vec<&TabId> = w
            .tab_ids
            .iter()
            .filter(|t| {
                self.s
                    .tabs
                    .get(*t)
                    .is_some_and(|t| t.profile_id == g.profile_id)
                    && !self.s.in_pinned_container(t.as_str())
            })
            .collect();
        let at = g
            .tab_ids
            .first()
            .and_then(|f| order.iter().position(|t| *t == f));
        let ranked: Vec<&TabId> = match at {
            Some(at) => order[..at]
                .iter()
                .rev()
                .chain(order[at..].iter())
                .copied()
                .collect(),
            None => order,
        };
        let nearest: Vec<&TabId> = ranked
            .into_iter()
            .filter(|t| {
                !g.tab_ids.contains(t) && self.s.tabs.get(*t).is_some_and(|t| !t.is_unloaded())
            })
            .collect();
        let pick = nearest
            .iter()
            .find(|t| !self.is_asleep(t))
            .or(nearest.first())?;
        Some((g.window_id.clone(), g.profile_id.clone(), (*pick).clone()))
    }

    pub(super) fn remove_tabs_after(
        &mut self,
        ids: &[TabId],
        record: bool,
        group_pick: Option<(WindowId, ProfileId, TabId)>,
    ) -> Vec<ClosedTab> {
        let gone: HashSet<TabId> = ids
            .iter()
            .filter(|id| self.s.tabs.contains_key(*id))
            .cloned()
            .collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let batch = (gone.len() > 1).then(|| self.ids.next("batch"));
        let mut closed = Vec::new();
        let windows: Vec<Arc<BrowserWindow>> = self
            .s
            .windows
            .values()
            .filter(|w| w.tab_ids.iter().any(|t| gone.contains(t)))
            .cloned()
            .collect();
        for w in &windows {
            if record {
                for id in w.tab_ids.iter().filter(|t| gone.contains(*t)) {
                    let tab = &self.s.tabs[id];
                    if !tab.url.is_empty() || tab.is_pinned() {
                        closed.push(self.closed_entry(
                            tab,
                            batch.as_deref(),
                            w.kind == WindowKind::LittleArdia,
                        ));
                    }
                }
            }
            let successors: Vec<(ProfileId, Option<TabId>)> = w
                .active_tab_ids
                .iter()
                .filter(|(_, active)| gone.contains(*active))
                .map(|(p, active)| {
                    let picked = group_pick
                        .as_ref()
                        .filter(|(window, profile, _)| *window == w.id && profile == p)
                        .map(|(_, _, tab)| tab.clone());
                    let next = self.strip_source(w, p, active, &gone).or(picked);
                    if next.is_some() {
                        return (p.clone(), next);
                    }
                    let next = self.successor(w, p, active, &gone);
                    if *p == w.profile_id
                        && let Some(field) = self.close_activation(w, active, next.as_ref(), &gone)
                    {
                        self.out.counts.push((field, 1));
                    }
                    (p.clone(), next)
                })
                .collect();
            let returned: Vec<(ProfileId, TabId)> = successors
                .iter()
                .filter_map(|(p, next)| {
                    let next = next.as_ref()?;
                    w.chrome
                        .strip_detours
                        .get(p)
                        .filter(|d| d.opener == *next && gone.contains(&d.tab))
                        .map(|_| (p.clone(), next.clone()))
                })
                .collect();
            if returned.iter().any(|(p, _)| *p == w.profile_id) {
                self.out.counts.push(("tab_strip_returns_to_source", 1));
            }
            if let Some(win) = self.window_mut(&w.id) {
                win.tab_ids.retain(|t| !gone.contains(t));
                win.chrome.selection.retain(|t| !gone.contains(t));
                for (profile, source) in returned {
                    win.chrome.strip_detours.shift_remove(&profile);
                    win.chrome.strip_returns.insert(profile, source);
                }
                for (profile, next) in successors {
                    match next {
                        Some(next) => {
                            win.active_tab_ids.insert(profile, next);
                        }
                        None => {
                            win.active_tab_ids.shift_remove(&profile);
                        }
                    }
                }
            }
        }
        self.settle_peeks(&gone);
        let tabs = Arc::make_mut(&mut self.s.tabs);
        for id in &gone {
            tabs.shift_remove(id);
        }
        let openers: Vec<(TabId, Option<TabId>)> = self
            .s
            .tabs
            .values()
            .filter(|t| t.opener_id.as_ref().is_some_and(|o| gone.contains(o)))
            .map(|t| (t.id.clone(), None))
            .collect();
        for (id, opener) in openers {
            if let Some(t) = self.tab_mut(&id) {
                t.opener_id = opener;
            }
        }
        for id in &gone {
            self.note_tab(id, Topics::TABS, false);
        }
        let groups = groups::leave_groups(&self.s.groups, &gone);
        if groups != *self.s.groups {
            self.set_groups(groups);
        }
        if self
            .s
            .splits
            .values()
            .any(|s| s.tab_ids().iter().any(|t| gone.contains(t)))
        {
            let splits = self.splits_mut();
            let ids: Vec<SplitId> = splits.keys().cloned().collect();
            for sid in ids {
                let view = splits[&sid].clone();
                if !view.tab_ids().iter().any(|t| gone.contains(t)) {
                    continue;
                }
                let rest = view.without_panes(&gone);
                if rest.pane_count() >= 2 {
                    splits.insert(sid, Arc::new(rest));
                } else {
                    splits.shift_remove(&sid);
                }
            }
        }
        for w in &windows {
            if let Some(active) = self
                .s
                .windows
                .get(&w.id)
                .and_then(|w| w.active_tab().cloned())
                && (self.s.tabs.get(&active).is_some_and(|t| t.page.is_asleep())
                    || Some(&active) != w.active_tab())
            {
                self.activate(&active);
            }
        }
        if record && !closed.is_empty() {
            self.closed_mut().push_tabs(closed.iter().cloned());
        }
        closed
    }

    pub(super) fn close_tabs(&mut self, ids: &[TabId], last_closes_window: bool) {
        let front_closed = match ids {
            [only] => self
                .s
                .tabs
                .get(only)
                .and_then(|t| self.s.windows.get(&t.window_id))
                .filter(|w| w.active_tab() == Some(only))
                .map(|w| (w.id.clone(), self.s.tabs.clone())),
            _ => None,
        };
        self.close_tabs_recording(ids, last_closes_window, true);
        let Some((window, before)) = front_closed else {
            return;
        };
        let woke = self
            .s
            .windows
            .get(&window)
            .and_then(|w| w.active_tab())
            .filter(|next| !ids.contains(*next))
            .and_then(|next| before.get(next))
            .is_some_and(|next| next.page.is_asleep());
        if woke {
            self.out.counts.push(("closes_woke_sleeping_tab", 1));
        }
    }

    pub(super) fn close_tabs_closed_elsewhere(&mut self, ids: &[TabId]) {
        let regular: Vec<TabId> = ids
            .iter()
            .filter(|id| self.s.tabs.contains_key(*id) && !self.s.in_pinned_container(id.as_str()))
            .cloned()
            .collect();
        self.close_tabs_recording(&regular, false, true);
    }

    pub(super) fn close_tabs_recording(
        &mut self,
        ids: &[TabId],
        last_closes_window: bool,
        record: bool,
    ) {
        let peeks: Vec<WindowId> = ids
            .iter()
            .filter_map(|id| self.s.tabs.get(id))
            .filter(|t| t.live.peek)
            .map(|t| t.window_id.clone())
            .collect();
        for window in peeks {
            let _ = self.close_peek(&window);
        }
        let (pinned, regular): (Vec<TabId>, Vec<TabId>) = ids
            .iter()
            .filter(|id| self.s.tabs.contains_key(*id))
            .cloned()
            .partition(|id| record && self.s.in_pinned_container(id.as_str()));
        self.close_pinned(&pinned);
        let gone: HashSet<&TabId> = regular.iter().collect();
        let keep = self.keep_top_apps();
        let mut emptied = Vec::new();
        let mut closed_beside_top_apps = 0;
        for w in self.s.windows.values() {
            let view: Vec<&TabId> = w
                .tab_ids
                .iter()
                .filter(|t| {
                    self.s
                        .tabs
                        .get(*t)
                        .is_some_and(|t| t.profile_id == w.profile_id)
                })
                .collect();
            let kept_running = keep
                && view
                    .iter()
                    .any(|t| !gone.contains(t) && self.runs_kept_top_app(t));
            if view.iter().any(|t| gone.contains(t))
                && view.iter().all(|t| {
                    gone.contains(t)
                        || self
                            .s
                            .tabs
                            .get(*t)
                            .is_some_and(|t| self.s.ignored_on_close(t, keep))
                })
            {
                let closing_blank = view
                    .iter()
                    .filter(|t| gone.contains(*t))
                    .all(|t| self.is_empty_card(t));
                let keeps_beside_top_apps = kept_running && !closing_blank;
                let closes = !keeps_beside_top_apps
                    && (last_closes_window || w.kind == WindowKind::LittleArdia);
                let shows_next = closes
                    .then(|| {
                        self.s
                            .profile_shown_after_closing(w, |t| gone.contains(t), closing_blank)
                    })
                    .flatten();
                if closes && kept_running && shows_next.is_none() {
                    closed_beside_top_apps += 1;
                }
                emptied.push((w.id.clone(), closes, shows_next));
            }
        }
        if closed_beside_top_apps > 0 {
            self.out.counts.push((
                "top_app_windows_closed_from_new_tab",
                closed_beside_top_apps,
            ));
        }
        let mut switched = 0;
        for (window, closes, shows_next) in emptied {
            match (closes, shows_next) {
                (true, Some((profile, landing))) => {
                    if self.show_profile_left_open(&window, &profile, &landing) {
                        switched += 1;
                    } else {
                        self.close_window(&window, false);
                    }
                }
                (true, None) => {
                    self.close_window(&window, false);
                }
                (false, _) => {
                    let _ = self.new_tab(&window, NewTab::default());
                }
            }
        }
        self.remove_tabs(&regular, record);
        if switched > 0 {
            self.out
                .counts
                .push(("last_profile_tab_closes_show_next_profile", switched));
        }
    }

    fn show_profile_left_open(
        &mut self,
        window: &WindowId,
        profile: &ProfileId,
        landing: &TabId,
    ) -> bool {
        let Some(emptied) = self.s.windows.get(window).map(|w| w.profile_id.clone()) else {
            return false;
        };
        if let Some(w) = self.window_mut(window) {
            w.active_tab_ids.insert(profile.clone(), landing.clone());
        }
        if self.switch_profile(window, profile).is_err() {
            return false;
        }
        if let Some(w) = self.window_mut(window) {
            w.emptied_profiles
                .retain(|e| e.profile_id != emptied && e.profile_id != *profile);
            w.emptied_profiles.push(crate::windows::EmptiedProfile {
                profile_id: emptied,
                window_id: window.clone(),
            });
        }
        true
    }

    pub(super) fn clean_up_tabs(&mut self, ids: &[TabId]) {
        let ids: Vec<TabId> = ids
            .iter()
            .filter(|id| self.s.tabs.contains_key(*id))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let batch = (ids.len() > 1).then(|| self.ids.next("batch"));
        let mut lists: Vec<(Option<WindowId>, Vec<ClosedTab>)> = Vec::new();
        for tab in ids.iter().filter_map(|id| self.s.tabs.get(id)) {
            let kind = self.s.windows.get(&tab.window_id).map(|w| w.kind);
            let entry =
                self.closed_entry(tab, batch.as_deref(), kind == Some(WindowKind::LittleArdia));
            let list = (kind == Some(WindowKind::Incognito)).then(|| tab.window_id.clone());
            match lists.iter_mut().find(|(owner, _)| *owner == list) {
                Some((_, entries)) => entries.push(entry),
                None => lists.push((list, vec![entry])),
            }
        }
        self.remove_tabs(&ids, false);
        let now = self.now;
        for (private_window, entries) in lists {
            self.closed_mut()
                .push_cleaned_batch(private_window.as_ref(), entries, now);
        }
    }

    pub(super) fn is_tile(&self, id: &TabId) -> bool {
        self.s
            .tabs
            .get(id)
            .is_some_and(|t| t.pin.as_ref().is_some_and(TabPin::is_tile))
    }

    pub(super) fn pinned_panes(&self, ids: &[TabId]) -> Vec<TabId> {
        let mut out = ids.to_vec();
        for id in ids {
            for pane in self
                .s
                .split_of(id.as_str())
                .map(|s| s.tab_ids())
                .unwrap_or_default()
            {
                if self.s.in_pinned_container(pane.as_str()) {
                    push_unique(&mut out, &pane);
                }
            }
        }
        out
    }

    pub(super) fn with_top_app(&self, id: &TabId) -> bool {
        self.pinned_panes(std::slice::from_ref(id))
            .iter()
            .any(|p| self.is_tile(p))
    }

    pub(super) fn kept_with_top_app(&self, id: &TabId) -> bool {
        self.s.in_pinned_container(id.as_str()) && self.with_top_app(id)
    }

    fn runs_in_front(&self, id: &TabId) -> bool {
        self.pinned_panes(std::slice::from_ref(id))
            .iter()
            .any(|pane| {
                self.is_tile(pane) && self.s.tabs.get(pane).is_some_and(|t| t.page.has_page())
            })
    }

    fn runs_kept_top_app(&self, id: &TabId) -> bool {
        self.kept_with_top_app(id)
            && self.s.tabs.get(id).is_some_and(|t| {
                t.page.has_page() || matches!(t.page.kind, crate::model::PageKind::Frozen { .. })
            })
    }

    fn is_empty_card(&self, id: &TabId) -> bool {
        self.s
            .tabs
            .get(id)
            .is_some_and(|t| self.s.is_empty_card_tab(t))
    }

    pub(super) fn most_recent<'t>(&self, ids: impl Iterator<Item = &'t TabId>) -> Option<TabId> {
        let mut best: Option<&TabId> = None;
        for id in ids {
            let Some(tab) = self.s.tabs.get(id) else {
                continue;
            };
            let better = best
                .and_then(|b| self.s.tabs.get(b))
                .is_none_or(|b| (!tab.unseen, tab.last_active_at) > (!b.unseen, b.last_active_at));
            if better {
                best = Some(id);
            }
        }
        best.cloned()
    }

    pub(super) fn awake_first<'t>(&self, ids: Vec<&'t TabId>) -> Vec<&'t TabId> {
        let awake: Vec<&TabId> = ids.iter().copied().filter(|t| !self.is_asleep(t)).collect();
        if awake.is_empty() { ids } else { awake }
    }

    pub(super) fn other_pane(&self, id: &TabId, closing: &HashSet<TabId>) -> Option<TabId> {
        let panes = self
            .s
            .split_of(id.as_str())
            .map(|s| s.tab_ids())
            .unwrap_or_default();
        let eligible: Vec<&TabId> = panes
            .iter()
            .filter(|p| {
                !closing.contains(*p) && self.s.tabs.get(*p).is_some_and(|t| !t.is_unloaded())
            })
            .collect();
        self.most_recent(self.awake_first(eligible).into_iter())
    }

    pub(super) fn last_regular_tab(
        &self,
        w: &BrowserWindow,
        id: &TabId,
        closing: &HashSet<TabId>,
    ) -> Option<TabId> {
        let profile = self.s.tabs.get(id)?.profile_id.clone();
        let candidates: Vec<&TabId> = w
            .tab_ids
            .iter()
            .filter(|t| !closing.contains(*t) && !self.s.in_pinned_container(t.as_str()))
            .filter(|t| self.s.tabs.get(*t).is_some_and(|t| t.profile_id == profile))
            .collect();
        let panes = self
            .s
            .split_of(id.as_str())
            .map(|s| s.tab_ids())
            .unwrap_or_default();
        let partners: Vec<&TabId> = candidates
            .iter()
            .copied()
            .filter(|t| panes.contains(t))
            .collect();
        let awake_partners: Vec<&TabId> = partners
            .iter()
            .copied()
            .filter(|t| !self.is_asleep(t))
            .collect();
        let awake_candidates: Vec<&TabId> = candidates
            .iter()
            .copied()
            .filter(|t| !self.is_asleep(t))
            .collect();
        let pool = if !awake_partners.is_empty() {
            awake_partners
        } else if !awake_candidates.is_empty() {
            awake_candidates
        } else if !partners.is_empty() {
            partners
        } else {
            candidates
        };
        self.most_recent(pool.into_iter())
    }

    fn hidden_in_collapsed_group(&self, tab: &TabId) -> bool {
        let mut at = groups::innermost_group_of(&self.s.groups, tab.as_str());
        let mut hops = 0;
        while let Some(id) = at {
            let Some(group) = self.s.groups.get(&id) else {
                break;
            };
            if group.collapsed
                && !group
                    .shown_tab_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(tab))
            {
                return true;
            }
            hops += 1;
            if hops > self.s.groups.len() {
                break;
            }
            at = group.parent_id.clone();
        }
        false
    }

    fn beside_live_pinned_tab(
        &self,
        w: &BrowserWindow,
        id: &TabId,
        closing: &HashSet<TabId>,
        skip_top_apps: bool,
    ) -> Option<TabId> {
        let above = match self.s.settings.after_closing_tab {
            AfterClosingTab::TabAbove => true,
            AfterClosingTab::TabBelow => false,
            AfterClosingTab::PreviouslyActive => return None,
        };
        let profile = &self.s.tabs.get(id)?.profile_id;
        let same_section_tile = self.is_tile(id);
        let order: Vec<&TabId> = w
            .tab_ids
            .iter()
            .filter(|t| {
                self.s
                    .tabs
                    .get(*t)
                    .is_some_and(|t| &t.profile_id == profile)
                    && self.s.in_pinned_container(t.as_str())
                    && self.is_tile(t) == same_section_tile
            })
            .collect();
        let at = order.iter().position(|t| *t == id)?;
        let eligible = |t: &&TabId, awake_only: bool| {
            !closing.contains(*t)
                && self.s.tabs.get(*t).is_some_and(|tab| tab.holds_page())
                && (!awake_only || !self.is_asleep(t))
                && !(skip_top_apps && self.kept_with_top_app(t))
                && !self.hidden_in_collapsed_group(t)
        };
        let pick = |awake_only: bool| {
            let pick_above = || order[..at].iter().rev().find(|t| eligible(t, awake_only));
            let pick_below = || order[at + 1..].iter().find(|t| eligible(t, awake_only));
            if above {
                pick_above().or_else(pick_below)
            } else {
                pick_below().or_else(pick_above)
            }
        };
        pick(true).or_else(|| pick(false)).map(|t| (*t).clone())
    }

    pub(super) fn last_live_pinned_tab(
        &self,
        w: &BrowserWindow,
        id: &TabId,
        closing: &HashSet<TabId>,
        skip_top_apps: bool,
    ) -> Option<TabId> {
        let profile = self.s.tabs.get(id)?.profile_id.clone();
        let live: Vec<&TabId> = w
            .tab_ids
            .iter()
            .filter(|t| !closing.contains(*t) && self.s.in_pinned_container(t.as_str()))
            .filter(|t| {
                self.s
                    .tabs
                    .get(*t)
                    .is_some_and(|t| t.profile_id == profile && t.holds_page())
            })
            .filter(|t| !(skip_top_apps && self.kept_with_top_app(t)))
            .collect();
        self.most_recent(self.awake_first(live).into_iter())
    }

    pub(super) fn close_pinned(&mut self, asked: &[TabId]) {
        if asked.is_empty() {
            return;
        }
        let keep = self.keep_top_apps();
        let switched_away: Vec<TabId> = if keep {
            let tops: Vec<TabId> = asked
                .iter()
                .filter(|id| self.with_top_app(id))
                .cloned()
                .collect();
            self.pinned_panes(&tops)
        } else {
            Vec::new()
        };
        let leaving: HashSet<TabId> = switched_away.iter().cloned().collect();
        let rest: Vec<TabId> = asked
            .iter()
            .filter(|id| !leaving.contains(*id))
            .cloned()
            .collect();
        let unloading: Vec<TabId> =
            crate::pin_share::with_shared_family(self.s, &self.pinned_panes(&rest))
                .into_iter()
                .filter(|id| {
                    self.s.in_pinned_container(id.as_str())
                        && !leaving.contains(id)
                        && !(keep && self.is_tile(id))
                })
                .collect();
        if unloading.is_empty() && switched_away.is_empty() {
            return;
        }
        let mut closing: HashSet<TabId> = asked.iter().cloned().collect();
        closing.extend(unloading.iter().cloned());
        closing.extend(switched_away.iter().cloned());
        let gone: HashSet<TabId> = unloading
            .iter()
            .chain(switched_away.iter())
            .cloned()
            .collect();
        let windows: Vec<Arc<BrowserWindow>> = self.s.windows.values().cloned().collect();
        let mut unloaded = Vec::new();
        for id in &unloading {
            if let Some(entry) = self.unload_pinned(id) {
                unloaded.push(entry);
            }
        }
        let batch: HashSet<TabId> = unloading.iter().cloned().collect();
        for id in &unloading {
            let keeps = self
                .s
                .tabs
                .get(id)
                .is_some_and(|t| !pin_homes::reopens_at_pinned_url(&self.s.settings, t));
            if keeps {
                self.copy_kept_page(id, &batch);
            }
        }
        if !unloaded.is_empty() {
            self.closed_mut().push_tabs(unloaded);
        }
        let mut planned: Vec<(WindowId, ProfileId, bool, bool, Option<TabId>)> = Vec::new();
        for w in &windows {
            for (profile, active) in w.active_tab_ids.iter().filter(|(_, a)| gone.contains(*a)) {
                let shown = *profile == w.profile_id;
                let count_kept = shown && leaving.contains(active) && self.runs_in_front(active);
                let top_app = self.with_top_app(active);
                let inside_split = self
                    .s
                    .split_of(active.as_str())
                    .is_some_and(|s| s.tab_ids().iter().any(|p| !closing.contains(p)));
                let directional = !inside_split && !(top_app && keep);
                let beside = directional
                    .then(|| self.beside_live_pinned_tab(w, active, &closing, keep))
                    .flatten();
                let row = (!top_app)
                    .then(|| {
                        self.other_pane(active, &closing)
                            .or(beside.clone())
                            .or_else(|| self.last_live_pinned_tab(w, active, &closing, true))
                    })
                    .flatten()
                    .or(beside);
                let replacement = row
                    .or_else(|| self.last_regular_tab(w, active, &closing))
                    .or_else(|| self.last_live_pinned_tab(w, active, &closing, keep));
                planned.push((
                    w.id.clone(),
                    profile.clone(),
                    shown,
                    count_kept,
                    replacement,
                ));
            }
        }
        let leaving_splits: HashSet<TabId> = gone
            .iter()
            .filter(|id| {
                !self
                    .s
                    .split_of(id.as_str())
                    .is_some_and(|s| s.tab_ids().iter().all(|p| gone.contains(p)))
            })
            .cloned()
            .collect();
        let touched: Vec<SplitId> = self
            .s
            .splits
            .values()
            .filter(|s| s.tab_ids().iter().any(|t| leaving_splits.contains(t)))
            .map(|s| s.id.clone())
            .collect();
        for split in touched {
            let rest = self.s.splits[&split].without_panes(&leaving_splits);
            self.replace_split(&split, Some(rest));
        }
        for (window, profile, shown, count_kept, replacement) in planned {
            if count_kept {
                self.out.counts.push(("top_app_closes_kept_running", 1));
            }
            let replacement = match replacement {
                Some(tab) => tab,
                None => match self.new_tab(
                    &window,
                    NewTab {
                        profile: Some(profile.clone()),
                        background: !shown,
                        ..NewTab::default()
                    },
                ) {
                    Ok(tab) => tab,
                    Err(_) => continue,
                },
            };
            if shown {
                self.activate(&replacement);
            } else if let Some(win) = self.window_mut(&window) {
                win.active_tab_ids.insert(profile, replacement);
            }
        }
    }
}
