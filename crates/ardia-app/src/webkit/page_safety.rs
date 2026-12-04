use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use objc2::Message as _;
use std::path::PathBuf;
use std::sync::{Mutex as SafetyMutex, OnceLock as SafetyOnce};

use crate::webkit::page_events::PageEvent;
use crate::webkit::page_text::{self as text, Interstitial};
use crate::webkit::{certs, downloads};

type Answered = Box<dyn FnOnce(isize, Option<String>)>;
type Cancelled = Box<dyn FnOnce()>;

struct DialogRequest {
    title: String,
    message: String,
    buttons: Vec<&'static str>,
    field: Option<String>,
    offers_suppression: bool,
    answered: Answered,
    cancelled: Cancelled,
}

struct ShownDialog {
    settled: Rc<Cell<bool>>,
    cancelled: Rc<RefCell<Option<Cancelled>>>,
    sheet: Option<Retained<AnyObject>>,
}

struct FilePanelSlot {
    id: u64,
    answer: crate::webkit::answer::SharedAnswer<Option<Vec<String>>>,
    panel: Option<Retained<AnyObject>>,
}

struct HeldBlocked {
    id: String,
    url: String,
    background: bool,
    item: usize,
}

#[derive(Default)]
struct Safety {
    private: bool,
    waiting: VecDeque<DialogRequest>,
    shown: Option<ShownDialog>,
    file_panel: Option<FilePanelSlot>,
    script_dialogs: usize,
    suppressed: bool,
    retry_queued: bool,
    showing_error: bool,
    error_url: Option<String>,
    error_title: String,
    token: String,
    interstitial: Option<Interstitial>,
    trust_check: u64,
    popups: Vec<HeldBlocked>,
    last_popup: u64,
    pending_hsts: Option<(String, String)>,
    history_generation: u64,
    strict_url: Option<String>,
    strict_loading: bool,
}

type ExternalGrant = (String, String, String);
type PendingExternal = (String, Option<ExternalGrant>, Option<TabId>);

thread_local! {
    static SAFETY: RefCell<HashMap<usize, Safety>> = RefCell::new(HashMap::new());
    static PENDING_EXTERNAL: RefCell<HashMap<String, PendingExternal>> = RefCell::new(HashMap::new());
    static EXTERNAL_GRANTS: RefCell<HashSet<ExternalGrant>> = RefCell::new(HashSet::new());
    static NEXT_EXTERNAL: Cell<u64> = const { Cell::new(0) };
    static NEXT_TRUST: Cell<u64> = const { Cell::new(0) };
    static FILE_PANEL_SEQ: Cell<u64> = const { Cell::new(0) };
    static HISTORY_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static CHALLENGES: RefCell<HashMap<u64, crate::counted::Counted<ChallengeAnswer>>> = RefCell::new(HashMap::new());
    static NEXT_CHALLENGE: Cell<u64> = const { Cell::new(0) };
}

type MainJob = Box<dyn FnOnce() + Send>;

type QueuedJob = crate::counted::Counted<MainJob>;

fn main_jobs() -> &'static SafetyMutex<Vec<QueuedJob>> {
    static JOBS: SafetyOnce<SafetyMutex<Vec<QueuedJob>>> = SafetyOnce::new();
    JOBS.get_or_init(|| SafetyMutex::new(Vec::new()))
}

pub const MAIN_JOBS_DROPPED: &str = "webkit_main_jobs_dropped_after_close";

struct PumpSlot<P> {
    pump: Option<P>,
    closed: bool,
}

impl<P> PumpSlot<P> {
    const fn new() -> Self {
        Self {
            pump: None,
            closed: false,
        }
    }

    fn open_with(&mut self, make: impl FnOnce() -> P) -> bool {
        if self.closed {
            return false;
        }
        if self.pump.is_none() {
            self.pump = Some(make());
        }
        true
    }

    fn current(&self) -> Option<&P> {
        self.pump.as_ref()
    }

    fn close(&mut self) -> Option<P> {
        self.closed = true;
        self.pump.take()
    }
}

struct SentPump(Retained<MainPump>);

unsafe impl Send for SentPump {}

fn pump_slot() -> &'static SafetyMutex<PumpSlot<SentPump>> {
    static SLOT: SafetyMutex<PumpSlot<SentPump>> = SafetyMutex::new(PumpSlot::new());
    &SLOT
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ArdiaGpuiWebKitMainPump"]
    struct MainPump;

    unsafe impl NSObjectProtocol for MainPump {}

    impl MainPump {
        #[unsafe(method(ardiaRunJobs))]
        fn run_jobs(&self) {
            let jobs: Vec<QueuedJob> = main_jobs()
                .lock()
                .map(|mut jobs| std::mem::take(&mut *jobs))
                .unwrap_or_default();
            for job in jobs {
                let _counting = job.enter();
                job.into_inner()();
            }
        }
    }
);

fn ensure_pump() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Ok(mut slot) = pump_slot().lock() else {
        return false;
    };
    slot.open_with(|| {
        let this = MainPump::alloc(mtm).set_ivars(());
        SentPump(unsafe { msg_send![super(this), init] })
    })
}

pub fn close_main_pump() {
    let closed = pump_slot().lock().ok().and_then(|mut slot| slot.close());
    let waiting: Vec<QueuedJob> = main_jobs()
        .lock()
        .map(|mut jobs| std::mem::take(&mut *jobs))
        .unwrap_or_default();
    for job in waiting {
        let _counting = job.enter();
        count_dropped_job();
        drop(job.into_inner());
    }
    answer_parked_challenges();
    crate::webkit::downloads::answer_waiting_destinations();
    drop(closed);
}

fn count_dropped_job() {
    ardia_telemetry::counts::count(MAIN_JOBS_DROPPED);
}

fn on_main(job: MainJob) {
    let Ok(slot) = pump_slot().lock() else {
        count_dropped_job();
        return;
    };
    let Some(pump) = slot.current() else {
        drop(slot);
        count_dropped_job();
        return;
    };
    if let Ok(mut jobs) = main_jobs().lock() {
        jobs.push(crate::counted::Counted::new(job));
    }
    unsafe {
        let _: () = msg_send![
            &*pump.0,
            performSelectorOnMainThread: sel!(ardiaRunJobs),
            withObject: None::<&AnyObject>,
            waitUntilDone: false
        ];
    }
}

type ChallengeAnswer = crate::webkit::answer::Answer<Option<HeldTrust>>;

struct HeldTrust(*const OpaqueSecTrust);

unsafe impl Send for HeldTrust {}

impl HeldTrust {
    unsafe fn retain(trust: *const OpaqueSecTrust) -> Self {
        Self(unsafe { security::CFRetain(trust.cast()) }.cast())
    }

    #[cfg(test)]
    unsafe fn adopt(retained: *const c_void) -> Self {
        Self(retained.cast())
    }

    fn trust(&self) -> *const OpaqueSecTrust {
        self.0
    }

    fn address(&self) -> usize {
        self.0 as usize
    }
}

impl Drop for HeldTrust {
    fn drop(&mut self) {
        unsafe { security::CFRelease(self.0.cast()) };
    }
}

fn park_challenge(answer: ChallengeAnswer) -> u64 {
    let id = NEXT_CHALLENGE.with(|next| {
        let id = next.get() + 1;
        next.set(id);
        id
    });
    CHALLENGES.with(|parked| {
        parked
            .borrow_mut()
            .insert(id, crate::counted::Counted::new(answer))
    });
    id
}

fn take_challenge(id: u64) -> Option<ChallengeAnswer> {
    CHALLENGES
        .with(|parked| parked.borrow_mut().remove(&id))
        .map(crate::counted::Counted::into_inner)
}

fn answer_parked_challenges() {
    let parked = CHALLENGES.with(|parked| std::mem::take(&mut *parked.borrow_mut()));
    for (_, answer) in parked {
        let _counting = answer.enter();
        drop(answer.into_inner());
    }
}

fn check_challenge_off_main(
    answer: ChallengeAnswer,
    trust: HeldTrust,
    evaluate: impl FnOnce(&HeldTrust) -> Vec<String> + Send + 'static,
    allows: impl FnOnce(&[String]) -> bool + Send + 'static,
    spawn: impl FnOnce(MainJob) -> std::io::Result<()>,
    post: impl FnOnce(MainJob) + Send + 'static,
) {
    let id = park_challenge(answer);
    let work: MainJob = Box::new(move || {
        let errors = evaluate(&trust);
        post(Box::new(move || {
            let Some(answer) = take_challenge(id) else {
                return;
            };
            if allows(&errors) {
                answer.give(Some(trust));
            } else {
                answer.give(None);
            }
        }));
    });
    if spawn(work).is_err()
        && let Some(answer) = take_challenge(id)
    {
        answer.give(None);
    }
}

fn key(delegate: &PageDelegate) -> usize {
    delegate as *const PageDelegate as usize
}

fn with_safety<R>(delegate: &PageDelegate, run: impl FnOnce(&mut Safety) -> R) -> R {
    SAFETY.with(|map| run(map.borrow_mut().entry(key(delegate)).or_default()))
}

fn known_safety<R>(delegate: &PageDelegate, read: impl FnOnce(&Safety) -> R) -> Option<R> {
    SAFETY.with(|map| map.borrow().get(&key(delegate)).map(read))
}

fn forget_safety(delegate: &PageDelegate) {
    cancel_dialogs(delegate);
    SAFETY.with(|map| map.borrow_mut().remove(&key(delegate)));
}

fn set_private(delegate: &PageDelegate, private: bool) {
    ensure_pump();
    with_safety(delegate, |s| s.private = private);
}

fn store_key(delegate: &PageDelegate) -> (String, bool) {
    let profile = delegate.ivars().profile.borrow().clone();
    let private = with_safety(delegate, |s| s.private);
    if private {
        (format!("private@{}", private_base(&profile)), true)
    } else {
        (profile, false)
    }
}

fn foremost_window(delegate: &PageDelegate) -> Option<Retained<AnyObject>> {
    let web = delegate.web()?;
    if delegate.ivars().tab.borrow().is_none() {
        return None;
    }
    let hidden: bool = unsafe { msg_send![&*web, isHiddenOrHasHiddenAncestor] };
    if hidden {
        return None;
    }
    unsafe { msg_send![&*web, window] }
}

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

fn frame_host(frame: &WKFrameInfo) -> String {
    unsafe { frame.securityOrigin().host() }.to_string()
}

fn present_script(delegate: &PageDelegate, request: DialogRequest) {
    let blocked = with_safety(delegate, |s| s.suppressed) || background();
    if blocked {
        (request.cancelled)();
        return;
    }
    let offers_suppression = with_safety(delegate, |s| {
        s.script_dialogs += 1;
        s.script_dialogs > 1
    });
    present_dialog(delegate, request, offers_suppression);
}

fn present_dialog(delegate: &PageDelegate, request: DialogRequest, offers_suppression: bool) {
    let full = with_safety(delegate, |s| s.waiting.len() >= text::MAX_WAITING_DIALOGS);
    if full {
        (request.cancelled)();
        return;
    }
    with_safety(delegate, |s| {
        s.waiting.push_back(DialogRequest {
            offers_suppression,
            ..request
        })
    });
    show_next_dialog(delegate);
}

fn retry_dialogs_later(delegate: &PageDelegate) {
    let queued = with_safety(delegate, |s| std::mem::replace(&mut s.retry_queued, true));
    if queued {
        return;
    }
    unsafe {
        let _: () = msg_send![
            delegate,
            performSelector: sel!(ardiaShowNextDialog),
            withObject: None::<&AnyObject>,
            afterDelay: 0.5f64
        ];
    }
}

fn show_next_dialog(delegate: &PageDelegate) {
    with_safety(delegate, |s| s.retry_queued = false);
    let busy = with_safety(delegate, |s| s.shown.is_some() || s.waiting.is_empty());
    if busy {
        return;
    }
    let Some(window) = foremost_window(delegate) else {
        retry_dialogs_later(delegate);
        return;
    };
    let Some(request) = with_safety(delegate, |s| s.waiting.pop_front()) else {
        return;
    };
    let offers = request.offers_suppression;
    let settled = Rc::new(Cell::new(false));
    let cancelled = Rc::new(RefCell::new(Some(request.cancelled)));
    with_safety(delegate, |s| {
        s.shown = Some(ShownDialog {
            settled: settled.clone(),
            cancelled: cancelled.clone(),
            sheet: None,
        })
    });
    let me: Retained<PageDelegate> = delegate.retain();
    unsafe {
        let alert: Retained<AnyObject> = msg_send![objc2::class!(NSAlert), new];
        let _: () = msg_send![&*alert, setMessageText: &*ns(&request.title)];
        let _: () = msg_send![&*alert, setInformativeText: &*ns(&request.message)];
        for title in &request.buttons {
            let _: Retained<AnyObject> = msg_send![&*alert, addButtonWithTitle: &*ns(title)];
        }
        let field: Option<Retained<AnyObject>> = request.field.as_ref().map(|value| {
            let field: Retained<AnyObject> = msg_send![objc2::class!(NSTextField), new];
            let _: () = msg_send![
                &*field,
                setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 24.0))
            ];
            let _: () = msg_send![&*field, setStringValue: &*ns(value)];
            let _: () = msg_send![&*alert, setAccessoryView: &*field];
            let alert_window: Retained<AnyObject> = msg_send![&*alert, window];
            let _: () = msg_send![&*alert_window, setInitialFirstResponder: &*field];
            field
        });
        if offers {
            let _: () = msg_send![&*alert, setShowsSuppressionButton: true];
            let button: Option<Retained<AnyObject>> = msg_send![&*alert, suppressionButton];
            if let Some(button) = button {
                let _: () = msg_send![&*button, setTitle: &*ns(text::SUPPRESS_DIALOGS)];
            }
        }
        let answered = RefCell::new(Some(request.answered));
        let keep_alert = alert.clone();
        let block = RcBlock::new(move |response: isize| {
            if settled.replace(true) {
                return;
            }
            with_safety(&me, |s| s.shown = None);
            if offers {
                let button: Option<Retained<AnyObject>> =
                    msg_send![&*keep_alert, suppressionButton];
                let on: isize = button.map(|b| msg_send![&*b, state]).unwrap_or(0);
                if on == 1 {
                    with_safety(&me, |s| s.suppressed = true);
                }
            }
            let value = field.as_ref().map(|f| {
                let value: Retained<NSString> = msg_send![&**f, stringValue];
                value.to_string()
            });
            if let Some(answered) = answered.borrow_mut().take() {
                answered(response, value);
            }
            let _: () = msg_send![
                &*me,
                performSelector: sel!(ardiaShowNextDialog),
                withObject: None::<&AnyObject>,
                afterDelay: 0.0f64
            ];
        });
        let _: () =
            msg_send![&*alert, beginSheetModalForWindow: &*window, completionHandler: &*block];
        let sheet: Retained<AnyObject> = msg_send![&*alert, window];
        with_safety(delegate, |s| {
            if let Some(shown) = s.shown.as_mut() {
                shown.sheet = Some(sheet);
            }
        });
    }
}

