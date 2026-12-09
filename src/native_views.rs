//! Native views as mod elements: macOS only, and off unless settings.json sets `native_views`.
//!
//! - `native_web(url, view?, profile?)`: a system web view on an http(s) page or a local file
//!   (`file:///…`, which may read the files beside it). With a `view` id the
//!   view keeps its identity when `url` changes (it navigates there), the `web.*` commands drive it,
//!   and its state is the shared value `native_web:<view>`. Its website data is the named profile's
//!   (`default` unless given; `temporary` keeps nothing), kept apart for each app home.
//! - `native_surface(name)`: the frames another process hands over for `name`, as IOSurfaces.
//!
//! Both are [`gpui::NativeView`]s: platform views GPUI composites beneath its own drawing, so popups
//! and anything painted later cover them, and they move, clip and hide with their element. Their
//! pixels never pass through GPUI's renderer.
//!
//! A view belongs to the mod copies that show it and is detached when the last of them closes.
//!
//! Handing frames over: the app registers a mach service and writes its name to
//! `<app home>/native-surface.service`. A renderer sends it one message a frame: `msgh_id` 1, one
//! port descriptor holding the IOSurface's mach port (`IOSurfaceCreateMachPort`), then the
//! element's name as 64 NUL-padded bytes. The newest frame for a name is shown; a frame for a name
//! no mod shows is dropped.

use gpui::AnyElement;
use herdr_shell::{
    ArgumentDescriptor, ArgumentSchema, COMPONENT_REGISTRY_API_VERSION, ComponentArgument, ComponentDescriptor,
    ComponentMaterializer, ComponentPayload, ComponentRegistry, ConstructorDescriptor, DEFAULT_COMPONENT_MODULE,
    FrozenComponentRegistry, MaterializeRequest,
};
use std::sync::Arc;

/// What one element shows.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Spec {
    Web(Web),
    Surface(String),
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Web {
    url: String,
    view: Option<String>,
    profile: String,
}

impl Web {
    /// What commands and the shared state call it: its view id, else its first page.
    fn id(&self) -> &str {
        self.view.as_deref().unwrap_or(&self.url)
    }
}

impl Spec {
    /// The view's identity: mod copies naming the same view (or page) or surface share one view.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn key(&self) -> String {
        match self {
            Spec::Web(web) => web_key(web.id()),
            Spec::Surface(name) => format!("surface:{name}"),
        }
    }
}

fn web_key(id: &str) -> String {
    format!("web:{id}")
}

/// The shared value a web view's state is published under.
pub fn state_key(id: &str) -> String {
    format!("native_web:{id}")
}

/// Whether a mod may create a native view here, and what to tell it when it may not.
fn admit(enabled: bool) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("native views are only supported on macOS".into());
    }
    if !enabled {
        return Err("native views are off: set \"native_views\": true in settings.json".into());
    }
    Ok(())
}

/// The person's choice. `herdr-app check` loads a mod before any settings are applied, so it reads
/// settings.json itself: a mod that uses these passes its check exactly when it would run.
fn enabled() -> bool {
    crate::settings::get().native_views || (crate::mods::checking() && crate::settings::load_person().is_ok_and(|person| person.native_views))
}

/// Pages over http(s), or a local file the mod names (`file:///` and an absolute path).
fn web_address(url: &str) -> Result<String, String> {
    if url.starts_with("https://") || url.starts_with("http://") || (url.starts_with("file:///") && url.len() > 8) {
        Ok(url.to_owned())
    } else {
        Err("native_web shows http(s) pages and file:/// files only".into())
    }
}

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// What a web view does with a navigation to a URL with this scheme.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Navigation {
    Allow,
    Cancel,
    System,
}

/// A file opens only when the mod asked for it (`asked`), as a jump within the file shown
/// (`same_page`), or by back, forward or reload (`kind` 2 or 3, WKNavigationType) to a file
/// the mod opened in this view before (`opened`). Pages never reach files by themselves.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn navigation(scheme: &str, kind: isize, asked: bool, opened: bool, same_page: bool) -> Navigation {
    match scheme {
        "http" | "https" | "about" | "data" | "blob" | "" => Navigation::Allow,
        "file" if asked || same_page || (opened && matches!(kind, 2 | 3)) => Navigation::Allow,
        "file" => Navigation::Cancel,
        _ => Navigation::System,
    }
}

/// A frame message carries the name in 64 bytes, NUL included.
fn surface_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name.len() > 63 || name.contains('\0') {
        Err("native_surface needs a name of 1 to 63 bytes".into())
    } else {
        Ok(name.to_owned())
    }
}

fn view_id(view: &str) -> Result<String, String> {
    if view.is_empty() || view.len() > 63 || view.chars().any(char::is_control) {
        Err("native_web needs a view id of 1 to 63 bytes".into())
    } else {
        Ok(view.to_owned())
    }
}

const TEMPORARY: &str = "temporary";

fn profile_name(profile: &str) -> Result<String, String> {
    let fits = !profile.is_empty() && profile.len() <= 63 && profile.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if fits { Ok(profile.to_owned()) } else { Err("native_web's profile is 1 to 63 letters, digits, - or _".into()) }
}

/// The website data store of a profile in this app home, as the UUID WebKit keeps it under.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn profile_uuid(home: &std::path::Path, profile: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::new().chain_update(home.as_os_str().as_encoded_bytes()).chain_update([0]).chain_update(profile).finalize();
    let mut bytes: [u8; 16] = digest[..16].try_into().expect("16 bytes");
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

const ZOOMS: [f64; 13] = [0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

/// The page zoom a step away from `current` (`by` 0: back to 1).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn next_zoom(current: f64, by: i64) -> f64 {
    if by == 0 {
        return 1.0;
    }
    let nearest = (0..ZOOMS.len()).min_by(|&a, &b| (ZOOMS[a] - current).abs().total_cmp(&(ZOOMS[b] - current).abs())).expect("zoom steps");
    ZOOMS[(nearest as i64 + by).clamp(0, ZOOMS.len() as i64 - 1) as usize]
}

/// Where a download goes: its name in `dir`, numbered when that is taken.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn download_path(dir: &std::path::Path, suggested: &str) -> std::path::PathBuf {
    let name = std::path::Path::new(suggested).file_name().and_then(|n| n.to_str()).filter(|n| !n.starts_with('.')).unwrap_or("download");
    let path = std::path::Path::new(name);
    let (stem, extension) = match (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str())) {
        (Some(stem), Some(extension)) => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    (0..)
        .map(|n| dir.join(if n == 0 { format!("{stem}{extension}") } else { format!("{stem} ({n}){extension}") }))
        .find(|candidate| !candidate.exists())
        .expect("a free name")
}

/// The last value a page was given or published. It can be asked from inside AppKit
/// callbacks, where a panic aborts the app, so it never panics: a value it can't reach
/// counts as unchanged.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Latest(std::cell::RefCell<serde_json::Value>);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Latest {
    fn new(value: serde_json::Value) -> Self {
        Self(std::cell::RefCell::new(value))
    }

    /// Keeps `value` and answers whether it differs from the last one.
    fn update(&self, value: serde_json::Value) -> bool {
        let Ok(mut last) = self.0.try_borrow_mut() else { return false };
        let changed = *last != value;
        if changed {
            *last = value;
        }
        changed
    }
}

