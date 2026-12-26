// No terminal beside the window in Windows release builds
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_icon;
mod browse;
mod catalog;
mod challenge;
mod cache_db;
mod chapter_num;
mod covers;
mod diag;
mod dial;
mod discord;
mod downloads;
mod ext_settings;
mod extensions;
mod feed;
mod filters;
mod fonts;
mod fs_util;
mod gdrive;
mod glide;
mod global;
mod history;
mod host;
mod images;
mod input;
mod library;
mod local;
mod manga;
mod menu;
mod migrate;
mod net;
mod ocr;
mod page_cache;
mod palette;
mod portable;
mod qr;
mod reader;
mod recs;
mod registry;
mod rich;
mod saved;
mod scrollbar;
mod security;
mod segmented;
mod selfhosted;
mod settings;
mod sidebar;
mod solver;
mod sources;
mod stats;
mod store;
mod sync;
mod theme;
mod titlebar;
mod track;
mod tracking;
mod ui;
mod webdav;
mod update;
mod webviews;

use browse::{Browse, OpenManga};
use catalog::Catalog;
use history::History;
use library::{GoBrowse, Library, Resume};
use registry::Registry;
use scrollbar::scrollbar;
use store::Store;
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, AsyncApp, Bounds, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, RenderImage, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, WindowBounds, WindowOptions, div, prelude::FluentBuilder, px, rgb, size,
};
use host::{Host, HostError};
use images::ImageCache;
use manga::{MangaEvent, MangaView};
use reader::{Reader, ReaderEvent};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// mimalloc hands freed decode buffers back to macOS. The system allocator sat on 341 MB.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// UI zoom. Every UI size goes through `u`. Reader pages use real pixels and don't zoom.
static ZOOM: AtomicU32 = AtomicU32::new(1f32.to_bits());
/// Window display DPI scale factor, updated when rendering so background cover decoding scales sharply.
static SCALE_FACTOR: AtomicU32 = AtomicU32::new(1f32.to_bits());

pub fn zoom() -> f32 {
    f32::from_bits(ZOOM.load(Ordering::Relaxed))
}

pub fn scale_factor() -> f32 {
    f32::from_bits(SCALE_FACTOR.load(Ordering::Relaxed))
}

fn set_scale_factor(s: f32) {
    let s = if s.is_finite() { s.clamp(1.0, 4.0) } else { 1.0 };
    SCALE_FACTOR.store(s.to_bits(), Ordering::Relaxed);
}

fn set_zoom(z: f32) {
    let z = if z.is_finite() { z } else { 1.0 };
    ZOOM.store(((z * 10.).round() / 10.).clamp(0.7, 2.0).to_bits(), Ordering::Relaxed);
}

pub fn u(v: f32) -> gpui::Pixels {
    px(v * zoom())
}

static SIDEBAR: AtomicU32 = AtomicU32::new(sidebar::WIDE.to_bits());

fn set_sidebar_width(w: f32) {
    SIDEBAR.store(w.to_bits(), Ordering::Relaxed);
}

/// The series panel's width right now, which changes while it slides.
static PANEL: AtomicU32 = AtomicU32::new(0);

/// The window's width minus the sidebar and the series panel, as they are this frame, for sizing grids.
pub fn content_width(window: &Window) -> f32 {
    let taken = f32::from_bits(SIDEBAR.load(Ordering::Relaxed)) + f32::from_bits(PANEL.load(Ordering::Relaxed));
    f32::from(titlebar::viewport(window).width) - taken * zoom()
}

/// How long the sidebar and series panel take to slide.
pub const SLIDE: std::time::Duration = std::time::Duration::from_millis(240);

struct Assets;

const ICONS: [(&str, &[u8]); 40] = [
    ("icons/icon-folder.svg", include_bytes!("../assets/icons/icon-folder.svg")),
    ("icons/archive.svg", include_bytes!("../assets/icons/archive.svg")),
    ("icons/upload.svg", include_bytes!("../assets/icons/upload.svg")),
    ("icons/eye.svg", include_bytes!("../assets/icons/eye.svg")),
    ("icons/eye-off.svg", include_bytes!("../assets/icons/eye-off.svg")),
    ("icons/tracker-anilist-color.svg", include_bytes!("../assets/icons/tracker-anilist-color.svg")),
    ("icons/tracker-bangumi-color.svg", include_bytes!("../assets/icons/tracker-bangumi-color.svg")),
    ("icons/tracker-comick-color.svg", include_bytes!("../assets/icons/tracker-comick-color.svg")),
    ("icons/tracker-hikka-color.svg", include_bytes!("../assets/icons/tracker-hikka-color.svg")),
    ("icons/tracker-kitsu-color.svg", include_bytes!("../assets/icons/tracker-kitsu-color.svg")),
    ("icons/tracker-mangabaka-color.png", include_bytes!("../assets/icons/tracker-mangabaka-color.png")),
    ("icons/tracker-mangaupdates-color.svg", include_bytes!("../assets/icons/tracker-mangaupdates-color.svg")),
    ("icons/tracker-myanimelist-color.svg", include_bytes!("../assets/icons/tracker-myanimelist-color.svg")),
    ("icons/tracker-shikimori-color.svg", include_bytes!("../assets/icons/tracker-shikimori-color.svg")),
    ("icons/tracker-anilist.svg", include_bytes!("../assets/icons/tracker-anilist.svg")),
    ("icons/tracker-bangumi.svg", include_bytes!("../assets/icons/tracker-bangumi.svg")),
    ("icons/tracker-comick.svg", include_bytes!("../assets/icons/tracker-comick.svg")),
    ("icons/tracker-hikka.svg", include_bytes!("../assets/icons/tracker-hikka.svg")),
    ("icons/tracker-kitsu.svg", include_bytes!("../assets/icons/tracker-kitsu.svg")),
    ("icons/tracker-mangabaka.png", include_bytes!("../assets/icons/tracker-mangabaka.png")),
    ("icons/tracker-mangaupdates.svg", include_bytes!("../assets/icons/tracker-mangaupdates.svg")),
    ("icons/tracker-myanimelist.svg", include_bytes!("../assets/icons/tracker-myanimelist.svg")),
    ("icons/tracker-shikimori.svg", include_bytes!("../assets/icons/tracker-shikimori.svg")),
    ("icons/pin.svg", include_bytes!("../assets/icons/pin.svg")),
    ("icons/refresh.svg", include_bytes!("../assets/icons/refresh.svg")),
    ("icons/layout.svg", include_bytes!("../assets/icons/layout.svg")),
    ("icons/search.svg", include_bytes!("../assets/icons/search.svg")),
    ("icons/chevron.svg", include_bytes!("../assets/icons/chevron.svg")),
    ("icons/bookmark.svg", include_bytes!("../assets/icons/bookmark.svg")),
    ("icons/downloaded.svg", include_bytes!("../assets/icons/downloaded.svg")),
    ("icons/check.svg", include_bytes!("../assets/icons/check.svg")),
    ("icons/sidebar.svg", include_bytes!("../assets/icons/sidebar.svg")),
    ("icons/download.svg", include_bytes!("../assets/icons/download.svg")),
    ("icons/spy-hat.svg", include_bytes!("../assets/icons/spy-hat.svg")),
    ("icons/spy-glasses.svg", include_bytes!("../assets/icons/spy-glasses.svg")),
    ("icons/spy-lenses.svg", include_bytes!("../assets/icons/spy-lenses.svg")),
    ("icons/win-min.svg", include_bytes!("../assets/icons/win-min.svg")),
    ("icons/win-max.svg", include_bytes!("../assets/icons/win-max.svg")),
    ("icons/win-restore.svg", include_bytes!("../assets/icons/win-restore.svg")),
    ("icons/win-close.svg", include_bytes!("../assets/icons/win-close.svg")),
];

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Ok(ICONS.iter().find(|(p, _)| *p == path).map(|(_, b)| (*b).into()))
    }
    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

pub fn search_icon() -> impl IntoElement {
    gpui::svg().path("icons/search.svg").flex_none().size(u(16.)).text_color(rgb(theme::faint()))
}

/// The ✓ glyph falls back to a font where it looks like √, so draw it.
pub fn check(size: f32, color: u32) -> impl IntoElement {
    gpui::svg().path("icons/check.svg").flex_none().size(u(size)).text_color(rgb(color))
}

fn load_fonts(cx: &App) {
    let fonts = [
        &include_bytes!("../fonts/BigShouldersDisplay-ExtraBold.ttf")[..],
        include_bytes!("../fonts/BigShouldersDisplay-Black.ttf"),
        include_bytes!("../fonts/IBMPlexSans-Regular.ttf"),
        include_bytes!("../fonts/IBMPlexSans-Medium.ttf"),
        include_bytes!("../fonts/IBMPlexSans-SemiBold.ttf"),
        include_bytes!("../fonts/IBMPlexMono-Regular.ttf"),
        include_bytes!("../fonts/IBMPlexMono-Medium.ttf"),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts.into_iter().map(std::borrow::Cow::Borrowed).collect()) {
        tracing::warn!(target: "fonts", "{e}");
    }
}

pub fn heading(title: &str, note: impl Into<SharedString>) -> impl IntoElement {
    ui::page_header(title, note)
}

pub fn pill(id: &'static str, label: impl Into<SharedString>, primary: bool) -> gpui::Stateful<gpui::Div> {
    ui::pill(id, label, primary)
}

pub(crate) struct Tip(pub SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(u(8.))
            .py(u(4.))
            .rounded(u(6.))
            .bg(rgb(theme::surface()))
            .border_1()
            .border_color(rgb(theme::line()))
            .text_size(u(12.))
            .text_color(rgb(theme::text()))
            .child(self.0.clone())
    }
}