fn cancel_dialogs(delegate: &PageDelegate) {
    let (dropped, shown, file_panel) = with_safety(delegate, |s| {
        (
            std::mem::take(&mut s.waiting),
            s.shown.take(),
            s.file_panel.take(),
        )
    });
    if let Some(slot) = file_panel {
        slot.answer.give(None);
        if let Some(panel) = &slot.panel {
            crate::webkit::file_panel::mac::dismiss(panel);
        }
    }
    for request in dropped {
        (request.cancelled)();
    }
    let Some(shown) = shown else {
        return;
    };
    if let Some(sheet) = &shown.sheet {
        unsafe {
            let parent: Option<Retained<AnyObject>> = msg_send![&**sheet, sheetParent];
            if let Some(parent) = parent {
                let _: () = msg_send![&*parent, endSheet: &**sheet, returnCode: -1001isize];
            }
        }
    }
    if !shown.settled.replace(true)
        && let Some(cancel) = shown.cancelled.borrow_mut().take()
    {
        cancel();
    }
}

fn page_changed(delegate: &PageDelegate) {
    cancel_dialogs(delegate);
    with_safety(delegate, |s| {
        s.script_dialogs = 0;
        s.suppressed = false;
    });
}

fn script_alert(
    delegate: &PageDelegate,
    message: &str,
    frame: &WKFrameInfo,
    handler: RcBlock<dyn Fn()>,
) {
    let title = text::sheet_title(&frame_host(frame));
    let message = text::elided_message(message);
    if foremost_window(delegate).is_none() {
        handler.call(());
        if with_safety(delegate, |s| s.suppressed) || background() {
            return;
        }
        present_script(
            delegate,
            DialogRequest {
                title,
                message,
                buttons: vec!["OK"],
                field: None,
                offers_suppression: false,
                answered: Box::new(|_, _| {}),
                cancelled: Box::new(|| {}),
            },
        );
        return;
    }
    let once = crate::webkit::answer::Answer::new((), move |()| handler.call(())).shared();
    let again = once.clone();
    present_script(
        delegate,
        DialogRequest {
            title,
            message,
            buttons: vec!["OK"],
            field: None,
            offers_suppression: false,
            answered: Box::new(move |_, _| once.give(())),
            cancelled: Box::new(move || again.give(())),
        },
    );
}

fn script_confirm(
    delegate: &PageDelegate,
    message: &str,
    frame: &WKFrameInfo,
    handler: RcBlock<dyn Fn(Bool)>,
) {
    if foremost_window(delegate).is_none() {
        handler.call((Bool::NO,));
        return;
    }
    let once = crate::webkit::answer::Answer::new(false, move |ok: bool| {
        handler.call((Bool::new(ok),));
    })
    .shared();
    let again = once.clone();
    present_script(
        delegate,
        DialogRequest {
            title: text::sheet_title(&frame_host(frame)),
            message: text::elided_message(message),
            buttons: vec!["OK", "Cancel"],
            field: None,
            offers_suppression: false,
            answered: Box::new(move |response, _| once.give(response == 1000)),
            cancelled: Box::new(move || again.give(false)),
        },
    );
}

fn script_prompt(
    delegate: &PageDelegate,
    message: &str,
    default: Option<&NSString>,
    frame: &WKFrameInfo,
    handler: RcBlock<dyn Fn(*mut NSString)>,
) {
    if foremost_window(delegate).is_none() {
        handler.call((std::ptr::null_mut(),));
        return;
    }
    let once = crate::webkit::answer::Answer::new(None, move |answer: Option<String>| match answer
        .map(|answer| ns(&answer))
    {
        Some(answer) => handler.call((Retained::as_ptr(&answer).cast_mut(),)),
        None => handler.call((std::ptr::null_mut(),)),
    })
    .shared();
    let again = once.clone();
    let initial = text::elided_prompt_text(&default.map(|d| d.to_string()).unwrap_or_default());
    present_script(
        delegate,
        DialogRequest {
            title: text::sheet_title(&frame_host(frame)),
            message: text::elided_message(message),
            buttons: vec!["OK", "Cancel"],
            field: Some(initial),
            offers_suppression: false,
            answered: Box::new(move |response, value| {
                once.give((response == 1000).then(|| value.unwrap_or_default()));
            }),
            cancelled: Box::new(move || again.give(None)),
        },
    );
}

fn run_open_panel(
    delegate: &PageDelegate,
    parameters: &AnyObject,
    frame: &AnyObject,
    handler: RcBlock<dyn Fn(*mut AnyObject)>,
) {
    use crate::webkit::file_panel::{self, mac as panels};
    let answer =
        crate::webkit::answer::Answer::new(None, move |paths: Option<Vec<String>>| match paths {
            Some(paths) => {
                let urls = panels::file_urls(&paths);
                handler.call((Retained::as_ptr(&urls).cast::<AnyObject>().cast_mut(),));
            }
            None => handler.call((std::ptr::null_mut(),)),
        })
        .shared();
    let tab = delegate.ivars().tab.borrow().clone();
    let live = tab.as_ref().is_some_and(|tab| {
        with_page(tab, |page| std::ptr::eq(&*page.delegate, delegate)).unwrap_or(false)
    });
    let (Some(tab), Some(window), true) = (tab, foremost_window(delegate), live) else {
        return answer.give(None);
    };
    if with_safety(delegate, |s| s.file_panel.is_some()) {
        return answer.give(None);
    }
    let mut ask = panels::ask_of(parameters, frame);
    ask.documents = Some(delegate.ivars().committed_document.get());
    crate::webkit::telemetry::note_webkit_count("filePanel");
    match file_panel::armed(&tab, &ask) {
        ArmedPanel::Chose(paths) => return answer.give(file_panel::picks(paths, ask.multiple)),
        ArmedPanel::Cancel => return answer.give(None),
        ArmedPanel::NotArmed => {}
    }
    if background() {
        log::info!("[webkit] file panel (background mode, not shown)");
        return answer.give(None);
    }
    let id = FILE_PANEL_SEQ.with(|seq| {
        seq.set(seq.get() + 1);
        seq.get()
    });
    with_safety(delegate, |s| {
        s.file_panel = Some(FilePanelSlot {
            id,
            answer: answer.clone(),
            panel: None,
        })
    });
    let key = key(delegate);
    let release = move || {
        SAFETY.with(|map| {
            if let Some(s) = map.borrow_mut().get_mut(&key)
                && s.file_panel.as_ref().is_some_and(|slot| slot.id == id)
            {
                s.file_panel = None;
            }
        });
    };
    let picked = answer.clone();
    let shown = panels::show(
        &window,
        &ask,
        parameters,
        Box::new(move |paths| {
            release();
            picked.give(paths);
        }),
    );
    match shown {
        Some(panel) => with_safety(delegate, |s| {
            if let Some(slot) = s.file_panel.as_mut().filter(|slot| slot.id == id) {
                slot.panel = Some(panel);
            }
        }),
        None => {
            SAFETY.with(|map| {
                if let Some(s) = map.borrow_mut().get_mut(&key)
                    && s.file_panel.as_ref().is_some_and(|slot| slot.id == id)
                {
                    s.file_panel = None;
                }
            });
            answer.give(None);
        }
    }
}

fn origin_of_frame(frame: &WKFrameInfo) -> Option<String> {
    let origin = unsafe { frame.securityOrigin() };
    let host = unsafe { origin.host() }.to_string();
    if host.is_empty() {
        return None;
    }
    let scheme = unsafe { origin.protocol() }.to_string();
    let port = unsafe { origin.port() };
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => 0,
    };
    Some(if port == 0 || port as i64 == default {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    })
}

fn app_for(url: &NSURL) -> Option<(String, String)> {
    unsafe {
        let workspace: Retained<AnyObject> = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let app: Option<Retained<NSURL>> = msg_send![&*workspace, URLForApplicationToOpenURL: url];
        let path = app?.path()?.to_string();
        let manager: Retained<AnyObject> = msg_send![objc2::class!(NSFileManager), defaultManager];
        let display: Retained<NSString> = msg_send![&*manager, displayNameAtPath: &*ns(&path)];
        let name = display.to_string();
        let name = name.strip_suffix(".app").unwrap_or(&name).to_owned();
        Some((name, path))
    }
}

fn icon_data_url(app_path: &str) -> Option<String> {
    unsafe {
        let workspace: Retained<AnyObject> = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let icon: Retained<AnyObject> = msg_send![&*workspace, iconForFile: &*ns(app_path)];
        let _: () = msg_send![&*icon, setSize: NSSize::new(64.0, 64.0)];
        let tiff: Option<Retained<AnyObject>> = msg_send![&*icon, TIFFRepresentation];
        let rep: Option<Retained<AnyObject>> =
            msg_send![objc2::class!(NSBitmapImageRep), imageRepWithData: &*tiff?];
        let empty: Retained<AnyObject> = msg_send![objc2::class!(NSDictionary), dictionary];
        let png: Option<Retained<AnyObject>> =
            msg_send![&*rep?, representationUsingType: 4usize, properties: &*empty];
        let png = png?;
        let bytes: *const c_void = msg_send![&*png, bytes];
        let bytes = bytes.cast::<u8>();
        let length: usize = msg_send![&*png, length];
        if bytes.is_null() {
            return None;
        }
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(std::slice::from_raw_parts(bytes, length));
        Some(format!("data:image/png;base64,{encoded}"))
    }
}

fn open_external(url: &str, from: Option<TabId>) {
    if background() {
        log::info!("[webkit] external URL (background mode, not opened)");
        if crate::little_handoff::is_app_link(url) {
            crate::little_handoff::app_link_opened_from(from);
        }
        return;
    }
    let Some(target) = NSURL::URLWithString(&ns(url)) else {
        return;
    };
    let opened: bool = unsafe {
        let workspace: Retained<AnyObject> = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        msg_send![&*workspace, openURL: &*target]
    };
    if opened && crate::little_handoff::is_app_link(url) {
        crate::little_handoff::app_link_opened_from(from);
    }
}

fn external_request(delegate: &PageDelegate, url: &NSURL, text_url: &str, origin: Option<String>) {
    let scheme = url
        .scheme()
        .map(|s| s.to_string().to_lowercase())
        .unwrap_or_default();
    if scheme.is_empty() || text::BLOCKED_SCHEMES.contains(&scheme.as_str()) {
        log::info!("[webkit] refused a link to the {scheme}: scheme");
        return;
    }
    let app = app_for(url);
    let from = delegate.ivars().tab.borrow().clone();
    let (store, private) = store_key(delegate);
    let trusted = origin.as_deref().is_some_and(text::is_trustworthy);
    let rememberable = match (&app, &origin) {
        (Some((name, _)), Some(origin)) if trusted && !private => {
            Some((store, origin.clone(), scheme.clone(), name.clone()))
        }
        _ => None,
    };
    if let Some((store, origin, scheme, _)) = &rememberable
        && EXTERNAL_GRANTS.with(|g| {
            g.borrow()
                .contains(&(store.clone(), origin.clone(), scheme.clone()))
        })
    {
        open_external(text_url, from);
        return;
    }
    let id = NEXT_EXTERNAL.with(|n| {
        let next = n.get() + 1;
        n.set(next);
        format!("wk-external-{next}")
    });
    if app.is_some() {
        PENDING_EXTERNAL.with(|p| {
            let mut p = p.borrow_mut();
            if p.len() >= 50 {
                p.clear();
            }
            p.insert(
                id.clone(),
                (
                    text_url.to_owned(),
                    rememberable.clone().map(|(s, o, k, _)| (s, o, k)),
                    from,
                ),
            );
        });
    }
    let icon = app.as_ref().and_then(|(_, path)| icon_data_url(path));
    let request = text::external_app_request(&text::ExternalApp {
        id: &id,
        url: text_url,
        scheme: &scheme,
        origin: origin.as_deref(),
        app: app.as_ref().map(|(n, _)| n.as_str()),
        app_path: app.as_ref().map(|(_, p)| p.as_str()),
        icon: icon.as_deref(),
        rememberable: rememberable.is_some(),
    });
    delegate.emit(WebKitEvent::Page(PageEvent::ExternalApp(request)));
}

pub fn resolve_external(id: &str, open: bool, remember: bool) {
    let Some((url, rememberable, from)) = PENDING_EXTERNAL.with(|p| p.borrow_mut().remove(id))
    else {
        return;
    };
    if !open {
        return;
    }
    if remember && let Some(grant) = rememberable {
        EXTERNAL_GRANTS.with(|g| g.borrow_mut().insert(grant));
    }
    open_external(&url, from);
}

