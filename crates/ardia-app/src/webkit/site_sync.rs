use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ardia_state::model::PageEngine;
use ardia_state::settings::{EngineMode, Settings};
use ardia_state::{ProfileId, TabId};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::LocalBoxFuture;
use parking_lot::Mutex;

use super::site_data::{
    self, Base, CarryPriority, Ledger, PageCookie, bare_domain, cookie_fingerprint, cookie_key,
    cookie_reaches_host, domain_of_key, host_of_origin, needs_carry, site_of_host, touch,
    web_origin, with_ledger,
};
use super::site_gate;
use super::telemetry::{self, SiteDataCarry, SiteDataSkip};
use crate::coordinator::AppCoordinator;
use crate::counted::{Counted, Token, token};

pub const PUSH_DELAY: Duration = Duration::from_millis(400);
pub const SETTLE_PUSH: Duration = Duration::from_millis(3_000);
pub const CHANGE_DEBOUNCE: Duration = Duration::from_millis(300);
pub const UNDER_WAY_POLL: Duration = Duration::from_millis(50);
pub const MAX_CHANGED_DOMAINS: usize = 200;
pub const MAX_KNOWN_SITES: usize = 20;
const RECENT_WEBKIT_VISIT: Duration = Duration::from_secs(5);

pub type Prints = BTreeMap<String, u64>;

pub fn fingerprints(cookies: &[PageCookie]) -> Prints {
    let mut sorted: Vec<&PageCookie> = cookies.iter().collect();
    sorted.sort_by(|a, b| {
        (a.domain.as_str(), a.name.as_str(), a.path.as_str()).cmp(&(
            b.domain.as_str(),
            b.name.as_str(),
            b.path.as_str(),
        ))
    });
    let mut hashers: BTreeMap<String, DefaultHasher> = BTreeMap::new();
    for cookie in sorted {
        let domain = cookie.domain.trim_matches('.').to_lowercase();
        let hasher = hashers.entry(domain).or_default();
        cookie.name.hash(hasher);
        cookie.path.hash(hasher);
        cookie.value.hash(hasher);
        let minutes = if cookie.expires > 0.0 {
            (cookie.expires / 60.0).floor() as i64
        } else {
            -1
        };
        minutes.hash(hasher);
    }
    hashers
        .into_iter()
        .map(|(domain, hasher)| (domain, hasher.finish()))
        .collect()
}

fn cookie_fingerprints(cookies: &[PageCookie]) -> Base {
    cookies
        .iter()
        .map(|cookie| (cookie_key(cookie), cookie_fingerprint(cookie)))
        .collect()
}

pub fn changed_domains(was: &Prints, now: &Prints) -> Vec<String> {
    let all: std::collections::BTreeSet<&String> = was.keys().chain(now.keys()).collect();
    all.into_iter()
        .filter(|domain| was.get(*domain) != now.get(*domain))
        .take(MAX_CHANGED_DOMAINS)
        .cloned()
        .collect()
}

pub fn known_sites(ledger: &Ledger, profile: &str, sites: &[String]) -> Vec<String> {
    let Some(p) = ledger.get(profile) else {
        return Vec::new();
    };
    let mut found: Vec<String> = Vec::new();
    let mut add = |site: &str| {
        if !found.iter().any(|known| known == site) {
            found.push(site.to_owned());
        }
    };
    for site in sites {
        if p.sites.contains_key(site) {
            add(site);
        }
        for (name, entry) in &p.sites {
            if entry.at.get(PageEngine::Webkit).is_some() && entry.hops.contains(site) {
                add(name);
            }
        }
    }
    found.truncate(MAX_KNOWN_SITES);
    found
}

pub fn webkit_in_use(settings: &Settings, ledger: &Ledger, profile: &str) -> bool {
    if !background_carry_enabled(settings) {
        return false;
    }
    settings.engine_mode == EngineMode::Webkit
        || settings
            .website_engines
            .values()
            .any(|engine| *engine == PageEngine::Webkit)
        || ledger.get(profile).is_some_and(|p| {
            p.sites
                .values()
                .any(|entry| entry.at.get(PageEngine::Webkit).is_some())
        })
}

fn needs_webkit_preflight(
    ledger: Option<&site_data::ProfileLedger>,
    site: &str,
    origin: &str,
    open_in_chromium: bool,
) -> bool {
    let entry = ledger.and_then(|ledger| ledger.sites.get(site));
    needs_carry(entry, PageEngine::Webkit, open_in_chromium)
        || ledger.is_some_and(|ledger| {
            let host = host_of_origin(origin);
            ledger
                .cookies
                .keys()
                .any(|key| site_data::cookie_reaches_host(site_data::domain_of_key(key), &host))
                || ledger
                    .storage
                    .get(origin)
                    .is_some_and(|saved| !saved.is_empty())
        })
}

fn background_carry_enabled(settings: &Settings) -> bool {
    settings.engine_switch_carries_site_data && settings.engine_mode != EngineMode::Chromium
}

type WebKitVisit = (String, String);

struct ProvisionalVisit {
    visit: WebKitVisit,
    reconciled: bool,
}

#[derive(Default)]
pub(crate) struct WebKitVisits {
    current: HashMap<TabId, WebKitVisit>,
    provisional_visits: HashMap<TabId, ProvisionalVisit>,
    recent: HashMap<WebKitVisit, Instant>,
    checked: HashMap<WebKitVisit, u64>,
    next_grant: u64,
    revisions: HashMap<String, u64>,
}

impl WebKitVisits {
    fn prune_checked(&mut self, now: Instant) {
        self.recent
            .retain(|_, at| now.saturating_duration_since(*at) < RECENT_WEBKIT_VISIT);
        let retained: HashSet<_> = self
            .current
            .values()
            .chain(self.provisional_visits.values().map(|load| &load.visit))
            .chain(self.recent.keys())
            .collect();
        self.checked.retain(|visit, _| retained.contains(visit));
    }

    fn note(&mut self, tab: &TabId, next: Option<WebKitVisit>, now: Instant) {
        if self.current.get(tab) == next.as_ref() {
            return;
        }
        self.prune_checked(now);
        if let Some(previous) = self.current.remove(tab) {
            self.recent.insert(previous, now);
        }
        if let Some(next) = next {
            let provisional = self
                .provisional_visits
                .get(tab)
                .is_some_and(|load| load.visit == next)
                .then(|| self.provisional_visits.remove(tab))
                .flatten();
            let returning = self.recent.remove(&next).is_some();
            if !self.current.values().any(|visit| visit == &next) {
                if returning {
                    *self.revisions.entry(next.0.clone()).or_default() += 1;
                }
                self.checked.remove(&next);
            }
            if provisional.is_some_and(|load| load.reconciled) && !self.checked.contains_key(&next)
            {
                self.next_grant += 1;
                self.checked.insert(next.clone(), self.next_grant);
            }
            self.current.insert(tab.clone(), next);
        }
    }

    fn begin_load(&mut self, tab: Option<&TabId>, profile: &str, origin: &str, now: Instant) {
        let visit = (profile.to_owned(), origin.to_owned());
        if !self.current.values().any(|current| current == &visit) {
            *self.revisions.entry(profile.to_owned()).or_default() += 1;
            self.checked.remove(&visit);
            self.recent.remove(&visit);
            for load in self
                .provisional_visits
                .values_mut()
                .filter(|load| load.visit == visit)
            {
                load.reconciled = false;
            }
        }
        if let Some(tab) = tab {
            self.provisional_visits.insert(
                tab.clone(),
                ProvisionalVisit {
                    visit,
                    reconciled: false,
                },
            );
        }
        self.prune_checked(now);
    }

    fn finish_load(&mut self, tab: &TabId, now: Instant) {
        if self.provisional_visits.remove(tab).is_some() {
            self.prune_checked(now);
        }
    }

    fn revision(&self, profile: &str) -> u64 {
        self.revisions.get(profile).copied().unwrap_or(0)
    }

    fn record_checked(&mut self, profile: &str, origins: Vec<String>, revision: u64, now: Instant) {
        if revision == self.revision(profile) {
            for origin in origins {
                let visit = (profile.to_owned(), origin);
                for load in self
                    .provisional_visits
                    .values_mut()
                    .filter(|load| load.visit == visit)
                {
                    load.reconciled = true;
                }
                self.checked.entry(visit).or_insert_with(|| {
                    self.next_grant += 1;
                    self.next_grant
                });
            }
            self.prune_checked(now);
        }
    }

    fn active_origins(&self, profile: &str) -> HashMap<String, u64> {
        self.checked_origins(profile, self.current.values())
    }

    fn origins(&self, profile: &str, now: Instant) -> HashMap<String, u64> {
        let recent = self.recent.iter().filter_map(|(visit, at)| {
            (now.saturating_duration_since(*at) < RECENT_WEBKIT_VISIT).then_some(visit)
        });
        self.checked_origins(profile, self.current.values().chain(recent))
    }

    fn checked_origins<'a>(
        &self,
        profile: &str,
        visits: impl Iterator<Item = &'a WebKitVisit>,
    ) -> HashMap<String, u64> {
        visits
            .filter(|visit| visit.0 == profile)
            .filter_map(|visit| {
                self.checked
                    .get(visit)
                    .map(|grant| (visit.1.clone(), *grant))
            })
            .collect()
    }
}