/// What a `web.*` command asks of a view.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Action {
    Go(String),
    Back,
    Forward,
    Reload,
    Stop,
    Zoom(i64),
    Find { text: String, backwards: bool },
}

fn parse_command(name: &str, args: &serde_json::Value) -> Result<(String, Action), String> {
    let text = |key: &str| args.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
    let view = text("view").ok_or("a web command needs the view's id")?;
    let action = match name {
        "web.go" => Action::Go(web_address(&text("url").ok_or("web.go needs a url")?)?),
        "web.back" => Action::Back,
        "web.forward" => Action::Forward,
        "web.reload" => Action::Reload,
        "web.stop" => Action::Stop,
        "web.zoom" => Action::Zoom(args.get("by").map_or(Some(1), serde_json::Value::as_i64).ok_or("web.zoom's by is 1, -1 or 0")?.signum()),
        "web.find" => Action::Find { text: text("text").ok_or("web.find needs the text")?, backwards: args.get("backwards").and_then(serde_json::Value::as_bool).unwrap_or(false) },
        _ => return Err(format!("no web command {name}")),
    };
    Ok((view, action))
}

/// Runs a `web.*` command on the web view with that id.
pub fn command(name: &str, args: &serde_json::Value) -> Result<(), String> {
    let (view, action) = parse_command(name, args)?;
    #[cfg(target_os = "macos")]
    return mac::run(&web_key(&view), action);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (view, action);
        Err("native views are only supported on macOS".into())
    }
}

/// The elements mods import from the shell's component module. Declared on every platform, so
/// the typings are the same everywhere; creating one fails where it cannot work.
pub fn components() -> FrozenComponentRegistry {
    let text = |args: &[ComponentArgument]| match args.first() {
        Some(ComponentArgument::String(text)) => text.clone(),
        _ => String::new(),
    };
    let optional = |args: &[ComponentArgument], at: usize| match args.get(at) {
        Some(ComponentArgument::String(text)) => Some(text.clone()),
        Some(ComponentArgument::Optional(Some(inner))) => match &**inner {
            ComponentArgument::String(text) => Some(text.clone()),
            _ => None,
        },
        _ => None,
    };
    let mut registry = ComponentRegistry::new(COMPONENT_REGISTRY_API_VERSION, DEFAULT_COMPONENT_MODULE).expect("the component module is free");
    registry
        .register(
            ComponentDescriptor::new("NativeWeb", Arc::new(Native))
                .with_constructors(vec![ConstructorDescriptor::new(
                    "native_web",
                    vec![
                        ArgumentDescriptor::new("url", ArgumentSchema::String),
                        ArgumentDescriptor::new("view", ArgumentSchema::Optional(Box::new(ArgumentSchema::String))),
                        ArgumentDescriptor::new("profile", ArgumentSchema::Optional(Box::new(ArgumentSchema::String))),
                    ],
                    move |args| {
                        admit(enabled())?;
                        let url = web_address(&text(args))?;
                        let view = optional(args, 1).map(|view| view_id(&view)).transpose()?;
                        let profile = profile_name(&optional(args, 2).unwrap_or_else(|| "default".into()))?;
                        Ok(ComponentPayload::new(Spec::Web(Web { url, view, profile })))
                    },
                )])
                .with_documentation(
                    "An http(s) page, or a local file (`file:///…`, which may read the files in its folder), in a system web view, composited beneath Herdr's own drawing: popups cover it, and it takes its own pointer and keyboard input. With a `view` id it keeps its identity when `url` changes (it goes there), `web.go`/`web.back`/`web.forward`/`web.reload`/`web.stop`/`web.zoom`/`web.find` drive it, and `shared(\"native_web:<view>\")` is its {url, title, loading, progress, can_go_back, can_go_forward, zoom, icon} (`icon`: the site's icon as a PNG path for `image()`, or null; an http(s) page's comes over http(s), a file's from its own folder). `profile` names its website data (default `default`; `temporary` keeps none). Pages open in place of popup windows, other schemes go to the system, files open only when the mod asks for them, downloads go to ~/Downloads. macOS only; needs `native_views: true` in settings.json. Fills its parent unless sized.",
                ),
        )
        .expect("NativeWeb registers");
    registry
        .register(
            ComponentDescriptor::new("NativeSurface", Arc::new(Native))
                .with_constructors(vec![ConstructorDescriptor::new(
                    "native_surface",
                    vec![ArgumentDescriptor::new("name", ArgumentSchema::String)],
                    move |args| {
                        admit(enabled())?;
                        Ok(ComponentPayload::new(Spec::Surface(surface_name(&text(args))?)))
                    },
                )])
                .with_documentation(
                    "The frames another process hands over for `name` as IOSurfaces (see `native-surface.service` in the app's folder), shown without copying beneath Herdr's own drawing. It takes no input: put an element over it. macOS only; needs `native_views: true` in settings.json. Fills its parent unless sized.",
                ),
        )
        .expect("NativeSurface registers");
    registry.freeze().expect("the native catalog freezes")
}

struct Native;