fn current_item(web: &WKWebView) -> usize {
    unsafe { web.backForwardList().currentItem() }
        .map(|item| Retained::as_ptr(&item) as usize)
        .unwrap_or(0)
}

fn popup_origin(web: &WKWebView) -> Option<String> {
    text::origin_of(&current_url(web))
}

fn popups_allowed(delegate: &PageDelegate, web: &WKWebView) -> bool {
    let profile = delegate.ivars().profile.borrow().clone();
    popup_origin(web).is_some_and(|origin| {
        crate::webkit::site_answers::answer(&profile, &origin, crate::webkit::site_answers::POPUPS)
            == Some(true)
    })
}

fn block_popup(delegate: &PageDelegate, web: &WKWebView, url: String, background: bool) {
    let item = current_item(web);
    let id = with_safety(delegate, |s| {
        s.last_popup += 1;
        let id = s.last_popup.to_string();
        s.popups.retain(|p| p.item == item);
        s.popups.push(HeldBlocked {
            id: id.clone(),
            url: url.clone(),
            background,
            item,
        });
        if s.popups.len() > text::BLOCKED_POPUPS_KEPT {
            s.popups.remove(0);
        }
        id
    });
    let origin = popup_origin(web).unwrap_or_default();
    delegate.emit(WebKitEvent::Page(PageEvent::PopupBlocked {
        id,
        url,
        origin,
    }));
}

pub fn open_blocked(tab: &TabId, popup_id: &str, always: bool) -> bool {
    let Some((web, delegate)) = with_page(tab, |p| (p.web.clone(), p.delegate.clone())) else {
        return false;
    };
    let item = current_item(&web);
    let popup = with_safety(&delegate, |s| {
        let at = s
            .popups
            .iter()
            .position(|p| p.id == popup_id && p.item == item)?;
        Some(s.popups.remove(at))
    });
    let Some(popup) = popup else {
        return false;
    };
    if always && let Some(origin) = popup_origin(&web) {
        let profile = delegate.ivars().profile.borrow().clone();
        crate::webkit::site_answers::note(
            &profile,
            &origin,
            crate::webkit::site_answers::POPUPS,
            Some(true),
        );
    }
    delegate.emit(WebKitEvent::OpenUrl {
        url: popup.url,
        background: popup.background,
    });
    true
}

fn new_token(delegate: &PageDelegate) -> String {
    let token = objc2_foundation::NSUUID::new().UUIDString().to_string();
    with_safety(delegate, |s| s.token = token.clone());
    token
}

fn page_color() -> Option<String> {
    None
}

fn show_error_page(
    delegate: &PageDelegate,
    web: &WKWebView,
    domain: &str,
    code: i64,
    failing: &str,
) {
    let host = url::Url::parse(failing)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| failing.to_owned());
    let token = new_token(delegate);
    let page = text::error_page(
        failing,
        &host,
        domain,
        code,
        page_color().as_deref(),
        &token,
    );
    with_safety(delegate, |s| {
        s.showing_error = true;
        s.error_url = Some(failing.to_owned());
        s.interstitial = None;
        s.error_title = page.title.clone();
    });
    let base = NSURL::URLWithString(&ns(failing));
    unsafe {
        let _: Option<Retained<AnyObject>> =
            msg_send![web, loadHTMLString: &*ns(&page.html), baseURL: base.as_deref()];
    }
}

fn error_parts(error: &NSError) -> (String, i64, Option<String>) {
    let domain = error.domain().to_string();
    let code = error.code() as i64;
    let failing = unsafe {
        let info: Retained<AnyObject> = msg_send![error, userInfo];
        let url: Option<Retained<AnyObject>> =
            msg_send![&*info, objectForKey: &*ns("NSErrorFailingURLKey")];
        url.and_then(|u| {
            let text: Option<Retained<NSString>> = msg_send![&*u, absoluteString];
            text.map(|t| t.to_string())
        })
    };
    (domain, code, failing)
}

fn peer_trust(error: &NSError) -> Option<HeldTrust> {
    unsafe {
        let info: Retained<AnyObject> = msg_send![error, userInfo];
        let trust: *mut AnyObject =
            msg_send![&*info, objectForKey: &*ns("NSURLErrorFailingURLPeerTrustErrorKey")];
        if trust.is_null()
            || security::CFGetTypeID(trust as *const c_void) != security::SecTrustGetTypeID()
        {
            return None;
        }
        Some(HeldTrust::retain(trust as *const OpaqueSecTrust))
    }
}

fn load_failed(delegate: &PageDelegate, web: &WKWebView, error: &NSError, committed: bool) {
    let (domain, code, failing) = error_parts(error);
    let failing = failing.unwrap_or_else(|| current_url(web));
    if text::is_cancelled(&domain, code) || committed || failing.is_empty() {
        if !unsafe { web.isLoading() } {
            reveal_initial_page(web);
        }
        delegate.queue_navigation();
        return;
    }
    with_safety(delegate, |s| s.pending_hsts = None);
    if show_certificate_interstitial(delegate, web, error, &domain, code, &failing) {
        return;
    }
    show_error_page(delegate, web, &domain, code, &failing);
    delegate.queue_navigation();
}

fn show_certificate_interstitial(
    delegate: &PageDelegate,
    web: &WKWebView,
    error: &NSError,
    domain: &str,
    code: i64,
    failing: &str,
) -> bool {
    let host = url::Url::parse(failing)
        .ok()
        .filter(|u| u.scheme() == "https")
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    if !text::is_certificate_failure(domain, code) || host.is_empty() {
        return false;
    }
    let fallback = text::certificate_fallback(code);
    let Some(trust) = peer_trust(error) else {
        if fallback.is_empty() {
            return false;
        }
        present_interstitial(delegate, web, failing, &host, fallback, None, None);
        return true;
    };
    let check = NEXT_TRUST.with(|n| {
        let next = n.get() + 1;
        n.set(next);
        next
    });
    with_safety(delegate, |s| {
        s.trust_check = check;
        s.interstitial = None;
        s.error_url = Some(failing.to_owned());
        s.showing_error = true;
    });
    let Some(tab) = delegate.ivars().tab.borrow().clone() else {
        return false;
    };
    let failing = failing.to_owned();
    let domain = domain.to_owned();
    let carried = crate::counted::carried();
    let spawned = std::thread::Builder::new()
        .name("ardia-webkit-trust".into())
        .spawn(move || {
            let _counting = carried.enter();
            let evaluated = security::evaluate(trust.address());
            let certificate = security::certificate_info(trust.address());
            let fingerprint = security::fingerprint(trust.address());
            drop(trust);
            on_main(Box::new(move || {
                let page = with_page(&tab, |p| (p.web.clone(), p.delegate.clone()));
                let Some((web, delegate)) = page else {
                    return;
                };
                let current = with_safety(&delegate, |s| {
                    s.trust_check == check
                        && s.showing_error
                        && s.error_url.as_deref() == Some(failing.as_str())
                });
                if !current {
                    return;
                }
                with_safety(&delegate, |s| s.trust_check = 0);
                let errors = if evaluated.is_empty() {
                    fallback
                } else {
                    evaluated
                };
                if errors.is_empty() {
                    show_error_page(&delegate, &web, &domain, code, &failing);
                    delegate.queue_navigation();
                    return;
                }
                present_interstitial(
                    &delegate,
                    &web,
                    &failing,
                    &host,
                    errors,
                    fingerprint,
                    certificate,
                );
            }));
        });
    spawned.is_ok()
}

fn now_ms() -> f64 {
    certs::now_seconds() * 1000.0
}