pub(super) fn retain_unchanged_grants(
    sampled: &mut HashMap<String, u64>,
    current: &HashMap<String, u64>,
) {
    sampled.retain(|origin, grant| current.get(origin) == Some(grant));
}

struct ObservedDeletion {
    at: Instant,
    fingerprint: String,
    grants: Arc<HashMap<String, u64>>,
}

struct CookieSnapshot {
    epoch: u64,
    keys: Base,
    prints: Prints,
}

#[derive(Default)]
struct CookieObservations {
    snapshot: Option<CookieSnapshot>,
    in_flight: Option<u64>,
    pending: Option<Counted<CookieObservation>>,
    deletions: BTreeMap<String, ObservedDeletion>,
    unconfirmed_deletions: BTreeMap<String, ObservedDeletion>,
}

struct CookieObservation {
    epoch: u64,
    grants: HashMap<String, u64>,
    announce: bool,
}

impl CookieObservation {
    fn include(&mut self, other: &Self) {
        if self.epoch == other.epoch {
            self.grants.extend(
                other
                    .grants
                    .iter()
                    .map(|(origin, grant)| (origin.clone(), *grant)),
            );
            self.announce |= other.announce;
        }
    }

    fn fingerprint(
        self,
        at: Instant,
        cookies: &[PageCookie],
        grants_at_snapshot: HashMap<String, u64>,
    ) -> CookieUpdate {
        CookieUpdate {
            snapshot: CookieSnapshot {
                epoch: self.epoch,
                keys: cookie_fingerprints(cookies),
                prints: fingerprints(cookies),
            },
            observation: self,
            at,
            grants_at_snapshot,
        }
    }
}

struct CookieUpdate {
    observation: CookieObservation,
    at: Instant,
    snapshot: CookieSnapshot,
    grants_at_snapshot: HashMap<String, u64>,
}

impl CookieObservations {
    fn request(&mut self, observation: CookieObservation) -> Option<CookieObservation> {
        if self.in_flight.is_none() {
            self.in_flight = Some(observation.epoch);
            return Some(observation);
        }
        if let Some(pending) = &mut self.pending
            && pending.get().epoch == observation.epoch
        {
            pending.get_mut().include(&observation);
        } else {
            self.pending = Some(Counted::new(observation));
        }
        None
    }

    fn finish(&mut self, epoch: u64) -> Option<Counted<CookieObservation>> {
        let next = self.pending.take().filter(|next| next.get().epoch == epoch);
        self.in_flight = next.as_ref().map(|next| next.get().epoch);
        next
    }

    fn queued_grants(&self, epoch: u64) -> HashMap<String, u64> {
        self.pending
            .as_ref()
            .map(Counted::get)
            .filter(|pending| pending.epoch == epoch)
            .map_or_else(HashMap::new, |pending| pending.grants.clone())
    }

    fn settle(&mut self, update: CookieUpdate, current: &HashMap<String, u64>) -> Vec<String> {
        let CookieUpdate {
            observation,
            at,
            snapshot,
            grants_at_snapshot,
        } = update;
        let before = self.snapshot.replace(snapshot);
        let Some(before) = before else {
            return Vec::new();
        };
        let snapshot = self.snapshot.as_ref().unwrap();
        let mut changed = if observation.announce {
            changed_domains(&before.prints, &snapshot.prints)
        } else {
            Vec::new()
        };
        if before.epoch != snapshot.epoch {
            self.deletions.clear();
            self.unconfirmed_deletions.clear();
            return changed;
        }
        self.deletions.retain(|key, deletion| {
            !snapshot.keys.contains_key(key)
                && at.saturating_duration_since(deletion.at) < RECENT_WEBKIT_VISIT
        });

        let pending = self
            .pending
            .as_mut()
            .map(Counted::get_mut)
            .filter(|pending| pending.epoch == snapshot.epoch);
        let grants = Arc::new(observation.grants);
        let hosts: Vec<_> = grants.keys().map(|origin| host_of_origin(origin)).collect();
        let pending = pending.map(|next| {
            let mut queued = grants_at_snapshot;
            retain_unchanged_grants(&mut queued, &next.grants);
            let hosts: Vec<_> = queued.keys().map(|origin| host_of_origin(origin)).collect();
            (Arc::new(queued), hosts)
        });

        let shared_grants = pending.as_ref().map_or_else(
            || grants.clone(),
            |(queued, _)| {
                let mut shared = (*grants).clone();
                shared.extend(
                    queued
                        .iter()
                        .map(|(origin, grant)| (origin.clone(), *grant)),
                );
                Arc::new(shared)
            },
        );

        let awaiting_confirmation = std::mem::take(&mut self.unconfirmed_deletions);
        for (key, fingerprint) in before.keys {
            if snapshot.keys.contains_key(&key) {
                continue;
            }
            let domain = domain_of_key(&key);
            if hosts.iter().any(|host| cookie_reaches_host(domain, host)) {
                changed.push(bare_domain(domain));
                self.deletions.insert(
                    key,
                    ObservedDeletion {
                        at,
                        fingerprint,
                        grants: shared_grants.clone(),
                    },
                );
            } else if let Some((queued, hosts)) = &pending
                && hosts.iter().any(|host| cookie_reaches_host(domain, host))
            {
                self.unconfirmed_deletions.insert(
                    key,
                    ObservedDeletion {
                        at,
                        fingerprint,
                        grants: queued.clone(),
                    },
                );
            }
        }
        for (key, deletion) in awaiting_confirmation {
            let domain = domain_of_key(&key);
            if !snapshot.keys.contains_key(&key)
                && at.saturating_duration_since(deletion.at) < RECENT_WEBKIT_VISIT
                && deletion.grants.iter().any(|(origin, grant)| {
                    current.get(origin) == Some(grant)
                        && cookie_reaches_host(domain, &host_of_origin(origin))
                })
            {
                changed.push(bare_domain(domain));
                self.deletions.insert(key, deletion);
            }
        }
        changed.sort_unstable();
        changed.dedup();
        changed.truncate(MAX_CHANGED_DOMAINS);
        changed
    }
}

#[derive(Default)]
struct SyncState {
    hooked: bool,
    next_timer: u64,
    timers: HashMap<String, u64>,
    observations: HashMap<String, CookieObservations>,
    tab_urls: HashMap<TabId, String>,
}

static SYNC: Mutex<Option<SyncState>> = Mutex::new(None);

fn with_sync<T>(run: impl FnOnce(&mut SyncState) -> T) -> T {
    let mut guard = SYNC.lock();
    run(guard.get_or_insert_with(SyncState::default))
}

pub(crate) fn sleeper(delay: Duration) -> oneshot::Receiver<()> {
    crate::counted::sleep_under("ardia-site-sync-timer", delay)
}

pub(super) fn until_carried(key: site_data::CarryKey) -> LocalBoxFuture<'static, SiteDataCarry> {
    async move {
        let began = Instant::now();
        while site_data::carry_under_way(&key) && began.elapsed() < site_data::CARRY_DEADLINE {
            if sleeper(UNDER_WAY_POLL).await.is_err() {
                break;
            }
        }
        SiteDataCarry::default()
    }
    .boxed_local()
}

fn carry_key(profile: &str, site: &str, to: PageEngine) -> String {
    format!("{profile}|{site}|{to:?}")
}

#[derive(Clone)]
pub(super) struct WebKitStoreBinding {
    pub(super) store: String,
    owner: Option<(ProfileId, u64)>,
    page: Option<site_gate::Owner>,
    pub(super) epoch: u64,
}

impl WebKitStoreBinding {
    pub(super) fn new(app: &AppCoordinator, store: String, owner: Option<ProfileId>) -> Self {
        let epoch = site_data::clear_epoch(&store);
        let owner = owner.map(|owner| {
            let binding_epoch = app.webkit_profile_binding_epoch(&owner);
            (owner, binding_epoch)
        });
        Self {
            store,
            owner,
            page: None,
            epoch,
        }
    }

    pub(super) fn owner_id(&self) -> Option<&ProfileId> {
        self.owner.as_ref().map(|(owner, _)| owner)
    }

    pub(super) fn is_current(&self, app: &AppCoordinator) -> bool {
        self.store_is_current(app)
            && self
                .page
                .as_ref()
                .is_none_or(|page| super::page::generation(&page.tab) == Some(page.generation))
    }

    pub(super) fn store_is_current(&self, app: &AppCoordinator) -> bool {
        site_data::clear_epoch(&self.store) == self.epoch
            && match &self.owner {
                Some((owner, epoch)) => {
                    app.webkit_profile_binding_epoch(owner) == *epoch
                        && app.store().read(|state| {
                            state
                                .profiles
                                .get(owner)
                                .is_some_and(|profile| profile.engine_profile() == self.store)
                        })
                }
                None => app.webkit_cookie_profile_exists(&self.store),
            }
    }
}

