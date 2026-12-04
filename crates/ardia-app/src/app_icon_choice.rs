use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const DEFAULTS_KEY: &str = "ACAppIcon";

pub const PREVIEW_PIXELS: isize = 112;

pub struct Variant {
    pub id: &'static str,
    pub name: &'static str,
    pub flat: bool,
    pub artwork: Option<&'static [u8]>,
}

macro_rules! art {
    ($name:literal) => {
        Some(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/app-icons/",
            $name,
            ".png"
        )) as &'static [u8])
    };
}

pub const DEFAULT_ARTWORK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/AppIcon.appiconset/icon_128x128_2x.png"
));

pub const VARIANTS: [Variant; 14] = [
    Variant {
        id: "default",
        name: "Default",
        flat: false,
        artwork: None,
    },
    Variant {
        id: "midnight",
        name: "Midnight",
        flat: false,
        artwork: art!("midnight"),
    },
    Variant {
        id: "daylight",
        name: "Daylight",
        flat: false,
        artwork: art!("daylight"),
    },
    Variant {
        id: "plum",
        name: "Plum",
        flat: false,
        artwork: art!("plum"),
    },
    Variant {
        id: "ocean",
        name: "Ocean",
        flat: false,
        artwork: art!("ocean"),
    },
    Variant {
        id: "mono",
        name: "Mono",
        flat: false,
        artwork: art!("mono"),
    },
    Variant {
        id: "noir",
        name: "Noir",
        flat: false,
        artwork: art!("noir"),
    },
    Variant {
        id: "default-flat",
        name: "Default",
        flat: true,
        artwork: art!("default-flat"),
    },
    Variant {
        id: "midnight-flat",
        name: "Midnight",
        flat: true,
        artwork: art!("midnight-flat"),
    },
    Variant {
        id: "daylight-flat",
        name: "Daylight",
        flat: true,
        artwork: art!("daylight-flat"),
    },
    Variant {
        id: "plum-flat",
        name: "Plum",
        flat: true,
        artwork: art!("plum-flat"),
    },
    Variant {
        id: "ocean-flat",
        name: "Ocean",
        flat: true,
        artwork: art!("ocean-flat"),
    },
    Variant {
        id: "mono-flat",
        name: "Mono",
        flat: true,
        artwork: art!("mono-flat"),
    },
    Variant {
        id: "noir-flat",
        name: "Noir",
        flat: true,
        artwork: art!("noir-flat"),
    },
];

pub fn known(id: &str) -> bool {
    VARIANTS.iter().any(|variant| variant.id == id)
}

pub fn checked(saved: Option<&str>) -> &'static str {
    saved
        .and_then(|id| VARIANTS.iter().find(|variant| variant.id == id))
        .map_or("default", |variant| variant.id)
}

fn previews() -> &'static Mutex<HashMap<&'static str, Arc<gpui::Image>>> {
    static PREVIEWS: OnceLock<Mutex<HashMap<&'static str, Arc<gpui::Image>>>> = OnceLock::new();
    PREVIEWS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn downscale_png(bytes: &[u8], pixels: u32) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::imageops::FilterType as ResizeFilter;
    use image::{ColorType, ImageEncoder};

    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?;
    let resized = if decoded.width() == pixels && decoded.height() == pixels {
        decoded.to_rgba8()
    } else {
        decoded
            .resize_exact(pixels, pixels, ResizeFilter::Triangle)
            .to_rgba8()
    };
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(resized.as_raw(), pixels, pixels, ColorType::Rgba8.into())
        .ok()?;
    Some(out)
}

pub fn preview(id: &str) -> Option<Arc<gpui::Image>> {
    let variant = VARIANTS.iter().find(|variant| variant.id == id)?;
    if let Ok(cache) = previews().lock()
        && let Some(found) = cache.get(variant.id)
    {
        return Some(Arc::clone(found));
    }
    let side = PREVIEW_PIXELS as u32;
    let bytes = match variant.artwork {
        Some(bytes) => downscale_png(bytes, side).unwrap_or_else(|| bytes.to_vec()),
        None => platform::bundle_icon_png()
            .or_else(|| downscale_png(DEFAULT_ARTWORK, side))
            .unwrap_or_else(|| DEFAULT_ARTWORK.to_vec()),
    };
    let image = Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes));
    if let Ok(mut cache) = previews().lock() {
        let entry = cache
            .entry(variant.id)
            .or_insert_with(|| Arc::clone(&image));
        return Some(Arc::clone(entry));
    }
    Some(image)
}

