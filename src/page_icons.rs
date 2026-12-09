//! Site icons for web views: `icon` in `native_web:<view>`, a PNG under `<app home>/cache/page-icons/`
//! at the app-root-relative path mods hand to `image()`.
//!
//! After a page loads, a script in an isolated content world lists the page's `<link rel=icon>`s
//! ([`candidates`] picks from them). An http(s) page's icon comes over http(s) only (curl, no
//! cookies, redirects only to http(s), never down to http from https), falling back to
//! `/favicon.ico`; a file's icon is a file in its own folder, never fetched. Only pages open in a
//! view ask. Icons are kept per site (the host, or a file's folder), refreshed when the page names
//! another icon or after a week, and the folder is bounded: the oldest go first, never one an
//! open view shows.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    io::Read as _,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

pub const DIR: &str = "cache/page-icons";
const MAX_FETCH: u64 = 256 * 1024;
const MAX_FILES: usize = 1000;
const MAX_TOTAL: u64 = 8 * 1024 * 1024;
const MAX_SOURCE_SIDE: u32 = 1024;
const SIDE: u32 = 64;
const FRESH: Duration = Duration::from_secs(7 * 24 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
const MAX_TRIES: usize = 4;

/// What the page script reports of one `<link>`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Link {
    pub href: String,
    #[serde(default)]
    pub rel: String,
    #[serde(default)]
    pub sizes: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

/// Runs in the page's isolated client world: it sees the DOM, the page's scripts never see it.
pub const SCRIPT: &str = "JSON.stringify(Array.from(document.querySelectorAll('link[rel][href]'))\
.filter(l => /(^|\\s)(icon|apple-touch-icon|apple-touch-icon-precomposed)(\\s|$)/i.test(l.rel)).slice(0, 20)\
.map(l => ({ href: l.href, rel: l.rel, sizes: l.getAttribute('sizes') || '', type: l.type || '' })))";

fn scheme(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    (!scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))).then_some(scheme)
}

fn is_web(url: &str) -> bool {
    scheme(url).is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
}

fn is_file(url: &str) -> bool {
    url.len() > 8 && url[..8].eq_ignore_ascii_case("file:///")
}

fn bare(url: &str) -> &str {
    url.split(['#', '?']).next().unwrap_or(url)
}