fn clock_text() -> String {
    unsafe {
        let formatter: Retained<AnyObject> = msg_send![objc2::class!(NSDateFormatter), new];
        let _: () = msg_send![&*formatter, setDateStyle: 4usize];
        let _: () = msg_send![&*formatter, setTimeStyle: 0usize];
        let now: Retained<AnyObject> = msg_send![objc2::class!(NSDate), date];
        let text: Retained<NSString> = msg_send![&*formatter, stringFromDate: &*now];
        text.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn present_interstitial(
    delegate: &PageDelegate,
    web: &WKWebView,
    url: &str,
    host: &str,
    errors: Vec<String>,
    fingerprint: Option<String>,
    certificate: Option<serde_json::Value>,
) {
    let (store, private) = store_key(delegate);
    let strict = certs::requires_secure_transport(host, &store, private);
    let overridable = fingerprint.is_some() && certs::overridable(&errors) && !strict;
    let blocked = Interstitial {
        url: url.to_owned(),
        host: host.to_owned(),
        errors,
        fingerprint,
        overridable,
        strict_transport: strict,
        certificate,
    };
    let token = new_token(delegate);
    let html = text::interstitial_page(&blocked, &token, now_ms(), &clock_text());
    with_safety(delegate, |s| {
        s.interstitial = Some(blocked);
        s.error_title = "Privacy error".into();
        s.error_url = Some(url.to_owned());
        s.showing_error = true;
    });
    let base = NSURL::URLWithString(&ns(url));
    unsafe {
        let _: Option<Retained<AnyObject>> =
            msg_send![web, loadHTMLString: &*ns(&html), baseURL: base.as_deref()];
    }
    emit_security(delegate);
    delegate.queue_navigation();
}

fn strict_decision(
    delegate: &PageDelegate,
    web: &WKWebView,
    action: &WKNavigationAction,
    url: &str,
    exempt: bool,
) -> bool {
    let passing = with_safety(delegate, |s| {
        let passing = s.strict_loading && s.strict_url.as_deref() == Some(url);
        if passing {
            s.strict_loading = false;
        }
        passing
    });
    if passing || exempt {
        return true;
    }
    let source = unsafe { action.sourceFrame() };
    let from_main = source.as_ref().is_some_and(|f| unsafe { f.isMainFrame() });
    let linked = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
    let (store, _) = store_key(delegate);
    let proceeds = with_safety(delegate, |s| {
        let proceeds = text::strict_proceed(
            s.strict_url.as_deref(),
            s.showing_error,
            url,
            from_main,
            linked,
        );
        if proceeds {
            s.strict_url = None;
        }
        proceeds
    });
    if proceeds {
        crate::webkit::content_rules::pass_strict(url, &store);
        crate::webkit::telemetry::note_webkit_count("blockerStrictProceed");
        unsafe {
            let _: () = msg_send![
                delegate,
                performSelector: sel!(ardiaLoadUrl:),
                withObject: &*ns(url),
                afterDelay: 0.0f64
            ];
        }
        return false;
    }
    let initiator = source
        .as_deref()
        .map(|frame| {
            unsafe { frame.securityOrigin().host() }
                .to_string()
                .to_lowercase()
        })
        .filter(|host| !host.is_empty());
    if !crate::webkit::content_rules::strict_blocks(url, initiator.as_deref(), &store) {
        return true;
    }
    show_strict_block(delegate, web, url);
    false
}

fn show_strict_block(delegate: &PageDelegate, web: &WKWebView, url: &str) {
    let token = new_token(delegate);
    with_safety(delegate, |s| {
        s.strict_url = Some(url.to_owned());
        s.strict_loading = true;
        s.interstitial = None;
        s.error_title = "Page blocked".into();
        s.error_url = Some(url.to_owned());
        s.showing_error = true;
    });
    let html = text::strict_block_page(url, &token);
    let base = NSURL::URLWithString(&ns(url));
    unsafe {
        let _: Option<Retained<AnyObject>> =
            msg_send![web, loadHTMLString: &*ns(&html), baseURL: base.as_deref()];
    }
    crate::webkit::telemetry::note_webkit_count("blockerStrictBlocked");
    delegate.queue_navigation();
}

fn page_action(
    delegate: &PageDelegate,
    web: &WKWebView,
    action: &WKNavigationAction,
    url: &str,
) -> bool {
    if !url.starts_with(&format!("{}:", text::PAGE_ACTION_SCHEME)) {
        return false;
    }
    let source_main = unsafe { action.sourceFrame() }
        .as_ref()
        .is_some_and(|f| unsafe { f.isMainFrame() });
    let (showing, token) = with_safety(delegate, |s| (s.showing_error, s.token.clone()));
    let Some((name, given)) = text::page_action_parts(url) else {
        return true;
    };
    if !source_main || !showing || given != token || !user_initiated(action) {
        return true;
    }
    match name.as_str() {
        "reload" => {
            reload_error(delegate, web);
        }
        "back" => leave_interstitial(delegate, web),
        "proceed" => proceed_through_interstitial(delegate, web),
        _ => {}
    }
    true
}

fn reload_error(delegate: &PageDelegate, web: &WKWebView) -> bool {
    let target = with_safety(delegate, |s| {
        s.showing_error.then(|| s.error_url.clone()).flatten()
    });
    let Some(target) = target else {
        return false;
    };
    with_safety(delegate, |s| s.showing_error = false);
    start_loading(web, &target);
    true
}

fn leave_interstitial(delegate: &PageDelegate, web: &WKWebView) {
    if unsafe { web.canGoBack() } {
        unsafe { web.goBack() };
        return;
    }
    with_safety(delegate, |s| {
        s.interstitial = None;
        s.showing_error = false;
    });
    start_loading(web, "about:blank");
}

fn proceed_through_interstitial(delegate: &PageDelegate, web: &WKWebView) {
    let Some(blocked) = with_safety(delegate, |s| s.interstitial.clone()) else {
        return;
    };
    let Some(print) = blocked.fingerprint.clone().filter(|_| blocked.overridable) else {
        return;
    };
    let (store, private) = store_key(delegate);
    certs::allow(&store, private, &blocked.host, &print, &blocked.errors);
    with_safety(delegate, |s| {
        s.interstitial = None;
        s.showing_error = false;
    });
    start_loading(web, &blocked.url);
}

fn adjust_snapshot(delegate: &PageDelegate, nav: &mut WebKitNavigation) {
    let (showing, title) = with_safety(delegate, |s| (s.showing_error, s.error_title.clone()));
    if showing {
        nav.title = title;
        nav.committed_url = String::new();
        nav.theme_color = None;
    }
}

fn provisional_started(delegate: &PageDelegate, web: &WKWebView) {
    let url = current_url(web);
    with_safety(delegate, |s| {
        s.pending_hsts = None;
        if s.showing_error && s.error_url.as_deref() != Some(url.as_str()) {
            s.showing_error = false;
        }
    });
}

fn committed(delegate: &PageDelegate, web: &WKWebView) {
    page_changed(delegate);
    let item = current_item(web);
    with_safety(delegate, |s| {
        if !s.showing_error {
            s.error_url = None;
            s.interstitial = None;
        }
        s.popups.retain(|p| p.item == item);
    });
    record_transport_security(delegate, web);
    emit_security(delegate);
    schedule_history_save(delegate);
}

fn note_response(delegate: &PageDelegate, response: &AnyObject, main: bool) {
    if !main {
        return;
    }
    with_safety(delegate, |s| s.pending_hsts = None);
    unsafe {
        let http: bool = msg_send![response, isKindOfClass: objc2::class!(NSHTTPURLResponse)];
        if !http {
            return;
        }
        let url: Option<Retained<NSURL>> = msg_send![response, URL];
        let Some(url) = url else {
            return;
        };
        if url
            .scheme()
            .map(|s| s.to_string().to_lowercase())
            .as_deref()
            != Some("https")
        {
            return;
        }
        let Some(host) = url.host().map(|h| h.to_string()) else {
            return;
        };
        let header: Option<Retained<NSString>> =
            msg_send![response, valueForHTTPHeaderField: &*ns("Strict-Transport-Security")];
        if let Some(header) = header {
            with_safety(delegate, |s| {
                s.pending_hsts = Some((host, header.to_string()))
            });
        }
    }
}

#[repr(C)]
pub struct OpaqueSecTrust {
    _private: [u8; 0],
}

unsafe impl objc2::encode::RefEncode for OpaqueSecTrust {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("__SecTrust", &[]));
}

fn server_trust(web: &WKWebView) -> Option<usize> {
    let trust: *const OpaqueSecTrust = unsafe { msg_send![web, serverTrust] };
    (!trust.is_null()).then_some(trust as usize)
}

fn record_transport_security(delegate: &PageDelegate, web: &WKWebView) {
    let Some((host, header)) = with_safety(delegate, |s| s.pending_hsts.take()) else {
        return;
    };
    let url = current_url(web);
    let Some(current) = url::Url::parse(&url)
        .ok()
        .filter(|u| u.scheme() == "https")
        .and_then(|u| u.host_str().map(str::to_owned))
    else {
        return;
    };
    if certs::normalized_host(&current) != certs::normalized_host(&host) {
        return;
    }
    let fingerprint = server_trust(web).and_then(security::fingerprint);
    let (store, private) = store_key(delegate);
    certs::note_transport_security(&store, private, &header, &current, fingerprint.as_deref());
}

fn security_info(delegate: &PageDelegate, web: &WKWebView) -> serde_json::Value {
    use serde_json::json;
    let url = current_url(web);
    let parsed = url::Url::parse(&url).ok();
    let scheme = parsed
        .as_ref()
        .map(|u| u.scheme().to_owned())
        .unwrap_or_default();
    let origin = if matches!(scheme.as_str(), "http" | "https") {
        text::origin_of(&url)
    } else {
        None
    };
    let mut info = json!({ "url": url, "origin": origin });
    let (showing, interstitial) =
        with_safety(delegate, |s| (s.showing_error, s.interstitial.clone()));
    if showing {
        match interstitial.filter(|_| scheme == "https") {
            Some(blocked) => {
                info["level"] = json!("certificateError");
                info["certificateErrors"] = json!(blocked.errors);
                info["mixedContent"] = serde_json::Value::Null;
                info["isEV"] = json!(false);
                if let Some(certificate) = blocked.certificate {
                    info["certificate"] = certificate;
                }
            }
            None => {
                info["level"] = json!(if scheme == "http" { "insecure" } else { "none" });
            }
        }
        return info;
    }
    match scheme.as_str() {
        "https" => {
            let trust = server_trust(web);
            let host = parsed
                .as_ref()
                .and_then(|u| u.host_str())
                .unwrap_or("")
                .to_lowercase();
            let print = trust.and_then(security::fingerprint);
            let (store, private) = store_key(delegate);
            let bypassed = if host.is_empty() {
                Vec::new()
            } else {
                certs::bypassed_errors(&store, private, &host, print.as_deref())
                    .or_else(|| {
                        print
                            .is_none()
                            .then(|| certs::bypassed_errors(&store, private, &host, None))
                            .flatten()
                    })
                    .map(|errors| {
                        if errors.is_empty() {
                            vec!["invalid".to_owned()]
                        } else {
                            errors
                        }
                    })
                    .unwrap_or_default()
            };
            let secure_only = unsafe { web.hasOnlySecureContent() };
            info["level"] = json!(if !bypassed.is_empty() {
                "certificateError"
            } else if secure_only {
                "secure"
            } else {
                "mixed"
            });
            info["mixedContent"] = if secure_only {
                serde_json::Value::Null
            } else {
                json!("displayed")
            };
            info["isEV"] =
                json!(bypassed.is_empty() && trust.is_some_and(security::extended_validation));
            info["certificateErrors"] = json!(bypassed);
            if let Some(certificate) = trust.and_then(security::certificate_info) {
                info["certificate"] = certificate;
            }
        }
        "http" => info["level"] = json!("insecure"),
        "file" => info["level"] = json!("local"),
        _ => info["level"] = json!("none"),
    }
    info
}

fn emit_security(delegate: &PageDelegate) {
    if let Some(web) = delegate.web() {
        let info = security_info(delegate, &web);
        delegate.emit(WebKitEvent::Page(PageEvent::Security(info)));
    }
}

fn apply_https_policy(action: &WKNavigationAction, preferences: &WKWebpagePreferences, main: bool) {
    if !main {
        return;
    }
    let Some(url) = (unsafe { action.request() }).URL() else {
        return;
    };
    if url
        .scheme()
        .map(|s| s.to_string().to_lowercase())
        .as_deref()
        != Some("http")
    {
        return;
    }
    let Some(host) = url.host().map(|h| h.to_string().to_lowercase()) else {
        return;
    };
    let port: Option<Retained<AnyObject>> = unsafe { msg_send![&*url, port] };
    let port = port.map(|p| unsafe { msg_send![&*p, unsignedShortValue] });
    let responds: bool = unsafe {
        msg_send![preferences, respondsToSelector: sel!(setPreferredHTTPSNavigationPolicy:)]
    };
    if !responds {
        return;
    }
    let policy: isize = if text::upgrades_to_https(&host, port) {
        1
    } else {
        0
    };
    unsafe {
        let _: () = msg_send![preferences, setPreferredHTTPSNavigationPolicy: policy];
    }
}

fn answer_challenge(
    delegate: &PageDelegate,
    challenge: &AnyObject,
    handler: RcBlock<dyn Fn(isize, *mut AnyObject)>,
) {
    let answer = ChallengeAnswer::new(None, move |reply: Option<HeldTrust>| match reply {
        Some(trust) => unsafe {
            let credential: Retained<AnyObject> = msg_send![
                objc2::class!(NSURLCredential),
                credentialForTrust: trust.trust()
            ];
            handler.call((0, Retained::as_ptr(&credential).cast_mut()));
        },
        None => handler.call((1, std::ptr::null_mut())),
    });
    let Some(check) = (unsafe { exception_check(delegate, challenge) }) else {
        return answer.give(None);
    };
    if !ensure_pump() {
        return answer.give(None);
    }
    let ExceptionCheck {
        trust,
        store,
        private,
        host,
        print,
    } = check;
    let carried = crate::counted::carried();
    check_challenge_off_main(
        answer,
        trust,
        |trust| security::evaluate(trust.address()),
        move |errors| !errors.is_empty() && certs::allows(&store, private, &host, &print, errors),
        |work| {
            std::thread::Builder::new()
                .name("ardia-webkit-trust".into())
                .spawn(move || {
                    let _counting = carried.enter();
                    work()
                })
                .map(drop)
        },
        on_main,
    );
}

struct ExceptionCheck {
    trust: HeldTrust,
    store: String,
    private: bool,
    host: String,
    print: String,
}

unsafe fn exception_check(
    delegate: &PageDelegate,
    challenge: &AnyObject,
) -> Option<ExceptionCheck> {
    unsafe {
        let space: Option<Retained<AnyObject>> =
            msg_send![challenge, performSelector: sel!(protectionSpace)];
        let space = space?;
        let method: Retained<NSString> = msg_send![&*space, authenticationMethod];
        if method.to_string() != "NSURLAuthenticationMethodServerTrust" {
            return None;
        }
        let trust: *const OpaqueSecTrust = msg_send![&*space, serverTrust];
        if trust.is_null() {
            return None;
        }
        let host: Retained<NSString> = msg_send![&*space, host];
        let host = host.to_string();
        let (store, private) = store_key(delegate);
        let print = security::fingerprint(trust as usize)?;
        if !certs::has_exception(&store, private, &host) {
            return None;
        }
        Some(ExceptionCheck {
            trust: HeldTrust::retain(trust),
            store,
            private,
            host,
            print,
        })
    }
}

fn adopt_download(delegate: &PageDelegate, web: &WKWebView, download: &AnyObject) {
    reveal_initial_page(web);
    let (_, private) = store_key(delegate);
    let profile = delegate.ivars().profile.borrow().clone();
    downloads::adopt(download, &profile, private, web);
}

fn response_policy(response: &AnyObject, main: bool, can_show: bool) -> isize {
    let disposition: Option<String> = unsafe {
        let http: bool = msg_send![response, isKindOfClass: objc2::class!(NSHTTPURLResponse)];
        if http {
            let value: Option<Retained<NSString>> =
                msg_send![response, valueForHTTPHeaderField: &*ns("Content-Disposition")];
            value.map(|v| v.to_string())
        } else {
            None
        }
    };
    let attachment = text::content_disposition_attachment(disposition.as_deref());
    if !can_show || (attachment && main) {
        2
    } else {
        1
    }
}

pub fn capture_history() {
    history_queue().begin_capture();
    let delegates: Vec<Retained<PageDelegate>> = PAGES.with(|pages| {
        pages
            .borrow()
            .values()
            .map(|page| page.delegate.clone())
            .collect()
    });
    for delegate in delegates {
        save_history_sync(&delegate);
    }
}

pub fn history_saved_by(deadline: std::time::Instant) -> ardia_state::settled::Settled {
    history_queue().saved_by(deadline)
}

pub fn flush_history() {
    capture_history();
    if !history_saved_by(std::time::Instant::now() + std::time::Duration::from_secs(2)).succeeded {
        log::warn!("[webkit] tab history was still saving when Ardia moved on");
    }
}

enum HistoryJob {
    Write(HistorySave),
    Remove(PathBuf),
    RemoveSince(PathBuf, std::time::SystemTime),
    EmptyTrash(PathBuf),
    Flush(std::sync::mpsc::Sender<()>),
}

enum HistoryOutcome {
    Done,
    SnapshotFailed,
    Cleared(PathBuf),
    StillOnDisk(PathBuf),
    StillInTrash(PathBuf),
    TrashEmptied(PathBuf),
}

fn run_history_job(job: HistoryJob) -> HistoryOutcome {
    match job {
        HistoryJob::Write(save) => match write_history(save) {
            Ok(()) => HistoryOutcome::Done,
            Err(problem) => {
                log::warn!("[webkit] a tab history snapshot couldn't be written: {problem}");
                HistoryOutcome::SnapshotFailed
            }
        },
        HistoryJob::Remove(folder) => match remove_history(&folder, None) {
            Ok(()) => HistoryOutcome::Cleared(folder),
            Err(not_removed) => {
                log::warn!(
                    "[webkit] tab history for a cleared profile is still on disk: {not_removed}"
                );
                if not_removed.moved {
                    HistoryOutcome::StillInTrash(folder)
                } else {
                    HistoryOutcome::StillOnDisk(folder)
                }
            }
        },
        HistoryJob::RemoveSince(folder, cutoff) => match remove_history(&folder, Some(cutoff)) {
            Ok(()) => HistoryOutcome::Done,
            Err(problem) => {
                log::warn!(
                    "[webkit] tab history inside a cleared range is still on disk: {problem}"
                );
                HistoryOutcome::StillOnDisk(folder)
            }
        },
        HistoryJob::EmptyTrash(tabs) => match empty_history_trash(&tabs) {
            Ok(()) => HistoryOutcome::TrashEmptied(tabs),
            Err(problem) => {
                log::warn!("[webkit] cleared tab history is still on disk: {problem}");
                HistoryOutcome::StillOnDisk(tabs)
            }
        },
        HistoryJob::Flush(done) => {
            let _ = done.send(());
            HistoryOutcome::Done
        }
    }
}

pub const HISTORY_CLEAR_MARKERS_FAILED: &str = "webkit_history_clear_markers_failed";
pub const HISTORY_TRASH_EMPTIED_LATE: &str = "webkit_history_trash_emptied_late";
const TRASH_MARK: &str = ".trash-";

fn remove_entries(folder: &crate::plugins::beneath::Folder) -> std::io::Result<()> {
    for file in folder.all_names()? {
        let Some(info) = folder.entry(&file)? else {
            continue;
        };
        if info.st_mode & libc::S_IFMT == libc::S_IFDIR {
            return Err(std::io::Error::other("a folder inside tab history"));
        }
        folder.remove(&file);
        if folder.entry(&file)?.is_some() {
            return Err(std::io::Error::other("a tab history file stayed"));
        }
    }
    Ok(())
}

fn remove_trash(parent: &crate::plugins::beneath::Folder, trash: &str) -> std::io::Result<()> {
    let Some(entry) = parent.entry(trash)? else {
        return Ok(());
    };
    if entry.st_mode & libc::S_IFMT != libc::S_IFDIR {
        parent.remove(trash);
    } else {
        remove_entries(&parent.folder_at(trash)?)?;
        parent.remove_folder(trash)?;
    }
    match parent.entry(trash)? {
        Some(_) => Err(std::io::Error::other("cleared tab history stayed")),
        None => Ok(()),
    }
}

fn empty_history_trash(tabs: &std::path::Path) -> std::io::Result<()> {
    let root = match crate::plugins::beneath::Folder::open_read_only(tabs) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        root => root?,
    };
    let mut left = None;
    for name in root.all_names()? {
        if !is_trash_name(&name) {
            continue;
        }
        match remove_trash(&root, &name) {
            Ok(()) => ardia_telemetry::counts::count(HISTORY_TRASH_EMPTIED_LATE),
            Err(problem) => left = Some(problem),
        }
    }
    left.map_or(Ok(()), Err)
}