impl ComponentMaterializer for Native {
    fn materialize(&self, request: MaterializeRequest<'_>) -> anyhow::Result<AnyElement> {
        #[cfg(target_os = "macos")]
        return mac::materialize(request);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = request;
            anyhow::bail!("native views are only supported on macOS")
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{Action, Spec};
    use gpui::{AnyElement, App, IntoElement as _, ParentElement as _, Refineable as _, Styled as _, div};
    use herdr_shell::MaterializeRequest;
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use std::{cell::{Cell, RefCell}, collections::HashMap, ffi::c_void, ptr::NonNull};

    #[link(name = "WebKit", kind = "framework")]
    unsafe extern "C" {}

    /// One platform view and how many mod copies show it.
    struct Slot {
        native: gpui::NativeView,
        view: Retained<AnyObject>,
        window: gpui::AnyWindowHandle,
        owners: usize,
        /// A frame has been shown on it (logged once, to tell a silent renderer from a wrong name).
        framed: Cell<bool>,
        web: Option<web::Page>,
    }

    thread_local! {
        static SLOTS: RefCell<HashMap<String, Slot>> = RefCell::new(HashMap::new());
    }

    pub(super) fn materialize(mut request: MaterializeRequest<'_>) -> anyhow::Result<AnyElement> {
        // The view asks for all of its parent. A bare block is only as tall as its content, which
        // would leave the view no height and never shown: fill the parent unless the mod sizes it.
        let mut wrapper = div().size_full();
        wrapper.style().refine(&request.take_style());
        // A check has no window to put a view in.
        if crate::mods::checking() {
            return Ok(wrapper.into_any_element());
        }
        let spec = request.payload().downcast_ref::<Spec>().ok_or_else(|| anyhow::anyhow!("not a native element"))?.clone();
        let key = spec.key();
        let effects = request.app_effects()?;
        let native = request.with_window_app(|window, cx| {
            let native = match (attached(&key, window), &spec) {
                (Some(native), Spec::Web(page)) => {
                    web::follow(&key, &page.url);
                    native
                }
                (Some(native), Spec::Surface(_)) => native,
                (None, Spec::Surface(_)) => {
                    frames::listen(cx);
                    attach(key.clone(), surface_view(), window, cx)?
                }
                (None, Spec::Web(page)) => {
                    let (view, delegate) = web::make(page)?;
                    let native = attach(key.clone(), view, window, cx)?;
                    web::adopt(&key, page, delegate);
                    web::publish(cx);
                    native
                }
            };
            // Each mod copy showing the view holds it, once; its hold ends when the copy closes.
            let held = key.clone();
            effects.replace(format!("native-view:{key}"), "", window, cx, move |_| {
                hold(&held);
                Box::new(move |_: &mut App| release(&held))
            })?;
            Ok(native)
        })?;
        Ok(wrapper.child(native).into_any_element())
    }

    /// The view already attached to this window under `key`.
    fn attached(key: &str, window: &gpui::Window) -> Option<gpui::NativeView> {
        SLOTS.with_borrow(|slots| slots.get(key).filter(|slot| slot.window == window.window_handle()).map(|slot| slot.native.clone()))
    }

    /// Puts `view` in the window, hidden until its element is painted.
    pub(super) fn attach(key: String, view: Retained<AnyObject>, window: &mut gpui::Window, cx: &mut App) -> anyhow::Result<gpui::NativeView> {
        let pointer = NonNull::new(Retained::as_ptr(&view) as *mut c_void).expect("a live view");
        // SAFETY: `view` is a live NSView in no view hierarchy; GPUI retains it and owns its place.
        let native = unsafe { gpui::NativeView::new(pointer, window, cx) }?;
        // Shown for the frame or two the view trails its element after a move or resize.
        native.set_background(crate::settings::color("background"), cx);
        SLOTS.with_borrow_mut(|slots| {
            let owners = slots.get(&key).map_or(0, |old| old.owners);
            tracing::debug!("native view attached: {key}");
            slots.insert(key, Slot { native: native.clone(), view, window: window.window_handle(), owners, framed: Cell::new(false), web: None });
        });
        Ok(native)
    }

    pub(super) fn hold(key: &str) {
        SLOTS.with_borrow_mut(|slots| {
            if let Some(slot) = slots.get_mut(key) {
                slot.owners += 1;
            }
        });
    }

    /// Ends one hold. Dropping the last one drops GPUI's handle, which takes the view out of the window.
    pub(super) fn release(key: &str) {
        SLOTS.with_borrow_mut(|slots| {
            let unheld = slots.get_mut(key).is_some_and(|slot| {
                slot.owners = slot.owners.saturating_sub(1);
                slot.owners == 0
            });
            if unheld {
                tracing::debug!("native view detached: {key}");
                if let Some(page) = slots.remove(key).and_then(|slot| slot.web) {
                    crate::page_icons::Icons::shared().forget(page.id());
                }
            }
        });
    }

    #[cfg(test)]
    pub(super) fn is_attached(key: &str) -> bool {
        SLOTS.with_borrow(|slots| slots.contains_key(key))
    }

    fn surface_view() -> Retained<AnyObject> {
        // SAFETY: plain AppKit calls on the main thread (render runs there).
        unsafe {
            let view: Retained<AnyObject> = msg_send![class!(NSView), new];
            let _: () = msg_send![&*view, setWantsLayer: true];
            view
        }
    }

    pub(super) fn run(key: &str, action: Action) -> Result<(), String> {
        let found = SLOTS.with(|slots| {
            let slots = slots.try_borrow().ok()?;
            let slot = slots.get(key)?;
            Some((slot.view.clone(), slot.web.as_ref()?.delegate()))
        });
        let (view, delegate) = found.ok_or_else(|| format!("no web view {}", key.trim_start_matches("web:")))?;
        web::act(&view, &delegate, action);
        Ok(())
    }

    /// The pages in web views: their website data, what the mod asked to show, the delegate that
    /// decides about popups, other schemes and downloads, and the state published for the mod.
    pub(super) mod web {
        use super::SLOTS;
        use crate::native_views::{Action, Latest, Navigation, TEMPORARY, Web, download_path, navigation, next_zoom, profile_uuid, state_key, without_fragment};
        use block2::DynBlock;
        use gpui::App;
        use objc2::{AnyThread, DefinedClass, class, define_class, msg_send, rc::Retained, runtime::{AnyObject, NSObject}};
        use objc2_foundation::NSString;
        use serde_json::{Value, json};
        use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, path::PathBuf, time::Duration};

        pub(in super::super) struct Page {
            id: String,
            requested: Latest,
            published: Latest,
            delegate: Retained<Delegate>,
        }

        impl Page {
            pub(in super::super) fn delegate(&self) -> Retained<Delegate> {
                self.delegate.clone()
            }

            pub(in super::super) fn id(&self) -> &str {
                &self.id
            }
        }

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Rect {
            x: f64,
            y: f64,
            width: f64,
            height: f64,
        }

        // SAFETY: the layout of CGRect: a CGPoint then a CGSize, each two CGFloats (f64 here).
        unsafe impl objc2::Encode for Rect {
            const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
                "CGRect",
                &[objc2::Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), objc2::Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])],
            );
        }

        pub(in super::super) struct DelegateState {
            id: String,
            downloads: RefCell<HashMap<usize, PathBuf>>,
            /// The file the mod asked for last, until its navigation starts.
            asked: RefCell<Option<String>>,
            /// Every file the mod opened in this view, which back, forward and reload may reach again.
            opened: RefCell<HashSet<String>>,
        }

        define_class!(
            // SAFETY: NSObject has no subclassing requirements and Delegate does not implement Drop.
            #[unsafe(super(NSObject))]
            #[ivars = DelegateState]
            pub(in super::super) struct Delegate;

            impl Delegate {
                #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
                fn navigation_action(&self, view: &AnyObject, action: &AnyObject, decide: &DynBlock<dyn Fn(isize)>) {
                    // SAFETY: a WKNavigationAction WebKit passed.
                    let download = unsafe { responds(action, objc2::sel!(shouldPerformDownload)) && msg_send![action, shouldPerformDownload] };
                    if download {
                        return decide.call((2,));
                    }
                    // SAFETY: as above; its request has a URL.
                    let url: *mut AnyObject = unsafe {
                        let request: *mut AnyObject = msg_send![action, request];
                        msg_send![request, URL]
                    };
                    // SAFETY: a live NSURL or nil.
                    let scheme = if url.is_null() { String::new() } else { text(unsafe { msg_send![url, scheme] }).unwrap_or_default().to_ascii_lowercase() };
                    let decision = if url.is_null() {
                        Navigation::Allow
                    } else if scheme == "file" {
                        // SAFETY: a live NSURL, the action's WKNavigationType, and the web view's own URL.
                        let (address, kind, shown): (String, isize, Option<String>) = unsafe {
                            let shown: *mut AnyObject = msg_send![view, URL];
                            let shown = if shown.is_null() { None } else { text(msg_send![shown, absoluteString]) };
                            let kind: isize = msg_send![action, navigationType];
                            (text(msg_send![url, absoluteString]).unwrap_or_default(), kind, shown)
                        };
                        let page = without_fragment(&address).to_owned();
                        let asked = self.ivars().asked.try_borrow_mut().is_ok_and(|mut asked| {
                            let matched = asked.as_deref() == Some(page.as_str());
                            if matched {
                                *asked = None;
                            }
                            matched
                        });
                        let opened = self.ivars().opened.try_borrow().is_ok_and(|opened| opened.contains(&page));
                        let same_page = address.contains('#') && shown.as_deref().map(without_fragment) == Some(page.as_str());
                        navigation(&scheme, kind, asked, opened, same_page)
                    } else {
                        navigation(&scheme, 0, false, false, false)
                    };
                    match decision {
                        Navigation::Allow => return decide.call((1,)),
                        Navigation::Cancel => {
                            tracing::debug!("native web {}: a file the mod did not ask for stays closed", self.ivars().id);
                            return decide.call((0,));
                        }
                        Navigation::System => {}
                    }
                    // SAFETY: a live NSURL; NSWorkspace opens it with the app that takes the scheme.
                    let _: bool = unsafe {
                        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
                        msg_send![workspace, openURL: url]
                    };
                    decide.call((0,));
                }

                #[unsafe(method(webView:didFinishNavigation:))]
                fn navigation_finished(&self, view: &AnyObject, _navigation: *mut AnyObject) {
                    find_icon(view, &self.ivars().id);
                }

                #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
                fn navigation_response(&self, _view: &AnyObject, response: &AnyObject, decide: &DynBlock<dyn Fn(isize)>) {
                    // SAFETY: a WKNavigationResponse WebKit passed.
                    let shown: bool = unsafe { msg_send![response, canShowMIMEType] };
                    decide.call((if shown { 1 } else { 2 },));
                }

                #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
                fn action_download(&self, _view: &AnyObject, _action: &AnyObject, download: &AnyObject) {
                    // SAFETY: a WKDownload; it keeps its delegate weakly, and the page keeps this one.
                    let _: () = unsafe { msg_send![download, setDelegate: self] };
                }

                #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
                fn response_download(&self, _view: &AnyObject, _response: &AnyObject, download: &AnyObject) {
                    // SAFETY: as above.
                    let _: () = unsafe { msg_send![download, setDelegate: self] };
                }

                #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
                fn destination(&self, download: &AnyObject, _response: &AnyObject, suggested: &NSString, decide: &DynBlock<dyn Fn(*mut AnyObject)>) {
                    let dir = downloads_dir();
                    let path = download_path(&dir, &suggested.to_string());
                    if std::fs::create_dir_all(&dir).is_err() {
                        return decide.call((std::ptr::null_mut(),));
                    }
                    let Ok(mut downloads) = self.ivars().downloads.try_borrow_mut() else {
                        return decide.call((std::ptr::null_mut(),));
                    };
                    downloads.insert(download as *const AnyObject as usize, path.clone());
                    drop(downloads);
                    let text = NSString::from_str(&path.to_string_lossy());
                    // SAFETY: a file URL for a path; WebKit writes the download there.
                    let url: *mut AnyObject = unsafe { msg_send![class!(NSURL), fileURLWithPath: &*text] };
                    decide.call((url,));
                }

                #[unsafe(method(downloadDidFinish:))]
                fn download_finished(&self, download: &AnyObject) {
                    if let Some(path) = self.ivars().downloads.try_borrow_mut().ok().and_then(|mut d| d.remove(&(download as *const AnyObject as usize))) {
                        toast("Downloaded", &path.display().to_string(), "info");
                    }
                }

                #[unsafe(method(download:didFailWithError:resumeData:))]
                fn download_failed(&self, download: &AnyObject, error: &AnyObject, _resume: *mut AnyObject) {
                    let path = self.ivars().downloads.try_borrow_mut().ok().and_then(|mut d| d.remove(&(download as *const AnyObject as usize)));
                    // SAFETY: an NSError WebKit passed.
                    let reason = text(unsafe { msg_send![error, localizedDescription] }).unwrap_or_default();
                    let name = path.map(|p| p.display().to_string()).unwrap_or_default();
                    toast("Download failed", &format!("{name} {reason}"), "error");
                }

                #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
                fn new_window(&self, view: &AnyObject, _configuration: &AnyObject, action: &AnyObject, _features: &AnyObject) -> *mut AnyObject {
                    // SAFETY: the web view and its action's request, from WebKit; nil asks for no new window.
                    unsafe {
                        let request: *mut AnyObject = msg_send![action, request];
                        let _: *mut AnyObject = msg_send![view, loadRequest: request];
                    }
                    tracing::debug!("native web {}: a new window opened in place", self.ivars().id);
                    std::ptr::null_mut()
                }
            }
        );

        impl Delegate {
            fn new(id: String) -> Retained<Self> {
                let this = Self::alloc().set_ivars(DelegateState {
                    id,
                    downloads: RefCell::new(HashMap::new()),
                    asked: RefCell::new(None),
                    opened: RefCell::new(HashSet::new()),
                });
                // SAFETY: NSObject's init is its designated initializer.
                unsafe { msg_send![super(this), init] }
            }
        }

        /// Lists the page's icon links from an isolated content world, where the page's own scripts
        /// can neither see nor change what runs, and hands them to the icon cache.
        fn find_icon(view: &AnyObject, id: &str) {
            let worlds = objc2::runtime::AnyClass::get(c"WKContentWorld");
            let Some(worlds) = worlds.filter(|_| responds(view, objc2::sel!(evaluateJavaScript:inFrame:inContentWorld:completionHandler:))) else { return };
            let id = id.to_owned();
            // SAFETY: the web view WebKit passed, retained for the reply.
            let shown: Retained<AnyObject> = unsafe { Retained::retain(view as *const AnyObject as *mut AnyObject) }.expect("a live view");
            let reply = block2::RcBlock::new(move |result: *mut AnyObject, _error: *mut AnyObject| {
                // SAFETY: WebKit's reply on the main thread: the script's value (a string) or nil, and the live view.
                let (links, page) = unsafe {
                    let string: bool = !result.is_null() && msg_send![result, isKindOfClass: class!(NSString)];
                    let links = if string { Some((*(result as *const NSString)).to_string()) } else { None };
                    let address: *mut AnyObject = msg_send![&*shown, URL];
                    (links, if address.is_null() { None } else { text(msg_send![address, absoluteString]) })
                };
                if let (Some(links), Some(page)) = (links, page) {
                    crate::page_icons::Icons::shared().found(&id, &page, &links);
                }
            });
            let script = NSString::from_str(crate::page_icons::SCRIPT);
            // SAFETY: plain WebKit calls on the main thread; a nil frame is the main frame.
            unsafe {
                let world: *mut AnyObject = msg_send![worlds, defaultClientWorld];
                let frame: *mut AnyObject = std::ptr::null_mut();
                let _: () = msg_send![view, evaluateJavaScript: &*script, inFrame: frame, inContentWorld: world, completionHandler: &*reply];
            }
        }

        fn responds(object: &AnyObject, selector: objc2::runtime::Sel) -> bool {
            // SAFETY: every NSObject answers respondsToSelector:.
            unsafe { msg_send![object, respondsToSelector: selector] }
        }

        fn text(value: Option<Retained<NSString>>) -> Option<String> {
            value.map(|s| s.to_string())
        }

        fn downloads_dir() -> PathBuf {
            std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Downloads")
        }

        fn toast(title: &str, body: &str, level: &str) {
            crate::mods::request(crate::mods::Request::OpenOverlay {
                id: crate::mods::new_overlay_id(),
                spec: json!({ "kind": "toast", "notification": { "title": title, "body": body, "level": level } }),
            });
        }

        fn url(address: &str) -> anyhow::Result<*mut AnyObject> {
            let text = NSString::from_str(address);
            // SAFETY: a plain Foundation call.
            let url: *mut AnyObject = unsafe { msg_send![class!(NSURL), URLWithString: &*text] };
            anyhow::ensure!(!url.is_null(), "not a URL: {address}");
            Ok(url)
        }

        /// A file URL loads with read access to its folder, so the files beside it (styles,
        /// scripts, images) load too; a request would reach the file alone.
        fn load(view: &AnyObject, delegate: &Delegate, address: &str) -> anyhow::Result<()> {
            let url = url(address)?;
            // SAFETY: plain Foundation and WebKit calls on the main thread with a live NSURL.
            unsafe {
                let file: bool = msg_send![url, isFileURL];
                if file {
                    let page = text(msg_send![url, absoluteString]).unwrap_or_default();
                    let page = without_fragment(&page).to_owned();
                    if let Ok(mut opened) = delegate.ivars().opened.try_borrow_mut() {
                        opened.insert(page.clone());
                    }
                    if let Ok(mut asked) = delegate.ivars().asked.try_borrow_mut() {
                        *asked = Some(page);
                    }
                    let folder: *mut AnyObject = msg_send![url, URLByDeletingLastPathComponent];
                    anyhow::ensure!(!folder.is_null(), "no folder for {address}");
                    let _: *mut AnyObject = msg_send![view, loadFileURL: url, allowingReadAccessToURL: folder];
                } else {
                    let request: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: url];
                    let _: *mut AnyObject = msg_send![view, loadRequest: request];
                }
            }
            Ok(())
        }

        /// The profile's website data store: persistent and apart for each app home, or kept in memory.
        fn store(profile: &str) -> Retained<AnyObject> {
            // SAFETY: plain WebKit calls on the main thread.
            unsafe {
                if profile == TEMPORARY {
                    return msg_send![class!(WKWebsiteDataStore), nonPersistentDataStore];
                }
                let profiles: bool = msg_send![class!(WKWebsiteDataStore), respondsToSelector: objc2::sel!(dataStoreForIdentifier:)];
                if profiles {
                    let uuid = NSString::from_str(&profile_uuid(&crate::mods::app_dir(), profile));
                    let blank: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSUUID), alloc];
                    let identifier: Option<Retained<AnyObject>> = msg_send![blank, initWithUUIDString: &*uuid];
                    if let Some(identifier) = identifier {
                        return msg_send![class!(WKWebsiteDataStore), dataStoreForIdentifier: &*identifier];
                    }
                }
                tracing::warn!("native web: profiles need macOS 14; {profile} uses the default store");
                msg_send![class!(WKWebsiteDataStore), defaultDataStore]
            }
        }

        pub(in super::super) fn make(page: &Web) -> anyhow::Result<(Retained<AnyObject>, Retained<Delegate>)> {
            let class = objc2::runtime::AnyClass::get(c"WKWebView").ok_or_else(|| anyhow::anyhow!("WebKit is not available"))?;
            url(&page.url)?;
            let delegate = Delegate::new(page.id().to_owned());
            // SAFETY: plain WebKit calls on the main thread; the view keeps its delegates weakly and
            // the page keeps the delegate.
            let view = unsafe {
                let configuration: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
                let _: () = msg_send![&*configuration, setWebsiteDataStore: &*store(&page.profile)];
                let frame = Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
                let blank: objc2::rc::Allocated<AnyObject> = msg_send![class, alloc];
                let view: Retained<AnyObject> = msg_send![blank, initWithFrame: frame, configuration: &*configuration];
                // Pinch zooms the page, as in Safari (off by default in a bare web view).
                let _: () = msg_send![&*view, setAllowsMagnification: true];
                let _: () = msg_send![&*view, setNavigationDelegate: &*delegate];
                let _: () = msg_send![&*view, setUIDelegate: &*delegate];
                view
            };
            load(&view, &delegate, &page.url)?;
            Ok((view, delegate))
        }

        // Everything here can run inside an AppKit callback (a key press that re-renders a
        // mod, a WebKit delegate), where a panic aborts the app: no borrow here may panic.
        pub(in super::super) fn adopt(key: &str, page: &Web, delegate: Retained<Delegate>) {
            SLOTS.with(|slots| {
                let Ok(mut slots) = slots.try_borrow_mut() else {
                    return tracing::warn!("native web {}: busy, its state is not published", page.id());
                };
                if let Some(slot) = slots.get_mut(key) {
                    slot.web = Some(Page { id: page.id().to_owned(), requested: Latest::new(json!(page.url)), published: Latest::new(Value::Null), delegate });
                }
            });
        }

        /// A mod that shows a view under its id at another `url` takes it there.
        pub(in super::super) fn follow(key: &str, address: &str) {
            let view = SLOTS.with(|slots| {
                let slots = slots.try_borrow().ok()?;
                let slot = slots.get(key)?;
                let page = slot.web.as_ref()?;
                page.requested.update(json!(address)).then(|| (slot.view.clone(), page.delegate()))
            });
            if let Some((view, delegate)) = view
                && let Err(error) = load(&view, &delegate, address)
            {
                tracing::warn!("native web: {error}");
            }
        }

        pub(in super::super) fn act(view: &AnyObject, delegate: &Delegate, action: Action) {
            // SAFETY: plain WebKit calls on the main thread on a live web view.
            unsafe {
                match action {
                    Action::Go(address) => {
                        if let Err(error) = load(view, delegate, &address) {
                            tracing::warn!("native web: {error}");
                        }
                    }
                    Action::Back => {
                        let _: *mut AnyObject = msg_send![view, goBack];
                    }
                    Action::Forward => {
                        let _: *mut AnyObject = msg_send![view, goForward];
                    }
                    Action::Reload => {
                        let _: *mut AnyObject = msg_send![view, reload];
                    }
                    Action::Stop => {
                        let _: () = msg_send![view, stopLoading];
                    }
                    Action::Zoom(by) => {
                        let current: f64 = msg_send![view, pageZoom];
                        let _: () = msg_send![view, setPageZoom: next_zoom(current, by)];
                    }
                    Action::Find { text, backwards } => {
                        let script = format!("window.find({}, false, {backwards}, true)", serde_json::to_string(&text).expect("a string"));
                        let script = NSString::from_str(&script);
                        let done: Option<&DynBlock<dyn Fn(*mut AnyObject, *mut AnyObject)>> = None;
                        let _: () = msg_send![view, evaluateJavaScript: &*script, completionHandler: done];
                    }
                }
            }
        }

        fn state(id: &str, view: &AnyObject) -> Value {
            // SAFETY: plain WebKit getters on the main thread.
            unsafe {
                let address: *mut AnyObject = msg_send![view, URL];
                let loading: bool = msg_send![view, isLoading];
                let progress: f64 = msg_send![view, estimatedProgress];
                let back: bool = msg_send![view, canGoBack];
                let forward: bool = msg_send![view, canGoForward];
                let zoom: f64 = msg_send![view, pageZoom];
                let address = if address.is_null() { None } else { text(msg_send![address, absoluteString]) };
                let icon = crate::page_icons::Icons::shared().icon(id, address.as_deref());
                json!({
                    "url": address,
                    "title": text(msg_send![view, title]),
                    "loading": loading,
                    "progress": (progress * 100.0).round() / 100.0,
                    "can_go_back": back,
                    "can_go_forward": forward,
                    "zoom": zoom,
                    "icon": icon,
                })
            }
        }

        thread_local! {
            static PUBLISHING: Cell<bool> = const { Cell::new(false) };
        }

        /// Publishes each web view's state while any is open, as it changes.
        pub(in super::super) fn publish(cx: &mut App) {
            if PUBLISHING.replace(true) {
                return;
            }
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    if !cx.update(|_| publish_changes()) {
                        PUBLISHING.set(false);
                        return;
                    }
                }
            })
            .detach();
        }

        /// Whether any web view is still open (or the slots were busy, to look again).
        fn publish_changes() -> bool {
            let Some(pages) = SLOTS.with(|slots| {
                let slots = slots.try_borrow().ok()?;
                Some(slots.iter().filter_map(|(key, slot)| Some((key.clone(), slot.web.as_ref()?.id.clone(), slot.view.clone()))).collect::<Vec<_>>())
            }) else {
                return true;
            };
            let states: Vec<_> = pages.iter().map(|(key, id, view)| (key.clone(), state(id, view))).collect();
            let changes: Vec<_> = SLOTS.with(|slots| {
                let Ok(slots) = slots.try_borrow() else { return Vec::new() };
                states
                    .into_iter()
                    .filter_map(|(key, now)| {
                        let page = slots.get(&key)?.web.as_ref()?;
                        page.published.update(now.clone()).then(|| (state_key(&page.id), now))
                    })
                    .collect()
            });
            for (key, value) in changes {
                crate::mods::set_shared(key, value);
            }
            !pages.is_empty()
        }

    }

    /// Frames for `native_surface`, handed over as mach ports (see the module's header).
    pub(super) mod frames {
        use super::{SLOTS, Spec};
        use gpui::App;
        use objc2::{class, msg_send, runtime::AnyObject};
        use std::{cell::Cell, collections::HashMap, ffi::{CStr, CString, c_char, c_void}};

        const MACH_RCV_MSG: i32 = 0x2;
        const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
        const MACH_MSG_PORT_DESCRIPTOR: u32 = 0;
        /// The one message this service takes.
        pub(in super::super) const FRAME: i32 = 1;

        /// `mach_msg_header_t`.
        #[repr(C)]
        #[allow(dead_code)]
        pub(in super::super) struct Header {
            pub bits: u32,
            pub size: u32,
            pub remote_port: u32,
            pub local_port: u32,
            pub voucher_port: u32,
            pub id: i32,
        }

        /// A frame message as it arrives: header, one port descriptor, the name, then room for
        /// the trailer the kernel appends.
        #[repr(C)]
        #[allow(dead_code)]
        pub(in super::super) struct Message {
            pub header: Header,
            pub descriptors: u32,
            pub port: u32,
            pub pad: u32,
            /// Padding (16 bits), then the port right's disposition (8) and the descriptor's type (8).
            pub port_kind: u32,
            pub name: [u8; 64],
            pub trailer: [u8; 32],
        }

        impl Message {
            /// What a sender fills in: everything before the trailer.
            pub(in super::super) const SENT: u32 = std::mem::offset_of!(Message, trailer) as u32;

            pub(in super::super) fn empty() -> Self {
                // SAFETY: every field is an integer or a byte array, for which zero is a value.
                unsafe { std::mem::zeroed() }
            }
        }

        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceLookupFromMachPort(port: u32) -> *mut c_void;
        }

        unsafe extern "C" {
            static bootstrap_port: u32;
            static mach_task_self_: u32;
            fn bootstrap_check_in(bootstrap: u32, name: *const c_char, port: *mut u32) -> i32;
            pub(in super::super) fn mach_msg(message: *mut Header, option: i32, send_size: u32, receive_size: u32, receive_port: u32, timeout: u32, notify: u32) -> i32;
            fn mach_msg_destroy(message: *mut Header);
            fn mach_port_deallocate(task: u32, port: u32) -> i32;
            pub(in super::super) fn CFRelease(object: *const c_void);
        }

        /// A named frame and its IOSurface, which the receiver owns one reference to.
        pub(in super::super) struct Frame {
            pub name: String,
            pub surface: *mut c_void,
        }
        // SAFETY: an IOSurface may be used and released from any thread.
        unsafe impl Send for Frame {}

        thread_local! {
            static LISTENING: Cell<bool> = const { Cell::new(false) };
        }

        /// Starts taking frames, once, when the first `native_surface` is shown.
        pub(super) fn listen(cx: &mut App) {
            if LISTENING.replace(true) {
                return;
            }
            let name = format!("dev.herdr.app.native-surface.{}", std::process::id());
            let Some(port) = register(&name) else {
                tracing::warn!("native surfaces: cannot register the mach service {name}");
                return;
            };
            if let Err(error) = std::fs::write(crate::mods::app_dir().join("native-surface.service"), &name) {
                tracing::warn!("native surfaces: cannot write the service's name: {error}");
            }
            let (tx, rx) = async_channel::unbounded();
            std::thread::spawn(move || receive(port, tx));
            cx.spawn(async move |_| {
                while let Ok(first) = rx.recv().await {
                    // A renderer can outrun the window: only the newest frame for a name is shown.
                    let mut newest: HashMap<String, Frame> = HashMap::new();
                    for frame in std::iter::once(first).chain(std::iter::from_fn(|| rx.try_recv().ok())) {
                        if let Some(older) = newest.insert(frame.name.clone(), frame) {
                            // SAFETY: this frame's own reference; nothing else holds the pointer.
                            unsafe { CFRelease(older.surface) };
                        }
                    }
                    newest.into_values().for_each(show);
                }
            })
            .detach();
        }

        /// A receive right other processes of this user find under `name`.
        pub(in super::super) fn register(name: &str) -> Option<u32> {
            let name = CString::new(name).ok()?;
            let mut port = 0;
            // SAFETY: a NUL-terminated name and room for the port; any process may register a name.
            (unsafe { bootstrap_check_in(bootstrap_port, name.as_ptr(), &mut port) } == 0).then_some(port)
        }

        /// Reads messages for as long as the port lives, passing on the frames among them.
        pub(in super::super) fn receive(port: u32, frames: async_channel::Sender<Frame>) {
            loop {
                let mut message = Message::empty();
                // SAFETY: the buffer is as large as the size given.
                if unsafe { mach_msg(&mut message.header, MACH_RCV_MSG, 0, size_of::<Message>() as u32, port, 0, 0) } != 0 {
                    return;
                }
                let Some((name, surface_port)) = parse(&message) else {
                    // SAFETY: a received message; this gives up whatever rights it carried.
                    unsafe { mach_msg_destroy(&mut message.header) };
                    continue;
                };
                // SAFETY: the message gave this task the port right, which is spent here.
                let surface = unsafe {
                    let surface = IOSurfaceLookupFromMachPort(surface_port);
                    mach_port_deallocate(mach_task_self_, surface_port);
                    surface
                };
                if !surface.is_null() && frames.send_blocking(Frame { name, surface }).is_err() {
                    return;
                }
            }
        }

        /// The name and port of a well-formed frame message.
        pub(in super::super) fn parse(message: &Message) -> Option<(String, u32)> {
            let complex = message.header.bits & MACH_MSGH_BITS_COMPLEX != 0;
            let is_port = message.port_kind >> 24 == MACH_MSG_PORT_DESCRIPTOR;
            if message.header.id != FRAME || !complex || message.descriptors != 1 || !is_port || message.header.size < Message::SENT {
                return None;
            }
            let name = CStr::from_bytes_until_nul(&message.name).ok()?.to_str().ok()?;
            (!name.is_empty()).then(|| (name.to_owned(), message.port))
        }

        /// Puts a frame on its view's layer, which the window server then shows as it is.
        fn show(frame: Frame) {
            SLOTS.with_borrow(|slots| {
                let Some(slot) = slots.get(&Spec::Surface(frame.name.clone()).key()) else { return };
                if !slot.framed.replace(true) {
                    tracing::debug!("native surface {}: first frame", frame.name);
                }
                // SAFETY: main thread; the layer is the view's own, and an IOSurface is layer contents.
                unsafe {
                    let layer: *mut AnyObject = msg_send![&*slot.view, layer];
                    if !layer.is_null() {
                        let _: () = msg_send![class!(CATransaction), begin];
                        let _: () = msg_send![class!(CATransaction), setDisableActions: true];
                        let _: () = msg_send![layer, setContents: frame.surface as *mut AnyObject];
                        let _: () = msg_send![class!(CATransaction), commit];
                    }
                }
            });
            // SAFETY: this frame's own reference; the layer keeps one of its own.
            unsafe { CFRelease(frame.surface) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_declares_both_elements() {
        let types = herdr_shell::type_declarations(&components());
        assert!(types.contains("native_web"), "native_web is missing from the typings");
        assert!(types.contains("native_surface"), "native_surface is missing from the typings");
    }

    #[test]
    fn elements_are_refused_where_they_cannot_work_and_until_enabled() {
        if cfg!(target_os = "macos") {
            assert_eq!(admit(true), Ok(()));
            assert!(admit(false).unwrap_err().contains("native_views"));
        } else {
            for enabled in [false, true] {
                assert!(admit(enabled).unwrap_err().contains("macOS"));
            }
        }
        // Off unless the person turns it on.
        assert!(!crate::settings::Person::default().native_views);
    }

    #[test]
    fn a_web_view_takes_pages_and_a_surface_takes_a_short_name() {
        assert!(web_address("https://example.com/a").is_ok());
        assert!(web_address("file:///Users/me/plan.html").is_ok());
        for refused in ["file://host/plan.html", "file:///", "file:plan.html", "/Users/me/plan.html", "javascript:alert(1)", "example.com", ""] {
            assert!(web_address(refused).is_err(), "{refused:?} was taken");
        }
        assert!(surface_name("cad:dock").is_ok());
        assert!(surface_name("").is_err());
        assert!(surface_name(&"n".repeat(64)).is_err());
    }

    #[test]
    fn a_page_reaches_a_file_only_when_the_mod_asked_for_it() {
        assert_eq!(navigation("https", 0, false, false, false), Navigation::Allow);
        assert_eq!(navigation("mailto", 0, false, false, false), Navigation::System);
        assert_eq!(navigation("file", -1, true, true, false), Navigation::Allow, "the mod's own load");
        assert_eq!(navigation("file", 0, false, false, false), Navigation::Cancel, "a link from a page");
        assert_eq!(navigation("file", -1, false, true, false), Navigation::Cancel, "a script going back to an opened file");
        assert_eq!(navigation("file", 0, false, true, true), Navigation::Allow, "a jump within the file");
        assert_eq!(navigation("file", 2, false, true, false), Navigation::Allow, "back to an opened file");
        assert_eq!(navigation("file", 3, false, true, false), Navigation::Allow, "reload");
        assert_eq!(navigation("file", 2, false, false, false), Navigation::Cancel, "back to a file it never opened");
        assert_eq!(without_fragment("file:///a/b.html#top"), "file:///a/b.html");
        assert_eq!(parse_command("web.go", &serde_json::json!({"view": "t3", "url": "file:///a/b.html"})), Ok(("t3".into(), Action::Go("file:///a/b.html".into()))));
    }

    #[test]
    fn a_web_view_is_known_by_its_view_id_else_its_first_page() {
        let page = |view: Option<&str>| Spec::Web(Web { url: "https://a.test/".into(), view: view.map(str::to_owned), profile: "default".into() });
        assert_eq!(page(Some("t3")).key(), "web:t3");
        assert_eq!(page(None).key(), "web:https://a.test/");
        assert_eq!(state_key("t3"), "native_web:t3");
        assert!(view_id("t3").is_ok());
        assert!(view_id("").is_err());
        assert!(view_id("a\nb").is_err());
        assert!(view_id(&"v".repeat(64)).is_err());
    }

    #[test]
    fn profiles_are_plain_names_kept_apart_for_each_app_home() {
        assert!(profile_name("work").is_ok());
        assert!(profile_name(TEMPORARY).is_ok());
        for refused in ["", "../x", "a b", &"p".repeat(64)] {
            assert!(profile_name(refused).is_err(), "{refused:?} was taken");
        }
        let home = std::path::Path::new("/tmp/home-a");
        let work = profile_uuid(home, "work");
        assert_eq!(work, profile_uuid(home, "work"), "the same profile keeps its store");
        assert_ne!(work, profile_uuid(home, "personal"));
        assert_ne!(work, profile_uuid(std::path::Path::new("/tmp/home-b"), "work"));
        let groups: Vec<usize> = work.split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12]);
        assert_eq!(&work[14..15], "5");
        assert!("89AB".contains(&work[19..20]));
    }

    #[test]
    fn a_page_goes_to_a_new_address_once_and_never_panics_when_busy() {
        use serde_json::json;
        let requested = Latest::new(json!("https://a.test/"));
        assert!(!requested.update(json!("https://a.test/")), "the same address stays");
        assert!(requested.update(json!("https://www.google.com/search?q=rust%20lifetimes")));
        assert!(!requested.update(json!("https://www.google.com/search?q=rust%20lifetimes")));
        let held = requested.0.borrow();
        assert!(!requested.update(json!("https://b.test/")), "busy: unchanged, no panic");
        drop(held);
        assert!(requested.update(json!("https://b.test/")));
    }

    #[test]
    fn zoom_steps_through_the_usual_levels() {
        assert_eq!(next_zoom(1.0, 1), 1.1);
        assert_eq!(next_zoom(1.0, -1), 0.9);
        assert_eq!(next_zoom(1.3, 1), 1.5);
        assert_eq!(next_zoom(3.0, 1), 3.0);
        assert_eq!(next_zoom(0.5, -1), 0.5);
        assert_eq!(next_zoom(2.0, 0), 1.0);
    }

    #[test]
    fn a_download_takes_a_free_name_in_its_folder() {
        let dir = std::env::temp_dir().join(format!("herdr-downloads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(download_path(&dir, "report.pdf"), dir.join("report.pdf"));
        std::fs::write(dir.join("report.pdf"), "").unwrap();
        assert_eq!(download_path(&dir, "report.pdf"), dir.join("report (1).pdf"));
        assert_eq!(download_path(&dir, "../../etc/passwd"), dir.join("passwd"));
        assert_eq!(download_path(&dir, ".hidden"), dir.join("download"));
        assert_eq!(download_path(&dir, ""), dir.join("download"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn web_commands_name_a_view_and_what_to_do() {
        use serde_json::json;
        let parse = |name: &str, args: serde_json::Value| parse_command(name, &args);
        assert_eq!(parse("web.back", json!({"view": "t3"})), Ok(("t3".into(), Action::Back)));
        assert_eq!(parse("web.go", json!({"view": "t3", "url": "https://b.test/"})), Ok(("t3".into(), Action::Go("https://b.test/".into()))));
        assert!(parse("web.go", json!({"view": "t3", "url": "javascript:alert(1)"})).is_err());
        assert_eq!(parse("web.zoom", json!({"view": "t3"})), Ok(("t3".into(), Action::Zoom(1))));
        assert_eq!(parse("web.zoom", json!({"view": "t3", "by": -3})), Ok(("t3".into(), Action::Zoom(-1))));
        assert_eq!(parse("web.zoom", json!({"view": "t3", "by": 0})), Ok(("t3".into(), Action::Zoom(0))));
        assert_eq!(
            parse("web.find", json!({"view": "t3", "text": "row 5", "backwards": true})),
            Ok(("t3".into(), Action::Find { text: "row 5".into(), backwards: true }))
        );
        assert!(parse("web.back", json!({})).is_err(), "no view");
        assert!(parse("web.find", json!({"view": "t3"})).is_err(), "no text");
        assert!(parse("web.fly", json!({"view": "t3"})).is_err());
        for name in ["web.go", "web.back", "web.forward", "web.reload", "web.stop", "web.zoom", "web.find"] {
            assert!(crate::commands::find(name).is_some(), "{name} is not a command");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_command_for_a_view_nobody_shows_says_so() {
        assert_eq!(command("web.reload", &serde_json::json!({"view": "nowhere"})), Err("no web view nowhere".into()));
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_view_is_detached_when_the_last_mod_copy_showing_it_closes(cx: &mut gpui::TestAppContext) {
        use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};

        let context = cx.add_empty_window();
        context.update(|window, cx| {
            // Any object stands in for the view: the test window never touches it.
            // SAFETY: a plain allocation.
            let view: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
            mac::attach("surface:test".into(), view, window, cx).unwrap();
        });
        mac::hold("surface:test");
        mac::hold("surface:test");
        mac::release("surface:test");
        assert!(mac::is_attached("surface:test"), "one mod copy still shows it");
        mac::release("surface:test");
        assert!(!mac::is_attached("surface:test"), "nothing shows it any more");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_well_formed_frame_message_is_read() {
        use mac::frames::{FRAME, Message, parse};

        let mut message = Message::empty();
        message.header.bits = 0x8000_0000;
        message.header.size = Message::SENT;
        message.header.id = FRAME;
        message.descriptors = 1;
        message.port = 7;
        message.name[..8].copy_from_slice(b"cad:dock");
        assert_eq!(parse(&message), Some(("cad:dock".to_owned(), 7)));

        message.header.id = 2;
        assert_eq!(parse(&message), None, "another message id");
        message.header.id = FRAME;
        message.header.bits = 0;
        assert_eq!(parse(&message), None, "no port descriptor");
        message.header.bits = 0x8000_0000;
        message.name = [b'n'; 64];
        assert_eq!(parse(&message), None, "a name with no end");
        message.name = [0; 64];
        assert_eq!(parse(&message), None, "no name");
    }

    /// The whole handoff inside one process: an IOSurface goes out as a mach port and comes back
    /// as the frame the app would show.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_surface_handed_over_as_a_mach_port_arrives_with_its_name() {
        use mac::frames::{CFRelease, FRAME, Message, mach_msg, receive, register};
        use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
        use std::ffi::c_void;

        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceCreate(properties: *const c_void) -> *mut c_void;
            fn IOSurfaceCreateMachPort(surface: *mut c_void) -> u32;
        }
        const MACH_SEND_MSG: i32 = 0x1;
        const MACH_MSG_TYPE_MOVE_SEND: u32 = 17;
        const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;

        let port = register(&format!("dev.herdr.app.native-surface.test.{}", std::process::id())).expect("a mach service");
        let (tx, rx) = async_channel::unbounded();
        std::thread::spawn(move || receive(port, tx));

        // SAFETY: plain Foundation and IOSurface calls with valid arguments.
        let surface = unsafe {
            let properties: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
            for key in ["IOSurfaceWidth", "IOSurfaceHeight", "IOSurfaceBytesPerElement"] {
                let four: *mut AnyObject = msg_send![class!(NSNumber), numberWithInt: 4i32];
                let _: () = msg_send![&*properties, setObject: four, forKey: &*objc2_foundation::NSString::from_str(key)];
            }
            IOSurfaceCreate(Retained::as_ptr(&properties).cast())
        };
        assert!(!surface.is_null(), "no IOSurface");

        let mut message = Message::empty();
        message.header.bits = 0x8000_0000 | MACH_MSG_TYPE_MAKE_SEND;
        message.header.size = Message::SENT;
        message.header.remote_port = port;
        message.header.id = FRAME;
        message.descriptors = 1;
        // SAFETY: a live surface; the send right moves into the message.
        message.port = unsafe { IOSurfaceCreateMachPort(surface) };
        message.port_kind = MACH_MSG_TYPE_MOVE_SEND << 16;
        message.name[..4].copy_from_slice(b"test");
        // SAFETY: a complete message of the size given.
        assert_eq!(unsafe { mach_msg(&mut message.header, MACH_SEND_MSG, Message::SENT, 0, 0, 0, 0) }, 0, "the message was not sent");

        let frame = rx.recv_blocking().expect("a frame");
        assert_eq!(frame.name, "test");
        assert!(!frame.surface.is_null());
        // SAFETY: the frame's reference and the one `IOSurfaceCreate` returned.
        unsafe {
            CFRelease(frame.surface);
            CFRelease(surface);
        }
    }
}