pub fn warm_previews() {
    let _ = preview("default");
    let carried = crate::counted::carried();
    let _ = std::thread::Builder::new()
        .name("ardia-icon-previews".into())
        .spawn(move || {
            let _counting = carried.enter();
            for variant in VARIANTS.iter().skip(1) {
                let _ = preview(variant.id);
            }
        });
}

pub const DEV_BUNDLE_ICON: &str = "AppIcon-Dev";

pub fn restyles_icons(theme: Option<&str>) -> bool {
    theme.is_some_and(|theme| theme.starts_with("Tinted") || theme.starts_with("Clear"))
}

pub fn shown_for(
    saved: &'static str,
    theme: Option<&str>,
    bundle_icon: Option<&str>,
) -> &'static str {
    if bundle_icon == Some(DEV_BUNDLE_ICON) || restyles_icons(theme) {
        "default"
    } else {
        saved
    }
}

const UNSET_SLOT: u32 = u32::MAX;
static CURRENT_STATE: AtomicU64 = AtomicU64::new(UNSET_SLOT as u64);

fn pack_current(epoch: u32, slot: u32) -> u64 {
    ((epoch as u64) << 32) | (slot as u64)
}

fn unpack_current(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

fn index_of(id: &str) -> Option<usize> {
    VARIANTS.iter().position(|variant| variant.id == id)
}

fn invalidate_state(state: &AtomicU64) {
    let mut cur = state.load(Ordering::Acquire);
    loop {
        let (epoch, _) = unpack_current(cur);
        let next = pack_current(epoch.wrapping_add(1), UNSET_SLOT);
        match state.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(observed) => cur = observed,
        }
    }
}

fn try_publish_state(state: &AtomicU64, epoch: u32, idx: u32) -> bool {
    state
        .compare_exchange(
            pack_current(epoch, UNSET_SLOT),
            pack_current(epoch, idx),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

pub(crate) fn invalidate_current_cache() {
    invalidate_state(&CURRENT_STATE);
}

fn load_current_index() -> usize {
    loop {
        let observed = CURRENT_STATE.load(Ordering::Acquire);
        let (epoch, slot) = unpack_current(observed);
        if (slot as usize) < VARIANTS.len() {
            return slot as usize;
        }
        let id = checked(platform::saved().as_deref());
        let idx = index_of(id).unwrap_or(0) as u32;
        if try_publish_state(&CURRENT_STATE, epoch, idx) {
            return idx as usize;
        }
    }
}

pub fn current() -> &'static str {
    let (_, slot) = unpack_current(CURRENT_STATE.load(Ordering::Acquire));
    let idx = if (slot as usize) < VARIANTS.len() {
        slot as usize
    } else {
        load_current_index()
    };
    VARIANTS[idx].id
}

pub fn shown() -> &'static str {
    shown_for(
        current(),
        platform::icon_theme().as_deref(),
        platform::bundle_icon_name().as_deref(),
    )
}

pub fn set(id: &str, apply: bool) {
    let Some(idx) = index_of(id) else {
        return;
    };
    let canonical = VARIANTS[idx].id;
    if !platform::save(canonical) {
        return;
    }
    invalidate_current_cache();
    let _ = load_current_index();
    if apply {
        platform::apply(shown(), true);
    }
    platform::announce(canonical);
}

pub fn restore() {
    platform::note_launch();
    platform::watch_icon_style();
    invalidate_current_cache();
    let _ = load_current_index();
    platform::apply(shown(), false);
    warm_previews();
}

pub fn restyle() {
    ardia_telemetry::counts::count("app_icon_restyles");
    platform::apply(shown(), false);
}