impl AppCoordinator {
    fn webkit_profile_binding_epoch(&self, profile: &ProfileId) -> u64 {
        self.bridge
            .lock()
            .webkit
            .profile_binding_epochs
            .get(profile)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn advance_webkit_profile_binding_epoch(&self, profile: &ProfileId) {
        *self
            .bridge
            .lock()
            .webkit
            .profile_binding_epochs
            .entry(profile.clone())
            .or_default() += 1;
    }

    pub(crate) fn note_webkit_commit(&self, tab: &TabId, profile: &str, url: &str) {
        let next = web_origin(url).map(|origin| (profile.to_owned(), origin));
        self.bridge
            .lock()
            .webkit
            .committed_sites
            .note(tab, next, Instant::now());
    }

    pub(crate) fn finish_webkit_load(&self, tab: &TabId) {
        self.bridge
            .lock()
            .webkit
            .committed_sites
            .finish_load(tab, Instant::now());
    }

    pub(crate) fn leave_webkit_site(&self, tab: &TabId) {
        let now = Instant::now();
        let mut bridge = self.bridge.lock();
        bridge.webkit.committed_sites.note(tab, None, now);
        bridge.webkit.committed_sites.finish_load(tab, now);
    }

    pub(super) fn active_webkit_origins_with_checked_data(
        &self,
        profile: &str,
    ) -> HashMap<String, u64> {
        self.bridge
            .lock()
            .webkit
            .committed_sites
            .active_origins(profile)
    }

    pub(crate) fn webkit_origins_with_checked_data(&self, profile: &str) -> HashMap<String, u64> {
        self.bridge
            .lock()
            .webkit
            .committed_sites
            .origins(profile, Instant::now())
    }

    pub(crate) fn webkit_restore_revision(&self, profile: &str) -> u64 {
        self.bridge.lock().webkit.committed_sites.revision(profile)
    }

    pub(crate) fn note_webkit_restored(&self, profile: &str, origins: Vec<String>, revision: u64) {
        self.bridge.lock().webkit.committed_sites.record_checked(
            profile,
            origins,
            revision,
            Instant::now(),
        );
    }

    fn carries_site_data_in_background(&self) -> bool {
        background_carry_enabled(&self.store().snapshot().settings)
    }

    pub(super) fn carry_in_background(
        self: &Arc<Self>,
        binding: WebKitStoreBinding,
        site: String,
        to: PageEngine,
        origin: Option<String>,
    ) -> LocalBoxFuture<'static, SiteDataCarry> {
        let deadline = self.clock_now() + site_data::CARRY_DEADLINE;
        let carry = self.carry_for_sync(
            binding,
            site,
            to,
            origin,
            CarryPriority::Background(deadline),
        );
        site_data::with_deadline(carry, site_data::CARRY_DEADLINE, SiteDataCarry::default())
            .boxed_local()
    }