fn is_trash_name(name: &str) -> bool {
    let Some((folder, id)) = name.split_once(TRASH_MARK) else {
        return false;
    };
    let folder_ok = folder
        .strip_prefix('p')
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    let id_ok = id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        });
    folder_ok && id_ok
}

fn empty_trash_at_launch() {
    let Some(dir) = HISTORY_DIR.with(|h| h.borrow().clone()) else {
        return;
    };
    queue_history(HistoryJob::EmptyTrash(dir.join("WebKit Tab History")));
}

#[derive(Default)]
struct HistoryBacklog {
    jobs: VecDeque<crate::counted::Counted<HistoryJob>>,
    serviced: bool,
    snapshot_failed: bool,
    uncleared: HashSet<PathBuf>,
    in_trash: HashSet<PathBuf>,
}

#[derive(Default)]
struct HistoryQueue {
    backlog: SafetyMutex<HistoryBacklog>,
    arrived: std::sync::Condvar,
    #[cfg(test)]
    refuse_start: std::sync::atomic::AtomicBool,
}

struct HistoryWorkerRetires<'a>(&'a HistoryQueue);

impl Drop for HistoryWorkerRetires<'_> {
    fn drop(&mut self) {
        self.0.backlog().serviced = false;
    }
}

impl HistoryQueue {
    fn backlog(&self) -> std::sync::MutexGuard<'_, HistoryBacklog> {
        self.backlog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn begin_capture(&self) {
        self.backlog().snapshot_failed = false;
    }

    fn push(self: &std::sync::Arc<Self>, job: HistoryJob) {
        let mut backlog = self.backlog();
        backlog.jobs.push_back(crate::counted::Counted::new(job));
        self.keep_serviced(&mut backlog);
        drop(backlog);
        self.arrived.notify_one();
    }

    fn keep_serviced(self: &std::sync::Arc<Self>, backlog: &mut HistoryBacklog) -> bool {
        if backlog.serviced {
            return true;
        }
        #[cfg(test)]
        if self.refuse_start.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let queue = std::sync::Arc::clone(self);
        let carried = crate::counted::carried();
        match std::thread::Builder::new()
            .name("ardia-webkit-history".into())
            .spawn(move || {
                let _counting = carried.enter();
                queue.serve()
            }) {
            Ok(_) => {
                backlog.serviced = true;
                true
            }
            Err(problem) => {
                log::warn!(
                    "[webkit] the tab history worker didn't start, so history waits in order: {problem}"
                );
                false
            }
        }
    }

    fn serve(self: std::sync::Arc<Self>) {
        let _retires = HistoryWorkerRetires(&self);
        loop {
            let job = {
                let mut backlog = self.backlog();
                loop {
                    #[cfg(test)]
                    if self.refuse_start.load(std::sync::atomic::Ordering::Acquire) {
                        return;
                    }
                    if let Some(job) = backlog.jobs.pop_front() {
                        break job;
                    }
                    backlog = self
                        .arrived
                        .wait(backlog)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let clearing = match job.get() {
                HistoryJob::Remove(folder)
                | HistoryJob::RemoveSince(folder, _)
                | HistoryJob::EmptyTrash(folder) => Some(folder.clone()),
                _ => None,
            };
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run(run_history_job)))
                    .unwrap_or_else(|_| {
                        clearing.map_or(HistoryOutcome::SnapshotFailed, HistoryOutcome::StillOnDisk)
                    });
            self.record(outcome);
        }
    }

    fn record(&self, outcome: HistoryOutcome) {
        let mut backlog = self.backlog();
        match outcome {
            HistoryOutcome::Done => {}
            HistoryOutcome::SnapshotFailed => backlog.snapshot_failed = true,
            HistoryOutcome::Cleared(folder) => {
                backlog.uncleared.remove(&folder);
            }
            HistoryOutcome::StillOnDisk(folder) => {
                backlog.uncleared.insert(folder);
            }
            HistoryOutcome::StillInTrash(folder) => {
                backlog.uncleared.remove(&folder);
                backlog.in_trash.insert(folder);
            }
            HistoryOutcome::TrashEmptied(tabs) => {
                backlog.uncleared.remove(&tabs);
                backlog.in_trash.retain(|folder| !folder.starts_with(&tabs));
            }
        }
    }

    fn saved_by(
        self: &std::sync::Arc<Self>,
        deadline: std::time::Instant,
    ) -> ardia_state::settled::Settled {
        use ardia_state::settled::Settled;
        let (done, finished) = std::sync::mpsc::channel();
        loop {
            let mut backlog = self.backlog();
            if self.keep_serviced(&mut backlog) {
                backlog
                    .jobs
                    .push_back(crate::counted::Counted::new(HistoryJob::Flush(done)));
                break;
            }
            drop(backlog);
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Settled::RUNNING;
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(50)));
        }
        self.arrived.notify_one();
        if finished
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .is_err()
        {
            return Settled::RUNNING;
        }
        let backlog = self.backlog();
        Settled::of(
            true,
            !backlog.snapshot_failed && backlog.uncleared.is_empty() && backlog.in_trash.is_empty(),
        )
    }
}

#[cfg(test)]
thread_local! {
    static OWN_HISTORY_QUEUE: std::cell::Cell<Option<&'static std::sync::Arc<HistoryQueue>>> =
        const { std::cell::Cell::new(None) };
}

fn history_queue() -> &'static std::sync::Arc<HistoryQueue> {
    #[cfg(test)]
    if let Some(own) = OWN_HISTORY_QUEUE.with(std::cell::Cell::get) {
        return own;
    }
    static QUEUE: SafetyOnce<std::sync::Arc<HistoryQueue>> = SafetyOnce::new();
    QUEUE.get_or_init(Default::default)
}

fn queue_history(job: HistoryJob) {
    history_queue().push(job);
}

#[cfg(test)]
fn refuse_history_worker(refuse: bool) {
    let queue = history_queue();
    queue
        .refuse_start
        .store(refuse, std::sync::atomic::Ordering::Release);
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut backlog = queue.backlog();
    while refuse && backlog.serviced && std::time::Instant::now() < give_up {
        queue.arrived.notify_all();
        backlog = queue
            .arrived
            .wait_timeout(backlog, std::time::Duration::from_millis(10))
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryHookPoint {
    MarkerRead,
    Checked,
}

#[cfg(test)]
type HistoryHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static HISTORY_HOOKS: SafetyMutex<Vec<(PathBuf, HistoryHookPoint, HistoryHook)>> =
    SafetyMutex::new(Vec::new());

#[cfg(test)]
fn hook_history(
    folder: &std::path::Path,
    point: HistoryHookPoint,
    hook: impl FnOnce() + Send + 'static,
) {
    if let Ok(mut hooks) = HISTORY_HOOKS.lock() {
        hooks.push((folder.to_path_buf(), point, Box::new(hook)));
    }
}

#[cfg(test)]
fn unhook_history(folder: &std::path::Path) {
    if let Ok(mut hooks) = HISTORY_HOOKS.lock() {
        hooks.retain(|(hooked, _, _)| hooked != folder);
    }
}

#[cfg(test)]
fn run_history_hook(folder: &std::path::Path, point: HistoryHookPoint) {
    let hook = HISTORY_HOOKS.lock().ok().and_then(|mut hooks| {
        hooks
            .iter()
            .position(|(hooked, at, _)| hooked == folder && *at == point)
            .map(|found| hooks.swap_remove(found).2)
    });
    if let Some(hook) = hook {
        hook();
    }
}

pub fn set_history_dir(dir: Option<PathBuf>) {
    HISTORY_DIR.with(|h| *h.borrow_mut() = dir);
    empty_trash_at_launch();
}

fn history_folder(profile: &str) -> Option<PathBuf> {
    HISTORY_DIR.with(|h| h.borrow().clone()).map(|dir| {
        dir.join("WebKit Tab History")
            .join(format!("p{}", text::hex_upper(profile)))
    })
}

fn history_parent(
    folder: &std::path::Path,
    create: bool,
) -> std::io::Result<Option<(crate::plugins::beneath::Folder, String)>> {
    let unnamed =
        || std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a tab history folder");
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(unnamed)?
        .to_owned();
    let tabs = folder.parent().ok_or_else(unnamed)?;
    let tabs_name = tabs
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(unnamed)?;
    let root =
        match crate::plugins::beneath::Folder::open_chosen(tabs.parent().ok_or_else(unnamed)?) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => {
                return Ok(None);
            }
            root => root?,
        };
    let parent = match root.folder_at(tabs_name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            root.create_folder(tabs_name)?;
            root.folder_at(tabs_name)?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        parent => parent?,
    };
    Ok(Some((parent, name)))
}

struct NotRemoved {
    problem: std::io::Error,
    moved: bool,
}

impl From<std::io::Error> for NotRemoved {
    fn from(problem: std::io::Error) -> Self {
        NotRemoved {
            problem,
            moved: false,
        }
    }
}

impl std::fmt::Display for NotRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.problem.fmt(f)
    }
}

fn remove_history(
    folder: &std::path::Path,
    since: Option<std::time::SystemTime>,
) -> Result<(), NotRemoved> {
    let Some((parent, name)) = history_parent(folder, false)? else {
        return Ok(());
    };
    let Some(entry) = parent.entry(&name)? else {
        return Ok(());
    };
    if entry.st_mode & libc::S_IFMT != libc::S_IFDIR {
        parent.remove(&name);
        return match parent.entry(&name)? {
            Some(_) => Err(std::io::Error::other("a link in place of tab history stayed").into()),
            None => Ok(()),
        };
    }
    if since.is_none() {
        let trash = format!(
            "{name}{TRASH_MARK}{}",
            objc2_foundation::NSUUID::new().UUIDString()
        );
        if parent.rename(&name, &trash).is_ok() {
            return remove_trash(&parent, &trash).map_err(|problem| NotRemoved {
                problem,
                moved: true,
            });
        }
    }
    let own = parent.folder_at(&name)?;
    for file in own.all_names()? {
        let Some(info) = own.entry(&file)? else {
            continue;
        };
        if info.st_mode & libc::S_IFMT == libc::S_IFDIR {
            return Err(std::io::Error::other("a folder inside tab history").into());
        }
        let saved_before = own
            .regular_modified(&file)?
            .zip(since)
            .is_some_and(|(at, cutoff)| at < cutoff);
        if saved_before {
            continue;
        }
        own.remove(&file);
        if own.entry(&file)?.is_some() {
            return Err(std::io::Error::other("a tab history file stayed").into());
        }
    }
    if since.is_none() {
        parent.remove_folder(&name)?;
    }
    Ok(())
}

fn history_marker(folder: &std::path::Path, kind: &str) -> PathBuf {
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    folder.with_file_name(format!("{name}.{kind}"))
}

fn restorable_snapshot(folder: &std::path::Path, saved: &serde_json::Value) -> bool {
    let epoch = std::fs::read_to_string(history_marker(folder, "cleared")).ok();
    saved.get("version").and_then(serde_json::Value::as_i64) == Some(1)
        && epoch.is_none_or(|e| {
            saved.get("epoch").and_then(serde_json::Value::as_str) == Some(e.as_str())
        })
}

fn restore_history(web: &WKWebView, delegate: &PageDelegate, spec: &PageSpec) -> bool {
    if spec.private || spec.url.is_empty() {
        return false;
    }
    let Some(folder) = history_folder(&spec.profile) else {
        return false;
    };
    if history_marker(&folder, "forgotten").exists() {
        return false;
    }
    let file = folder.join(text::hex_upper(spec.tab.as_str()));
    let Ok(data) = std::fs::read(&file) else {
        return false;
    };
    if data.len() > 32 * 1024 * 1024 {
        return false;
    }
    let Ok(saved) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return false;
    };
    if !restorable_snapshot(&folder, &saved) {
        return false;
    }
    let (Some(url), Some(state)) = (
        saved.get("url").and_then(serde_json::Value::as_str),
        saved.get("state").and_then(serde_json::Value::as_str),
    ) else {
        return false;
    };
    if !text::same_page(url, &spec.url) {
        return false;
    }
    use base64::Engine as _;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(state) else {
        return false;
    };
    let responds: bool = unsafe { msg_send![web, respondsToSelector: sel!(setInteractionState:)] };
    if !responds {
        return false;
    }
    unsafe {
        let data: Retained<AnyObject> = msg_send![
            objc2::class!(NSData),
            dataWithBytes: bytes.as_ptr().cast::<c_void>(),
            length: bytes.len()
        ];
        let _: () = msg_send![web, setInteractionState: &*data];
    }
    let restored = unsafe { web.backForwardList().currentItem() }.is_some();
    if !restored {
        start_loading(web, &spec.url);
    }
    let _ = delegate;
    true
}