/// `scheme://host[:port]` of an http(s) address, lowercased, without userinfo.
fn origin(url: &str) -> Option<String> {
    if !is_web(url) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    (!host.is_empty()).then(|| format!("{}://{}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

fn folder(file_url: &str) -> Option<&str> {
    let page = bare(file_url);
    if !is_file(page) {
        return None;
    }
    Some(&page[..=page.rfind('/')?])
}

fn short_hash(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes).iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// Whose icon a page shows: its site (host, and port when given), or for a file its folder.
pub fn key(page: &str) -> Option<String> {
    if let Some(origin) = origin(page) {
        let host = origin.split_once("://")?.1;
        let name: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).take(80).collect();
        return Some(name);
    }
    folder(page).map(|folder| format!("file-{}", short_hash(folder.as_bytes())))
}

fn size(link: &Link) -> u32 {
    let declared = link.sizes.split_whitespace().filter_map(|s| s.to_ascii_lowercase().split_once('x').and_then(|(w, _)| w.parse::<u32>().ok())).max();
    declared.unwrap_or(if link.rel.to_ascii_lowercase().contains("apple-touch-icon") { 180 } else { 0 })
}

fn drawable(link: &Link) -> bool {
    let kind = link.kind.to_ascii_lowercase();
    let path = bare(&link.href).to_ascii_lowercase();
    !kind.contains("svg") && !path.ends_with(".svg") && !link.rel.to_ascii_lowercase().contains("mask-icon")
}

/// The icon addresses to try for a page, best first: http(s) ones for an http(s) page (then its
/// `/favicon.ico`), files in its own folder for a file, nothing for anything else. Prefers a size
/// of 32 or more, the smallest such.
pub fn candidates(page: &str, links: &[Link]) -> Vec<String> {
    let allowed: Box<dyn Fn(&str) -> bool> = if is_web(page) {
        Box::new(is_web)
    } else if let Some(folder) = folder(page) {
        let folder = folder.to_owned();
        Box::new(move |href: &str| is_file(href) && bare(href).starts_with(&folder) && local_path(href).is_some())
    } else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, i64, &Link)> = links
        .iter()
        .filter(|l| allowed(&l.href) && drawable(l))
        .map(|l| match size(l) {
            s if s >= 32 => (0, i64::from(s), l),
            0 => (1, 0, l),
            s => (2, -i64::from(s), l),
        })
        .collect();
    ranked.sort_by_key(|(group, order, _)| (*group, *order));
    let mut found: Vec<String> = Vec::new();
    for href in ranked.into_iter().map(|(_, _, l)| l.href.split('#').next().unwrap_or(&l.href).to_owned()).chain(origin(page).map(|o| format!("{o}/favicon.ico"))) {
        if !found.contains(&href) {
            found.push(href);
        }
    }
    found.truncate(MAX_TRIES);
    found
}

fn unescape(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The path a `file:///` address names, with no `..` and no NUL.
fn local_path(url: &str) -> Option<PathBuf> {
    let path = unescape(&bare(url)[7..])?;
    let fine = !path.contains('\0') && Path::new(&path).components().all(|c| !matches!(c, std::path::Component::ParentDir));
    fine.then(|| PathBuf::from(path))
}

fn read_capped(mut reader: impl std::io::Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader.by_ref().take(MAX_FETCH + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FETCH { Err(format!("over {MAX_FETCH} bytes")) } else { Ok(bytes) }
}

fn fetch_web(url: &str) -> Result<Vec<u8>, String> {
    let redirects = if url[..5].eq_ignore_ascii_case("https") { "=https" } else { "=http,https" };
    let mut child = crate::spawn::command(crate::update::system("curl"))
        .args(["-q", "-fsS", "-L", "--max-redirs", "3", "--max-time", "5", "--max-filesize", &MAX_FETCH.to_string()])
        .args(["--proto", "=http,https", "--proto-redir", redirects, "-A", "Mozilla/5.0 (Macintosh) HerdrWeb", "-H", "Accept: image/*,*/*;q=0.5", "--", url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let read = read_capped(child.stdout.take().ok_or("curl: no output")?);
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let bytes = read?;
    if status.success() { Ok(bytes) } else { Err(format!("curl: {status}")) }
}

fn fetch_file(url: &str, page: &str) -> Result<Vec<u8>, String> {
    let folder = folder(page).and_then(local_path).ok_or("not a file page")?;
    let path = local_path(url).ok_or("not a plain file path")?;
    let (folder, path) = (folder.canonicalize().map_err(|e| e.to_string())?, path.canonicalize().map_err(|e| e.to_string())?);
    if !path.starts_with(&folder) {
        return Err("outside the page's folder".into());
    }
    read_capped(std::fs::File::open(path).map_err(|e| e.to_string())?)
}

fn fetch(url: &str, page: &str) -> Result<Vec<u8>, String> {
    if is_web(page) && is_web(url) {
        fetch_web(url)
    } else if is_file(page) && is_file(url) {
        fetch_file(url, page)
    } else {
        Err("an icon comes from where its page does".into())
    }
}

/// The icon as a PNG of at most 64×64, or None when it can't be read as an image.
pub fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    let image = if image.width() > SIDE || image.height() > SIDE { image.resize(SIDE, SIDE, image::imageops::FilterType::Lanczos3) } else { image };
    let mut png = Vec::new();
    image.to_rgba8().write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(png)
}

fn icon_name(key: &str, png: &[u8]) -> String {
    format!("{key}-{}.png", short_hash(png))
}

/// Whether `name` is one of `key`'s icons (`<key>-<8 hex>.png`).
fn names_key(name: &str, key: &str) -> bool {
    name.strip_prefix(key).and_then(|rest| rest.strip_prefix('-')).and_then(|rest| rest.strip_suffix(".png")).is_some_and(|hash| hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// The newest icon kept for `key`, and when it was written or last shown.
fn newest(dir: &Path, key: &str) -> Option<(String, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !names_key(&name, key) {
                return None;
            }
            Some((name, e.metadata().ok()?.modified().ok()?))
        })
        .max_by_key(|(_, at)| *at)
}

/// Keeps the icon and makes room: the oldest go past 1000 files or 8 MiB, never one in `keep`.
fn store(dir: &Path, key: &str, png: &[u8], keep: &HashSet<String>) -> std::io::Result<String> {
    std::fs::create_dir_all(dir)?;
    let name = icon_name(key, png);
    let path = dir.join(&name);
    if path.exists() {
        touch(&path);
    } else {
        let partial = dir.join(format!(".{name}.partial"));
        std::fs::write(&partial, png)?;
        std::fs::rename(&partial, &path)?;
    }
    let mut keep = keep.clone();
    keep.insert(name.clone());
    evict(dir, &keep);
    Ok(name)
}

fn evict(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut icons: Vec<(SystemTime, u64, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            if !name.ends_with(".png") || !meta.is_file() {
                return None;
            }
            Some((meta.modified().ok()?, meta.len(), name))
        })
        .collect();
    icons.sort_by_key(|icon| std::cmp::Reverse(icon.0));
    let (mut files, mut bytes) = (0usize, 0u64);
    for (_, len, name) in icons {
        if keep.contains(&name) || (files < MAX_FILES && bytes + len <= MAX_TOTAL) {
            files += 1;
            bytes += len;
        } else {
            let _ = std::fs::remove_file(dir.join(&name));
        }
    }
}

/// What is known of a site's icon this run.
#[derive(Clone, Debug)]
struct Known {
    /// The icon the page named when it was last fetched (None: found on disk, not yet asked).
    href: Option<String>,
    name: Option<String>,
    at: SystemTime,
}

#[derive(Default)]
struct State {
    known: HashMap<String, Known>,
    busy: HashSet<String>,
    /// The icon each open view shows: its site and the file's name.
    views: HashMap<String, (String, String)>,
}

pub struct Icons {
    dir: PathBuf,
    state: Mutex<State>,
}

static ICONS: LazyLock<Icons> = LazyLock::new(|| Icons::new(crate::mods::app_dir().join(DIR)));

fn guard(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What `found` should do for a site.
#[derive(Debug, PartialEq)]
enum Plan {
    Show(String),
    Fetch,
    Nothing,
}

fn plan(known: Option<&Known>, first: &str, now: SystemTime) -> Plan {
    let Some(known) = known else { return Plan::Fetch };
    let age = now.duration_since(known.at).unwrap_or_default();
    let same = known.href.as_deref().is_none_or(|href| href == first);
    match &known.name {
        Some(name) if same && age < FRESH => Plan::Show(name.clone()),
        None if same && age < RETRY => Plan::Nothing,
        _ => Plan::Fetch,
    }
}

impl Icons {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, state: Mutex::new(State::default()) }
    }

    pub fn shared() -> &'static Icons {
        &ICONS
    }

    fn known(&self, state: &mut State, key: &str) -> Option<Known> {
        if let Some(known) = state.known.get(key) {
            return Some(known.clone());
        }
        let (name, at) = newest(&self.dir, key)?;
        let known = Known { href: None, name: Some(name), at };
        state.known.insert(key.to_owned(), known.clone());
        Some(known)
    }

    fn show(&self, state: &mut State, view: &str, key: &str, name: &str) {
        state.views.insert(view.to_owned(), (key.to_owned(), name.to_owned()));
    }

    /// A page in `view` finished loading with these icon links (the page script's JSON): shows
    /// its site's icon, fetching it first when needed. A fetch runs off this thread.
    pub fn found(&'static self, view: &str, page: &str, links: &str) {
        let Some(key) = key(page) else { return };
        let links: Vec<Link> = serde_json::from_str(links).unwrap_or_default();
        let tries = candidates(page, &links);
        let Some(first) = tries.first().cloned() else { return };
        let mut state = guard(&self.state);
        let known = self.known(&mut state, &key).filter(|k| k.name.as_ref().is_none_or(|name| self.dir.join(name).exists()));
        match plan(known.as_ref(), &first, SystemTime::now()) {
            Plan::Show(name) => return self.show(&mut state, view, &key, &name),
            Plan::Nothing => return,
            Plan::Fetch => {}
        }
        if let Some(name) = known.and_then(|k| k.name).filter(|name| self.dir.join(name).exists()) {
            self.show(&mut state, view, &key, &name);
        }
        if !state.busy.insert(key.clone()) {
            return;
        }
        drop(state);
        let (view, page, site) = (view.to_owned(), page.to_owned(), key.clone());
        let spawned = std::thread::Builder::new().name("page-icon".into()).spawn(move || self.fetch(&view, &page, &site, &first, &tries));
        if spawned.is_err() {
            guard(&self.state).busy.remove(&key);
        }
    }

    fn fetch(&self, view: &str, page: &str, key: &str, first: &str, tries: &[String]) {
        let png = tries.iter().find_map(|url| match fetch(url, page) {
            Ok(bytes) => to_png(&bytes),
            Err(error) => {
                tracing::debug!("page icon {url}: {error}");
                None
            }
        });
        let keep: HashSet<String> = guard(&self.state).views.values().map(|(_, name)| name.clone()).collect();
        let name = png.and_then(|png| store(&self.dir, key, &png, &keep).map_err(|e| tracing::warn!("page icon for {key}: {e}")).ok());
        let mut state = guard(&self.state);
        state.busy.remove(key);
        let kept = name.clone().or_else(|| state.known.get(key).and_then(|k| k.name.clone()));
        state.known.insert(key.to_owned(), Known { href: Some(first.to_owned()), name: name.clone(), at: SystemTime::now() });
        if let Some(name) = name {
            state.views.insert(view.to_owned(), (key.to_owned(), name));
        } else if kept.is_none() {
            state.views.remove(view);
        }
    }

    /// The icon `view` shows for `page`, as a path under the app home, while it is there.
    pub fn icon(&self, view: &str, page: Option<&str>) -> Option<String> {
        let key = key(page?)?;
        let state = guard(&self.state);
        let (site, name) = state.views.get(view)?;
        (*site == key && self.dir.join(name).exists()).then(|| format!("{DIR}/{name}"))
    }

    /// The view closed: its icon may go when room is needed.
    pub fn forget(&self, view: &str) {
        guard(&self.state).views.remove(view);
    }

    #[cfg(test)]
    fn settled(&self) -> bool {
        guard(&self.state).busy.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(href: &str, rel: &str, sizes: &str, kind: &str) -> Link {
        Link { href: href.into(), rel: rel.into(), sizes: sizes.into(), kind: kind.into() }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-page-icons").join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png(side: u32, shade: u8) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(side, side, image::Rgba([shade, 0, 0, 255]));
        let mut bytes = Vec::new();
        image.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn a_site_is_its_host_and_a_file_its_folder() {
        assert_eq!(key("https://GitHub.com/a/b?x#y").as_deref(), Some("github.com"));
        assert_eq!(key("http://user:pw@localhost:8766/").as_deref(), Some("localhost_8766"));
        assert_eq!(key("file:///Users/me/site/index.html"), key("file:///Users/me/site/other.html#top"));
        assert_ne!(key("file:///Users/me/site/index.html"), key("file:///Users/me/other/index.html"));
        assert!(key("file:///Users/me/site/index.html").unwrap().starts_with("file-"));
        for none in ["about:blank", "data:text/html,x", "javascript:x", "blob:https://a/b", ""] {
            assert_eq!(key(none), None, "{none}");
        }
    }

    #[test]
    fn a_web_page_prefers_a_real_sized_icon_then_its_favicon() {
        let links = [
            link("https://a.test/16.png", "icon", "16x16", "image/png"),
            link("https://a.test/mask.svg", "mask-icon", "", ""),
            link("https://a.test/logo.svg", "icon", "any", "image/svg+xml"),
            link("https://a.test/apple.png", "apple-touch-icon", "", ""),
            link("https://a.test/32.png#x", "icon", "32x32", ""),
            link("https://a.test/plain.ico", "shortcut icon", "", ""),
            link("data:image/png;base64,AAAA", "icon", "64x64", ""),
            link("file:///etc/icon.png", "icon", "48x48", ""),
            link("blob:https://a.test/1", "icon", "", ""),
        ];
        assert_eq!(candidates("https://a.test/page", &links), ["https://a.test/32.png", "https://a.test/apple.png", "https://a.test/plain.ico", "https://a.test/16.png"]);
        assert_eq!(candidates("https://b.test/", &[]), ["https://b.test/favicon.ico"]);
        assert_eq!(candidates("https://b.test/", &[link("https://b.test/favicon.ico", "icon", "", "")]), ["https://b.test/favicon.ico"]);
    }

    #[test]
    fn a_file_takes_only_an_icon_from_its_own_folder_and_never_the_web() {
        let page = "file:///Users/me/site/index.html";
        let links = [
            link("https://cdn.test/icon.png", "icon", "", ""),
            link("file:///Users/me/other/icon.png", "icon", "", ""),
            link("file:///Users/me/site/%2e%2e/x.png", "icon", "", ""),
            link("file:///Users/me/site/img/icon.png", "icon", "", ""),
        ];
        assert_eq!(candidates(page, &links), ["file:///Users/me/site/img/icon.png"]);
        assert!(candidates(page, &[]).is_empty(), "no favicon.ico guess for a file");
        assert!(candidates("about:blank", &[link("https://a.test/i.png", "icon", "", "")]).is_empty());
        assert!(fetch("file:///etc/hosts", "https://a.test/").is_err(), "a web page never reads a file");
        assert!(fetch("https://a.test/i.png", "file:///Users/me/site/index.html").is_err(), "a file never fetches");
    }

    #[test]
    fn a_file_icon_is_read_only_inside_the_page_folder() {
        let dir = scratch("files");
        std::fs::create_dir_all(dir.join("site")).unwrap();
        std::fs::write(dir.join("site/icon.png"), png(8, 1)).unwrap();
        std::fs::write(dir.join("secret.png"), png(8, 2)).unwrap();
        std::os::unix::fs::symlink(dir.join("secret.png"), dir.join("site/link.png")).unwrap();
        let base = format!("file://{}", dir.display());
        let page = format!("{base}/site/index.html");
        assert!(fetch(&format!("{base}/site/icon.png"), &page).is_ok());
        assert!(fetch(&format!("{base}/site/link.png"), &page).is_err(), "a link out of the folder");
        assert!(fetch(&format!("{base}/secret.png"), &page).is_err());
        std::fs::write(dir.join("site/big.png"), vec![0u8; MAX_FETCH as usize + 1]).unwrap();
        assert!(fetch(&format!("{base}/site/big.png"), &page).is_err(), "over the size limit");
    }

    #[test]
    fn icons_become_small_pngs_and_junk_none() {
        let small = to_png(&png(16, 9)).unwrap();
        assert_eq!(image::load_from_memory(&small).unwrap().width(), 16);
        let big = to_png(&png(512, 9)).unwrap();
        let big = image::load_from_memory(&big).unwrap();
        assert_eq!((big.width(), big.height()), (64, 64));
        let mut ico = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(32, 32, image::Rgba([0, 9, 0, 255]))).write_to(&mut std::io::Cursor::new(&mut ico), image::ImageFormat::Ico).unwrap();
        assert!(to_png(&ico).is_some(), "favicon.ico");
        assert_eq!(to_png(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), None);
        assert_eq!(to_png(b"<html>not found</html>"), None);
        assert_eq!(to_png(&png(2048, 1)), None, "too large to decode");
    }

    #[test]
    fn the_folder_keeps_the_newest_and_what_open_views_show() {
        let dir = scratch("evict");
        let old = SystemTime::now() - Duration::from_secs(3600);
        for i in 0..(MAX_FILES + 5) {
            let path = dir.join(format!("site{i}-0000000{}.png", i % 10));
            std::fs::write(&path, [0u8; 4]).unwrap();
            std::fs::File::options().append(true).open(&path).unwrap().set_modified(old + Duration::from_secs(i as u64)).unwrap();
        }
        let keep: HashSet<String> = ["site0-00000000.png".to_owned()].into();
        let name = store(&dir, "new.test", &png(4, 3), &keep).unwrap();
        assert!(names_key(&name, "new.test"));
        let left: HashSet<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(left.len(), MAX_FILES + 1, "the cap, plus one an open view shows");
        assert!(left.contains(&name) && left.contains("site0-00000000.png"));
        assert!(!left.contains("site1-00000001.png"), "the oldest went");
        assert!(left.contains(&format!("site{}-0000000{}.png", MAX_FILES + 4, (MAX_FILES + 4) % 10)));
    }

    #[test]
    fn a_site_is_asked_again_only_when_its_icon_changes_or_ages() {
        let now = SystemTime::now();
        let known = |href: Option<&str>, name: Option<&str>, ago: u64| Known { href: href.map(str::to_owned), name: name.map(str::to_owned), at: now - Duration::from_secs(ago) };
        assert_eq!(plan(None, "https://a/i.png", now), Plan::Fetch);
        assert_eq!(plan(Some(&known(Some("https://a/i.png"), Some("a-1.png"), 60)), "https://a/i.png", now), Plan::Show("a-1.png".into()));
        assert_eq!(plan(Some(&known(None, Some("a-1.png"), 60)), "https://a/i.png", now), Plan::Show("a-1.png".into()), "kept from an earlier run");
        assert_eq!(plan(Some(&known(Some("https://a/old.png"), Some("a-1.png"), 60)), "https://a/i.png", now), Plan::Fetch);
        assert_eq!(plan(Some(&known(Some("https://a/i.png"), Some("a-1.png"), FRESH.as_secs() + 1)), "https://a/i.png", now), Plan::Fetch);
        assert_eq!(plan(Some(&known(Some("https://a/i.png"), None, 60)), "https://a/i.png", now), Plan::Nothing, "failed a moment ago");
        assert_eq!(plan(Some(&known(Some("https://a/i.png"), None, RETRY.as_secs() + 1)), "https://a/i.png", now), Plan::Fetch);
    }

    #[test]
    fn a_view_shows_its_sites_icon_from_a_web_server_and_only_there() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let icon = png(48, 7);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 2048];
                let n = stream.read(&mut request).unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..n]).lines().next().unwrap_or_default().to_owned();
                let response: Vec<u8> = if line.starts_with("GET /icon.png ") {
                    [format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", icon.len()).into_bytes(), icon.clone()].concat()
                } else if line.starts_with("GET /away ") {
                    b"HTTP/1.1 302 Found\r\nLocation: file:///etc/hosts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                } else {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                };
                let _ = stream.write_all(&response);
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        assert!(fetch_web(&format!("{base}/away")).is_err(), "no redirect to a file");
        let icons: &'static Icons = Box::leak(Box::new(Icons::new(scratch("views"))));
        let page = format!("{base}/page");
        let links = serde_json::json!([{ "href": format!("{base}/icon.png"), "rel": "icon" }]).to_string();
        icons.found("v1", &page, &links);
        for _ in 0..100 {
            if icons.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let shown = icons.icon("v1", Some(&page)).expect("an icon");
        assert!(shown.starts_with(&format!("{DIR}/127.0.0.1_{port}-")), "{shown}");
        assert_eq!(icons.icon("v1", Some("https://elsewhere.test/")), None, "another site");
        assert_eq!(icons.icon("v2", Some(&page)), None, "another view");
        icons.found("v2", &page, &links);
        assert_eq!(icons.icon("v2", Some(&page)), Some(shown.clone()), "the same site, from what is kept");
        icons.forget("v1");
        assert_eq!(icons.icon("v1", Some(&page)), None);
        std::fs::remove_file(icons.dir.join(shown.trim_start_matches(&format!("{DIR}/")))).unwrap();
        assert_eq!(icons.icon("v2", Some(&page)), None, "its file went: no icon, never a broken one");
        icons.found("v2", &page, &links);
        for _ in 0..100 {
            if icons.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(icons.icon("v2", Some(&page)), Some(shown), "fetched again on the next load");
    }
}