    fn carry_for_sync(
        self: &Arc<Self>,
        binding: WebKitStoreBinding,
        site: String,
        to: PageEngine,
        origin: Option<String>,
        priority: CarryPriority,
    ) -> LocalBoxFuture<'static, SiteDataCarry> {
        let weak = self.weak();
        let still = std::rc::Rc::new(move || {
            weak.upgrade()
                .is_some_and(|app| app.carries_site_data_in_background())
        });
        self.carry_site_while(binding, site, to, origin, Some(still), priority)
    }

    fn site_sync_later(
        &self,
        token: Token,
        delay: Duration,
        job: impl FnOnce(&AppCoordinator) + Send + 'static,
    ) {
        self.later_under("ardia-site-sync", token, delay, job);
    }

    #[cfg(test)]
    pub(crate) fn hook_site_gate_here(&self) {
        with_sync(|sync| sync.hooked = false);
        self.sync_site_data_watch();
    }

    pub(crate) fn sync_site_data_watch(&self) {
        site_gate::set_watching(self.offers_webkit() && self.carries_site_data_in_background());
        let first = with_sync(|sync| !std::mem::replace(&mut sync.hooked, true));
        if !first {
            return;
        }
        let me = self.weak();
        site_gate::set_hook(Some(Arc::new(move |id, profile, origin, owner| {
            let Some(coordinator) = me.upgrade() else {
                return;
            };
            let load = token();
            let began = Instant::now();
            coordinator.post_under(load, move |c| {
                c.on_site_gate(id, profile, origin, owner, began)
            });
        })));
    }

    fn on_site_gate(
        &self,
        id: String,
        profile: String,
        origin: String,
        owner: Option<site_gate::Owner>,
        began: Instant,
    ) {
        if owner
            .as_ref()
            .is_some_and(|owner| super::page::generation(&owner.tab) != Some(owner.generation))
        {
            site_gate::release(&id);
            return;
        }
        let Some(me) = self.weak().upgrade() else {
            site_gate::release(&id);
            return;
        };
        let owner_profile = if let Some(owner) = &owner {
            let Some(profile) = self
                .store()
                .read(|state| state.tabs.get(&owner.tab).map(|tab| tab.profile_id.clone()))
            else {
                site_gate::release(&id);
                return;
            };
            Some(profile)
        } else {
            None
        };
        let mut binding = WebKitStoreBinding::new(self, profile, owner_profile);
        binding.page = owner;
        let timeout = crate::counted::sleep_under(
            "ardia-site-data-gate",
            site_gate::GATE_DEADLINE.saturating_sub(began.elapsed()),
        );
        self.spawn_under(token(), async move {
            me.run_site_gate(binding, origin, began, timeout, || site_gate::release(&id))
                .await;
        });
    }

    pub(super) async fn run_site_gate(
        &self,
        binding: WebKitStoreBinding,
        origin: String,
        began: Instant,
        timeout: impl Future,
        proceed: impl FnOnce(),
    ) {
        let work = async {
            if !self
                .begin_webkit_preflight(&binding, &origin, began + site_gate::GATE_DEADLINE)
                .await
            {
                return None;
            }
            self.watch_webkit_cookies(&binding.store);
            let preflight_began = Instant::now();
            let carry = self
                .prepare_webkit_load(binding, origin, |host| self.learn_domains(vec![host]))
                .await?;
            let left = site_gate::CARRY_DEADLINE.saturating_sub(preflight_began.elapsed());
            Some(site_data::with_deadline(carry.map(|_| true), left, false).await)
        }
        .fuse();
        let done = {
            let timeout = timeout.fuse();
            futures::pin_mut!(work, timeout);
            futures::select_biased! {
                _ = timeout => Some(false),
                done = work => done,
            }
        };
        let elapsed = began.elapsed();
        proceed();
        telemetry::note_site_data_gate(
            elapsed.as_secs_f64() * 1000.0,
            done.is_some(),
            done == Some(false),
        );
        log::debug!("a WebKit load waited {elapsed:?} for its site data");
    }

    pub(super) async fn begin_webkit_preflight(
        &self,
        binding: &WebKitStoreBinding,
        origin: &str,
        expires: Instant,
    ) -> bool {
        let _turn = site_data::enter_storage_write_lane(&binding.store, origin).await;
        if Instant::now() >= expires
            || !self.carries_site_data_in_background()
            || !binding.is_current(self)
        {
            return false;
        }
        self.bridge.lock().webkit.committed_sites.begin_load(
            binding.page.as_ref().map(|owner| &owner.tab),
            &binding.store,
            origin,
            Instant::now(),
        );
        true
    }

    fn prepare_webkit_load(
        &self,
        binding: WebKitStoreBinding,
        origin: String,
        learn: impl FnOnce(String) -> LocalBoxFuture<'static, ()>,
    ) -> LocalBoxFuture<'static, Option<LocalBoxFuture<'static, SiteDataCarry>>> {
        let Some(me) = self.weak().upgrade() else {
            return futures::future::ready(None).boxed_local();
        };
        if !self.carries_site_data_in_background()
            || !binding.is_current(self)
            || web_origin(&origin).is_none()
        {
            return futures::future::ready(None).boxed_local();
        }
        let host = host_of_origin(&origin);
        let learn = learn(host.clone());
        async move {
            learn.await;
            if !me.carries_site_data_in_background() || !binding.is_current(&me) {
                return None;
            }
            let profile = &binding.store;
            if !site_data::knows_host(&host) {
                telemetry::note_site_data_skip(SiteDataSkip::SiteUnresolved);
            }
            let site = site_of_host(&host);
            if site.is_empty() {
                return None;
            }
            let data_dir = me.config().data_dir.clone();
            let open = me.open_in(profile, &site, PageEngine::Chromium);
            let wanted = with_ledger(data_dir.as_deref(), |ledger| {
                needs_webkit_preflight(ledger.get(profile), &site, &origin, open)
            });
            if !wanted {
                let changed = with_ledger(data_dir.as_deref(), |ledger| {
                    touch(
                        ledger,
                        profile,
                        &site,
                        PageEngine::Webkit,
                        site_data::now_ms(),
                        Some(&origin),
                    )
                });
                if changed {
                    site_data::save_soon();
                }
                return None;
            }
            Some(me.carry_for_sync(
                binding,
                site,
                PageEngine::Webkit,
                Some(origin),
                CarryPriority::Foreground,
            ))
        }
        .boxed_local()
    }

    pub(crate) fn carry_soon(&self, profile: &str, site: &str, to: PageEngine, delay: Duration) {
        if !self.carries_site_data_in_background() || !self.webkit_cookie_profile_exists(profile) {
            return;
        }
        let key = carry_key(profile, site, to);
        let id = with_sync(|sync| {
            sync.next_timer += 1;
            let id = sync.next_timer;
            sync.timers.insert(key.clone(), id);
            id
        });
        let profile = profile.to_owned();
        let site = site.to_owned();
        let epoch = site_data::clear_epoch(&profile);
        self.site_sync_later(token(), delay, move |c| {
            if site_data::clear_epoch(&profile) != epoch {
                with_sync(|sync| {
                    if sync.timers.get(&key) == Some(&id) {
                        sync.timers.remove(&key);
                    }
                });
                return;
            }
            let due = with_sync(|sync| {
                if sync.timers.get(&key) == Some(&id) {
                    sync.timers.remove(&key);
                    true
                } else {
                    false
                }
            });
            if !due {
                return;
            }
            if !c.carries_site_data_in_background() {
                return;
            }
            if let Some(me) = c.weak().upgrade() {
                log::debug!("carrying {site}'s sign-ins to {to:?} in the background");
                let binding = WebKitStoreBinding {
                    store: profile,
                    owner: None,
                    page: None,
                    epoch,
                };
                let carry = me.carry_in_background(binding, site, to, None);
                c.spawn_under(token(), async move {
                    carry.await;
                });
            }
        });
    }

    pub(crate) fn note_webkit_page_settled(
        &self,
        tab: &TabId,
        url: &str,
        committed: &str,
        loading: bool,
    ) {
        if loading || url != committed || !self.carries_site_data_in_background() {
            return;
        }
        let state = self.store().snapshot();
        let Some(listed) = state.tab(tab.as_str()) else {
            return;
        };
        if listed.is_incognito() {
            return;
        }
        let Some(origin) = web_origin(url) else {
            return;
        };
        let profile = state.engine_profile(&listed.profile_id);
        let needs_restore = !self
            .bridge
            .lock()
            .webkit
            .committed_sites
            .checked
            .contains_key(&(profile.clone(), origin.clone()));
        log::trace!("{tab} settled on {origin} in {profile:?}");
        self.watch_webkit_cookies(&profile);
        let host = host_of_origin(&origin);
        let learn = self.learn_domains(vec![host.clone()]);
        let me = self.weak();
        self.spawn_under(token(), async move {
            learn.await;
            let site = site_of_host(&host);
            if let Some(me) = me.upgrade()
                && !site.is_empty()
            {
                if needs_restore {
                    me.carry_soon(&profile, &site, PageEngine::Webkit, SETTLE_PUSH);
                }
                me.carry_soon(&profile, &site, PageEngine::Chromium, SETTLE_PUSH);
            }
        });
    }

    pub(crate) fn note_chromium_address(&self, tab: &TabId, url: &str) {
        let fresh = with_sync(|sync| {
            if sync.tab_urls.get(tab).map(String::as_str) == Some(url) {
                false
            } else {
                sync.tab_urls.insert(tab.clone(), url.to_owned());
                true
            }
        });
        if !fresh || !self.carries_site_data_in_background() {
            return;
        }
        let state = self.store().snapshot();
        with_sync(|sync| sync.tab_urls.retain(|t, _| state.tab(t.as_str()).is_some()));
        let Some(listed) = state.tab(tab.as_str()) else {
            return;
        };
        if listed.is_incognito() {
            return;
        }
        let Some(origin) = web_origin(url) else {
            return;
        };
        let profile = state.engine_profile(&listed.profile_id);
        let data_dir = self.config().data_dir.clone();
        let in_use = with_ledger(data_dir.as_deref(), |ledger| {
            webkit_in_use(&state.settings, ledger, &profile)
        });
        if !in_use {
            return;
        }
        let host = host_of_origin(&origin);
        let learn = self.learn_domains(vec![host.clone()]);
        let me = self.weak();
        self.spawn_under(token(), async move {
            learn.await;
            let site = site_of_host(&host);
            if let Some(me) = me.upgrade()
                && !site.is_empty()
            {
                me.carry_soon(&profile, &site, PageEngine::Webkit, SETTLE_PUSH);
            }
        });
    }

    fn webkit_cookie_profile_exists(&self, profile: &str) -> bool {
        self.store().read(|state| {
            state
                .profiles
                .values()
                .any(|entry| entry.engine_profile() == profile)
        })
    }

    fn unwatch_cookie_profile(profile: &str) {
        #[cfg(test)]
        COOKIE_UNWATCH_FIXTURE.with(|fixture| {
            if let Some(unwatch) = fixture.borrow_mut().as_mut() {
                unwatch(profile);
            }
        });
        native::unwatch(profile);
    }

    pub(crate) fn forget_webkit_cookie_profile(&self, profile: &str) {
        if self.webkit_cookie_profile_exists(profile) {
            return;
        }
        site_data::invalidate_profile_epoch(profile);
        with_sync(|sync| {
            sync.observations.remove(profile);
        });
        if self.on_main_thread() {
            Self::unwatch_cookie_profile(profile);
        } else {
            let profile = profile.to_owned();
            self.post(move |c| {
                if !c.webkit_cookie_profile_exists(&profile) {
                    Self::unwatch_cookie_profile(&profile);
                }
            });
        }
    }

    fn request_cookie_observation(
        &self,
        profile: &str,
        announce: bool,
    ) -> Option<CookieObservation> {
        let observation = CookieObservation {
            epoch: site_data::clear_epoch(profile),
            grants: if announce {
                self.active_webkit_origins_with_checked_data(profile)
            } else {
                HashMap::new()
            },
            announce,
        };
        with_sync(|sync| {
            if !self.webkit_cookie_profile_exists(profile) {
                return None;
            }
            sync.observations
                .entry(profile.to_owned())
                .or_default()
                .request(observation)
        })
    }

    fn queued_cookie_grants(&self, profile: &str, epoch: u64) -> Option<HashMap<String, u64>> {
        with_sync(|sync| {
            let book = sync.observations.get(profile)?;
            (book.in_flight == Some(epoch)).then(|| book.queued_grants(epoch))
        })
    }

    fn finish_cookie_observation(
        &self,
        profile: &str,
        read_epoch: u64,
        update: Option<CookieUpdate>,
    ) -> Option<(Vec<String>, Option<Counted<CookieObservation>>)> {
        let epoch = site_data::clear_epoch(profile);
        let current = self.webkit_origins_with_checked_data(profile);
        let update = update
            .filter(|update| update.observation.epoch == epoch)
            .map(|mut update| {
                retain_unchanged_grants(&mut update.observation.grants, &current);
                update
            });
        with_sync(|sync| {
            let book = sync.observations.get_mut(profile)?;
            if book.in_flight != Some(read_epoch) {
                return None;
            }
            let changed = update.map_or_else(Vec::new, |update| book.settle(update, &current));
            Some((changed, book.finish(epoch)))
        })
    }

    fn settle_webkit_cookies(
        &self,
        profile: &str,
        read_epoch: u64,
        update: Option<CookieUpdate>,
        schedule_carry: bool,
    ) {
        let Some((changed, next)) = self.finish_cookie_observation(profile, read_epoch, update)
        else {
            return;
        };
        if !changed.is_empty() && schedule_carry {
            log::debug!("WebKit cookies changed for {} domains", changed.len());
            self.on_site_cookies_changed(profile.to_owned(), changed);
        }
        if let Some(next) = next {
            next.run(|observation| self.refresh_webkit_cookies(profile.to_owned(), observation));
        }
    }

    pub(super) fn observed_cookie_deletions(
        &self,
        profile: &str,
        epoch: u64,
        base: &Base,
        current: &HashMap<String, u64>,
    ) -> HashMap<String, Arc<HashMap<String, u64>>> {
        let now = Instant::now();
        with_sync(|sync| {
            let Some(book) = sync.observations.get_mut(profile) else {
                return HashMap::new();
            };
            if book
                .snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.epoch != epoch)
            {
                return HashMap::new();
            }
            book.deletions.retain(|_, deletion| {
                now.saturating_duration_since(deletion.at) < RECENT_WEBKIT_VISIT
            });
            book.deletions
                .iter()
                .filter(|(key, deletion)| {
                    base.get(*key) == Some(&deletion.fingerprint)
                        && deletion.grants.iter().any(|(origin, grant)| {
                            current.get(origin) == Some(grant)
                                && cookie_reaches_host(domain_of_key(key), &host_of_origin(origin))
                        })
                })
                .map(|(key, deletion)| (key.clone(), deletion.grants.clone()))
                .collect()
        })
    }

    #[cfg(test)]
    pub(super) fn hold_cookie_observation<'a>(
        &'a self,
        profile: &'a str,
    ) -> impl FnOnce(&[PageCookie]) + 'a {
        let observation = self.request_cookie_observation(profile, true).unwrap();
        move |cookies| {
            let epoch = observation.epoch;
            let Some(queued_grants) = self.queued_cookie_grants(profile, epoch) else {
                return;
            };
            let update = observation.fingerprint(Instant::now(), cookies, queued_grants);
            self.settle_webkit_cookies(profile, epoch, Some(update), false);
        }
    }

    fn on_site_cookies_changed(&self, profile: String, domains: Vec<String>) {
        if !self.carries_site_data_in_background() {
            return;
        }
        let bare: Vec<String> = domains.iter().map(|d| bare_domain(d)).collect();
        let learn = self.learn_domains(bare.clone());
        let me = self.weak();
        self.spawn_under(token(), async move {
            learn.await;
            let Some(me) = me.upgrade() else {
                return;
            };
            let data_dir = me.config().data_dir.clone();
            let resolved: Vec<String> = bare.iter().map(|domain| site_of_host(domain)).collect();
            let sites = with_ledger(data_dir.as_deref(), |ledger| {
                known_sites(ledger, &profile, &resolved)
            });
            log::trace!("{bare:?} changed in {profile:?}, pushing {sites:?}");
            for site in sites {
                me.carry_soon(
                    &profile,
                    &site,
                    PageEngine::Chromium,
                    CHANGE_DEBOUNCE + PUSH_DELAY,
                );
            }
        });
    }

    pub(crate) fn watch_webkit_cookies(&self, profile: &str) {
        if !self.carries_site_data_in_background()
            || site_gate::private_profile(profile)
            || !self.webkit_cookie_profile_exists(profile)
        {
            return;
        }
        if native::watch(self.weak(), profile) {
            self.queue_cookie_observation(profile.to_owned(), false);
        }
    }

    fn cookies_changed_in(&self, profile: String) {
        if self.carries_site_data_in_background() {
            self.queue_cookie_observation(profile, true);
        }
    }

    pub(super) fn queue_cookie_observation(&self, profile: String, announce: bool) {
        if let Some(observation) = self.request_cookie_observation(&profile, announce) {
            self.refresh_webkit_cookies(profile, observation);
        }
    }

    fn refresh_webkit_cookies(&self, profile: String, observation: CookieObservation) {
        if !self.webkit_cookie_profile_exists(&profile) {
            return;
        }
        let me = self.weak();
        let reading = profile.clone();
        let refresh = token();
        let epoch = observation.epoch;
        if native::read_all(&reading, move |cookies| {
            if let Some(coordinator) = me.upgrade() {
                let at = Instant::now();
                let Some(queued_grants) = coordinator.queued_cookie_grants(&profile, epoch) else {
                    return;
                };
                let posted = refresh.clone();
                let fallback = profile.clone();
                let app = coordinator.clone();
                let spawned =
                    crate::counted::thread_under("ardia-cookie-fingerprints", refresh, move || {
                        let update = observation.fingerprint(at, &cookies, queued_grants);
                        app.post_under(posted, move |c| {
                            c.settle_webkit_cookies(&profile, epoch, Some(update), true);
                        });
                    });
                if let Err(problem) = spawned {
                    coordinator.settle_webkit_cookies(&fallback, epoch, None, true);
                    log::debug!("cookie fingerprints didn't start: {problem}");
                }
            }
        }) {
            return;
        }
        self.settle_webkit_cookies(&reading, epoch, None, true);
    }
}