fn schedule_history_save(delegate: &PageDelegate) {
    if known_safety(delegate, |s| s.private).unwrap_or(true) {
        return;
    }
    unsafe {
        let _: () = msg_send![
            objc2::class!(NSObject),
            cancelPreviousPerformRequestsWithTarget: delegate,
            selector: sel!(ardiaSaveHistory),
            object: None::<&AnyObject>
        ];
        let _: () = msg_send![
            delegate,
            performSelector: sel!(ardiaSaveHistory),
            withObject: None::<&AnyObject>,
            afterDelay: 2.5f64
        ];
    }
}

#[derive(Default)]
struct HistoryWrites {
    generations: HashMap<PathBuf, u64>,
    written: HashMap<PathBuf, u64>,
    epochs: HashMap<PathBuf, Option<String>>,
    unmarked: HashSet<PathBuf>,
    next_ticket: u64,
}

fn history_writes() -> &'static SafetyMutex<HistoryWrites> {
    static WRITES: SafetyOnce<SafetyMutex<HistoryWrites>> = SafetyOnce::new();
    WRITES.get_or_init(|| SafetyMutex::new(HistoryWrites::default()))
}

struct HistorySave {
    file: PathBuf,
    folder: PathBuf,
    body: serde_json::Value,
    state: Vec<u8>,
    ticket: u64,
    generation: u64,
    epoch: Option<Option<String>>,
}

fn history_generation(folder: &std::path::Path) -> u64 {
    history_writes()
        .lock()
        .map(|w| w.generations.get(folder).copied().unwrap_or(0))
        .unwrap_or(0)
}

fn stamp_history(delegate: &PageDelegate) {
    let profile = delegate.ivars().profile.borrow().clone();
    let generation = history_folder(&profile)
        .map(|folder| history_generation(&folder))
        .unwrap_or(0);
    with_safety(delegate, |s| s.history_generation = generation);
}

fn cancel_history_save(delegate: &PageDelegate) {
    unsafe {
        let _: () = msg_send![
            objc2::class!(NSObject),
            cancelPreviousPerformRequestsWithTarget: delegate,
            selector: sel!(ardiaSaveHistory),
            object: None::<&AnyObject>
        ];
    }
}

fn clear_history(profile: &str, since_ms: Option<f64>) {
    let Some(folder) = history_folder(profile) else {
        return;
    };
    let delegates: Vec<Retained<PageDelegate>> = PAGES.with(|pages| {
        pages
            .borrow()
            .values()
            .filter(|page| *page.delegate.ivars().profile.borrow() == profile)
            .map(|page| page.delegate.clone())
            .collect()
    });
    for delegate in &delegates {
        cancel_history_save(delegate);
    }
    {
        let Ok(mut writes) = history_writes().lock() else {
            return;
        };
        *writes.generations.entry(folder.clone()).or_insert(0) += 1;
        writes.written.retain(|file, _| !file.starts_with(&folder));
    }
    let cutoff = since_ms
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(|ms| std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(ms / 1000.0));
    if let Some(cutoff) = cutoff {
        queue_history(HistoryJob::RemoveSince(folder, cutoff));
        return;
    }
    let epoch = objc2_foundation::NSUUID::new().UUIDString().to_string();
    let marked = history_parent(&folder, true).and_then(|place| {
        let (parent, name) =
            place.ok_or_else(|| std::io::Error::other("no tab history folder to mark"))?;
        parent.replace(&format!("{name}.cleared"), epoch.as_bytes())
    });
    if let Ok(mut writes) = history_writes().lock() {
        if marked.is_err() {
            writes.unmarked.insert(folder.clone());
        }
        writes.epochs.insert(folder.clone(), Some(epoch));
    }
    if marked.is_err() {
        ardia_telemetry::counts::count(HISTORY_CLEAR_MARKERS_FAILED);
        log::warn!(
            "[webkit] the tab history marker for a cleared profile couldn't be written, so its tab history isn't saved again this session"
        );
    }
    queue_history(HistoryJob::Remove(folder));
}

fn save_history_now(delegate: &PageDelegate) {
    if let Some(save) = history_snapshot(delegate) {
        queue_history(HistoryJob::Write(save));
    }
}

fn save_history_sync(delegate: &PageDelegate) {
    cancel_history_save(delegate);
    save_history_now(delegate);
}

fn write_history(save: HistorySave) -> std::io::Result<()> {
    let HistorySave {
        file,
        folder,
        mut body,
        state,
        ticket,
        generation,
        epoch,
    } = save;
    let uncached = epoch.is_none()
        && history_writes()
            .lock()
            .is_ok_and(|w| !w.epochs.contains_key(&folder));
    let read = uncached.then(|| std::fs::read_to_string(history_marker(&folder, "cleared")).ok());
    #[cfg(test)]
    run_history_hook(&folder, HistoryHookPoint::MarkerRead);
    let epoch = {
        let Ok(mut writes) = history_writes().lock() else {
            return Ok(());
        };
        if writes.generations.get(&folder).copied().unwrap_or(0) != generation
            || writes.written.get(&file).is_some_and(|last| *last > ticket)
            || writes.unmarked.contains(&folder)
        {
            return Ok(());
        }
        writes.written.insert(file.clone(), ticket);
        match (epoch, read) {
            (Some(epoch), _) => epoch,
            (None, Some(read)) => writes.epochs.entry(folder.clone()).or_insert(read).clone(),
            (None, None) => writes.epochs.get(&folder).cloned().flatten(),
        }
    };
    #[cfg(test)]
    run_history_hook(&folder, HistoryHookPoint::Checked);
    if !state.is_empty() {
        use base64::Engine as _;
        body["state"] =
            serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(&state));
    }
    let folder = folder.as_path();
    let file = file.as_path();
    if history_marker(folder, "forgotten").exists() {
        return Ok(());
    }
    if let Some(epoch) = epoch {
        body["epoch"] = serde_json::Value::String(epoch);
    }
    let data = serde_json::to_vec(&body)?;
    if data.len() > 32 * 1024 * 1024 {
        return Ok(());
    }
    let _ = std::fs::create_dir_all(folder);
    let partial = file.with_extension("partial");
    std::fs::write(&partial, data).and_then(|()| std::fs::rename(&partial, file))
}

fn history_snapshot(delegate: &PageDelegate) -> Option<HistorySave> {
    let web = delegate.web()?;
    let tab = delegate.ivars().tab.borrow().clone()?;
    let (private, generation) = known_safety(delegate, |s| (s.private, s.history_generation))?;
    if private {
        return None;
    }
    let profile = delegate.ivars().profile.borrow().clone();
    let folder = history_folder(&profile)?;
    if generation != history_generation(&folder) {
        return None;
    }
    let item = (unsafe { web.backForwardList().currentItem() })?;
    let url = unsafe { item.URL() }
        .absoluteString()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let responds: bool = unsafe { msg_send![&*web, respondsToSelector: sel!(interactionState)] };
    if !responds {
        return None;
    }
    let state: Option<Retained<AnyObject>> = unsafe { msg_send![&*web, interactionState] };
    let state = state?;
    let is_data: bool = unsafe { msg_send![&*state, isKindOfClass: objc2::class!(NSData)] };
    if !is_data {
        return None;
    }
    let bytes = unsafe {
        let pointer: *const c_void = msg_send![&*state, bytes];
        let pointer = pointer.cast::<u8>();
        let length: usize = msg_send![&*state, length];
        if pointer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(pointer, length).to_vec()
    };
    let file = folder.join(text::hex_upper(tab.as_str()));
    let body = serde_json::json!({
        "version": 1,
        "url": url,
    });
    let (ticket, epoch) = history_writes()
        .lock()
        .map(|mut w| {
            w.next_ticket += 1;
            (w.next_ticket, w.epochs.get(&folder).cloned())
        })
        .ok()?;
    Some(HistorySave {
        file,
        folder,
        body,
        state: bytes,
        ticket,
        generation,
        epoch,
    })
}

