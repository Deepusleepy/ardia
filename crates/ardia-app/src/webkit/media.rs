use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use ardia_state::TabId;
use ardia_ui::host_data::HostTopics;
use ardia_ui::media::session::MediaCommand;
use serde_json::Value;

use super::services::{self, PageMessage, js_string};
use crate::coordinator::AppCoordinator;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SightAction {
    None,
    Open,
    Close,
    HeldForFullScreen,
    CloseHeldForFullScreen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reported {
    pub close_again: bool,
    pub held_now: bool,
    pub reopened_next_video: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipReport {
    pub active: bool,
    pub unloaded: bool,
    pub ended: bool,
}

pub fn pip_report(data: &Value) -> Option<PipReport> {
    let active = data.get("active")?.as_bool()?;
    let unloaded = match data.get("unloaded") {
        None => false,
        Some(flag) => flag.as_bool()?,
    };
    let ended = match data.get("ended") {
        None => false,
        Some(flag) => flag.as_bool()?,
    };
    Some(PipReport {
        active,
        unloaded,
        ended,
    })
}

pub const PIP_RETURN_POLL_MS: u64 = 16;
pub const PIP_RETURN_MAX_RETRIES: u8 = 15;
pub const NOT_READY_RETRY_MS: u64 = 250;
pub const NOT_READY_MAX_RETRIES: u8 = 8;

pub fn should_defer_pip_close(
    shown_in_window: Option<bool>,
    held_in_full_screen: Option<bool>,
    view_seen: bool,
    pip_open: bool,
    retries: u8,
) -> bool {
    shown_in_window == Some(true)
        && held_in_full_screen.is_none()
        && !view_seen
        && pip_open
        && retries < PIP_RETURN_MAX_RETRIES
}

pub fn full_screen_on(state: isize) -> bool {
    matches!(state, 1 | 2)
}

pub fn tab_in_sight(
    shown_in_window: Option<bool>,
    held_in_full_screen: Option<bool>,
    hosted: bool,
    window_seen: Option<bool>,
    view_seen: impl FnOnce() -> bool,
) -> Option<bool> {
    if let Some(full_screen_window_seen) = held_in_full_screen {
        return Some(full_screen_window_seen);
    }
    match shown_in_window {
        Some(false) => Some(false),
        Some(true) if hosted => window_seen,
        Some(true) => Some(window_seen.unwrap_or_else(view_seen)),
        None => Some(view_seen()),
    }
}

#[derive(Debug, Default)]
pub struct WindowSights {
    seen: HashMap<usize, bool>,
}

impl WindowSights {
    pub fn note(&mut self, window: usize, shows: bool) {
        self.seen.insert(window, shows);
    }

    pub fn forget(&mut self, window: usize) {
        self.seen.remove(&window);
    }

    pub fn seen(&self, window: usize) -> bool {
        self.seen.get(&window).copied().unwrap_or(true)
    }
}

pub const PICTURE_IN_PICTURE_FRAME_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipClose {
    Dismissed,
    Ended,
    Unloaded,
}

pub fn pick_pip_frame(
    automatic: bool,
    selected: Option<&str>,
    awaiting_frame: Option<&str>,
    last_playing_video: Option<&str>,
    playing_videos: &HashSet<String>,
) -> Option<String> {
    if !automatic {
        return selected.map(str::to_owned);
    }
    if let Some(frame) = awaiting_frame
        .filter(|frame| !frame.is_empty())
        .filter(|frame| playing_videos.contains(*frame))
    {
        return Some(frame.to_owned());
    }
    if let Some(frame) = selected.filter(|frame| playing_videos.contains(*frame)) {
        return Some(frame.to_owned());
    }
    if let Some(frame) = last_playing_video.filter(|frame| playing_videos.contains(*frame)) {
        return Some(frame.to_owned());
    }
    if let Some(frame) = playing_videos.iter().next() {
        return Some(frame.clone());
    }
    selected.map(str::to_owned)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoPipAnswer {
    Opened,
    NotReady,
    NothingPlaying,
    Failed,
}

fn auto_pip_answer(answer: Option<&Value>) -> AutoPipAnswer {
    if answer_opened(answer) {
        AutoPipAnswer::Opened
    } else if answer.and_then(Value::as_str) == Some("notReady") {
        AutoPipAnswer::NotReady
    } else if answer.and_then(Value::as_str) == Some("nothingPlaying") {
        AutoPipAnswer::NothingPlaying
    } else {
        AutoPipAnswer::Failed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoPip {
    seen: bool,
    auto_opened: bool,
    reported_active: bool,
    full_screen: bool,
    settling_from_full_screen: bool,
    seen_in_full_screen: bool,
    open_requests: u64,
    held_until_back: bool,
    awaiting_next_play_frame: Option<String>,
    awaiting_next_video_after_end: bool,
    pending_next_video_reopen_request: Option<u64>,
    not_ready_retries: u8,
    close_asked: bool,
    held_while_away: bool,
    cancelled_request: Option<u64>,
    following_tab: Option<TabId>,
    picture_in_picture_frames: HashSet<String>,
}

impl Default for AutoPip {
    fn default() -> Self {
        AutoPip {
            seen: true,
            auto_opened: false,
            reported_active: false,
            full_screen: false,
            settling_from_full_screen: false,
            seen_in_full_screen: false,
            open_requests: 0,
            held_until_back: false,
            awaiting_next_play_frame: None,
            awaiting_next_video_after_end: false,
            pending_next_video_reopen_request: None,
            not_ready_retries: 0,
            close_asked: false,
            held_while_away: false,
            cancelled_request: None,
            following_tab: None,
            picture_in_picture_frames: HashSet::new(),
        }
    }
}

impl AutoPip {
    pub fn opens_over_full_screen(&self) -> bool {
        self.full_screen && self.seen_in_full_screen
    }

    pub fn open_requests(&self) -> u64 {
        self.open_requests
    }

    pub fn held_until_back(&self) -> bool {
        self.held_until_back
    }

    pub fn awaiting_next_play(&self) -> bool {
        self.awaiting_next_play_frame.is_some()
    }

    pub fn awaiting_next_play_frame(&self) -> Option<&str> {
        self.awaiting_next_play_frame
            .as_deref()
            .filter(|frame| !frame.is_empty())
    }

    pub fn active_or_opening(&self) -> bool {
        self.reported_active || self.auto_opened
    }

    pub fn reported_active(&self) -> bool {
        self.reported_active
    }

    pub fn picture_in_picture_frame_count(&self) -> usize {
        self.picture_in_picture_frames.len()
    }

    pub fn picture_in_picture_frames(&self) -> impl Iterator<Item = &str> {
        self.picture_in_picture_frames.iter().map(String::as_str)
    }

    pub fn committed(&mut self) {
        self.auto_opened = false;
        self.cancelled_request = None;
        self.awaiting_next_play_frame = None;
        self.awaiting_next_video_after_end = false;
        self.pending_next_video_reopen_request = None;
        self.not_ready_retries = 0;
    }

    pub fn clear_pending_reopen_for_frame(&mut self, frame: &str) -> bool {
        if self.awaiting_next_play_frame.as_deref() == Some(frame) {
            self.awaiting_next_play_frame = None;
            self.awaiting_next_video_after_end = false;
            self.pending_next_video_reopen_request = None;
            self.not_ready_retries = 0;
            return true;
        }
        false
    }

    pub fn report(&mut self, data: &Value, frame: &str) -> Option<(bool, Reported)> {
        let report = pip_report(data)?;
        if !report.active && report.unloaded {
            self.clear_pending_reopen_for_frame(frame);
        }
        let active = self.picture_in_picture(frame, report.active)?;
        let close = if report.unloaded {
            PipClose::Unloaded
        } else if report.ended {
            PipClose::Ended
        } else {
            PipClose::Dismissed
        };
        Some((
            active,
            self.reported_close_in_frame(active, close, Some(frame)),
        ))
    }

    pub fn page_full_screen(&mut self, on: bool, tab: &TabId) {
        if self.following_tab.as_ref() != Some(tab) {
            self.following_tab = Some(tab.clone());
            self.settling_from_full_screen = false;
        } else if on == self.full_screen {
            return;
        } else {
            self.settling_from_full_screen = !on
                && (self.full_screen || self.settling_from_full_screen)
                && !self.auto_opened
                && !self.reported_active;
        }
        self.full_screen = on;
        self.seen_in_full_screen = false;
    }

    pub fn answered(&mut self, request: u64, opened: bool) {
        self.answered_with_retry(request, opened, false);
    }

    pub fn answered_with_retry(&mut self, request: u64, opened: bool, not_ready: bool) -> bool {
        self.answered_with_retry_in_frame(request, opened, not_ready, None)
    }

    pub fn answered_with_retry_in_frame(
        &mut self,
        request: u64,
        opened: bool,
        not_ready: bool,
        frame: Option<&str>,
    ) -> bool {
        let answer = if opened {
            AutoPipAnswer::Opened
        } else if not_ready {
            AutoPipAnswer::NotReady
        } else {
            AutoPipAnswer::Failed
        };
        self.answered_open_in_frame(request, answer, frame)
    }

    pub fn answered_open_in_frame(
        &mut self,
        request: u64,
        answer: AutoPipAnswer,
        frame: Option<&str>,
    ) -> bool {
        if request != self.open_requests {
            return false;
        }
        if answer == AutoPipAnswer::Opened {
            self.not_ready_retries = 0;
            return false;
        }
        self.auto_opened = false;
        if self.cancelled_request == Some(request) {
            self.cancelled_request = None;
            return false;
        }
        let still_away = !self.seen && !self.reported_active && !self.held_until_back;
        if answer == AutoPipAnswer::NotReady && still_away {
            self.awaiting_next_play_frame = Some(frame.unwrap_or_default().to_owned());
            if self.not_ready_retries < NOT_READY_MAX_RETRIES {
                self.not_ready_retries += 1;
                return true;
            }
            return false;
        }
        if self.pending_next_video_reopen_request == Some(request) {
            self.pending_next_video_reopen_request = None;
            if answer == AutoPipAnswer::NothingPlaying
                && still_away
                && self.awaiting_next_video_after_end
            {
                self.awaiting_next_play_frame = Some(frame.unwrap_or_default().to_owned());
                return false;
            }
            self.awaiting_next_video_after_end = false;
        }
        false
    }

    pub fn sight(
        &mut self,
        now_seen: bool,
        user_in: bool,
        inline: bool,
        enabled: bool,
        playing: bool,
    ) -> SightAction {
        if self.held_until_back {
            if !(now_seen && user_in) {
                return SightAction::None;
            }
            self.held_until_back = false;
        }
        if now_seen && (inline || !self.settling_from_full_screen) {
            self.settling_from_full_screen = false;
            self.held_while_away = false;
            self.seen_in_full_screen = self.full_screen;
            if !self.full_screen {
                self.cancelled_request = None;
            }
        }
        let held = !now_seen
            && ((self.full_screen && !self.seen_in_full_screen) || self.settling_from_full_screen);
        let slipped = held && self.auto_opened;
        let action = self.follow(now_seen || held, enabled, playing);
        if !held || self.held_while_away {
            return action;
        }
        if action == SightAction::Close {
            self.held_while_away = true;
            if !slipped {
                self.close_asked = false;
                return SightAction::None;
            }
            self.cancelled_request = Some(self.open_requests);
            return SightAction::CloseHeldForFullScreen;
        }
        if action != SightAction::None || !enabled || !playing {
            return action;
        }
        self.held_while_away = true;
        SightAction::HeldForFullScreen
    }

    fn follow(&mut self, now_seen: bool, enabled: bool, playing: bool) -> SightAction {
        if now_seen {
            self.awaiting_next_play_frame = None;
            self.awaiting_next_video_after_end = false;
            self.pending_next_video_reopen_request = None;
            self.not_ready_retries = 0;
        }
        if now_seen == self.seen {
            if !now_seen
                && self.awaiting_next_play_frame.is_some()
                && enabled
                && playing
                && !self.reported_active
                && !self.auto_opened
            {
                self.awaiting_next_play_frame = None;
                self.auto_opened = true;
                self.open_requests += 1;
                self.pending_next_video_reopen_request = self
                    .awaiting_next_video_after_end
                    .then_some(self.open_requests);
                return SightAction::Open;
            }
            return SightAction::None;
        }
        self.seen = now_seen;
        if !now_seen {
            if !enabled || !playing || self.reported_active {
                return SightAction::None;
            }
            self.awaiting_next_play_frame = None;
            self.awaiting_next_video_after_end = false;
            self.pending_next_video_reopen_request = None;
            self.auto_opened = true;
            self.open_requests += 1;
            return SightAction::Open;
        }
        if !self.auto_opened && !self.reported_active {
            return SightAction::None;
        }
        self.auto_opened = false;
        self.close_asked = true;
        SightAction::Close
    }

    pub fn note_requested_close(&mut self) {
        if self.reported_active {
            self.close_asked = true;
        }
    }

    pub fn requested_close_failed(&mut self) {
        self.close_asked = false;
    }

    pub fn picture_in_picture(&mut self, frame: &str, active: bool) -> Option<bool> {
        if active {
            if !self.picture_in_picture_frames.contains(frame)
                && self.picture_in_picture_frames.len() >= PICTURE_IN_PICTURE_FRAME_LIMIT
            {
                return None;
            }
            self.picture_in_picture_frames.insert(frame.to_owned());
            self.held_until_back = false;
            return Some(true);
        }
        if !self.picture_in_picture_frames.remove(frame)
            || !self.picture_in_picture_frames.is_empty()
        {
            return None;
        }
        Some(false)
    }

    pub fn reported(&mut self, active: bool, dismissed: bool) -> Reported {
        self.reported_close(
            active,
            if dismissed {
                PipClose::Dismissed
            } else {
                PipClose::Unloaded
            },
        )
    }

    pub fn reported_close(&mut self, active: bool, close: PipClose) -> Reported {
        self.reported_close_in_frame(active, close, None)
    }

    pub fn reported_close_in_frame(
        &mut self,
        active: bool,
        close: PipClose,
        frame: Option<&str>,
    ) -> Reported {
        let mut result = Reported::default();
        if active {
            self.awaiting_next_play_frame = None;
            self.awaiting_next_video_after_end = false;
            self.not_ready_retries = 0;
            if self.pending_next_video_reopen_request.take().is_some() {
                result.reopened_next_video = true;
            }
        }
        if !active && self.reported_active {
            self.auto_opened = false;
            self.cancelled_request = None;
            if !self.close_asked && !self.seen && !self.held_until_back {
                match close {
                    PipClose::Dismissed => {
                        self.held_until_back = true;
                        self.awaiting_next_play_frame = None;
                        self.awaiting_next_video_after_end = false;
                        self.pending_next_video_reopen_request = None;
                        result.held_now = true;
                    }
                    PipClose::Ended => {
                        self.awaiting_next_play_frame = Some(frame.unwrap_or_default().to_owned());
                        self.awaiting_next_video_after_end = true;
                        self.pending_next_video_reopen_request = None;
                    }
                    PipClose::Unloaded => {
                        self.awaiting_next_play_frame = None;
                        self.awaiting_next_video_after_end = false;
                        self.pending_next_video_reopen_request = None;
                        self.not_ready_retries = 0;
                    }
                }
            }
        }
        if active
            && self.cancelled_request == Some(self.open_requests)
            && (self.full_screen || self.settling_from_full_screen)
        {
            self.cancelled_request = None;
            result.close_again = true;
        }
        self.reported_active = active;
        self.close_asked = false;
        result
    }

    pub fn page_gone(&mut self) -> bool {
        let was_active = self.reported_active;
        self.picture_in_picture_frames.clear();
        self.reported_active = false;
        self.auto_opened = false;
        self.awaiting_next_play_frame = None;
        self.awaiting_next_video_after_end = false;
        self.pending_next_video_reopen_request = None;
        self.not_ready_retries = 0;
        self.close_asked = false;
        was_active
    }
}

#[derive(Default)]
struct TabMedia {
    playing: HashSet<String>,
    playing_videos: HashSet<String>,
    last_playing_video_frame: Option<String>,
    rule: AutoPip,
    held_in_sight: bool,
    full_screen_state: isize,
    kept_shown_counted: bool,
    pip_return_retries: u8,
    pip_return_scheduled: bool,
    not_ready_scheduled: bool,
    document_generation: u64,
}

#[derive(Default)]
struct Book {
    tabs: HashMap<TabId, TabMedia>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

fn with_book<R>(run: impl FnOnce(&mut Book) -> R) -> R {
    let mut slot = BOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    run(slot.get_or_insert_with(Book::default))
}

pub fn media_script(action: &str, seconds: f64) -> String {
    let seconds = if seconds.is_finite() { seconds } else { 0.0 };
    format!(
        "window.__ardia && window.__ardia.media({}, {seconds})",
        js_string(action)
    )
}

pub fn pip_script(on: bool, automatic: bool, over_full_screen: bool) -> String {
    format!(
        "window.__ardia ? window.__ardia.pictureInPicture({on}, {automatic}, {over_full_screen}) : false"
    )
}

#[cfg(target_os = "macos")]
mod sight {
    use std::cell::RefCell;
    use std::sync::Once;

    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSString};

    use ardia_state::TabId;

    pub fn seen(tab: &TabId) -> bool {
        let Some(web) = crate::webkit::page::web_of(tab) else {
            return false;
        };
        unsafe {
            let hidden: bool = msg_send![&*web, isHiddenOrHasHiddenAncestor];
            if hidden {
                return false;
            }
            let window: Option<Retained<AnyObject>> = msg_send![&*web, window];
            let Some(window) = window else {
                return false;
            };
            if std::env::var_os("ARDIA_BACKGROUND").is_some_and(|v| !v.is_empty() && v != "0") {
                return true;
            }
            let state: usize = msg_send![&*window, occlusionState];
            let miniaturized: bool = msg_send![&*window, isMiniaturized];
            state & (1 << 1) != 0 && !miniaturized
        }
    }

    pub fn full_screen_state(tab: &TabId) -> isize {
        let Some(web) = crate::webkit::page::web_of(tab) else {
            return 0;
        };
        unsafe {
            let answers: bool = msg_send![&*web, respondsToSelector: objc2::sel!(fullscreenState)];
            if !answers {
                return 0;
            }
            msg_send![&*web, fullscreenState]
        }
    }

    pub fn held_in_full_screen(tab: &TabId, state: isize) -> Option<bool> {
        if state == 0 {
            return None;
        }
        let web = crate::webkit::page::web_of(tab)?;
        unsafe {
            let superview: Option<Retained<AnyObject>> = msg_send![&*web, superview];
            let superview = superview?;
            let class = NSString::from_class(superview.class());
            if class.to_string() == "GPUINativeViewContainer" {
                return None;
            }
            let window: Option<Retained<AnyObject>> = msg_send![&*web, window];
            let Some(window) = window else {
                return Some(false);
            };
            let state: usize = msg_send![&*window, occlusionState];
            Some(state & (1 << 1) != 0)
        }
    }

    unsafe extern "C" {
        fn ardia_pip_user_in_another_app() -> bool;
    }

    pub fn user_in() -> bool {
        !unsafe { ardia_pip_user_in_another_app() }
    }

    type SightChanged = std::rc::Rc<dyn Fn(bool)>;

    thread_local! {
        static SIGHTS: RefCell<super::WindowSights> = RefCell::new(super::WindowSights::default());
        static CHANGED: RefCell<Option<SightChanged>> = const { RefCell::new(None) };
    }

    pub fn full_screen_changed() {
        let changed = CHANGED.with(|changed| changed.borrow().clone());
        if let Some(changed) = changed {
            changed(false);
        }
    }

    fn background() -> bool {
        std::env::var_os("ARDIA_BACKGROUND").is_some_and(|v| !v.is_empty() && v != "0")
    }

    unsafe fn shows(window: *mut AnyObject) -> bool {
        unsafe {
            let visible: bool = msg_send![window, isVisible];
            let miniaturized: bool = msg_send![window, isMiniaturized];
            if !visible || miniaturized {
                return false;
            }
            let state: usize = msg_send![window, occlusionState];
            let style: usize = msg_send![window, styleMask];
            state & (1 << 1) != 0 || style & (1 << 14) != 0
        }
    }

    fn note_window(window: *mut AnyObject) {
        if window.is_null() {
            return;
        }
        let shows = unsafe { shows(window) };
        SIGHTS.with(|sights| sights.borrow_mut().note(window as usize, shows));
    }

    fn note_every_window() {
        let Some(apps) = AnyClass::get(c"NSApplication") else {
            return;
        };
        unsafe {
            let app: *mut AnyObject = msg_send![apps, sharedApplication];
            if app.is_null() {
                return;
            }
            let windows: Option<Retained<NSArray<AnyObject>>> = msg_send![app, windows];
            for window in windows.iter().flat_map(|windows| windows.to_vec()) {
                note_window(Retained::as_ptr(&window).cast_mut());
            }
        }
    }

    pub fn window_seen(handle: ardia_engine::NativeWindowHandle) -> Option<bool> {
        if !crate::acted_full_screen::plausible_object(handle) {
            return None;
        }
        if background() {
            return Some(true);
        }
        let window = handle.0.cast::<AnyObject>();
        let miniaturized: bool = unsafe { msg_send![window, isMiniaturized] };
        if miniaturized {
            return Some(false);
        }
        Some(SIGHTS.with(|sights| sights.borrow().seen(window as usize)))
    }

    pub fn watch(changed: impl Fn(bool) + 'static) {
        static ONCE: Once = Once::new();
        let changed: SightChanged = std::rc::Rc::new(changed);
        CHANGED.with(|slot| {
            slot.borrow_mut().get_or_insert_with(|| changed.clone());
        });
        ONCE.call_once(|| {
            let Some(centers) = AnyClass::get(c"NSNotificationCenter") else {
                return;
            };
            unsafe {
                let center: Retained<AnyObject> = msg_send![centers, defaultCenter];
                for (name, scope) in [
                    ("NSWindowDidChangeOcclusionStateNotification", Scope::Window),
                    ("NSWindowDidMiniaturizeNotification", Scope::Window),
                    ("NSWindowDidDeminiaturizeNotification", Scope::Window),
                    ("NSWindowWillCloseNotification", Scope::Closing),
                    ("NSApplicationDidHideNotification", Scope::App),
                    ("NSApplicationDidUnhideNotification", Scope::App),
                    ("NSApplicationDidResignActiveNotification", Scope::App),
                    (
                        "NSApplicationDidBecomeActiveNotification",
                        Scope::BecameActive,
                    ),
                ] {
                    let changed = changed.clone();
                    let block = RcBlock::new(move |note: *mut AnyObject| {
                        let object: *mut AnyObject = if note.is_null() {
                            std::ptr::null_mut()
                        } else {
                            msg_send![note, object]
                        };
                        match scope {
                            Scope::Window => note_window(object),
                            Scope::Closing => {
                                SIGHTS.with(|sights| sights.borrow_mut().forget(object as usize))
                            }
                            Scope::App | Scope::BecameActive => note_every_window(),
                        }
                        changed(matches!(scope, Scope::BecameActive))
                    });
                    let observer: Option<Retained<AnyObject>> = msg_send![
                        &*center,
                        addObserverForName: &*NSString::from_str(name),
                        object: std::ptr::null::<AnyObject>(),
                        queue: std::ptr::null::<AnyObject>(),
                        usingBlock: &*block
                    ];
                    std::mem::forget(observer);
                }
            }
        });
    }

    #[derive(Clone, Copy)]
    enum Scope {
        Window,
        Closing,
        App,
        BecameActive,
    }
}

#[cfg(not(target_os = "macos"))]
mod sight {
    use ardia_state::TabId;

    pub fn seen(_: &TabId) -> bool {
        true
    }

    pub fn full_screen_state(_: &TabId) -> isize {
        0
    }

    pub fn held_in_full_screen(_: &TabId, _: isize) -> Option<bool> {
        None
    }

    pub fn user_in() -> bool {
        true
    }

    pub fn full_screen_changed() {}

    pub fn window_seen(_: ardia_engine::NativeWindowHandle) -> Option<bool> {
        None
    }

    pub fn watch(_: impl Fn(bool) + 'static) {}
}

pub fn page_full_screen_changed() {
    sight::full_screen_changed();
}

pub fn page_gone(tab: &TabId) -> bool {
    with_book(|book| {
        book.tabs
            .get_mut(tab)
            .is_some_and(|media| media.rule.page_gone())
    })
}

fn answer_opened(answer: Option<&Value>) -> bool {
    answer.and_then(Value::as_bool) == Some(true)
}

impl AppCoordinator {
    pub(crate) fn webkit_media_message(&self, tab: &TabId, message: &PageMessage) {
        if !self.media_tab_is_live(tab) {
            return;
        }
        match message.kind.as_str() {
            "nowPlaying" => {
                let page = ardia_engine::PageMessage {
                    kind: message.kind.clone(),
                    json: message.data.to_string(),
                    frame_id: message.frame.clone(),
                    main_frame: message.main_frame,
                    origin: message.origin.clone(),
                };
                self.media_page_message(tab, &page);
            }
            "media" => {
                let playing = message.data.get("playing").and_then(Value::as_bool) == Some(true);
                let has_video = message
                    .data
                    .get("hasVideo")
                    .and_then(Value::as_bool)
                    .unwrap_or(playing);
                with_book(|book| {
                    let media = book.tabs.entry(tab.clone()).or_default();
                    if playing {
                        media.playing.insert(message.frame.clone());
                    } else {
                        media.playing.remove(&message.frame);
                    }
                    if playing && has_video {
                        media.playing_videos.insert(message.frame.clone());
                        media.last_playing_video_frame = Some(message.frame.clone());
                    } else {
                        media.playing_videos.remove(&message.frame);
                        if media.last_playing_video_frame.as_deref() == Some(message.frame.as_str())
                        {
                            media.last_playing_video_frame =
                                media.playing_videos.iter().next().cloned();
                        }
                    }
                });
                self.webkit_watch_sight();
                self.webkit_update_sight(tab);
            }
            "pip" => {
                let (was_held, reported) = with_book(|book| {
                    let media = book.tabs.entry(tab.clone()).or_default();
                    let was_held = media.rule.held_until_back();
                    let was_awaiting_this_frame =
                        media.rule.awaiting_next_play_frame() == Some(message.frame.as_str());
                    let reported = media.rule.report(&message.data, &message.frame);
                    if was_awaiting_this_frame && media.rule.awaiting_next_play_frame().is_none() {
                        media.document_generation = media.document_generation.wrapping_add(1);
                        media.not_ready_scheduled = false;
                        media.pip_return_scheduled = false;
                        media.pip_return_retries = 0;
                    }
                    if reported.is_some_and(|(active, _)| !active)
                        && media.rule.awaiting_next_play()
                    {
                        media.playing.remove(&message.frame);
                        media.playing_videos.remove(&message.frame);
                        if media.last_playing_video_frame.as_deref() == Some(message.frame.as_str())
                        {
                            media.last_playing_video_frame =
                                media.playing_videos.iter().next().cloned();
                        }
                    }
                    (was_held && !media.rule.held_until_back(), reported)
                });
                let Some((active, reported)) = reported else {
                    return;
                };
                if reported.reopened_next_video {
                    ardia_telemetry::counts::count("webkit_auto_pip_reopened_next_video");
                }
                if reported.close_again {
                    self.webkit_close_pip(tab, None);
                }
                if reported.held_now {
                    ardia_telemetry::counts::count("auto_pip_held_after_close");
                } else if was_held {
                    self.webkit_update_sight(tab);
                }
                let changed = self.bridge.lock().media.book.set_pip(tab, active);
                if changed {
                    self.signal.emit(HostTopics::PAGE);
                    self.wake_lifecycle();
                }
            }
            _ => {}
        }
    }

    fn webkit_selected_frame(&self, tab: &TabId) -> Option<String> {
        self.bridge
            .lock()
            .media
            .frames
            .get(tab)
            .map(|frames| frames.selected_frame().to_owned())
            .filter(|frame| !frame.is_empty())
    }

    pub(crate) fn webkit_media_command(&self, tab: &TabId, command: MediaCommand) -> bool {
        if !crate::webkit::page::has(tab) {
            return false;
        }
        let (action, seconds) = command.wire();
        let frame = self.webkit_selected_frame(tab);
        services::run(tab, frame.as_deref(), &media_script(action, seconds), None);
        true
    }

    pub(crate) fn webkit_set_pip(&self, tab: &TabId, on: bool, automatic: bool) -> bool {
        if !crate::webkit::page::has(tab) {
            return false;
        }
        if on {
            self.webkit_open_pip(tab, automatic, false, None);
            return true;
        }
        with_book(|book| {
            if let Some(media) = book.tabs.get_mut(tab) {
                media.rule.note_requested_close();
            }
        });
        let tab_again = tab.clone();
        self.webkit_close_pip(
            tab,
            Some(Box::new(move |answer| {
                if !answer_opened(answer.as_ref()) {
                    with_book(|book| {
                        if let Some(media) = book.tabs.get_mut(&tab_again) {
                            media.rule.requested_close_failed();
                        }
                    });
                }
            })),
        );
        true
    }

    fn webkit_pip_target_frame(
        &self,
        tab: &TabId,
        automatic: bool,
        awaiting_frame: Option<&str>,
    ) -> Option<String> {
        let selected = self.webkit_selected_frame(tab);
        with_book(|book| {
            let Some(media) = book.tabs.get(tab) else {
                return selected;
            };
            pick_pip_frame(
                automatic,
                selected.as_deref(),
                awaiting_frame,
                media.last_playing_video_frame.as_deref(),
                &media.playing_videos,
            )
        })
    }

    fn webkit_open_pip(
        &self,
        tab: &TabId,
        automatic: bool,
        over_full_screen: bool,
        preferred_frame: Option<&str>,
    ) {
        let code = pip_script(true, automatic, over_full_screen);
        let frame = self.webkit_pip_target_frame(tab, automatic, preferred_frame);
        let consent = ardia_telemetry::counts::consent_in_scope();
        let (request, doc_gen) = with_book(|book| {
            book.tabs
                .get(tab)
                .map(|media| (media.rule.open_requests(), media.document_generation))
                .unwrap_or_default()
        });
        let tab_again = tab.clone();
        let target_frame = frame.clone();
        let me = self.weak();
        services::run(
            tab,
            frame.as_deref(),
            &code,
            Some(Box::new(move |answer| {
                if !automatic {
                    return;
                }
                let reply = auto_pip_answer(answer.as_ref());
                let schedule_retry = with_book(|book| {
                    book.tabs.get_mut(&tab_again).is_some_and(|media| {
                        if media.document_generation != doc_gen {
                            return false;
                        }
                        let retry = media.rule.answered_open_in_frame(
                            request,
                            reply,
                            target_frame.as_deref(),
                        );
                        if reply == AutoPipAnswer::Opened {
                            media.not_ready_scheduled = false;
                        }
                        retry && !std::mem::replace(&mut media.not_ready_scheduled, true)
                    })
                });
                if schedule_retry && let Some(c) = me.upgrade() {
                    let tab_later = tab_again.clone();
                    services::later(
                        &c,
                        std::time::Duration::from_millis(NOT_READY_RETRY_MS),
                        move |c| {
                            let still_same_doc = with_book(|book| {
                                book.tabs.get_mut(&tab_later).is_some_and(|media| {
                                    if media.document_generation != doc_gen {
                                        return false;
                                    }
                                    media.not_ready_scheduled = false;
                                    true
                                })
                            });
                            if still_same_doc {
                                c.webkit_update_sight(&tab_later);
                            }
                        },
                    );
                }
                if reply == AutoPipAnswer::NothingPlaying {
                    ardia_telemetry::counts::add_for(
                        consent.as_ref(),
                        "auto_pip_nothing_playing",
                        1,
                    );
                }
            })),
        );
    }

    fn webkit_close_pip(&self, tab: &TabId, answered: Option<Box<dyn FnOnce(Option<Value>)>>) {
        let code = pip_script(false, false, false);
        let subframes: Vec<String> = with_book(|book| {
            book.tabs
                .get(tab)
                .map(|media| {
                    let mut targets: HashSet<String> = media.playing.iter().cloned().collect();
                    for frame in media.rule.picture_in_picture_frames() {
                        targets.insert(frame.to_owned());
                    }
                    targets
                        .into_iter()
                        .filter(|frame| !services::is_main_frame(tab, frame))
                        .collect()
                })
                .unwrap_or_default()
        });
        if let Some(answered) = answered {
            struct CloseAggregate {
                remaining: usize,
                any_closed: bool,
                answered: Option<Box<dyn FnOnce(Option<Value>)>>,
            }
            let total = subframes.len() + 1;
            let state = std::rc::Rc::new(std::cell::RefCell::new(CloseAggregate {
                remaining: total,
                any_closed: false,
                answered: Some(answered),
            }));
            let make_cb = || {
                let state = state.clone();
                Box::new(move |value: Option<Value>| {
                    let done = {
                        let mut guard = state.borrow_mut();
                        if answer_opened(value.as_ref()) {
                            guard.any_closed = true;
                        }
                        guard.remaining = guard.remaining.saturating_sub(1);
                        if guard.remaining == 0 {
                            guard.answered.take().map(|cb| (cb, guard.any_closed))
                        } else {
                            None
                        }
                    };
                    if let Some((cb, any_closed)) = done {
                        cb(Some(Value::Bool(any_closed)));
                    }
                }) as Box<dyn FnOnce(Option<Value>)>
            };
            for frame in subframes {
                services::run(tab, Some(&frame), &code, Some(make_cb()));
            }
            services::run(tab, None, &code, Some(make_cb()));
        } else {
            for frame in subframes {
                services::run(tab, Some(&frame), &code, None);
            }
            services::run(tab, None, &code, None);
        }
        if self.bridge.lock().media.book.set_pip(tab, false) {
            self.signal.emit(HostTopics::PAGE);
            self.wake_lifecycle();
        }
    }

    pub(crate) fn webkit_watch_sight(&self) {
        let me = self.weak();
        sight::watch(move |became_active| {
            if let Some(c) = me.upgrade() {
                if became_active {
                    services::later(&c, std::time::Duration::ZERO, |c| {
                        c.webkit_reconsider_sight();
                    });
                }
                c.webkit_reconsider_sight();
            }
        });
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn webkit_focus_held_full_screen(&self, pip_key_window: Option<usize>) -> bool {
        let state = self.store().snapshot();
        let Some(window_id) = crate::menu_bridge::focused_window(&state) else {
            return false;
        };
        let Some(window) = state.window(window_id.as_str()) else {
            return false;
        };
        let owner = self
            .engine_window(&window.id)
            .and_then(|engine_window| self.hosted_native_window(engine_window))
            .map(|native| native.handle());
        crate::reconcile::shown_tabs(&state, window)
            .iter()
            .any(|tab| crate::webkit::page::focus_fullscreen_window(tab, owner, pip_key_window))
    }

    pub(crate) fn webkit_reconsider_sight(&self) {
        let tabs: Vec<TabId> = with_book(|book| book.tabs.keys().cloned().collect());
        for tab in tabs {
            self.webkit_update_sight(&tab);
        }
    }

    fn webkit_update_sight(&self, tab: &TabId) {
        if !crate::webkit::page::has(tab) {
            return;
        }
        let state = self.store().snapshot();
        let enabled = state.settings.auto_picture_in_picture;
        let home = state
            .tab(tab.as_str())
            .and_then(|listed| state.window(listed.window_id.as_str()));
        let shown_in_window =
            home.map(|window| crate::reconcile::shown_tabs(&state, window).contains(tab));
        let window_seen = home
            .and_then(|window| self.engine_window(&window.id))
            .and_then(|engine_window| self.hosted_native_window(engine_window))
            .and_then(|native| sight::window_seen(native.handle()));
        let full_screen_state = sight::full_screen_state(tab);
        let held_in_full_screen = sight::held_in_full_screen(tab, full_screen_state);
        let view_seen = sight::seen(tab);
        let hosted = self.config.hosts_native_windows;
        let user_in = sight::user_in();
        let Some(seen) = tab_in_sight(
            shown_in_window,
            held_in_full_screen,
            hosted,
            window_seen,
            || view_seen,
        ) else {
            return;
        };
        let (defer, schedule_retry, timed_out, doc_gen) = with_book(|book| {
            let media = book.tabs.entry(tab.clone()).or_default();
            let doc_gen = media.document_generation;
            if seen
                && should_defer_pip_close(
                    shown_in_window,
                    held_in_full_screen,
                    view_seen,
                    media.rule.active_or_opening(),
                    media.pip_return_retries,
                )
            {
                if media.pip_return_scheduled {
                    (true, false, false, doc_gen)
                } else {
                    media.pip_return_retries = media.pip_return_retries.saturating_add(1);
                    media.pip_return_scheduled = true;
                    (true, true, false, doc_gen)
                }
            } else {
                let timed_out = seen
                    && shown_in_window == Some(true)
                    && held_in_full_screen.is_none()
                    && !view_seen
                    && media.rule.active_or_opening()
                    && media.pip_return_retries >= PIP_RETURN_MAX_RETRIES;
                media.pip_return_retries = 0;
                if seen {
                    media.not_ready_scheduled = false;
                }
                (false, false, timed_out, doc_gen)
            }
        });
        if timed_out {
            ardia_telemetry::counts::count("webkit_pip_return_wait_timeouts");
        }
        if defer {
            if schedule_retry {
                let tab_again = tab.clone();
                services::later(
                    self,
                    std::time::Duration::from_millis(PIP_RETURN_POLL_MS),
                    move |c| {
                        c.webkit_retry_pip_return(&tab_again, doc_gen);
                    },
                );
            }
            return;
        }
        let (action, held, kept_shown, over_full_screen, preferred_frame) = with_book(|book| {
            let media = book.tabs.entry(tab.clone()).or_default();
            let preferred_frame = media.rule.awaiting_next_play_frame().map(str::to_owned);
            let playing = if let Some(expected) = preferred_frame.as_deref() {
                media.playing_videos.contains(expected)
            } else {
                !media.playing.is_empty()
            };
            if full_screen_state != media.full_screen_state {
                if full_screen_state == 1 {
                    media.kept_shown_counted = false;
                }
                media.full_screen_state = full_screen_state;
            }
            let kept_shown = shown_in_window == Some(false)
                && held_in_full_screen.is_some()
                && !std::mem::replace(&mut media.kept_shown_counted, true);
            media
                .rule
                .page_full_screen(full_screen_on(full_screen_state), tab);
            let holding = seen && held_in_full_screen.is_none() && !view_seen && enabled && playing;
            let held = holding && !std::mem::replace(&mut media.held_in_sight, holding);
            if !holding {
                media.held_in_sight = false;
            }
            let action = media.rule.sight(
                seen,
                user_in,
                held_in_full_screen.is_none(),
                enabled,
                playing,
            );
            (
                action,
                held,
                kept_shown,
                media.rule.opens_over_full_screen(),
                preferred_frame,
            )
        });
        if held {
            ardia_telemetry::counts::count("webkit_auto_pip_held_in_sight");
        }
        if kept_shown {
            crate::webkit::telemetry::note_webkit_count("fullscreenKeptShown");
        }
        match action {
            SightAction::Open => {
                self.webkit_open_pip(tab, true, over_full_screen, preferred_frame.as_deref())
            }
            SightAction::Close => self.webkit_close_pip(tab, None),
            SightAction::HeldForFullScreen => {
                crate::webkit::telemetry::note_webkit_count("autoPictureInPictureFullscreenHold");
            }
            SightAction::CloseHeldForFullScreen => {
                self.webkit_close_pip(tab, None);
                crate::webkit::telemetry::note_webkit_count("autoPictureInPictureFullscreenHold");
            }
            SightAction::None => {}
        }
    }

    fn webkit_retry_pip_return(&self, tab: &TabId, doc_gen: u64) {
        let still_same_doc = with_book(|book| {
            book.tabs.get_mut(tab).is_some_and(|media| {
                if media.document_generation != doc_gen {
                    return false;
                }
                media.pip_return_scheduled = false;
                true
            })
        });
        if still_same_doc {
            self.webkit_update_sight(tab);
        }
    }

    pub(crate) fn webkit_media_committed(&self, tab: &TabId) {
        with_book(|book| {
            if let Some(media) = book.tabs.get_mut(tab) {
                media.playing.clear();
                media.playing_videos.clear();
                media.last_playing_video_frame = None;
                media.not_ready_scheduled = false;
                media.pip_return_retries = 0;
                media.pip_return_scheduled = false;
                media.document_generation = media.document_generation.wrapping_add(1);
                media.rule.committed();
            }
        });
        self.reset_page_media(tab);
    }

    pub(crate) fn webkit_media_closed(&self, tab: &TabId) {
        with_book(|book| book.tabs.remove(tab));
        self.clear_page_media(tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use ardia_state::actions::Action;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    use ardia_state::windows::WindowKind;

    use SightAction::{CloseHeldForFullScreen, HeldForFullScreen, None as Nothing, Open};

    fn tab(n: u32) -> TabId {
        TabId::new(format!("tab-{n}"))
    }

    fn away(rule: &mut AutoPip, seen: bool, user_in: bool) -> SightAction {
        rule.sight(seen, user_in, true, true, true)
    }

    fn look(rule: &mut AutoPip, seen: bool, enabled: bool, playing: bool) -> SightAction {
        rule.sight(seen, true, true, enabled, playing)
    }

    fn inline(rule: &mut AutoPip, seen: bool, inline: bool) -> SightAction {
        rule.sight(seen, true, inline, true, true)
    }

    fn report(rule: &mut AutoPip, active: bool) -> Reported {
        rule.reported(active, true)
    }

    #[test]
    fn leaving_a_playing_tab_opens_once_and_returning_closes_once() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, true), Open);
        assert_eq!(away(&mut rule, false, true), Nothing);
        assert_eq!(away(&mut rule, true, true), SightAction::Close);
        assert_eq!(away(&mut rule, true, true), Nothing);
    }

    #[test]
    fn nothing_opens_with_the_setting_off_or_nothing_playing() {
        let mut off = AutoPip::default();
        assert_eq!(look(&mut off, false, false, true), Nothing);
        assert_eq!(look(&mut off, true, false, true), Nothing);
        let mut idle = AutoPip::default();
        assert_eq!(look(&mut idle, false, true, false), Nothing);
        assert_eq!(look(&mut idle, true, true, false), Nothing);
    }

    #[test]
    fn a_picture_in_picture_the_person_closed_doesnt_reopen_while_away() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        assert!(report(&mut rule, false).held_now);
        assert_eq!(away(&mut rule, false, false), Nothing);
        assert_eq!(away(&mut rule, true, true), Nothing);
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn a_glimpse_of_the_window_after_the_person_closed_it_while_away_doesnt_reopen_it() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        assert!(report(&mut rule, false).held_now);
        assert!(rule.held_until_back());
        for _ in 0..3 {
            assert_eq!(away(&mut rule, true, false), Nothing);
            assert_eq!(away(&mut rule, false, false), Nothing);
        }
        assert_eq!(away(&mut rule, true, true), Nothing);
        assert!(!rule.held_until_back());
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn one_the_app_closed_on_a_glimpse_still_reopens_when_the_window_is_covered_again() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        assert_eq!(away(&mut rule, true, false), SightAction::Close);
        assert!(!report(&mut rule, false).held_now);
        assert!(!rule.held_until_back());
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn one_the_person_closed_while_on_the_tab_holds_nothing() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, true, true), Nothing);
        report(&mut rule, true);
        assert!(!report(&mut rule, false).held_now);
        assert!(!rule.held_until_back());
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn one_that_ends_while_the_window_shows_holds_nothing_even_with_another_app_in_front() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        assert_eq!(away(&mut rule, true, false), SightAction::Close);
        report(&mut rule, true);
        assert!(!report(&mut rule, false).held_now);
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn coming_back_still_ends_one_the_page_opened_again_while_held() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        assert!(report(&mut rule, false).held_now);
        report(&mut rule, true);
        assert_eq!(away(&mut rule, true, false), Nothing);
        assert_eq!(away(&mut rule, true, true), SightAction::Close);
    }

    #[test]
    fn returning_ends_one_the_page_reports_open_even_with_the_setting_off() {
        let mut rule = AutoPip::default();
        report(&mut rule, true);
        assert_eq!(rule.sight(false, false, true, false, true), Nothing);
        assert_eq!(
            rule.sight(true, true, true, false, true),
            SightAction::Close
        );
    }

    #[test]
    fn leave_and_return_before_the_page_reports_still_pair_up() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(away(&mut rule, true, true), SightAction::Close);
        report(&mut rule, false);
        assert_eq!(away(&mut rule, false, false), Open);
    }

    #[test]
    fn picture_in_picture_handed_from_one_frame_to_another_stays_open_and_never_holds_the_tab() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(rule.picture_in_picture("old", true), Some(true));
        report(&mut rule, true);
        assert_eq!(rule.picture_in_picture("new", true), Some(true));
        report(&mut rule, true);
        assert_eq!(rule.picture_in_picture("old", false), None);
        assert!(!rule.held_until_back());
        assert!(rule.reported_active());
        assert_eq!(rule.picture_in_picture("new", false), Some(false));
        assert!(report(&mut rule, false).held_now);
    }

    #[test]
    fn a_close_from_a_frame_that_never_popped_out_is_ignored() {
        let mut rule = AutoPip::default();
        assert_eq!(rule.picture_in_picture("stray", false), None);
        assert_eq!(rule.picture_in_picture("frame", true), Some(true));
        assert_eq!(rule.picture_in_picture("frame", true), Some(true));
        assert_eq!(rule.picture_in_picture("frame", false), Some(false));
        assert_eq!(rule.picture_in_picture("frame", false), None);
    }

    #[test]
    fn a_hand_off_where_the_old_frame_closes_first_leaves_the_tab_free_once_the_new_frame_opens() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(rule.picture_in_picture("old", true), Some(true));
        report(&mut rule, true);
        assert_eq!(rule.picture_in_picture("old", false), Some(false));
        report(&mut rule, false);
        assert!(rule.held_until_back());
        assert_eq!(rule.picture_in_picture("new", true), Some(true));
        assert!(!rule.held_until_back());
        report(&mut rule, true);
        assert!(rule.reported_active());
    }

    #[test]
    fn a_frame_unloading_with_its_video_popped_out_while_away_doesnt_hold_the_tab() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(rule.picture_in_picture("frame", true), Some(true));
        report(&mut rule, true);
        assert_eq!(rule.picture_in_picture("frame", false), Some(false));
        assert!(!rule.reported(false, false).held_now);
        assert!(!rule.held_until_back());
        assert!(!rule.reported_active());
    }

    #[test]
    fn a_dead_content_process_forgets_its_frames_so_the_reloaded_pages_own_close_counts_and_holds_nothing()
     {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(rule.picture_in_picture("dead", true), Some(true));
        report(&mut rule, true);
        assert!(rule.page_gone());
        assert!(!rule.held_until_back());
        assert!(!rule.reported_active());
        assert_eq!(rule.picture_in_picture_frame_count(), 0);
        assert_eq!(rule.picture_in_picture("fresh", true), Some(true));
        assert_eq!(rule.picture_in_picture("fresh", false), Some(false));
        assert!(!rule.page_gone());
    }

    #[test]
    fn no_more_than_a_handful_of_frames_are_kept() {
        let mut rule = AutoPip::default();
        for index in 0..PICTURE_IN_PICTURE_FRAME_LIMIT {
            assert_eq!(
                rule.picture_in_picture(&format!("frame{index}"), true),
                Some(true)
            );
        }
        assert_eq!(rule.picture_in_picture("one too many", true), None);
        assert_eq!(rule.picture_in_picture("frame0", true), Some(true));
        assert_eq!(
            rule.picture_in_picture_frame_count(),
            PICTURE_IN_PICTURE_FRAME_LIMIT
        );
    }

    #[test]
    fn a_page_entering_its_own_full_screen_keeps_its_video_instead_of_popping_it_out() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Open);
    }

    #[test]
    fn leaving_a_full_screen_pages_space_once_it_has_been_seen_there_opens_automatic_picture_in_picture()
     {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert!(rule.seen_in_full_screen);
        assert_eq!(look(&mut rule, false, true, true), Open);
        assert_eq!(look(&mut rule, true, true, true), SightAction::Close);
    }

    #[test]
    fn full_screen_ending_after_automatic_picture_in_picture_opened_over_it_keeps_picture_in_picture_open()
     {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert_eq!(away(&mut rule, false, false), Open);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(away(&mut rule, false, false), Nothing);
        assert!(!report(&mut rule, true).close_again);
        assert_eq!(away(&mut rule, true, true), SightAction::Close);
    }

    #[test]
    fn a_new_full_screen_holds_again_until_its_own_window_is_seen() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        rule.page_full_screen(true, &tab(1));
        assert!(!rule.seen_in_full_screen);
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
    }

    #[test]
    fn a_late_pop_out_reported_after_the_full_screen_window_comes_into_sight_is_still_closed() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert!(report(&mut rule, true).close_again);
    }

    #[test]
    fn a_pop_out_that_slipped_ahead_of_full_screen_closes_once_the_page_reports_it() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.answered(rule.open_requests(), true);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert_eq!(look(&mut rule, false, true, false), Nothing);
    }

    #[test]
    fn a_picture_in_picture_the_person_opened_before_full_screen_is_left_open_and_not_counted_as_a_held_pop_out()
     {
        let mut rule = AutoPip::default();
        report(&mut rule, true);
        assert_eq!(look(&mut rule, false, false, true), Nothing);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, false, true), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert!(rule.reported_active());
    }

    #[test]
    fn full_screen_starting_with_automatic_picture_in_picture_off_never_closes_a_manual_one() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, false, true), Nothing);
        report(&mut rule, true);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, false, true), Nothing);
        assert!(!rule.close_asked);
    }

    #[test]
    fn the_hold_lasts_until_the_window_is_seen_again_after_full_screen_ends() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        rule.page_full_screen(false, &tab(1));
        assert!(rule.settling_from_full_screen);
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        rule.page_full_screen(true, &tab(1));
        rule.page_full_screen(false, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert!(!rule.settling_from_full_screen);
    }

    #[test]
    fn a_full_screen_hold_counts_only_when_the_pop_out_would_have_happened() {
        let mut off = AutoPip::default();
        off.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut off, false, false, true), Nothing);
        let mut idle = AutoPip::default();
        idle.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut idle, false, true, false), Nothing);
        assert_eq!(look(&mut idle, false, true, true), HeldForFullScreen);
    }

    #[test]
    fn a_tab_that_was_never_in_full_screen_pops_out_as_before() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(false, &tab(1));
        assert!(!rule.settling_from_full_screen);
        assert_eq!(look(&mut rule, false, true, true), Open);
    }

    #[test]
    fn an_automatic_open_the_page_answered_as_not_opened_is_neither_closed_nor_counted_when_full_screen_follows()
     {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.answered(rule.open_requests(), false);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, false), Nothing);
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
    }

    #[test]
    fn an_answer_to_an_older_automatic_open_leaves_the_newer_one_alone() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        let older = rule.open_requests();
        assert_eq!(look(&mut rule, true, true, true), SightAction::Close);
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.answered(older, false);
        assert!(rule.auto_opened);
        assert_eq!(look(&mut rule, true, true, true), SightAction::Close);
    }

    #[test]
    fn a_view_adopted_after_its_full_screen_ended_while_parked_starts_without_the_hold() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        rule.page_full_screen(false, &tab(1));
        assert!(rule.settling_from_full_screen);
        rule.page_full_screen(false, &tab(2));
        assert!(!rule.settling_from_full_screen);
        assert_eq!(look(&mut rule, false, true, true), Open);
    }

    #[test]
    fn a_view_adopted_while_still_in_full_screen_keeps_the_hold() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        rule.page_full_screen(true, &tab(2));
        assert!(rule.full_screen);
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        rule.page_full_screen(false, &tab(2));
        assert!(rule.settling_from_full_screen);
    }

    #[test]
    fn a_pop_out_the_page_reports_open_after_full_screen_cancelled_it_is_closed_again_once() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        rule.answered(rule.open_requests(), true);
        assert!(report(&mut rule, true).close_again);
        assert!(!report(&mut rule, true).close_again);
    }

    #[test]
    fn a_picture_in_picture_the_person_opens_in_full_screen_after_the_cancelled_one_ended_stays_open()
     {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.answered(rule.open_requests(), true);
        assert!(!report(&mut rule, true).close_again);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        assert!(!report(&mut rule, false).close_again);
        assert!(!report(&mut rule, true).close_again);
    }

    #[test]
    fn a_cancelled_pop_out_the_page_never_opened_doesnt_close_a_later_one() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        rule.answered(rule.open_requests(), false);
        assert!(!report(&mut rule, true).close_again);
    }

    #[test]
    fn a_late_report_after_the_person_is_back_or_once_full_screen_is_over_and_seen_is_left_alone() {
        let mut rule = AutoPip::default();
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), CloseHeldForFullScreen);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert!(!report(&mut rule, true).close_again);
    }

    #[test]
    fn leaving_the_space_of_a_full_screen_the_page_was_seen_in_opens_over_it() {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert!(!rule.opens_over_full_screen());
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Open);
        assert!(rule.opens_over_full_screen());
    }

    #[test]
    fn a_sight_change_while_webkit_is_leaving_full_screen_holds_even_after_the_full_screen_was_seen()
     {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        rule.page_full_screen(false, &tab(1));
        assert!(!rule.seen_in_full_screen);
        assert!(!rule.opens_over_full_screen());
        assert_eq!(look(&mut rule, false, true, true), HeldForFullScreen);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert_eq!(look(&mut rule, true, true, true), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Open);
    }

    #[test]
    fn the_exit_hold_outlasts_the_departing_full_screen_window_and_ends_only_when_the_inline_tab_is_seen()
     {
        let mut rule = AutoPip::default();
        rule.page_full_screen(true, &tab(1));
        assert_eq!(inline(&mut rule, true, false), Nothing);
        rule.page_full_screen(false, &tab(1));
        assert_eq!(inline(&mut rule, true, false), Nothing);
        assert!(rule.settling_from_full_screen);
        assert_eq!(inline(&mut rule, false, true), HeldForFullScreen);
        assert_eq!(inline(&mut rule, true, true), Nothing);
        assert!(!rule.settling_from_full_screen);
        assert_eq!(inline(&mut rule, false, true), Open);
    }

    #[test]
    fn a_picture_in_picture_the_person_already_has_open_is_never_taken_for_an_automatic_one() {
        let mut rule = AutoPip::default();
        report(&mut rule, true);
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert!(!rule.auto_opened);
        rule.page_full_screen(true, &tab(1));
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Nothing);
        assert!(rule.reported_active());
    }

    #[test]
    fn a_close_the_tab_asked_for_while_unseen_never_holds_the_tab_and_a_failed_or_idle_request_doesnt_linger()
     {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        report(&mut rule, true);
        rule.note_requested_close();
        assert!(rule.close_asked);
        assert!(!report(&mut rule, false).held_now);
        assert!(!rule.held_until_back());
        rule.note_requested_close();
        assert!(!rule.close_asked);
        report(&mut rule, true);
        rule.note_requested_close();
        rule.requested_close_failed();
        assert!(!rule.close_asked);
        assert!(report(&mut rule, false).held_now);
    }

    #[test]
    fn a_pip_report_takes_only_real_booleans_and_rejects_anything_else_whole() {
        let mut rule = AutoPip::default();
        assert_eq!(
            pip_report(&serde_json::json!({"active": true})),
            Some(PipReport {
                active: true,
                unloaded: false,
                ended: false,
            })
        );
        assert_eq!(
            pip_report(&serde_json::json!({"active": false, "unloaded": true})),
            Some(PipReport {
                active: false,
                unloaded: true,
                ended: false,
            })
        );
        for hostile in [
            serde_json::json!({"active": 1}),
            serde_json::json!({"active": "true"}),
            serde_json::json!({"active": true, "unloaded": 1}),
            serde_json::json!({"active": true, "unloaded": null}),
            serde_json::json!(null),
            serde_json::json!([true]),
        ] {
            assert_eq!(pip_report(&hostile), None, "{hostile}");
            assert_eq!(rule.report(&hostile, "frame"), None, "{hostile}");
        }
        assert_eq!(rule.picture_in_picture_frame_count(), 0);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "frame"),
            Some((true, Reported::default()))
        );
    }

    #[test]
    fn only_entering_and_in_full_screen_count_as_on_so_leaving_starts_the_exit_hold() {
        assert!(!full_screen_on(0));
        assert!(full_screen_on(1));
        assert!(full_screen_on(2));
        assert!(!full_screen_on(3));
    }

    #[test]
    fn a_page_held_in_full_screen_is_seen_while_its_full_screen_window_is_whatever_the_tab_shows() {
        assert_eq!(
            tab_in_sight(Some(false), Some(true), true, Some(true), || false),
            Some(true)
        );
        assert_eq!(
            tab_in_sight(Some(true), Some(false), true, Some(true), || true),
            Some(false)
        );
        assert_eq!(
            tab_in_sight(None, Some(true), true, None, || false),
            Some(true)
        );
        assert_eq!(
            tab_in_sight(Some(false), None, true, Some(true), || true),
            Some(false)
        );
        assert_eq!(
            tab_in_sight(Some(true), None, true, Some(true), || false),
            Some(true)
        );
    }

    #[test]
    fn leaving_full_screen_in_a_moved_window_keeps_the_tab_in_sight() {
        let mut rule = AutoPip::default();
        let view_left_behind = || false;
        let exiting = tab_in_sight(Some(true), Some(true), true, Some(false), view_left_behind);
        assert_eq!(exiting, Some(true));
        assert_eq!(look(&mut rule, true, true, true), SightAction::None);
        let put_back = tab_in_sight(Some(true), None, true, Some(true), view_left_behind);
        assert_eq!(put_back, Some(true));
        assert_eq!(look(&mut rule, true, true, true), SightAction::None);
        let switched_away = tab_in_sight(Some(false), None, true, Some(true), || true);
        assert_eq!(switched_away, Some(false));
        assert_eq!(look(&mut rule, false, true, true), SightAction::Open);
        assert_eq!(
            tab_in_sight(Some(true), None, true, Some(false), || true),
            Some(false)
        );
        assert_eq!(tab_in_sight(None, None, true, None, || true), Some(true));
        assert_eq!(
            tab_in_sight(Some(true), None, false, None, || false),
            Some(false)
        );
    }

    #[test]
    fn moving_a_playing_tab_to_a_new_window_never_opens_picture_in_picture() {
        let mut rule = AutoPip::default();
        let mut sights = WindowSights::default();
        let new_window = 0x7000;
        let mid_move = tab_in_sight(Some(true), None, true, None, || false);
        assert_eq!(
            mid_move, None,
            "while the new window has no native window yet there's nothing to decide"
        );
        let first_look = tab_in_sight(
            Some(true),
            None,
            true,
            Some(sights.seen(new_window)),
            || false,
        );
        assert_eq!(
            first_look,
            Some(true),
            "a window counts as seen until macOS says it's covered"
        );
        assert_eq!(look(&mut rule, true, true, true), SightAction::None);
        sights.note(new_window, false);
        assert!(!sights.seen(new_window));
        assert_eq!(look(&mut rule, false, true, true), SightAction::Open);
        sights.note(new_window, true);
        assert_eq!(
            look(&mut rule, sights.seen(new_window), true, true),
            SightAction::Close
        );
        sights.forget(new_window);
        assert!(sights.seen(new_window));
    }

    const PAGE_SCRIPT_HARNESS: &str = r#"
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
const source = readFileSync(process.argv[1], "utf8");
class VideoElement { addEventListener() {} }
function pageWithVideos(videos, shown = {}, parent = null, audios = []) {
  const noop = () => {};
  const timers = [];
  const listenerLists = {};
  const listeners = new Proxy({}, { get: (_, name) => (event) => { for (const fn of listenerLists[name] || []) fn(event); } });
  const posted = [];
  const document = { readyState: "complete", addEventListener: (name, run) => (listenerLists[name] ??= []).push(run), removeEventListener: noop, querySelectorAll: (s) => (s === "video" ? videos.slice() : s === "video, audio" ? videos.concat(audios) : []), dispatchEvent: () => true, pictureInPictureElement: null, body: null, documentElement: {}, ...shown };
  const windowListeners = {};
  const window = { document, addEventListener: (name, run) => (windowListeners[name] ??= []).push(run), location: { protocol: "https:", hostname: "example.test", origin: "https://example.test" }, navigator: {}, performance: { now: () => 0 }, setTimeout: (fn) => timers.push(fn), requestAnimationFrame: noop, EventTarget: class { addEventListener() {} }, HTMLMediaElement: VideoElement, HTMLVideoElement: VideoElement, webkit: { messageHandlers: { ardia: { postMessage: (m) => posted.push(m) } } } };
  window.window = window;
  window.parent = parent ?? window;
  window.top = parent ? (parent.top ?? parent) : window;
  runInNewContext(source, window);
  const pips = () => posted.filter((m) => m.kind === "pip").map((m) => m.data);
  const media = () => posted.filter((m) => m.kind === "media").map((m) => m.data);
  const flush = () => { while (timers.length) timers.shift()(); };
  return { ardia: window.__ardia, listeners, windowListeners, pips, media, flush };
}
function video(name, { paused, muted = false, volume = 1 }) {
  const v = Object.assign(new VideoElement(), { tagName: "VIDEO", isConnected: true, name, paused, muted, volume, ended: false, clientWidth: 640, clientHeight: 360, webkitPresentationMode: "inline", entered: false });
  v.webkitSupportsPresentationMode = (mode) => mode === "picture-in-picture";
  v.webkitSetPresentationMode = (mode) => { v.webkitPresentationMode = mode; v.entered = mode === "picture-in-picture"; };
  return v;
}
function audio(name, { paused, muted = false, volume = 1 }) {
  return Object.assign(new VideoElement(), { tagName: "AUDIO", isConnected: true, name, paused, muted, volume, ended: false });
}
const out = {};
for (const key of ["fullscreenElement", "webkitFullscreenElement"]) {
  const held = video("held", { paused: false });
  out[`auto_${key}`] = pageWithVideos([held], { [key]: held }).ardia.pictureInPicture(true, true);
  out[`auto_${key}_left_inline`] = !held.entered;
  const asked = video("asked", { paused: false });
  out[`manual_${key}`] = pageWithVideos([asked], { [key]: asked }).ardia.pictureInPicture(true);
}
const top = { document: { fullscreenElement: {}, querySelectorAll: () => [] } };
top.parent = top; top.top = top;
out.framed_under_full_screen = pageWithVideos([video("framed", { paused: false })], {}, top).ardia.pictureInPicture(true, true);
const sealed = {};
Object.defineProperty(sealed, "document", { get() { throw new Error("cross-origin"); } });
sealed.parent = sealed; sealed.top = sealed;
out.sealed_parent = pageWithVideos([video("free", { paused: false })], {}, sealed).ardia.pictureInPicture(true, true);
const native = Object.assign(video("native", { paused: true }), { webkitPresentationMode: "fullscreen" });
out.native_full_screen = pageWithVideos([video("playing", { paused: false }), native]).ardia.pictureInPicture(true, true);
const left = video("left", { paused: false });
out.over_full_screen = pageWithVideos([left], { fullscreenElement: left }).ardia.pictureInPicture(true, true, true);
out.not_full_screen = pageWithVideos([video("plain", { paused: false })]).ardia.pictureInPicture(true, true);
const first = video("first", { paused: false });
const second = video("second", { paused: false });
const page = pageWithVideos([first, second]);
page.listeners.enterpictureinpicture({ target: first, isTrusted: true });
page.listeners.enterpictureinpicture({ target: first, isTrusted: true });
page.listeners.leavepictureinpicture({ target: second, isTrusted: true });
page.listeners.enterpictureinpicture({ target: second, isTrusted: true });
page.listeners.leavepictureinpicture({ target: first, isTrusted: true });
for (const run of page.windowListeners.pagehide) run({ isTrusted: true });
for (const run of page.windowListeners.pagehide) run({ isTrusted: true });
out.reports = page.pips();
const forged = pageWithVideos([first, second]);
forged.listeners.enterpictureinpicture({ target: first, isTrusted: false });
forged.listeners.enterpictureinpicture({ target: second, isTrusted: true });
forged.listeners.leavepictureinpicture({ target: second, isTrusted: false });
for (const run of forged.windowListeners.pagehide) run({ isTrusted: false });
out.forged = forged.pips();
const shown = video("shown", { paused: false });
const presented = pageWithVideos([shown]);
shown.webkitPresentationMode = "picture-in-picture";
presented.listeners.webkitpresentationmodechanged({ target: shown, isTrusted: false });
out.presented_forged_enter = presented.pips();
presented.listeners.webkitpresentationmodechanged({ target: shown, isTrusted: true });
shown.webkitPresentationMode = "inline";
presented.listeners.webkitpresentationmodechanged({ target: shown, isTrusted: false });
out.presented = presented.pips();
let exitPipCalls = 0;
let setModeCalls = [];
const smooth = video("smooth", { paused: false });
smooth.webkitPresentationMode = "picture-in-picture";
smooth.webkitSetPresentationMode = (mode) => { setModeCalls.push(mode); smooth.webkitPresentationMode = mode; };
const smoothPage = pageWithVideos([smooth], { pictureInPictureElement: smooth, exitPictureInPicture: () => { exitPipCalls++; } });
const closedPip = smoothPage.ardia.pictureInPicture(false);
const closedEmpty = pageWithVideos([]).ardia.pictureInPicture(false);
out.close_webkit_only = { exitPipCalls, setModeCalls, closedPip, closedEmpty };
const nextVid = Object.assign(video("next", { paused: false }), { isConnected: true, readyState: 4, currentSrc: "https://example.test/1.mp4" });
const nextPage = pageWithVideos([nextVid]);
nextPage.listeners.enterpictureinpicture({ target: nextVid, isTrusted: true });
nextVid.ended = true;
nextPage.listeners.ended?.({ target: nextVid, isTrusted: true });
nextVid.ended = false;
nextVid.readyState = 1;
nextPage.listeners.leavepictureinpicture({ target: nextVid, isTrusted: true });
for (const run of nextPage.windowListeners.pagehide) run({ isTrusted: true });
out.ended_then_pagehide_report = nextPage.pips();
const rolloverCloseVid = Object.assign(video("rollover-close", { paused: false }), { isConnected: true, readyState: 4, currentSrc: "https://example.test/a.mp4", webkitPresentationMode: "inline" });
const rolloverClosePage = pageWithVideos([rolloverCloseVid]);
rolloverClosePage.listeners.enterpictureinpicture({ target: rolloverCloseVid, isTrusted: true });
rolloverClosePage.listeners.ended?.({ target: rolloverCloseVid, isTrusted: true });
rolloverCloseVid.currentSrc = "https://example.test/b.mp4";
rolloverClosePage.listeners.playing?.({ target: rolloverCloseVid, isTrusted: true });
rolloverClosePage.listeners.leavepictureinpicture({ target: rolloverCloseVid, isTrusted: true });
out.rollover_playing_after_pip_left = rolloverClosePage.pips();
const rolloverDismissVid = Object.assign(video("rollover-dismiss", { paused: false }), { isConnected: true, readyState: 4, currentSrc: "https://example.test/a.mp4", webkitPresentationMode: "picture-in-picture" });
const rolloverDismissPage = pageWithVideos([rolloverDismissVid]);
rolloverDismissPage.listeners.enterpictureinpicture({ target: rolloverDismissVid, isTrusted: true });
rolloverDismissPage.listeners.ended?.({ target: rolloverDismissVid, isTrusted: true });
rolloverDismissVid.currentSrc = "https://example.test/b.mp4";
rolloverDismissPage.listeners.playing?.({ target: rolloverDismissVid, isTrusted: true });
rolloverDismissVid.webkitPresentationMode = "inline";
rolloverDismissPage.listeners.leavepictureinpicture({ target: rolloverDismissVid, isTrusted: true });
out.rollover_then_user_x = rolloverDismissPage.pips();
const swappedVid = Object.assign(video("swapped", { paused: false }), { isConnected: true, readyState: 4, currentSrc: "https://example.test/x.mp4" });
const swappedPage = pageWithVideos([swappedVid]);
swappedPage.listeners.enterpictureinpicture({ target: swappedVid, isTrusted: true });
swappedVid.currentSrc = "https://example.test/y.mp4";
swappedPage.listeners.leavepictureinpicture({ target: swappedVid, isTrusted: true });
out.src_swap_report = swappedPage.pips();
const dismissedVid = Object.assign(video("dismissed", { paused: false }), { isConnected: true, readyState: 4, currentSrc: "https://example.test/stay.mp4" });
const dismissedPage = pageWithVideos([dismissedVid]);
dismissedPage.listeners.enterpictureinpicture({ target: dismissedVid, isTrusted: true });
dismissedPage.listeners.leavepictureinpicture({ target: dismissedVid, isTrusted: true });
out.dismissed_report = dismissedPage.pips();
const loadingVid = Object.assign(video("loading", { paused: false }), { readyState: 1 });
loadingVid.webkitSupportsPresentationMode = () => false;
out.not_ready_auto = pageWithVideos([loadingVid]).ardia.pictureInPicture(true, true);
const mutedPreview = video("preview", { paused: false, muted: true });
const audibleEpisode = video("episode", { paused: false, muted: false });
const autoPick = pageWithVideos([mutedPreview, audibleEpisode]).ardia.pictureInPicture(true, true);
const manualMuted = video("manual-preview", { paused: false, muted: true });
const manualPick = pageWithVideos([manualMuted]).ardia.pictureInPicture(true, false);
out.auto_skips_muted_preview = { autoPick, previewEntered: mutedPreview.entered, episodeEntered: audibleEpisode.entered, manualPick, manualEntered: manualMuted.entered };
const splitVideo = video("split-video", { paused: false, muted: true });
const splitAudio = audio("split-audio", { paused: false, muted: false });
const splitPage = pageWithVideos([splitVideo], {}, null, [splitAudio]);
splitPage.listeners.playing({ type: "playing", target: splitAudio });
splitPage.flush();
const splitPick = splitPage.ardia.pictureInPicture(true, true);
out.separate_audio_auto_pip = { media: splitPage.media(), splitPick, splitEntered: splitVideo.entered };
const splitPreview = video("split-preview", { paused: false, muted: true });
const splitMain = video("split-main", { paused: false, muted: false });
const splitExtraAudio = audio("split-extra-audio", { paused: false, muted: false });
const splitPrefersAudible = pageWithVideos([splitPreview, splitMain], {}, null, [splitExtraAudio]).ardia.pictureInPicture(true, true);
out.separate_audio_prefers_audible_video = { splitPrefersAudible, previewEntered: splitPreview.entered, mainEntered: splitMain.entered };
const silentVideo = video("silent-video", { paused: false, muted: true });
const silentAudio = audio("silent-audio", { paused: false, muted: true });
const silentPage = pageWithVideos([silentVideo], {}, null, [silentAudio]);
silentPage.listeners.playing({ type: "playing", target: silentVideo });
silentPage.flush();
const silentPick = silentPage.ardia.pictureInPicture(true, true);
out.muted_only_skips_auto_pip = { media: silentPage.media(), silentPick, silentEntered: silentVideo.entered };
const splitCompPreview = video("comp-preview", { paused: false, muted: true });
const splitCompEpisode = video("comp-episode", { paused: false, muted: true });
const splitCompAudio = audio("comp-audio", { paused: false, muted: false });
const splitCompPage = pageWithVideos([splitCompPreview, splitCompEpisode], {}, null, [splitCompAudio]);
splitCompPage.listeners.playing({ type: "playing", target: splitCompAudio });
splitCompPage.flush();
const ambiguousPick = splitCompPage.ardia.pictureInPicture(true, true);
out.separate_audio_ambiguous_skips_preview = {
  media: splitCompPage.media(),
  ambiguousPick,
  previewEntered: splitCompPreview.entered,
  episodeEntered: splitCompEpisode.entered,
};
splitCompPage.listeners.enterpictureinpicture({ target: splitCompEpisode, isTrusted: true });
splitCompEpisode.ended = true;
splitCompPage.listeners.ended?.({ target: splitCompEpisode, isTrusted: true });
splitCompPage.listeners.leavepictureinpicture({ target: splitCompEpisode, isTrusted: true });
splitCompEpisode.ended = false;
splitCompEpisode.paused = true;
const pausedEpisodePick = splitCompPage.ardia.pictureInPicture(true, true);
splitCompEpisode.paused = false;
splitCompPage.listeners.playing({ type: "playing", target: splitCompEpisode });
splitCompPage.flush();
const knownEpisodePick = splitCompPage.ardia.pictureInPicture(true, true);
out.separate_audio_reopen_prefers_known_episode = {
  pausedEpisodePick,
  knownEpisodePick,
  previewEntered: splitCompPreview.entered,
  episodeEntered: splitCompEpisode.entered,
  lastMedia: splitCompPage.media().at(-1),
};
const finishedEpisode = video("finished-ep", { paused: false, muted: true });
const nextEpisode = video("next-ep", { paused: true, muted: true });
const nextAudio = audio("next-audio", { paused: false, muted: false });
const nextEpPage = pageWithVideos([finishedEpisode, nextEpisode], {}, null, [nextAudio]);
nextEpPage.listeners.enterpictureinpicture({ target: finishedEpisode, isTrusted: true });
finishedEpisode.ended = true;
nextEpPage.listeners.ended?.({ target: finishedEpisode, isTrusted: true });
nextEpPage.listeners.leavepictureinpicture({ target: finishedEpisode, isTrusted: true });
nextEpisode.paused = false;
nextEpPage.listeners.playing({ type: "playing", target: nextEpisode });
nextEpPage.flush();
const nextEpisodePick = nextEpPage.ardia.pictureInPicture(true, true);
out.separate_audio_ended_element_falls_through_to_next_episode = {
  nextEpisodePick,
  finishedEntered: finishedEpisode.entered,
  nextEntered: nextEpisode.entered,
  lastMedia: nextEpPage.media().at(-1),
};
process.stdout.write(JSON.stringify(out));
"#;

    #[test]
    fn the_page_refuses_an_automatic_picture_in_picture_while_shown_full_screen_and_reports_each_video_once()
     {
        let dir = std::env::temp_dir().join(format!("ardia-pip-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("world.js");
        std::fs::write(&script, crate::webkit::services::WORLD_SCRIPT).expect("script");
        let output = std::process::Command::new("node")
            .args(["--input-type=module", "-e", PAGE_SCRIPT_HARNESS])
            .arg(&script)
            .output()
            .expect("node runs the page script");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let out: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(
            out,
            serde_json::json!({
                "auto_fullscreenElement": false,
                "auto_fullscreenElement_left_inline": true,
                "manual_fullscreenElement": true,
                "auto_webkitFullscreenElement": false,
                "auto_webkitFullscreenElement_left_inline": true,
                "manual_webkitFullscreenElement": true,
                "framed_under_full_screen": false,
                "sealed_parent": true,
                "native_full_screen": false,
                "over_full_screen": true,
                "not_full_screen": true,
                "reports": [
                    {"active": true},
                    {"active": true},
                    {"active": false, "unloaded": true}
                ],
                "forged": [
                    {"active": true}
                ],
                "presented_forged_enter": [],
                "presented": [
                    {"active": true}
                ],
                "close_webkit_only": {
                    "exitPipCalls": 0,
                    "setModeCalls": ["inline"],
                    "closedPip": true,
                    "closedEmpty": false
                },
                "ended_then_pagehide_report": [
                    {"active": true},
                    {"active": false, "ended": true},
                    {"active": false, "unloaded": true}
                ],
                "rollover_playing_after_pip_left": [
                    {"active": true},
                    {"active": false, "ended": true}
                ],
                "rollover_then_user_x": [
                    {"active": true},
                    {"active": false, "ended": false}
                ],
                "src_swap_report": [
                    {"active": true},
                    {"active": false, "ended": true}
                ],
                "dismissed_report": [
                    {"active": true},
                    {"active": false, "ended": false}
                ],
                "not_ready_auto": "notReady",
                "auto_skips_muted_preview": {
                    "autoPick": true,
                    "previewEntered": false,
                    "episodeEntered": true,
                    "manualPick": true,
                    "manualEntered": true
                },
                "separate_audio_auto_pip": {
                    "media": [
                        {"playing": true, "hasVideo": true, "muted": false}
                    ],
                    "splitPick": true,
                    "splitEntered": true
                },
                "separate_audio_prefers_audible_video": {
                    "splitPrefersAudible": true,
                    "previewEntered": false,
                    "mainEntered": true
                },
                "muted_only_skips_auto_pip": {
                    "media": [
                        {"playing": false, "hasVideo": false, "muted": false}
                    ],
                    "silentPick": "nothingPlaying",
                    "silentEntered": false
                },
                "separate_audio_ambiguous_skips_preview": {
                    "media": [
                        {"playing": true, "hasVideo": false, "muted": false}
                    ],
                    "ambiguousPick": "nothingPlaying",
                    "previewEntered": false,
                    "episodeEntered": false
                },
                "separate_audio_reopen_prefers_known_episode": {
                    "pausedEpisodePick": "nothingPlaying",
                    "knownEpisodePick": true,
                    "previewEntered": false,
                    "episodeEntered": true,
                    "lastMedia": {"playing": true, "hasVideo": true, "muted": false}
                },
                "separate_audio_ended_element_falls_through_to_next_episode": {
                    "nextEpisodePick": true,
                    "finishedEntered": false,
                    "nextEntered": true,
                    "lastMedia": {"playing": true, "hasVideo": true, "muted": false}
                }
            })
        );
    }

    #[test]
    fn scripts_call_the_page_bridge() {
        assert_eq!(
            media_script("seek", 3.5),
            "window.__ardia && window.__ardia.media(\"seek\", 3.5)"
        );
        assert!(media_script("play", f64::NAN).ends_with(", 0)"));
        assert_eq!(
            pip_script(true, false, false),
            "window.__ardia ? window.__ardia.pictureInPicture(true, false, false) : false"
        );
        assert_eq!(
            pip_script(true, true, true),
            "window.__ardia ? window.__ardia.pictureInPicture(true, true, true) : false"
        );
    }

    #[test]
    fn pip_report_parses_ended_flag_and_rejects_non_booleans() {
        assert_eq!(
            pip_report(&serde_json::json!({"active": false, "ended": true})),
            Some(PipReport {
                active: false,
                unloaded: false,
                ended: true,
            })
        );
        assert_eq!(
            pip_report(&serde_json::json!({"active": false, "ended": false})),
            Some(PipReport {
                active: false,
                unloaded: false,
                ended: false,
            })
        );
        assert_eq!(
            pip_report(&serde_json::json!({"active": false, "ended": "yes"})),
            None
        );
    }

    #[test]
    fn video_ending_in_picture_in_picture_while_away_reopens_when_the_next_video_plays() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, true), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            rule.report(&serde_json::json!({"active": false, "ended": true}), "main"),
            Some((false, Reported::default()))
        );
        assert!(!rule.held_until_back());
        assert!(rule.awaiting_next_play());
        assert_eq!(look(&mut rule, false, true, false), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Open);
        rule.answered_with_retry(rule.open_requests(), false, true);
        assert!(rule.awaiting_next_play());
        assert_eq!(look(&mut rule, false, true, true), Open);
        assert!(!rule.awaiting_next_play());
        assert_eq!(look(&mut rule, true, true, true), SightAction::Close);
    }

    #[test]
    fn user_closing_picture_in_picture_while_away_still_holds_and_never_reopens_on_next_play() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        let closed = rule
            .report(
                &serde_json::json!({"active": false, "ended": false}),
                "main",
            )
            .expect("close report");
        assert!(closed.1.held_now);
        assert!(rule.held_until_back());
        assert!(!rule.awaiting_next_play());
        assert_eq!(look(&mut rule, false, true, true), Nothing);
    }

    #[test]
    fn returning_to_a_tab_whose_view_is_still_hidden_defers_closing_picture_in_picture() {
        assert!(should_defer_pip_close(Some(true), None, false, true, 0));
        assert!(should_defer_pip_close(
            Some(true),
            None,
            false,
            true,
            PIP_RETURN_MAX_RETRIES - 1
        ));
        assert!(!should_defer_pip_close(
            Some(true),
            None,
            false,
            true,
            PIP_RETURN_MAX_RETRIES
        ));
        assert!(!should_defer_pip_close(Some(true), None, true, true, 0));
        assert!(!should_defer_pip_close(Some(true), None, false, false, 0));
        assert!(!should_defer_pip_close(
            Some(true),
            Some(false),
            false,
            true,
            0
        ));
        assert!(!should_defer_pip_close(Some(false), None, false, true, 0));
    }

    #[test]
    fn unloaded_picture_in_picture_and_navigation_commit_never_carry_autoplay_next() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            rule.report(
                &serde_json::json!({"active": false, "unloaded": true}),
                "main"
            ),
            Some((false, Reported::default()))
        );
        assert!(!rule.held_until_back());
        assert!(!rule.awaiting_next_play());
        assert_eq!(look(&mut rule, false, true, true), Nothing);

        let mut navigated = AutoPip::default();
        assert_eq!(away(&mut navigated, false, false), Open);
        assert_eq!(
            navigated.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            navigated.report(&serde_json::json!({"active": false, "ended": true}), "main"),
            Some((false, Reported::default()))
        );
        assert!(navigated.awaiting_next_play());
        navigated.committed();
        assert!(!navigated.awaiting_next_play());
        assert_eq!(look(&mut navigated, false, true, true), Nothing);

        let mut iframe_navigated = AutoPip::default();
        assert_eq!(away(&mut iframe_navigated, false, false), Open);
        assert_eq!(
            iframe_navigated.report(&serde_json::json!({"active": true}), "embed-1"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            iframe_navigated.report(
                &serde_json::json!({"active": false, "ended": true}),
                "embed-1"
            ),
            Some((false, Reported::default()))
        );
        assert_eq!(iframe_navigated.awaiting_next_play_frame(), Some("embed-1"));
        assert_eq!(
            iframe_navigated.report(
                &serde_json::json!({"active": false, "unloaded": true}),
                "embed-1"
            ),
            None
        );
        assert!(!iframe_navigated.awaiting_next_play());
        assert_eq!(iframe_navigated.awaiting_next_play_frame(), None);
        assert_eq!(look(&mut iframe_navigated, false, true, true), Nothing);
    }

    #[test]
    fn pick_pip_frame_preserves_manual_selection_and_restricts_auto_to_playing_video_frames() {
        let mut playing_videos = HashSet::new();
        playing_videos.insert("video-frame".to_owned());
        assert_eq!(
            pick_pip_frame(
                false,
                Some("paused-main"),
                None,
                Some("video-frame"),
                &playing_videos,
            )
            .as_deref(),
            Some("paused-main")
        );
        assert_eq!(
            pick_pip_frame(
                true,
                Some("audio-only-frame"),
                Some("video-frame"),
                None,
                &playing_videos,
            )
            .as_deref(),
            Some("video-frame")
        );
        assert_eq!(
            pick_pip_frame(
                true,
                Some("old-frame"),
                None,
                Some("video-frame"),
                &playing_videos,
            )
            .as_deref(),
            Some("video-frame")
        );
        playing_videos.insert("old-frame".to_owned());
        assert_eq!(
            pick_pip_frame(
                true,
                Some("old-frame"),
                None,
                Some("video-frame"),
                &playing_videos,
            )
            .as_deref(),
            Some("old-frame")
        );
        playing_videos.clear();
        assert_eq!(
            pick_pip_frame(false, Some("manual-frame"), None, None, &playing_videos).as_deref(),
            Some("manual-frame")
        );
    }

    #[test]
    fn picture_in_picture_frames_tracks_paused_iframes_for_closing() {
        let mut rule = AutoPip::default();
        assert_eq!(rule.picture_in_picture("embed-iframe", true), Some(true));
        let frames: Vec<&str> = rule.picture_in_picture_frames().collect();
        assert_eq!(frames, vec!["embed-iframe"]);
    }

    fn live_pip_tab(launch: &str) -> (Arc<AppCoordinator>, TabId) {
        let store = Arc::new(ardia_state::BrowserStore::in_memory(
            ardia_state::BrowserState::from_session(
                SessionData::fresh(LoadOptions::default()),
                1_795_000_000_000,
            ),
            ardia_state::ids::IdGen::with_launch(launch),
        ));
        let window = store
            .dispatch(Action::OpenWindow {
                kind: WindowKind::Main,
                profile: None,
                url: Some("https://example.test/watch".into()),
                frame: None,
            })
            .expect("open a window")
            .window
            .expect("the new window");
        let tab = store
            .snapshot()
            .active_tab(window.as_str())
            .expect("an active tab")
            .id
            .clone();
        let app = AppCoordinator::new(
            store,
            Arc::new(ardia_engine::MockBrowserEngine::new()),
            crate::CoordinatorConfig {
                scratch: true,
                ..crate::CoordinatorConfig::default()
            },
        );
        (app, tab)
    }

    #[test]
    fn hostile_pip_ended_and_unloaded_messages_do_not_mutate_state() {
        let (app, tab) = live_pip_tab("hostile-pip-tab");
        let send = |data: Value| {
            app.webkit_media_message(
                &tab,
                &PageMessage {
                    kind: "pip".into(),
                    data,
                    frame: "main".into(),
                    main_frame: true,
                    origin: Some("https://example.test".into()),
                    autofill: false,
                    page_url: Some("https://example.test/watch".into()),
                },
            );
        };
        send(serde_json::json!({"active": true}));
        assert!(app.bridge.lock().media.book.pip_open.contains(&tab));
        for hostile in [
            serde_json::json!({"active": false, "ended": "true"}),
            serde_json::json!({"active": false, "ended": 1}),
            serde_json::json!({"active": false, "ended": {}}),
            serde_json::json!({"active": false, "ended": []}),
            serde_json::json!({"active": false, "ended": null}),
            serde_json::json!({"active": false, "unloaded": "true"}),
            serde_json::json!({"active": false, "unloaded": 1}),
            serde_json::json!({"active": false, "unloaded": null}),
            serde_json::json!({"active": "false", "ended": true}),
        ] {
            send(hostile);
            assert!(app.bridge.lock().media.book.pip_open.contains(&tab));
            with_book(|book| {
                let media = book.tabs.get(&tab).expect("tab media");
                assert!(media.rule.reported_active());
                assert!(!media.rule.held_until_back());
                assert!(!media.rule.awaiting_next_play());
            });
        }
        app.webkit_media_closed(&tab);
    }

    #[test]
    fn not_ready_at_retry_cap_keeps_pending_frame_without_restarting_timers_and_counts_reopen_once_when_active()
     {
        let mut initial = AutoPip::default();
        assert_eq!(away(&mut initial, false, false), Open);
        assert!(initial.answered_with_retry_in_frame(
            initial.open_requests(),
            false,
            true,
            Some("main")
        ));
        assert_eq!(look(&mut initial, false, true, true), Open);
        let first_active = initial
            .report(&serde_json::json!({"active": true}), "main")
            .expect("initial active");
        assert!(!first_active.1.reopened_next_video);

        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            rule.report(&serde_json::json!({"active": false, "ended": true}), "main"),
            Some((false, Reported::default()))
        );
        for _ in 0..NOT_READY_MAX_RETRIES {
            assert_eq!(look(&mut rule, false, true, true), Open);
            assert!(rule.answered_with_retry_in_frame(
                rule.open_requests(),
                false,
                true,
                Some("main")
            ));
        }
        assert_eq!(look(&mut rule, false, true, true), Open);
        assert!(!rule.answered_with_retry_in_frame(
            rule.open_requests(),
            false,
            true,
            Some("main")
        ));
        assert_eq!(rule.awaiting_next_play_frame(), Some("main"));
        assert_eq!(look(&mut rule, false, true, true), Open);
        let reopened = rule
            .report(&serde_json::json!({"active": true}), "main")
            .expect("reopened active");
        assert!(reopened.1.reopened_next_video);
        let second_frame = rule
            .report(&serde_json::json!({"active": true}), "other")
            .expect("other active");
        assert!(!second_frame.1.reopened_next_video);
    }

    #[test]
    fn iframe_unload_clearing_pending_reopen_also_clears_pip_return_scheduled() {
        let (app, tab) = live_pip_tab("iframe-unload-return-reset-tab");
        with_book(|book| {
            let media = book.tabs.entry(tab.clone()).or_default();
            assert_eq!(media.rule.sight(false, false, true, true, true), Open);
            let _ = media
                .rule
                .report(&serde_json::json!({"active": true}), "embed-1");
            let _ = media.rule.report(
                &serde_json::json!({"active": false, "ended": true}),
                "embed-1",
            );
            media.pip_return_scheduled = true;
            media.pip_return_retries = 3;
        });
        app.webkit_media_message(
            &tab,
            &PageMessage {
                kind: "pip".into(),
                data: serde_json::json!({"active": false, "unloaded": true}),
                frame: "embed-1".into(),
                main_frame: false,
                origin: Some("https://embed.test".into()),
                autofill: false,
                page_url: Some("https://example.test/watch".into()),
            },
        );
        with_book(|book| {
            let media = book.tabs.get(&tab).expect("tab media");
            assert!(!media.rule.awaiting_next_play());
            assert!(!media.pip_return_scheduled);
            assert_eq!(media.pip_return_retries, 0);
            assert_eq!(media.document_generation, 1);
        });
        app.webkit_media_closed(&tab);
    }

    #[test]
    fn nothing_playing_keeps_next_video_reopen_pending_without_scheduling_retry() {
        let mut initial = AutoPip::default();
        assert_eq!(away(&mut initial, false, false), Open);
        assert!(!initial.answered_open_in_frame(
            initial.open_requests(),
            AutoPipAnswer::NothingPlaying,
            Some("main"),
        ));
        assert!(!initial.awaiting_next_play());
        assert_eq!(look(&mut initial, false, true, true), Nothing);

        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "embed-1"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            rule.report(
                &serde_json::json!({"active": false, "ended": true}),
                "embed-1"
            ),
            Some((false, Reported::default()))
        );
        assert_eq!(look(&mut rule, false, true, true), Open);
        assert!(!rule.awaiting_next_play());
        assert!(!rule.answered_open_in_frame(
            rule.open_requests(),
            AutoPipAnswer::NothingPlaying,
            Some("embed-1"),
        ));
        assert_eq!(rule.awaiting_next_play_frame(), Some("embed-1"));
        assert_eq!(look(&mut rule, false, true, false), Nothing);
        assert_eq!(look(&mut rule, false, true, true), Open);
        let reopened = rule
            .report(&serde_json::json!({"active": true}), "embed-1")
            .expect("reopened active");
        assert!(reopened.1.reopened_next_video);

        let mut unloaded = AutoPip::default();
        assert_eq!(away(&mut unloaded, false, false), Open);
        assert_eq!(
            unloaded.report(&serde_json::json!({"active": true}), "embed-2"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            unloaded.report(
                &serde_json::json!({"active": false, "ended": true}),
                "embed-2"
            ),
            Some((false, Reported::default()))
        );
        assert_eq!(look(&mut unloaded, false, true, true), Open);
        assert!(!unloaded.answered_open_in_frame(
            unloaded.open_requests(),
            AutoPipAnswer::NothingPlaying,
            Some("embed-2"),
        ));
        assert_eq!(unloaded.awaiting_next_play_frame(), Some("embed-2"));
        assert_eq!(
            unloaded.report(
                &serde_json::json!({"active": false, "unloaded": true}),
                "embed-2"
            ),
            None
        );
        assert!(!unloaded.awaiting_next_play());
        assert_eq!(look(&mut unloaded, false, true, true), Nothing);

        let mut failed = AutoPip::default();
        assert_eq!(away(&mut failed, false, false), Open);
        assert_eq!(
            failed.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            failed.report(&serde_json::json!({"active": false, "ended": true}), "main"),
            Some((false, Reported::default()))
        );
        assert_eq!(look(&mut failed, false, true, true), Open);
        assert!(!failed.answered_open_in_frame(
            failed.open_requests(),
            AutoPipAnswer::Failed,
            Some("main"),
        ));
        assert!(!failed.awaiting_next_play());
        assert_eq!(look(&mut failed, false, true, true), Nothing);
    }

    #[test]
    fn document_commit_clears_in_flight_auto_open_without_dropping_reported_active_pip() {
        let mut in_flight = AutoPip::default();
        assert_eq!(away(&mut in_flight, false, false), Open);
        assert!(in_flight.active_or_opening());
        in_flight.committed();
        assert!(!in_flight.active_or_opening());
        assert_eq!(look(&mut in_flight, true, true, false), Nothing);

        let mut active = AutoPip::default();
        assert_eq!(away(&mut active, false, false), Open);
        assert_eq!(
            active.report(&serde_json::json!({"active": true}), "main"),
            Some((true, Reported::default()))
        );
        active.committed();
        assert!(active.active_or_opening());
        assert_eq!(look(&mut active, true, true, true), SightAction::Close);
    }

    #[test]
    fn autoplay_next_stays_scoped_to_ended_frame_and_ignores_unrelated_iframe() {
        let mut rule = AutoPip::default();
        assert_eq!(away(&mut rule, false, false), Open);
        assert_eq!(
            rule.report(&serde_json::json!({"active": true}), "embed-1"),
            Some((true, Reported::default()))
        );
        assert_eq!(
            rule.report(
                &serde_json::json!({"active": false, "ended": true}),
                "embed-1"
            ),
            Some((false, Reported::default()))
        );
        let mut playing_videos = HashSet::new();
        playing_videos.insert("ad-iframe".to_owned());
        let expected = rule.awaiting_next_play_frame().map(str::to_owned);
        assert_eq!(expected.as_deref(), Some("embed-1"));
        assert!(
            !expected
                .as_deref()
                .is_some_and(|frame| playing_videos.contains(frame))
        );
        assert_eq!(look(&mut rule, false, true, false), Nothing);
        playing_videos.insert("embed-1".to_owned());
        assert!(
            expected
                .as_deref()
                .is_some_and(|frame| playing_videos.contains(frame))
        );
        assert_eq!(look(&mut rule, false, true, true), Open);
    }
}