pub fn on_bundle() -> Option<&'static str> {
    platform::on_bundle(shown())
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use std::ffi::c_void;
    use std::sync::atomic::AtomicU64;

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyObject, Bool, NSObject};
    use objc2::{AnyThread, class, define_class, msg_send, sel};
    use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, NSString};

    use super::{DEFAULTS_KEY, PREVIEW_PIXELS, VARIANTS};
    use crate::bundle_icon::{BundleIconWriter, IconDisk, IconProbe, WRITTEN_KEY};

    fn defaults() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![class!(NSUserDefaults), standardUserDefaults] }
    }

    pub fn saved() -> Option<String> {
        let defaults = defaults()?;
        let key = NSString::from_str(DEFAULTS_KEY);
        let value: Option<Retained<NSString>> =
            unsafe { msg_send![&*defaults, stringForKey: &*key] };
        value.map(|value| value.to_string())
    }

    pub fn save(id: &str) -> bool {
        let Some(defaults) = defaults() else {
            return false;
        };
        let key = NSString::from_str(DEFAULTS_KEY);
        let value = NSString::from_str(id);
        let _: () = unsafe { msg_send![&*defaults, setObject: &*value, forKey: &*key] };
        true
    }

    fn app() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![class!(NSApplication), sharedApplication] }
    }

    fn main_bundle() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![class!(NSBundle), mainBundle] }
    }

    fn info_string(key: &str) -> Option<String> {
        let bundle = main_bundle()?;
        let key = NSString::from_str(key);
        let value: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*bundle, objectForInfoDictionaryKey: &*key] };
        let value = value?;
        let is_string: Bool = unsafe { msg_send![&*value, isKindOfClass: class!(NSString)] };
        is_string
            .as_bool()
            .then(|| unsafe { &*(Retained::as_ptr(&value) as *const NSString) }.to_string())
    }

    pub fn bundle_icon_name() -> Option<String> {
        info_string("CFBundleIconName")
    }

    pub fn icon_theme() -> Option<String> {
        let defaults = defaults()?;
        let key = NSString::from_str("AppleIconAppearanceTheme");
        let value: Option<Retained<NSString>> =
            unsafe { msg_send![&*defaults, stringForKey: &*key] };
        value.map(|value| value.to_string())
    }

    fn bundle_path() -> Option<PathBuf> {
        let bundle = main_bundle()?;
        let path: Option<Retained<NSString>> = unsafe { msg_send![&*bundle, bundlePath] };
        let path = PathBuf::from(path?.to_string());
        (path.extension().is_some_and(|ext| ext == "app")).then_some(path)
    }

    fn image_of(id: &str) -> Option<Retained<AnyObject>> {
        let bytes = VARIANTS
            .iter()
            .find(|variant| variant.id == id)
            .and_then(|variant| variant.artwork)?;
        let data = NSData::with_bytes(bytes);
        let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![class!(NSImage), alloc] };
        unsafe { msg_send![alloc, initWithData: &*data] }
    }

    fn resource_icon() -> Option<Retained<AnyObject>> {
        let bundle = main_bundle()?;
        if let Some(configured) = bundle_icon_name() {
            let name = NSString::from_str(&configured);
            let icon: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*bundle, imageForResource: &*name] };
            if icon.is_some() {
                return icon;
            }
        }
        let name = NSString::from_str("AppIcon");
        unsafe { msg_send![&*bundle, imageForResource: &*name] }
    }

    fn set_app_icon(image: Option<&AnyObject>) {
        let Some(app) = app() else {
            return;
        };
        let shown: *const AnyObject = image.map_or(std::ptr::null(), |image| image);
        let _: () = unsafe { msg_send![&*app, setApplicationIconImage: shown] };
    }

    struct BundleDisk {
        path: PathBuf,
        written_key: String,
        reregisters: bool,
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSRegisterURL(url: *const c_void, update: u8) -> i32;
    }

    fn reregister(path: &std::path::Path) -> bool {
        let url = objc2_foundation::NSURL::fileURLWithPath_isDirectory(
            &NSString::from_str(&path.to_string_lossy()),
            true,
        );
        let status = unsafe { LSRegisterURL(Retained::as_ptr(&url).cast(), 1) };
        if status != 0 {
            log::debug!("[app-icon] LaunchServices didn't take the helper's icon: {status}");
        }
        status == 0
    }

    static WORKSPACE_ICON_LOCK: Mutex<()> = Mutex::new(());

    impl IconDisk for BundleDisk {
        fn written(&self) -> Vec<(String, String)> {
            autoreleasepool(|_| {
                let Some(defaults) = defaults() else {
                    return Vec::new();
                };
                let key = NSString::from_str(&self.written_key);
                let list: Option<Retained<NSArray<AnyObject>>> =
                    unsafe { msg_send![&*defaults, arrayForKey: &*key] };
                let Some(list) = list else {
                    return Vec::new();
                };
                list.iter()
                    .filter_map(|pair| {
                        let is_array: Bool =
                            unsafe { msg_send![&*pair, isKindOfClass: class!(NSArray)] };
                        if !is_array.as_bool() {
                            return None;
                        }
                        let pair =
                            unsafe { &*(Retained::as_ptr(&pair) as *const NSArray<AnyObject>) };
                        let text = |at: usize| {
                            let item = pair.iter().nth(at)?;
                            let is_string: Bool =
                                unsafe { msg_send![&*item, isKindOfClass: class!(NSString)] };
                            is_string.as_bool().then(|| {
                                unsafe { &*(Retained::as_ptr(&item) as *const NSString) }
                                    .to_string()
                            })
                        };
                        (pair.len() == 2)
                            .then(|| Some((text(0)?, text(1)?)))
                            .flatten()
                    })
                    .collect()
            })
        }

        fn remember(&self, written: Vec<(String, String)>) {
            autoreleasepool(|_| {
                let Some(defaults) = defaults() else {
                    return;
                };
                let pairs: Vec<Retained<NSArray<NSString>>> = written
                    .iter()
                    .map(|(fp, id)| {
                        NSArray::from_retained_slice(&[
                            NSString::from_str(fp),
                            NSString::from_str(id),
                        ])
                    })
                    .collect();
                let list = NSArray::from_retained_slice(&pairs);
                let key = NSString::from_str(&self.written_key);
                let _: () = unsafe { msg_send![&*defaults, setObject: &*list, forKey: &*key] };
            });
        }

        fn fingerprint(&self) -> Option<String> {
            crate::bundle_icon::fingerprint(&self.path)
        }

        fn probe(&self) -> IconProbe {
            crate::bundle_icon::probe_icon(&self.path)
        }

        fn writable(&self) -> bool {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::CString::new(self.path.as_os_str().as_bytes())
                .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
        }

        fn set_icon(&self, id: Option<&str>) -> bool {
            let _serial = WORKSPACE_ICON_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            autoreleasepool(|_| {
                if crate::bundle_icon::has_custom_icon(&self.path)
                    && !crate::bundle_icon::has_regular_custom_icon(&self.path)
                {
                    return false;
                }
                let image = match id {
                    Some(id) => match image_of(id) {
                        Some(image) => Some(image),
                        None => return false,
                    },
                    None => None,
                };
                let workspace: Retained<AnyObject> =
                    unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
                let path = NSString::from_str(&self.path.to_string_lossy());
                let shown: *const AnyObject =
                    image.as_deref().map_or(std::ptr::null(), |image| image);
                let done: Bool = unsafe {
                    msg_send![&*workspace, setIcon: shown, forFile: &*path, options: 0usize]
                };
                if self.reregisters {
                    if done.as_bool() {
                        ardia_telemetry::counts::count("app_icon_alert_helper_writes");
                        if !reregister(&self.path) {
                            ardia_telemetry::counts::count(
                                "app_icon_alert_helper_refresh_failures",
                            );
                        }
                    } else {
                        ardia_telemetry::counts::count("app_icon_alert_helper_write_failures");
                    }
                }
                done.as_bool()
            })
        }
    }

    fn writer() -> Option<&'static Arc<BundleIconWriter>> {
        static WRITER: OnceLock<Option<Arc<BundleIconWriter>>> = OnceLock::new();
        WRITER
            .get_or_init(|| {
                bundle_path().map(|path| {
                    BundleIconWriter::new(Arc::new(BundleDisk {
                        path,
                        written_key: WRITTEN_KEY.to_owned(),
                        reregisters: false,
                    }))
                })
            })
            .as_ref()
    }

    fn helper_writers() -> &'static [Arc<BundleIconWriter>] {
        static WRITERS: OnceLock<Vec<Arc<BundleIconWriter>>> = OnceLock::new();
        WRITERS.get_or_init(|| {
            bundle_path()
                .map(|app| crate::bundle_icon::alert_helpers(&app))
                .unwrap_or_default()
                .into_iter()
                .map(|path| {
                    BundleIconWriter::new(Arc::new(BundleDisk {
                        written_key: crate::bundle_icon::helper_written_key(&path),
                        path,
                        reregisters: true,
                    }))
                })
                .collect()
        })
    }

    static LAUNCHED_WITH_CUSTOM_ICON: AtomicBool = AtomicBool::new(false);
    static APPLIED_CUSTOM_ICON: AtomicBool = AtomicBool::new(false);

    pub const ICON_THEME_KEY: &str = "AppleIconAppearanceTheme";

    pub static ICON_STYLE_CHANGES: AtomicU64 = AtomicU64::new(0);

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "ArdiaGpuiIconStyleWatcher"]
        pub struct IconStyleWatcher;

        impl IconStyleWatcher {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe(
                &self,
                key: Option<&NSString>,
                _object: Option<&AnyObject>,
                _change: Option<&AnyObject>,
                _context: *mut c_void,
            ) {
                if key.is_some_and(|key| key.to_string() == DEFAULTS_KEY) {
                    super::invalidate_current_cache();
                    return;
                }
                ICON_STYLE_CHANGES.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    let _: () = msg_send![
                        self,
                        performSelectorOnMainThread: sel!(ardiaIconStyleChanged),
                        withObject: None::<&AnyObject>,
                        waitUntilDone: false
                    ];
                }
            }

            #[unsafe(method(ardiaIconStyleChanged))]
            fn changed(&self) {
                super::restyle();
            }

            #[unsafe(method(ardiaDefaultsChanged:))]
            fn defaults_changed(&self, _note: Option<&AnyObject>) {
                super::invalidate_current_cache();
            }
        }
    );

    pub fn observe_icon_style(defaults: &AnyObject) -> Option<Retained<IconStyleWatcher>> {
        let watcher: Option<Retained<IconStyleWatcher>> =
            unsafe { msg_send![IconStyleWatcher::alloc(), init] };
        let watcher = watcher?;
        let key = NSString::from_str(ICON_THEME_KEY);
        let _: () = unsafe {
            msg_send![defaults, addObserver: &*watcher, forKeyPath: &*key, options: 0usize, context: std::ptr::null_mut::<c_void>()]
        };
        Some(watcher)
    }

    pub fn watch_icon_style() {
        static WATCHING: AtomicBool = AtomicBool::new(false);
        if WATCHING.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(defaults) = defaults() else {
            return;
        };
        if let Some(watcher) = observe_icon_style(&defaults) {
            let icon_key = NSString::from_str(DEFAULTS_KEY);
            let _: () = unsafe {
                msg_send![&*defaults, addObserver: &*watcher, forKeyPath: &*icon_key, options: 0usize, context: std::ptr::null_mut::<c_void>()]
            };
            let center: Option<Retained<AnyObject>> =
                unsafe { msg_send![class!(NSNotificationCenter), defaultCenter] };
            if let Some(center) = center {
                let name = NSString::from_str("NSUserDefaultsDidChangeNotification");
                let _: () = unsafe {
                    msg_send![
                        &*center,
                        addObserver: &*watcher,
                        selector: sel!(ardiaDefaultsChanged:),
                        name: &*name,
                        object: &*defaults
                    ]
                };
            }
            std::mem::forget(watcher);
        }
    }

    pub fn note_launch() {
        if let Some(path) = bundle_path() {
            LAUNCHED_WITH_CUSTOM_ICON.store(
                crate::bundle_icon::has_custom_icon(&path),
                Ordering::Relaxed,
            );
        }
    }

    pub(super) fn should_restore_default_icon(
        chosen: bool,
        launched_custom: bool,
        applied_custom: bool,
    ) -> bool {
        chosen || launched_custom || applied_custom
    }

    pub fn apply(id: &str, chosen: bool) {
        if id == "default" {
            let launched_custom = LAUNCHED_WITH_CUSTOM_ICON.load(Ordering::Relaxed);
            let applied_custom = APPLIED_CUSTOM_ICON.load(Ordering::Relaxed);
            if should_restore_default_icon(chosen, launched_custom, applied_custom) {
                let restored = launched_custom.then(resource_icon).flatten();
                set_app_icon(restored.as_deref());
                APPLIED_CUSTOM_ICON.store(false, Ordering::Relaxed);
            }
        } else {
            let image = image_of(id);
            set_app_icon(image.as_deref());
            APPLIED_CUSTOM_ICON.store(image.is_some(), Ordering::Relaxed);
        }
        if let Some(writer) = writer() {
            writer.sync(id, chosen);
        }
        for helper in helper_writers() {
            helper.sync(id, chosen);
        }
    }

    pub fn announce(id: &str) {
        let Some(bundle_id) = info_string("CFBundleIdentifier") else {
            return;
        };
        let center: Option<Retained<AnyObject>> =
            unsafe { msg_send![class!(NSDistributedNotificationCenter), defaultCenter] };
        let Some(center) = center else {
            return;
        };
        let name = NSString::from_str(&format!("{bundle_id}.AppIconChanged"));
        let key = NSString::from_str("icon");
        let value = NSString::from_str(id);
        let info: Retained<AnyObject> = unsafe {
            msg_send![class!(NSDictionary), dictionaryWithObject: &*value, forKey: &*key]
        };
        let _: () = unsafe {
            msg_send![&*center, postNotificationName: &*name, object: std::ptr::null::<AnyObject>(), userInfo: &*info, deliverImmediately: Bool::YES]
        };
    }

    pub fn on_bundle(shown: &str) -> Option<&'static str> {
        writer().map(|writer| writer.state_now(shown))
    }

    pub fn bundle_icon_png() -> Option<Vec<u8>> {
        autoreleasepool(|_| {
            let icon = resource_icon()?;
            rasterize(&icon, PREVIEW_PIXELS)
        })
    }

    #[cfg(test)]
    pub fn test_writer(path: PathBuf, written_key: String) -> Arc<BundleIconWriter> {
        BundleIconWriter::new(Arc::new(BundleDisk {
            path,
            written_key,
            reregisters: false,
        }))
    }

    fn rasterize(image: &AnyObject, pixels: isize) -> Option<Vec<u8>> {
        let space = NSString::from_str("NSDeviceRGBColorSpace");
        let allocated: *mut AnyObject = unsafe { msg_send![class!(NSBitmapImageRep), alloc] };
        let rep: *mut AnyObject = unsafe {
            msg_send![
                allocated,
                initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
                pixelsWide: pixels,
                pixelsHigh: pixels,
                bitsPerSample: 8isize,
                samplesPerPixel: 4isize,
                hasAlpha: Bool::YES,
                isPlanar: Bool::NO,
                colorSpaceName: &*space,
                bytesPerRow: 0isize,
                bitsPerPixel: 0isize
            ]
        };
        let rep = unsafe { Retained::from_raw(rep) }?;
        let context: Option<Retained<AnyObject>> = unsafe {
            msg_send![class!(NSGraphicsContext), graphicsContextWithBitmapImageRep: &*rep]
        };
        let context = context?;
        let side = pixels as f64;
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side));
        unsafe {
            let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
            let _: () = msg_send![class!(NSGraphicsContext), setCurrentContext: &*context];
            let _: () = msg_send![image, drawInRect: frame];
            let _: () = msg_send![&*context, flushGraphics];
            let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
        }
        let props: Retained<AnyObject> = unsafe { msg_send![class!(NSDictionary), dictionary] };
        let png: Option<Retained<NSData>> =
            unsafe { msg_send![&*rep, representationUsingType: 4usize, properties: &*props] };
        png.map(|png| png.to_vec())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn saved() -> Option<String> {
        None
    }

    pub fn save(_id: &str) -> bool {
        false
    }

    pub fn apply(_id: &str, _chosen: bool) {}

    pub fn note_launch() {}

    pub fn watch_icon_style() {}

    pub fn announce(_id: &str) {}

    pub fn icon_theme() -> Option<String> {
        None
    }

    pub fn bundle_icon_name() -> Option<String> {
        None
    }

    pub fn on_bundle(_shown: &str) -> Option<&'static str> {
        None
    }

    pub fn bundle_icon_png() -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_match_the_old_list_and_unknown_ids_fall_back() {
        let ids: Vec<&str> = VARIANTS.iter().map(|variant| variant.id).collect();
        assert_eq!(ids.len(), 14);
        assert_eq!(ids[0], "default");
        assert_eq!(VARIANTS.iter().filter(|variant| variant.flat).count(), 7);
        assert!(VARIANTS.iter().skip(1).all(|variant| {
            variant
                .artwork
                .is_some_and(|art| art.starts_with(b"\x89PNG"))
        }));
        assert_eq!(checked(Some("plum")), "plum");
        assert_eq!(checked(Some("nope")), "default");
        assert_eq!(checked(None), "default");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_change_to_the_icon_style_reaches_the_watcher() {
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use objc2_foundation::NSString;
        use std::sync::atomic::Ordering;
        let suite = NSString::from_str(&format!("dev.ardia.w130.iconstyle.{}", std::process::id()));
        let alloc: objc2::rc::Allocated<AnyObject> =
            unsafe { msg_send![class!(NSUserDefaults), alloc] };
        let defaults: Retained<AnyObject> = unsafe { msg_send![alloc, initWithSuiteName: &*suite] };
        let watcher = platform::observe_icon_style(&defaults).expect("a watcher");
        let before = platform::ICON_STYLE_CHANGES.load(Ordering::Relaxed);
        let key = NSString::from_str(platform::ICON_THEME_KEY);
        let tinted = NSString::from_str("TintedDark");
        let _: () = unsafe { msg_send![&*defaults, setObject: &*tinted, forKey: &*key] };
        let after = platform::ICON_STYLE_CHANGES.load(Ordering::Relaxed);
        let _: () = unsafe { msg_send![&*defaults, removeObserver: &*watcher, forKeyPath: &*key] };
        let _: () = unsafe { msg_send![&*defaults, removeObjectForKey: &*key] };
        let _: () = unsafe { msg_send![&*defaults, removePersistentDomainForName: &*suite] };
        assert!(
            after > before,
            "switching to Tinted reaches the watcher at once"
        );
    }

    #[test]
    fn tinted_clear_and_dev_builds_show_the_default_icon() {
        assert_eq!(shown_for("plum", None, None), "plum");
        assert_eq!(shown_for("plum", Some("TintedDark"), None), "default");
        assert_eq!(shown_for("plum", Some("ClearLight"), None), "default");
        assert_eq!(shown_for("plum", Some("RegularDark"), None), "plum");
        assert_eq!(shown_for("plum", None, Some(DEV_BUNDLE_ICON)), "default");
    }

    #[test]
    fn stale_publication_after_invalidation_is_rejected() {
        let state = AtomicU64::new(pack_current(0, UNSET_SLOT));
        let (stale_epoch, slot) = unpack_current(state.load(Ordering::Acquire));
        assert_eq!(stale_epoch, 0);
        assert_eq!(slot, UNSET_SLOT);

        invalidate_state(&state);
        assert!(!try_publish_state(&state, stale_epoch, 2));
        let (fresh_epoch, slot) = unpack_current(state.load(Ordering::Acquire));
        assert_eq!(fresh_epoch, 1);
        assert_eq!(slot, UNSET_SLOT);

        assert!(try_publish_state(&state, fresh_epoch, 3));
        assert_eq!(unpack_current(state.load(Ordering::Acquire)), (1, 3));
        assert!(!try_publish_state(&state, fresh_epoch, 4));
    }

    #[test]
    fn every_preview_is_a_downscaled_rgba8_png() {
        let side = PREVIEW_PIXELS as u32;
        for variant in &VARIANTS {
            let image = preview(variant.id).expect("every variant has a preview");
            assert!(image.bytes.starts_with(b"\x89PNG"));
            let decoded =
                image::load_from_memory_with_format(&image.bytes, image::ImageFormat::Png)
                    .expect("valid png");
            assert_eq!(decoded.width(), side, "preview width for {}", variant.id);
            assert_eq!(decoded.height(), side, "preview height for {}", variant.id);
            assert_eq!(decoded.color(), image::ColorType::Rgba8);
        }
        let default_img = preview("default").expect("default preview");
        let plum_img = preview("plum").expect("plum preview");
        let flat_img = preview("default-flat").expect("default-flat preview");
        assert_ne!(default_img.bytes, plum_img.bytes);
        assert_ne!(default_img.bytes, flat_img.bytes);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn restyle_reverts_custom_icon_applied_earlier_in_session() {
        assert!(!platform::should_restore_default_icon(false, false, false));
        assert!(platform::should_restore_default_icon(true, false, false));
        assert!(platform::should_restore_default_icon(false, true, false));
        assert!(platform::should_restore_default_icon(false, false, true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn concurrent_macos_bundle_icon_writes_serialize_without_crashing() {
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use objc2_foundation::NSString;

        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let keys: Vec<String> = (0..3)
            .map(|i| format!("ACAppIconWritten.TestConcurrent.{pid}.{i}"))
            .collect();
        let paths: Vec<std::path::PathBuf> = (0..3)
            .map(|i| {
                let p = dir.path().join(format!("Bundle{i}.app"));
                std::fs::create_dir_all(&p).unwrap();
                p
            })
            .collect();
        let writers: Vec<Arc<crate::bundle_icon::BundleIconWriter>> = paths
            .iter()
            .zip(keys.iter())
            .map(|(p, k)| platform::test_writer(p.clone(), k.clone()))
            .collect();

        let sequence = ["midnight", "daylight", "plum", "default", "ocean", "noir"];
        std::thread::scope(|scope| {
            for writer in &writers {
                scope.spawn(move || {
                    for id in sequence {
                        let ticket_writer = Arc::clone(writer);
                        ticket_writer.sync(id, true);
                    }
                });
            }
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if writers.iter().all(|w| w.state_now("noir") == "picked") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        for (writer, path) in writers.iter().zip(paths.iter()) {
            assert_eq!(writer.state_now("noir"), "picked");
            assert!(matches!(
                crate::bundle_icon::probe_icon(path),
                crate::bundle_icon::IconProbe::Valid(_)
            ));
        }

        let damaged = dir.path().join("Damaged.app");
        std::fs::create_dir_all(&damaged).unwrap();
        let icon_file = crate::bundle_icon::custom_icon_path(&damaged);
        std::fs::write(&icon_file, b"").unwrap();
        let mut rsrc = icon_file.into_os_string();
        rsrc.push("/..namedfork/rsrc");
        let mut empty_fork = vec![0u8; 286];
        empty_fork[0..4].copy_from_slice(&256u32.to_be_bytes());
        empty_fork[4..8].copy_from_slice(&256u32.to_be_bytes());
        empty_fork[12..16].copy_from_slice(&30u32.to_be_bytes());
        empty_fork[256 + 24..256 + 26].copy_from_slice(&28u16.to_be_bytes());
        empty_fork[256 + 26..256 + 28].copy_from_slice(&30u16.to_be_bytes());
        empty_fork[256 + 28..256 + 30].copy_from_slice(&(-1i16).to_be_bytes());
        std::fs::write(&rsrc, &empty_fork).unwrap();
        assert_eq!(
            crate::bundle_icon::probe_icon(&damaged),
            crate::bundle_icon::IconProbe::Damaged
        );

        let damaged_key = format!("ACAppIconWritten.TestDamaged.{pid}");
        let damaged_writer = platform::test_writer(damaged.clone(), damaged_key.clone());
        damaged_writer.sync("default", false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if crate::bundle_icon::probe_icon(&damaged) == crate::bundle_icon::IconProbe::None {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            crate::bundle_icon::probe_icon(&damaged),
            crate::bundle_icon::IconProbe::None
        );

        let defaults: Option<Retained<AnyObject>> =
            unsafe { msg_send![class!(NSUserDefaults), standardUserDefaults] };
        if let Some(defaults) = defaults {
            for key in keys.iter().chain(std::iter::once(&damaged_key)) {
                let k = NSString::from_str(key);
                let _: () = unsafe { msg_send![&*defaults, removeObjectForKey: &*k] };
            }
        }
    }
}