#[cfg(test)]
type CookieUnwatchFixture = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    static COOKIE_UNWATCH_FIXTURE: std::cell::RefCell<Option<CookieUnwatchFixture>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(any(target_os = "macos", test))]
struct CookieStoreWatch<S> {
    store: S,
    profiles: HashSet<String>,
}

#[cfg(any(target_os = "macos", test))]
fn watch_cookie_store<S>(
    stores: &mut HashMap<usize, CookieStoreWatch<S>>,
    key: usize,
    profile: &str,
    store: impl FnOnce() -> S,
) -> (bool, bool) {
    match stores.entry(key) {
        std::collections::hash_map::Entry::Occupied(mut watched) => {
            (watched.get_mut().profiles.insert(profile.to_owned()), false)
        }
        std::collections::hash_map::Entry::Vacant(watched) => {
            watched.insert(CookieStoreWatch {
                store: store(),
                profiles: HashSet::from([profile.to_owned()]),
            });
            (true, true)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn unwatch_cookie_store<S>(
    stores: &mut HashMap<usize, CookieStoreWatch<S>>,
    profile: &str,
) -> Option<S> {
    let key = stores.iter_mut().find_map(|(key, watched)| {
        (watched.profiles.remove(profile) && watched.profiles.is_empty()).then_some(*key)
    })?;
    stores.remove(&key).map(|watched| watched.store)
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Weak;

    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_web_kit::{WKHTTPCookieStore, WKHTTPCookieStoreObserver};

    use super::{CookieStoreWatch, unwatch_cookie_store, watch_cookie_store};
    use crate::coordinator::AppCoordinator;
    use crate::webkit::site_data::{PageCookie, native as cookies};

    pub struct WatchIvars {
        coordinator: Weak<AppCoordinator>,
        stores: RefCell<HashMap<usize, CookieStoreWatch<Retained<WKHTTPCookieStore>>>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "ArdiaGpuiWebKitCookieWatch"]
        #[ivars = WatchIvars]
        pub struct CookieWatch;

        unsafe impl NSObjectProtocol for CookieWatch {}

        unsafe impl WKHTTPCookieStoreObserver for CookieWatch {
            #[unsafe(method(cookiesDidChangeInCookieStore:))]
            unsafe fn changed(&self, cookie_store: &WKHTTPCookieStore) {
                let key = cookie_store as *const WKHTTPCookieStore as usize;
                let profiles = self
                    .ivars()
                    .stores
                    .borrow()
                    .get(&key)
                    .map(|watched| watched.profiles.clone());
                if let (Some(profiles), Some(coordinator)) =
                    (profiles, self.ivars().coordinator.upgrade())
                {
                    for profile in profiles {
                        coordinator.cookies_changed_in(profile);
                    }
                }
            }
        }
    );

    thread_local! {
        static WATCH: RefCell<Option<Retained<CookieWatch>>> = const { RefCell::new(None) };
    }

    fn watcher(coordinator: Weak<AppCoordinator>) -> Option<Retained<CookieWatch>> {
        let mtm = MainThreadMarker::new()?;
        Some(WATCH.with(|watch| {
            watch
                .borrow_mut()
                .get_or_insert_with(|| {
                    let this = CookieWatch::alloc(mtm).set_ivars(WatchIvars {
                        coordinator,
                        stores: RefCell::new(HashMap::new()),
                    });
                    unsafe { msg_send![super(this), init] }
                })
                .clone()
        }))
    }

    pub fn watch(coordinator: Weak<AppCoordinator>, profile: &str) -> bool {
        let Some(cookie_store) = cookies::cookie_store(profile) else {
            return false;
        };
        let Some(watch) = watcher(coordinator) else {
            return false;
        };
        let key = Retained::as_ptr(&cookie_store) as usize;
        let (registered, first) =
            watch_cookie_store(&mut watch.ivars().stores.borrow_mut(), key, profile, || {
                cookie_store.clone()
            });
        if first {
            unsafe { cookie_store.addObserver(ProtocolObject::from_ref(&*watch)) };
        }
        registered
    }

    pub fn unwatch(profile: &str) {
        WATCH.with(|watch| {
            let watch = watch.borrow().clone();
            if let Some(watch) = watch {
                let store = unwatch_cookie_store(&mut watch.ivars().stores.borrow_mut(), profile);
                if let Some(store) = store {
                    unsafe { store.removeObserver(ProtocolObject::from_ref(&*watch)) };
                }
            }
        });
    }

    pub fn read_all(profile: &str, done: impl FnOnce(Vec<PageCookie>) + 'static) -> bool {
        let Some(cookie_store) = cookies::cookie_store(profile) else {
            return false;
        };
        cookies::every_cookie(&cookie_store, done);
        true
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use std::sync::Weak;

    use crate::coordinator::AppCoordinator;
    use crate::webkit::site_data::PageCookie;

    pub fn watch(_: Weak<AppCoordinator>, _: &str) -> bool {
        false
    }

    pub fn unwatch(_: &str) {}

    pub fn read_all(_: &str, _: impl FnOnce(Vec<PageCookie>) + 'static) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webkit::site_data::SiteEntry;

    fn cookie(domain: &str, name: &str, value: &str) -> PageCookie {
        serde_json::from_value(serde_json::json!({
            "name": name, "value": value, "domain": domain, "path": "/", "expires": 1_900_000_000.0
        }))
        .expect("cookie")
    }

    fn webkit_observer_app(profiles: &[&str]) -> Arc<AppCoordinator> {
        use ardia_state::persistence::session::{LoadOptions, SessionData};
        use ardia_state::{Action, BrowserState, BrowserStore};

        let store = Arc::new(BrowserStore::in_memory(
            BrowserState::from_session(SessionData::fresh(LoadOptions::default()), 0),
            ardia_state::ids::IdGen::with_launch(profiles[0]),
        ));
        let engine = Arc::new(ardia_engine::MockBrowserEngine::started());
        let app = AppCoordinator::new(store, engine, crate::CoordinatorConfig::default());
        for name in profiles {
            app.dispatch_action(Action::CreateProfileAs {
                id: ProfileId::new(name),
                name: (*name).into(),
                color: None,
                icon: None,
            })
            .unwrap();
        }
        app
    }

    #[test]
    fn cookie_observer_drops_in_flight_work_and_detaches_after_the_last_profile_is_deleted() {
        use ardia_state::Action;
        use std::cell::RefCell;
        use std::rc::Rc;

        let profile = "cookie-observer-delete-first";
        let sibling = "cookie-observer-delete-second";
        let app = webkit_observer_app(&[profile, sibling]);

        let watches = Rc::new(RefCell::new(HashMap::new()));
        assert_eq!(
            watch_cookie_store(&mut watches.borrow_mut(), 1, profile, || 42),
            (true, true)
        );
        assert_eq!(
            watch_cookie_store(&mut watches.borrow_mut(), 1, sibling, || 42),
            (true, false)
        );
        let detached = Rc::new(RefCell::new(Vec::new()));
        let registered = watches.clone();
        let removed = detached.clone();
        COOKIE_UNWATCH_FIXTURE.with(|fixture| {
            fixture.replace(Some(Box::new(move |profile| {
                if let Some(store) = unwatch_cookie_store(&mut registered.borrow_mut(), profile) {
                    removed.borrow_mut().push(store);
                }
            })));
        });

        let baseline = [cookie("app.test", "login", "signed-in")];
        app.hold_cookie_observation(profile)(&baseline);
        let active = app.request_cookie_observation(profile, true).unwrap();
        let epoch = active.epoch;
        assert!(app.request_cookie_observation(profile, true).is_none());
        with_sync(|sync| {
            let book = &sync.observations[profile];
            assert!(book.snapshot.is_some());
            assert!(book.pending.is_some());
        });
        let grants = app.queued_cookie_grants(profile, epoch).unwrap();
        let completed = active.fingerprint(Instant::now(), &[], grants);

        app.dispatch_action(Action::DeleteProfile {
            profile: ProfileId::new(profile),
        })
        .unwrap();
        assert!(site_data::clear_epoch(profile) > epoch);
        assert!(app.queued_cookie_grants(profile, epoch).is_none());
        assert!(
            app.finish_cookie_observation(profile, epoch, Some(completed))
                .is_none()
        );
        assert!(app.request_cookie_observation(profile, true).is_none());
        assert!(!with_sync(|sync| sync.observations.contains_key(profile)));
        assert!(detached.borrow().is_empty());
        assert_eq!(
            watches.borrow()[&1].profiles,
            HashSet::from([sibling.to_owned()])
        );

        app.dispatch_action(Action::DeleteProfile {
            profile: ProfileId::new(sibling),
        })
        .unwrap();
        assert_eq!(*detached.borrow(), [42]);
        assert!(watches.borrow().is_empty());
        COOKIE_UNWATCH_FIXTURE.with(|fixture| {
            fixture.take();
        });
    }

    #[test]
    fn cookie_observer_retires_the_old_store_when_the_last_profile_rebinds() {
        use ardia_state::Action;
        use std::cell::RefCell;
        use std::rc::Rc;

        let profile = "cookie-observer-rebound";
        let alias = "cookie-observer-rebound-alias";
        let source = "cookie-observer-rebound-source";
        let app = webkit_observer_app(&[profile, alias, source]);
        app.dispatch_action(Action::ShareProfileData {
            profile: ProfileId::new(alias),
            with: ProfileId::new(profile),
        })
        .unwrap();

        let watches = Rc::new(RefCell::new(HashMap::new()));
        assert_eq!(
            watch_cookie_store(&mut watches.borrow_mut(), 1, profile, || 42),
            (true, true)
        );
        assert_eq!(
            watch_cookie_store(&mut watches.borrow_mut(), 2, source, || 43),
            (true, true)
        );
        let detached = Rc::new(RefCell::new(Vec::new()));
        let registered = watches.clone();
        let removed = detached.clone();
        COOKIE_UNWATCH_FIXTURE.with(|fixture| {
            fixture.replace(Some(Box::new(move |profile| {
                if let Some(store) = unwatch_cookie_store(&mut registered.borrow_mut(), profile) {
                    removed.borrow_mut().push(store);
                }
            })));
        });

        let binding = WebKitStoreBinding::new(&app, profile.into(), Some(ProfileId::new(profile)));
        let epoch = binding.epoch;
        assert!(binding.is_current(&app));
        app.hold_cookie_observation(profile)(&[cookie("app.test", "login", "signed-in")]);
        let active = app.request_cookie_observation(profile, true).unwrap();
        assert!(app.request_cookie_observation(profile, true).is_none());
        let grants = app.queued_cookie_grants(profile, epoch).unwrap();
        let completion = active.fingerprint(Instant::now(), &[], grants);

        app.dispatch_action(Action::ShareProfileData {
            profile: ProfileId::new(profile),
            with: ProfileId::new(source),
        })
        .unwrap();
        assert!(!binding.is_current(&app));
        assert_eq!(site_data::clear_epoch(profile), epoch);
        assert!(with_sync(|sync| sync.observations[profile]
            .snapshot
            .is_some()));
        assert!(detached.borrow().is_empty());

        app.dispatch_quietly(Action::ShareProfileData {
            profile: ProfileId::new(alias),
            with: ProfileId::new(source),
        })
        .expect("the importer can rebind the last profile");
        assert!(site_data::clear_epoch(profile) > epoch);
        assert!(
            app.finish_cookie_observation(profile, epoch, Some(completion))
                .is_none()
        );
        assert!(!with_sync(|sync| sync.observations.contains_key(profile)));
        assert_eq!(*detached.borrow(), [42]);
        assert_eq!(
            watches.borrow()[&2].profiles,
            HashSet::from([source.to_owned()])
        );
        COOKIE_UNWATCH_FIXTURE.with(|fixture| {
            fixture.take();
        });
    }

    #[test]
    fn webkit_preflight_abandons_deleted_profiles_before_ledger_or_store_work() {
        use ardia_state::Action;
        use std::task::Context;

        for (profile, host, needs_carry, delete_during_lookup) in [
            (
                "preflight-deleted-touch",
                "preflight-touch.example",
                false,
                true,
            ),
            (
                "preflight-deleted-read",
                "preflight-read.example",
                true,
                true,
            ),
            (
                "preflight-deleted-carry",
                "preflight-carry.example",
                true,
                false,
            ),
        ] {
            let app = webkit_observer_app(&[profile]);
            let origin = format!("https://{host}");
            if needs_carry {
                let login = cookie(host, "login", "signed-in");
                with_ledger(None, |ledger| {
                    ledger
                        .entry(profile.to_owned())
                        .or_default()
                        .cookies
                        .insert(cookie_key(&login), cookie_fingerprint(&login));
                });
            }
            let binding =
                WebKitStoreBinding::new(&app, profile.into(), Some(ProfileId::new(profile)));
            let (reply, lookup) = oneshot::channel();
            let mut prepare = app.prepare_webkit_load(binding, origin, |requested| {
                assert_eq!(requested, host);
                async move {
                    lookup.await.unwrap();
                    site_data::remember_domain(host, host);
                }
                .boxed_local()
            });
            let delete = || {
                app.dispatch_action(Action::DeleteProfile {
                    profile: ProfileId::new(profile),
                })
                .unwrap();
            };
            let mut cx = Context::from_waker(futures::task::noop_waker_ref());
            assert!(prepare.as_mut().poll(&mut cx).is_pending());
            if delete_during_lookup {
                delete();
            }
            reply.send(()).unwrap();
            let carry = futures::executor::block_on(prepare);
            if delete_during_lookup {
                assert!(carry.is_none());
            } else {
                let carry = carry.expect("the live profile needs a carry");
                delete();
                futures::executor::block_on(carry);
            }
            assert!(!with_ledger(None, |ledger| {
                ledger
                    .get(profile)
                    .is_some_and(|entry| entry.sites.contains_key(host))
            }));
        }
    }

    #[test]
    fn webkit_preflight_rejects_a_profile_rebound_away_and_back_to_a_shared_store() {
        use ardia_state::Action;

        let profile = ProfileId::new("preflight-aba-owner");
        let shared = ProfileId::new("preflight-aba-shared");
        let other = ProfileId::new("preflight-aba-other");
        let app = webkit_observer_app(&[profile.as_str(), shared.as_str(), other.as_str()]);
        let rebind = |target: &ProfileId| {
            app.dispatch_action(Action::ShareProfileData {
                profile: profile.clone(),
                with: target.clone(),
            })
            .unwrap();
        };
        rebind(&shared);
        let store = shared.as_str();
        let binding = WebKitStoreBinding::new(&app, store.into(), Some(profile.clone()));
        let store_epoch = binding.epoch;
        let binding_epoch = app.webkit_profile_binding_epoch(&profile);
        let host = "preflight-aba.example";
        let (reply, lookup) = oneshot::channel();
        let mut prepare = app.prepare_webkit_load(binding, format!("https://{host}"), |_| {
            async move {
                lookup.await.unwrap();
                site_data::remember_domain(host, host);
            }
            .boxed_local()
        });
        let mut cx = std::task::Context::from_waker(futures::task::noop_waker_ref());
        assert!(prepare.as_mut().poll(&mut cx).is_pending());
        rebind(&other);
        rebind(&shared);
        assert_eq!(site_data::clear_epoch(store), store_epoch);
        assert_eq!(app.store().snapshot().engine_profile(&profile), store);
        assert_eq!(
            app.webkit_profile_binding_epoch(&profile),
            binding_epoch + 2
        );
        reply.send(()).unwrap();
        assert!(futures::executor::block_on(prepare).is_none());
        assert!(!with_ledger(None, |ledger| {
            ledger
                .get(store)
                .is_some_and(|entry| entry.sites.contains_key(host))
        }));
    }

    #[test]
    fn an_older_reconciled_load_cannot_restore_a_grant_revoked_by_a_newer_preflight() {
        let mut visits = WebKitVisits::default();
        let active = TabId::new("active");
        let older = TabId::new("older");
        let newer = TabId::new("newer");
        let profile = "personal";
        let origin = "https://a.test";
        let visit = (profile.into(), origin.into());
        let now = Instant::now();
        visits.note(&active, Some(visit.clone()), now);
        visits.begin_load(Some(&older), profile, origin, now);
        let revision = visits.revision(profile);
        visits.record_checked(profile, vec![origin.into()], revision, now);
        assert!(visits.provisional_visits[&older].reconciled);

        visits.note(&active, None, now);
        visits.begin_load(Some(&newer), profile, origin, now);
        assert_ne!(visits.revision(profile), revision);
        visits.note(&older, Some(visit), now);
        assert!(visits.active_origins(profile).is_empty());
        assert!(visits.origins(profile, now).is_empty());
    }

    #[test]
    fn a_reconciled_provisional_commit_starts_a_new_grant_after_the_last_tab_leaves() {
        let mut visits = WebKitVisits::default();
        let active = TabId::new("active");
        let loading = TabId::new("loading");
        let profile = "personal";
        let origin = "https://a.test";
        let visit = (profile.into(), origin.into());
        let now = Instant::now();
        visits.note(&active, Some(visit.clone()), now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        let old_grants = visits.active_origins(profile);
        assert!(old_grants.contains_key(origin));
        visits.begin_load(Some(&loading), profile, origin, now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        visits.note(&active, None, now);
        visits.note(&loading, Some(visit), now);
        let current = visits.active_origins(profile);
        assert!(current.contains_key(origin));
        let mut stale = old_grants;
        retain_unchanged_grants(&mut stale, &current);
        assert!(stale.is_empty());
    }

    #[test]
    fn a_reconciled_provisional_commit_can_publish_after_an_unchecked_peer_commits() {
        let mut visits = WebKitVisits::default();
        let active = TabId::new("active");
        let reconciled = TabId::new("reconciled");
        let unchecked = TabId::new("unchecked");
        let profile = "personal";
        let origin = "https://a.test";
        let visit = (profile.into(), origin.into());
        let now = Instant::now();
        visits.note(&active, Some(visit.clone()), now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        let old = visits.active_origins(profile)[origin];

        visits.begin_load(Some(&reconciled), profile, origin, now);
        visits.begin_load(Some(&unchecked), profile, origin, now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        visits.begin_load(Some(&unchecked), profile, origin, now);
        visits.note(&active, None, now);
        visits.note(&unchecked, Some(visit.clone()), now);
        assert!(!visits.active_origins(profile).contains_key(origin));
        visits.note(&reconciled, Some(visit), now);
        assert_ne!(visits.active_origins(profile)[origin], old);
    }

    #[test]
    fn cookie_observer_retries_an_unconfirmed_absence_after_a_failed_snapshot() {
        let now = Instant::now();
        let grant = HashMap::from([("https://a.test".into(), 1)]);
        let login = cookie("a.test", "login", "signed-in");
        let observation = |grants| CookieObservation {
            epoch: 0,
            grants,
            announce: true,
        };
        for (valid_grant, expired) in [(true, false), (false, false), (true, true)] {
            let mut book = CookieObservations::default();
            let baseline = book.request(observation(HashMap::new())).unwrap();
            book.settle(
                baseline.fingerprint(now, std::slice::from_ref(&login), HashMap::new()),
                &grant,
            );
            assert!(book.finish(0).is_none());

            let first = book.request(observation(HashMap::new())).unwrap();
            assert!(book.request(observation(grant.clone())).is_none());
            let first = first.fingerprint(now, &[], book.queued_grants(0));
            book.settle(first, &grant);
            assert!(book.finish(0).is_some());
            assert!(book.finish(0).is_none());
            assert!(book.deletions.is_empty());

            let retry = book.request(observation(HashMap::new())).unwrap();
            let current = if valid_grant {
                grant.clone()
            } else {
                HashMap::new()
            };
            let at = if expired {
                now + RECENT_WEBKIT_VISIT
            } else {
                now
            };
            book.settle(retry.fingerprint(at, &[], HashMap::new()), &current);
            let key = cookie_key(&login);
            if valid_grant && !expired {
                assert_eq!(book.deletions[&key].at, now);
                assert_eq!(*book.deletions[&key].grants, grant);
            } else {
                assert!(!book.deletions.contains_key(&key));
            }
            assert!(book.unconfirmed_deletions.is_empty());
        }
    }

    #[test]
    fn cookie_observer_confirms_only_absences_with_a_grant_queued_before_the_snapshot() {
        for (cookie_returns, grant_before_snapshot, grant_replaced, grant_revoked) in [
            (false, true, false, false),
            (true, true, false, false),
            (false, false, false, false),
            (false, true, true, false),
            (false, true, false, true),
        ] {
            let mut book = CookieObservations::default();
            let now = Instant::now();
            let login = cookie("a.test", "login", "signed-in");
            let observation = |grants| CookieObservation {
                epoch: 0,
                grants,
                announce: true,
            };
            let baseline = book.request(observation(HashMap::new())).unwrap();
            book.settle(
                baseline.fingerprint(now, std::slice::from_ref(&login), HashMap::new()),
                &HashMap::new(),
            );
            assert!(book.finish(0).is_none());

            let first = book.request(observation(HashMap::new())).unwrap();
            let notified = |grant| observation(HashMap::from([("https://a.test".into(), grant)]));
            if grant_before_snapshot {
                assert!(book.request(notified(1)).is_none());
            }
            let first = first.fingerprint(now, &[], book.queued_grants(0));
            if !grant_before_snapshot || grant_replaced {
                assert!(book.request(notified(2)).is_none());
            }
            book.settle(first, &HashMap::new());
            assert!(book.deletions.is_empty());

            let mut next = book.finish(0).expect("follow-up snapshot");
            if grant_revoked {
                next.get_mut().grants.clear();
            }
            let cookies = if cookie_returns {
                std::slice::from_ref(&login)
            } else {
                &[]
            };
            let current = next.get().grants.clone();
            let changed = next
                .run(|next| book.settle(next.fingerprint(now, cookies, HashMap::new()), &current));
            let signed_out =
                !cookie_returns && grant_before_snapshot && !grant_replaced && !grant_revoked;
            assert_eq!(!changed.is_empty(), cookie_returns || signed_out);
            assert_eq!(book.deletions.contains_key(&cookie_key(&login)), signed_out);
            assert!(book.finish(0).is_none());
        }
    }

    #[test]
    fn cookie_observer_coalesces_a_burst_and_keeps_notified_grants() {
        let mut book = CookieObservations::default();
        let observe = |epoch, grants| CookieObservation {
            epoch,
            grants,
            announce: true,
        };
        let first = book.request(observe(0, HashMap::new())).unwrap();
        assert!(first.grants.is_empty());
        for grant in 1..=100 {
            let origin = if grant % 2 == 0 {
                "https://a.test"
            } else {
                "https://b.test"
            };
            assert!(
                book.request(observe(0, HashMap::from([(origin.into(), grant)])))
                    .is_none()
            );
        }
        assert!(book.request(observe(0, HashMap::new())).is_none());
        let expected = HashMap::from([
            ("https://a.test".into(), 100),
            ("https://b.test".into(), 99),
        ]);
        let next = book
            .finish(0)
            .expect("one follow-up snapshot for the burst");
        assert_eq!(next.get().grants, expected);
        assert!(book.finish(0).is_none());
        assert!(book.request(observe(0, HashMap::new())).is_some());
        assert!(book.request(observe(0, expected)).is_none());
        assert!(book.finish(1).is_none());
        assert!(book.request(observe(1, HashMap::new())).is_some());
    }

    #[test]
    fn fingerprints_group_by_bare_domain_and_notice_value_changes() {
        let before = fingerprints(&[
            cookie(".example.com", "sid", "a"),
            cookie("example.com", "lang", "en"),
            cookie("other.test", "x", "1"),
        ]);
        assert_eq!(before.len(), 2);
        let reordered = fingerprints(&[
            cookie("other.test", "x", "1"),
            cookie("example.com", "lang", "en"),
            cookie(".example.com", "sid", "a"),
        ]);
        assert_eq!(before, reordered);
        let after = fingerprints(&[
            cookie(".example.com", "sid", "b"),
            cookie("example.com", "lang", "en"),
            cookie("other.test", "x", "1"),
        ]);
        assert_eq!(
            changed_domains(&before, &after),
            vec!["example.com".to_owned()]
        );
        let dropped = fingerprints(&[cookie("example.com", "lang", "en")]);
        assert_eq!(
            changed_domains(&before, &dropped),
            vec!["example.com".to_owned(), "other.test".to_owned()]
        );
    }

    #[test]
    fn changed_cookies_push_the_sites_the_ledger_knows() {
        let mut ledger = Ledger::new();
        let profile = ledger.entry("p".into()).or_default();
        profile
            .sites
            .insert("example.com".into(), SiteEntry::default());
        let mut hopped = SiteEntry::default();
        hopped.at.set(PageEngine::Webkit, 5.0);
        hopped.hops.push("auth.test".into());
        profile.sites.insert("app.test".into(), hopped);
        assert_eq!(
            known_sites(&ledger, "p", &["example.com".into()]),
            vec!["example.com".to_owned()]
        );
        assert_eq!(
            known_sites(&ledger, "p", &["auth.test".into()]),
            vec!["app.test".to_owned()]
        );
        assert!(known_sites(&ledger, "q", &["example.com".into()]).is_empty());
    }

    #[test]
    fn chromium_only_leaves_old_webkit_rules_and_visits_out_of_background_sync() {
        let mut settings = Settings {
            engine_mode: EngineMode::Chromium,
            engine_switch_carries_site_data: true,
            ..Settings::default()
        };
        settings
            .website_engines
            .insert("https://past.test".into(), PageEngine::Webkit);
        let mut ledger = Ledger::default();
        let mut entry = SiteEntry::default();
        entry.at.set(PageEngine::Webkit, 1.0);
        ledger
            .entry("work".into())
            .or_default()
            .sites
            .insert("past.test".into(), entry);
        assert!(!background_carry_enabled(&settings));
        assert!(!webkit_in_use(&settings, &ledger, "work"));

        settings.engine_mode = EngineMode::Automatic;
        assert!(webkit_in_use(&settings, &ledger, "work"));
        settings.engine_switch_carries_site_data = false;
        assert!(!webkit_in_use(&settings, &ledger, "work"));
    }

    #[test]
    fn reopening_requests_saved_cookies_or_storage_without_a_chromium_tab_on_that_site() {
        use crate::webkit::site_data::{cookie_fingerprint, cookie_key};

        let site = "example.com";
        let origin = "https://mail.example.com";
        let mut profile = site_data::ProfileLedger::default();
        let entry = profile.sites.entry(site.to_owned()).or_default();
        entry.at.set(PageEngine::Chromium, 1.0);
        entry.carried.set(PageEngine::Webkit, 2.0);
        assert!(!needs_webkit_preflight(Some(&profile), site, origin, false));

        let host_only = cookie("accounts.example.com", "auth", "value");
        profile
            .cookies
            .insert(cookie_key(&host_only), cookie_fingerprint(&host_only));
        assert!(!needs_webkit_preflight(Some(&profile), site, origin, false));

        let shared = cookie(".example.com", "auth", "value");
        profile
            .cookies
            .insert(cookie_key(&shared), cookie_fingerprint(&shared));
        assert!(needs_webkit_preflight(Some(&profile), site, origin, false));

        profile.cookies.clear();
        profile.storage.insert(
            origin.into(),
            BTreeMap::from([("token".into(), "print".into())]),
        );
        assert!(needs_webkit_preflight(Some(&profile), site, origin, false));
    }

    #[test]
    fn a_reopened_webkit_page_cannot_send_a_purge_back_before_restoration() {
        use crate::webkit::site_data::{Base, merge_into};

        let tab = TabId::from("reopened");
        let profile = "work";
        let origin = "https://app.test";
        let visit = (profile.to_owned(), origin.to_owned());
        let now = Instant::now();
        let mut visits = WebKitVisits::default();
        visits.note(&tab, Some(visit.clone()), now);
        visits.record_checked(profile, vec![origin.into()], 0, now);
        visits.note(&tab, None, now);
        visits.begin_load(Some(&tab), profile, origin, now);
        visits.note(&tab, Some(visit), now);

        let old_read_revision = 0;
        visits.record_checked(profile, vec![origin.into()], old_read_revision, now);
        let chromium = Base::from([("session".into(), "retained".into())]);
        let merge = |visits: &WebKitVisits| {
            merge_into(
                &Base::new(),
                &chromium,
                &chromium,
                String::clone,
                |_, _| true,
                |_| visits.origins(profile, now).contains_key(origin),
                |_| true,
            )
        };
        assert!(merge(&visits).drop.is_empty());
        assert_eq!(merge(&visits).held, 1);

        let revision = visits.revision(profile);
        visits.begin_load(None, "personal", origin, now);
        visits.record_checked(profile, vec![origin.into()], revision, now);
        assert_eq!(merge(&visits).drop.len(), 1);
    }

    #[test]
    fn a_snapshot_loses_deletion_authority_when_an_origin_is_reconciled_again() {
        let profile = "work";
        let origin = "https://app.test";
        let other_origin = "https://other.test";
        let tab = TabId::from("reopened");
        let sibling = TabId::from("other");
        let now = Instant::now();
        let mut visits = WebKitVisits::default();
        let visit = (profile.into(), origin.into());
        visits.note(&tab, Some(visit.clone()), now);
        visits.note(&sibling, Some((profile.into(), other_origin.into())), now);
        visits.record_checked(profile, vec![origin.into(), other_origin.into()], 0, now);
        let sampled = visits.origins(profile, now);

        visits.note(&tab, None, now);
        visits.begin_load(Some(&tab), profile, origin, now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        visits.note(&tab, Some(visit), now);

        let current = visits.origins(profile, now);
        assert_ne!(sampled[origin], current[origin]);
        assert_eq!(sampled[other_origin], current[other_origin]);

        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        assert_eq!(current, visits.origins(profile, now));
    }

    #[test]
    fn a_restored_navigation_keeps_its_check_until_it_commits_after_five_seconds() {
        let profile = "work";
        let origin = "https://slow.test";
        let tab = TabId::from("slow");
        let sibling = TabId::from("other");
        let now = Instant::now();
        let later = now + RECENT_WEBKIT_VISIT + Duration::from_secs(1);
        let mut visits = WebKitVisits::default();
        visits.begin_load(Some(&tab), profile, origin, now);
        visits.record_checked(profile, vec![origin.into()], visits.revision(profile), now);
        visits.note(
            &sibling,
            Some((profile.into(), "https://other.test".into())),
            later,
        );
        assert!(!visits.origins(profile, later).contains_key(origin));

        visits.note(&tab, Some((profile.into(), origin.into())), later);
        assert!(visits.origins(profile, later).contains_key(origin));
        assert!(!visits.provisional_visits.contains_key(&tab));

        visits.note(&tab, None, later);
        assert!(visits.origins(profile, later).contains_key(origin));
        assert!(
            !visits
                .origins(profile, later + RECENT_WEBKIT_VISIT)
                .contains_key(origin)
        );
    }

    #[test]
    fn a_cancelled_navigation_drops_its_restoration_check() {
        let profile = "work";
        let origin = "https://slow.test";
        let tab = TabId::from("cancelled");
        let other = TabId::from("next");
        let now = Instant::now();
        let mut visits = WebKitVisits::default();
        visits.begin_load(Some(&tab), profile, origin, now);
        let revision = visits.revision(profile);
        visits.record_checked(profile, vec![origin.into()], revision, now);
        visits.finish_load(&tab, now);
        visits.record_checked(profile, vec![origin.into()], revision, now);
        visits.note(&other, Some((profile.into(), origin.into())), now);
        assert!(!visits.origins(profile, now).contains_key(origin));
        assert!(visits.provisional_visits.is_empty());
    }

    #[test]
    fn a_committed_webkit_hop_can_carry_its_sign_out_briefly_after_replacing_its_page() {
        let mut visits = WebKitVisits::default();
        let tab = TabId::from("popup");
        let now = Instant::now();
        visits.note(
            &tab,
            Some(("work".into(), "accounts.google.com".into())),
            now,
        );
        visits.note(&tab, Some(("work".into(), "app.test".into())), now);
        visits.record_checked(
            "work",
            vec!["accounts.google.com".into(), "app.test".into()],
            0,
            now,
        );
        assert_eq!(
            visits
                .origins("work", now)
                .into_keys()
                .collect::<HashSet<_>>(),
            HashSet::from(["accounts.google.com".into(), "app.test".into()]),
        );
        assert!(visits.origins("personal", now).is_empty());
        assert_eq!(
            visits
                .origins("work", now + RECENT_WEBKIT_VISIT)
                .into_keys()
                .collect::<HashSet<_>>(),
            HashSet::from(["app.test".into()]),
        );

        visits.note(&tab, None, now + RECENT_WEBKIT_VISIT);
        assert!(
            visits
                .origins("work", now + RECENT_WEBKIT_VISIT * 2)
                .is_empty()
        );
    }

    #[test]
    fn webkit_counts_as_in_use_like_the_old_app() {
        let mut settings = Settings::default();
        let mut ledger = Ledger::new();
        assert!(!webkit_in_use(&settings, &ledger, "p"));
        settings
            .website_engines
            .insert("https://a.test".into(), PageEngine::Webkit);
        assert!(webkit_in_use(&settings, &ledger, "p"));
        settings.website_engines.clear();
        let mut entry = SiteEntry::default();
        entry.at.set(PageEngine::Webkit, 1.0);
        ledger
            .entry("p".into())
            .or_default()
            .sites
            .insert("a.test".into(), entry);
        assert!(webkit_in_use(&settings, &ledger, "p"));
        settings.engine_mode = EngineMode::Webkit;
        assert!(webkit_in_use(&settings, &Ledger::new(), "z"));
    }
}

#[cfg(test)]
#[path = "../../tests/chaos_support/site_data.rs"]
mod contract_matrix;