mod security {
    use std::ffi::c_void;

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;
    use sha2::{Digest, Sha256};

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecTrustEvaluateWithError(trust: *const c_void, error: *mut *const c_void) -> bool;
        fn SecTrustCopyResult(trust: *const c_void) -> *const c_void;
        fn SecTrustGetCertificateCount(trust: *const c_void) -> isize;
        fn SecTrustGetCertificateAtIndex(trust: *const c_void, index: isize) -> *const c_void;
        fn SecCertificateCopyData(certificate: *const c_void) -> *const c_void;
        fn SecCertificateCopyValues(
            certificate: *const c_void,
            keys: *const c_void,
            error: *mut *const c_void,
        ) -> *const c_void;
        fn SecCertificateCopySerialNumberData(
            certificate: *const c_void,
            error: *mut *const c_void,
        ) -> *const c_void;
        pub fn SecTrustGetTypeID() -> usize;
        static kSecOIDX509V1SubjectName: *const c_void;
        static kSecOIDX509V1IssuerName: *const c_void;
        static kSecOIDX509V1ValidityNotBefore: *const c_void;
        static kSecOIDX509V1ValidityNotAfter: *const c_void;
        static kSecOIDCommonName: *const c_void;
        static kSecOIDOrganizationName: *const c_void;
        static kSecOIDOrganizationalUnitName: *const c_void;
        static kSecOIDCountryName: *const c_void;
        static kSecPropertyKeyValue: *const c_void;
        static kSecPropertyKeyLabel: *const c_void;
        static kSecTrustExtendedValidation: *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFRetain(value: *const c_void) -> *const c_void;
        pub fn CFRelease(value: *const c_void);
        pub fn CFGetTypeID(value: *const c_void) -> usize;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            count: isize,
            callbacks: *const c_void,
        ) -> *const c_void;
        static kCFTypeArrayCallBacks: c_void;
    }

    fn object<'a>(pointer: *const c_void) -> Option<&'a AnyObject> {
        unsafe { (pointer as *const AnyObject).as_ref() }
    }

    fn get(dict: &AnyObject, key: *const c_void) -> Option<&AnyObject> {
        let key = object(key)?;
        let value: *mut AnyObject = unsafe { msg_send![dict, objectForKey: key] };
        unsafe { value.as_ref() }
    }

    fn string_of(value: &AnyObject) -> Option<String> {
        let is_string: bool = unsafe { msg_send![value, isKindOfClass: objc2::class!(NSString)] };
        is_string.then(|| unsafe { &*(value as *const AnyObject as *const NSString) }.to_string())
    }

    fn array_items(value: &AnyObject) -> Vec<&AnyObject> {
        let is_array: bool = unsafe { msg_send![value, isKindOfClass: objc2::class!(NSArray)] };
        if !is_array {
            return Vec::new();
        }
        let count: usize = unsafe { msg_send![value, count] };
        (0..count)
            .filter_map(|i| {
                let item: *mut AnyObject = unsafe { msg_send![value, objectAtIndex: i] };
                unsafe { item.as_ref() }
            })
            .collect()
    }

    fn leaf(trust: usize) -> Option<*const c_void> {
        let trust = trust as *const c_void;
        if unsafe { SecTrustGetCertificateCount(trust) } < 1 {
            return None;
        }
        let leaf = unsafe { SecTrustGetCertificateAtIndex(trust, 0) };
        (!leaf.is_null()).then_some(leaf)
    }

    fn data_bytes(data: *const c_void) -> Option<Vec<u8>> {
        let value = object(data)?;
        let pointer: *const c_void = unsafe { msg_send![value, bytes] };
        let pointer = pointer.cast::<u8>();
        let length: usize = unsafe { msg_send![value, length] };
        (!pointer.is_null())
            .then(|| unsafe { std::slice::from_raw_parts(pointer, length) }.to_vec())
    }

    pub fn fingerprint(trust: usize) -> Option<String> {
        let leaf = leaf(trust)?;
        let data = unsafe { SecCertificateCopyData(leaf) };
        if data.is_null() {
            return None;
        }
        let bytes = data_bytes(data);
        unsafe { CFRelease(data) };
        let digest = Sha256::digest(bytes?);
        Some(
            digest
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
        )
    }

    pub fn evaluate(trust: usize) -> Vec<String> {
        let pointer = trust as *const c_void;
        let trusted = unsafe { SecTrustEvaluateWithError(pointer, std::ptr::null_mut()) };
        if trusted {
            return Vec::new();
        }
        let result = unsafe { SecTrustCopyResult(pointer) };
        let mut failing = Vec::new();
        if let Some(dict) = object(result) {
            let details: *mut AnyObject = unsafe {
                msg_send![dict, objectForKey: &*NSString::from_str("TrustResultDetails")]
            };
            if let Some(details) = unsafe { details.as_ref() } {
                for entry in array_items(details) {
                    let keys: Retained<AnyObject> = unsafe { msg_send![entry, allKeys] };
                    for key in array_items(&keys) {
                        let value: *mut AnyObject = unsafe { msg_send![entry, objectForKey: key] };
                        let Some(value) = (unsafe { value.as_ref() }) else {
                            continue;
                        };
                        let number: bool =
                            unsafe { msg_send![value, isKindOfClass: objc2::class!(NSNumber)] };
                        let truthy: bool = number && unsafe { msg_send![value, boolValue] };
                        if number
                            && !truthy
                            && let Some(name) = string_of(key)
                        {
                            failing.push(name);
                        }
                    }
                }
            }
        }
        if !result.is_null() {
            unsafe { CFRelease(result) };
        }
        crate::webkit::page_text::error_names(&failing, true)
    }

    pub fn extended_validation(trust: usize) -> bool {
        let result = unsafe { SecTrustCopyResult(trust as *const c_void) };
        let ev = object(result)
            .and_then(|dict| get(dict, unsafe { kSecTrustExtendedValidation }))
            .is_some_and(|v| unsafe { msg_send![v, boolValue] });
        if !result.is_null() {
            unsafe { CFRelease(result) };
        }
        ev
    }

    pub fn certificate_info(trust: usize) -> Option<serde_json::Value> {
        use serde_json::json;
        let leaf = leaf(trust)?;
        let count = unsafe { SecTrustGetCertificateCount(trust as *const c_void) };
        let keys_list = unsafe {
            [
                kSecOIDX509V1SubjectName,
                kSecOIDX509V1IssuerName,
                kSecOIDX509V1ValidityNotBefore,
                kSecOIDX509V1ValidityNotAfter,
            ]
        };
        let keys = unsafe {
            CFArrayCreate(
                std::ptr::null(),
                keys_list.as_ptr(),
                keys_list.len() as isize,
                &kCFTypeArrayCallBacks as *const c_void,
            )
        };
        let values = unsafe { SecCertificateCopyValues(leaf, keys, std::ptr::null_mut()) };
        if !keys.is_null() {
            unsafe { CFRelease(keys) };
        }
        let dict = object(values);
        let principal = |oid: *const c_void| {
            let entries: Vec<&AnyObject> = dict
                .and_then(|d| get(d, oid))
                .and_then(|section| get(section, unsafe { kSecPropertyKeyValue }))
                .map(array_items)
                .unwrap_or_default();
            let field = |name: *const c_void| -> Vec<String> {
                let wanted = object(name).and_then(string_of).unwrap_or_default();
                entries
                    .iter()
                    .filter(|entry| {
                        get(entry, unsafe { kSecPropertyKeyLabel })
                            .and_then(string_of)
                            .is_some_and(|label| label == wanted)
                    })
                    .filter_map(|entry| {
                        get(entry, unsafe { kSecPropertyKeyValue }).and_then(string_of)
                    })
                    .collect()
            };
            let common = field(unsafe { kSecOIDCommonName })
                .into_iter()
                .next()
                .unwrap_or_default();
            let organizations = field(unsafe { kSecOIDOrganizationName });
            let display = if common.is_empty() {
                organizations
                    .first()
                    .cloned()
                    .or_else(|| {
                        field(unsafe { kSecOIDOrganizationalUnitName })
                            .into_iter()
                            .next()
                    })
                    .unwrap_or_default()
            } else {
                common.clone()
            };
            json!({
                "commonName": common,
                "displayName": display,
                "organizations": organizations,
                "country": field(unsafe { kSecOIDCountryName }).into_iter().next().unwrap_or_default(),
            })
        };
        let date = |oid: *const c_void| -> f64 {
            dict.and_then(|d| get(d, oid))
                .and_then(|section| get(section, unsafe { kSecPropertyKeyValue }))
                .map(|v| {
                    let seconds: f64 = unsafe { msg_send![v, doubleValue] };
                    (seconds + 978_307_200.0) * 1000.0
                })
                .unwrap_or(0.0)
        };
        let mut info = json!({
            "subject": principal(unsafe { kSecOIDX509V1SubjectName }),
            "issuer": principal(unsafe { kSecOIDX509V1IssuerName }),
            "validFrom": date(unsafe { kSecOIDX509V1ValidityNotBefore }),
            "validUntil": date(unsafe { kSecOIDX509V1ValidityNotAfter }),
            "chainLength": count,
        });
        if !values.is_null() {
            unsafe { CFRelease(values) };
        }
        if let Some(print) = fingerprint(trust) {
            info["sha256"] = json!(print);
        }
        let serial = unsafe { SecCertificateCopySerialNumberData(leaf, std::ptr::null_mut()) };
        if !serial.is_null() {
            if let Some(bytes) = data_bytes(serial) {
                info["serialNumber"] = json!(
                    bytes
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect::<Vec<_>>()
                        .join(":")
                );
            }
            unsafe { CFRelease(serial) };
        }
        Some(info)
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn a_history_write_leaves_the_bookkeeping_lock_free_while_it_writes() {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pSLOW");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("TAB");
        let partial = file.with_extension("partial");
        let fifo = std::ffi::CString::new(partial.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let mut reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&partial)
            .unwrap();
        let save = HistorySave {
            file,
            folder: folder.clone(),
            body: serde_json::json!({ "version": 1, "url": "https://slow.example" }),
            state: vec![7; 4 * 1024 * 1024],
            ticket: 1,
            generation: history_generation(&folder),
            epoch: None,
        };
        let writer = std::thread::spawn(move || write_history(save).is_ok());
        let waiting = || {
            let mut waiting: libc::c_int = 0;
            unsafe { libc::ioctl(reader.as_raw_fd(), libc::FIONREAD, &mut waiting) };
            waiting
        };
        let mid_write = (0..2000).any(|_| {
            let arrived = waiting() > 0;
            if !arrived {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            arrived
        });
        let free = mid_write
            && (0..100).any(|_| {
                let free = history_writes().try_lock().is_ok();
                if !free {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                free
            });
        let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) },
            0
        );
        let mut written = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut written).unwrap();
        assert!(mid_write, "the history write never reached the file");
        assert!(writer.join().unwrap());
        assert!(
            free,
            "navigation and tab close don't wait on a history write"
        );
        assert!(written.len() > 4 * 1024 * 1024);
    }

    #[test]
    fn a_clear_landing_while_an_uncached_write_reads_its_marker_drops_that_write() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pRACE");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("TAB");
        let marker = history_marker(&folder, "cleared");
        std::fs::write(&marker, "before").unwrap();
        let save = HistorySave {
            file: file.clone(),
            folder: folder.clone(),
            body: serde_json::json!({ "version": 1, "url": "https://before-the-clear.example" }),
            state: b"private history".to_vec(),
            ticket: 1,
            generation: history_generation(&folder),
            epoch: None,
        };
        let clearing = folder.clone();
        hook_history(&folder, HistoryHookPoint::MarkerRead, move || {
            {
                let mut writes = history_writes().lock().unwrap();
                *writes.generations.entry(clearing.clone()).or_insert(0) += 1;
                writes.epochs.insert(clearing.clone(), Some("after".into()));
            }
            std::fs::write(history_marker(&clearing, "cleared"), "after").unwrap();
        });
        write_history(save).unwrap();
        unhook_history(&folder);
        assert!(
            !file.exists(),
            "a snapshot from before the clear was written after it"
        );
        assert_eq!(
            history_writes()
                .lock()
                .unwrap()
                .epochs
                .get(&folder)
                .cloned()
                .flatten(),
            Some("after".to_owned()),
            "the clear's epoch was replaced by the marker the stale write read"
        );
    }

    #[test]
    fn a_snapshot_taken_before_a_clear_never_carries_the_new_clear_marker() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pSTALE");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("TAB");
        let marker = history_marker(&folder, "cleared");
        std::fs::write(&marker, "before").unwrap();
        let save = HistorySave {
            file: file.clone(),
            folder: folder.clone(),
            body: serde_json::json!({ "version": 1, "url": "https://stale.example" }),
            state: Vec::new(),
            ticket: 1,
            generation: history_generation(&folder),
            epoch: Some(Some("before".into())),
        };
        std::fs::write(&marker, "after the clear").unwrap();
        write_history(save).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(written["epoch"], "before");
        assert_ne!(
            written["epoch"].as_str(),
            std::fs::read_to_string(&marker).ok().as_deref()
        );
    }

    #[test]
    fn a_clear_removes_history_written_before_it_once_the_queue_drains() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pQUEUED");
        let file = folder.join("TAB");
        let generation = history_generation(&folder);
        let save = |ticket: u64, generation: u64| HistorySave {
            file: file.clone(),
            folder: folder.clone(),
            body: serde_json::json!({ "version": 1, "url": "https://queued.example" }),
            state: Vec::new(),
            ticket,
            generation,
            epoch: None,
        };
        queue_history(HistoryJob::Write(save(1, generation)));
        if let Ok(mut writes) = history_writes().lock() {
            *writes.generations.entry(folder.clone()).or_insert(0) += 1;
        }
        queue_history(HistoryJob::Remove(folder.clone()));
        queue_history(HistoryJob::Write(save(2, generation)));
        let (done, finished) = std::sync::mpsc::channel();
        queue_history(HistoryJob::Flush(done));
        assert!(
            finished
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok()
        );
        assert!(!file.exists());
    }

    #[test]
    fn the_newest_history_save_wins_and_a_clear_stops_older_ones() {
        let dir = std::env::temp_dir().join(format!("ardia-history-{}", std::process::id()));
        let folder = dir.join("pHISTORY");
        let file = folder.join("TAB");
        let save = |ticket: u64, generation: u64, url: &str| HistorySave {
            file: file.clone(),
            folder: folder.clone(),
            body: serde_json::json!({ "version": 1, "url": url }),
            state: Vec::new(),
            ticket,
            generation,
            epoch: None,
        };
        let read = || {
            std::fs::read(&file)
                .ok()
                .and_then(|d| serde_json::from_slice::<serde_json::Value>(&d).ok())
                .and_then(|v| v["url"].as_str().map(str::to_owned))
        };
        let generation = history_generation(&folder);
        write_history(save(2, generation, "newer")).unwrap();
        write_history(save(1, generation, "older")).unwrap();
        assert_eq!(read().as_deref(), Some("newer"));
        if let Ok(mut writes) = history_writes().lock() {
            *writes.generations.entry(folder.clone()).or_insert(0) += 1;
        }
        write_history(save(3, generation, "before the clear")).unwrap();
        assert_eq!(read().as_deref(), Some("newer"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn own_history_queue() {
        OWN_HISTORY_QUEUE.with(|own| own.set(Some(Box::leak(Box::default()))));
    }

    fn snapshot(folder: &std::path::Path, url: &str) -> HistorySave {
        HistorySave {
            file: folder.join("TAB"),
            folder: folder.to_path_buf(),
            body: serde_json::json!({ "version": 1, "url": url }),
            state: b"private history".to_vec(),
            ticket: 1,
            generation: history_generation(folder),
            epoch: None,
        }
    }

    struct Writable(PathBuf);

    impl Drop for Writable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    fn lock_down(dir: &std::path::Path) -> Writable {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        Writable(dir.to_path_buf())
    }

    #[test]
    fn a_pending_write_never_outlives_a_clear_while_the_history_worker_is_down() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        let folder = history_folder("Default").unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("OLD"), "history from before the clear").unwrap();
        let file = folder.join("TAB");
        let (reached, at_write) = std::sync::mpsc::channel();
        let removed = folder.clone();
        hook_history(&folder, HistoryHookPoint::Checked, move || {
            let _ = reached.send(());
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while removed.exists() && std::time::Instant::now() < give_up {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        refuse_history_worker(true);
        queue_history(HistoryJob::Write(snapshot(
            &folder,
            "https://private.example",
        )));
        let wrote_early = at_write
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_ok();
        clear_history("Default", None);
        let saved_while_down =
            history_saved_by(std::time::Instant::now() + std::time::Duration::from_millis(100));
        refuse_history_worker(false);
        let saved_after_recovery =
            history_saved_by(std::time::Instant::now() + std::time::Duration::from_secs(5));
        if wrote_early {
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !file.exists() && std::time::Instant::now() < give_up {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        unhook_history(&folder);
        set_history_dir(None);
        assert!(
            !file.exists(),
            "a write queued before the clear brought cleared history back"
        );
        assert!(!folder.join("OLD").exists());
        assert!(
            !saved_while_down.finished,
            "the drain passed while nothing could write history"
        );
        assert!(
            saved_after_recovery.succeeded,
            "the queue didn't recover once the worker could start"
        );
    }

    #[test]
    fn a_failed_clear_is_reported_by_every_drain_until_that_folder_is_removed() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("WebKit Tab History");
        let folder = parent.join("pSTUCK");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("TAB"), "cleared history").unwrap();
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        let locked = lock_down(&parent);
        queue_history(HistoryJob::Remove(folder.clone()));
        let after_failed_clear = history_saved_by(soon());
        capture_history();
        let after_next_capture = history_saved_by(soon());
        drop(locked);
        queue_history(HistoryJob::Remove(folder.clone()));
        let after_cleanup = history_saved_by(soon());
        assert!(after_failed_clear.finished && !after_failed_clear.succeeded);
        assert!(
            after_next_capture.finished && !after_next_capture.succeeded,
            "the next capture forgot the clear that left history on disk"
        );
        assert!(
            after_cleanup.succeeded,
            "a cleanup that removed the folder still failed the drain"
        );
        assert!(!folder.exists());
    }

    #[test]
    fn a_failed_snapshot_write_fails_only_the_drain_it_belongs_to() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pBLOCKED");
        std::fs::create_dir_all(folder.join("TAB.partial")).unwrap();
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        queue_history(HistoryJob::Write(snapshot(
            &folder,
            "https://blocked.example",
        )));
        let after_failed_write = history_saved_by(soon());
        capture_history();
        let after_next_capture = history_saved_by(soon());
        assert!(
            after_failed_write.finished && !after_failed_write.succeeded,
            "a snapshot that couldn't be written passed the drain"
        );
        assert!(
            after_next_capture.succeeded,
            "an earlier drain's failed snapshot failed this one"
        );
    }

    #[test]
    fn a_clear_whose_removal_fails_still_keeps_pre_clear_history_from_coming_back() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        let folder = history_folder("Default").unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let tab = folder.join("TAB");
        std::fs::write(
            &tab,
            r#"{"version":1,"url":"https://before-the-clear.example","state":""}"#,
        )
        .unwrap();
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        let settled = {
            let _locked = lock_down(&folder);
            clear_history("Default", None);
            history_saved_by(soon())
        };
        set_history_dir(None);
        assert!(
            settled.finished,
            "a clear whose removal failed kept the quit's drain from finishing"
        );
        assert!(!settled.succeeded, "the failed removal wasn't reported");
        if let Ok(bytes) = std::fs::read(&tab) {
            let left: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(
                !restorable_snapshot(&folder, &left),
                "history from before the clear could be restored"
            );
        }
        let tabs = folder.parent().unwrap().to_path_buf();
        unlock_trash(&tabs);
        queue_history(HistoryJob::EmptyTrash(tabs));
        queue_history(HistoryJob::Remove(folder));
        assert!(history_saved_by(soon()).succeeded);
    }

    #[test]
    fn launch_cleanup_never_follows_a_linked_history_folder() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let outside = elsewhere
            .path()
            .join("p41.trash-0F6A3C2E-9B1D-4E7A-8C55-1D2E3F4A5B6C");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "not this profile's history").unwrap();
        let tabs = dir.path().join("WebKit Tab History");
        std::os::unix::fs::symlink(elsewhere.path(), &tabs).unwrap();
        assert!(
            empty_history_trash(&tabs).is_err(),
            "a linked history folder is refused"
        );
        assert!(
            outside.join("keep").exists(),
            "launch cleanup followed a link out of the history folder"
        );
    }

    #[test]
    fn only_names_a_clear_made_count_as_trash() {
        assert!(is_trash_name(
            "p44656661756C74.trash-0F6A3C2E-9B1D-4E7A-8C55-1D2E3F4A5B6C"
        ));
        for other in [
            "backup.trash-notes",
            "p44656661756C74.trash-",
            "pXYZ.trash-0F6A3C2E-9B1D-4E7A-8C55-1D2E3F4A5B6C",
            "p44656661756C74.cleared",
            "p44656661756C74",
        ] {
            assert!(!is_trash_name(other), "{other}");
        }
    }

    fn trash_in(tabs: &std::path::Path) -> Vec<PathBuf> {
        std::fs::read_dir(tabs)
            .map(|names| {
                names
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.to_string_lossy().contains(TRASH_MARK))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn unlock_trash(tabs: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        for trash in trash_in(tabs) {
            let _ = std::fs::set_permissions(&trash, std::fs::Permissions::from_mode(0o755));
        }
    }

    fn saved(folder: &std::path::Path, name: &str, epoch: Option<&str>) -> PathBuf {
        let mut body = serde_json::json!({"version": 1, "url": format!("https://{name}.example"), "state": ""});
        if let Some(epoch) = epoch {
            body["epoch"] = serde_json::json!(epoch);
        }
        let file = folder.join(name);
        std::fs::write(&file, body.to_string()).unwrap();
        file
    }

    #[test]
    fn a_clear_that_cant_empty_its_history_moves_it_out_of_reach_and_launch_empties_it() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        let folder = history_folder("Default").unwrap();
        let tabs = folder.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&folder).unwrap();
        saved(&folder, "BEFORE", None);
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        let settled = {
            let _locked = lock_down(&folder);
            clear_history("Default", None);
            history_saved_by(soon())
        };
        assert!(!settled.succeeded, "history still on disk is reported");
        assert!(
            !folder.join("BEFORE").exists(),
            "history from before the clear stayed where restore reads"
        );
        let trash = trash_in(&tabs);
        assert_eq!(
            trash.len(),
            1,
            "the cleared history waits in one trash folder"
        );
        assert!(trash[0].join("BEFORE").exists());
        queue_history(HistoryJob::Write(snapshot(
            &folder,
            "https://after-the-clear.example",
        )));
        assert!(
            !history_saved_by(soon()).succeeded,
            "the drain keeps reporting the history still on disk"
        );
        assert!(
            folder.join("TAB").exists(),
            "history after the clear is saved"
        );
        unlock_trash(&tabs);
        let lookalike = tabs.join("backup.trash-notes");
        std::fs::create_dir_all(&lookalike).unwrap();
        std::fs::write(lookalike.join("keep"), "not tab history").unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        assert!(
            history_saved_by(soon()).succeeded,
            "emptying the trash at launch clears the report"
        );
        assert!(
            lookalike.join("keep").exists(),
            "launch removed something that isn't trash"
        );
        std::fs::remove_dir_all(&lookalike).unwrap();
        set_history_dir(None);
        assert!(
            trash_in(&tabs).is_empty(),
            "the cleared history was left on disk"
        );
        assert!(
            folder.join("TAB").exists(),
            "history saved after the clear was removed"
        );
        queue_history(HistoryJob::Remove(folder));
        assert!(history_saved_by(soon()).succeeded);
    }

    #[test]
    fn a_clear_whose_marker_cant_be_written_saves_no_more_history_this_session() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        let folder = history_folder("Default").unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        {
            let _locked = lock_down(folder.parent().unwrap());
            clear_history("Default", None);
            let _ = history_saved_by(soon());
        }
        assert!(!history_marker(&folder, "cleared").exists());
        std::fs::create_dir_all(&folder).unwrap();
        queue_history(HistoryJob::Write(snapshot(
            &folder,
            "https://after-a-failed-marker.example",
        )));
        let _ = history_saved_by(soon());
        set_history_dir(None);
        assert!(
            !folder.join("TAB").exists(),
            "history was saved without a clear marker to tell it from history before the clear"
        );
        queue_history(HistoryJob::Remove(folder));
        assert!(history_saved_by(soon()).succeeded);
    }

    #[test]
    fn a_history_test_hook_fires_only_for_its_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let hooked = dir.path().join("pHOOKED");
        let other = dir.path().join("pOTHER");
        std::fs::create_dir_all(&hooked).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&fired);
        hook_history(&hooked, HistoryHookPoint::MarkerRead, move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        write_history(snapshot(&other, "https://other.example")).unwrap();
        let after_other = fired.load(std::sync::atomic::Ordering::SeqCst);
        write_history(snapshot(&hooked, "https://hooked.example")).unwrap();
        let after_own = fired.load(std::sync::atomic::Ordering::SeqCst);
        unhook_history(&hooked);
        assert_eq!(after_other, 0, "another folder's write tripped the hook");
        assert_eq!(after_own, 1);
    }

    fn snapshot_file(path: &std::path::Path, url: &str, epoch: Option<&str>) {
        let mut body = serde_json::json!({ "version": 1, "url": url, "state": "AAAA" });
        if let Some(epoch) = epoch {
            body["epoch"] = serde_json::Value::String(epoch.to_owned());
        }
        std::fs::write(path, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    fn written_at(path: &std::path::Path, at: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn a_time_limited_clear_keeps_tab_history_saved_before_its_cutoff() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        set_history_dir(Some(dir.path().to_path_buf()));
        let folder = history_folder("Default").unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let now = std::time::SystemTime::now();
        let older = folder.join("OLDER");
        snapshot_file(&older, "https://older.example", None);
        written_at(&older, now - std::time::Duration::from_secs(2 * 3600));
        let newer = folder.join("NEWER");
        snapshot_file(&newer, "https://newer.example", None);
        let cutoff = now - std::time::Duration::from_secs(3600);
        let cutoff_ms = cutoff
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            * 1000.0;
        clear_history("Default", Some(cutoff_ms));
        let drained =
            history_saved_by(std::time::Instant::now() + std::time::Duration::from_secs(5));
        set_history_dir(None);
        assert!(drained.succeeded);
        assert!(
            !newer.exists(),
            "a snapshot saved inside the cleared range is removed"
        );
        assert!(older.exists(), "a snapshot saved before the cutoff is kept");
        let kept: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&older).unwrap()).unwrap();
        assert!(
            restorable_snapshot(&folder, &kept),
            "a kept snapshot still restores after the clear"
        );
    }

    #[test]
    fn a_clear_never_follows_a_linked_history_folder() {
        own_history_queue();
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        set_history_dir(Some(dir.path().to_path_buf()));
        assert!(history_saved_by(soon()).succeeded);
        let folder = history_folder("Default").unwrap();
        let name = folder.file_name().unwrap().to_owned();
        let target = elsewhere.path().join(&name);
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("VICTIM"), "not Ardia's").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), folder.parent().unwrap()).unwrap();
        clear_history("Default", None);
        history_saved_by(soon());
        let linked_root_kept = target.join("VICTIM").exists();
        let marker_outside = std::fs::read_dir(elsewhere.path())
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".cleared"));
        std::fs::remove_file(folder.parent().unwrap()).unwrap();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &folder).unwrap();
        clear_history("Default", None);
        assert!(history_saved_by(soon()).succeeded);
        let linked_folder_kept = target.join("VICTIM").exists();
        set_history_dir(None);
        assert!(
            linked_root_kept,
            "a clear followed a linked history root and removed another folder's files"
        );
        assert!(!marker_outside, "a clear wrote its marker through a link");
        assert!(
            linked_folder_kept,
            "a clear followed a linked profile history folder"
        );
    }
}

