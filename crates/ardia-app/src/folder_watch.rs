use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type OnChange = Box<dyn Fn(Vec<String>) + Send + Sync>;

pub fn resolved(path: &str) -> String {
    std::fs::canonicalize(path)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| trimmed(path).to_owned())
}

fn separated(rest: &str) -> bool {
    rest.starts_with('/') || (cfg!(windows) && rest.starts_with('\\'))
}

fn trimmed(path: &str) -> &str {
    if cfg!(windows) {
        use std::path::Path;

        let trimmed = path.trim_end_matches(['/', '\\']);
        let original = Path::new(path);
        if trimmed.len() < path.len() && original.has_root() && original.parent().is_none() {
            return &path[..trimmed.len() + 1];
        }
        trimmed
    } else {
        path.trim_end_matches('/')
    }
}

fn is_below(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor).is_some_and(|rest| {
        !rest.is_empty()
            && (separated(rest)
                || ancestor.ends_with('/')
                || (cfg!(windows) && ancestor.ends_with('\\')))
    })
}

pub fn touches(changed: &str, root: &str) -> bool {
    changed == root || is_below(changed, root) || is_below(root, changed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Root {
    watched: PathBuf,
    real: PathBuf,
    stream: PathBuf,
}

impl Root {
    fn new(watched: impl Into<PathBuf>) -> Root {
        let watched = watched.into();
        let (stream, real) = existing_ancestor(&watched);
        Root {
            stream,
            real,
            watched,
        }
    }
}

fn existing_ancestor(path: &Path) -> (PathBuf, PathBuf) {
    let mut at = path;
    while std::fs::symlink_metadata(at).is_err() {
        match at.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => at = parent,
            _ => break,
        }
    }
    let stream = std::fs::canonicalize(at)
        .ok()
        .filter(|path| !cfg!(target_os = "macos") || path.to_str().is_some())
        .unwrap_or_else(|| at.to_path_buf());
    let rest = path.strip_prefix(at).unwrap_or(Path::new(""));
    let real = if rest.as_os_str().is_empty() {
        stream.clone()
    } else {
        stream.join(rest)
    };
    (stream, real)
}

fn stream_paths(roots: &[Root]) -> Vec<PathBuf> {
    let mut paths: Vec<_> = roots.iter().map(|r| r.stream.clone()).collect();
    paths.sort();
    paths.dedup();
    paths
}

fn path_is_below(path: &Path, ancestor: &Path) -> bool {
    path != ancestor && path.starts_with(ancestor)
}

fn paths_touch(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn reported_paths(paths: Vec<PathBuf>) -> Vec<String> {
    paths
        .into_iter()
        .map(|path| {
            path.into_os_string()
                .into_string()
                .unwrap_or_else(|path| path.to_string_lossy().into_owned())
        })
        .collect()
}

const MUST_SCAN_SUB_DIRS: u32 = 0x0000_0001;
const ROOT_CHANGED: u32 = 0x20;
const MOUNT: u32 = 0x40;
const UNMOUNT: u32 = 0x80;
const REANCHOR_FLAGS: u32 = ROOT_CHANGED | MOUNT | UNMOUNT;
const PASS_THROUGH_FLAGS: u32 = MUST_SCAN_SUB_DIRS | REANCHOR_FLAGS;

fn hits(roots: &[Root], changed: &[(PathBuf, u32)]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|root| {
            let waiting_for_root = root.stream != root.real;
            changed.iter().any(|(path, flags)| {
                if !paths_touch(path, &root.real) {
                    return false;
                }
                if waiting_for_root && path_is_below(&root.real, path) {
                    return (flags & PASS_THROUGH_FLAGS) != 0
                        || std::fs::symlink_metadata(&root.real).is_ok();
                }
                true
            })
        })
        .map(|root| root.watched.clone())
        .collect()
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2_foundation::{NSArray, NSString};
    use parking_lot::Mutex;
    use std::ffi::{CStr, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;

    type Stream = *mut c_void;
    type Queue = *mut c_void;
    type Callback = extern "C" fn(Stream, *mut c_void, usize, *mut c_void, *const u32, *const u64);
    type Work = extern "C" fn(*mut c_void);

    #[repr(C)]
    struct DispatchQueue {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    struct Context {
        version: isize,
        info: *mut c_void,
        retain: *const c_void,
        release: *const c_void,
        copy_description: *const c_void,
    }

    const SINCE_NOW: u64 = u64::MAX;
    const NO_DEFER: u32 = 0x02;
    const WATCH_ROOT: u32 = 0x04;
    const FILE_EVENTS: u32 = 0x10;
    const HISTORY_DONE: u32 = 0x10;
    const LATENCY: f64 = 0.2;

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: *const c_void,
            callback: Callback,
            context: *mut Context,
            paths: *const c_void,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> Stream;
        fn FSEventStreamSetDispatchQueue(stream: Stream, queue: Queue);
        fn FSEventStreamStart(stream: Stream) -> u8;
        fn FSEventStreamStop(stream: Stream);
        fn FSEventStreamInvalidate(stream: Stream);
        fn FSEventStreamRelease(stream: Stream);
        fn FSEventStreamGetLatestEventId(stream: Stream) -> u64;
        fn FSEventsGetCurrentEventId() -> u64;
        fn FSEventsCopyUUIDForDevice(dev: i32) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(object: *const c_void);
    }

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> Queue;
        fn dispatch_async_f(queue: *const DispatchQueue, context: *mut c_void, work: Work);
        fn dispatch_sync_f(queue: *const DispatchQueue, context: *mut c_void, work: Work);
        fn dispatch_release(object: *mut c_void);
    }

    struct Inner {
        queue: usize,
        on_change: OnChange,
        state: Mutex<State>,
    }

    struct State {
        stream: usize,
        last_event: u64,
        roots: Vec<Root>,
    }

    pub struct FolderWatcher {
        inner: *const Inner,
    }

    unsafe impl Send for FolderWatcher {}
    unsafe impl Sync for FolderWatcher {}

    type Job = Box<dyn FnOnce(&Inner) + Send>;

    struct Posted {
        inner: *const Inner,
        job: Job,
    }

    thread_local! {
        static ON_QUEUE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn on_queue<T>(run: impl FnOnce() -> T) -> T {
        let was = ON_QUEUE.with(|q| q.replace(true));
        let out = run();
        ON_QUEUE.with(|q| q.set(was));
        out
    }

    extern "C" fn run_posted(context: *mut c_void) {
        let posted = unsafe { Box::from_raw(context as *mut Posted) };
        let inner = unsafe { &*posted.inner };
        on_queue(|| (posted.job)(inner));
    }

    extern "C" fn release_inner(context: *mut c_void) {
        drop(unsafe { Arc::from_raw(context as *const Inner) });
    }

    extern "C" fn changed(
        _stream: Stream,
        info: *mut c_void,
        count: usize,
        paths: *mut c_void,
        flags: *const u32,
        _ids: *const u64,
    ) {
        if info.is_null() || paths.is_null() {
            return;
        }
        let inner = unsafe { &*(info as *const Inner) };
        let paths = paths as *const *const c_char;
        let changed: Vec<_> = (0..count)
            .filter_map(|i| {
                let path = unsafe { *paths.add(i) };
                let flag = if flags.is_null() {
                    0
                } else {
                    unsafe { *flags.add(i) }
                };
                (!path.is_null() && flag & HISTORY_DONE == 0).then(|| {
                    (
                        PathBuf::from(std::ffi::OsStr::from_bytes(unsafe {
                            CStr::from_ptr(path).to_bytes()
                        })),
                        flag,
                    )
                })
            })
            .collect();
        let needs_reanchor = changed
            .iter()
            .any(|(_, flag)| (*flag & REANCHOR_FLAGS) != 0);
        let hit = {
            let mut state = inner.state.lock();
            let ancestor_moved = state.roots.iter().any(|root| {
                root.stream != root.real
                    && changed
                        .iter()
                        .any(|(path, _)| path_is_below(&root.real, path))
            });
            let hit = hits(&state.roots, &changed);
            if (needs_reanchor || ancestor_moved) && !state.roots.is_empty() {
                let next: Vec<Root> = state
                    .roots
                    .iter()
                    .map(|r| Root::new(r.watched.clone()))
                    .collect();
                let same = next
                    .iter()
                    .map(|r| (&r.real, &r.stream))
                    .eq(state.roots.iter().map(|r| (&r.real, &r.stream)));
                let asked_at = unsafe { FSEventsGetCurrentEventId() };
                if !same && restart(inner, &mut state, &next, asked_at) {
                    state.roots = next;
                }
            }
            hit
        };
        if !hit.is_empty() {
            on_queue(|| (inner.on_change)(reported_paths(hit)));
        }
    }

    fn stop_stream(state: &mut State) {
        if state.stream == 0 {
            return;
        }
        let stream = state.stream as Stream;
        unsafe {
            let latest = FSEventStreamGetLatestEventId(stream);
            if latest != 0 {
                state.last_event = latest;
            }
            FSEventStreamStop(stream);
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
        }
        state.stream = 0;
    }

    fn keeps_history(path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        let uuid = unsafe { FSEventsCopyUUIDForDevice(meta.dev() as i32) };
        if uuid.is_null() {
            return false;
        }
        unsafe { CFRelease(uuid) };
        true
    }

    fn restart(inner: &Inner, state: &mut State, roots: &[Root], asked_at: u64) -> bool {
        if roots.is_empty() {
            stop_stream(state);
            return true;
        }
        let paths = stream_paths(roots);
        let carried = if state.stream != 0 {
            let latest = unsafe { FSEventStreamGetLatestEventId(state.stream as Stream) };
            if latest != 0 {
                latest
            } else {
                state.last_event
            }
        } else {
            state.last_event
        };
        let since = if paths.iter().any(|path| keeps_history(path)) {
            carried.min(asked_at)
        } else {
            SINCE_NOW
        };
        let names: Vec<_> = paths
            .iter()
            .filter_map(|path| path.to_str().map(NSString::from_str))
            .collect();
        let array = NSArray::from_retained_slice(&names);
        let mut context = Context {
            version: 0,
            info: inner as *const Inner as *mut c_void,
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        let stream = unsafe {
            FSEventStreamCreate(
                std::ptr::null(),
                changed,
                &mut context,
                &*array as *const NSArray<NSString> as *const c_void,
                since,
                LATENCY,
                FILE_EVENTS | WATCH_ROOT | NO_DEFER,
            )
        };
        if stream.is_null() {
            return false;
        }
        unsafe {
            FSEventStreamSetDispatchQueue(stream, inner.queue as Queue);
            if FSEventStreamStart(stream) == 0 {
                FSEventStreamInvalidate(stream);
                FSEventStreamRelease(stream);
                return false;
            }
        }
        stop_stream(state);
        state.stream = stream as usize;
        true
    }

    impl FolderWatcher {
        pub fn new(on_change: OnChange) -> FolderWatcher {
            let queue = unsafe {
                dispatch_queue_create(c"ardia.shared-folders.watch".as_ptr(), std::ptr::null())
            };
            let inner = Arc::new(Inner {
                queue: queue as usize,
                on_change,
                state: Mutex::new(State {
                    stream: 0,
                    last_event: SINCE_NOW,
                    roots: Vec::new(),
                }),
            });
            FolderWatcher {
                inner: Arc::into_raw(inner),
            }
        }

        fn post(&self, wait: bool, job: impl FnOnce(&Inner) + Send + 'static) {
            let inner = unsafe { &*self.inner };
            if inner.queue == 0 {
                return;
            }
            let posted = Box::into_raw(Box::new(Posted {
                inner: self.inner,
                job: Box::new(job),
            })) as *mut c_void;
            unsafe {
                if wait {
                    dispatch_sync_f(inner.queue as *const DispatchQueue, posted, run_posted);
                } else {
                    dispatch_async_f(inner.queue as *const DispatchQueue, posted, run_posted);
                }
            }
        }

        #[cfg(test)]
        pub(super) fn hold_queue(&self) -> std::sync::mpsc::Sender<()> {
            let (release, held) = std::sync::mpsc::channel::<()>();
            self.post(false, move |_| {
                let _ = held.recv();
            });
            release
        }

        pub fn watch(&self, paths: Vec<String>) {
            let asked_at = unsafe { FSEventsGetCurrentEventId() };
            self.post(false, move |inner| {
                let next: Vec<Root> = paths.into_iter().map(Root::new).collect();
                let mut state = inner.state.lock();
                let same = next
                    .iter()
                    .map(|r| (&r.real, &r.stream))
                    .eq(state.roots.iter().map(|r| (&r.real, &r.stream)));
                let missing = state.stream == 0 && !next.is_empty();
                if (same && !missing) || restart(inner, &mut state, &next, asked_at) {
                    state.roots = next;
                }
            });
        }

        pub fn stop(&self) {
            self.post(true, |inner| {
                let mut state = inner.state.lock();
                state.roots.clear();
                stop_stream(&mut state);
            });
        }

        pub fn flush(&self) {
            self.post(true, |_| {});
        }

        pub fn watching(&self) -> bool {
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let out = seen.clone();
            self.post(true, move |inner| {
                out.store(
                    inner.state.lock().stream != 0,
                    std::sync::atomic::Ordering::Release,
                )
            });
            seen.load(std::sync::atomic::Ordering::Acquire)
        }
    }

    impl Drop for FolderWatcher {
        fn drop(&mut self) {
            let queue = unsafe { &*self.inner }.queue;
            if queue == 0 {
                drop(unsafe { Arc::from_raw(self.inner) });
                return;
            }
            if ON_QUEUE.with(|q| q.get()) {
                let inner = unsafe { &*self.inner };
                let mut state = inner.state.lock();
                state.roots.clear();
                stop_stream(&mut state);
                drop(state);
                unsafe {
                    dispatch_async_f(
                        queue as *const DispatchQueue,
                        self.inner as *mut c_void,
                        release_inner,
                    )
                };
            } else {
                self.stop();
                drop(unsafe { Arc::from_raw(self.inner) });
            }
            unsafe { dispatch_release(queue as *mut c_void) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::sync::mpsc;

    use super::*;
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    use notify::{EventKind, RecursiveMode, Watcher};
    use parking_lot::Mutex;
    use std::sync::Weak;

    const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    struct State {
        watcher: Option<notify::RecommendedWatcher>,
        streams: Vec<PathBuf>,
        root_streams: usize,
        roots: Vec<Root>,
    }

    enum Delivery {
        Changes {
            hits: Vec<PathBuf>,
            refresh: bool,
            reopen: bool,
        },
        Flush(mpsc::SyncSender<()>),
    }

    type Deliveries = mpsc::Sender<crate::counted::Counted<Delivery>>;

    struct Shared {
        roots: Mutex<Vec<Root>>,
        state: Mutex<State>,
        deliveries: Mutex<Option<Deliveries>>,
    }

    pub struct FolderWatcher {
        shared: Arc<Shared>,
    }

    thread_local! {
        static DELIVERING: std::cell::Cell<*const Shared> =
            const { std::cell::Cell::new(std::ptr::null()) };
    }

    fn counts(kind: EventKind) -> bool {
        match kind {
            EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
            EventKind::Access(_) => false,
            _ => true,
        }
    }

    fn noticed(shared: &Shared, event: notify::Result<notify::Event>) {
        let event = match event {
            Ok(event) => event,
            Err(problem) => {
                log::warn!("[watch] a watched folder reported a problem: {problem}");
                return;
            }
        };
        let rescan = event.need_rescan();
        if !rescan && !counts(event.kind) {
            return;
        }
        let moved = matches!(
            event.kind,
            EventKind::Modify(ModifyKind::Name(_)) | EventKind::Remove(_)
        );
        let flags = if moved { ROOT_CHANGED } else { 0 };
        let changed: Vec<_> = event.paths.into_iter().map(|path| (path, flags)).collect();
        let roots = shared.roots.lock();
        let hit = if rescan {
            roots.iter().map(|root| root.watched.clone()).collect()
        } else {
            hits(&roots, &changed)
        };
        let reopen = rescan
            || (moved
                && changed.iter().any(|(path, _)| {
                    roots
                        .iter()
                        .any(|root| root.stream == *path || path_is_below(&root.stream, path))
                }));
        let refresh = rescan
            || ((moved || matches!(event.kind, EventKind::Create(_)))
                && changed.iter().any(|(path, _)| {
                    roots.iter().any(|root| {
                        paths_touch(path, &root.real)
                            || (cfg!(windows)
                                && root.real != root.stream
                                && path.parent() == Some(root.stream.as_path()))
                    })
                }));
        drop(roots);
        if hit.is_empty() && !refresh {
            return;
        }
        if let Some(deliveries) = shared.deliveries.lock().as_ref() {
            let _ = deliveries.send(crate::counted::Counted::new(Delivery::Changes {
                hits: hit,
                refresh,
                reopen,
            }));
        }
    }

    fn deliver_each(
        on_change: OnChange,
        shared: Weak<Shared>,
        deliveries: mpsc::Receiver<crate::counted::Counted<Delivery>>,
    ) {
        for delivery in deliveries {
            delivery.run(|delivery| match delivery {
                Delivery::Changes {
                    mut hits,
                    refresh,
                    reopen,
                } => {
                    if refresh && let Some(shared) = shared.upgrade() {
                        for appeared in FolderWatcher::refresh(&shared, reopen) {
                            if !hits.contains(&appeared) {
                                hits.push(appeared);
                            }
                        }
                    }
                    if !hits.is_empty() {
                        DELIVERING.with(|delivering| {
                            let previous = delivering.replace(shared.as_ptr());
                            on_change(reported_paths(hits));
                            delivering.set(previous);
                        });
                    }
                }
                Delivery::Flush(done) => {
                    let _ = done.send(());
                }
            });
        }
    }

    fn ancestor_paths(streams: &[PathBuf]) -> std::collections::BTreeSet<PathBuf> {
        streams
            .iter()
            .flat_map(|stream| stream.ancestors().skip(1))
            .filter(|parent| {
                !parent.as_os_str().is_empty()
                    && !streams.iter().any(|stream| parent.starts_with(stream))
            })
            .map(Path::to_path_buf)
            .collect()
    }

    impl FolderWatcher {
        pub fn new(on_change: OnChange) -> FolderWatcher {
            let (sender, receiver) = mpsc::channel();
            let shared = Arc::new(Shared {
                roots: Mutex::new(Vec::new()),
                deliveries: Mutex::new(None),
                state: Mutex::new(State {
                    watcher: None,
                    streams: Vec::new(),
                    root_streams: 0,
                    roots: Vec::new(),
                }),
            });
            let weak = Arc::downgrade(&shared);
            let started = crate::counted::thread_under(
                "ardia-folder-watch",
                crate::counted::token(),
                move || deliver_each(on_change, weak, receiver),
            );
            if let Err(problem) = &started {
                log::warn!("[watch] folder changes can't be delivered: {problem}");
            }
            *shared.deliveries.lock() = started.ok().map(|()| sender);
            FolderWatcher { shared }
        }

        fn refresh(shared: &Arc<Shared>, reopen: bool) -> Vec<PathBuf> {
            let mut state = shared.state.lock();
            let next = state
                .roots
                .iter()
                .map(|root| Root::new(root.watched.clone()))
                .collect();
            Self::set_roots(shared, &mut state, next, reopen)
                .into_iter()
                .filter(|root| {
                    root.stream != root.real && std::fs::symlink_metadata(&root.watched).is_ok()
                })
                .map(|root| root.watched)
                .collect()
        }

        fn stop_streams(state: &mut State) {
            if let Some(watcher) = state.watcher.as_mut() {
                for stream in state.streams.drain(..) {
                    let _ = watcher.unwatch(&stream);
                }
            }
            state.streams.clear();
            state.root_streams = 0;
            state.watcher = None;
        }

        fn restart(shared: &Arc<Shared>, state: &mut State) {
            Self::stop_streams(state);
            if state.roots.is_empty() {
                return;
            }
            let shared = Arc::downgrade(shared);
            let made = notify::recommended_watcher(move |event| {
                if let Some(shared) = shared.upgrade() {
                    noticed(&shared, event);
                }
            });
            let mut watcher = match made {
                Ok(watcher) => watcher,
                Err(problem) => {
                    log::warn!("[watch] folders can't be watched: {problem}");
                    return;
                }
            };
            let paths = stream_paths(&state.roots);
            let watches = paths
                .iter()
                .cloned()
                .map(|stream| (stream, RecursiveMode::Recursive));
            let watches = watches.chain(
                ancestor_paths(&paths)
                    .into_iter()
                    .map(|path| (path, RecursiveMode::NonRecursive)),
            );
            for (stream, mode) in watches {
                match watcher.watch(&stream, mode) {
                    Ok(()) => {
                        state.streams.push(stream);
                        state.root_streams += usize::from(mode == RecursiveMode::Recursive);
                    }
                    Err(problem) => log::warn!("[watch] a folder can't be watched: {problem}"),
                }
            }
            if !state.streams.is_empty() {
                state.watcher = Some(watcher);
            }
        }

        fn set_roots(
            shared: &Arc<Shared>,
            state: &mut State,
            next: Vec<Root>,
            reopen: bool,
        ) -> Vec<Root> {
            let same = next
                .iter()
                .map(|r| (&r.real, &r.stream))
                .eq(state.roots.iter().map(|r| (&r.real, &r.stream)));
            let missing = same && state.root_streams < stream_paths(&next).len();
            *shared.roots.lock() = next.clone();
            let previous = std::mem::replace(&mut state.roots, next);
            if reopen || !same || missing {
                Self::restart(shared, state);
            }
            previous
        }

        pub fn watch(&self, paths: Vec<String>) {
            self.watch_paths(paths.into_iter().map(PathBuf::from).collect());
        }

        pub(crate) fn watch_paths(&self, paths: Vec<PathBuf>) {
            let next = paths.into_iter().map(Root::new).collect();
            Self::set_roots(&self.shared, &mut self.shared.state.lock(), next, false);
        }

        pub fn stop(&self) {
            let mut state = self.shared.state.lock();
            state.roots.clear();
            self.shared.roots.lock().clear();
            Self::stop_streams(&mut state);
            drop(state);
            self.flush();
        }

        pub fn flush(&self) {
            if DELIVERING.with(|delivering| delivering.get() == Arc::as_ptr(&self.shared)) {
                return;
            }
            let (done, flushed) = mpsc::sync_channel(1);
            let sent = self
                .shared
                .deliveries
                .lock()
                .as_ref()
                .is_some_and(|deliveries| {
                    deliveries
                        .send(crate::counted::Counted::new(Delivery::Flush(done)))
                        .is_ok()
                });
            if sent {
                let _ = flushed.recv_timeout(FLUSH_WAIT);
            }
        }

        pub fn watching(&self) -> bool {
            self.shared.state.lock().root_streams != 0
        }
    }

    #[cfg(test)]
    #[test]
    fn a_pathless_rescan_reports_every_watched_folder() {
        let dir = tempfile::tempdir().unwrap();
        let roots: Vec<_> = ["plugins", "themes"]
            .into_iter()
            .map(|name| {
                let path = dir.path().join(name);
                std::fs::create_dir(&path).unwrap();
                path.to_str().unwrap().to_owned()
            })
            .collect();
        let (send, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |paths| send.send(paths).unwrap()));
        watcher.watch(roots.clone());
        let event = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        noticed(&watcher.shared, Ok(event));
        assert_eq!(
            received
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            roots
        );
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn a_non_utf8_folder_is_watched_for_manifest_changes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir
            .path()
            .join(OsStr::from_bytes(b"config-\xff"))
            .join("chromium/NativeMessagingHosts");
        std::fs::create_dir_all(&folder).unwrap();
        let (changed, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |_| {
            let _ = changed.send(());
        }));
        watcher.watch_paths(vec![folder.clone()]);
        assert!(watcher.watching());
        write_until_seen(
            |touch| std::fs::write(folder.join("host.json"), touch.to_string()).unwrap(),
            || received.try_recv().is_ok(),
            "a manifest change under a non-UTF-8 config folder",
        );
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn a_pathless_rescan_rearms_recursive_subscriptions() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let child = root.join("nested");
        std::fs::create_dir_all(&child).unwrap();
        let roots = vec![root.to_str().unwrap().to_owned()];
        let (send, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = send.send(paths);
        }));
        watcher.watch(roots.clone());
        {
            let mut state = watcher.shared.state.lock();
            let stream = state.roots[0].stream.clone();
            state
                .watcher
                .as_mut()
                .unwrap()
                .unwatch(std::path::Path::new(&stream))
                .unwrap();
        }

        let event = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        noticed(&watcher.shared, Ok(event));
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
            roots
        );
        std::fs::write(child.join("plugin.json"), "{}").unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("write under the rearmed root"),
            roots
        );
    }

    #[cfg(test)]
    #[test]
    fn unchanged_roots_retry_a_failed_registration_after_partial_success() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("plugins");
        let second = dir.path().join("themes");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let roots =
            [first, second.clone()].map(|path| Root::new(path.to_str().unwrap().to_owned()));
        std::fs::remove_dir(&second).unwrap();

        let watcher = FolderWatcher::new(Box::new(|_| {}));
        let mut state = watcher.shared.state.lock();
        FolderWatcher::set_roots(&watcher.shared, &mut state, roots.to_vec(), false);
        assert!(state.streams.contains(&roots[0].stream));
        assert!(!state.streams.contains(&roots[1].stream));

        std::fs::create_dir(&second).unwrap();
        FolderWatcher::set_roots(&watcher.shared, &mut state, roots.to_vec(), false);
        assert!(state.streams.contains(&roots[0].stream));
        assert!(state.streams.contains(&roots[1].stream));
    }

    #[cfg(test)]
    #[test]
    fn a_watcher_callback_flushes_other_watchers_after_their_delivery() {
        use std::time::Duration;

        let wait = Duration::from_secs(5);
        let deliver_change = |watcher: &FolderWatcher| {
            watcher
                .shared
                .deliveries
                .lock()
                .as_ref()
                .unwrap()
                .send(crate::counted::Counted::new(Delivery::Changes {
                    hits: vec!["changed".into()],
                    refresh: false,
                    reopen: false,
                }))
                .unwrap();
        };
        let (inside_second, second_started) = mpsc::channel();
        let (resume_second, resume) = mpsc::channel();
        let resume = Mutex::new(resume);
        let second = Arc::new(FolderWatcher::new(Box::new(move |_| {
            inside_second.send(()).unwrap();
            resume.lock().recv_timeout(wait).unwrap();
        })));
        deliver_change(&second);
        second_started.recv_timeout(wait).unwrap();

        let (inside_first, first_started) = mpsc::channel();
        let (flushed, finished) = mpsc::channel();
        let first = FolderWatcher::new(Box::new(move |_| {
            inside_first.send(()).unwrap();
            second.flush();
            flushed.send(()).unwrap();
        }));
        deliver_change(&first);
        first_started.recv_timeout(wait).unwrap();
        let early = finished.recv_timeout(Duration::from_millis(250));
        resume_second.send(()).unwrap();

        assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));
        finished.recv_timeout(wait).unwrap();
    }

    #[cfg(all(test, windows))]
    #[test]
    fn a_missing_windows_folder_appears_with_the_on_disk_casing() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("configuration").join("plugins");
        let ancestor = dir.path().join("Configuration");
        let actual = ancestor.join("Plugins");
        let roots = vec![requested.to_str().unwrap().to_owned()];
        let (send, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = send.send(paths);
        }));
        watcher.watch(roots.clone());
        assert!(watcher.watching());

        let created = |path: &std::path::Path| {
            notify::Event::new(EventKind::Create(notify::event::CreateKind::Folder))
                .add_path(std::fs::canonicalize(path).unwrap())
        };
        let unrelated = dir.path().join("Configuration-Old");
        std::fs::create_dir(&unrelated).unwrap();
        noticed(&watcher.shared, Ok(created(&unrelated)));
        watcher.flush();
        assert!(received.try_recv().is_err());

        std::fs::create_dir_all(&actual).unwrap();
        noticed(&watcher.shared, Ok(created(&ancestor)));
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("the missing folder appeared"),
            roots
        );
        watcher.flush();
        while received.try_recv().is_ok() {}
        std::fs::write(actual.join("plugin.json"), "{}").unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("a write in the reanchored folder"),
            roots
        );
    }

    #[cfg(all(test, windows))]
    #[test]
    fn replacing_an_existing_windows_directory_keeps_the_watch_live() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("plugins");
        std::fs::create_dir(&folder).unwrap();
        let paths = vec![folder.to_str().unwrap().to_owned()];
        let (changes, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = changes.send(paths);
        }));
        watcher.watch(paths.clone());
        assert!(watcher.watching());

        std::fs::rename(&folder, dir.path().join("plugins-old")).unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("replacement event"),
            paths
        );
        watcher.flush();
        while received.try_recv().is_ok() {}
        std::fs::write(folder.join("plugin.json"), "{}").unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("write in replacement folder"),
            paths
        );
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn ancestor_subscriptions_do_not_hide_a_failed_root_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("plugins");
        std::fs::create_dir(&folder).unwrap();
        let watched = folder.to_str().unwrap().to_owned();
        let root = Root::new(watched.clone());
        std::fs::remove_dir(&folder).unwrap();

        let watcher = FolderWatcher::new(Box::new(|_| {}));
        FolderWatcher::set_roots(
            &watcher.shared,
            &mut watcher.shared.state.lock(),
            vec![root],
            false,
        );
        assert!(watcher.shared.state.lock().watcher.is_some());
        assert!(!watcher.watching());

        std::fs::create_dir(&folder).unwrap();
        watcher.watch(vec![watched]);
        assert!(watcher.watching());
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn moving_an_ancestor_of_an_existing_leaf_reanchors_to_its_replacement() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let ancestor = dir.path().join("config");
        let folder = ancestor.join("addons/plugins");
        std::fs::create_dir_all(&folder).unwrap();
        let roots = vec![folder.to_str().unwrap().to_owned()];
        let (changes, received) = mpsc::channel();
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = changes.send(paths);
        }));
        watcher.watch(roots.clone());
        assert!(watcher.watching());

        std::fs::write(dir.path().join("unrelated.json"), "{}").unwrap();
        assert!(received.recv_timeout(Duration::from_millis(250)).is_err());

        std::fs::rename(&ancestor, dir.path().join("config-old")).unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("ancestor removal"),
            roots
        );
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("leaf replacement"),
            roots
        );
        watcher.flush();
        while received.try_recv().is_ok() {}

        std::fs::write(folder.join("plugin.json"), "{}").unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("write in replacement leaf"),
            roots
        );
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn recreating_a_watched_folder_before_delivery_keeps_the_watch_live() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("plugins");
        std::fs::create_dir(&folder).unwrap();
        let roots = vec![folder.to_str().unwrap().to_owned()];
        let (changes, received) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let paused = Mutex::new(paused);
        let first = AtomicBool::new(true);
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = changes.send(paths);
            if first.swap(false, Ordering::Relaxed) {
                let _ = paused.lock().recv_timeout(Duration::from_secs(10));
            }
        }));
        watcher.watch(roots.clone());
        assert!(watcher.watching());
        let rescan = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        noticed(&watcher.shared, Ok(rescan));
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
            roots
        );

        std::fs::remove_dir(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        resume.send(()).unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("folder removal"),
            roots
        );
        watcher.flush();
        while received.try_recv().is_ok() {}

        std::fs::write(folder.join("plugin.json"), "{}").unwrap();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("write in replacement folder"),
            roots
        );
    }

    impl Drop for FolderWatcher {
        fn drop(&mut self) {
            let mut state = self.shared.state.lock();
            state.roots.clear();
            self.shared.roots.lock().clear();
            Self::stop_streams(&mut state);
            self.shared.deliveries.lock().take();
        }
    }
}