/// Hover-revealed button that clears a series' reading progress from History and Continue reading.
pub(crate) fn remove_history_button(
    id: impl Into<gpui::ElementId>,
    group: &'static str,
    overlay: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group("rm-btn")
        .flex_none()
        .size(u(24.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        // Over a cover it needs its own backing to show on bright art
        .when(overlay, |d| d.absolute().top(u(6.)).right(u(6.)).size(u(26.)).rounded(u(13.)).bg(theme::with_alpha(theme::bg(), 0xC8)).hover(|s| s.bg(rgb(theme::bg()))))
        .invisible()
        .group_hover(group, |s| s.visible())
        .tooltip(|_, cx| cx.new(|_| Tip("Remove from history".into())).into())
        .child(
            gpui::svg()
                .path("icons/win-close.svg")
                .flex_none()
                .size(u(12.))
                .text_color(rgb(if overlay { theme::text() } else { theme::muted() }))
                .group_hover("rm-btn", |s| s.size(u(15.)).text_color(rgb(theme::text()))),
        )
}

/// Shared banner offering Undo after removing items from History or Continue reading.
pub(crate) fn history_undo_banner(
    id_prefix: &'static str,
    store: Entity<Store>,
    count: usize,
) -> gpui::AnyElement {
    let message = if count == 1 {
        "Removed 1 series from history.".into()
    } else {
        format!("Cleared {count} series from history.")
    };
    let undo_store = store.clone();
    div()
        .px(u(14.))
        .py(u(10.))
        .rounded(u(10.))
        .border_1()
        .border_color(rgb(theme::line()))
        .bg(rgb(theme::surface()))
        .flex()
        .items_center()
        .gap(u(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(u(13.))
                .text_color(rgb(theme::body()))
                .child(message),
        )
        .child(
            catalog::small_button(format!("{id_prefix}-undo"), "Undo", true).on_click(
                move |_, _, cx| {
                    undo_store.update(cx, |s, cx| s.undo_history(cx));
                },
            ),
        )
        .child(
            div()
                .id(format!("{id_prefix}-dismiss"))
                .flex_none()
                .size(u(24.))
                .rounded(u(12.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(rgb(theme::muted()))
                .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                .child(gpui::svg().path("icons/win-close.svg").size(u(12.)).text_color(rgb(theme::muted())))
                .on_click(move |_, _, cx| {
                    store.update(cx, |s, cx| s.dismiss_history_undo(cx));
                }),
        )
        .into_any_element()
}

#[derive(Clone)]
pub struct Source {
    pub host: Arc<Host>,
    pub id: String,
    pub name: String,
    /// Empty when the extension was removed.
    pub lang: String,
    pub base_url: String,
    /// False for a saved series whose extension was removed.
    pub installed: bool,
}

impl Source {
    pub async fn call(&self, cx: &mut AsyncApp, op: &str, mut params: Value) -> Result<Value, String> {
        params["source"] = self.id.clone().into();
        call(&self.host, cx, op, params).await
    }

    /// Resolves a merged chapter's originating source when `_sourceId` is attached.
    pub fn for_chapter(&self, ch: &Value) -> Source {
        let Some(id) = ch["_sourceId"].as_str().filter(|id| !id.is_empty() && *id != self.id) else {
            return self.clone();
        };
        Source {
            host: self.host.clone(),
            id: id.to_owned(),
            name: ch["_sourceName"].as_str().unwrap_or(&self.name).to_owned(),
            lang: self.lang.clone(),
            base_url: String::new(),
            installed: self.installed,
        }
    }
}

// Per-host challenge locks live in `challenge::host_lock` so different sites solve concurrently.

pub fn set_custom_user_agent(ua: &str) {
    net::set_custom_user_agent(ua);
}

pub fn custom_user_agent() -> Option<String> {
    net::custom_user_agent()
}

/// Calls the host, and on a Cloudflare check solves it (with the user's solver if one is set) and retries once.
pub async fn call(host: &Arc<Host>, cx: &mut AsyncApp, op: &str, params: Value) -> Result<Value, String> {
    call_raw(host, cx, op, params)
        .await
        .map(|shared| Arc::try_unwrap(shared).unwrap_or_else(|a| (*a).clone()))
        .map_err(|e| readable(&e))
}

/// Shown when a site wants a sign-in or its own check. Browse and the series page offer to open the site.
pub const NEEDS_SITE: &str = "The site wants you signed in or checked first. Open it, finish there, then try again.";

/// Host errors arrive as Java exceptions with a stack trace. Keep the message.
fn readable(e: &str) -> String {
    let line = e.lines().next().unwrap_or("").trim();
    if line.contains("HTTP error 401") || line.contains("Open in WebView") {
        return NEEDS_SITE.into();
    }
    if line.contains("HTTP error 429") {
        return "The site is limiting requests right now. Wait a minute, then try again.".into();
    }
    // The host joins every cause with arrows, and the first says enough.
    let line = line.split(" <- ").next().unwrap_or(line);
    match line.split_once(": ") {
        Some((class, msg)) if class.ends_with("Exception") && !class.contains(' ') => msg.into(),
        _ => line.into(),
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
struct UpdateKey {
    source: String,
    url: String,
    needs_details: bool,
    needs_chapters: bool,
    chapters_hash: u64,
}

fn fnv1a_value(v: &Value) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let bytes = serde_json::to_vec(v).unwrap_or_default();
    let mut hash = OFFSET;
    for b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn update_key(op: &str, params: &Value) -> Option<UpdateKey> {
    if op != "update" {
        return None;
    }
    let chapters_hash = match params["chapters"].as_array() {
        Some(a) if !a.is_empty() => fnv1a_value(&params["chapters"]),
        _ => 0,
    };
    Some(UpdateKey {
        source: params["source"].as_str()?.to_string(),
        url: params["manga"]["url"].as_str()?.to_string(),
        needs_details: params["needsDetails"].as_bool().unwrap_or(true),
        needs_chapters: params["needsChapters"].as_bool().unwrap_or(true),
        chapters_hash,
    })
}

type UpdateResult = Result<Arc<Value>, String>;
type UpdateWaiters = HashMap<UpdateKey, Vec<futures::channel::oneshot::Sender<UpdateResult>>>;

static INFLIGHT_UPDATES: LazyLock<Mutex<UpdateWaiters>> = LazyLock::new(Mutex::default);

struct UpdateGuard(Option<UpdateKey>);

impl Drop for UpdateGuard {
    fn drop(&mut self) {
        if let Some(key) = self.0.take()
            && let Some(waiters) = INFLIGHT_UPDATES.lock().unwrap_or_else(|e| e.into_inner()).remove(&key)
        {
            for tx in waiters {
                let _ = tx.send(Err("Series update was interrupted".into()));
            }
        }
    }
}

async fn call_raw(host: &Arc<Host>, cx: &mut AsyncApp, op: &str, params: Value) -> UpdateResult {
    let Some(key) = update_key(op, &params) else {
        return call_raw_inner(host, cx, op, params).await.map(Arc::new);
    };
    let rx = {
        let mut map = INFLIGHT_UPDATES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waiters) = map.get_mut(&key) {
            let (tx, rx) = futures::channel::oneshot::channel();
            waiters.push(tx);
            Some(rx)
        } else {
            map.insert(key.clone(), Vec::new());
            None
        }
    };
    if let Some(rx) = rx {
        return match rx.await {
            Ok(res) => res,
            Err(_) => Err("Series update was interrupted".into()),
        };
    }
    let mut guard = UpdateGuard(Some(key.clone()));
    let res = call_raw_inner(host, cx, op, params).await;
    guard.0 = None;
    let waiters = INFLIGHT_UPDATES.lock().unwrap_or_else(|e| e.into_inner()).remove(&key).unwrap_or_default();
    match res {
        Ok(val) => {
            let shared = Arc::new(val);
            for tx in waiters {
                let _ = tx.send(Ok(Arc::clone(&shared)));
            }
            Ok(shared)
        }
        Err(err) => {
            for tx in waiters {
                let _ = tx.send(Err(err.clone()));
            }
            Err(err)
        }
    }
}

async fn call_raw_inner(host: &Arc<Host>, cx: &mut AsyncApp, op: &str, params: Value) -> Result<Value, String> {
    // Per-source serialization lives in Host.kt (withSourceLock); no 30s polling needed here.
    match host.call(op, params.clone()).await {
        Err(HostError::Challenge { url: first_url, .. }) => {
            let hlock = challenge::host_lock(&challenge::host_key_from_url(&first_url));
            let _solving = hlock.lock_arc().await;
            // Another request to this same host may have solved it while we waited.
            let (url, user_agent) = match host.call(op, params.clone()).await {
                Err(HostError::Challenge { url, user_agent }) => (url, user_agent),
                other => return other.map_err(|e| e.to_string()),
            };
            let attempt = match solver::url() {
                Some(base) => {
                    let url = url.clone();
                    cx.background_executor().spawn(async move { solver::running(&base).then(|| solver::solve(&base, &url)) }).await
                }
                None => None,
            };
            match attempt {
                Some(Ok(solved)) => {
                    let _ = host.set_cookies(&url, solved.cookies).await;
                    let _ = host.call("setUserAgent", serde_json::json!({ "url": url, "userAgent": solved.user_agent })).await;
                    match host.call(op, params.clone()).await {
                        Err(HostError::Challenge { .. }) => tracing::info!(target: "solver", "The solver's cookies didn't pass {url}, trying the webview"),
                        other => return other.map_err(|e| e.to_string()),
                    }
                }
                Some(Err(e)) => tracing::warn!(target: "solver", "{e}, trying the webview"),
                None => {}
            }
            let custom_ua = net::custom_user_agent();
            let effective_ua = custom_ua.unwrap_or_else(|| challenge::browser_user_agent(user_agent));
            let solved = cx.update(|cx| challenge::solve(cx, host.clone(), url.clone(), effective_ua));
            match solved.await {
                Ok(Ok(true)) => match host.call(op, params.clone()).await {
                    Err(HostError::Challenge { .. }) => {
                        let _ = host.call("browserOnly", serde_json::json!({ "url": url })).await;
                        host.call(op, params).await.map_err(|e| e.to_string())
                    }
                    other => other.map_err(|e| e.to_string()),
                },
                Ok(Ok(false)) => Err("Verification could not apply site cookies or user agent".into()),
                Ok(Err(msg)) => Err(msg),
                Err(_) => Err("Verification was cancelled".into()),
            }
        }
        other => other.map_err(|e| e.to_string()),
    }
}

/// NANO_DEMO=<n> opens the nth popular series and pages through it (memory check).
#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn errors_read_like_sentences() {
        assert_eq!(super::readable("eu.kanade.tachiyomi.network.HttpException: HTTP error 503\n\tat x"), "HTTP error 503");
        assert!(super::readable("eu.kanade.tachiyomi.network.HttpException: HTTP error 429").starts_with("The site is limiting"));
        assert_eq!(super::readable("Verification was cancelled"), "Verification was cancelled");
        assert_eq!(super::readable("java.io.IOException: no luck <- java.io.IOException: no luck"), "no luck");
    }

    #[test]
    fn update_key_matches_equivalent_requests_only() {
        let req = |details: Option<bool>, chs: Vec<&str>| {
            let mut v = json!({
                "source": "7537715367149829912",
                "manga": { "url": "/m/1" },
                "chapters": chs.into_iter().map(|u| json!({ "url": u })).collect::<Vec<_>>(),
            });
            if let Some(d) = details {
                v["needsDetails"] = json!(d);
            }
            v
        };
        assert!(super::update_key("pages", &req(None, vec![])).is_none());
        let a = super::update_key("update", &req(None, vec!["/c1"])).unwrap();
        let b = super::update_key("update", &req(Some(true), vec!["/c1"])).unwrap();
        let diff_chs = super::update_key("update", &req(Some(true), vec!["/c1", "/c2"])).unwrap();
        let c = super::update_key("update", &req(Some(false), vec!["/c1"])).unwrap();
        let d = super::update_key("update", &req(Some(true), vec![])).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, diff_chs);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(d.chapters_hash, 0);
    }

    #[test]
    fn app_lock_helpers_require_method_and_backoff_exponentially() {
        assert!(!super::can_lock_app("", false));
        assert!(super::can_lock_app("pbkdf2-v1$...", false));
        assert!(super::can_lock_app("", true));
        assert_eq!(super::lock_backoff_secs(1), 0);
        assert_eq!(super::lock_backoff_secs(3), 0);
        assert_eq!(super::lock_backoff_secs(4), 5);
        assert_eq!(super::lock_backoff_secs(5), 10);
        assert_eq!(super::lock_backoff_secs(6), 20);
        assert_eq!(super::lock_backoff_secs(20), 300);
    }

    #[test]
    fn legacy_data_dir_migrates_once_without_overwriting_new_dir() {
        let base = std::env::temp_dir().join(format!("kuroyomi-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("NanoYomiPlus");
        let new = base.join("KuroYomi");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("marker.txt"), "ok").unwrap();

        let picked = super::resolve_data_dir(new.clone(), old.clone());
        assert_eq!(picked, new);
        assert!(new.join("marker.txt").is_file());
        assert!(!old.exists());

        // When both exist, keep the new folder untouched.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("legacy.txt"), "stay").unwrap();
        let picked2 = super::resolve_data_dir(new.clone(), old.clone());
        assert_eq!(picked2, new);
        assert!(old.join("legacy.txt").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn elapsed_since_ms_handles_backward_clock_jumps() {
        assert_eq!(super::elapsed_since_ms(1_000, 400), Some(600));
        assert_eq!(super::elapsed_since_ms(1_000, 1_000), Some(0));
        assert_eq!(super::elapsed_since_ms(900, 1_000), None);
    }
}

fn can_lock_app(pin_hash: &str, hello_enabled: bool) -> bool {
    !pin_hash.is_empty() || hello_enabled
}

fn lock_backoff_secs(failures: u32) -> u64 {
    if failures < 4 {
        0
    } else {
        (5u64.saturating_mul(1u64 << (failures - 4).min(6))).min(300)
    }
}

/// FNV-1a, for file names that must stay the same across Rust versions (DefaultHasher can change).
pub fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

pub fn demo() -> Option<usize> {
    #[cfg(debug_assertions)]
    {
        std::env::var("NANO_DEMO").ok().map(|v| v.parse().unwrap_or(0))
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

/// NANO_DEMO_MODE picks a screen state for testing (debug builds only).
pub fn demo_mode() -> String {
    #[cfg(debug_assertions)]
    {
        std::env::var("NANO_DEMO_MODE").unwrap_or_default()
    }
    #[cfg(not(debug_assertions))]
    {
        String::new()
    }
}

static PENDING_IMAGE_DROPS: LazyLock<Mutex<Vec<Arc<RenderImage>>>> = LazyLock::new(Mutex::default);

/// Queues GPU textures to be freed on the next UI render pass when dropped without `&mut App` (e.g. `Reader::drop`).
pub fn queue_drop_images(images: Vec<Arc<RenderImage>>) {
    if images.is_empty() {
        return;
    }
    PENDING_IMAGE_DROPS.lock().unwrap_or_else(|e| e.into_inner()).extend(images);
}

fn drain_pending_image_drops(window: &mut Window, cx: &mut App) {
    let batch = {
        let mut q = PENDING_IMAGE_DROPS.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return;
        }
        std::mem::take(&mut *q)
    };
    drop_images(cx, Some(window), batch);
}

/// Frees the GPU copies. Pass the window if you're inside one, since GPUI can't reach it while it's borrowed.
pub fn drop_images(cx: &mut App, mut window: Option<&mut Window>, images: Vec<Arc<RenderImage>>) {
    for image in images {
        cx.drop_image(image, window.as_deref_mut());
    }
}

gpui::actions!(yomi, [Quit, ShowLibrary, ShowUpdates, ShowFeed, ShowSaved, ShowDownloads, ShowBrowse, ShowExtensions, ShowHistory, ShowStats, ShowGlobalSearch, ShowShortcuts, ShowSettings, Search, ToggleSidebar, ZoomIn, ZoomOut, ZoomReset, LockApp, ApplyNetwork, ClearHostCookies]);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Library,
    Updates,
    Feed,
    Search,
    Downloads,
    Saved,
    Browse,
    Extensions,
    History,
    Stats,
    Settings,
}

pub(crate) fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowseSub {
    Sources,
    Extensions,
    Migrate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadsSub {
    Queue,
    Downloaded,
}

struct Root {
    cache: Entity<ImageCache>,
    store: Entity<Store>,
    registry: Entity<Registry>,
    tab: Tab,
    browse_sub: BrowseSub,
    browse_in_source: bool,
    downloads_sub: DownloadsSub,
    browse_tabs: segmented::Segmented,
    downloads_tabs: segmented::Segmented,
    library: Entity<Library>,
    browse: Entity<Browse>,
    sources_view: Entity<sources::SourcesView>,
    global: Entity<global::GlobalSearch>,
    catalog: Option<Entity<Catalog>>,
    history: Option<Entity<History>>,
    feed: Option<Entity<feed::Feed>>,
    stats: Option<Entity<stats::StatsView>>,
    saved: Option<Entity<saved::Saved>>,
    settings: Option<Entity<settings::Settings>>,
    manga: Option<(Entity<MangaView>, Subscription)>,
    migrate: Option<(Entity<migrate::Migrate>, Subscription)>,
    reader: Option<(Entity<Reader>, Subscription)>,
    menu: Entity<menu::SeriesMenu>,
    palette: Option<palette::Palette>,
    shortcuts_open: bool,
    /// A site check or sign-in shown over the window.
    check: Option<Entity<challenge::Check>>,
    check_sub: Option<Subscription>,
    /// An extension's view that wants a tap, by its view id.
    ext_check: Option<(i64, Entity<challenge::Check>, Subscription)>,
    ext_settings: Option<(Entity<ext_settings::ExtSettings>, Subscription)>,
    banner: Entity<update::Banner>,
    /// The series panel that's sliding shut, kept until it's out of sight.
    closing: Option<Entity<MangaView>>,
    /// Bumped each time the panel opens or closes, or the sidebar folds, so their slides start over.
    panel_moves: usize,
    sidebar_moves: usize,
    /// The extension whose sidebar row was right-clicked, and where
    pin_menu: Option<(String, gpui::Point<gpui::Pixels>)>,
    side_moves: sidebar::Reflow,
    side_scroll: gpui::ScrollHandle,
    /// Extension icons shown in the sidebar.
    icons: covers::Covers,
    /// App Lock state (launch + optional idle auto-lock with PIN / Windows Hello).
    locked: bool,
    last_activity: std::time::Instant,
    lock_pin: Entity<input::TextInput>,
    lock_err: String,
    lock_busy: bool,
    lock_failures: u32,
    lock_retry_at: Option<std::time::Instant>,
    legacy_data_notice: Option<String>,
    toast: Option<(String, bool, u64)>,
    toast_seq: u64,
    clearing_cookies: bool,
    host_handle: Arc<Host>,
    data_dir: PathBuf,
    root_hwnd: Option<isize>,
    _scheduler_task: gpui::Task<()>,
    lock_timer_task: Option<gpui::Task<()>>,
    lock_timer_on: bool,
    focus: gpui::FocusHandle,
    _subs: Vec<Subscription>,
}

static ACTIVITY_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static LAST_ACTIVITY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records monotonic user interaction from child views (e.g., Reader wheel/scrubber) that stop propagation.
pub(crate) fn note_activity() {
    let base = ACTIVITY_EPOCH.get_or_init(std::time::Instant::now);
    LAST_ACTIVITY_MS.store(base.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

fn idle_elapsed(local_last: std::time::Instant) -> std::time::Duration {
    let local = local_last.elapsed();
    if let Some(base) = ACTIVITY_EPOCH.get() {
        let now_ms = base.elapsed().as_millis() as u64;
        let shared = std::time::Duration::from_millis(now_ms.saturating_sub(LAST_ACTIVITY_MS.load(std::sync::atomic::Ordering::Relaxed)));
        local.min(shared)
    } else {
        local
    }
}

/// Returns `Some(now - last)` for normal monotonic progress, or `None` if the wall clock jumped backward (NTP/DST).
fn elapsed_since_ms(now: i64, last: i64) -> Option<i64> {
    if last > now { None } else { Some(now - last) }
}

fn is_window_minimized(hwnd: Option<isize>) -> bool {
    #[cfg(windows)]
    if let Some(h) = hwnd {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        return unsafe { IsIconic(HWND(h as *mut _)).as_bool() };
    }
    #[cfg(not(windows))]
    let _ = hwnd;
    false
}

pub(crate) fn apply_network_prefs(host: &Arc<Host>, prefs: &store::Prefs, cx: &mut App) {
    net::configure(
        &prefs.doh_provider,
        &prefs.doh_url,
        &prefs.proxy_url,
        prefs.use_native_certs,
        prefs.allow_insecure_http,
        &prefs.custom_user_agent,
    );
    let doh = net::doh_url_for_host(&prefs.doh_provider, &prefs.doh_url);
    let enabled = prefs.data_saver;
    let quality = if prefs.data_saver_quality == 0 { 65 } else { prefs.data_saver_quality.clamp(40, 90) };
    let proxy = prefs.data_saver_proxy.clone();
    let allow_http = prefs.allow_insecure_http;
    let md_access = prefs.mangadex_access_token.clone();
    let md_expires = prefs.mangadex_token_expires_at;
    let host = host.clone();
    cx.spawn(async move |_| {
        let _ = host.set_doh(&doh).await;
        let _ = host.set_data_saver(enabled, quality, &proxy, allow_http).await;
        let _ = host.set_mangadex_auth(&md_access, md_expires).await;
    })
    .detach();
}

impl Root {
    fn new(host: Arc<Host>, data_dir: PathBuf, store: Store, window: &mut Window, cx: &mut Context<Self>) -> Self {
        note_activity();
        let cache = cx.new(|_| ImageCache::default_pools());
        let store = cx.new(|_| store);
        sync::run(store.clone(), cx);
        set_zoom(store.read(cx).zoom());
        app_icon::apply_to_window(window);
        downloads::apply(&store.read(cx).prefs().download_dir, store.read(cx).prefs().download_format);
        downloads::set_concurrency(store.read(cx).prefs().download_concurrency);
        downloads::set_page_concurrency(store.read(cx).prefs().download_page_concurrency);
        downloads::set_skip_queue_retry(store.read(cx).prefs().download_skip_queue_retry);
        let group_by_src = store.read(cx).prefs().download_group_by_source;
        downloads::get(cx).update(cx, |d, cx| d.set_group_by_source(group_by_src, cx));
        page_cache::set_cap_mb(store.read(cx).page_cache_mb());
        solver::set_url(store.read(cx).solver_url());
        set_sidebar_width(if store.read(cx).prefs().sidebar_collapsed { sidebar::NARROW } else { sidebar::WIDE });
        let host_handle = host.clone();
        let prefs_net = store.read(cx).prefs().clone();
        apply_network_prefs(&host_handle, &prefs_net, cx);
        let (md_rt, md_access, md_exp) = {
            let p = store.read(cx).prefs();
            (p.mangadex_refresh_token.clone(), p.mangadex_access_token.clone(), p.mangadex_token_expires_at)
        };
        let md_now = store::now_ms();
        let md_needs_start_renew = !md_rt.trim().is_empty() && (md_access.is_empty() || md_exp == 0 || md_now + 120_000 >= md_exp);
        if md_needs_start_renew && let Some(_md_guard) = track::try_begin_mangadex_renew(md_now, false) {
            let store_md = store.clone();
            let host_md = host_handle.clone();
            let md_rt_sent = md_rt.clone();
            cx.spawn(async move |_, cx| {
                let _guard = _md_guard;
                let res = cx.background_executor().spawn(async move { track::refresh_mangadex_auth(&md_rt) }).await;
                match res {
                    Ok((access, new_rt, expires_at)) => {
                        let applied = cx.update(|cx| {
                            if store_md.read(cx).prefs().mangadex_refresh_token != md_rt_sent {
                                return false;
                            }
                            store_md.update(cx, |s, cx| {
                                s.edit_prefs(cx, |p| {
                                    p.mangadex_refresh_token = new_rt;
                                    p.mangadex_access_token = access.clone();
                                    p.mangadex_token_expires_at = expires_at;
                                })
                            });
                            true
                        });
                        if applied {
                            diag::record(2, "mangadex", "Renewed MangaDex OAuth token");
                            let _ = host_md.set_mangadex_auth(&access, expires_at).await;
                        }
                    }
                    Err(e) => diag::record(1, "mangadex", &e),
                }
            })
            .detach();
        }
        let registry = cx.new(|cx| Registry::new(host, data_dir.clone(), cx));
        let repos = store.read(cx).repos().to_vec();
        registry.update(cx, |r, cx| r.load_cached_index(repos, cx));
        let library = cx.new(|cx| Library::new(store.clone(), registry.clone(), cache.clone(), cx));
        let browse = cx.new(|cx| Browse::new(registry.clone(), store.clone(), cache.clone(), cx));
        let sources_view = cx.new(|cx| sources::SourcesView::new(registry.clone(), store.clone(), cache.clone(), cx));
        let global = cx.new(|cx| global::GlobalSearch::new(registry.clone(), store.clone(), cache.clone(), cx));
        let menu = menu::init(store.clone(), cx);
        let subs = vec![
            cx.subscribe_in(&menu, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)),
            cx.subscribe_in(&menu, window, |this, _, ev: &saved::OpenSaved, window, cx| this.open_saved(ev, window, cx)),
            cx.subscribe_in(&menu, window, |this, _, ev: &library::BulkMigrate, window, cx| {
                this.open_mass_migrate(ev.0.clone(), window, cx);
            }),
            cx.subscribe_in(&menu, window, |this, _, ev: &Resume, window, cx| this.resume(ev, window, cx)),
            cx.observe(&registry, |this, _, cx| this.sync_nsfw(cx)),
            cx.observe(&store, |this, _, cx| this.sync_lock_timer(cx)),
            cx.subscribe_in(&browse, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)),
            cx.subscribe_in(&sources_view, window, |this, _, ev: &sources::SelectSource, window, cx| {
                this.open_source_view(&ev.id, ev.latest, window, cx);
            }),
            cx.subscribe_in(&sources_view, window, |this, _, ev: &sources::MigrateSource, window, cx| {
                this.open_mass_migrate(ev.0.clone(), window, cx);
            }),
            cx.subscribe_in(&global, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)),
            cx.subscribe_in(&global, window, |this, _, ev: &global::SeeAll, window, cx| {
                this.open_source_search(&ev.source_id, ev.query.clone(), window, cx);
            }),
            cx.subscribe_in(&library, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)),
            cx.subscribe_in(&library, window, |this, _, ev: &Resume, window, cx| this.resume(ev, window, cx)),
            cx.subscribe_in(&library, window, |this, _, _: &GoBrowse, window, cx| this.show(Tab::Browse, window, cx)),
            cx.subscribe_in(&library, window, |this, _, ev: &library::BulkMigrate, window, cx| {
                this.open_mass_migrate(ev.0.clone(), window, cx);
            }),
        ];
        let tab = match store.read(cx).prefs().start_on.as_str() {
            _ if demo().is_some() => Tab::Browse,
            "updates" => Tab::Updates,
            "history" => Tab::History,
            _ => Tab::Library,
        };
        // NANO_TAB=library|browse|extensions|history|settings|search starts on that tab (debug builds only).
        let tab = if cfg!(debug_assertions) {
            match std::env::var("NANO_TAB").as_deref() {
                Ok("library") => Tab::Library,
                Ok("browse") => Tab::Browse,
                Ok("extensions") => Tab::Extensions,
                Ok("history") => Tab::History,
                Ok("feed") => Tab::Feed,
                Ok("stats") => Tab::Stats,
                Ok("settings") => Tab::Settings,
                Ok("search") => Tab::Search,
                _ => tab,
            }
        } else {
            tab
        };
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let banner = cx.new(|cx| update::Banner::new(store.clone(), cx));
        cx.spawn({
            let store = store.clone();
            async move |_, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                cx.update(|cx| update::check(store, false, cx));
            }
        })
        .detach();
        // Periodically check scheduled auto-backups and library refreshes.
        // Stored on Root so dropping Root cancels the loop immediately (and skips ticks while locked/minimized).
        let scheduler_task = cx.spawn({
            let store = store.clone();
            let library = library.clone();
            let host_md_sched = host_handle.clone();
            async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
                    let keep = this.update(cx, |root, cx| {
                        if root.locked || is_window_minimized(root.root_hwnd) {
                            return;
                        }
                        let now = store::now_ms();
                        let (bk_h, bk_last, up_h, up_last, wd_auto, wd_url, wd_user, wd_pass, wd_last, wd_etag, md_rt, md_exp) = {
                            let p = store.read(cx).prefs();
                            (
                                p.auto_backup_hours,
                                p.last_auto_backup,
                                p.auto_update_hours,
                                p.last_library_update,
                                p.webdav_auto_sync,
                                p.webdav_url.clone(),
                                p.webdav_user.clone(),
                                p.webdav_pass.clone(),
                                p.webdav_last_sync,
                                p.webdav_last_etag.clone(),
                                p.mangadex_refresh_token.clone(),
                                p.mangadex_token_expires_at,
                            )
                        };
                        let md_due = !md_rt.trim().is_empty() && (md_exp == 0 || now + 120_000 >= md_exp);
                        if md_due && let Some(_md_guard) = track::try_begin_mangadex_renew(now, true) {
                            let store_md = store.clone();
                            let host_md = host_md_sched.clone();
                            let md_rt_sent = md_rt.clone();
                            cx.spawn(async move |_, cx| {
                                let _guard = _md_guard;
                                let res = cx.background_executor().spawn(async move { track::refresh_mangadex_auth(&md_rt) }).await;
                                match res {
                                    Ok((access, new_rt, expires_at)) => {
                                        let applied = cx.update(|cx| {
                                            if store_md.read(cx).prefs().mangadex_refresh_token != md_rt_sent {
                                                return false;
                                            }
                                            store_md.update(cx, |s, cx| {
                                                s.edit_prefs(cx, |p| {
                                                    p.mangadex_refresh_token = new_rt;
                                                    p.mangadex_access_token = access.clone();
                                                    p.mangadex_token_expires_at = expires_at;
                                                })
                                            });
                                            true
                                        });
                                        if applied {
                                            diag::record(2, "mangadex", "Renewed MangaDex OAuth token");
                                            let _ = host_md.set_mangadex_auth(&access, expires_at).await;
                                        }
                                    }
                                    Err(e) => diag::record(1, "mangadex", &e),
                                }
                            }).detach();
                        }
                        // Heal future timestamps after backward NTP/DST clock jumps so jobs never stall.
                        let bk_elapsed = elapsed_since_ms(now, bk_last);
                        if bk_elapsed.is_none() {
                            store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.last_auto_backup = now));
                        }
                        let up_elapsed = elapsed_since_ms(now, up_last);
                        if up_elapsed.is_none() {
                            store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.last_library_update = now));
                        }
                        let wd_elapsed = elapsed_since_ms(now, wd_last);
                        if wd_elapsed.is_none() {
                            store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.webdav_last_sync = now));
                        }
                        if bk_h > 0
                            && bk_elapsed.is_some_and(|d| d >= (bk_h as i64) * 3_600_000)
                        {
                            let (snap, dir, keep) = store.read(cx).prepare_auto_backup_snapshot();
                            let store_bg = store.clone();
                            cx.spawn(async move |_, cx| {
                                let res = cx.background_executor().spawn(async move {
                                    let (bytes, _) = snap.build_tachibk()?;
                                    store::Store::write_auto_backup(bytes, dir, keep)
                                }).await;
                                if res.is_ok() {
                                    cx.update(|cx| {
                                        store_bg.update(cx, |s, cx| s.edit_prefs(cx, |p| p.last_auto_backup = now));
                                    });
                                }
                            }).detach();
                        }
                        if up_h > 0 && up_elapsed.is_some_and(|d| d >= (up_h as i64) * 3_600_000) {
                            store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.last_library_update = now));
                            library.update(cx, |l, cx| l.refresh_all(cx));
                        }
                        if wd_auto
                            && !wd_url.trim().is_empty()
                            && wd_elapsed.is_some_and(|d| d >= 15 * 60_000)
                            && let Some(wd_guard) = webdav::try_acquire_sync()
                        {
                            let store_wd = store.clone();
                            cx.spawn(async move |_, cx| {
                                let _wd_guard = wd_guard;
                                let url_probe = wd_url.clone();
                                let user_probe = wd_user.clone();
                                let pass_probe = wd_pass.clone();
                                let probe = cx
                                    .background_executor()
                                    .spawn(async move { webdav::probe_for_sync(&url_probe, &user_probe, &pass_probe, &wd_etag) })
                                    .await;
                                let cond = match probe {
                                    Err(e) => {
                                        diag::record(1, "webdav", &e);
                                        return;
                                    }
                                    Ok(webdav::SyncProbe::ReadyToUpload(cond)) => cond,
                                    Ok(webdav::SyncProbe::PullRemote(dl)) => {
                                        let merged = cx.update(|cx| {
                                            if store_wd.read(cx).prefs().webdav_url != wd_url {
                                                return Err("WebDAV URL changed mid-sync".to_string());
                                            }
                                            store_wd.update(cx, |s, cx| s.restore(dl.bytes, cx))
                                        });
                                        match merged {
                                            Ok(n) => diag::record(2, "webdav", &format!("Merged remote WebDAV backup ({n} series)")),
                                            Err(e) => {
                                                diag::record(1, "webdav", &e);
                                                return;
                                            }
                                        }
                                        dl.version.upload_condition()
                                    }
                                };
                                let is_json = webdav::is_json_target(&wd_url);
                                let built = cx.update(|cx| {
                                    if store_wd.read(cx).prefs().webdav_url != wd_url {
                                        return None;
                                    }
                                    let s = store_wd.read(cx);
                                    Some(if is_json {
                                        (Some(s.backup_json_snapshot()), None)
                                    } else {
                                        (None, Some(s.backup_snapshot()))
                                    })
                                });
                                let Some((json_snap, tb_snap)) = built else {
                                    return;
                                };
                                let url_up = wd_url.clone();
                                let user_up = wd_user.clone();
                                let pass_up = wd_pass.clone();
                                let res = cx
                                    .background_executor()
                                    .spawn(async move {
                                        let bytes = if let Some(js) = json_snap {
                                            js.build_json()?.0
                                        } else {
                                            tb_snap.unwrap().build_tachibk()?.0
                                        };
                                        webdav::upload_with_meta(&url_up, &user_up, &pass_up, bytes, cond)
                                    })
                                    .await;
                                match res {
                                    Ok(webdav::UploadOutcome::Uploaded { message, version }) => {
                                        diag::record(2, "webdav", &message);
                                        let tok = version.and_then(|v| v.token().map(str::to_owned)).unwrap_or_default();
                                        cx.update(|cx| {
                                            store_wd.update(cx, |s, cx| {
                                                if s.prefs().webdav_url == wd_url {
                                                    s.edit_prefs(cx, |p| {
                                                        p.webdav_last_sync = now;
                                                        p.webdav_last_etag = tok;
                                                    });
                                                }
                                            });
                                        });
                                    }
                                    Ok(webdav::UploadOutcome::PreconditionFailed) => {
                                        // Concurrent remote update: pull & merge once without overwriting.
                                        let url_dl = wd_url.clone();
                                        let user_dl = wd_user.clone();
                                        let pass_dl = wd_pass.clone();
                                        let dl_res = cx
                                            .background_executor()
                                            .spawn(async move { webdav::download_with_meta(&url_dl, &user_dl, &pass_dl) })
                                            .await;
                                        if let Ok(Some(dl)) = dl_res {
                                            let tok = dl.version.token().unwrap_or_default().to_owned();
                                            let merged = cx.update(|cx| {
                                                if store_wd.read(cx).prefs().webdav_url != wd_url {
                                                    return Err("WebDAV URL changed mid-sync".to_string());
                                                }
                                                let n = store_wd.update(cx, |s, cx| s.restore(dl.bytes, cx))?;
                                                store_wd.update(cx, |s, cx| {
                                                    s.edit_prefs(cx, |p| {
                                                        p.webdav_last_sync = now;
                                                        p.webdav_last_etag = tok;
                                                    });
                                                });
                                                Ok(n)
                                            });
                                            match merged {
                                                Ok(n) => diag::record(2, "webdav", &format!("Remote changed during upload; merged {n} series")),
                                                Err(e) => diag::record(1, "webdav", &e),
                                            }
                                        } else {
                                            diag::record(1, "webdav", "Remote changed during upload (HTTP 412); skipped overwrite");
                                        }
                                    }
                                    Err(e) => diag::record(1, "webdav", &e),
                                }
                            }).detach();
                        }
                    });
                    if keep.is_err() {
                        break;
                    }
                }
            }
        });
        let lock_pin = cx.new(|cx| {
            let mut i = input::TextInput::new("Enter App Lock PIN", cx);
            i.secret = true;
            i.icon = false;
            i
        });
        cx.subscribe(&lock_pin, |this: &mut Root, _, _: &input::InputEvent, cx| this.unlock_with_pin(cx)).detach();
        let start_locked = {
            let p = store.read(cx).prefs();
            p.app_lock_enabled && can_lock_app(&p.privacy_pin_hash, p.app_lock_hello)
        };
        let hello_auto = start_locked && store.read(cx).prefs().app_lock_hello;
        let mut root = Root {
            cache,
            store,
            registry,
            tab,
            browse_sub: BrowseSub::Sources,
            browse_in_source: false,
            downloads_sub: DownloadsSub::Queue,
            browse_tabs: segmented::Segmented::new(&["Sources", "Extensions", "Migrate"], 0),
            downloads_tabs: segmented::Segmented::new(&["Queue", "Downloaded"], 0),
            library,
            browse,
            sources_view,
            global,
            catalog: None,
            history: None,
            feed: None,
            stats: None,
            saved: None,
            settings: None,
            manga: None,
            migrate: None,
            reader: None,
            menu,
            palette: None,
            shortcuts_open: false,
            check: None,
            check_sub: None,
            ext_check: None,
            ext_settings: None,
            banner,
            closing: None,
            panel_moves: 0,
            sidebar_moves: 0,
            pin_menu: None,
            side_moves: Default::default(),
            side_scroll: Default::default(),
            icons: Default::default(),
            locked: start_locked,
            last_activity: std::time::Instant::now(),
            lock_pin,
            lock_err: String::new(),
            lock_busy: false,
            lock_failures: 0,
            lock_retry_at: None,
            legacy_data_notice: LEGACY_FALLBACK_NOTE.get().cloned(),
            toast: None,
            toast_seq: 0,
            clearing_cookies: false,
            host_handle,
            data_dir,
            root_hwnd: security::window_hwnd(window),
            _scheduler_task: scheduler_task,
            lock_timer_task: None,
            lock_timer_on: false,
            focus,
            _subs: subs,
        };
        root.sync_lock_timer(cx);
        if hello_auto {
            let launch_hwnd = security::window_hwnd(window);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.locked {
                        this.unlock_with_hello(launch_hwnd, cx);
                    }
                });
            })
            .detach();
        }
        // Start the same way tabs switch, so each screen's events are heard
        root.show(tab, window, cx);
        root
    }

    /// Starts the 15s idle-lock poller only while App Lock auto-lock is enabled; cancels it immediately when off.
    fn sync_lock_timer(&mut self, cx: &mut Context<Self>) {
        let want = {
            let p = self.store.read(cx).prefs();
            p.app_lock_enabled && p.app_lock_idle_mins > 0 && can_lock_app(&p.privacy_pin_hash, p.app_lock_hello)
        };
        if want == self.lock_timer_on {
            return;
        }
        self.lock_timer_on = want;
        if !want {
            self.lock_timer_task = None;
            return;
        }
        self.lock_timer_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(15)).await;
                let keep = this.update(cx, |this, cx| {
                    if this.locked {
                        return;
                    }
                    let p = this.store.read(cx).prefs();
                    if p.app_lock_enabled && p.app_lock_idle_mins > 0 && can_lock_app(&p.privacy_pin_hash, p.app_lock_hello) {
                        let limit = std::time::Duration::from_secs(p.app_lock_idle_mins as u64 * 60);
                        if idle_elapsed(this.last_activity) >= limit {
                            this.locked = true;
                            this.lock_err.clear();
                            cx.notify();
                        }
                    }
                });
                if keep.is_err() {
                    break;
                }
            }
        }));
    }

    fn flush_on_quit(&mut self, cx: &mut Context<Self>) {
        self.check.take();
        self.check_sub.take();
        self.ext_check.take();
        if let Some((reader, _)) = self.reader.as_ref() {
            reader.update(cx, |r, cx| r.flush_session(cx));
        }
        self.store.update(cx, |s, _| s.flush());
    }

    fn touch_activity(&mut self) {
        if !self.locked {
            self.last_activity = std::time::Instant::now();
            note_activity();
        }
    }

    fn unlock_with_pin(&mut self, cx: &mut Context<Self>) {
        if self.lock_busy {
            return;
        }
        if let Some(until) = self.lock_retry_at {
            if let Some(rem) = until.checked_duration_since(std::time::Instant::now()) {
                let secs = rem.as_secs().max(1);
                self.lock_err = format!("Too many wrong attempts. Try again in {secs}s.");
                return cx.notify();
            }
            self.lock_retry_at = None;
        }
        let entered = self.lock_pin.read(cx).text.clone();
        let expected = self.store.read(cx).prefs().privacy_pin_hash.clone();
        self.lock_busy = true;
        self.lock_err = "Verifying…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (ok, upgraded) = cx
                .background_executor()
                .spawn(async move {
                    let (ok, needs_rehash) = store::verify_pin(&entered, &expected);
                    let upgraded = (ok && needs_rehash).then(|| security::try_pin_hash(&entered).ok()).flatten();
                    (ok, upgraded)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.lock_busy = false;
                if !this.locked {
                    return;
                }
                if ok {
                    if let Some(hash) = upgraded {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.privacy_pin_hash = hash));
                    }
                    this.locked = false;
                    this.lock_failures = 0;
                    this.lock_retry_at = None;
                    this.lock_err.clear();
                    this.last_activity = std::time::Instant::now();
                    this.lock_pin.update(cx, |i, cx| i.clear(cx));
                } else {
                    this.lock_failures = this.lock_failures.saturating_add(1);
                    let wait = lock_backoff_secs(this.lock_failures);
                    if wait > 0 {
                        this.lock_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(wait));
                        this.lock_err = format!("Incorrect PIN. Try again in {wait}s.");
                    } else {
                        this.lock_err = "Incorrect PIN.".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock_with_hello(&mut self, hwnd: Option<isize>, cx: &mut Context<Self>) {
        if self.lock_busy {
            return;
        }
        self.lock_busy = true;
        self.lock_err = "Waiting for Windows Hello…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { security::verify_windows_hello("Unlock KuroYomi library", hwnd) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.lock_busy = false;
                match res {
                    security::HelloResult::Verified => {
                        this.locked = false;
                        this.lock_failures = 0;
                        this.lock_retry_at = None;
                        this.lock_err.clear();
                        this.last_activity = std::time::Instant::now();
                        this.lock_pin.update(cx, |i, cx| i.clear(cx));
                    }
                    security::HelloResult::Cancelled => this.lock_err.clear(),
                    security::HelloResult::Failed(e) => this.lock_err = e,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Remembers which sources the repos flag as 18+, or as mixing 18+ in, so they can be hidden.
    fn sync_nsfw(&mut self, cx: &mut Context<Self>) {
        let (nsfw, mixed): (Vec<String>, Vec<String>) = {
            let Some(index) = self.registry.read(cx).index.clone() else { return };
            // Only sources in use: installed ones, and ones a saved series came from.
            let mut used: std::collections::HashSet<String> = self.store.read(cx).all_series().iter().map(|s| s.source.clone()).collect();
            used.extend(self.registry.read(cx).sources.iter().map(|s| s.id.clone()));
            let ids = |flag: fn(&extensions::Ext) -> bool| -> Vec<String> {
                index.iter().filter(|e| flag(e)).flat_map(|e| e.source_ids.iter()).filter(|id| used.contains(*id)).cloned().collect()
            };
            (ids(|e| e.nsfw), ids(|e| e.mixed))
        };
        let p = self.store.read(cx).prefs();
        if nsfw.iter().all(|id| p.nsfw_sources.contains(id)) && mixed.iter().all(|id| p.mixed_sources.contains(id)) {
            return;
        }
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| {
                for (known, new) in [(&mut p.nsfw_sources, nsfw), (&mut p.mixed_sources, mixed)] {
                    for id in new {
                        if !known.contains(&id) {
                            known.push(id);
                        }
                    }
                }
            })
        });
    }

    fn zoom_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        set_zoom(zoom() + delta);
        let z = zoom();
        self.store.update(cx, |s, cx| s.set_zoom(z, cx));
        cx.refresh_windows();
    }

    fn open_source_view(&mut self, id: &str, latest: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Tab::Browse, window, cx);
        self.browse_sub = BrowseSub::Sources;
        self.browse_in_source = true;
        self.browse_tabs.pick(0);
        self.sources_view.update(cx, |s, cx| s.set_migrate_mode(false, cx));
        self.browse.update(cx, |b, cx| {
            if latest {
                b.select_latest(id, cx);
            } else {
                b.select(id, cx);
            }
        });
    }

    fn open_source_search(&mut self, id: &str, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Tab::Browse, window, cx);
        self.browse_sub = BrowseSub::Sources;
        self.browse_in_source = true;
        self.browse_tabs.pick(0);
        self.sources_view.update(cx, |s, cx| s.set_migrate_mode(false, cx));
        self.browse.update(cx, |b, cx| b.search_for(id, query, cx));
    }

    fn show(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader.is_some() {
            self.close_reader(window, cx);
        }
        self.shortcuts_open = false;
        let effective = match tab {
            Tab::Extensions => {
                self.browse_sub = BrowseSub::Extensions;
                self.browse_in_source = false;
                self.browse_tabs.pick(1);
                Tab::Browse
            }
            Tab::Saved => {
                self.downloads_sub = DownloadsSub::Downloaded;
                self.downloads_tabs.pick(1);
                Tab::Downloads
            }
            Tab::Downloads => {
                self.downloads_sub = DownloadsSub::Queue;
                self.downloads_tabs.pick(0);
                Tab::Downloads
            }
            Tab::Browse => {
                self.browse_sub = BrowseSub::Sources;
                self.browse_in_source = false;
                self.browse_tabs.pick(0);
                self.sources_view.update(cx, |s, cx| s.set_migrate_mode(false, cx));
                Tab::Browse
            }
            other => other,
        };
        self.tab = effective;
        self.menu.update(cx, |m, cx| m.close(cx));
        self.library.update(cx, |l, cx| {
            l.close_errors(cx);
            l.updates_page = effective == Tab::Updates;
            // Recount on coming back, in case files changed outside KuroYomi
            l.invalidate_downloads();
            cx.notify();
        });
        self.close_manga(cx);
        self.migrate = None;
        match tab {
            Tab::Extensions if self.catalog.is_none() => {
                let registry = self.registry.clone();
                let (store, cache) = (self.store.clone(), self.cache.clone());
                self.catalog = Some(cx.new(|cx| Catalog::new(registry, store, cache, cx)));
            }
            Tab::History if self.history.is_none() => {
                let (store, registry, cache) = (self.store.clone(), self.registry.clone(), self.cache.clone());
                let history = cx.new(|cx| History::new(store, registry, cache, cx));
                self._subs.push(cx.subscribe_in(&history, window, |this, _, ev: &Resume, window, cx| this.resume(ev, window, cx)));
                self._subs.push(cx.subscribe_in(&history, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)));
                self.history = Some(history);
            }
            Tab::Feed if self.feed.is_none() => {
                let (registry, store, cache) = (self.registry.clone(), self.store.clone(), self.cache.clone());
                let feed = cx.new(|cx| feed::Feed::new(registry, store, cache, cx));
                self._subs.push(cx.subscribe_in(&feed, window, |this, _, ev: &OpenManga, window, cx| this.open_manga(ev, window, cx)));
                self._subs.push(cx.subscribe_in(&feed, window, |this, _, ev: &global::SeeAll, window, cx| {
                    this.open_source_view(&ev.source_id, true, window, cx);
                }));
                self.feed = Some(feed);
            }
            Tab::Stats if self.stats.is_none() => {
                let store = self.store.clone();
                self.stats = Some(cx.new(|cx| stats::StatsView::new(store, cx)));
            }
            Tab::Saved => {
                if let Some(saved) = &self.saved {
                    saved.update(cx, |s, cx| s.rescan(cx));
                } else {
                    let (store, registry, cache) = (self.store.clone(), self.registry.clone(), self.cache.clone());
                    let saved = cx.new(|cx| saved::Saved::new(store, registry, cache, cx));
                    self._subs.push(cx.subscribe_in(&saved, window, |this, _, ev: &saved::OpenSaved, window, cx| this.open_saved(ev, window, cx)));
                    self.saved = Some(saved);
                }
            }
            Tab::Settings if self.settings.is_none() => {
                let store = self.store.clone();
                let settings = cx.new(|cx| settings::Settings::new(store, cx));
                self._subs.push(cx.subscribe_in(&settings, window, |this, _, ev: &settings::SettingsEvent, window, cx| match ev {
                    settings::SettingsEvent::ClearCovers => {
                        let evicted = this.cache.update(cx, |c, _| c.clear());
                        drop_images(cx, None, evicted);
                        cx.notify();
                    }
                    settings::SettingsEvent::ApplyNetwork => {
                        let p = this.store.read(cx).prefs().clone();
                        apply_network_prefs(&this.host_handle, &p, cx);
                    }
                    settings::SettingsEvent::OpenExtensions => this.show(Tab::Extensions, window, cx),
                    settings::SettingsEvent::OpenShortcuts => this.open_shortcuts(cx),
                    settings::SettingsEvent::ApplyAppIcon => app_icon::apply_to_window(window),
                    settings::SettingsEvent::ResetBrowserOnly => {
                        let host = this.host_handle.clone();
                        let settings_ent = this.settings.clone();
                        cx.spawn(async move |this, cx| {
                            let res = host.reset_browser_only().await;
                            let (msg, is_err) = match res {
                                Ok(v) => {
                                    let n = v.as_i64().unwrap_or(0);
                                    diag::record(2, "network", &format!("Reset browser-only hosts ({n} cleared)"));
                                    (format!("Reset {n} browser-only host/session entry(ies)."), false)
                                }
                                Err(e) => {
                                    diag::record(1, "network", &format!("Reset browser-only hosts failed: {e}"));
                                    (format!("Couldn't reset browser-only hosts: {e}"), true)
                                }
                            };
                            let _ = this.update(cx, |this, cx| {
                                if let Some(s) = &settings_ent {
                                    s.update(cx, |s, cx| s.set_maint_note(msg.clone(), cx));
                                }
                                this.show_toast(msg, is_err, cx);
                            });
                        })
                        .detach();
                    }
                }));
                self.settings = Some(settings);
            }
            _ => {}
        }
        cx.notify();
    }

    fn show_toast(&mut self, msg: String, is_error: bool, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some((msg, is_error, seq));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|(_, _, s)| *s == seq) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_manga(&mut self, ev: &OpenManga, window: &mut Window, cx: &mut Context<Self>) {
        let (source, manga, cache, store) = (ev.source.clone(), ev.manga.clone(), self.cache.clone(), self.store.clone());
        let view = cx.new(|cx| MangaView::new(source, cache, store, manga, cx));
        self.attach_manga(view, window, cx);
    }

    fn open_saved(&mut self, ev: &saved::OpenSaved, window: &mut Window, cx: &mut Context<Self>) {
        let (source, manga, chapters, cache, store) = (ev.source.clone(), ev.manga.clone(), ev.chapters.clone(), self.cache.clone(), self.store.clone());
        let view = cx.new(|cx| MangaView::local(source, cache, store, manga, chapters, cx));
        self.attach_manga(view, window, cx);
    }

    fn attach_manga(&mut self, view: Entity<MangaView>, window: &mut Window, cx: &mut Context<Self>) {
        let sub = cx.subscribe_in(&view, window, |this, view, ev: &MangaEvent, window, cx| match ev {
            MangaEvent::Back => this.close_manga(cx),
            MangaEvent::Read { chapters, index, page } => {
                let (source, manga) = { let v = view.read(cx); (v.source.clone(), v.manga.clone()) };
                this.open_reader(source, manga, chapters.clone(), *index, *page, window, cx);
            }
            MangaEvent::Migrate => {
                let saved = { let v = view.read(cx); this.store.read(cx).get(&v.source.id, v.manga["url"].as_str().unwrap_or_default()).cloned() };
                if let Some(series) = saved {
                    this.open_migrate(series, window, cx);
                }
            }
            MangaEvent::SearchQuery(query) => {
                let query = query.clone();
                this.show(Tab::Search, window, cx);
                this.global.update(cx, |g, cx| g.search(query, cx));
            }
            MangaEvent::SourceSettings(source_id) => {
                let reg = this.registry.read(cx);
                let Some(pkg) = reg.sources.iter().find(|s| s.id == *source_id).map(|s| s.pkg.clone()) else {
                    return;
                };
                let enabled = reg.enabled_languages(&pkg, this.store.read(cx));
                let mut infos: Vec<_> = reg.sources.iter().filter(|s| s.pkg == pkg).cloned().collect();
                infos.sort_by_key(|s| (!enabled.contains(&s.lang), s.lang.clone()));
                let sources: Vec<_> = infos.iter().filter_map(|s| reg.source(&s.id)).collect();
                if sources.is_empty() {
                    return;
                }
                let store = this.store.clone();
                let view = cx.new(|cx| ext_settings::ExtSettings::new(sources, enabled, pkg, store, cx));
                let sub = cx.subscribe(&view, |this, _, _: &ext_settings::Close, cx| {
                    this.ext_settings = None;
                    cx.notify();
                });
                this.ext_settings = Some((view, sub));
                cx.notify();
            }
        });
        if self.manga.is_none() {
            self.panel_moves += 1;
        }
        self.closing = None;
        self.manga = Some((view, sub));
        cx.notify();
    }

    fn close_manga(&mut self, cx: &mut Context<Self>) {
        let Some((view, _)) = self.manga.take() else { return };
        if let Some(saved) = &self.saved {
            saved.update(cx, |s, cx| s.rescan(cx));
        }
        self.closing = Some(view);
        self.panel_moves += 1;
        let moves = self.panel_moves;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLIDE).await;
            let _ = this.update(cx, |this, cx| {
                if this.panel_moves == moves {
                    this.closing = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn open_migrate(&mut self, series: store::Series, window: &mut Window, cx: &mut Context<Self>) {
        self.open_mass_migrate(vec![series], window, cx);
    }

    fn open_mass_migrate(&mut self, queue: Vec<store::Series>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = queue.first().cloned() else { return };
        let rest: Vec<store::Series> = queue.into_iter().skip(1).collect();
        let (registry, store, cache) = (self.registry.clone(), self.store.clone(), self.cache.clone());
        let view = cx.new(|cx| migrate::Migrate::mass(first, rest, &registry, store, cache, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &migrate::MigrateEvent, window, cx| {
            this.migrate = None;
            if let migrate::MigrateEvent::Done { source, manga } = ev {
                this.open_manga(&OpenManga { source: source.clone(), manga: manga.clone() }, window, cx);
            }
            cx.notify();
        });
        self.migrate = Some((view, sub));
        cx.notify();
    }

    fn resume(&mut self, ev: &Resume, window: &mut Window, cx: &mut Context<Self>) {
        self.open_reader(ev.source.clone(), ev.manga.clone(), ev.chapters.clone(), ev.index, ev.page, window, cx);
    }

    fn checking(&self, cx: &App) -> bool {
        self.check.iter().chain(self.ext_check.iter().map(|c| &c.1)).any(|c| c.read(cx).is_open())
    }

    fn close_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((reader, _)) = self.reader.take() else { return };
        reader.update(cx, |r, cx| {
            r.flush_session(cx);
            r.release_all(Some(window), cx);
            r.release_previews(Some(window), cx);
            r.leave_fullscreen(window);
        });
        sync::run(self.store.clone(), cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcuts_open = !self.shortcuts_open;
        cx.notify();
    }

    fn shortcuts_modal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.shortcuts_open {
            return None;
        }
        let mod_key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl " };
        let rows: Vec<(&str, String)> = vec![
            ("Library / Updates / History", format!("{mod_key}1 / 2 / 3")),
            ("Downloaded / Browse / Downloads", format!("{mod_key}4 / 5 / 6")),
            ("Extensions / Statistics / Feed", format!("{mod_key}7 / 8 / 9")),
            ("Global Search", format!("{mod_key}Shift F")),
            ("Command palette", format!("{mod_key}K")),
            ("Settings", format!("{mod_key},")),
            ("Toggle sidebar", format!("{mod_key}\\")),
            ("Zoom in / out / reset", format!("{mod_key}+ / - / 0")),
            ("Keyboard shortcuts", format!("{mod_key}/")),
            ("Close overlay / panel / reader", "Esc".into()),
            ("Reader: next / previous page", "← / → · Space".into()),
            ("Reader: scroll (vertical)", "↑ / ↓ · W / S · Space".into()),
            ("Reader: home / end", "Home / End".into()),
            ("Reader: toggle vertical / paged", "V".into()),
            ("Reader: double page / offset", "D / O".into()),
            ("Reader: gap / auto-scroll", "G / A".into()),
            ("Reader: bookmark / browser", "M / B".into()),
            ("Reader: zoom in / out / reset", "+ / - / 0".into()),
            ("Reader: fullscreen / HUD", "F / F11 · H".into()),
        ];
        Some(
            div()
                .id("shortcuts-modal")
                .absolute()
                .inset_0()
                .bg(theme::scrim(0x8C))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.shortcuts_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("shortcuts-box")
                        .w(u(520.))
                        .max_w_full()
                        .p(u(22.))
                        .rounded(u(14.))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .bg(rgb(theme::surface()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(12.))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().font_family(fonts::display()).font_weight(FontWeight::EXTRA_BOLD).text_size(u(22.)).child("KEYBOARD SHORTCUTS"))
                                .child(div().id("shortcuts-close").cursor_pointer().child(ui::kbd("Esc")).on_click(cx.listener(|this, _, _, cx| {
                                    this.shortcuts_open = false;
                                    cx.notify();
                                }))),
                        )
                        .child(div().h(px(1.)).bg(rgb(theme::rule())))
                        .children(rows.into_iter().map(|(label, key)| {
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(u(12.))
                                .text_size(u(13.))
                                .child(div().text_color(rgb(theme::body())).child(label))
                                .child(ui::kbd(key))
                        })),
                ),
        )
    }

    fn browse_shell(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.browse_sub == BrowseSub::Sources && self.browse_in_source {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .px(u(ui::PAGE_PAD))
                        .pt(u(16.))
                        .flex()
                        .items_center()
                        .child(
                            ui::action_button("back-to-sources", "← Sources", ui::ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                this.browse_in_source = false;
                                cx.notify();
                            })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(self.browse.clone()))
                .into_any_element();
        }
        let ext_updates = self.registry.read(cx).update_count();
        let note = match self.browse_sub {
            BrowseSub::Sources => format!("{} sources", self.registry.read(cx).browsable(self.store.read(cx)).len()),
            BrowseSub::Extensions if ext_updates > 0 => format!("{ext_updates} updates"),
            BrowseSub::Extensions => format!("{} installed", self.registry.read(cx).installed.len()),
            BrowseSub::Migrate => "select a source".into(),
        };
        let body: AnyElement = match self.browse_sub {
            BrowseSub::Sources | BrowseSub::Migrate => self.sources_view.clone().into_any_element(),
            BrowseSub::Extensions => self.catalog.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px(u(ui::PAGE_PAD))
                    .pt(u(ui::TOP_PAD))
                    .pb(u(12.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap(u(14.))
                    .child(div().flex_1().min_w(u(180.)).child(heading("Browse", note)))
                    .child(
                        self.browse_tabs.render("browse-hub-tabs", cx.listener(|this, i: &usize, window, cx| {
                            this.browse_tabs.pick(*i);
                            this.browse_in_source = false;
                            let sub = [BrowseSub::Sources, BrowseSub::Extensions, BrowseSub::Migrate][*i];
                            this.browse_sub = sub;
                            this.sources_view.update(cx, |s, cx| s.set_migrate_mode(sub == BrowseSub::Migrate, cx));
                            if sub == BrowseSub::Extensions {
                                this.show(Tab::Extensions, window, cx);
                            } else {
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        div()
                            .id("browse-global-search")
                            .h(u(ui::CTRL_H))
                            .px(u(14.))
                            .rounded(u(ui::CTRL_H / 2.))
                            .border_1()
                            .border_color(rgb(theme::line()))
                            .bg(rgb(theme::surface()))
                            .flex()
                            .items_center()
                            .gap(u(8.))
                            .cursor_pointer()
                            .text_size(u(13.))
                            .text_color(rgb(theme::muted()))
                            .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                            .child(search_icon())
                            .child("Search all sources…")
                            .on_click(cx.listener(|this, _, window, cx| this.show(Tab::Search, window, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn downloads_shell(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (active, failed) = downloads::get(cx).read(cx).counts();
        let note = match (self.downloads_sub, active, failed) {
            (DownloadsSub::Queue, 0, 0) => "nothing queued".into(),
            (DownloadsSub::Queue, a, 0) => format!("{a} in queue"),
            (DownloadsSub::Queue, a, f) => format!("{a} in queue · {f} failed"),
            (DownloadsSub::Downloaded, _, _) => "offline library".into(),
        };
        let body: AnyElement = match self.downloads_sub {
            DownloadsSub::Queue => downloads::get(cx).into_any_element(),
            DownloadsSub::Downloaded => self.saved.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px(u(ui::PAGE_PAD))
                    .pt(u(ui::TOP_PAD))
                    .pb(u(12.))
                    .border_b_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap(u(14.))
                    .child(div().flex_1().min_w(u(180.)).child(heading("Downloads", note)))
                    .child(
                        self.downloads_tabs.render("downloads-hub-tabs", cx.listener(|this, i: &usize, window, cx| {
                            this.downloads_tabs.pick(*i);
                            this.show(if *i == 0 { Tab::Downloads } else { Tab::Saved }, window, cx);
                        })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn open_reader(
        &mut self,
        source: Source,
        manga: Value,
        chapters: Arc<Vec<Value>>,
        index: usize,
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cache, store) = (self.cache.clone(), self.store.clone());
        let reader = cx.new(|cx| Reader::new(source, cache, store, manga, chapters, index, page, window, cx));
        let sub = cx.subscribe_in(&reader, window, |this, _, _: &ReaderEvent, window, cx| {
            this.close_reader(window, cx);
        });
        self.reader = Some((reader, sub));
        cx.notify();
    }

}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        set_scale_factor(window.scale_factor());
        app_icon::drain_dropped_images(window, cx);
        drain_pending_image_drops(window, cx);
        let title = self.reader.as_ref().map(|(r, _)| r.read(cx).window_title());
        let page = self.page(window, cx);
        titlebar::wrap_with_title(page, title.as_deref(), window)
    }
}

impl Root {
    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        window.set_rem_size(u(16.));
        let root = div()
            .relative()
            .size_full()
            .flex()
            .bg(rgb(theme::bg()))
            .text_color(rgb(theme::text()))
            .font_family(fonts::sans())
            .text_size(u(14.))
            .on_action(cx.listener(|this, _: &ShowLibrary, window, cx| if !this.locked { this.show(Tab::Library, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowUpdates, window, cx| if !this.locked { this.show(Tab::Updates, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowFeed, window, cx| if !this.locked { this.show(Tab::Feed, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowHistory, window, cx| if !this.locked { this.show(Tab::History, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowSaved, window, cx| if !this.locked { this.show(Tab::Saved, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowBrowse, window, cx| if !this.locked { this.show(Tab::Browse, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowDownloads, window, cx| if !this.locked { this.show(Tab::Downloads, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowExtensions, window, cx| if !this.locked { this.show(Tab::Extensions, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowStats, window, cx| if !this.locked { this.show(Tab::Stats, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowGlobalSearch, window, cx| if !this.locked { this.show(Tab::Search, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| if !this.locked { this.show(Tab::Settings, window, cx) }))
            .on_action(cx.listener(|this, _: &ShowShortcuts, _, cx| if !this.locked { this.open_shortcuts(cx) }))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if this.locked {
                    return;
                }
                if this.reader.is_some() {
                    this.close_reader(window, cx);
                }
                this.open_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| if !this.locked { this.toggle_sidebar(cx) }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| if !this.locked { this.zoom_by(0.1, cx) }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| if !this.locked { this.zoom_by(-0.1, cx) }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| if !this.locked { this.zoom_by(1. - zoom(), cx) }))
            .on_action(cx.listener(|this, _: &LockApp, _, cx| {
                let p = this.store.read(cx).prefs();
                if can_lock_app(&p.privacy_pin_hash, p.app_lock_hello) {
                    this.locked = true;
                    this.lock_err.clear();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ApplyNetwork, _, cx| {
                if this.locked {
                    return;
                }
                let p = this.store.read(cx).prefs().clone();
                apply_network_prefs(&this.host_handle, &p, cx);
            }))
            .on_action(cx.listener(|this, _: &ClearHostCookies, _, cx| {
                if this.locked {
                    if let Some(s) = &this.settings {
                        s.update(cx, |s, cx| s.set_cookie_note("Unlock the app before clearing cookies.".into(), false, cx));
                    }
                    return;
                }
                if this.clearing_cookies {
                    return;
                }
                this.clearing_cookies = true;
                let host = this.host_handle.clone();
                let data_dir = this.data_dir.clone();
                let settings_ent = this.settings.clone();
                if let Some(s) = &settings_ent {
                    s.update(cx, |s, cx| s.set_cookie_note("Clearing cookies & WebView data…".into(), true, cx));
                }
                // Suppress WebView->Host cookie sync while clearing, and clear WebView2 *before*
                // host.clear_cookies() destroys BrowserFetch views (prevents aborted clear & resurrection).
                let clear_guard = webviews::begin_cookie_clear();
                let wv_rx = webviews::clear_browsing_data(cx, &data_dir);
                cx.spawn(async move |this, cx| {
                    let wv_res = wv_rx.await.unwrap_or_else(|_| Err("WebView clear task ended unexpectedly".into()));
                    let host_res = host.clear_cookies().await;
                    let (msg, is_err) = match (host_res, wv_res) {
                        (Ok(_), Ok(wv_msg)) => (format!("Cleared host cookies; {wv_msg}"), false),
                        (Ok(_), Err(we)) => (format!("Cleared host cookies; {we}"), true),
                        (Err(he), Ok(wv_msg)) => (format!("Host cookie clear failed ({he}); {wv_msg}"), true),
                        (Err(he), Err(we)) => (format!("Host cookie clear failed ({he}); {we}"), true),
                    };
                    diag::record(if is_err { 1 } else { 2 }, "privacy", &msg);
                    let _ = this.update(cx, |this, cx| {
                        webviews::clear_known_cookies(cx);
                        drop(clear_guard);
                        this.clearing_cookies = false;
                        if let Some(s) = &settings_ent {
                            s.update(cx, |s, cx| s.set_cookie_note(msg.clone(), false, cx));
                        }
                        this.show_toast(msg, is_err, cx);
                    });
                })
                .detach();
            }))
            .on_mouse_down(gpui::MouseButton::Navigate(gpui::NavigationDirection::Back), cx.listener(|this, _, window, cx| {
                if this.locked {
                    return;
                }
                if this.reader.is_some() {
                    this.close_reader(window, cx);
                } else if this.manga.is_some() {
                    this.close_manga(cx);
                } else if this.migrate.is_some() {
                    this.migrate = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, _, _| this.touch_activity()))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(|this, _, _, _| this.touch_activity()))
            .on_mouse_move(cx.listener(|this, _, _, _| this.touch_activity()))
            .on_scroll(cx.listener(|this, _, _, _| this.touch_activity()));
        if let Some((reader, _)) = &self.reader {
            glide::stop(); // Reader runs its own glide & zoom handling.
            return root
                .capture_key_down(cx.listener(|this, _, _, _| this.touch_activity()))
                .child(reader.clone())
                .children(self.shortcuts_modal(cx))
                .children(self.check.clone())
                .children(self.ext_check.as_ref().map(|c| c.1.clone()))
                .children(self.lock_overlay(window, cx));
        }
        let screen: AnyElement = match self.tab {
            _ if self.migrate.is_some() => self.migrate.as_ref().unwrap().0.clone().into_any_element(),
            Tab::Library | Tab::Updates => self.library.clone().into_any_element(),
            Tab::Browse | Tab::Extensions => self.browse_shell(cx),
            Tab::Search => self.global.clone().into_any_element(),
            Tab::Downloads | Tab::Saved => self.downloads_shell(cx),
            Tab::History => self.history.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
            Tab::Feed => self.feed.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
            Tab::Stats => self.stats.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
            Tab::Settings => self.settings.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
        };
        // The series slides open beside the grid, so you keep your place in it.
        let open = self.manga.is_some();
        let view = self.manga.as_ref().map(|(m, _)| m.clone()).or_else(|| self.closing.clone()).filter(|_| self.migrate.is_none());
        let panel = view.map(|view| {
            let (from, to) = if open { (0., manga::PANEL) } else { (manga::PANEL, 0.) };
            div()
                .flex_none()
                .relative()
                .h_full()
                .overflow_hidden()
                .border_l_1()
                .border_color(rgb(theme::rule()))
                .bg(rgb(theme::panel_bg()))
                // A fixed width pinned to the right, so it slides in whole instead of rewrapping.
                .child(div().absolute().top_0().bottom_0().right_0().w(u(manga::PANEL)).child(view))
                .with_animation(("panel", self.panel_moves), Animation::new(SLIDE).with_easing(gpui::ease_out_quint()), move |d, t| {
                    let w = from + (to - from) * t;
                    PANEL.store(w.to_bits(), Ordering::Relaxed);
                    d.w(u(w))
                })
        });
        if panel.is_none() {
            PANEL.store(0f32.to_bits(), Ordering::Relaxed);
        }
        let library = self.library.clone();
        let locked = self.locked;
        if locked || library.read(cx).dial_open(cx) {
            glide::stop();
        }
        root.track_focus(&self.focus)
            .child(glide::catcher(move |cx| locked || library.read(cx).dial_open(cx)))
            .child(self.sidebar(window, cx))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                this.touch_activity();
                if ev.keystroke.key != "escape" {
                    return;
                }
                if this.shortcuts_open {
                    cx.stop_propagation();
                    this.shortcuts_open = false;
                    cx.notify();
                } else if this.menu.read(cx).is_open() {
                    cx.stop_propagation();
                    this.menu.update(cx, |m, cx| m.close(cx));
                } else if this.pin_menu.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                } else if let Some(manga) = this.manga.as_ref().map(|(m, _)| m.clone()) {
                    cx.stop_propagation(); // or macOS would leave full screen too
                    if !manga.update(cx, |m, cx| m.close_overlay(cx)) {
                        this.close_manga(cx);
                    }
                } else if (matches!(this.tab, Tab::Library | Tab::Updates) && this.library.update(cx, |l, cx| l.close_errors(cx)))
                    || (matches!(this.tab, Tab::Browse) && matches!(this.browse_sub, BrowseSub::Sources | BrowseSub::Migrate) && this.sources_view.update(cx, |s, cx| s.close_overlay(cx)))
                {
                    cx.stop_propagation();
                } else if !cfg!(target_os = "macos") && window.is_fullscreen() && !this.checking(cx) {
                    // macOS handles Escape out of fullscreen natively.
                    cx.stop_propagation();
                    window.toggle_fullscreen();
                }
            }))
            .child(div().flex_1().min_w_0().h_full().child(screen))
            .children(panel)
            .child(self.menu.clone())
            .children(self.palette(cx))
            .children(self.shortcuts_modal(cx))
            .children(self.check.clone())
            .children(self.ext_check.as_ref().map(|c| c.1.clone()))
            .children(self.ext_settings.as_ref().map(|c| c.0.clone()))
            .children((!self.checking(cx)).then(|| self.banner.clone()))
            .when_some(self.legacy_data_notice.clone(), |d, note| {
                d.child(
                    div()
                        .id("legacy-data-notice")
                        .absolute()
                        .left(u(20.))
                        .bottom(u(20.))
                        .max_w(u(480.))
                        .px(u(14.))
                        .py(u(10.))
                        .rounded(u(10.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .items_center()
                        .gap(u(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(u(12.))
                                .text_color(rgb(theme::body()))
                                .child(note),
                        )
                        .child(
                            ui::action_button("legacy-data-dismiss", "Dismiss", ui::ButtonTone::Secondary)
                                .h(u(26.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.legacy_data_notice = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(self.toast.clone(), |d, (note, is_err, _)| {
                let bottom_px = if self.library.read(cx).checking().is_some() { 76. } else { 20. };
                d.child(
                    div()
                        .id("app-toast")
                        .absolute()
                        .right(u(20.))
                        .bottom(u(bottom_px))
                        .max_w(u(420.))
                        .px(u(14.))
                        .py(u(10.))
                        .rounded(u(8.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(if is_err { 0xC94A4A } else { theme::line() }))
                        .shadow_lg()
                        .flex()
                        .items_center()
                        .gap(u(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(u(12.))
                                .text_color(rgb(theme::body()))
                                .child(note),
                        )
                        .child(
                            ui::action_button("app-toast-dismiss", "Dismiss", ui::ButtonTone::Secondary)
                                .h(u(24.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toast = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(self.library.read(cx).checking(), |d, (done, total)| {
                let pct = if total > 0 { (done as f32 / total as f32).clamp(0., 1.) } else { 0. };
                d.child(
                    div()
                        .id("global-update-pill")
                        .absolute()
                        .right(u(20.))
                        .bottom(u(20.))
                        .min_w(u(216.))
                        .px(u(12.))
                        .py(u(9.))
                        .rounded(u(12.))
                        .bg(rgb(theme::surface()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(u(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.show(Tab::Updates, window, cx)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(u(8.))
                                .child(
                                    div()
                                        .size(u(7.))
                                        .rounded(u(4.))
                                        .bg(rgb(theme::accent())),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .font_family(fonts::mono())
                                        .text_size(u(11.5))
                                        .text_color(rgb(theme::text()))
                                        .child(format!("Updating {done}/{total}")),
                                )
                                .child(
                                    div()
                                        .id("global-update-stop")
                                        .size(u(20.))
                                        .rounded(u(10.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(u(13.))
                                        .text_color(rgb(theme::muted()))
                                        .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
                                        .child("×")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.library.update(cx, |l, cx| l.stop_updating(cx));
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(u(3.))
                                .rounded(u(2.))
                                .bg(rgb(theme::hover()))
                                .overflow_hidden()
                                .child(div().h_full().w(gpui::relative(pct)).bg(rgb(theme::accent()))),
                        ),
                )
            })
            .children(self.lock_overlay(window, cx))
    }

    fn lock_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        if !self.locked {
            return None;
        }
        let hello_on = self.store.read(cx).prefs().app_lock_hello;
        let has_pin = !self.store.read(cx).prefs().privacy_pin_hash.is_empty();
        let pin_hidden = self.lock_pin.read(cx).secret;
        let subtitle = match (hello_on, has_pin) {
            (true, true) => "Verify with Windows Hello or enter your PIN to unlock your library.",
            (true, false) => "Verify with Windows Hello to unlock your library.",
            (false, true) => "Enter your PIN to unlock your library.",
            (false, false) => "App is locked.",
        };
        let status_dot = if self.lock_busy { 0xC9A24B } else { theme::accent() };
        Some(
            div()
                .id("app-lock-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgb(theme::bg()))
                .flex()
                .items_center()
                .justify_center()
                .p(u(24.))
                .child(
                    div()
                        .relative()
                        .w(u(420.))
                        .max_w_full()
                        .p(u(32.))
                        .rounded(u(18.))
                        .bg(rgb(theme::panel_bg()))
                        .border_1()
                        .border_color(rgb(theme::line()))
                        .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(u(18.))
                                // Subtle centered accent indicator ties the lock card to the active theme.
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .right_0()
                                        .flex()
                                        .justify_center()
                                        .child(
                                            div()
                                                .w(u(76.))
                                                .h(u(3.))
                                                .rounded_b_full()
                                                .bg(rgb(theme::accent())),
                                        ),
                                )
                                // Kanji emblem + title + badge.
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(u(10.))
                                        .child(
                                            gpui::img(app_icon::active_image(app_icon::phys_px(68., window)))
                                                .flex_none()
                                                .size(u(68.)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(u(8.))
                                                .child(
                                                    div()
                                                        .font_family(fonts::display())
                                                        .text_size(u(28.))
                                                        .font_weight(FontWeight::EXTRA_BOLD)
                                                        .text_color(rgb(theme::text()))
                                                        .child(ui::APP_NAME_UPPER),
                                                )
                                                .child(
                                                    div()
                                                        .px(u(8.))
                                                        .py(u(2.))
                                                        .rounded_full()
                                                        .bg(rgb(theme::surface()))
                                                        .border_1()
                                                        .border_color(rgb(theme::rule()))
                                                        .font_family(fonts::mono())
                                                        .text_size(u(10.5))
                                                        .text_color(rgb(theme::muted()))
                                                        .child("LOCKED · 保護"),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .max_w(u(320.))
                                                .text_center()
                                                .text_size(u(13.))
                                                .text_color(rgb(theme::muted()))
                                                .child(subtitle),
                                        ),
                                )
                                // PIN input + show/hide toggle.
                                .when(has_pin, |box_| {
                                    box_.child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .gap(u(8.))
                                            .child(div().flex_1().min_w_0().child(self.lock_pin.clone()))
                                            .child(
                                                div()
                                                    .id("lock-pin-eye")
                                                    .flex_none()
                                                    .size(u(ui::CTRL_H))
                                                    .rounded_full()
                                                    .bg(rgb(theme::surface()))
                                                    .border_1()
                                                    .border_color(rgb(theme::line()))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(rgb(theme::hover())))
                                                    .child(
                                                        gpui::svg()
                                                            .path(if pin_hidden { "icons/eye.svg" } else { "icons/eye-off.svg" })
                                                            .size(u(16.))
                                                            .text_color(rgb(theme::muted())),
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.lock_pin.update(cx, |i, cx| {
                                                            i.set_secret(!i.secret);
                                                            cx.notify();
                                                        });
                                                    })),
                                            ),
                                    )
                                })
                                // Compact status / error feedback pill.
                                .when(!self.lock_err.is_empty(), |box_| {
                                    box_.child(
                                        div()
                                            .w_full()
                                            .px(u(12.))
                                            .py(u(8.))
                                            .rounded(u(10.))
                                            .bg(rgb(theme::surface()))
                                            .border_1()
                                            .border_color(rgb(if self.lock_busy { theme::line() } else { theme::accent() }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .gap(u(8.))
                                            .text_size(u(12.5))
                                            .text_color(rgb(if self.lock_busy { theme::muted() } else { theme::accent_text() }))
                                            .child(div().flex_none().size(u(6.)).rounded_full().bg(rgb(status_dot)))
                                            .child(self.lock_err.clone()),
                                    )
                                })
                                // Actions: primary Unlock (+ divider + Windows Hello when both enabled).
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .gap(u(10.))
                                        .when(has_pin, |col| {
                                            col.child(
                                                ui::action_button("lock-unlock", "Unlock", ui::ButtonTone::Primary)
                                                    .w_full()
                                                    .h(u(40.))
                                                    .rounded_full()
                                                    .on_click(cx.listener(|this, _, _, cx| this.unlock_with_pin(cx))),
                                            )
                                        })
                                        .when(hello_on && has_pin, |col| {
                                            col.child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .items_center()
                                                    .gap(u(10.))
                                                    .child(div().flex_1().h(u(1.)).bg(rgb(theme::rule())))
                                                    .child(div().font_family(fonts::mono()).text_size(u(10.5)).text_color(rgb(theme::faint())).child("OR"))
                                                    .child(div().flex_1().h(u(1.)).bg(rgb(theme::rule()))),
                                            )
                                        })
                                        .when(hello_on, |col| {
                                            col.child(
                                                ui::action_button(
                                                    "lock-hello",
                                                    if self.lock_busy { "Waiting for Windows Hello…" } else if has_pin { "Use Windows Hello" } else { "Unlock with Windows Hello" },
                                                    if has_pin { ui::ButtonTone::Secondary } else { ui::ButtonTone::Primary },
                                                )
                                                .w_full()
                                                .h(u(40.))
                                                .rounded_full()
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let hwnd = security::window_hwnd(window);
                                                    this.unlock_with_hello(hwnd, cx);
                                                })),
                                            )
                                        }),
                                )
                                // Subtle footer hint.
                                .child(
                                    div()
                                        .pt(u(2.))
                                        .font_family(fonts::mono())
                                        .text_size(u(11.))
                                        .text_color(rgb(theme::faint()))
                                        .child(if has_pin { "Press Enter to unlock" } else { "Fingerprint, face, or Windows PIN" }),
                                ),
                        ),
        )
    }
}

static LEGACY_FALLBACK_NOTE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn resolve_data_dir(new_dir: PathBuf, legacy_dir: PathBuf) -> PathBuf {
    if !new_dir.exists() && legacy_dir.exists() {
        match crate::fs_util::rename_retry(&legacy_dir, &new_dir) {
            Ok(()) => return new_dir,
            Err(e) => {
                let msg = format!(
                    "Could not migrate {} to {} ({e}); using legacy folder for now.",
                    legacy_dir.display(),
                    new_dir.display()
                );
                diag::record(1, "data", &msg);
                let _ = LEGACY_FALLBACK_NOTE.set(msg);
                return legacy_dir;
            }
        }
    }
    new_dir
}

#[cfg(windows)]
fn windows_roaming_appdata() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok();
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        path.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

fn data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("KUROYOMI_DATA").or_else(|| std::env::var_os("NANO_DATA")) {
        return Ok(dir.into());
    }
    if let Some(dir) = portable::data() {
        return Ok(dir);
    }
    // Separate from upstream NanoYomi so running both never shares or modifies the other's library.
    let (new_dir, legacy_dir) = if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).ok_or("HOME environment variable is not set.")?;
        (home.join("Library/Application Support/KuroYomi"), home.join("Library/Application Support/NanoYomiPlus"))
    } else if cfg!(windows) {
        #[cfg(windows)]
        let appdata = windows_roaming_appdata().or_else(|| std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(PathBuf::from));
        #[cfg(not(windows))]
        let appdata: Option<PathBuf> = None;
        let appdata = appdata.ok_or("Could not locate the Windows Roaming AppData folder.")?;
        (appdata.join("KuroYomi"), appdata.join("NanoYomiPlus"))
    } else {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).ok_or("HOME environment variable is not set.")?;
        (home.join(".local/share/kuroyomi"), home.join(".local/share/nanoyomi-plus"))
    };
    Ok(resolve_data_dir(new_dir, legacy_dir))
}

#[cfg(target_os = "linux")]
fn webkit_flags() {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var("GDK_BACKEND").map_or(true, |b| !b.starts_with("x11"));
    if !wayland {
        return;
    }
    for key in ["WEBKIT_DISABLE_COMPOSITING_MODE", "WEBKIT_DISABLE_DMABUF_RENDERER"] {
        if std::env::var_os(key).is_none() {
            unsafe { std::env::set_var(key, "1") };
        }
    }
}

fn ask_to_update() {
    gpui_platform::application().with_assets(Assets).run(|cx: &mut App| {
        load_fonts(cx);
        cx.bind_keys([gpui::KeyBinding::new(if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" }, Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let (titlebar, decorations) = titlebar::options();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(520.), px(300.)), cx))),
                titlebar: Some(titlebar),
                window_decorations: decorations,
                app_id: Some("io.github.rahulpxl6.kuroyomi".into()),
                ..Default::default()
            },
            |_, cx| cx.new(|_| update::TooOld),
        );
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                tracing::error!(target: "app", "open window: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}

fn main() {
    diag::install_panic_hook();
    #[cfg(target_os = "linux")]
    webkit_flags();
    portable::check();
    let data_dir = match data_dir() {
        Ok(d) => d,
        Err(msg) => {
            diag::show_error_dialog("KuroYomi startup failed", &msg);
            return;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        diag::show_error_dialog("KuroYomi startup failed", &format!("Could not create data directory {}:\n{e}", data_dir.display()));
        return;
    }
    diag::init_logging(&data_dir.join("logs"));
    // Before anything here is opened or written.
    if Store::too_new(&data_dir.join("library.json")) {
        return ask_to_update();
    }
    cache_db::open(&data_dir.join("cache.db"));
    // Register JPEG XL decoder hook before cover compaction spawns so legacy JXL covers decode cleanly.
    jxl_oxide::integration::register_image_decoding_hook();
    covers::set_cache_dir(data_dir.join("covers"));
    covers::spawn_legacy_compaction();
    page_cache::set_dir(data_dir.join("pages"));
    downloads::set_dir(data_dir.join("downloads"));
    fonts::set_dir(data_dir.join("fonts"));
    let first = Store::load(data_dir.join("library.json"));
    theme::set_custom_themes(&first.prefs().custom_themes_json);
    theme::set_pure_black(first.prefs().pure_black);
    theme::apply(&first.prefs().theme, &first.prefs().accent);
    fonts::choose(&first.prefs().fonts);
    let heap_mb = first
        .prefs()
        .host_heap_mb
        .unwrap_or_else(host::auto_heap_mb)
        .max(host::MIN_HEAP_MB);
    let _ = host::LAUNCH_HEAP_MB.set(heap_mb);
    let host = match Host::spawn(&host::host_bin(), &data_dir.join("host"), heap_mb) {
        Ok(h) => h,
        Err(e) => {
            let msg = format!("Could not start extension host {}:\n{e}", host::host_bin().display());
            tracing::error!(target: "host", "{msg}");
            diag::show_error_dialog("KuroYomi startup failed", &msg);
            return;
        }
    };

    gpui_platform::application().with_assets(Assets).run(move |cx: &mut App| {
        load_fonts(cx);
        fonts::load(cx);
        downloads::init(cx);
        webviews::set_data_dir(data_dir.join("webview"));
        webviews::start(cx, host.clone());
        #[cfg(target_os = "macos")]
        macro_rules! shortcut {
            ($k:literal) => {
                concat!("cmd-", $k)
            };
        }
        #[cfg(not(target_os = "macos"))]
        macro_rules! shortcut {
            ($k:literal) => {
                concat!("ctrl-", $k)
            };
        }
        cx.bind_keys([
            gpui::KeyBinding::new(shortcut!("1"), ShowLibrary, None),
            gpui::KeyBinding::new(shortcut!("2"), ShowUpdates, None),
            gpui::KeyBinding::new(shortcut!("3"), ShowHistory, None),
            gpui::KeyBinding::new(shortcut!("4"), ShowSaved, None),
            gpui::KeyBinding::new(shortcut!("5"), ShowBrowse, None),
            gpui::KeyBinding::new(shortcut!("6"), ShowDownloads, None),
            gpui::KeyBinding::new(shortcut!("7"), ShowExtensions, None),
            gpui::KeyBinding::new(shortcut!("8"), ShowStats, None),
            gpui::KeyBinding::new(shortcut!("9"), ShowFeed, None),
            gpui::KeyBinding::new(shortcut!("shift-f"), ShowGlobalSearch, None),
            gpui::KeyBinding::new(shortcut!("/"), ShowShortcuts, None),
            gpui::KeyBinding::new(shortcut!(","), ShowSettings, None),
            gpui::KeyBinding::new(shortcut!("k"), Search, None),
            gpui::KeyBinding::new(shortcut!("\\"), ToggleSidebar, None),
            gpui::KeyBinding::new(shortcut!("="), ZoomIn, None),
            gpui::KeyBinding::new(shortcut!("+"), ZoomIn, None),
            gpui::KeyBinding::new(shortcut!("-"), ZoomOut, None),
            gpui::KeyBinding::new(shortcut!("0"), ZoomReset, None),
            gpui::KeyBinding::new(shortcut!("q"), Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let quit_host = host.clone();
        cx.on_app_quit(move |cx| {
            static SHUTDOWN_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SHUTDOWN_DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let roots: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<Root>()).collect();
                for root in roots {
                    let _ = root.update(cx, |this, _, cx| this.flush_on_quit(cx));
                }
                webviews::shutdown(cx);
                // In case Root wasn't open yet, still drain any background threads.
                covers::shutdown();
                local::release_cached_archives(None);
                store::drain_bg();
                page_cache::flush();
                cache_db::checkpoint_and_close();
                page_cache::clear_incognito();
                discord::clear();
                discord::flush();
                quit_host.shutdown();
            }
            async {}
        })
        .detach();
        cx.set_menus(vec![gpui::Menu { name: ui::APP_NAME.into(), items: vec![gpui::MenuItem::action(format!("Quit {}", ui::APP_NAME), Quit)], disabled: false }]);
        cx.on_window_closed(|cx, _| {
            // The hidden WebView window shouldn't keep the app open.
            if cx.windows().iter().all(|w| webviews::is_webview_window(cx, w.window_id())) {
                cx.quit();
            }
        })
        .detach();

        // NANO_CHALLENGE_TEST=<url> opens the challenge window for a manual check (debug builds only).
        #[cfg(debug_assertions)]
        if let Ok(url) = std::env::var("NANO_CHALLENGE_TEST") {
            let host = host.clone();
            cx.spawn(async move |cx| {
                let ua = challenge::browser_user_agent(String::new());
                let solved = cx.update(|cx| challenge::solve(cx, host, url, ua)).await;
                tracing::info!(target: "challenge", "challenge solved: {solved:?}");
            })
            .detach();
        }

        let bounds = Bounds::centered(None, size(px(1280.), px(860.)), cx);
        let (titlebar, decorations) = titlebar::options();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(titlebar),
                window_decorations: decorations,
                // Linux finds KuroYomi's name and icon by this.
                app_id: Some("io.github.rahulpxl6.kuroyomi".into()),
                ..Default::default()
            },
            |window, cx| {
                let root = cx.new(|cx| Root::new(host, data_dir, first, window, cx));
                let weak_root = root.downgrade();
                window.on_window_should_close(cx, move |_window, cx| {
                    // Flush reader session + store before GPUI removes Root from cx.windows().
                    let _ = weak_root.update(cx, |this, cx| this.flush_on_quit(cx));
                    true
                });
                root
            },
        );
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                tracing::error!(target: "app", "open window: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