#[cfg(test)]
mod challenge_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize)
        -> *const c_void;
        fn CFGetRetainCount(value: *const c_void) -> isize;
    }

    struct Watched(*const c_void);

    impl Watched {
        fn new() -> Self {
            Self(unsafe { CFDataCreate(std::ptr::null(), [7u8].as_ptr(), 1) })
        }

        fn held(&self) -> HeldTrust {
            unsafe { HeldTrust::adopt(security::CFRetain(self.0)) }
        }

        fn extra_holds(&self) -> isize {
            unsafe { CFGetRetainCount(self.0) - 1 }
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            unsafe { security::CFRelease(self.0) };
        }
    }

    type Replies = Rc<RefCell<Vec<Option<usize>>>>;

    fn recorded() -> (Replies, ChallengeAnswer) {
        let replies: Replies = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&replies);
        let answer = ChallengeAnswer::new(None, move |reply: Option<HeldTrust>| {
            seen.borrow_mut()
                .push(reply.as_ref().map(HeldTrust::address));
        });
        (replies, answer)
    }

    fn inline(work: MainJob) -> std::io::Result<()> {
        work();
        Ok(())
    }

    #[test]
    fn a_trust_check_that_cannot_start_answers_with_default_handling_and_releases_the_trust() {
        let watched = Watched::new();
        let (replies, answer) = recorded();
        check_challenge_off_main(
            answer,
            watched.held(),
            |_| vec!["expired".into()],
            |_| true,
            |work| {
                drop(work);
                Err(std::io::Error::other("no threads left"))
            },
            |job: MainJob| job(),
        );
        assert_eq!(*replies.borrow(), vec![None]);
        assert_eq!(watched.extra_holds(), 0, "the trust is released");
    }

    #[test]
    fn a_trust_result_that_never_reaches_the_main_thread_is_answered_when_the_pump_closes() {
        let watched = Watched::new();
        let (replies, answer) = recorded();
        check_challenge_off_main(
            answer,
            watched.held(),
            |_| vec!["expired".into()],
            |_| true,
            inline,
            drop,
        );
        assert_eq!(
            watched.extra_holds(),
            0,
            "the dropped job released the trust"
        );
        assert!(
            replies.borrow().is_empty(),
            "the handler stays on the main thread, parked, instead of going with the job"
        );
        answer_parked_challenges();
        assert_eq!(*replies.borrow(), vec![None]);
        answer_parked_challenges();
        assert_eq!(replies.borrow().len(), 1, "it is answered once");
    }

    #[test]
    fn an_allowed_trust_replies_with_that_trust_and_releases_it_after() {
        let watched = Watched::new();
        let (replies, answer) = recorded();
        let checked = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&checked);
        check_challenge_off_main(
            answer,
            watched.held(),
            |_| vec!["self-signed".into()],
            move |errors| {
                seen.fetch_add(errors.len(), Ordering::SeqCst);
                true
            },
            inline,
            |job: MainJob| job(),
        );
        assert_eq!(checked.load(Ordering::SeqCst), 1);
        assert_eq!(*replies.borrow(), vec![Some(watched.0 as usize)]);
        assert_eq!(watched.extra_holds(), 0);
        answer_parked_challenges();
        assert_eq!(replies.borrow().len(), 1);
    }

    #[test]
    fn a_refused_trust_replies_with_default_handling() {
        let watched = Watched::new();
        let (replies, answer) = recorded();
        check_challenge_off_main(
            answer,
            watched.held(),
            |_| Vec::new(),
            |errors| !errors.is_empty(),
            inline,
            |job: MainJob| job(),
        );
        assert_eq!(*replies.borrow(), vec![None]);
        assert_eq!(watched.extra_holds(), 0);
    }

    #[test]
    fn a_closed_pump_slot_hands_back_its_pump_and_never_opens_again() {
        let pump = Arc::new(());
        let mut slot = PumpSlot::new();
        assert!(slot.open_with(|| Arc::clone(&pump)));
        assert!(slot.open_with(|| unreachable!("an open slot keeps its pump")));
        assert_eq!(Arc::strong_count(&pump), 2);
        drop(slot.close());
        assert_eq!(Arc::strong_count(&pump), 1, "closing lets the pump go");
        assert!(!slot.open_with(|| Arc::clone(&pump)));
        assert!(slot.current().is_none());
        assert_eq!(Arc::strong_count(&pump), 1);
    }

    #[test]
    fn a_job_sent_with_no_pump_is_dropped_and_lets_its_trust_go() {
        let watched = Watched::new();
        let trust = watched.held();
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&ran);
        on_main(Box::new(move || {
            let _ = trust.address();
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert_eq!(watched.extra_holds(), 0);
    }
}