pub use platform::FolderWatcher;

#[cfg(test)]
pub(crate) const EVENT_CEILING: std::time::Duration = std::time::Duration::from_secs(90);

#[cfg(test)]
pub(crate) fn write_until_seen(
    mut write: impl FnMut(u64),
    mut seen: impl FnMut() -> bool,
    what: &str,
) {
    let started = std::time::Instant::now();
    let mut next_write = started;
    for touch in 0u64.. {
        if seen() {
            return;
        }
        assert!(
            started.elapsed() < EVENT_CEILING,
            "{what} within {EVENT_CEILING:?}"
        );
        if std::time::Instant::now() >= next_write {
            write(touch);
            next_write = std::time::Instant::now() + std::time::Duration::from_millis(250);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[cfg(windows)]
    #[test]
    fn trailing_separators_preserve_windows_drive_roots() {
        for (path, expected) in [
            (r"C:\", r"C:\"),
            (r"C:\\", r"C:\"),
            ("C:/", "C:/"),
            (r"\\?\C:\", r"\\?\C:\"),
            (r"C:\plugins\\", r"C:\plugins"),
            ("C:", "C:"),
        ] {
            assert_eq!(trimmed(path), expected);
        }
        assert!(touches(r"C:\plugins\idea.json", trimmed(r"C:\")));
        assert!(touches(trimmed(r"\\?\C:\"), r"\\?\C:\plugins"));
        assert!(!touches(r"D:\plugins", trimmed(r"C:\")));
    }

    #[test]
    fn a_change_matches_its_root_its_children_and_its_parents() {
        assert!(touches("/a/b", "/a/b"));
        assert!(touches("/a/b/c.webloc", "/a/b"));
        assert!(touches("/a", "/a/b"));
        assert!(!touches("/a/bc", "/a/b"));
        assert!(!touches("/a/b", "/a/bc"));
        let roots = vec![Root {
            watched: "/w/x".into(),
            real: "/r/x".into(),
            stream: "/r/x".into(),
        }];
        assert_eq!(
            hits(&roots, &[("/r/x/one".into(), 0)]),
            vec![PathBuf::from("/w/x")]
        );
        assert!(hits(&roots, &[("/r/y".into(), 0)]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn watch_matching_preserves_non_utf8_path_components() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let root = Root::new(dir.path().join(OsStr::from_bytes(b"config-\xff")));
        let beside = root.stream.join(OsStr::from_bytes(b"config-\xfe"));
        assert!(hits(std::slice::from_ref(&root), &[(beside, 0)]).is_empty());
        assert_eq!(
            hits(
                std::slice::from_ref(&root),
                &[(root.real.join("host.json"), 0)]
            ),
            vec![root.watched]
        );
    }

    #[test]
    fn writing_into_a_watched_folder_reports_that_folder() {
        let dir = std::env::temp_dir().join(format!("ardia-watch-{}", std::process::id()));
        let folder = dir.join("Shared");
        std::fs::create_dir_all(&folder).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = tx.lock().send(paths);
        }));
        let watched = folder.to_str().unwrap().to_owned();
        #[cfg(target_os = "macos")]
        let got = {
            let release = watcher.hold_queue();
            watcher.watch(vec![watched.clone()]);
            std::fs::write(folder.join("a.webloc"), "x").unwrap();
            std::thread::sleep(Duration::from_secs(1));
            release.send(()).unwrap();
            assert!(watcher.watching());
            rx.recv_timeout(EVENT_CEILING).expect("no event")
        };
        #[cfg(not(target_os = "macos"))]
        let got = {
            watcher.watch(vec![watched.clone()]);
            assert!(watcher.watching());
            let mut got = None;
            write_until_seen(
                |touch| std::fs::write(folder.join("a.webloc"), touch.to_string()).unwrap(),
                || {
                    got = rx.try_recv().ok();
                    got.is_some()
                },
                "an event for the watched folder",
            );
            got.unwrap()
        };
        assert_eq!(got, vec![watched.clone()]);
        watcher.watch(vec![watched]);
        assert!(watcher.watching());
        watcher.stop();
        assert!(!watcher.watching());
        while rx.try_recv().is_ok() {}
        std::fs::write(folder.join("b.webloc"), "y").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(800)).is_err());
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_change_handler_can_rewatch_and_flush_without_waiting_on_itself() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("plugins");
        std::fs::create_dir_all(&folder).unwrap();
        let other = dir.path().join("themes");
        std::fs::create_dir_all(&other).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        let slot: Arc<parking_lot::Mutex<Option<Arc<FolderWatcher>>>> = Arc::default();
        let inner = slot.clone();
        let other_path = other.to_str().unwrap().to_owned();
        let watcher = Arc::new(FolderWatcher::new(Box::new(move |paths| {
            if let Some(watcher) = inner.lock().clone() {
                watcher.watch(vec![other_path.clone()]);
                watcher.flush();
            }
            let _ = tx.lock().send(paths);
        })));
        *slot.lock() = Some(watcher.clone());
        watcher.watch(vec![folder.to_str().unwrap().to_owned()]);
        let mut got = None;
        write_until_seen(
            |touch| std::fs::write(folder.join("p.json"), touch.to_string()).unwrap(),
            || {
                got = rx.try_recv().ok();
                got.is_some()
            },
            "a change while the handler rewatches",
        );
        assert!(watcher.watching());
        let mut again = None;
        write_until_seen(
            |touch| std::fs::write(other.join("t.json"), touch.to_string()).unwrap(),
            || {
                again = rx.try_recv().ok();
                again.is_some()
            },
            "a change in the folder the handler switched to",
        );
        slot.lock().take();
        watcher.stop();
    }

    #[test]
    #[cfg(unix)]
    fn a_missing_folder_streams_from_its_nearest_parent_but_matches_only_itself() {
        let dir = std::env::temp_dir().join(format!("ardia-watch-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("config/plugins");
        let root = Root::new(missing.to_str().unwrap().to_owned());
        assert_eq!(root.stream, dir.canonicalize().unwrap());
        assert_eq!(root.real, root.stream.join("config/plugins"));
        assert_eq!(stream_paths(&[root.clone(), root.clone()]).len(), 1);
        let beside = (root.stream.join("session.json"), 0);
        assert!(hits(std::slice::from_ref(&root), &[beside]).is_empty());
        let ancestors = [(root.stream.clone(), 0), (root.stream.join("config"), 0)];
        assert!(hits(std::slice::from_ref(&root), &ancestors).is_empty());
        assert_eq!(
            hits(
                std::slice::from_ref(&root),
                &[(root.stream.clone(), MUST_SCAN_SUB_DIRS)]
            ),
            vec![missing.clone()]
        );
        assert_eq!(
            hits(
                std::slice::from_ref(&root),
                &[(root.stream.clone(), ROOT_CHANGED)]
            ),
            vec![missing.clone()]
        );
        let inside = (root.real.join("agent-inbox/plugin.json"), 0);
        assert_eq!(
            hits(std::slice::from_ref(&root), &[inside]),
            vec![missing.clone()]
        );
        std::fs::create_dir_all(&missing).unwrap();
        assert_eq!(
            hits(std::slice::from_ref(&root), &[(root.stream.clone(), 0)]),
            vec![missing]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn renaming_a_watched_ancestor_reanchors_before_the_leaf_appears() {
        let dir = std::env::temp_dir().join(format!("ardia-watch-reanchor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let parent = dir.join("config");
        let moved = dir.join("config-old");
        let missing = parent.join("plugins");
        std::fs::create_dir_all(&parent).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = tx.lock().send(paths);
        }));
        let watched = missing.to_str().unwrap().to_owned();
        watcher.watch(vec![watched.clone()]);
        assert!(watcher.watching());
        std::thread::sleep(Duration::from_millis(300));
        std::fs::rename(&parent, &moved).unwrap();
        let root_changed = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("root event");
        assert_eq!(root_changed, vec![watched.clone()]);
        while rx.try_recv().is_ok() {}
        std::fs::create_dir_all(missing.join("demo")).unwrap();
        let got = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("leaf event");
        assert_eq!(got, vec![watched]);
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_beside_a_missing_folder_are_ignored_until_it_appears() {
        let dir = std::env::temp_dir().join(format!("ardia-watch-appear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("plugins");
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = tx.lock().send(paths);
        }));
        let watched = missing.to_str().unwrap().to_owned();
        watcher.watch(vec![watched.clone()]);
        assert!(watcher.watching());
        std::thread::sleep(Duration::from_millis(300));
        for n in 0..5 {
            std::fs::write(dir.join(format!("session-{n}.json")), "{}").unwrap();
        }
        assert!(rx.recv_timeout(Duration::from_millis(1200)).is_err());
        std::fs::create_dir_all(missing.join("demo")).unwrap();
        let got = rx.recv_timeout(Duration::from_secs(10)).expect("no event");
        assert_eq!(got, vec![watched]);
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn creating_a_missing_ancestor_as_a_symlink_reanchors_before_the_leaf_appears() {
        let dir = std::env::temp_dir().join(format!("ardia-watch-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("base");
        let elsewhere = dir.join("elsewhere");
        let missing = base.join("config/plugins");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        let watcher = FolderWatcher::new(Box::new(move |paths| {
            let _ = tx.lock().send(paths);
        }));
        let watched = missing.to_str().unwrap().to_owned();
        watcher.watch(vec![watched.clone()]);
        assert!(watcher.watching());
        std::thread::sleep(Duration::from_millis(300));
        std::os::unix::fs::symlink(&elsewhere, base.join("config")).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        while rx.try_recv().is_ok() {}
        std::fs::create_dir_all(elsewhere.join("plugins/demo")).unwrap();
        let got = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("leaf event through symlink");
        assert_eq!(got, vec![watched]);
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
