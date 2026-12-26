use crate::input::{InputEvent, TextInput};
use crate::sidebar::{grip, ja};
use crate::store::{Store, SyncStatus};
use crate::ui::{self, ButtonTone};
use crate::{fonts, heading, theme, u};
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, DragMoveEvent, Entity, EventEmitter,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, img, prelude::FluentBuilder, rgb,
    uniform_list,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub enum SettingsEvent {
    ClearCovers,
    ApplyNetwork,
    OpenExtensions,
    OpenShortcuts,
    ApplyAppIcon,
    ResetBrowserOnly,
}

impl EventEmitter<SettingsEvent> for Settings {}

const PAD: f32 = ui::PAGE_PAD;
const RAIL_W: f32 = 256.;
const ROW_H: f32 = 44.;
const SLIDE_MS: u64 = 220;
const OK: u32 = 0x6FBF73;
const BUSY: u32 = 0xC9A24B;

/// Komikku-aligned 11-category Settings IA adapted for KuroYomi on Windows desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Library,
    Reader,
    Downloads,
    Tracking,
    Connections,
    Browse,
    DataStorage,
    Security,
    Advanced,
    About,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 11] = [
        Self::Appearance,
        Self::Library,
        Self::Reader,
        Self::Downloads,
        Self::Tracking,
        Self::Connections,
        Self::Browse,
        Self::DataStorage,
        Self::Security,
        Self::Advanced,
        Self::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Library => "Library",
            Self::Reader => "Reader",
            Self::Downloads => "Downloads",
            Self::Tracking => "Tracking",
            Self::Connections => "Connections",
            Self::Browse => "Browse",
            Self::DataStorage => "Data & storage",
            Self::Security => "Security & privacy",
            Self::Advanced => "Advanced",
            Self::About => "About",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Appearance => "Theme, accents, dates, fonts",
            Self::Library => "Startup, categories, updates",
            Self::Reader => "Reading mode, display, controls",
            Self::Downloads => "Folder, format, auto-download",
            Self::Tracking => "Trackers, sync, self-hosted",
            Self::Connections => "Discord RPC, SyncYomi",
            Self::Browse => "Local source, extensions, NSFW",
            Self::DataStorage => "Backups, cloud sync, caches",
            Self::Security => "App lock, Windows Hello, privacy",
            Self::Advanced => "Network, DoH, logs, repair",
            Self::About => "Version, updates, shortcuts",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Appearance => "Themes, accent colours, series page layout, timestamps and fonts.",
            Self::Library => "Startup view, cover badges, categories and global update rules.",
            Self::Reader => "Default reading mode, image scaling, tap zones, controls and OCR.",
            Self::Downloads => "Download location, CBZ format, concurrency and automatic cleanup.",
            Self::Tracking => "External manga trackers, self-hosted connection test preview and source auth.",
            Self::Connections => "Local Discord Rich Presence and SyncYomi cross-device sync.",
            Self::Browse => "Local source folder, extension memory, sideload trust and NSFW filters.",
            Self::DataStorage => "Disk usage, caches, local/cloud backups and library exports.",
            Self::Security => "App Lock, Privacy PIN, Windows Hello, Incognito and cookie cleanup.",
            Self::Advanced => "Cloudflare solver, DoH, Data Saver, diagnostics and repair tools.",
            Self::About => "Build details, automatic updates, open-source license and shortcuts.",
        }
    }

    pub fn kanji(self) -> &'static str {
        match self {
            Self::Appearance => "外観",
            Self::Library => "書庫",
            Self::Reader => "読書",
            Self::Downloads => "保存",
            Self::Tracking => "記録",
            Self::Connections => "連携",
            Self::Browse => "探索",
            Self::DataStorage => "記憶",
            Self::Security => "保護",
            Self::Advanced => "詳細",
            Self::About => "情報",
        }
    }

    fn key(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThemeFilter {
    All,
    Dark,
    Light,
}

fn version_subtitle() -> String {
    match crate::update::current() {
        Some(v) => format!("{} {v}", ui::APP_NAME),
        None => format!("{} dev · v{}", ui::APP_NAME, env!("CARGO_PKG_VERSION")),
    }
}

fn insecure_http_url(raw: &str) -> bool {
    crate::net::is_insecure_remote_http(raw)
}

struct DraggedCategory(i64);

struct CategoryDragPreview(SharedString, Rc<Cell<f32>>);

impl Render for CategoryDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let w = self.1.get();
        div()
            .w(if w > 0. { gpui::px(w) } else { u(480.) })
            .h(u(ROW_H))
            .px(u(12.))
            .flex()
            .items_center()
            .gap(u(12.))
            .rounded(u(10.))
            .bg(rgb(theme::surface()))
            .border_1()
            .border_color(rgb(theme::line()))
            .shadow_lg()
            .font_family(fonts::sans())
            .text_size(u(14.))
            .text_color(rgb(theme::text()))
            .child(grip(1.))
            .child(self.0.clone())
            .with_animation(
                "category-lift",
                Animation::new(Duration::from_millis(140)).with_easing(gpui::ease_out_quint()),
                |d, t| d.opacity(0.6 + 0.4 * t),
            )
    }
}

struct CatDrag {
    from: usize,
    over: usize,
    slots: Vec<(f32, f32)>,
    since: Instant,
}

/// Where every row should sit, in rows from its resting place, while `from` is held over `over`.
fn slide_targets(n: usize, from: usize, over: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            if i == from {
                over as f32 - from as f32
            } else if from < over && i > from && i <= over {
                -1.
            } else if from > over && i >= over && i < from {
                1.
            } else {
                0.
            }
        })
        .collect()
}

/// Searchable index mapping setting labels and keywords to their typed page.
const SETTING_INDEX: &[(&str, &str, SettingsPage)] = &[
    // Appearance
    ("Theme palette", "kuro yomi amoled paper catppuccin nord mihon green strawberry tokyo night cotton candy lavender dark light violet", SettingsPage::Appearance),
    ("Pure black dark mode", "amoled oled true black overlay", SettingsPage::Appearance),
    ("Accent colour", "highlight preset swatch", SettingsPage::Appearance),
    ("KuroYomi Logo Studio", "app icon logo kanji gen brush neon panel eclipse glass hanko cyber peel violet bloom obsidian true black crisp pearl windows taskbar titlebar transparent glyph auto", SettingsPage::Appearance),
    ("Custom theme creator", "json import export colors", SettingsPage::Appearance),
    ("Cover backdrop", "series page hero blur banner hide", SettingsPage::Appearance),
    ("Cover-adaptive accent", "dynamic color tint series", SettingsPage::Appearance),
    ("Sidebar navigation items", "hide updates feed history rail", SettingsPage::Appearance),
    ("Relative timestamps", "ago relative date", SettingsPage::Appearance),
    ("Date format", "iso dmy mdy short YYYY-MM-DD", SettingsPage::Appearance),
    ("Time format", "12h 24h clock history", SettingsPage::Appearance),
    ("Fonts", "google fonts display sans mono download", SettingsPage::Appearance),
    // Library
    ("Open KuroYomi on", "startup page library updates history category", SettingsPage::Library),
    ("Show empty categories", "hide show filter search tabs", SettingsPage::Library),
    ("Tag priority sorting", "tags genres sort library", SettingsPage::Library),
    ("Source badges", "circular icon cover", SettingsPage::Library),
    ("Extra cover badges", "unread language status pills", SettingsPage::Library),
    ("Scanlator display", "compact title full group hidden", SettingsPage::Library),
    ("Mark duplicate chapters read", "duplicate scanlator chapters", SettingsPage::Library),
    ("Categories", "tabs default hidden reorder rename shelves", SettingsPage::Library),
    ("Fetch metadata & chapters on add", "skip add library fast", SettingsPage::Library),
    ("Automatic library refresh", "auto update schedule 12h daily 3 days", SettingsPage::Library),
    ("Smart Update", "predict median skip schedule", SettingsPage::Library),
    ("Smart update filters", "skip completed unread not started", SettingsPage::Library),
    // Reader
    ("Reading mode", "paged vertical continuous webtoon rtl ltr", SettingsPage::Reader),
    ("Auto Webtoon Mode", "manhwa long strip vertical automatic", SettingsPage::Reader),
    ("Page layout", "single double spread auto", SettingsPage::Reader),
    ("Page offset", "shift first page cover spread", SettingsPage::Reader),
    ("Invert double-page order", "swap left right spread", SettingsPage::Reader),
    ("Double-page center margin", "center gutter spread spacing", SettingsPage::Reader),
    ("Page spacing", "gap vertical margin", SettingsPage::Reader),
    ("Split wide spreads", "double spread landscape split rtl ltr", SettingsPage::Reader),
    ("Rotate wide pages", "landscape spread rotate 90 portrait fit", SettingsPage::Reader),
    ("Crop white/black borders", "auto crop trim whitespace margin", SettingsPage::Reader),
    ("Background colour", "black white gray grey sepia auto", SettingsPage::Reader),
    ("Image scaling", "fit width height original paged", SettingsPage::Reader),
    ("Webtoon width", "column width vertical scroll", SettingsPage::Reader),
    ("Smart scale on wide screens", "ultrawide monitor webtoon column", SettingsPage::Reader),
    ("Webtoon side padding", "horizontal margin padding vertical", SettingsPage::Reader),
    ("Split tall webtoon images", "tile gpu tall vertical performance", SettingsPage::Reader),
    ("Brightness", "dim night eye comfort", SettingsPage::Reader),
    ("Colour filter", "warm sepia grayscale invert tint", SettingsPage::Reader),
    ("Warm tint strength", "sepia warm intensity overlay", SettingsPage::Reader),
    ("Tap zones", "standard kindle off touch click", SettingsPage::Reader),
    ("Vertical tap zones", "scroll click zones standard kindle", SettingsPage::Reader),
    ("Invert tap zones", "swap prev next click", SettingsPage::Reader),
    ("Smaller tap zones", "shrink edges larger menu", SettingsPage::Reader),
    ("Show tap zones overlay", "guide click areas paged vertical", SettingsPage::Reader),
    ("Zoom start position", "fit top center oversized", SettingsPage::Reader),
    ("Keep zoom across pages", "lock zoom level", SettingsPage::Reader),
    ("Disable zoom in / out", "lock zoom wheel pinch double click", SettingsPage::Reader),
    ("Auto-scroll speed", "hands free scroll speed vertical", SettingsPage::Reader),
    ("Disable vertical zoom", "lock zoom webtoon scroll", SettingsPage::Reader),
    ("Preload pages ahead", "prefetch cache ahead pages", SettingsPage::Reader),
    ("Aggressively load pages", "background prefetch whole chapter", SettingsPage::Reader),
    ("Mark chapter read at", "percent threshold 75 90 100", SettingsPage::Reader),
    ("Skip chapters", "skip read filtered jump", SettingsPage::Reader),
    ("Skip duplicate chapters", "duplicate scanlator chapters", SettingsPage::Reader),
    ("Preserve position on read", "keep page reopened read chapter", SettingsPage::Reader),
    ("Always show chapter transition", "preview adjacent chapter end card", SettingsPage::Reader),
    ("Force horizontal seekbar", "scrubber slider horizontal vertical", SettingsPage::Reader),
    ("Reader bottom buttons", "toolbar customize bookmark auto-scroll zoom", SettingsPage::Reader),
    ("Page indicator HUD", "overlay chapter page percent bar", SettingsPage::Reader),
    ("Fullscreen reader", "f11 hide chrome borderless", SettingsPage::Reader),
    ("OCR language (Windows Media OCR)", "japanese korean english yomitan jisho naver guided panels", SettingsPage::Reader),
    // Downloads
    ("Download new chapters", "auto download refresh library offline", SettingsPage::Downloads),
    ("Auto download while reading", "download ahead upcoming offline", SettingsPage::Downloads),
    ("Downloads folder", "path directory storage location", SettingsPage::Downloads),
    ("Download format", "cbz folder archive pages", SettingsPage::Downloads),
    ("CBZ archive password", "aes encryption password cbz security", SettingsPage::Downloads),
    ("Parallel chapter downloads", "concurrency threads 1 2 3 4", SettingsPage::Downloads),
    ("Concurrent page downloads", "page threads parallel faster", SettingsPage::Downloads),
    ("Skip queue on retry", "retry failed front jump queue", SettingsPage::Downloads),
    ("Group queue by source", "group downloads source headers", SettingsPage::Downloads),
    ("Auto-delete read chapters", "remove read chapters cleanup", SettingsPage::Downloads),
    ("Delete after manual mark read", "remove downloads mark read", SettingsPage::Downloads),
    ("Keep bookmarked chapters", "skip auto delete bookmarked", SettingsPage::Downloads),
    ("Auto-delete on library removal", "delete downloads remove library", SettingsPage::Downloads),
    ("Exclude categories from auto-delete", "keep category downloads", SettingsPage::Downloads),
    ("Download badge", "show count cover library", SettingsPage::Downloads),
    // Tracking
    ("Tracking services", "mal myanimelist anilist kitsu shikimori bangumi mangaupdates hikka mangabaka comick sign in token", SettingsPage::Tracking),
    ("Auto-link tracker", "prompt tracker add library", SettingsPage::Tracking),
    ("Update tracker when marked read", "push progress manual mark read", SettingsPage::Tracking),
    ("Two-way tracker sync", "sync ahead progress tracker", SettingsPage::Tracking),
    ("Self-hosted server (preview)", "komga kavita suwayomi enhanced tracker api key preview connection test", SettingsPage::Tracking),
    ("MangaDex auto-renew auth", "oauth refresh token mangadex renew", SettingsPage::Tracking),
    // Connections
    ("Discord Rich Presence", "rpc ipc local status reading", SettingsPage::Connections),
    ("Discord Application ID", "client id developer app", SettingsPage::Connections),
    ("SyncYomi", "sync devices server host api key", SettingsPage::Connections),
    ("SyncYomi QR pairing", "qr code scan pair mobile phone json", SettingsPage::Connections),
    // Browse
    ("Local source folder", "cbz zip folder comicinfo local files year month day custom cover", SettingsPage::Browse),
    ("Extension memory", "jvm heap ram", SettingsPage::Browse),
    ("Trusted unknown extensions", "sideload revoke jar extension security", SettingsPage::Browse),
    ("NSFW filter", "18+ mature hide sources categories mixed", SettingsPage::Browse),
    ("NSFW categories", "hide adult mature shelves", SettingsPage::Browse),
    // Data & storage
    ("Disk usage", "storage space breakdown downloads covers pages", SettingsPage::DataStorage),
    ("Cover cache", "clear covers open folder", SettingsPage::DataStorage),
    ("Page cache", "cap limit mb gb clear", SettingsPage::DataStorage),
    ("Manual backups", "tachibk mihon json native versioned export import", SettingsPage::DataStorage),
    ("Automatic backups", "schedule daily weekly retain count folder", SettingsPage::DataStorage),
    ("WebDAV backup", "cloud nextcloud owncloud continuous sync 15m", SettingsPage::DataStorage),
    ("Google Drive backup", "cloud oauth token drive appdata upload restore", SettingsPage::DataStorage),
    ("Export library", "csv markdown list export", SettingsPage::DataStorage),
    // Security & privacy
    ("App Lock & Windows Hello", "fingerprint biometric pin lock idle dpapi encryption", SettingsPage::Security),
    ("Privacy PIN", "lock unlock hidden categories pbkdf2", SettingsPage::Security),
    ("Incognito mode", "private history tracking pause session", SettingsPage::Security),
    ("CBZ encryption status", "aes 256 password dpapi", SettingsPage::Security),
    ("Redact sensitive headers in logs", "privacy headers tokens cookies", SettingsPage::Security),
    ("Cookies & WebView data", "clear cookies cache reset logout cloudflare", SettingsPage::Security),
    // Advanced
    ("Cloudflare solver", "flaresolverr byparr bypass url network", SettingsPage::Advanced),
    ("Custom User-Agent", "user-agent ua browser header network", SettingsPage::Advanced),
    ("DNS-over-HTTPS (DoH)", "cloudflare google quad9 adguard custom dns", SettingsPage::Advanced),
    ("HTTP / SOCKS5 proxy", "proxy socks4 socks5 http https network", SettingsPage::Advanced),
    ("Trust OS root certificates", "tls ssl antivirus corporate native certs", SettingsPage::Advanced),
    ("Allow plain http:// for remote servers", "insecure http credentials opt-in warning https", SettingsPage::Advanced),
    ("Data Saver compression", "bandwidth jpeg quality proxy wsrv images", SettingsPage::Advanced),
    ("Log level & diagnostic bundle", "zip logs debug warn error redact export", SettingsPage::Advanced),
    ("Reindex downloads", "repair rescan disk chapters", SettingsPage::Advanced),
    ("Clear non-library DB", "cleanup database cache", SettingsPage::Advanced),
    ("Reset reader overrides", "per-series reader defaults", SettingsPage::Advanced),
    ("Refresh covers", "clear refetch artwork", SettingsPage::Advanced),
    ("Reset browser-only hosts", "cloudflare browser fetch reset webview fallback", SettingsPage::Advanced),
    ("App folders", "data downloads local fonts open", SettingsPage::Advanced),
    // About
    ("Version & build", "kuroyomi license mpl github upstream", SettingsPage::About),
    ("Updates", "check release install version github", SettingsPage::About),
    ("Keyboard shortcuts", "hotkeys ctrl k ctrl comma", SettingsPage::About),
];

pub struct Settings {
    store: Entity<Store>,
    page: SettingsPage,
    last_page: Option<SettingsPage>,
    theme_filter: ThemeFilter,
    search: Entity<TextInput>,
    search_query: String,
    covers_cleared: bool,
    pages_cleared: bool,
    sync_host: Entity<TextInput>,
    sync_key: Entity<TextInput>,
    solver: Entity<TextInput>,
    ua_input: Entity<TextInput>,
    discord_id_input: Entity<TextInput>,
    tag_sort_input: Entity<TextInput>,
    webdav_url: Entity<TextInput>,
    webdav_user: Entity<TextInput>,
    webdav_pass: Entity<TextInput>,
    webdav_note: String,
    maint_note: String,
    confirm_maint: Option<&'static str>,
    revoke_armed: Option<String>,
    new_category: Entity<TextInput>,
    editing_cat: Option<i64>,
    rename_cat: Entity<TextInput>,
    disk_usage: Option<(u64, u64, u64)>,
    disk_loading: bool,
    disk_dir: String,
    signing_in: Option<i64>,
    track_note: String,
    login_open: Option<i64>,
    login_user: Entity<TextInput>,
    login_pass: Entity<TextInput>,
    backup_note: String,
    font_open: Option<usize>,
    font_files: Vec<String>,
    font_matches: Vec<&'static str>,
    font_search: Entity<TextInput>,
    downloading: Vec<&'static str>,
    font_failed: Option<(&'static str, String)>,
    cat_drag: Option<CatDrag>,
    cat_moves: usize,
    cat_w: Rc<Cell<f32>>,
    custom_open: bool,
    custom_name: Entity<TextInput>,
    custom_bg: Entity<TextInput>,
    custom_surface: Entity<TextInput>,
    custom_accent: Entity<TextInput>,
    custom_import: Entity<TextInput>,
    custom_light: bool,
    custom_note: String,
    pin_input: Entity<TextInput>,
    pin_note: String,
    hello_status: Option<crate::security::HelloAvailability>,
    hello_note: String,
    cbz_pw_input: Entity<TextInput>,
    gdrive_token_input: Entity<TextInput>,
    gdrive_note: String,
    sh_url_input: Entity<TextInput>,
    sh_user_input: Entity<TextInput>,
    sh_key_input: Entity<TextInput>,
    sh_note: String,
    doh_url_input: Entity<TextInput>,
    proxy_input: Entity<TextInput>,
    ds_proxy_input: Entity<TextInput>,
    net_note: String,
    md_rt_input: Entity<TextInput>,
    last_md_rt: String,
    md_note: String,
    cookie_note: String,
    clearing_cookies: bool,
    qr_open: bool,
    qr_import_input: Entity<TextInput>,
    qr_note: String,
    qr_copied: Option<&'static str>,
    auto_backup_note: String,
    update_installing: bool,
    update_install_note: String,
    scroll: gpui::ScrollHandle,
    font_scroll: gpui::UniformListScrollHandle,
}

impl Settings {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this, store, cx| {
            let cur_rt = store.read(cx).prefs().mangadex_refresh_token.clone();
            if cur_rt != this.last_md_rt {
                if this.md_rt_input.read(cx).text == cur_rt {
                    this.last_md_rt = cur_rt;
                } else if !this.md_rt_input.read(cx).is_composing() {
                    this.last_md_rt = cur_rt.clone();
                    this.md_rt_input.update(cx, |i, cx| i.set_text(cur_rt, cx));
                }
            }
            cx.notify();
        }).detach();
        let plain = |placeholder: &str, text: &str, cx: &mut Context<Self>| {
            let (placeholder, text) = (placeholder.to_string(), text.to_string());
            cx.new(|cx| {
                let mut t = TextInput::new(placeholder, cx);
                t.text = text;
                t.icon = false;
                t
            })
        };
        let sync_field = |placeholder: &str, text: &str, cx: &mut Context<Self>| {
            let input = plain(placeholder, text, cx);
            cx.subscribe(&input, |this, _, _: &InputEvent, cx| this.sync_now(cx)).detach();
            input
        };
        let cfg = store.read(cx).sync_config().clone();
        let sync_host = sync_field("http://your-server:8282", &cfg.host, cx);
        let sync_key = sync_field("Enter API key", &cfg.key, cx);
        sync_key.update(cx, |i, _| i.secret = true);
        cx.observe(&sync_host, |this, _, cx| {
            if this.qr_open && !this.sync_host.read(cx).text.trim().is_empty() && !this.sync_key.read(cx).text.trim().is_empty() {
                this.store.update(cx, |s, cx| { let _ = s.ensure_sync_device_id(cx); });
            }
        }).detach();
        cx.observe(&sync_key, |this, _, cx| {
            if this.qr_open && !this.sync_host.read(cx).text.trim().is_empty() && !this.sync_key.read(cx).text.trim().is_empty() {
                this.store.update(cx, |s, cx| { let _ = s.ensure_sync_device_id(cx); });
            }
        }).detach();

        let url = store.read(cx).solver_url().to_string();
        let solver = plain("Optional, e.g. http://your-server:8191", &url, cx);
        cx.observe(&solver, |this, input, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            let url = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.set_solver_url(&url, cx));
        })
        .detach();

        let p_init = store.read(cx).prefs().clone();
        let ua_input = plain("Optional custom User-Agent string", &p_init.custom_user_agent, cx);
        cx.observe(&ua_input, |this, input, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            let val = input.read(cx).text.clone();
            crate::set_custom_user_agent(&val);
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.custom_user_agent = val));
        })
        .detach();

        let discord_id_input = plain("Optional Discord Application ID (no token)", &p_init.discord_client_id, cx);
        cx.observe(&discord_id_input, |this, input, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            let val = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.discord_client_id = val));
        })
        .detach();

        let tag_sort_input = plain("e.g. Manhwa, Action, Fantasy", &p_init.tag_sort_tags, cx);
        cx.observe(&tag_sort_input, |this, input, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            let val = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.tag_sort_tags = val));
        })
        .detach();

        let webdav_url = plain("https://dav.example.com/backups/", &p_init.webdav_url, cx);
        let webdav_user = plain("Username (optional)", &p_init.webdav_user, cx);
        let webdav_pass = plain("Password (optional)", &p_init.webdav_pass, cx);
        webdav_pass.update(cx, |i, _| i.secret = true);
        cx.observe(&webdav_url, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| {
                if s.prefs().webdav_url != v {
                    s.edit_prefs(cx, |p| {
                        p.webdav_url = v;
                        p.webdav_last_etag.clear();
                        p.webdav_last_sync = 0;
                    });
                }
            });
        }).detach();
        cx.observe(&webdav_user, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| {
                if s.prefs().webdav_user != v {
                    s.edit_prefs(cx, |p| {
                        p.webdav_user = v;
                        p.webdav_last_etag.clear();
                    });
                }
            });
        }).detach();
        cx.observe(&webdav_pass, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| {
                if s.prefs().webdav_pass != v {
                    s.edit_prefs(cx, |p| {
                        p.webdav_pass = v;
                        p.webdav_last_etag.clear();
                    });
                }
            });
        }).detach();

        let new_category = plain("New category name", "", cx);
        cx.subscribe(&new_category, |this, _, _: &InputEvent, cx| this.add_category(cx)).detach();
        let rename_cat = plain("Category name", "", cx);
        rename_cat.update(cx, |i, _| i.compact = true);
        cx.subscribe(&rename_cat, |this, _, _: &InputEvent, cx| this.commit_rename_category(cx)).detach();

        let login_user = plain("Username", "", cx);
        let login_pass = plain("Password", "", cx);
        login_pass.update(cx, |i, _| i.secret = true);
        for input in [&login_user, &login_pass] {
            cx.subscribe(input, |this, _, _: &InputEvent, cx| this.password_sign_in(cx)).detach();
        }

        let font_search = plain("Search Google Fonts", "", cx);
        cx.observe(&font_search, |this, _, cx| this.filter_fonts(cx)).detach();

        let custom_name = plain("Theme name", "Midnight", cx);
        let custom_bg = plain("#10141E", "#10141E", cx);
        let custom_surface = plain("#192030", "#192030", cx);
        let custom_accent = plain("#4C9BFF", "#4C9BFF", cx);
        let custom_import = plain("Paste theme JSON…", "", cx);

        let pin_input = plain("Enter PIN", "", cx);
        pin_input.update(cx, |i, _| i.secret = true);

        let cbz_pw_input = plain("Optional CBZ AES-256 password", &p_init.cbz_password, cx);
        cbz_pw_input.update(cx, |i, _| i.secret = true);
        cx.observe(&cbz_pw_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.cbz_password = v));
        }).detach();

        let gdrive_token_input = plain("OAuth access token (drive.appdata scope)", &p_init.gdrive_token, cx);
        gdrive_token_input.update(cx, |i, _| i.secret = true);
        cx.observe(&gdrive_token_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.gdrive_token = v));
        }).detach();

        let sh_url_input = plain("https://komga.example.com", &p_init.self_hosted_url, cx);
        let sh_user_input = plain("Username (optional)", &p_init.self_hosted_user, cx);
        let sh_key_input = plain("API key / password / token", &p_init.self_hosted_key, cx);
        sh_key_input.update(cx, |i, _| i.secret = true);
        cx.observe(&sh_url_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.self_hosted_url = v));
        }).detach();
        cx.observe(&sh_user_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.self_hosted_user = v));
        }).detach();
        cx.observe(&sh_key_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.self_hosted_key = v));
        }).detach();

        let doh_url_input = plain("https://dns.example.com/dns-query", &p_init.doh_url, cx);
        cx.observe(&doh_url_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.doh_url = v));
        }).detach();
        cx.subscribe(&doh_url_input, |this, _, _: &InputEvent, cx| this.apply_network(cx)).detach();

        let proxy_input = plain("http://127.0.0.1:8080 or socks5h://host:1080", &p_init.proxy_url, cx);
        proxy_input.update(cx, |i, _| i.secret = true);
        cx.observe(&proxy_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.proxy_url = v));
        }).detach();
        cx.subscribe(&proxy_input, |this, _, _: &InputEvent, cx| this.apply_network(cx)).detach();

        let ds_proxy_input = plain("Optional proxy (e.g. https://wsrv.nl/)", &p_init.data_saver_proxy, cx);
        cx.observe(&ds_proxy_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.data_saver_proxy = v));
        }).detach();
        cx.subscribe(&ds_proxy_input, |this, _, _: &InputEvent, cx| this.apply_network(cx)).detach();

        let md_rt_input = plain("Optional MangaDex refresh token", &p_init.mangadex_refresh_token, cx);
        let last_md_rt = p_init.mangadex_refresh_token.clone();
        md_rt_input.update(cx, |i, _| i.secret = true);
        cx.observe(&md_rt_input, |this, input, cx| {
            if input.read(cx).is_composing() { return }
            let v = input.read(cx).text.clone();
            let changed = this.store.read(cx).prefs().mangadex_refresh_token != v;
            if changed {
                this.last_md_rt = v.clone();
                this.store.update(cx, |s, cx| {
                    s.edit_prefs(cx, |p| {
                        p.mangadex_refresh_token = v;
                        p.mangadex_access_token.clear();
                        p.mangadex_token_expires_at = 0;
                    })
                });
                cx.emit(SettingsEvent::ApplyNetwork);
            }
        }).detach();

        let qr_import_input = plain("Paste pairing JSON or syncyomi:// URI…", "", cx);
        qr_import_input.update(cx, |i, _| i.secret = true);
        cx.subscribe(&qr_import_input, |this, _, _: &InputEvent, cx| this.import_sync_pairing(cx)).detach();

        let search = cx.new(|cx| {
            let mut t = TextInput::new("Search settings…", cx);
            t.compact = true;
            t
        });
        cx.observe(&search, |this, input, cx| {
            let q = input.read(cx).text.trim().to_lowercase();
            if q != this.search_query {
                this.search_query = q;
                cx.notify();
            }
        })
        .detach();

        Settings {
            store,
            page: SettingsPage::Appearance,
            last_page: None,
            theme_filter: ThemeFilter::All,
            search,
            search_query: String::new(),
            covers_cleared: false,
            pages_cleared: false,
            sync_host,
            sync_key,
            solver,
            ua_input,
            discord_id_input,
            tag_sort_input,
            webdav_url,
            webdav_user,
            webdav_pass,
            webdav_note: String::new(),
            maint_note: String::new(),
            confirm_maint: None,
            revoke_armed: None,
            new_category,
            editing_cat: None,
            rename_cat,
            disk_usage: None,
            disk_loading: false,
            disk_dir: String::new(),
            signing_in: None,
            track_note: String::new(),
            login_open: None,
            login_user,
            login_pass,
            backup_note: String::new(),
            font_open: None,
            font_files: vec![],
            font_matches: vec![],
            font_search,
            downloading: vec![],
            font_failed: None,
            cat_drag: None,
            cat_moves: 0,
            cat_w: Default::default(),
            custom_open: false,
            custom_name,
            custom_bg,
            custom_surface,
            custom_accent,
            custom_import,
            custom_light: false,
            custom_note: String::new(),
            pin_input,
            pin_note: String::new(),
            hello_status: None,
            hello_note: String::new(),
            cbz_pw_input,
            gdrive_token_input,
            gdrive_note: String::new(),
            sh_url_input,
            sh_user_input,
            sh_key_input,
            sh_note: String::new(),
            doh_url_input,
            proxy_input,
            ds_proxy_input,
            net_note: String::new(),
            md_rt_input,
            last_md_rt,
            md_note: String::new(),
            cookie_note: String::new(),
            clearing_cookies: false,
            qr_open: false,
            qr_import_input,
            qr_note: String::new(),
            qr_copied: None,
            auto_backup_note: String::new(),
            update_installing: false,
            update_install_note: String::new(),
            scroll: Default::default(),
            font_scroll: Default::default(),
        }
    }

    pub fn set_cookie_note(&mut self, msg: String, clearing: bool, cx: &mut Context<Self>) {
        self.cookie_note = msg;
        self.clearing_cookies = clearing;
        cx.notify();
    }

    pub fn set_maint_note(&mut self, msg: String, cx: &mut Context<Self>) {
        self.maint_note = msg;
        cx.notify();
    }

    fn go_to(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.page = page;
        self.confirm_maint = None;
        self.revoke_armed = None;
        self.search_query.clear();
        self.search.update(cx, |s, cx| s.clear(cx));
        self.scroll = Default::default();
        cx.notify();
    }

    fn apply_network(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::ApplyNetwork);
        self.net_note = crate::net::proxy_error()
            .unwrap_or_else(|| "Applied network settings.".into());
        cx.notify();
    }

    fn insecure_http_banner(
        &self,
        id: &'static str,
        msg: &'static str,
        allowed: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(u(10.))
            .child(warn_line(msg))
            .child(
                ui::toggle_switch(id, allowed, Some("Allow plain http://".into())).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.store.update(cx, |s, cx| {
                            s.edit_prefs(cx, |p| p.allow_insecure_http = !p.allow_insecure_http)
                        });
                        window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                        cx.notify();
                    }),
                ),
            )
    }

    fn add_category(&mut self, cx: &mut Context<Self>) {
        let name = self.new_category.read(cx).text.clone();
        self.store.update(cx, |s, cx| s.add_category(&name, cx));
        self.new_category.update(cx, |i, cx| i.clear(cx));
        crate::sync::run(self.store.clone(), cx);
    }

    fn commit_rename_category(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_cat.take() else { return };
        let name = self.rename_cat.read(cx).text.trim().to_string();
        if !name.is_empty() && self.store.update(cx, |s, cx| s.rename_category(id, &name, cx)) {
            crate::sync::run(self.store.clone(), cx);
        }
        cx.notify();
    }

    fn refresh_disk_usage(&mut self, dir_key: String, cx: &mut Context<Self>) {
        if self.disk_loading {
            return;
        }
        self.disk_loading = true;
        self.disk_dir = dir_key;
        let downloads_dir = crate::downloads::dir();
        let covers_dir = crate::covers::cache_dir().map(std::path::Path::to_path_buf);
        let pages_dir = crate::page_cache::dir().map(std::path::Path::to_path_buf);
        cx.spawn(async move |this, cx| {
            let sizes = cx
                .background_executor()
                .spawn(async move {
                    let dl = downloads_dir.as_deref().map(crate::downloads::dir_size).unwrap_or(0);
                    let cv = covers_dir.as_deref().map(crate::downloads::dir_size).unwrap_or(0);
                    let pg = pages_dir.as_deref().map(crate::downloads::dir_size).unwrap_or(0);
                    (dl, cv, pg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.disk_loading = false;
                this.disk_usage = Some(sizes);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_theme(&mut self, theme_id: &str, accent_id: &str, cx: &mut Context<Self>) {
        let (theme_id, accent_id) = (theme_id.to_string(), accent_id.to_string());
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| {
                p.theme = theme_id.clone();
                p.accent = accent_id.clone();
            })
        });
        theme::set_pure_black(self.store.read(cx).prefs().pure_black);
        theme::apply(&theme_id, &accent_id);
        cx.emit(SettingsEvent::ApplyAppIcon);
        cx.refresh_windows();
    }

    fn drag_category_to(&mut self, from: usize, over: usize, n: usize, cx: &mut Context<Self>) {
        let target = slide_targets(n, from, over);
        let drag = self.cat_drag.get_or_insert_with(|| CatDrag {
            from,
            over: from,
            slots: vec![(0., 0.); n],
            since: Instant::now(),
        });
        if drag.from == from && drag.over == over && drag.slots.len() == n {
            return;
        }
        let t = (drag.since.elapsed().as_millis() as f32 / SLIDE_MS as f32).min(1.);
        let eased = gpui::ease_out_quint()(t);
        let now: Vec<f32> = (0..n).map(|i| drag.slots.get(i).map_or(0., |&(a, b)| a + (b - a) * eased)).collect();
        drag.slots = now.into_iter().zip(target).collect();
        drag.from = from;
        drag.over = over;
        drag.since = Instant::now();
        self.cat_moves += 1;
        cx.notify();
    }

    fn password_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(tracker) = self.login_open.filter(|_| self.signing_in.is_none()) else { return };
        let is_token = crate::track::uses_token(tracker);
        let (user, pass) = (self.login_user.read(cx).text.trim().to_string(), self.login_pass.read(cx).text.clone());
        if is_token {
            if pass.trim().is_empty() {
                return;
            }
        } else if user.is_empty() || pass.is_empty() {
            return;
        }
        self.signing_in = Some(tracker);
        self.track_note = format!("Signing in to {}…", crate::track::name(tracker));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if is_token {
                        crate::track::token_login(tracker, &pass)
                    } else {
                        crate::track::password_login(tracker, &user, &pass)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.signing_in = None;
                this.track_note = match result {
                    Ok(login) => {
                        this.store.update(cx, |s, cx| s.set_login(tracker, Some(login), cx));
                        this.login_open = None;
                        for input in [&this.login_user, &this.login_pass] {
                            input.update(cx, |i, cx| i.clear(cx));
                        }
                        String::new()
                    }
                    Err(e) => e,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn sign_in(&mut self, tracker: i64, cx: &mut Context<Self>) {
        let (url, state, verifier) = match crate::track::login_url(tracker) {
            Ok(x) => x,
            Err(e) => {
                self.track_note = e;
                return cx.notify();
            }
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::track::finish_login(tracker, &state, &verifier));
        });
        cx.open_url(&url);
        self.signing_in = Some(tracker);
        self.track_note = format!("Finish signing in to {} in your browser…", crate::track::name(tracker));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("Signing in stopped.".into()));
            let _ = this.update(cx, |this, cx| {
                this.signing_in = None;
                this.track_note = match result {
                    Ok(login) => {
                        this.store.update(cx, |s, cx| s.set_login(tracker, Some(login), cx));
                        String::new()
                    }
                    Err(e) => e,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn export_backup(&mut self, cx: &mut Context<Self>) {
        let snap = self.store.read(cx).backup_snapshot();
        self.backup_note = "Preparing backup…".into();
        cx.notify();
        let home = std::env::home_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&home, Some("kuroyomi.tachibk"));
        cx.spawn(async move |this, cx| {
            let built = cx.background_executor().spawn(async move { snap.build_tachibk() }).await;
            let (bytes, count) = match built {
                Ok(x) => x,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.backup_note = e;
                        cx.notify();
                    });
                    return;
                }
            };
            let Ok(Ok(Some(path))) = rx.await else {
                let _ = this.update(cx, |this, cx| {
                    this.backup_note.clear();
                    cx.notify();
                });
                return;
            };
            let display = path.display().to_string();
            let write_res = cx
                .background_executor()
                .spawn(async move { crate::fs_util::atomic_write(&path, bytes) })
                .await;
            let note = match write_res {
                Ok(()) => format!("Saved {count} series to {display}"),
                Err(e) => format!("Couldn't save the backup: {e}"),
            };
            let _ = this.update(cx, |this, cx| {
                this.backup_note = note;
                cx.notify();
            });
        })
        .detach();
    }

    fn export_backup_json(&mut self, cx: &mut Context<Self>) {
        let snap = self.store.read(cx).backup_json_snapshot();
        self.backup_note = "Preparing JSON backup…".into();
        cx.notify();
        let home = std::env::home_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&home, Some("kuroyomi-backup.json"));
        cx.spawn(async move |this, cx| {
            let built = cx.background_executor().spawn(async move { snap.build_json() }).await;
            let (bytes, count) = match built {
                Ok(x) => x,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.backup_note = e;
                        cx.notify();
                    });
                    return;
                }
            };
            let Ok(Ok(Some(path))) = rx.await else {
                let _ = this.update(cx, |this, cx| {
                    this.backup_note.clear();
                    cx.notify();
                });
                return;
            };
            let display = path.display().to_string();
            let write_res = cx
                .background_executor()
                .spawn(async move { crate::fs_util::atomic_write(&path, bytes) })
                .await;
            let note = match write_res {
                Ok(()) => format!("Saved {count} series (JSON v1, no secrets) to {display}"),
                Err(e) => format!("Couldn't save the backup: {e}"),
            };
            let _ = this.update(cx, |this, cx| {
                this.backup_note = note;
                cx.notify();
            });
        })
        .detach();
    }

    fn export_library_list(&mut self, markdown: bool, cx: &mut Context<Self>) {
        let (default_name, label) = if markdown {
            ("kuroyomi-library.md", "Markdown")
        } else {
            ("kuroyomi-library.csv", "CSV")
        };
        let content = self.store.read(cx).format_library_export(markdown);
        let home = std::env::home_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&home, Some(default_name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let note = match crate::fs_util::atomic_write(&path, content) {
                Ok(()) => format!("Exported {label} to {}", path.display()),
                Err(e) => format!("Export failed: {e}"),
            };
            let _ = this.update(cx, |this, cx| {
                this.maint_note = note;
                cx.notify();
            });
        })
        .detach();
    }

    fn import_backup(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let read_res = cx
                .background_executor()
                .spawn(async move {
                    std::fs::read(&path).map_err(|e| format!("Couldn't open the file: {e}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let restored = read_res.and_then(|b| this.store.update(cx, |s, cx| s.restore(b, cx)));
                this.backup_note = match restored {
                    Ok(n) => {
                        crate::sync::run(this.store.clone(), cx);
                        format!("Restored {n} series")
                    }
                    Err(e) => e,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_downloads(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                set_downloads(&this.store, cx, |p| p.download_dir = crate::portable::stored(&path))
            });
        })
        .detach();
    }

    fn pick_local_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose local source folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.local_dir = crate::portable::stored(&path)));
            });
        })
        .detach();
    }

    fn pick_backup_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose backup folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_backup_dir = crate::portable::stored(&path)));
            });
        })
        .detach();
    }

    fn scan_fonts(&mut self, cx: &mut Context<Self>) {
        fonts::load(cx);
        self.font_files = fonts::files();
        self.filter_fonts(cx);
    }

    fn filter_fonts(&mut self, cx: &mut Context<Self>) {
        let query = self.font_search.read(cx).text.trim().to_lowercase();
        self.font_matches = fonts::google()
            .iter()
            .copied()
            .filter(|n| n.to_lowercase().contains(&query))
            .collect();
        cx.notify();
    }

    fn download_font(&mut self, name: &'static str, cx: &mut Context<Self>) {
        if self.downloading.contains(&name) {
            return;
        }
        self.downloading.push(name);
        self.font_failed = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { fonts::download(name) }).await;
            let _ = this.update(cx, |this, cx| {
                this.downloading.retain(|n| *n != name);
                match result {
                    Ok(_) => this.scan_fonts(cx),
                    Err(e) => this.font_failed = Some((name, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_font(&mut self, slot: usize, family: Option<&'static str>, cx: &mut Context<Self>) {
        let key = fonts::SLOTS[slot].0.to_string();
        self.font_open = None;
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| match family {
                Some(f) => drop(p.fonts.insert(key, f.to_string())),
                None => drop(p.fonts.remove(&key)),
            })
        });
        fonts::choose(&self.store.read(cx).prefs().fonts);
        cx.refresh_windows();
    }

    fn create_custom_theme(&mut self, cx: &mut Context<Self>) {
        let name = self.custom_name.read(cx).text.trim().to_string();
        if name.is_empty() {
            self.custom_note = "Enter a theme name.".into();
            return cx.notify();
        }
        let Some(bg) = theme::parse_hex_color(&self.custom_bg.read(cx).text) else {
            self.custom_note = "Background must be a 6-digit hex colour like #10141E.".into();
            return cx.notify();
        };
        let Some(surface) = theme::parse_hex_color(&self.custom_surface.read(cx).text) else {
            self.custom_note = "Surface must be a 6-digit hex colour like #192030.".into();
            return cx.notify();
        };
        let Some(accent) = theme::parse_hex_color(&self.custom_accent.read(cx).text) else {
            self.custom_note = "Accent must be a 6-digit hex colour like #4C9BFF.".into();
            return cx.notify();
        };
        let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let id = format!("custom-{slug}");
        let mut list = theme::custom_themes();
        list.retain(|t| t.id != id);
        list.push(theme::CustomTheme::from_palette(id.clone(), name, self.custom_light, bg, surface, accent));
        let json = serde_json::to_string(&list).unwrap_or_default();
        theme::set_custom_themes(&json);
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| {
                p.custom_themes_json = json;
                p.theme = id.clone();
                p.accent.clear();
            })
        });
        theme::apply(&id, "");
        self.custom_note = "Custom theme created and applied.".into();
        cx.emit(SettingsEvent::ApplyAppIcon);
        cx.refresh_windows();
    }

    fn delete_custom_theme(&mut self, id: String, cx: &mut Context<Self>) {
        let mut list = theme::custom_themes();
        list.retain(|t| t.id != id);
        let json = serde_json::to_string(&list).unwrap_or_default();
        theme::set_custom_themes(&json);
        let (next_theme, next_accent) = {
            let p = self.store.read(cx).prefs();
            (if p.theme == id { "kuro".into() } else { p.theme.clone() }, p.accent.clone())
        };
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| {
                p.custom_themes_json = json;
                p.theme = next_theme.clone();
            })
        });
        theme::apply(&next_theme, &next_accent);
        cx.emit(SettingsEvent::ApplyAppIcon);
        cx.refresh_windows();
    }

    fn import_custom_theme(&mut self, cx: &mut Context<Self>) {
        let raw = self.custom_import.read(cx).text.trim().to_string();
        let parsed: theme::CustomTheme = match serde_json::from_str(&raw) {
            Ok(t) => t,
            Err(e) => {
                self.custom_note = format!("Invalid theme JSON: {e}");
                return cx.notify();
            }
        };
        let id = parsed.id.trim().to_string();
        if id.is_empty() || parsed.name.trim().is_empty() {
            self.custom_note = "Theme JSON must include non-empty \"id\" and \"name\".".into();
            return cx.notify();
        }
        let colors = [
            parsed.bg, parsed.panel_bg, parsed.surface, parsed.hover, parsed.border,
            parsed.rule, parsed.line, parsed.text, parsed.body, parsed.muted,
            parsed.faint, parsed.accent, parsed.accent_text, parsed.wash,
        ];
        if colors.iter().any(|&c| c > 0xFF_FFFF) {
            self.custom_note = "Theme JSON colors must be 24-bit RGB values (0x000000–0xFFFFFF).".into();
            return cx.notify();
        }
        let mut parsed = parsed;
        parsed.id = id.clone();
        let mut list = theme::custom_themes();
        list.retain(|t| t.id != id);
        list.push(parsed);
        let json = serde_json::to_string(&list).unwrap_or_default();
        theme::set_custom_themes(&json);
        self.store.update(cx, |s, cx| {
            s.edit_prefs(cx, |p| {
                p.custom_themes_json = json;
                p.theme = id.clone();
                p.accent.clear();
            })
        });
        theme::apply(&id, "");
        self.custom_import.update(cx, |i, cx| i.clear(cx));
        self.custom_note = "Imported theme and applied.".into();
        cx.emit(SettingsEvent::ApplyAppIcon);
        cx.refresh_windows();
    }

    fn set_pin(&mut self, cx: &mut Context<Self>) {
        let pin = self.pin_input.read(cx).text.trim().to_string();
        if pin.len() < 4 {
            self.pin_note = "Use at least 4 characters for the PIN.".into();
            return cx.notify();
        }
        let hash = match crate::security::try_pin_hash(&pin) {
            Ok(h) => h,
            Err(e) => {
                self.pin_note = e.into();
                return cx.notify();
            }
        };
        self.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.privacy_pin_hash = hash));
        self.pin_input.update(cx, |i, cx| i.clear(cx));
        self.pin_note = "Privacy PIN saved.".into();
        cx.notify();
    }

    fn sync_now(&mut self, cx: &mut Context<Self>) {
        let (host, key) = (self.sync_host.read(cx).text.clone(), self.sync_key.read(cx).text.clone());
        self.store.update(cx, |s, cx| s.set_sync_account(&host, &key, cx));
        crate::sync::run(self.store.clone(), cx);
    }

    fn copy_qr_pairing(&mut self, text: String, kind: &'static str, note: &'static str, cx: &mut Context<Self>) {
        cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(text));
        self.qr_copied = Some(kind);
        self.qr_note = note.into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                if this.qr_copied == Some(kind) {
                    this.qr_copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn import_sync_pairing(&mut self, cx: &mut Context<Self>) {
        let raw = self.qr_import_input.read(cx).text.clone();
        match crate::qr::parse_pairing(&raw) {
            Ok(cfg) => {
                self.sync_host.update(cx, |i, cx| i.set_text(cfg.host.clone(), cx));
                self.sync_key.update(cx, |i, cx| i.set_text(cfg.key.clone(), cx));
                self.qr_import_input.update(cx, |i, cx| i.clear(cx));
                self.store.update(cx, |s, cx| {
                    let _ = s.ensure_sync_device_id(cx);
                    s.set_sync_account(&cfg.host, &cfg.key, cx);
                });
                self.qr_note = {
                    let peer: String = cfg.device_id.chars().filter(|c| !c.is_control()).take(64).collect();
                    if peer.is_empty() {
                        "Imported SyncYomi pairing config.".into()
                    } else {
                        format!("Imported SyncYomi pairing config (paired from {peer}).")
                    }
                };
                self.qr_copied = None;
                cx.notify();
            }
            Err(e) => {
                self.qr_note = e;
                self.qr_copied = None;
                cx.notify();
            }
        }
    }

    fn toggle_row(
        &self,
        id: impl Into<gpui::ElementId>,
        title: &'static str,
        note: impl Into<SharedString>,
        on: bool,
        edit: fn(&mut crate::store::Prefs, bool),
    ) -> gpui::Div {
        let store = self.store.clone();
        row(
            title,
            note,
            div().child(ui::toggle_switch(id, on, None).on_click(move |_, _, cx| {
                store.update(cx, |s, cx| s.edit_prefs(cx, |p| edit(p, !on)))
            })),
        )
    }

    // -------------------------------------------------------------------------
    // Page 1: Appearance
    // -------------------------------------------------------------------------
    fn page_appearance(&mut self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let (theme_id, accent_id) = (prefs.theme.clone(), prefs.accent.clone());
        let filter = self.theme_filter;

        let mode_bar = choice_group(vec![
            choice_item("tf-all", "All themes", filter == ThemeFilter::All)
                .on_click(cx.listener(|this, _, _, cx| { this.theme_filter = ThemeFilter::All; cx.notify(); }))
                .into_any_element(),
            choice_item("tf-dark", "Dark", filter == ThemeFilter::Dark)
                .on_click(cx.listener(|this, _, _, cx| { this.theme_filter = ThemeFilter::Dark; cx.notify(); }))
                .into_any_element(),
            choice_item("tf-light", "Light", filter == ThemeFilter::Light)
                .on_click(cx.listener(|this, _, _, cx| { this.theme_filter = ThemeFilter::Light; cx.notify(); }))
                .into_any_element(),
        ]);

        let filtered_themes: Vec<_> = theme::THEMES
            .iter()
            .filter(|t| match filter {
                ThemeFilter::All => true,
                ThemeFilter::Dark => !t.is_light,
                ThemeFilter::Light => t.is_light,
            })
            .collect();

        let theme_rows = filtered_themes.chunks(3).map(|chunk| {
            let pad = 3usize.saturating_sub(chunk.len());
            div()
                .w_full()
                .flex()
                .gap(u(12.))
                .children(chunk.iter().map(|t| {
                    let on = theme_id == t.id || ((theme_id.is_empty() || theme_id == "nano") && t.id == "kuro");
                    let (id, cur_accent) = (t.id, accent_id.clone());
                    div()
                        .id(SharedString::from(format!("theme-card-{id}")))
                        .flex_1()
                        .min_w_0()
                        .p(u(12.))
                        .rounded(u(ui::CARD_RADIUS))
                        .border_1()
                        .border_color(rgb(if on { theme::accent() } else { theme::line() }))
                        .bg(rgb(t.bg))
                        .flex()
                        .flex_col()
                        .gap(u(10.))
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(if on { theme::accent() } else { theme::muted() })))
                        .on_click(cx.listener(move |this, _, _, cx| this.apply_theme(id, &cur_accent, cx)))
                        .child(
                            div()
                                .w_full()
                                .h(u(68.))
                                .rounded(u(8.))
                                .border_1()
                                .border_color(rgb(t.border))
                                .bg(rgb(t.panel_bg))
                                .overflow_hidden()
                                .flex()
                                .child(
                                    div()
                                        .w(u(28.))
                                        .h_full()
                                        .p(u(6.))
                                        .bg(rgb(t.surface))
                                        .border_r_1()
                                        .border_color(rgb(t.rule))
                                        .flex()
                                        .flex_col()
                                        .gap(u(6.))
                                        .child(div().h(u(5.)).w(u(12.)).rounded(u(2.5)).bg(rgb(t.accent)))
                                        .child(div().h(u(4.)).w_full().rounded(u(2.)).bg(rgb(t.line)))
                                        .child(div().h(u(4.)).w(u(13.)).rounded(u(2.)).bg(rgb(t.border)))
                                        .child(div().h(u(4.)).w(u(11.)).rounded(u(2.)).bg(rgb(t.border))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .p(u(8.))
                                        .flex()
                                        .flex_col()
                                        .justify_between()
                                        .gap(u(6.))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(u(6.))
                                                .child(div().h(u(6.)).w(u(48.)).rounded(u(3.)).bg(rgb(t.accent)))
                                                .child(div().h(u(5.)).w(u(22.)).rounded(u(2.5)).bg(rgb(t.line))),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .flex()
                                                .gap(u(5.))
                                                .child(div().h_full().flex_1().rounded(u(4.)).bg(rgb(t.surface)).border_1().border_color(rgb(t.border)))
                                                .child(div().h_full().flex_1().rounded(u(4.)).bg(rgb(t.surface)).border_1().border_color(rgb(t.border)))
                                                .child(div().h_full().flex_1().rounded(u(4.)).bg(rgb(t.surface)).border_1().border_color(rgb(t.border))),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(u(6.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(u(13.))
                                        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                        .text_color(rgb(t.text))
                                        .child(t.name),
                                )
                                .when(on, |d| d.child(crate::check(12., t.accent))),
                        )
                }))
                .children((0..pad).map(|_| div().flex_1().min_w_0()))
        });

        let custom_list: Vec<_> = theme::custom_themes()
            .into_iter()
            .filter(|t| match filter {
                ThemeFilter::All => true,
                ThemeFilter::Dark => !t.is_light,
                ThemeFilter::Light => t.is_light,
            })
            .collect();
        let custom_cards = (!custom_list.is_empty()).then(|| {
            div().flex().flex_wrap().gap(u(8.)).children(custom_list.into_iter().map(|t| {
                let on = theme_id == t.id;
                let (id, del_id, cur_accent) = (t.id.clone(), t.id.clone(), accent_id.clone());
                div()
                    .id(SharedString::from(format!("ctheme-{id}")))
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .px(u(10.))
                    .py(u(6.))
                    .rounded(u(8.))
                    .border_1()
                    .border_color(rgb(if on { theme::accent() } else { theme::line() }))
                    .bg(rgb(t.bg))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_theme(&id, &cur_accent, cx)))
                    .child(div().size(u(10.)).rounded_full().bg(rgb(t.accent)))
                    .child(div().text_size(u(12.5)).text_color(rgb(t.text)).child(t.name))
                    .child(
                        div()
                            .id(SharedString::from(format!("ctheme-del-{del_id}")))
                            .pl(u(4.))
                            .text_size(u(11.))
                            .text_color(rgb(t.muted))
                            .hover(|s| s.text_color(rgb(theme::accent())))
                            .child("✕")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.delete_custom_theme(del_id.clone(), cx);
                            })),
                    )
            }))
        });

        let theme_picker = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(12.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(u(10.))
                    .child(label("Theme", "Choose from 13 built-in palettes or your custom themes."))
                    .child(mode_bar),
            )
            .children(theme_rows)
            .children(custom_cards);

        let pure_black_on = prefs.pure_black;
        let pure_black_row = row(
            "Pure black dark mode",
            "Use true black (#000000) backgrounds with any dark theme while keeping its accent and text colours.",
            div().child(ui::toggle_switch("pure-black-sw", pure_black_on, None).on_click(cx.listener(move |this, _, _, cx| {
                let next = !pure_black_on;
                let (t, a) = this.store.update(cx, |s, cx| {
                    s.edit_prefs(cx, |p| p.pure_black = next);
                    (s.prefs().theme.clone(), s.prefs().accent.clone())
                });
                theme::set_pure_black(next);
                theme::apply(&t, &a);
                cx.emit(SettingsEvent::ApplyAppIcon);
                cx.refresh_windows();
            }))),
        );

        let accent_rows = theme::ACCENTS.chunks(4).map(|chunk| {
            div().flex().flex_wrap().gap(u(8.)).children(chunk.iter().map(|&(id, name, color)| {
                let on = accent_id == id;
                let (cur_theme, swatch) = (theme_id.clone(), if color == 0 { theme::find(&theme_id).accent } else { color });
                ui::filter_chip_compact(
                    SharedString::from(format!("accent-swatch-{}", if id.is_empty() { "theme" } else { id })),
                    "",
                    on,
                )
                .min_w(u(96.))
                .h(u(30.))
                .px(u(11.))
                .gap(u(7.))
                .child(div().size(u(10.)).rounded_full().bg(rgb(swatch)))
                .child(name)
                .on_click(cx.listener(move |this, _, _, cx| this.apply_theme(&cur_theme, id, cx)))
            }))
        });
        let accent_picker = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label("Accent colour", "Override the active theme's highlight colour."))
            .children(accent_rows);

        let custom_editor = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(u(10.))
                    .child(label("Custom theme creator", "Build, export, or import your own colour palette."))
                    .child(
                        div()
                            .flex()
                            .gap(u(6.))
                            .child(ui::action_button_compact("ct-export", "Copy JSON", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                let name = this.custom_name.read(cx).text.trim().to_string();
                                let json = theme::export_current_json(if name.is_empty() { "Custom" } else { &name });
                                cx.write_clipboard(gpui::ClipboardKind::Standard, gpui::ClipboardItem::new_string(json));
                                this.custom_note = "Copied current theme JSON to clipboard.".into();
                                cx.notify();
                            })))
                            .child(
                                ui::action_button_compact(
                                    "ct-toggle",
                                    if self.custom_open { "Hide editor" } else { "New theme" },
                                    if self.custom_open { ButtonTone::AccentText } else { ButtonTone::Secondary },
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.custom_open = !this.custom_open;
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            .when(self.custom_open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(8.))
                        .child(div().w(u(160.)).child(self.custom_name.clone()))
                        .child(div().w(u(106.)).child(self.custom_bg.clone()))
                        .child(div().w(u(106.)).child(self.custom_surface.clone()))
                        .child(div().w(u(106.)).child(self.custom_accent.clone()))
                        .child(
                            choice_group(vec![
                                choice_item("ct-dark", "Dark", !self.custom_light)
                                    .on_click(cx.listener(|this, _, _, cx| { this.custom_light = false; cx.notify(); }))
                                    .into_any_element(),
                                choice_item("ct-light", "Light", self.custom_light)
                                    .on_click(cx.listener(|this, _, _, cx| { this.custom_light = true; cx.notify(); }))
                                    .into_any_element(),
                            ]),
                        )
                        .child(ui::action_button_compact("ct-create", "Create", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.create_custom_theme(cx)))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(u(8.))
                        .child(div().flex_1().child(self.custom_import.clone()))
                        .child(ui::action_button_compact("ct-import", "Import JSON", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.import_custom_theme(cx)))),
                )
            })
            .when(!self.custom_note.is_empty(), |d| d.child(note_line(&self.custom_note)));

        let series_page = self.toggle_row(
            "hero-sw",
            "Cover backdrop",
            "Show the cover, blurred and faded, behind the top of a series page.",
            !prefs.hide_cover_hero,
            |p, v| p.hide_cover_hero = !v,
        );
        let adaptive_row = self.toggle_row(
            "adaptive-sw",
            "Cover-adaptive accent",
            "Tint each series page’s buttons and links with a colour sampled from its cover.",
            prefs.adaptive_accent,
            |p, v| p.adaptive_accent = v,
        );
        let sidebar_row = row(
            "Sidebar navigation items",
            "Show or hide optional tabs from the left navigation rail.",
            div()
                .flex()
                .flex_wrap()
                .gap(u(6.))
                .child(ui::filter_chip_compact("nav-upd", "Updates", !prefs.hide_updates_nav).on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_updates_nav = !p.hide_updates_nav)))))
                .child(ui::filter_chip_compact("nav-feed", "Feed", !prefs.hide_feed_nav).on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_feed_nav = !p.hide_feed_nav)))))
                .child(ui::filter_chip_compact("nav-hist", "History", !prefs.hide_history_nav).on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_history_nav = !p.hide_history_nav))))),
        );

        let rel_ts_row = self.toggle_row(
            "rel-ts-sw",
            "Relative timestamps",
            "Show dates like '3 d ago' for recent chapters and history.",
            prefs.relative_timestamps,
            |p, v| p.relative_timestamps = v,
        );
        let cur_dfmt = prefs.date_format.clone();
        let date_fmt_row = row(
            "Date format",
            "Format used for older dates or when relative timestamps are off.",
            choice_group(
                [("", "YYYY-MM-DD"), ("dmy", "DD/MM/YYYY"), ("mdy", "MM/DD/YYYY"), ("short", "DD MMM YYYY")]
                    .into_iter()
                    .map(|(k, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("dfmt-{k}")), lbl, cur_dfmt == k)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.date_format = k.into())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let time_fmt_row = row(
            "Time format",
            "Show clock times in History using 12-hour or 24-hour format.",
            choice_group(
                [("", "Off"), ("12h", "12-hour"), ("24h", "24-hour")]
                    .into_iter()
                    .map(|(k, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("tfmt-{k}")), lbl, prefs.time_format == k)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.time_format = k.into())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );

        let font_rows: Vec<AnyElement> = fonts::SLOTS
            .into_iter()
            .enumerate()
            .map(|(slot, (key, name, default))| {
                let current = prefs.fonts.get(key).cloned();
                let open = self.font_open == Some(slot);
                let list = open.then(|| {
                    let lead = usize::from(self.font_search.read(cx).text.trim().is_empty());
                    let rows = uniform_list(
                        ("font-list", slot),
                        self.font_matches.len() + lead,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let current = this.store.read(cx).prefs().fonts.get(key).cloned();
                            range
                                .map(|ix| {
                                    let row = div().id(("font", ix)).w_full().h(u(34.)).px(u(12.)).rounded(u(6.)).flex().items_center().gap_3();
                                    let pick = |row: Stateful<gpui::Div>, on: bool| {
                                        row.cursor_pointer()
                                            .when(on, |d| d.bg(rgb(theme::hover())).font_weight(FontWeight::SEMIBOLD))
                                            .when(!on, |d| d.text_color(rgb(theme::muted())).hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text()))))
                                    };
                                    if ix < lead {
                                        return pick(row, current.is_none())
                                            .child(format!("{default} (default)"))
                                            .on_click(cx.listener(move |this, _, _, cx| this.choose_font(slot, None, cx)))
                                            .into_any_element();
                                    }
                                    let name = this.font_matches[ix - lead];
                                    let row = row.child(div().flex_1().min_w_0().truncate().child(name));
                                    if fonts::installed(&this.font_files, name) {
                                        pick(row, current.as_deref() == Some(name))
                                            .on_click(cx.listener(move |this, _, _, cx| this.choose_font(slot, Some(name), cx)))
                                            .into_any_element()
                                    } else if this.downloading.contains(&name) {
                                        row.text_color(rgb(theme::faint())).child(div().text_size(u(12.)).child("Downloading…")).into_any_element()
                                    } else {
                                        row.text_color(rgb(theme::faint()))
                                            .child(
                                                div()
                                                    .id(("font-download", ix))
                                                    .flex_none()
                                                    .size(u(26.))
                                                    .rounded(u(13.))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(rgb(theme::hover())))
                                                    .child(gpui::svg().path("icons/download.svg").size(u(16.)).text_color(rgb(theme::muted())))
                                                    .on_click(cx.listener(move |this, _, _, cx| this.download_font(name, cx))),
                                            )
                                            .into_any_element()
                                    }
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.font_scroll)
                    .size_full();
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(8.))
                        .child(self.font_search.clone())
                        .child(
                            div()
                                .w_full()
                                .h(u(280.))
                                .p(u(6.))
                                .rounded(u(10.))
                                .border_1()
                                .border_color(rgb(theme::line()))
                                .child(rows)
                                .child(crate::scrollbar("settings-fonts", self.font_scroll.clone())),
                        )
                });
                let note = open.then(|| self.font_failed.clone()).flatten().map(|(name, why)| {
                    let page = format!("https://fonts.google.com/specimen/{}", name.replace(' ', "+"));
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(8.))
                        .child(note_line(&format!(
                            "Couldn’t download {name} ({why}). Put its .ttf files in {}, then reopen this list.",
                            fonts::folder()
                        )))
                        .child(
                            div()
                                .flex()
                                .gap(u(6.))
                                .child(ui::action_button_compact(("font-page", slot), "Open Google Fonts", ButtonTone::Primary).on_click(cx.listener(move |_, _, _, cx| cx.open_url(&page))))
                                .child(ui::action_button_compact(("font-folder", slot), "Open fonts folder", ButtonTone::Secondary).on_click(cx.listener(|_, _, _, cx| {
                                    let _ = std::fs::create_dir_all(fonts::dir());
                                    cx.reveal_path(&fonts::dir());
                                }))),
                        )
                });
                div()
                    .w_full()
                    .py(u(14.))
                    .flex()
                    .flex_col()
                    .gap(u(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(label(format!("{name} font"), ""))
                            .child(
                                ui::action_button_compact(
                                    ("font-slot", slot),
                                    current.clone().unwrap_or_else(|| default.to_string()),
                                    if open { ButtonTone::AccentText } else { ButtonTone::Secondary },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.font_open = if this.font_open == Some(slot) { None } else { Some(slot) };
                                    if this.font_open.is_some() {
                                        this.font_scroll = Default::default();
                                        this.font_search.update(cx, |i, cx| i.clear(cx));
                                        this.scan_fonts(cx);
                                    }
                                    cx.notify();
                                })),
                            ),
                    )
                    .children(note)
                    .children(list)
                    .into_any_element()
            })
            .collect();

        // KuroYomi Logo Studio: 4 modes × 12 HD designs × 24 curated kanji marks.
        let icon_mode = crate::app_icon::IconMode::from_pref(&prefs.app_icon_mode);
        let icon_style = crate::app_icon::IconStyle::from_pref(&prefs.app_icon_shape);
        let icon_glyph_idx = crate::app_icon::glyph_index_from_pref(&prefs.app_icon_glyph);
        let icon_glyph = crate::app_icon::glyph_info(icon_glyph_idx);
        let icon_fixed = prefs.app_icon_fixed_accent;
        let icon_accent = crate::app_icon::active_accent_override();
        let resolved_mode = crate::app_icon::resolved_mode();
        let ui_light = theme::is_light();

        let hero_img = crate::app_icon::preview_image(
            crate::app_icon::phys_px(88., window),
            resolved_mode,
            icon_style,
            icon_glyph_idx,
            icon_accent,
        );
        let task32_img = crate::app_icon::preview_image(
            crate::app_icon::phys_px(28., window),
            resolved_mode,
            icon_style,
            icon_glyph_idx,
            icon_accent,
        );
        let task16_img = crate::app_icon::preview_image(
            crate::app_icon::phys_px(20., window),
            resolved_mode,
            icon_style,
            icon_glyph_idx,
            icon_accent,
        );
        let hero_side_img = crate::app_icon::preview_image_ex(
            crate::app_icon::phys_px(22., window),
            if ui_light { crate::app_icon::IconMode::Light } else { crate::app_icon::IconMode::Obsidian },
            crate::app_icon::IconStyle::GlyphOnly,
            icon_glyph_idx,
            icon_accent,
            false,
        );

        let studio_hero = div()
            .w_full()
            .p(u(16.))
            .rounded(u(ui::CARD_RADIUS))
            .bg(rgb(theme::bg()))
            .border_1()
            .border_color(rgb(theme::line()))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(u(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(16.))
                    .child(
                        div()
                            .size(u(96.))
                            .rounded(u(20.))
                            .bg(rgb(if ui_light { 0xF3F0FA } else { 0x111018 }))
                            .border_1()
                            .border_color(rgb(theme::rule()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(gpui::img(hero_img).size(u(88.)).flex_none()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(u(5.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(u(8.))
                                    .child(
                                        div()
                                            .font_family(fonts::display())
                                            .font_weight(FontWeight::EXTRA_BOLD)
                                            .text_size(u(20.))
                                            .text_color(rgb(theme::text()))
                                            .child(format!("{} · {}", icon_glyph.kanji, icon_style.title()).to_uppercase()),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(fonts::mono())
                                    .text_size(u(11.5))
                                    .text_color(rgb(theme::accent_text()))
                                    .child(format!(
                                        "{} ({}) · {} · {}",
                                        icon_glyph.romaji,
                                        icon_glyph.meaning,
                                        icon_mode.label(),
                                        if icon_fixed { "Signature Violet" } else { "App accent" }
                                    )),
                            )
                            .child(
                                div()
                                    .pt(u(2.))
                                    .flex()
                                    .items_center()
                                    .gap(u(10.))
                                    .child(
                                        div()
                                            .px(u(8.))
                                            .py(u(4.))
                                            .rounded(u(8.))
                                            .bg(rgb(theme::surface()))
                                            .border_1()
                                            .border_color(rgb(theme::rule()))
                                            .flex()
                                            .items_center()
                                            .gap(u(6.))
                                            .child(gpui::img(task32_img).size(u(28.)).flex_none())
                                            .child(gpui::img(task16_img).size(u(20.)).flex_none())
                                            .child(div().font_family(fonts::mono()).text_size(u(10.)).text_color(rgb(theme::faint())).child("TASKBAR")),
                                    )
                                    .child(
                                        div()
                                            .px(u(8.))
                                            .py(u(4.))
                                            .rounded(u(8.))
                                            .bg(rgb(theme::surface()))
                                            .border_1()
                                            .border_color(rgb(theme::rule()))
                                            .flex()
                                            .items_center()
                                            .gap(u(5.))
                                            .child(gpui::img(hero_side_img).size(u(22.)).flex_none())
                                            .child(div().font_family(fonts::display()).font_weight(FontWeight::EXTRA_BOLD).text_size(u(13.)).text_color(rgb(theme::text())).child(ui::APP_NAME_UPPER)),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .when(accent_id != crate::app_icon::VIOLET_ACCENT_ID, |d| {
                        let cur_theme = theme_id.clone();
                        d.child(
                            ui::action_button_compact("icon-use-violet", "Use Violet", ButtonTone::Secondary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_theme(&cur_theme, crate::app_icon::VIOLET_ACCENT_ID, cx);
                                })),
                        )
                    })
                    .child(
                        ui::action_button_compact("icon-random", "Surprise me", ButtonTone::AccentText).on_click(cx.listener(|this, _, _, cx| {
                            let mut rnd = [0u8; 2];
                            let _ = getrandom::fill(&mut rnd);
                            let st = crate::app_icon::IconStyle::ALL[(rnd[0] as usize) % crate::app_icon::IconStyle::ALL.len()];
                            let gl = &crate::app_icon::GLYPHS[(rnd[1] as usize) % crate::app_icon::GLYPHS.len()];
                            this.store.update(cx, |s, cx| {
                                s.edit_prefs(cx, |p| {
                                    p.app_icon_shape = st.pref_key().into();
                                    p.app_icon_glyph = gl.slug.into();
                                });
                            });
                            cx.emit(SettingsEvent::ApplyAppIcon);
                            cx.refresh_windows();
                        })),
                    )
                    .child(
                        ui::action_button_compact("icon-reset", "Reset 玄", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| {
                                s.edit_prefs(cx, |p| {
                                    p.app_icon_mode.clear();
                                    p.app_icon_shape.clear();
                                    p.app_icon_glyph.clear();
                                    p.app_icon_fixed_accent = true;
                                });
                            });
                            cx.emit(SettingsEvent::ApplyAppIcon);
                            cx.refresh_windows();
                        })),
                    ),
            );

        let mode_row = row(
            "Icon surface",
            "Pick Auto (follows UI theme), Obsidian dark void, pure AMOLED True Black, or Crisp Pearl light.",
            choice_group(
                [
                    crate::app_icon::IconMode::Auto,
                    crate::app_icon::IconMode::Obsidian,
                    crate::app_icon::IconMode::TrueBlack,
                    crate::app_icon::IconMode::Light,
                ]
                .into_iter()
                .enumerate()
                .map(|(i, m)| {
                    choice_item(("icon-mode", i), m.label(), icon_mode == m)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_icon_mode = m.pref_key().into()));
                            cx.emit(SettingsEvent::ApplyAppIcon);
                            cx.refresh_windows();
                        }))
                        .into_any_element()
                })
                .collect(),
            ),
        );

        let style_cards: Vec<_> = crate::app_icon::IconStyle::ALL
            .iter()
            .enumerate()
            .map(|(i, &pstyle)| {
                let selected = icon_style == pstyle;
                let preview_logical = if pstyle == crate::app_icon::IconStyle::GlyphOnly { 66. } else { 76. };
                let preview = crate::app_icon::preview_image(
                    crate::app_icon::phys_px(preview_logical, window),
                    resolved_mode,
                    pstyle,
                    icon_glyph_idx,
                    icon_accent,
                );
                let preview_el = if pstyle == crate::app_icon::IconStyle::GlyphOnly {
                    div()
                        .size(u(76.))
                        .rounded(u(16.))
                        .border_1()
                        .border_color(rgb(if ui_light { 0xDDD7EC } else { 0x2B253B }))
                        .bg(rgb(if ui_light { 0xF3F0FA } else { 0x15121E }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(gpui::img(preview).size(u(66.)).flex_none())
                        .into_any_element()
                } else {
                    div()
                        .size(u(76.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(gpui::img(preview).size(u(76.)).flex_none())
                        .into_any_element()
                };
                div()
                    .id(("app-icon-style", i))
                    .w(u(132.))
                    .p(u(10.))
                    .rounded(u(ui::CARD_RADIUS))
                    .border_1()
                    .border_color(rgb(if selected { theme::accent() } else { theme::line() }))
                    .bg(rgb(if selected { theme::wash() } else { theme::bg() }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(u(8.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(if selected { theme::accent() } else { theme::muted() })))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_icon_shape = pstyle.pref_key().into()));
                        cx.emit(SettingsEvent::ApplyAppIcon);
                        cx.refresh_windows();
                    }))
                    .child(preview_el)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(u(1.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(u(4.))
                                    .text_size(u(12.))
                                    .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                    .text_color(rgb(theme::text()))
                                    .child(pstyle.title())
                                    .when(selected, |d| d.child(crate::check(10., theme::accent()))),
                            )
                            .child(
                                div()
                                    .font_family(fonts::mono())
                                    .text_size(u(10.))
                                    .text_color(rgb(if selected { theme::accent_text() } else { theme::faint() }))
                                    .child(pstyle.subtitle()),
                            ),
                    )
            })
            .collect();

        let glyph_cards: Vec<_> = crate::app_icon::GLYPHS
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let selected = icon_glyph_idx == i;
                let preview = crate::app_icon::preview_image(
                    crate::app_icon::phys_px(52., window),
                    resolved_mode,
                    icon_style,
                    i,
                    icon_accent,
                );
                div()
                    .id(("app-icon-glyph", i))
                    .w(u(82.))
                    .p(u(7.))
                    .rounded(u(10.))
                    .border_1()
                    .border_color(rgb(if selected { theme::accent() } else { theme::line() }))
                    .bg(rgb(if selected { theme::wash() } else { theme::bg() }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(u(4.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(if selected { theme::accent() } else { theme::muted() })))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| {
                            s.edit_prefs(cx, |p| p.app_icon_glyph = if i == 0 { String::new() } else { g.slug.into() });
                        });
                        cx.emit(SettingsEvent::ApplyAppIcon);
                        cx.refresh_windows();
                    }))
                    .child(gpui::img(preview).size(u(52.)).flex_none())
                    .child(
                        div()
                            .font_family(fonts::mono())
                            .text_size(u(10.))
                            .text_color(rgb(if selected { theme::accent_text() } else { theme::muted() }))
                            .child(format!("{} {}", g.kanji, g.meaning)),
                    )
            })
            .collect();

        let icon_cards = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(16.))
            .child(studio_hero)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(ui::section_label("Design style", Some(style_cards.len())))
                    .child(div().w_full().flex().flex_wrap().gap(u(10.)).children(style_cards)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(ui::section_label("Kanji mark", Some(glyph_cards.len())))
                    .child(div().w_full().flex().flex_wrap().gap(u(8.)).children(glyph_cards)),
            );

        let icon_color_row = row(
            "Icon accent colour",
            "Keep the signature KuroYomi Electric Violet palette, or tint the logo to match your active app accent.",
            choice_group(vec![
                choice_item("icon-col-violet", "Signature Violet", icon_fixed)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_icon_fixed_accent = true));
                        cx.emit(SettingsEvent::ApplyAppIcon);
                        cx.refresh_windows();
                    }))
                    .into_any_element(),
                choice_item("icon-col-app", "Follow app accent", !icon_fixed)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_icon_fixed_accent = false));
                        cx.emit(SettingsEvent::ApplyAppIcon);
                        cx.refresh_windows();
                    }))
                    .into_any_element(),
            ]),
        );

        vec![
            section("Theme & colours", "", many(vec![theme_picker, pure_black_row, accent_picker, custom_editor])),
            section("KuroYomi Logo Studio", "Mix 12 HD icon designs with 24 Japanese kanji marks — updates sidebar, About, App Lock, and taskbar live.", many(vec![icon_cards, mode_row, icon_color_row])),
            section("Series page & navigation", "", many(vec![series_page, adaptive_row, sidebar_row])),
            section("Dates & timestamps", "", many(vec![rel_ts_row, date_fmt_row, time_fmt_row])),
            section(
                "Fonts",
                format!("Search Google Fonts and download any family into the {} fonts folder.", ui::APP_NAME),
                card(font_rows),
            ),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 2: Library
    // -------------------------------------------------------------------------
    fn page_library(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let (categories, default_cat, hidden_cats, cat_counts) = {
            let store = self.store.read(cx);
            let cats = store.categories();
            let mut counts: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
            for s in store.library() {
                if !store.is_visible(crate::store::Area::Library, s, false) {
                    continue;
                }
                for &cid in &s.categories {
                    *counts.entry(cid).or_default() += 1;
                }
            }
            (cats, prefs.default_category, prefs.hidden_categories.clone(), counts)
        };
        let category_ids: Vec<i64> = categories.iter().map(|c| c.id).collect();
        let slots: Vec<(f32, f32)> = self.cat_drag.as_ref().map(|d| d.slots.clone()).unwrap_or_default();
        let held = self.cat_drag.as_ref().map(|d| d.from);
        let moves = self.cat_moves;
        let preview_w = self.cat_w.clone();

        let data = self.store.read(cx);
        let cat_hidden = |id: i64| data.hides_category(id) || hidden_cats.contains(&id);
        let start_on = match prefs.start_on.as_str() {
            v if v.parse().is_ok_and(cat_hidden) => String::new(),
            v => v.to_string(),
        };
        let fixed = |value: &str, label: &str| (value.to_string(), label.to_string());
        let start_chips: Vec<_> = std::iter::once(fixed("", "Library"))
            .chain(categories.iter().filter(|c| !cat_hidden(c.id)).map(|c| (c.id.to_string(), c.name.clone())))
            .chain([fixed("updates", "Updates"), fixed("history", "History")])
            .enumerate()
            .map(|(i, (value, label))| {
                let (on, store) = (start_on == value, self.store.clone());
                choice_item(("start-on", i), label, on)
                    .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.start_on = value.clone())))
                    .into_any_element()
            })
            .collect();

        let startup = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label(format!("Open {} on", ui::APP_NAME), format!("Where {} starts the next time you open it.", ui::APP_NAME)))
            .child(choice_group(start_chips));

        let empty_cats_row = self.toggle_row(
            "empty-cats-sw",
            "Show empty categories",
            "Keep category tabs with zero matches visible while searching or filtering.",
            prefs.show_empty_categories,
            |p, v| p.show_empty_categories = v,
        );
        let tag_sort_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(label("Tag priority sorting", "Comma-separated tags boosted first when sorting by 'Tag priority'."))
            .child(div().flex_none().w(u(320.)).max_w_full().child(self.tag_sort_input.clone()));
        let source_badges = self.toggle_row(
            "src-badge-sw",
            "Source badges",
            "Show a circular source icon on Library covers.",
            prefs.show_source_badge,
            |p, v| p.show_source_badge = v,
        );
        let extra_badges = row(
            "Extra cover badges",
            "Toggle unread count, language, and status pills on Library covers.",
            div()
                .flex()
                .flex_wrap()
                .gap(u(6.))
                .child(ui::filter_chip_compact("b-unread", "Unread", !prefs.hide_unread_badge).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.hide_unread_badge = !p.hide_unread_badge))
                }))
                .child(ui::filter_chip_compact("b-lang", "Language", prefs.show_lang_badge).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_lang_badge = !p.show_lang_badge))
                }))
                .child(ui::filter_chip_compact("b-status", "Status", prefs.show_status_badge).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.show_status_badge = !p.show_status_badge))
                })),
        );
        let scanlator_row = row(
            "Scanlator display",
            "How scanlation groups appear on chapter rows.",
            choice_group(
                [("", "Full"), ("title", "Group only"), ("compact", "Hidden")]
                    .into_iter()
                    .map(|(val, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("scan-{lbl}")), lbl, prefs.scanlator_display == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.scanlator_display = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let mark_dups = self.toggle_row(
            "mark_duplicates_read",
            "Mark duplicate chapters read",
            "Mark matching releases by other scanlators when you finish a chapter or mark it read.",
            prefs.mark_duplicates_read,
            |p, v| p.mark_duplicates_read = v,
        );

        let category_rows = categories.into_iter().enumerate().map(|(i, c)| {
            let id = c.id;
            let name: SharedString = c.name.clone().into();
            let raw_name = c.name.clone();
            let count = cat_counts.get(&id).copied().unwrap_or(0);
            let is_default = default_cat == Some(id);
            let is_hidden = hidden_cats.contains(&id);
            let editing = self.editing_cat == Some(id);
            let (a, b) = slots.get(i).copied().unwrap_or((0., 0.));
            let (preview_name, preview_w) = (name.clone(), preview_w.clone());

            let center = if editing {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(u(6.))
                    .child(div().flex_1().max_w(u(260.)).child(self.rename_cat.clone()))
                    .child(ui::action_button_compact(("rename-save", id as usize), "Save", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.commit_rename_category(cx))))
                    .child(ui::action_button_compact(("rename-cancel", id as usize), "Cancel", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        this.editing_cat = None;
                        cx.notify();
                    })))
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .child(div().min_w_0().truncate().child(name))
                    .child(div().flex_none().font_family(fonts::mono()).text_size(u(11.)).text_color(rgb(theme::faint())).child(count.to_string()))
                    .into_any_element()
            };

            let cat_row = div()
                .id(("category-row", id as usize))
                .size_full()
                .flex()
                .items_center()
                .gap(u(8.))
                .border_b_1()
                .border_color(rgb(theme::rule()))
                .text_size(u(14.))
                .when(!editing, |d| d.cursor(gpui::CursorStyle::OpenHand))
                .when(held == Some(i), |d| d.opacity(0.3))
                .child(grip(1.))
                .child(center)
                .when(!editing, |d| {
                    d.child(
                        ui::action_button_compact(("rename-category", id as usize), "Rename", ButtonTone::Secondary).on_click(cx.listener(move |this, _, window, cx| {
                            this.editing_cat = Some(id);
                            let val = raw_name.clone();
                            this.rename_cat.update(cx, |i, cx| {
                                i.set_text(val, cx);
                                i.focus(window, cx);
                            });
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::filter_chip_compact(("default-category", id as usize), "Default", is_default).on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| {
                                s.edit_prefs(cx, |p| p.default_category = if p.default_category == Some(id) { None } else { Some(id) })
                            });
                        })),
                    )
                    .child(
                        ui::filter_chip_compact(("hide-category", id as usize), if is_hidden { "Hidden" } else { "Hide" }, is_hidden).on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| {
                                s.edit_prefs(cx, |p| match p.hidden_categories.iter().position(|x| *x == id) {
                                    Some(pos) => drop(p.hidden_categories.remove(pos)),
                                    None => p.hidden_categories.push(id),
                                })
                            });
                        })),
                    )
                })
                .child(
                    ui::action_button_compact(("delete-category", id as usize), "Delete", ButtonTone::Danger).on_click(cx.listener(move |this, _, _, cx| {
                        if this.editing_cat == Some(id) {
                            this.editing_cat = None;
                        }
                        this.store.update(cx, |s, cx| s.remove_category(id, cx));
                        crate::sync::run(this.store.clone(), cx);
                    })),
                )
                .on_drag(DraggedCategory(id), move |_, _, _, cx| {
                    cx.new(|_| CategoryDragPreview(preview_name.clone(), preview_w.clone()))
                });

            div()
                .relative()
                .w_full()
                .h(u(ROW_H))
                .child(cat_row)
                .with_animation(
                    SharedString::from(format!("cat-slide-{i}-{moves}")),
                    Animation::new(Duration::from_millis(SLIDE_MS)).with_easing(gpui::ease_out_quint()),
                    move |d, t| d.top(u((a + (b - a) * t) * ROW_H)),
                )
        });

        let (drag_ids, drop_ids) = (category_ids.clone(), category_ids);
        let categories_card = div()
            .w_full()
            .py(u(10.))
            .child(
                div()
                    .w_full()
                    .relative()
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedCategory>, _, cx| {
                        this.cat_w.set(f32::from(ev.bounds.size.width));
                        let n = drag_ids.len();
                        let Some(from) = drag_ids.iter().position(|id| *id == ev.drag(cx).0) else { return };
                        let over = if ev.bounds.contains(&ev.event.position) {
                            let row = f32::from(ev.event.position.y - ev.bounds.origin.y) / f32::from(u(ROW_H));
                            (row.floor().max(0.) as usize).min(n - 1)
                        } else {
                            from
                        };
                        this.drag_category_to(from, over, n, cx);
                    }))
                    .on_drop(cx.listener(move |this, from: &DraggedCategory, _, cx| {
                        let over = this.cat_drag.take().map(|d| d.over);
                        this.cat_moves += 1;
                        if let Some(to) = over.and_then(|i| drop_ids.get(i).copied()).filter(|to| *to != from.0) {
                            this.store.update(cx, |s, cx| s.reorder_category(from.0, to, cx));
                            crate::sync::run(this.store.clone(), cx);
                        }
                        cx.notify();
                    }))
                    .children(category_rows),
            )
            .child(
                div()
                    .pt(u(12.))
                    .flex()
                    .items_center()
                    .gap(u(10.))
                    .child(div().flex_1().max_w(u(420.)).child(self.new_category.clone()))
                    .child(ui::action_button("add-category", "Add category", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.add_category(cx)))),
            );

        let fetch_metadata = self.toggle_row(
            "fetch-meta-sw",
            "Fetch metadata on add",
            "Load series details automatically when adding from Browse.",
            !prefs.skip_fetch_metadata,
            |p, v| p.skip_fetch_metadata = !v,
        );
        let fetch_chapters = self.toggle_row(
            "fetch-ch-sw",
            "Fetch chapters on add",
            "Load the chapter list automatically when adding from Browse.",
            !prefs.skip_fetch_chapters,
            |p, v| p.skip_fetch_chapters = !v,
        );
        let auto_update_row = row(
            "Automatic library refresh",
            format!("Check sources for new chapters on a schedule while {} is open.", ui::APP_NAME),
            choice_group(
                [(0u32, "Off"), (12, "12h"), (24, "Daily"), (72, "3 days")]
                    .into_iter()
                    .map(|(h, lbl)| {
                        let store = self.store.clone();
                        choice_item(("aup", h as usize), lbl, prefs.auto_update_hours == h)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_update_hours = h)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let forecast = self.toggle_row(
            "smart-upd-sw",
            "Smart Update",
            "Skip scheduled checks before a predicted release. Manual refresh always checks.",
            prefs.smart_updates,
            |p, v| p.smart_updates = v,
        );
        let smart_updates = row(
            "Skip during global update",
            "Exclude series matching these rules to keep refreshes fast.",
            div()
                .flex()
                .flex_wrap()
                .gap(u(6.))
                .child(ui::filter_chip_compact("su-comp", "Completed", prefs.update_skip_completed).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.update_skip_completed = !p.update_skip_completed))
                }))
                .child(ui::filter_chip_compact("su-unr", "Has unread", prefs.update_skip_with_unread).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.update_skip_with_unread = !p.update_skip_with_unread))
                }))
                .child(ui::filter_chip_compact("su-ns", "Not started", prefs.update_skip_not_started).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.update_skip_not_started = !p.update_skip_not_started))
                })),
        );

        vec![
            section("Display & startup", "", many(vec![startup, empty_cats_row, tag_sort_row, source_badges, extra_badges, scanlator_row, mark_dups])),
            section(
                "Categories",
                "Drag to reorder shelves, mark a default for new additions, or hide without deleting. Syncs via SyncYomi.",
                one(categories_card),
            ),
            section("Global update", "", many(vec![fetch_metadata, fetch_chapters, auto_update_row, forecast, smart_updates])),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 3: Reader
    // -------------------------------------------------------------------------
    fn page_reader(&mut self, _cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(_cx).prefs().clone();
        let paged_mode = !prefs.vertical_reader;
        let double = prefs.double_page;
        let layout_auto = prefs.reader_page_layout == "auto";
        let current_mode = (prefs.vertical_reader, prefs.right_to_left && !prefs.vertical_reader);

        let reading = row(
            "Reading mode",
            if paged_mode {
                "Showing paged mode options below. Press V in the reader to toggle vertical."
            } else {
                "Showing vertical/webtoon options below. Press V in the reader to toggle paged."
            },
            choice_group(
                [("mode-ltr", "Left to right", (false, false)), ("mode-rtl", "Right to left", (false, true)), ("mode-vertical", "Vertical", (true, false))]
                    .into_iter()
                    .map(|(id, lbl, val)| {
                        let store = self.store.clone();
                        choice_item(id, lbl, current_mode == val)
                            .on_click(move |_, _, cx| {
                                store.update(cx, |s, cx| {
                                    s.edit_prefs(cx, |p| {
                                        p.vertical_reader = val.0;
                                        if !val.0 {
                                            p.right_to_left = val.1;
                                        }
                                    })
                                })
                            })
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let auto_webtoon = self.toggle_row(
            "auto-webtoon-sw",
            "Auto Webtoon Mode",
            "Open long-strip and webtoon series vertically unless a custom layout is saved.",
            prefs.auto_webtoon,
            |p, v| p.auto_webtoon = v,
        );
        let page_layout = row(
            "Page layout",
            "Show one page, two side by side, or switch automatically on wide windows. Press D in the reader.",
            choice_group(
                [("layout-single", "Single", false, false), ("layout-double", "Double", false, true), ("layout-auto", "Auto", true, false)]
                    .into_iter()
                    .map(|(id, lbl, auto, val)| {
                        let active = if auto { layout_auto } else { !layout_auto && double == val };
                        let store = self.store.clone();
                        choice_item(id, lbl, active)
                            .on_click(move |_, _, cx| {
                                store.update(cx, |s, cx| s.edit_prefs(cx, |p| {
                                    if auto {
                                        p.reader_page_layout = "auto".into();
                                    } else {
                                        p.reader_page_layout.clear();
                                        p.double_page = val;
                                    }
                                }))
                            })
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let page_offset = self.toggle_row(
            "offset-sw",
            "Page offset",
            "Show the first page alone in double mode so spreads pair cleanly. Press O in the reader.",
            prefs.shift_pages,
            |p, v| p.shift_pages = v,
        );
        let invert_double_row = self.toggle_row(
            "inv-dbl-sw",
            "Invert double-page order",
            "Swap left and right pages in side-by-side spread mode.",
            prefs.reader_invert_double,
            |p, v| p.reader_invert_double = v,
        );
        let center_margin_row = row(
            "Double-page center margin",
            "Gutter spacing between side-by-side pages in spread mode.",
            choice_group(
                [(0u32, "Auto"), (8, "8px"), (16, "16px"), (24, "24px"), (32, "32px")]
                    .into_iter()
                    .map(|(v, lbl)| {
                        let store = self.store.clone();
                        choice_item(("cmargin", v as usize), lbl, prefs.reader_center_margin == v)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_center_margin = v)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let page_spacing = row(
            "Page spacing",
            "Space between pages in double or vertical mode. Press G in the reader to cycle.",
            choice_group(
                crate::reader::PAGE_GAPS
                    .into_iter()
                    .map(|(v, lbl)| {
                        let store = self.store.clone();
                        choice_item(("page-gap", v as usize), lbl, prefs.page_gap == v)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.page_gap = v)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let split_row = self.toggle_row(
            "split-sw",
            "Split wide spreads",
            "Split landscape double-page scans into two halves, respecting RTL/LTR.",
            prefs.reader_split_wide,
            |p, v| p.reader_split_wide = v,
        );
        let rotate_row = self.toggle_row(
            "rot-wide-sw",
            "Rotate wide pages",
            "Rotate landscape spreads 90° clockwise to fill narrow or portrait windows.",
            prefs.reader_rotate_wide,
            |p, v| p.reader_rotate_wide = v,
        );
        let crop_row = self.toggle_row(
            "crop-sw",
            "Crop white/black borders",
            "Automatically trim uniform outer margins around manga pages.",
            prefs.reader_crop_borders,
            |p, v| p.reader_crop_borders = v,
        );

        let reader_bg = row(
            "Background colour",
            "Canvas colour behind pages. Auto samples the edge colour of each page.",
            choice_group(
                crate::reader::READER_BGS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-bg", i), lbl, prefs.reader_bg == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_bg = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let reader_scale = row(
            "Image scaling",
            "How pages fit inside the window in paged mode.",
            choice_group(
                crate::reader::READER_SCALES
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-scale", i), lbl, prefs.reader_scale == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_scale = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let column_width = row(
            "Webtoon width",
            "Maximum page width in vertical scroll mode.",
            choice_group(
                crate::reader::COLUMN_WIDTHS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-col", i), lbl, prefs.reader_column_w == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_column_w = val)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let smart_scale_row = self.toggle_row(
            "smart-scale-sw",
            "Smart scale on wide screens",
            "Keep vertical manhwa columns balanced on ultrawide desktop monitors.",
            prefs.reader_smart_scale,
            |p, v| p.reader_smart_scale = v,
        );
        let side_pad_row = row(
            "Webtoon side padding",
            "Horizontal margin added around pages in vertical scroll mode.",
            choice_group(
                [0u32, 5, 10, 15, 20]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        choice_item(("spad", n as usize), format!("{n}%"), prefs.reader_side_padding == n)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_side_padding = n)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let split_tall = self.toggle_row(
            "split-tall-sw",
            "Split tall webtoon images",
            "Use smaller image tiles in vertical mode for smoother rendering.",
            prefs.split_tall,
            |p, v| p.split_tall = v,
        );
        let reader_brightness = row(
            "Brightness",
            "Dims bright pages while reading.",
            choice_group(
                crate::reader::BRIGHTNESS_LEVELS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-bright", i), lbl, prefs.reader_brightness == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_brightness = val)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let reader_tint = row(
            "Colour filter",
            "Warm eye-comfort overlay, grayscale, or inverted pages.",
            choice_group(
                crate::reader::READER_TINTS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-tint", i), lbl, prefs.reader_tint == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tint = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let warm_eff = if prefs.reader_warm_strength == 0 { 28 } else { prefs.reader_warm_strength };
        let warm_row = (prefs.reader_tint == "warm").then(|| {
            row(
                "Warm tint strength",
                "Intensity of the warm eye-comfort overlay.",
                choice_group(
                    [(18u32, "Light"), (28, "Soft"), (40, "Medium"), (52, "Strong")]
                        .into_iter()
                        .map(|(v, lbl)| {
                            let store = self.store.clone();
                            choice_item(("warm", v as usize), lbl, warm_eff == v)
                                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_warm_strength = v)))
                                .into_any_element()
                        })
                        .collect(),
                ),
            )
        });

        let tap_zones = row(
            "Tap zones",
            "How clicks turn pages. Kindle puts next on the right two-thirds; Off leaves only keys and scroll.",
            choice_group(
                crate::reader::TAP_ZONES
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-zones", i), lbl, prefs.reader_tap_zones == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_tap_zones = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let v_tap_row = row(
            "Vertical tap zones",
            "Optional click zones for scrolling up/down in vertical mode.",
            choice_group(
                [("", "Off"), ("standard", "Standard"), ("kindle", "Kindle")]
                    .into_iter()
                    .map(|(val, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("vtz-set-{lbl}")), lbl, prefs.reader_vertical_tap_zones == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_vertical_tap_zones = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let tap_inv_row = self.toggle_row("tinv-sw", "Invert tap zones", "Swap Prev and Next click directions in both modes.", prefs.reader_tap_invert, |p, v| p.reader_tap_invert = v);
        let tap_sml_row = self.toggle_row("tsml-sw", "Smaller tap zones", "Shrink outer turn/scroll edges and enlarge the center Menu area.", prefs.reader_tap_smaller, |p, v| p.reader_tap_smaller = v);
        let tap_overlay_row = self.toggle_row("tover-sw", "Show tap zones overlay", "Show subtle guides for active click zones in the reader.", prefs.reader_show_tap_zones, |p, v| p.reader_show_tap_zones = v);
        let zoom_start_row = row(
            "Zoom start position",
            "Where oversized paged scans align initially.",
            choice_group(
                [("", "Fit"), ("top", "Top"), ("center", "Center")]
                    .into_iter()
                    .map(|(val, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("zs-{lbl}")), lbl, prefs.reader_zoom_start == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_zoom_start = val.to_string())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let keep_zoom_row = self.toggle_row("kz-sw", "Keep zoom across pages", "Preserve your current zoom level when turning pages.", prefs.reader_keep_zoom, |p, v| p.reader_keep_zoom = v);
        let zoom_in_lock_row = self.toggle_row("zin-sw", "Disable zoom in", "Prevent zooming pages above 100%.", prefs.reader_disable_zoom_in, |p, v| p.reader_disable_zoom_in = v);
        let zoom_out_lock_row = self.toggle_row("zout-sw", "Disable zoom out", "Prevent shrinking pages below 100%.", prefs.reader_disable_zoom_out, |p, v| p.reader_disable_zoom_out = v);
        let auto_scroll = row(
            "Auto-scroll speed",
            "Press A in vertical mode to start or pause hands-free scrolling.",
            choice_group(
                crate::reader::AUTO_SCROLL_SPEEDS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (val, lbl))| {
                        let store = self.store.clone();
                        choice_item(("reader-speed", i), lbl, prefs.auto_scroll_speed == val)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_scroll_speed = val)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let vzoom_row = self.toggle_row("vz-sw", "Disable vertical zoom", "Ignore accidental zoom keys while scrolling vertically.", prefs.reader_disable_vertical_zoom, |p, v| p.reader_disable_vertical_zoom = v);

        let preload_eff = if prefs.reader_preload == 0 { 3 } else { prefs.reader_preload };
        let preload_row = row(
            "Preload pages ahead",
            "Number of upcoming pages fetched in the background while reading.",
            choice_group(
                [2u32, 3, 5, 8]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        choice_item(("pl", n as usize), n.to_string(), preload_eff == n)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_preload = n)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let aggressive = self.toggle_row("agg-pages-sw", "Aggressively load pages", "Cache the rest of the chapter after nearby pages load.", prefs.aggressive_pages, |p, v| p.aggressive_pages = v);
        let mark_eff = if prefs.reader_mark_read_pct == 0 { 100 } else { prefs.reader_mark_read_pct };
        let mark_pct_row = row(
            "Mark chapter read at",
            "Automatically mark a chapter read once you reach this percentage.",
            choice_group(
                [75u32, 90, 100]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        choice_item(("mpct", n as usize), format!("{n}%"), mark_eff == n)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_mark_read_pct = if n == 100 { 0 } else { n })))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let skip_row = row(
            "Skip chapters",
            "Automatically jump over read or filtered chapters when advancing.",
            div()
                .flex()
                .flex_wrap()
                .gap(u(6.))
                .child(ui::filter_chip_compact("sk-read", "Skip read", prefs.reader_skip_read).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_skip_read = !p.reader_skip_read))
                }))
                .child(ui::filter_chip_compact("sk-filt", "Skip filtered", prefs.reader_skip_filtered).on_click({
                    let store = self.store.clone();
                    move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.reader_skip_filtered = !p.reader_skip_filtered))
                })),
        );
        let skip_dups = self.toggle_row("reader_skip_duplicates", "Skip duplicate chapters", "Follow one scanlator per chapter number when moving through the series.", prefs.reader_skip_duplicates, |p, v| p.reader_skip_duplicates = v);
        let preserve_pos = self.toggle_row("preserve-pos-sw", "Preserve position on read", "Keep saved page progress when reopening chapters already marked read.", prefs.preserve_position_on_read, |p, v| p.preserve_position_on_read = v);
        let always_tr_row = self.toggle_row("alw-tr-sw", "Always show chapter transition", "Show chapter transition cards with adjacent page previews.", prefs.reader_always_transition, |p, v| p.reader_always_transition = v);
        let force_hseek_row = self.toggle_row("hseek-sw", "Force horizontal seekbar", "Keep the page scrubber horizontal along the bottom in vertical mode.", prefs.reader_force_horizontal_seekbar, |p, v| p.reader_force_horizontal_seekbar = v);
        let hidden_btns = prefs.reader_hidden_buttons.clone();
        let bottom_btns_row = row(
            "Reader bottom buttons",
            "Toggle which optional controls appear in the reader toolbar.",
            div()
                .flex()
                .flex_wrap()
                .gap(u(6.))
                .children([("bookmark", "Bookmark"), ("auto_scroll", "Auto-scroll"), ("zoom", "Zoom"), ("ocr", "OCR")].into_iter().map(|(k, lbl)| {
                    let shown = !hidden_btns.iter().any(|b| b == k);
                    let store = self.store.clone();
                    ui::filter_chip_compact(SharedString::from(format!("rbtn-{k}")), lbl, shown).on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| s.edit_prefs(cx, |p| {
                            if let Some(pos) = p.reader_hidden_buttons.iter().position(|b| b == k) {
                                p.reader_hidden_buttons.remove(pos);
                            } else {
                                p.reader_hidden_buttons.push(k.into());
                            }
                        }));
                    })
                })),
        );
        let reader_hud = self.toggle_row("hud-sw", "Page indicator HUD", "Show a minimal page number and progress pill while reading. Press H to toggle.", prefs.reader_hud, |p, v| p.reader_hud = v);
        let fullscreen = self.toggle_row("full-sw", "Fullscreen reader", "Enter fullscreen when opening a chapter and exit when closing. Press F to toggle.", prefs.reader_fullscreen, |p, v| p.reader_fullscreen = v);
        let ocr_lang_row = row(
            "OCR language (Windows Media OCR)",
            "Language pack used when pressing T / OCR in the reader for Japanese, Korean, or Chinese raws.",
            choice_group(
                [("", "Auto"), ("ja", "Japanese"), ("ko", "Korean"), ("zh-Hans", "Chinese (S)"), ("zh-Hant", "Chinese (T)"), ("en-US", "English")]
                    .into_iter()
                    .map(|(k, lbl)| {
                        let store = self.store.clone();
                        choice_item(SharedString::from(format!("ocr-lang-{k}")), lbl, prefs.ocr_lang == k)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.ocr_lang = k.into())))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );

        let layout_rows: Vec<gpui::Div> = [
            Some(reading),
            Some(auto_webtoon),
            paged_mode.then_some(page_layout),
            (paged_mode && (double || layout_auto)).then_some(page_offset),
            (paged_mode && (double || layout_auto)).then_some(invert_double_row),
            (paged_mode && (double || layout_auto)).then_some(center_margin_row),
            Some(page_spacing),
            Some(split_row),
            Some(rotate_row),
            Some(crop_row),
        ]
        .into_iter()
        .flatten()
        .collect();

        let display_rows: Vec<gpui::Div> = [
            Some(reader_bg),
            paged_mode.then_some(reader_scale),
            (!paged_mode).then_some(column_width),
            (!paged_mode).then_some(smart_scale_row),
            (!paged_mode).then_some(side_pad_row),
            (!paged_mode).then_some(split_tall),
            Some(reader_brightness),
            Some(reader_tint),
            warm_row,
        ]
        .into_iter()
        .flatten()
        .collect();

        let nav_rows: Vec<gpui::Div> = [
            Some(tap_zones),
            Some(v_tap_row),
            Some(tap_inv_row),
            Some(tap_sml_row),
            Some(tap_overlay_row),
            paged_mode.then_some(zoom_start_row),
            Some(keep_zoom_row),
            Some(zoom_in_lock_row),
            Some(zoom_out_lock_row),
            (!paged_mode).then_some(auto_scroll),
            (!paged_mode).then_some(vzoom_row),
        ]
        .into_iter()
        .flatten()
        .collect();

        let behavior_rows = vec![
            preload_row,
            aggressive,
            mark_pct_row,
            skip_row,
            skip_dups,
            preserve_pos,
            always_tr_row,
            force_hseek_row,
            bottom_btns_row,
            reader_hud,
            fullscreen,
            ocr_lang_row,
        ];

        vec![
            section("Reading mode & layout", "", many(layout_rows)),
            section("Display & colour", "", many(display_rows)),
            section("Navigation & zoom", "", many(nav_rows)),
            section("Behaviour, toolbar & OCR", "", many(behavior_rows)),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 4: Downloads
    // -------------------------------------------------------------------------
    fn page_downloads(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let folder = crate::downloads::dir().map(|d| d.display().to_string()).unwrap_or_default();
        let custom = !prefs.download_dir.is_empty();
        let format = prefs.download_format;
        let dl_conc = if prefs.download_concurrency == 0 { 2 } else { prefs.download_concurrency };
        let dl_page_conc = if prefs.download_page_concurrency == 0 { 2 } else { prefs.download_page_concurrency };

        let downloads = self.toggle_row(
            "auto-download-sw",
            "Download new chapters",
            "Automatically save newly detected library chapters for offline reading.",
            prefs.auto_download,
            |p, v| p.auto_download = v,
        );
        let ahead = row(
            "Auto download while reading",
            "Keep upcoming chapters cached offline as you read. Disabled in Incognito.",
            choice_group(
                [0u32, 1, 3, 5]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        let lbl = if n == 0 { "Off".to_owned() } else { n.to_string() };
                        choice_item(("ahead", n as usize), lbl, prefs.download_ahead == n)
                            .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_ahead = n)))
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let location = row(
            "Downloads folder",
            format!("{folder}. Chapters already downloaded stay where they are."),
            div()
                .flex()
                .gap(u(6.))
                .child(ui::action_button_compact("folder-open", "Open", ButtonTone::Secondary).on_click(|_, _, _| {
                    if let Some(d) = crate::downloads::dir() {
                        crate::open_folder(&d);
                    }
                }))
                .child(ui::action_button_compact("folder-change", "Change", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.pick_downloads(cx))))
                .children(custom.then(|| {
                    let store = self.store.clone();
                    ui::action_button_compact("folder-reset", "Default", ButtonTone::Secondary).on_click(move |_, _, cx| set_downloads(&store, cx, |p| p.download_dir.clear()))
                })),
        );
        let kind = row(
            "Download format",
            "Pages keeps a folder of images (Mihon layout). CBZ packs one archive per chapter.",
            choice_group(vec![
                choice_item("format-pages", "Pages", format == crate::downloads::Format::Pages)
                    .on_click({ let s = self.store.clone(); move |_, _, cx| set_downloads(&s, cx, |p| p.download_format = crate::downloads::Format::Pages) })
                    .into_any_element(),
                choice_item("format-cbz", "CBZ", format == crate::downloads::Format::Cbz)
                    .on_click({ let s = self.store.clone(); move |_, _, cx| set_downloads(&s, cx, |p| p.download_format = crate::downloads::Format::Cbz) })
                    .into_any_element(),
            ]),
        );
        let cbz_pw_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(label("CBZ archive password", "Optional AES-256 password for newly downloaded and opened CBZ files (stored encrypted with DPAPI)."))
            .child(div().flex_none().w(u(260.)).max_w_full().child(self.cbz_pw_input.clone()));

        let concurrency_row = row(
            "Parallel chapter downloads",
            "How many chapters download simultaneously.",
            choice_group(
                [1u32, 2, 3, 4]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        choice_item(("dl-conc", n as usize), n.to_string(), dl_conc == n)
                            .on_click(move |_, _, cx| {
                                crate::downloads::set_concurrency(n);
                                store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_concurrency = n));
                            })
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let page_conc_row = row(
            "Concurrent page downloads",
            "How many pages inside each chapter download at once.",
            choice_group(
                [1u32, 2, 3]
                    .into_iter()
                    .map(|n| {
                        let store = self.store.clone();
                        choice_item(("dl-pconc", n as usize), n.to_string(), dl_page_conc == n)
                            .on_click(move |_, _, cx| {
                                crate::downloads::set_page_concurrency(n);
                                store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_page_concurrency = n));
                            })
                            .into_any_element()
                    })
                    .collect(),
            ),
        );
        let skip_retry_row = row(
            "Skip queue on retry",
            "Move retried failed downloads straight to the front of the waiting queue.",
            div().child(ui::toggle_switch("dl-skip-retry-sw", prefs.download_skip_queue_retry, None).on_click({
                let store = self.store.clone();
                let next = !prefs.download_skip_queue_retry;
                move |_, _, cx| {
                    crate::downloads::set_skip_queue_retry(next);
                    store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_skip_queue_retry = next));
                }
            })),
        );
        let group_src_row = row(
            "Group queue by source",
            "Show download queue entries grouped under uppercase source headers.",
            div().child(ui::toggle_switch("dl-group-src-sw", prefs.download_group_by_source, None).on_click({
                let store = self.store.clone();
                let next = !prefs.download_group_by_source;
                move |_, _, cx| {
                    crate::downloads::get(cx).update(cx, |d, cx| d.set_group_by_source(next, cx));
                    store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.download_group_by_source = next));
                }
            })),
        );

        let auto_delete_row = self.toggle_row("adel-sw", "Auto-delete read chapters", "Remove downloaded files automatically after you finish reading them.", prefs.auto_delete_read, |p, v| p.auto_delete_read = v);
        let del_manual_row = self.toggle_row("adel-man-sw", "Delete after manual mark read", "Remove downloaded chapters when you mark them read from a list.", prefs.auto_delete_on_manual_mark, |p, v| p.auto_delete_on_manual_mark = v);
        let auto_delete_keep_row = self.toggle_row("adel-keep-sw", "Keep bookmarked chapters", "Skip auto-deletion when a chapter is bookmarked.", prefs.auto_delete_keep_bookmarked, |p, v| p.auto_delete_keep_bookmarked = v);
        let auto_del_remove_row = self.toggle_row("adel-rm-sw", "Auto-delete on library removal", "Delete downloads after a library removal commits past Undo.", prefs.auto_delete_on_remove, |p, v| p.auto_delete_on_remove = v);
        let all_cats = self.store.read(cx).categories();
        let excl_cats = prefs.auto_delete_excluded_cats.clone();
        let excluded_cats_row = (!all_cats.is_empty()).then(|| {
            row(
                "Exclude categories from auto-delete",
                "Downloads in these categories are kept even after chapters are marked read.",
                div().flex().flex_wrap().gap(u(6.)).children(all_cats.into_iter().map(|c| {
                    let on = excl_cats.contains(&c.id);
                    let id = c.id;
                    let store = self.store.clone();
                    ui::filter_chip_compact(SharedString::from(format!("adel-cat-{id}")), c.name, on).on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| s.edit_prefs(cx, |p| {
                            if let Some(pos) = p.auto_delete_excluded_cats.iter().position(|x| *x == id) {
                                p.auto_delete_excluded_cats.remove(pos);
                            } else {
                                p.auto_delete_excluded_cats.push(id);
                            }
                        }));
                    })
                })),
            )
        });
        let badge = self.toggle_row("badge-sw", "Download badge", "Show how many chapters are downloaded on each Library cover.", prefs.download_badge, |p, v| p.download_badge = v);

        let mut cleanup_rows = vec![auto_delete_row, del_manual_row, auto_delete_keep_row, auto_del_remove_row];
        if let Some(ex) = excluded_cats_row {
            cleanup_rows.push(ex);
        }
        cleanup_rows.push(badge);

        vec![
            section("Automatic downloads", "", many(vec![downloads, ahead])),
            section("Location & format", "", many(vec![location, kind, cbz_pw_row])),
            section("Queue & concurrency", "", many(vec![concurrency_row, page_conc_row, skip_retry_row, group_src_row])),
            section("Auto-delete & badges", "", many(cleanup_rows)),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 5: Tracking
    // -------------------------------------------------------------------------
    fn page_tracking(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let trackers: Vec<AnyElement> = crate::track::TRACKERS
            .into_iter()
            .filter(|t| crate::track::configured(*t))
            .map(|tracker| {
                let user = self.store.read(cx).login(tracker).map(|l| l.user.clone());
                let waiting = self.signing_in == Some(tracker);
                let (note, dot) = match &user {
                    Some(name) => (format!("Signed in as {name}"), OK),
                    None if waiting && (crate::track::uses_password(tracker) || crate::track::uses_token(tracker)) => ("Signing in…".into(), BUSY),
                    None if waiting => ("Waiting for the browser…".into(), BUSY),
                    None => ("Not signed in".to_string(), theme::faint()),
                };
                let (plain, colour) = crate::track::icons(tracker);
                let logo = match &user {
                    Some(_) => img(colour).flex_none().size(u(34.)).rounded(u(8.)).into_any_element(),
                    None if plain.ends_with(".svg") => tile(plain, 22.).into_any_element(),
                    None => img(plain).flex_none().size(u(34.)).rounded(u(8.)).into_any_element(),
                };
                let button = match user {
                    Some(_) => ui::action_button_compact(("tracker-out", tracker as usize), "Sign out", ButtonTone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                        let old = this.store.read(cx).login(tracker).cloned();
                        this.store.update(cx, |s, cx| s.set_login(tracker, None, cx));
                        if let Some(login) = old {
                            std::thread::spawn(move || crate::track::revoke(tracker, &login));
                        }
                    })),
                    None => ui::action_button_compact(("tracker-in", tracker as usize), "Sign in", ButtonTone::Primary).on_click(cx.listener(move |this, _, window, cx| {
                        if crate::track::uses_password(tracker) {
                            this.login_open = Some(tracker);
                            this.track_note.clear();
                            let hint = if tracker == crate::track::KITSU { "Email" } else { "Username" };
                            this.login_user.update(cx, |i, cx| {
                                i.placeholder = hint.into();
                                i.focus(window, cx)
                            });
                            this.login_pass.update(cx, |i, _| i.placeholder = "Password".into());
                            cx.notify();
                        } else if crate::track::uses_token(tracker) {
                            this.login_open = Some(tracker);
                            this.track_note.clear();
                            this.login_pass.update(cx, |i, cx| {
                                i.placeholder = "Access / Bearer token".into();
                                i.focus(window, cx)
                            });
                            cx.notify();
                        } else {
                            this.sign_in(tracker, cx)
                        }
                    })),
                };
                let form = (self.login_open == Some(tracker) && user.is_none()).then(|| {
                    let is_token = crate::track::uses_token(tracker);
                    let help = crate::track::token_help(tracker);
                    div()
                        .pb(u(12.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(8.))
                        .when(!is_token, |d| d.child(div().flex_1().min_w(u(160.)).child(self.login_user.clone())))
                        .child(div().flex_1().min_w(u(220.)).child(self.login_pass.clone()))
                        .when_some(help, |d, (url, lbl)| {
                            d.child(ui::action_button_compact(("tracker-help", tracker as usize), lbl, ButtonTone::Secondary).on_click(move |_, _, cx| cx.open_url(url)))
                        })
                        .child(ui::action_button_compact("tracker-submit", "Sign in", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.password_sign_in(cx))))
                        .child(ui::action_button_compact("tracker-cancel", "Cancel", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                            this.login_open = None;
                            cx.notify();
                        })))
                });
                div()
                    .w_full()
                    .child(
                        div()
                            .py(u(12.))
                            .flex()
                            .items_center()
                            .gap(u(12.))
                            .child(logo)
                            .child(label(crate::track::name(tracker), ""))
                            .child(status(note, dot))
                            .child(button),
                    )
                    .children(form)
                    .into_any_element()
            })
            .collect();

        let tracking = div()
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(card(trackers))
            .when(!self.track_note.is_empty(), |d| d.child(note_line(&self.track_note)));

        let auto_link = self.toggle_row("alink-sw", "Auto-link tracker on add", "Open the tracking picker automatically when adding a new series to your library.", prefs.auto_link_tracker, |p, v| p.auto_link_tracker = v);
        let track_mark = self.toggle_row("tmark-sw", "Update tracker when marked read", "Push chapter progress to linked trackers when marking chapters read manually.", prefs.track_on_mark_read, |p, v| p.track_on_mark_read = v);
        let track_sync = self.toggle_row("ttwo-sw", "Two-way tracker sync", "Sync ahead progress from linked trackers into local read marks when refreshing.", prefs.track_two_way_sync, |p, v| p.track_two_way_sync = v);

        let sh_kind = crate::selfhosted::ServerKind::from_key(&prefs.self_hosted_kind);
        let selfhosted_card = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label("Self-hosted server (connection test preview)", "Preview connectivity test for Komga, Kavita, or Suwayomi-Server (credentials encrypted with Windows DPAPI). Full browsing and progress sync are not built yet."))
            .child(
                choice_group(
                    [crate::selfhosted::ServerKind::Komga, crate::selfhosted::ServerKind::Kavita, crate::selfhosted::ServerKind::Suwayomi]
                        .into_iter()
                        .map(|k| {
                            let store = self.store.clone();
                            choice_item(SharedString::from(format!("sh-kind-{}", k.key())), k.label(), sh_kind == k)
                                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.self_hosted_kind = k.key().into())))
                                .into_any_element()
                        })
                        .collect(),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().w(u(260.)).child(self.sh_url_input.clone()))
                    .child(div().w(u(185.)).child(self.sh_user_input.clone()))
                    .child(div().w(u(210.)).child(self.sh_key_input.clone()))
                    .child(ui::action_button("sh-test", "Test connection", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                        let p = this.store.read(cx).prefs().clone();
                        let kind = crate::selfhosted::ServerKind::from_key(&p.self_hosted_kind);
                        this.sh_note = "Testing…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = cx.background_executor().spawn(async move {
                                crate::selfhosted::test_connection(kind, &p.self_hosted_url, &p.self_hosted_user, &p.self_hosted_key)
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.sh_note = res.unwrap_or_else(|e| e);
                                cx.notify();
                            });
                        }).detach();
                    }))),
            )
            .when(insecure_http_url(&self.sh_url_input.read(cx).text), |d| {
                d.child(self.insecure_http_banner(
                    "sh-allow-http",
                    "Warning: plain http:// sends credentials unencrypted outside localhost (blocked until opted in).",
                    prefs.allow_insecure_http,
                    cx,
                ))
            })
            .when(!self.sh_note.is_empty(), |d| d.child(note_line(&self.sh_note)));

        let mangadex_auth = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(8.))
            .child(label("MangaDex auto-renew auth", "Optional personal OAuth refresh token auto-renewed at launch and before expiry (encrypted with DPAPI)."))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().flex_1().min_w(u(260.)).child(self.md_rt_input.clone()))
                    .child(ui::action_button_compact("md-renew-btn", "Renew now", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        let Some(_md_guard) = crate::track::try_begin_mangadex_renew(crate::store::now_ms(), false) else {
                            this.md_note = "A MangaDex token renewal is already running.".into();
                            cx.notify();
                            return;
                        };
                        let rt = this.store.read(cx).prefs().mangadex_refresh_token.clone();
                        let rt_sent = rt.clone();
                        this.md_note = "Renewing…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let _guard = _md_guard;
                            let res = cx.background_executor().spawn(async move { crate::track::refresh_mangadex_auth(&rt) }).await;
                            let _ = this.update(cx, |this, cx| {
                                match res {
                                    Ok((access, new_rt, expires_at)) => {
                                        if this.store.read(cx).prefs().mangadex_refresh_token != rt_sent {
                                            this.md_note = "Refresh token changed while renewing; ignored stale response.".into();
                                        } else {
                                            this.store.update(cx, |s, cx| {
                                                s.edit_prefs(cx, |p| {
                                                    p.mangadex_refresh_token = new_rt.clone();
                                                    p.mangadex_access_token = access;
                                                    p.mangadex_token_expires_at = expires_at;
                                                })
                                            });
                                            if !this.md_rt_input.read(cx).is_composing() {
                                                this.last_md_rt = new_rt.clone();
                                                this.md_rt_input.update(cx, |i, cx| i.set_text(new_rt, cx));
                                            }
                                            cx.emit(SettingsEvent::ApplyNetwork);
                                            let mins = ((expires_at - crate::store::now_ms()).max(0)) / 60_000;
                                            this.md_note = format!("MangaDex token renewed (expires in ~{mins}m).");
                                        }
                                    }
                                    Err(e) => this.md_note = e,
                                }
                                cx.notify();
                            });
                        }).detach();
                    }))),
            )
            .when(!self.md_note.is_empty(), |d| d.child(note_line(&self.md_note)));

        vec![
            section("Tracking services", format!("Link a series from its page under Tracking. Chapters read in {} sync automatically.", ui::APP_NAME), tracking),
            section("Sync behaviour", "", many(vec![auto_link, track_mark, track_sync])),
            section("Enhanced self-hosted tracking (preview)", "Connection test preview only — full Komga, Kavita, and Suwayomi-Server clients are not implemented yet.", one(selfhosted_card)),
            section("Source accounts", "", one(mangadex_auth)),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 6: Connections
    // -------------------------------------------------------------------------
    fn page_connections(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let discord_row = self.toggle_row(
            "discord-rpc-sw",
            "Discord Rich Presence",
            "Show what you're reading via local Discord IPC (no user token required).",
            prefs.discord_rpc,
            |p, v| {
                p.discord_rpc = v;
                if !v {
                    crate::discord::clear();
                }
            },
        );
        let discord_id_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(label("Discord Application ID", "Optional Discord developer app ID used for local Rich Presence handshakes."))
            .child(div().flex_none().w(u(320.)).max_w_full().child(self.discord_id_input.clone()));

        let data = self.store.read(cx);
        let (sync_label, sync_dot) = match &data.sync_status {
            SyncStatus::Idle if data.sync_config().key.is_empty() => ("Not set up".to_string(), theme::faint()),
            SyncStatus::Idle => ("Not synced yet".into(), theme::faint()),
            SyncStatus::Syncing => ("Syncing…".into(), BUSY),
            SyncStatus::Done(at) => (format!("Synced {}", crate::store::ago(*at, crate::store::now_ms())), OK),
            SyncStatus::Failed(e) => (e.clone(), theme::accent()),
        };
        let hidden = self.sync_key.read(cx).secret;
        let eye = div()
            .id("sync-key-eye")
            .flex_none()
            .size(u(34.))
            .rounded(u(8.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::hover())))
            .child(gpui::svg().path(if hidden { "icons/eye.svg" } else { "icons/eye-off.svg" }).size(u(16.)).text_color(rgb(theme::muted())))
            .on_click(cx.listener(|this, _, _, cx| {
                this.sync_key.update(cx, |i, cx| {
                    i.set_secret(!i.secret);
                    cx.notify();
                })
            }));
        let named = |name: &'static str| div().flex_1().min_w(u(180.)).flex().flex_col().gap(u(6.)).child(div().text_size(u(13.)).font_weight(FontWeight::MEDIUM).child(name));
        let sync = div()
            .w_full()
            .py(u(16.))
            .flex()
            .flex_col()
            .gap(u(14.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(12.))
                    .child(tile("icons/refresh.svg", 18.))
                    .child(label("SyncYomi", "Syncs library, categories and reading progress across devices."))
                    .child(status(sync_label, sync_dot)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap(u(10.))
                    .child(named("Server URL").child(self.sync_host.clone()))
                    .child(named("API key").child(div().flex().items_center().gap(u(6.)).child(div().flex_1().min_w_0().child(self.sync_key.clone())).child(eye)))
                    .child(ui::action_button("sync-now", "Sync now", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.sync_now(cx))))
                    .child(
                        ui::action_button(
                            "sync-qr-btn",
                            if self.qr_open { "Hide QR" } else { "QR pair" },
                            if self.qr_open { ButtonTone::AccentText } else { ButtonTone::Secondary },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.qr_open = !this.qr_open;
                            if this.qr_open {
                                let host = this.sync_host.read(cx).text.trim().to_owned();
                                let key = this.sync_key.read(cx).text.trim().to_owned();
                                if !host.is_empty() && !key.is_empty() {
                                    this.store.update(cx, |s, cx| {
                                        let _ = s.ensure_sync_device_id(cx);
                                    });
                                }
                            } else {
                                this.qr_copied = None;
                            }
                            cx.notify();
                        })),
                    ),
            )
            .when(self.qr_open, |d| {
                let pair_cfg = crate::qr::PairingConfig {
                    host: self.sync_host.read(cx).text.trim().to_owned(),
                    key: self.sync_key.read(cx).text.trim().to_owned(),
                    device_id: self.store.read(cx).sync_config().device_id.clone(),
                };
                let encoded = crate::qr::format_pairing_uri(&pair_cfg)
                    .and_then(|uri| Ok((uri, crate::qr::format_pairing_json(&pair_cfg)?)));
                let qr_body = match encoded {
                    Ok((uri, json_payload)) => {
                        let copy_uri = uri.clone();
                        let qr_view = match crate::qr::encode(&uri) {
                            Ok(mat) => {
                                let cell = 4.0f32;
                                let quiet = 4.0 * cell;
                                let side = mat.size as f32 * cell;
                                let rows = (0..mat.size).map(|y| {
                                    div().flex().children((0..mat.size).map(|x| {
                                        div().size(gpui::px(cell)).bg(rgb(if mat.get(x, y) { 0x000000 } else { 0xFFFFFF }))
                                    }))
                                });
                                div()
                                    .p(gpui::px(quiet))
                                    .rounded(u(8.))
                                    .bg(rgb(0xFFFFFF))
                                    .w(gpui::px(side + 2.0 * quiet))
                                    .flex()
                                    .flex_col()
                                    .children(rows)
                                    .into_any_element()
                            }
                            Err(e) => note_line(&e).into_any_element(),
                        };
                        let json_lbl = if self.qr_copied == Some("json") { "Copied!" } else { "Copy pairing JSON" };
                        let uri_lbl = if self.qr_copied == Some("uri") { "Copied!" } else { "Copy URI" };
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(u(14.))
                            .child(qr_view)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(u(200.))
                                    .flex()
                                    .flex_col()
                                    .gap(u(8.))
                                    .child(div().text_size(u(13.)).font_weight(FontWeight::MEDIUM).child("Pair another device"))
                                    .child(div().text_size(u(12.)).text_color(rgb(theme::muted())).child("Scan this syncyomi:// QR code or copy the pairing payload into your other device."))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap(u(6.))
                                            .child(
                                                ui::action_button_compact("sync-qr-copy", json_lbl, ButtonTone::Secondary)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.copy_qr_pairing(json_payload.clone(), "json", "Copied pairing JSON.", cx);
                                                    })),
                                            )
                                            .child(
                                                ui::action_button_compact("sync-qr-copy-uri", uri_lbl, ButtonTone::Secondary)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.copy_qr_pairing(copy_uri.clone(), "uri", "Copied syncyomi:// pairing URI.", cx);
                                                    })),
                                            ),
                                    ),
                            )
                            .into_any_element()
                    }
                    Err(e) => note_line(&e).into_any_element(),
                };
                d.child(
                    div()
                        .p(u(12.))
                        .rounded(u(10.))
                        .bg(rgb(theme::bg()))
                        .border_1()
                        .border_color(rgb(theme::rule()))
                        .flex()
                        .flex_col()
                        .gap(u(10.))
                        .child(qr_body)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(u(8.))
                                .child(div().flex_1().min_w(u(220.)).child(self.qr_import_input.clone()))
                                .child(
                                    ui::action_button_compact("sync-qr-import", "Import pairing", ButtonTone::Secondary)
                                        .on_click(cx.listener(|this, _, _, cx| this.import_sync_pairing(cx))),
                                ),
                        )
                        .when(!self.qr_note.is_empty(), |d| d.child(note_line(&self.qr_note))),
                )
            })
            .when(insecure_http_url(&self.sync_host.read(cx).text), |d| {
                let allowed = self.store.read(cx).prefs().allow_insecure_http;
                d.child(self.insecure_http_banner(
                    "sync-allow-http",
                    "Warning: plain http:// sends your X-API-Token unencrypted outside localhost (blocked until opted in).",
                    allowed,
                    cx,
                ))
            });

        vec![
            section("Discord Rich Presence", "", many(vec![discord_row, discord_id_row])),
            section("Cross-device sync", "Self-hosted SyncYomi server compatible with Mihon / Komikku.", one(sync)),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 7: Browse
    // -------------------------------------------------------------------------
    fn page_browse(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let local_path = self.store.read(cx).local_dir();
        let local_custom = !prefs.local_dir.is_empty();
        let local_source_row = row(
            "Local source folder",
            format!("{}. Place series subfolders with .cbz/.zip files, image folders, ComicInfo.xml or custom covers.", local_path.display()),
            div()
                .flex()
                .gap(u(6.))
                .child(ui::action_button_compact("local-open", "Open", ButtonTone::Secondary).on_click(move |_, _, _| crate::open_folder(&local_path)))
                .child(ui::action_button_compact("local-change", "Change", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.pick_local_dir(cx))))
                .children(local_custom.then(|| {
                    let store = self.store.clone();
                    ui::action_button_compact("local-reset", "Default", ButtonTone::Secondary).on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.local_dir.clear())))
                })),
        );

        let chosen = prefs.host_heap_mb.map(|m| m.max(crate::host::MIN_HEAP_MB));
        let auto = crate::host::auto_heap_mb();
        let effective = chosen.unwrap_or(auto);
        let restart = crate::host::LAUNCH_HEAP_MB.get().is_some_and(|m| *m != effective);
        let heap_chips: Vec<AnyElement> = std::iter::once((format!("Auto · {auto} MB"), None))
            .chain(crate::host::HEAP_CHOICES_MB.map(|mb| (format!("{mb} MB"), Some(mb))))
            .enumerate()
            .map(|(i, (lbl, val))| {
                let store = self.store.clone();
                choice_item(("heap", i), lbl, chosen == val)
                    .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.host_heap_mb = val)))
                    .into_any_element()
            })
            .collect();
        let heap = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(
                label("Extension memory", "Maximum JVM heap allocated to installed extensions.")
                    .min_w(u(220.))
                    .when(restart, |d| d.child(note_line(&format!("Restart {} to apply.", ui::APP_NAME)))),
            )
            .child(choice_group(heap_chips));

        let trusted = prefs.trusted_extensions.clone();
        let trusted_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(u(10.))
                    .child(label("Trusted unknown extensions", "Sideloaded extension packages you explicitly allowed to run."))
                    .child(ui::action_button_compact("open-ext-btn", "Manage Extensions", ButtonTone::Secondary).on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::OpenExtensions)))),
            )
            .when(trusted.is_empty(), |d| {
                d.child(div().text_size(u(12.5)).text_color(rgb(theme::faint())).child("No sideloaded extensions trusted."))
            })
            .when(!trusted.is_empty(), |d| {
                d.child(div().flex().flex_col().gap(u(6.)).children(trusted.into_iter().enumerate().map(|(i, pkg)| {
                    let armed = self.revoke_armed.as_deref() == Some(pkg.as_str());
                    let pkg_arm = pkg.clone();
                    let pkg_rev = pkg.clone();
                    div()
                        .w_full()
                        .py(u(6.))
                        .px(u(10.))
                        .rounded(u(8.))
                        .bg(rgb(theme::bg()))
                        .border_1()
                        .border_color(rgb(theme::rule()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(u(10.))
                        .child(div().min_w_0().truncate().font_family(fonts::mono()).text_size(u(12.)).text_color(rgb(theme::body())).child(pkg))
                        .child(
                            ui::action_button_compact(
                                ("set-revoke-ext", i),
                                if armed { "Confirm revoke?" } else { "Revoke" },
                                if armed { ButtonTone::Danger } else { ButtonTone::Secondary },
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !armed {
                                    this.revoke_armed = Some(pkg_arm.clone());
                                    return cx.notify();
                                }
                                this.revoke_armed = None;
                                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.trusted_extensions.retain(|x| x != &pkg_rev)));
                                cx.notify();
                            })),
                        )
                })))
            });

        let nsfw = prefs.nsfw;
        let nsfw_toggle = |id: &'static str, title: &'static str, note: &'static str, on: bool, locked: bool, nested: bool, flip: fn(&mut crate::store::Nsfw), store: Entity<Store>| {
            let row = checkbox(id, title, note, on, locked, nested);
            if locked { row } else { row.on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| flip(&mut p.nsfw)))) }
        };
        type NsfwPart = (&'static str, &'static str, &'static str, crate::store::Area, fn(&mut crate::store::Nsfw));
        let parts: [NsfwPart; 6] = [
            ("nsfw-library", "Library", "", crate::store::Area::Library, |n| n.library = !n.library),
            ("nsfw-updates", "Updates", "", crate::store::Area::Updates, |n| n.updates = !n.updates),
            ("nsfw-history", "History", "and Continue reading", crate::store::Area::History, |n| n.history = !n.history),
            ("nsfw-downloaded", "Downloaded", "", crate::store::Area::Downloaded, |n| n.downloaded = !n.downloaded),
            ("nsfw-sources", "Sources", "sidebar, Browse, search and palette", crate::store::Area::Sources, |n| n.sources = !n.sources),
            ("nsfw-extensions", "Installed extensions", "", crate::store::Area::Extensions, |n| n.extensions = !n.extensions),
        ];
        let any_nsfw_on = nsfw.all || nsfw.library || nsfw.updates || nsfw.history || nsfw.downloaded || nsfw.sources || nsfw.extensions;
        let nsfw_rows = div()
            .w_full()
            .py(u(10.))
            .flex()
            .flex_col()
            .child(nsfw_toggle("nsfw-all", "Hide all NSFW", "Everything from sources flagged 18+ by extension repos across every place below.", nsfw.all, false, false, |n| n.all = !n.all, self.store.clone()))
            .child(
                div()
                    .ml(u(9.))
                    .mb(u(6.))
                    .pl(u(20.))
                    .border_l_1()
                    .border_color(rgb(theme::rule()))
                    .flex()
                    .flex_col()
                    .children(parts.map(|(id, title, note, area, flip)| nsfw_toggle(id, title, note, nsfw.get(area), nsfw.all, true, flip, self.store.clone()))),
            )
            .child(
                div().mt(u(4.)).pt(u(10.)).border_t_1().border_color(rgb(theme::rule())).child(nsfw_toggle(
                    "nsfw-mixed",
                    "Include mixed sources",
                    if any_nsfw_on {
                        "Extensions offering 18+ sources alongside regular ones (like MangaDex) count as mixed."
                    } else {
                        "Turn on at least one area filter above for this option to take effect."
                    },
                    nsfw.mixed,
                    !any_nsfw_on,
                    false,
                    |n| n.mixed = !n.mixed,
                    self.store.clone(),
                )),
            );

        let marked = prefs.nsfw_categories.clone();
        let cat_list = self.store.read(cx).categories();
        let nsfw_categories = div()
            .w_full()
            .py(u(12.))
            .flex()
            .flex_col()
            .gap(u(8.))
            .child(label("NSFW categories", "Series in selected categories are hidden wherever NSFW is filtered."))
            .child(div().flex().flex_wrap().gap(u(6.)).children(cat_list.iter().map(|c| {
                let (id, on, store) = (c.id, marked.contains(&c.id), self.store.clone());
                ui::filter_chip_compact(("nsfw-category", id as usize), c.name.clone(), on).on_click(move |_, _, cx| {
                    store.update(cx, |s, cx| {
                        s.edit_prefs(cx, |p| match p.nsfw_categories.iter().position(|o| *o == id) {
                            Some(i) => drop(p.nsfw_categories.remove(i)),
                            None => p.nsfw_categories.push(id),
                        })
                    })
                })
            })))
            .when(cat_list.is_empty(), |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::faint())).child("No categories yet.")));

        vec![
            section("Local source", "", one(local_source_row)),
            section("Extensions", "", many(vec![heap, trusted_row])),
            section("Content filter (NSFW)", "Uses extension repository flags; unflagged sources are not hidden.", many(vec![nsfw_rows, nsfw_categories])),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 8: Data & storage
    // -------------------------------------------------------------------------
    fn page_data(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let usage = self.disk_usage;
        let size_note = |bytes: Option<u64>| match bytes {
            Some(b) => format!(" Currently using {}.", crate::downloads::format_bytes(b)),
            None if self.disk_loading => " Calculating size…".into(),
            None => String::new(),
        };
        let total_used = usage.map(|(a, b, c)| a + b + c).unwrap_or(0);
        let usage_bar = {
            let (dl, cv, pg) = usage.unwrap_or((0, 0, 0));
            let denom = total_used.max(1) as f32;
            let bar = if total_used == 0 {
                div().w_full().h(u(8.)).rounded(u(4.)).bg(rgb(theme::hover()))
            } else {
                div()
                    .w_full()
                    .h(u(8.))
                    .rounded(u(4.))
                    .bg(rgb(theme::hover()))
                    .overflow_hidden()
                    .flex()
                    .when(dl > 0, |d| d.child(div().h_full().w(gpui::relative((dl as f32 / denom).max(0.02))).bg(rgb(theme::accent()))))
                    .when(cv > 0, |d| d.child(div().h_full().w(gpui::relative((cv as f32 / denom).max(0.02))).bg(rgb(0x4C9BFF))))
                    .when(pg > 0, |d| d.child(div().h_full().w(gpui::relative((pg as f32 / denom).max(0.02))).bg(rgb(0x34D399))))
            };
            let legend = |color: u32, name: &'static str, bytes: Option<u64>| {
                div()
                    .flex()
                    .items_center()
                    .gap(u(6.))
                    .text_size(u(12.))
                    .text_color(rgb(theme::muted()))
                    .child(div().size(u(8.)).rounded(u(2.)).bg(rgb(color)))
                    .child(format!("{name}: {}", bytes.map(crate::downloads::format_bytes).unwrap_or_else(|| "…".into())))
            };
            div()
                .w_full()
                .py(u(14.))
                .flex()
                .flex_col()
                .gap(u(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(label("Disk usage", if usage.is_some() { format!("Total used: {}", crate::downloads::format_bytes(total_used)) } else { "Calculating sizes…".into() }))
                        .child(ui::action_button_compact("disk-refresh", if self.disk_loading { "Scanning…" } else { "Refresh" }, ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                            let d = crate::downloads::dir().map(|p| p.display().to_string()).unwrap_or_default();
                            this.refresh_disk_usage(d, cx);
                        }))),
                )
                .child(bar)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(u(16.))
                        .child(legend(theme::accent(), "Downloads", usage.map(|u| u.0)))
                        .child(legend(0x4C9BFF, "Cover cache", usage.map(|u| u.1)))
                        .child(legend(0x34D399, "Page cache", usage.map(|u| u.2))),
                )
        };
        let storage = row(
            "Cover cache",
            format!("Covers are kept for a week to avoid re-fetching. Clear to refresh artwork.{}", size_note(usage.map(|u| u.1))),
            div()
                .flex()
                .gap(u(6.))
                .child(ui::action_button_compact("covers-open", "Open", ButtonTone::Secondary).on_click(|_, _, _| {
                    if let Some(d) = crate::covers::cache_dir() {
                        crate::open_folder(d);
                    }
                }))
                .child(ui::action_button_compact("covers-clear", if self.covers_cleared { "Cleared" } else { "Clear" }, ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                    crate::covers::clear_cache();
                    crate::local::release_cached_archives(None);
                    cx.emit(SettingsEvent::ClearCovers);
                    this.covers_cleared = true;
                    this.disk_usage = None;
                    cx.notify();
                }))),
        );
        let cap = self.store.read(cx).page_cache_mb();
        let pages = row(
            "Page cache",
            format!("Read pages stay on disk up to the limit.{}", size_note(usage.map(|u| u.2))),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(u(6.))
                .child(choice_group(
                    crate::page_cache::CAPS_MB
                        .into_iter()
                        .map(|mb| {
                            let lbl = if mb >= 1024 { format!("{} GB", mb / 1024) } else { format!("{mb} MB") };
                            let store = self.store.clone();
                            choice_item(("page-cap", mb as usize), lbl, mb == cap)
                                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.set_page_cache_mb(mb, cx)))
                                .into_any_element()
                        })
                        .collect(),
                ))
                .child(ui::action_button_compact("pages-open", "Open", ButtonTone::Secondary).on_click(|_, _, _| {
                    if let Some(d) = crate::page_cache::dir() {
                        crate::open_folder(d);
                    }
                }))
                .child(ui::action_button_compact("pages-clear", if self.pages_cleared { "Cleared" } else { "Clear" }, ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                    crate::page_cache::clear();
                    this.pages_cleared = true;
                    this.disk_usage = None;
                    cx.notify();
                }))),
        );

        let backup = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(u(12.))
            .child(tile("icons/archive.svg", 18.))
            .child(
                label("Manual backup", "Mihon .tachibk or versioned KuroYomi JSON (excludes secrets). Import auto-detects both.")
                    .when(!self.backup_note.is_empty(), |d| d.child(note_line(&self.backup_note))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(u(6.))
                    .child(ui::action_button_compact("backup-export", "Export .tachibk", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.export_backup(cx))))
                    .child(ui::action_button_compact("backup-export-json", "Export JSON", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.export_backup_json(cx))))
                    .child(ui::action_button_compact("backup-import", "Import", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.import_backup(cx)))),
            );

        let (bk_h, bk_keep, bk_last, bk_custom) = (
            prefs.auto_backup_hours,
            if prefs.auto_backup_count == 0 { 5 } else { prefs.auto_backup_count },
            prefs.last_auto_backup,
            !prefs.auto_backup_dir.is_empty(),
        );
        let bk_dir = self.store.read(cx).backup_dir();
        let auto_backup_card = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(row(
                "Automatic backups",
                if bk_last > 0 { format!("Last automatic backup: {}.", crate::store::ago(bk_last, crate::store::now_ms())) } else { format!("Save timestamped .tachibk backups automatically while {} runs.", ui::APP_NAME) },
                choice_group(
                    [(0u32, "Off"), (24, "Daily"), (168, "Weekly")]
                        .into_iter()
                        .map(|(h, lbl)| {
                            let store = self.store.clone();
                            choice_item(("abk-h", h as usize), lbl, bk_h == h)
                                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_backup_hours = h)))
                                .into_any_element()
                        })
                        .collect(),
                ),
            ))
            .child(row(
                "Backups to keep",
                "Oldest automatic backups are pruned automatically.",
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .child(choice_group(
                        [3u32, 5, 10]
                            .into_iter()
                            .map(|n| {
                                let store = self.store.clone();
                                choice_item(("abk-k", n as usize), n.to_string(), bk_keep == n)
                                    .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_backup_count = n)))
                                    .into_any_element()
                            })
                            .collect(),
                    ))
                    .child(ui::action_button_compact("abk-now", "Backup now", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                        let (snap, dir, keep) = this.store.read(cx).prepare_auto_backup_snapshot();
                        this.auto_backup_note = "Saving backup…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = cx.background_executor().spawn(async move {
                                let (bytes, _) = snap.build_tachibk()?;
                                crate::store::Store::write_auto_backup(bytes, dir, keep)
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                match res {
                                    Ok(p) => {
                                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |pr| pr.last_auto_backup = crate::store::now_ms()));
                                        this.auto_backup_note = format!("Saved {}", p.display());
                                    }
                                    Err(e) => this.auto_backup_note = e,
                                }
                                cx.notify();
                            });
                        }).detach();
                    }))),
            ))
            .child(row(
                "Backup folder",
                bk_dir.display().to_string(),
                div()
                    .flex()
                    .gap(u(6.))
                    .child(ui::action_button_compact("abk-open", "Open", ButtonTone::Secondary).on_click(move |_, _, _| crate::open_folder(&bk_dir)))
                    .child(ui::action_button_compact("abk-dir", "Change", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.pick_backup_dir(cx))))
                    .children(bk_custom.then(|| {
                        let store = self.store.clone();
                        ui::action_button_compact("abk-reset", "Default", ButtonTone::Secondary).on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.auto_backup_dir.clear())))
                    })),
            ))
            .when(!self.auto_backup_note.is_empty(), |d| d.child(note_line(&self.auto_backup_note)));

        let webdav_card = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label("WebDAV backup", "Upload or restore your .tachibk or .json backup to Nextcloud, OwnCloud, or any WebDAV folder."))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(u(8.))
                    .child(div().w(u(300.)).child(self.webdav_url.clone()))
                    .child(div().w(u(175.)).child(self.webdav_user.clone()))
                    .child(div().w(u(175.)).child(self.webdav_pass.clone())),
            )
            .when(insecure_http_url(&self.webdav_url.read(cx).text), |d| {
                d.child(self.insecure_http_banner(
                    "wd-allow-http",
                    "Warning: plain http:// sends Basic Auth credentials unencrypted outside localhost (blocked until opted in).",
                    prefs.allow_insecure_http,
                    cx,
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(ui::action_button_compact("wd-upload", "Upload backup", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                        let Some(wd_guard) = crate::webdav::try_acquire_sync() else {
                            this.webdav_note = "WebDAV sync already in progress.".into();
                            cx.notify();
                            return;
                        };
                        let p = this.store.read(cx).prefs().clone();
                        let is_json = crate::webdav::is_json_target(&p.webdav_url);
                        let (json_snap, tb_snap) = if is_json {
                            (Some(this.store.read(cx).backup_json_snapshot()), None)
                        } else {
                            (None, Some(this.store.read(cx).backup_snapshot()))
                        };
                        let url_sent = p.webdav_url.clone();
                        this.webdav_note = "Uploading…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let _wd_guard = wd_guard;
                            let res = cx.background_executor().spawn(async move {
                                let bytes = if let Some(js) = json_snap {
                                    js.build_json()?.0
                                } else {
                                    tb_snap.unwrap().build_tachibk()?.0
                                };
                                crate::webdav::upload_with_meta(
                                    &p.webdav_url,
                                    &p.webdav_user,
                                    &p.webdav_pass,
                                    bytes,
                                    crate::webdav::UploadCondition::Unconditional,
                                )
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                match res {
                                    Ok(crate::webdav::UploadOutcome::Uploaded { message, version }) => {
                                        let now = crate::store::now_ms();
                                        let tok = version.and_then(|v| v.token().map(str::to_owned)).unwrap_or_default();
                                        this.store.update(cx, |s, cx| {
                                            if s.prefs().webdav_url == url_sent {
                                                s.edit_prefs(cx, |p| {
                                                    p.webdav_last_sync = now;
                                                    p.webdav_last_etag = tok;
                                                });
                                            }
                                        });
                                        this.webdav_note = message;
                                    }
                                    Ok(crate::webdav::UploadOutcome::PreconditionFailed) => {
                                        this.webdav_note = "Remote backup changed during upload (HTTP 412).".into();
                                    }
                                    Err(e) => this.webdav_note = e,
                                }
                                cx.notify();
                            });
                        }).detach();
                    })))
                    .child(ui::action_button_compact("wd-restore", "Restore backup", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        let Some(wd_guard) = crate::webdav::try_acquire_sync() else {
                            this.webdav_note = "WebDAV sync already in progress.".into();
                            cx.notify();
                            return;
                        };
                        let p = this.store.read(cx).prefs().clone();
                        let url_sent = p.webdav_url.clone();
                        this.webdav_note = "Downloading…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let _wd_guard = wd_guard;
                            let res = cx.background_executor().spawn(async move {
                                crate::webdav::download_with_meta(&p.webdav_url, &p.webdav_user, &p.webdav_pass)
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                let ok = match res {
                                    Ok(Some(dl)) => {
                                        let tok = dl.version.token().unwrap_or_default().to_owned();
                                        let fmt = if dl.is_json { "JSON" } else { "tachibk" };
                                        match this.store.update(cx, |s, cx| s.restore(dl.bytes, cx)) {
                                            Ok(n) => {
                                                let now = crate::store::now_ms();
                                                this.store.update(cx, |s, cx| {
                                                    if s.prefs().webdav_url == url_sent {
                                                        s.edit_prefs(cx, |p| {
                                                            p.webdav_last_sync = now;
                                                            p.webdav_last_etag = tok;
                                                        });
                                                    }
                                                });
                                                this.webdav_note = format!("Restored {n} series ({fmt}) from WebDAV.");
                                                true
                                            }
                                            Err(e) => {
                                                this.webdav_note = e;
                                                false
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        this.webdav_note = "No backup file found on WebDAV (HTTP 404).".into();
                                        false
                                    }
                                    Err(e) => {
                                        this.webdav_note = e;
                                        false
                                    }
                                };
                                if ok {
                                    crate::sync::run(this.store.clone(), cx);
                                }
                                cx.notify();
                            });
                        }).detach();
                    })))
                    .child(ui::toggle_switch("wd-auto-sync", prefs.webdav_auto_sync, Some("Continuous sync (15m)".into())).on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.webdav_auto_sync = !p.webdav_auto_sync));
                    }))),
            )
            .when(!self.webdav_note.is_empty(), |d| d.child(note_line(&self.webdav_note)));

        let gdrive_card = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label("Google Drive backup", "Uses appDataFolder with your own OAuth access token (stored encrypted with Windows DPAPI)."))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().flex_1().min_w(u(260.)).child(self.gdrive_token_input.clone()))
                    .child(ui::action_button_compact("gd-oauth-help", "Get token", ButtonTone::Secondary).on_click(|_, _, cx| cx.open_url(crate::gdrive::OAUTH_HELP_URL)))
                    .child(ui::action_button_compact("gd-upload", "Upload", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                        let tok = this.store.read(cx).prefs().gdrive_token.clone();
                        let snap = this.store.read(cx).backup_snapshot();
                        this.gdrive_note = "Uploading…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = cx.background_executor().spawn(async move {
                                let (bytes, _) = snap.build_tachibk()?;
                                crate::gdrive::upload(&tok, bytes)
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.gdrive_note = res.unwrap_or_else(|e| e);
                                cx.notify();
                            });
                        }).detach();
                    })))
                    .child(ui::action_button_compact("gd-restore", "Restore", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        let tok = this.store.read(cx).prefs().gdrive_token.clone();
                        this.gdrive_note = "Downloading…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = cx.background_executor().spawn(async move { crate::gdrive::download(&tok) }).await;
                            let _ = this.update(cx, |this, cx| {
                                let ok = match res.and_then(|b| this.store.update(cx, |s, cx| s.restore(b, cx))) {
                                    Ok(n) => { this.gdrive_note = format!("Restored {n} series from Google Drive."); true }
                                    Err(e) => { this.gdrive_note = e; false }
                                };
                                if ok {
                                    crate::sync::run(this.store.clone(), cx);
                                }
                                cx.notify();
                            });
                        }).detach();
                    }))),
            )
            .when(!self.gdrive_note.is_empty(), |d| d.child(note_line(&self.gdrive_note)));

        let export_list_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(u(10.))
                    .child(label("Export library list", "Save a readable CSV spreadsheet or Markdown checklist of your library."))
                    .child(
                        div()
                            .flex()
                            .gap(u(6.))
                            .child(ui::action_button_compact("maint-export-csv", "Export CSV", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                this.export_library_list(false, cx);
                            })))
                            .child(ui::action_button_compact("maint-export-md", "Export Markdown", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                this.export_library_list(true, cx);
                            }))),
                    ),
            )
            .when(!self.maint_note.is_empty(), |d| d.child(note_line(&self.maint_note)));

        vec![
            section("Storage usage", "", many(vec![usage_bar, storage, pages])),
            section("Backups", "", many(vec![backup, auto_backup_card])),
            section("Cloud backups", "", many(vec![webdav_card, gdrive_card])),
            section("Exports", "", one(export_list_row)),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 9: Security & privacy
    // -------------------------------------------------------------------------
    fn page_security(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let pin_set = !prefs.privacy_pin_hash.is_empty();
        if self.hello_status.is_none() {
            self.hello_status = Some(crate::security::HelloAvailability::NotAvailable);
            cx.spawn(async move |this, cx| {
                let av = cx.background_executor().spawn(async move { crate::security::hello_availability() }).await;
                let _ = this.update(cx, |this, cx| {
                    this.hello_status = Some(av);
                    cx.notify();
                });
            })
            .detach();
        }
        let hello_av = self.hello_status.unwrap_or(crate::security::HelloAvailability::NotAvailable);
        let idle_mins = prefs.app_lock_idle_mins;

        let lock_card = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(12.))
            .child(label(
                "App Lock, Privacy PIN & Windows Hello",
                "Hardened PBKDF2-HMAC-SHA256 PIN, Windows DPAPI encryption for stored secrets, and biometric/PIN unlock.",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().w(u(200.)).child(self.pin_input.clone()))
                    .child(ui::action_button_compact("pin-save", if pin_set { "Update PIN" } else { "Set PIN" }, ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.set_pin(cx))))
                    .children(pin_set.then(|| {
                        ui::action_button_compact("pin-clear", "Remove PIN", ButtonTone::Danger).on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.privacy_pin_hash.clear()));
                            this.pin_note = "Privacy PIN removed.".into();
                            cx.notify();
                        }))
                    }))
                    .when(pin_set || prefs.app_lock_hello, |d| {
                        d.child(ui::action_button_compact("lock-now-btn", "Lock now", ButtonTone::Secondary).on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::LockApp), cx);
                        }))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(10.))
                    .child(ui::toggle_switch("app-lock-sw", prefs.app_lock_enabled, Some("Lock app on launch".into())).on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_lock_enabled = !p.app_lock_enabled));
                    })))
                    .child(ui::toggle_switch("app-hello-sw", prefs.app_lock_hello, Some("Use Windows Hello".into())).on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_lock_hello = !p.app_lock_hello));
                    })))
                    .child(ui::action_button_compact("hello-test-btn", "Test Windows Hello", ButtonTone::Secondary).on_click(cx.listener(|this, _, window, cx| {
                        let hwnd = crate::security::window_hwnd(window);
                        this.hello_note = "Checking Windows Hello…".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = cx.background_executor().spawn(async move {
                                crate::security::verify_windows_hello("Verify Windows Hello for KuroYomi", hwnd)
                            }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.hello_note = match res {
                                    crate::security::HelloResult::Verified => "Windows Hello verified ✓".into(),
                                    crate::security::HelloResult::Cancelled => "Cancelled.".into(),
                                    crate::security::HelloResult::Failed(e) => e,
                                };
                                cx.notify();
                            });
                        }).detach();
                    }))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).child("Auto-lock after idle:"))
                    .child(choice_group(
                        [(0u32, "Launch only"), (5, "5 min"), (15, "15 min"), (30, "30 min"), (60, "60 min")]
                            .into_iter()
                            .map(|(m, lbl)| {
                                let store = self.store.clone();
                                choice_item(SharedString::from(format!("idle-lk-{m}")), lbl, idle_mins == m)
                                    .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.app_lock_idle_mins = m)))
                                    .into_any_element()
                            })
                            .collect(),
                    )),
            )
            .child(status(hello_av.label(), if hello_av.is_available() { OK } else { theme::faint() }).self_start())
            .when(!self.hello_note.is_empty(), |d| d.child(note_line(&self.hello_note)))
            .when(!self.pin_note.is_empty(), |d| d.child(note_line(&self.pin_note)));

        let incognito = self.toggle_row(
            "incog-sw",
            "Incognito mode",
            format!("Reading isn't saved to history, progress or trackers. Turns off when {} closes.", ui::APP_NAME),
            prefs.incognito,
            |p, v| p.incognito = v,
        );
        let cbz_set = !prefs.cbz_password.is_empty();
        let cbz_status = row(
            "CBZ archive encryption",
            if cbz_set {
                "AES-256 CBZ password is configured and encrypted with Windows DPAPI."
            } else {
                "No CBZ archive password set. Configure one under Downloads → Location & format."
            },
            div()
                .flex()
                .items_center()
                .gap(u(8.))
                .child(status(if cbz_set { "Protected" } else { "Off" }, if cbz_set { OK } else { theme::faint() }))
                .child(ui::action_button_compact("go-dl-cbz", "Configure", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| this.go_to(SettingsPage::Downloads, cx)))),
        );
        let redact_row = self.toggle_row(
            "redact-logs-sw",
            "Redact sensitive headers in logs",
            "Mask Authorization, Cookie, API keys and Bearer tokens in diagnostic errors.",
            !prefs.allow_unredacted_logs,
            |p, v| p.allow_unredacted_logs = !v,
        );
        let armed_cookies = self.confirm_maint == Some("cookies");
        let clearing_cookies = self.clearing_cookies;
        let clear_cookies_row = row(
            "Cookies & WebView data",
            "Wipes extension host cookies, per-site User-Agents, browser-only hosts, OkHttp cache and WebView2 data.",
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(u(8.))
                .when(!self.cookie_note.is_empty(), |d| d.child(note_line(&self.cookie_note)))
                .child(
                    ui::action_button_compact(
                        "clear-cookies-btn",
                        if clearing_cookies {
                            "Clearing…"
                        } else if armed_cookies {
                            "Confirm clear?"
                        } else {
                            "Clear cookies"
                        },
                        if armed_cookies && !clearing_cookies { ButtonTone::Danger } else { ButtonTone::Secondary },
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.clearing_cookies {
                            return;
                        }
                        if this.confirm_maint != Some("cookies") {
                            this.confirm_maint = Some("cookies");
                            return cx.notify();
                        }
                        this.confirm_maint = None;
                        this.clearing_cookies = true;
                        this.cookie_note = "Clearing cookies & WebView data…".into();
                        window.dispatch_action(Box::new(crate::ClearHostCookies), cx);
                        cx.notify();
                    })),
                ),
        );

        vec![
            section("App lock & Windows Hello", "", one(lock_card)),
            section("Privacy", "", many(vec![incognito, cbz_status, redact_row, clear_cookies_row])),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 10: Advanced
    // -------------------------------------------------------------------------
    fn page_advanced(&mut self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let prefs = self.store.read(cx).prefs().clone();
        let solver = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(label("Cloudflare solver", "Optional FlareSolverr or Byparr address, tried first."))
            .child(div().flex_none().w(u(340.)).max_w_full().child(self.solver.clone()));
        let ua_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(label("Custom User-Agent", "Optional User-Agent header override for site requests and challenges."))
            .child(div().flex_none().w(u(340.)).max_w_full().child(self.ua_input.clone()));
        let doh_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(row(
                "DNS-over-HTTPS (DoH)",
                "Resolve extension domains over encrypted HTTPS DNS queries.",
                choice_group(
                    [("", "Off"), ("cloudflare", "Cloudflare"), ("google", "Google"), ("quad9", "Quad9"), ("adguard", "AdGuard"), ("custom", "Custom")]
                        .into_iter()
                        .map(|(k, lbl)| {
                            let store = self.store.clone();
                            choice_item(SharedString::from(format!("doh-{k}")), lbl, prefs.doh_provider == k)
                                .on_click(move |_, window, cx| {
                                    store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.doh_provider = k.into()));
                                    window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                                })
                                .into_any_element()
                        })
                        .collect(),
                ),
            ))
            .when(prefs.doh_provider == "custom", |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(8.))
                        .child(div().flex_1().min_w(u(260.)).max_w(u(420.)).child(self.doh_url_input.clone()))
                        .child(ui::action_button_compact("doh-apply-btn", "Apply", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.apply_network(cx)))),
                )
            });

        let cur_q = if prefs.data_saver_quality == 0 { 65 } else { prefs.data_saver_quality };
        let data_saver_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(row(
                "Data Saver compression",
                "Re-compress large downloaded pages (>180 KB) and optionally route images through a WebP proxy.",
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(8.))
                    .child(ui::toggle_switch("ds-toggle", prefs.data_saver, None).on_click(cx.listener(|this, _, window, cx| {
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.data_saver = !p.data_saver));
                        window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                    })))
                    .child(choice_group(
                        [(50u32, "50%"), (65, "65%"), (80, "80%")]
                            .into_iter()
                            .map(|(q, lbl)| {
                                let store = self.store.clone();
                                choice_item(SharedString::from(format!("ds-q-{q}")), lbl, cur_q == q)
                                    .on_click(move |_, window, cx| {
                                        store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.data_saver_quality = q));
                                        window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                                    })
                                    .into_any_element()
                            })
                            .collect(),
                    )),
            ))
            .when(prefs.data_saver, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(8.))
                        .child(div().flex_1().min_w(u(260.)).max_w(u(420.)).child(self.ds_proxy_input.clone()))
                        .child(ui::action_button_compact("ds-apply-btn", "Apply", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.apply_network(cx)))),
                )
                .when(insecure_http_url(&self.ds_proxy_input.read(cx).text), |d| {
                    d.child(self.insecure_http_banner(
                        "ds-allow-http",
                        "Warning: plain http:// image proxy sends requested image URLs unencrypted (blocked until opted in).",
                        prefs.allow_insecure_http,
                        cx,
                    ))
                })
            })
            .when(!self.net_note.is_empty(), |d| d.child(note_line(&self.net_note)));

        let proxy_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(label("HTTP / SOCKS5 proxy", "Route Rust network requests (sync, trackers, WebDAV, Drive, extensions, updates, fonts) through a proxy."))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(u(8.))
                            .child(div().w(u(300.)).max_w_full().child(self.proxy_input.clone()))
                            .child(ui::action_button_compact("proxy-apply-btn", "Apply", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| this.apply_network(cx)))),
                    ),
            )
            .when(insecure_http_url(&self.proxy_input.read(cx).text), |d| {
                d.child(warn_line("Warning: plain http:// remote proxy credentials are blocked unless opted in below."))
            })
            .when_some(crate::net::proxy_error(), |d, err| d.child(warn_line(&err)));

        let native_certs_row = row(
            "Trust OS root certificates",
            "Use system certificate store (for antivirus TLS inspection or corporate root CAs).",
            div().child(ui::toggle_switch("native-certs-toggle", prefs.use_native_certs, None).on_click(
                cx.listener(|this, _, window, cx| {
                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.use_native_certs = !p.use_native_certs));
                    window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                }),
            )),
        );

        let allow_http_row = row(
            "Allow plain http:// for remote servers",
            "Opt in to send credentials or proxy traffic over unencrypted http:// outside localhost (not recommended).",
            div().child(ui::toggle_switch("allow-http-toggle", prefs.allow_insecure_http, None).on_click(
                cx.listener(|this, _, window, cx| {
                    this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.allow_insecure_http = !p.allow_insecure_http));
                    window.dispatch_action(Box::new(crate::ApplyNetwork), cx);
                }),
            )),
        );

        let cur_lvl = if prefs.log_level.is_empty() { "info" } else { prefs.log_level.as_str() };
        let log_diag_row = row(
            "Log level & diagnostics",
            "Control session log verbosity and export a redacted diagnostic .zip bundle.",
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(u(8.))
                .child(choice_group(
                    crate::diag::LEVELS
                        .into_iter()
                        .map(|(k, lbl)| {
                            let store = self.store.clone();
                            choice_item(SharedString::from(format!("loglvl-{k}")), lbl, cur_lvl == k)
                                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.log_level = k.into())))
                                .into_any_element()
                        })
                        .collect(),
                ))
                .child(ui::action_button_compact("diag-export-btn", "Export bundle", ButtonTone::Primary).on_click(cx.listener(|this, _, _, cx| {
                    let rx = cx.prompt_for_new_path(&std::env::home_dir().unwrap_or_default(), Some("kuroyomi-diagnostics.zip"));
                    let sys = serde_json::json!({
                        "os": std::env::consts::OS,
                        "arch": std::env::consts::ARCH,
                        "version": env!("CARGO_PKG_VERSION"),
                        "library_count": this.store.read(cx).library().into_iter().filter(|s| this.store.read(cx).is_visible(crate::store::Area::Library, s, false)).count(),
                        "theme": this.store.read(cx).prefs().theme,
                        "host_heap_mb": this.store.read(cx).prefs().host_heap_mb,
                    })
                    .to_string();
                    let p = this.store.read(cx).prefs().redacted_for_diag();
                    let p_json = serde_json::to_string_pretty(&p).unwrap_or_default();
                    cx.spawn(async move |this, cx| {
                        let Ok(Ok(Some(path))) = rx.await else { return };
                        let note = match crate::diag::export_bundle(&path, &sys, &p_json) {
                            Ok(()) => format!("Saved diagnostics to {}", path.display()),
                            Err(e) => format!("Couldn't export diagnostics: {e}"),
                        };
                        let _ = this.update(cx, |this, cx| {
                            this.maint_note = note;
                            cx.notify();
                        });
                    })
                    .detach();
                }))),
        );

        let confirm_key = self.confirm_maint;
        let maint_row = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(label("Maintenance & repair", "Reindex downloaded chapters or repair cached data. Destructive actions ask for a second click."))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(u(8.))
                    .child(ui::action_button_compact("maint-reindex", "Reindex downloads", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_maint = None;
                        let count = crate::downloads::reindex();
                        this.maint_note = format!("Reindexed downloads: {count} chapter(s) found on disk.");
                        cx.notify();
                    })))
                    .child(
                        ui::action_button_compact(
                            "maint-clear-db",
                            if confirm_key == Some("clear-db") { "Confirm clear DB?" } else { "Clear non-library DB" },
                            if confirm_key == Some("clear-db") { ButtonTone::Danger } else { ButtonTone::Secondary },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.confirm_maint != Some("clear-db") {
                                this.confirm_maint = Some("clear-db");
                                this.maint_note = "Click again to remove cached non-library series from the database.".into();
                            } else {
                                this.confirm_maint = None;
                                let removed = this.store.update(cx, |s, cx| s.clear_non_library(cx));
                                this.maint_note = format!("Removed {removed} cached non-library series.");
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::action_button_compact(
                            "maint-reset-reader",
                            if confirm_key == Some("reset-reader") { "Confirm reset overrides?" } else { "Reset reader overrides" },
                            if confirm_key == Some("reset-reader") { ButtonTone::Danger } else { ButtonTone::Secondary },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.confirm_maint != Some("reset-reader") {
                                this.confirm_maint = Some("reset-reader");
                                this.maint_note = "Click again to reset per-series reader settings across your library.".into();
                            } else {
                                this.confirm_maint = None;
                                let count = this.store.update(cx, |s, cx| s.reset_reader_overrides(cx));
                                this.maint_note = format!("Reset per-series reader settings on {count} series.");
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::action_button_compact(
                            "maint-reset-browser-only",
                            "Reset browser-only hosts",
                            ButtonTone::Secondary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_maint = None;
                            this.maint_note = "Resetting browser-only hosts…".into();
                            cx.emit(SettingsEvent::ResetBrowserOnly);
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::action_button_compact(
                            "maint-refresh-covers",
                            if confirm_key == Some("refresh-covers") { "Confirm clear covers?" } else { "Refresh covers" },
                            if confirm_key == Some("refresh-covers") { ButtonTone::Danger } else { ButtonTone::Secondary },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.confirm_maint != Some("refresh-covers") {
                                this.confirm_maint = Some("refresh-covers");
                                this.maint_note = "Click again to clear cached covers and refetch artwork.".into();
                            } else {
                                this.confirm_maint = None;
                                crate::covers::clear_cache();
                                cx.emit(SettingsEvent::ClearCovers);
                                this.disk_usage = None;
                                this.maint_note = "Cleared cached covers and in-memory images.".into();
                            }
                            cx.notify();
                        })),
                    ),
            )
            .when(!self.maint_note.is_empty(), |d| d.child(note_line(&self.maint_note)));

        let data_dir = self.store.read(cx).dir();
        let local_open_dir = self.store.read(cx).local_dir();
        let adv_tools = div()
            .w_full()
            .py(u(14.))
            .flex()
            .flex_col()
            .gap(u(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(u(12.))
                    .child(label("App folders", "Quickly open data, downloads, local source or fonts folders.").min_w(u(220.)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(u(6.))
                            .child(ui::action_button_compact("adv-data", "Data", ButtonTone::Secondary).on_click({ let d = data_dir.clone(); move |_, _, _| crate::open_folder(&d) }))
                            .child(ui::action_button_compact("adv-dl", "Downloads", ButtonTone::Secondary).on_click(|_, _, _| {
                                if let Some(d) = crate::downloads::dir() {
                                    crate::open_folder(&d);
                                }
                            }))
                            .child(ui::action_button_compact("adv-local", "Local", ButtonTone::Secondary).on_click(move |_, _, _| crate::open_folder(&local_open_dir)))
                            .child(ui::action_button_compact("adv-fonts", "Fonts", ButtonTone::Secondary).on_click(|_, _, _| crate::open_folder(&fonts::dir()))),
                    ),
            )
            .child(div().font_family(fonts::mono()).text_size(u(11.5)).text_color(rgb(theme::faint())).child(data_dir.display().to_string()));

        vec![
            section("Network", "", many(vec![solver, ua_row, doh_row, proxy_row, native_certs_row, allow_http_row, data_saver_row])),
            section("Diagnostics & repair", "", many(vec![log_diag_row, maint_row, adv_tools])),
        ]
    }

    // -------------------------------------------------------------------------
    // Page 11: About
    // -------------------------------------------------------------------------
    fn page_about(&mut self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let s = self.store.read(cx);
        let prefs = s.prefs();
        let updates_off = prefs.updates_off;
        let found = s.update.clone();
        let update_note = s.update_note;
        let release_build = crate::update::current();
        let data_dir = s.dir();
        let lib_count = s.library().into_iter().filter(|x| s.is_visible(crate::store::Area::Library, x, false)).count();

        let hero = div()
            .w_full()
            .py(u(18.))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(u(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(14.))
                    .child(
                        gpui::img(crate::app_icon::active_image(crate::app_icon::phys_px(60., window)))
                            .flex_none()
                            .size(u(60.)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(u(3.))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(u(8.))
                                    .child(div().font_family(fonts::display()).font_weight(FontWeight::EXTRA_BOLD).text_size(u(24.)).child(ui::APP_NAME_UPPER))
                                    .child(div().font_family(fonts::mono()).text_size(u(12.)).text_color(rgb(theme::accent_text())).child(version_subtitle())),
                            )
                            .child(div().text_size(u(13.)).text_color(rgb(theme::muted())).child(format!("KuroYomi · Desktop manga & manhwa reader · {lib_count} series · MPL-2.0 · Forked from NanoYomi"))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(u(8.))
                    .child(ui::action_button("about-github", "GitHub", ButtonTone::Secondary).on_click(|_, _, cx| cx.open_url("https://github.com/rahulpxl6/KuroYomi"))),
            );

        let update_body = if release_build.is_some() {
            let have = release_build.map(|v| v.to_string()).unwrap_or_default();
            let status_txt = match &found {
                Some(u) => format!("{} {} is available", ui::APP_NAME, u.version),
                None if update_note.is_empty() => format!("You have {} {have}", ui::APP_NAME),
                None => update_note.to_string(),
            };
            let store = self.store.clone();
            many(vec![
                self.toggle_row(
                    "updates-sw",
                    "Check for updates",
                    format!("Look for a new {} release at startup (at most once a day).", ui::APP_NAME),
                    !updates_off,
                    |p, v| p.updates_off = !v,
                ),
                div()
                    .w_full()
                    .py(u(14.))
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(u(10.))
                            .child(div().font_family(fonts::mono()).text_size(u(13.)).child(status_txt))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(u(6.))
                                    .children(found.clone().map(|upd_info| {
                                        let u_install = upd_info.clone();
                                        let u_url = upd_info.url.clone();
                                        div()
                                            .flex()
                                            .gap(u(6.))
                                            .when(u_install.asset_url.is_some(), |d| {
                                                d.child(
                                                    ui::action_button_compact(
                                                        "update-install",
                                                        if self.update_installing { "Downloading…" } else { "Install update" },
                                                        ButtonTone::Primary,
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if this.update_installing {
                                                            return;
                                                        }
                                                        this.update_installing = true;
                                                        this.update_install_note = "Downloading and verifying release…".into();
                                                        cx.notify();
                                                        let upd = u_install.clone();
                                                        cx.spawn(async move |this, cx| {
                                                            let res = cx.background_executor().spawn(async move {
                                                                crate::update::install_update(&upd)
                                                            }).await;
                                                            let _ = this.update(cx, |this, cx| {
                                                                this.update_installing = false;
                                                                match res {
                                                                    Ok(crate::update::InstallOutcome::StagedRestart(msg)) => {
                                                                        crate::diag::record(2, "update", &msg);
                                                                        this.update_install_note = msg;
                                                                        cx.notify();
                                                                        cx.quit();
                                                                    }
                                                                    Ok(crate::update::InstallOutcome::DownloadedOnly(msg)) => {
                                                                        crate::diag::record(2, "update", &msg);
                                                                        this.update_install_note = msg;
                                                                        cx.notify();
                                                                    }
                                                                    Err(e) => {
                                                                        crate::diag::record(0, "update", &e);
                                                                        this.update_install_note = e;
                                                                        cx.notify();
                                                                    }
                                                                }
                                                            });
                                                        }).detach();
                                                    })),
                                                )
                                            })
                                            .child(ui::action_button_compact("update-download", "Release page", ButtonTone::Secondary).on_click(move |_, _, cx| cx.open_url(&u_url)))
                                    }))
                                    .child(ui::action_button_compact("update-check", "Check now", ButtonTone::Secondary).on_click(move |_, _, cx| crate::update::check(store.clone(), true, cx))),
                            ),
                    )
                    .when(!self.update_install_note.is_empty(), |d| d.child(note_line(&self.update_install_note))),
            ])
        } else {
            one(row(
                "Development build",
                format!("Running v{} — automatic release checks and in-app installer activate in tagged release builds.", env!("CARGO_PKG_VERSION")),
                div().child(ui::action_button_compact("about-releases", "Releases", ButtonTone::Secondary).on_click(|_, _, cx| cx.open_url("https://github.com/rahulpxl6/KuroYomi/releases"))),
            ))
        };

        let shortcuts_row = row(
            "Keyboard shortcuts & data",
            data_dir.display().to_string(),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(u(8.))
                .child(ui::kbd("Ctrl ,"))
                .child(ui::kbd("Ctrl K"))
                .child(ui::kbd("?"))
                .child(ui::action_button_compact("about-shortcuts", "View shortcuts", ButtonTone::Secondary).on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::OpenShortcuts))))
                .child(ui::action_button_compact("about-data", "Open data folder", ButtonTone::Secondary).on_click(move |_, _, _| crate::open_folder(&data_dir))),
        );

        vec![
            one(hero),
            section("Updates", "", update_body),
            section("Shortcuts & data", "", one(shortcuts_row)),
        ]
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.cat_drag.is_some() && !cx.has_active_drag() {
            self.cat_drag = None;
        }

        let folder = crate::downloads::dir().map(|d| d.display().to_string()).unwrap_or_default();
        let entered_storage = self.page == SettingsPage::DataStorage && self.last_page != Some(SettingsPage::DataStorage);
        self.last_page = Some(self.page);
        if self.page == SettingsPage::DataStorage && !self.disk_loading && (entered_storage || self.disk_usage.is_none() || self.disk_dir != folder) {
            self.refresh_disk_usage(folder, cx);
        }

        let version_sub = version_subtitle();
        let q = self.search_query.clone();

        // Left category rail (Komikku-aligned 11 categories with KuroYomi kanji + subtitle).
        let menu = div()
            .flex_none()
            .w(u(RAIL_W))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(theme::rule()))
            .pr(u(16.))
            .pt(u(26.))
            .pb(u(20.))
            .gap(u(14.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(u(12.))
                    .child(heading("Settings", ""))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(u(6.))
                            .child(div().flex_1().min_w_0().child(self.search.clone()))
                            .when(!q.is_empty(), |d| {
                                d.child(ui::action_button_compact("set-search-clear", "Clear", ButtonTone::Secondary).on_click(cx.listener(|this, _, _, cx| {
                                    this.search_query.clear();
                                    this.search.update(cx, |s, cx| s.clear(cx));
                                    cx.notify();
                                })))
                            }),
                    ),
            )
            .child(
                div()
                    .id("settings-rail-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .children(SettingsPage::ALL.into_iter().map(|pg| {
                        let on = q.is_empty() && pg == self.page;
                        let sub: SharedString = if pg == SettingsPage::About {
                            version_sub.clone().into()
                        } else {
                            pg.subtitle().into()
                        };
                        div()
                            .id(("settings-page", pg.key()))
                            .relative()
                            .flex_none()
                            .px(u(10.))
                            .py(u(8.))
                            .rounded(u(ui::ROW_RADIUS))
                            .flex()
                            .items_center()
                            .gap(u(10.))
                            .cursor_pointer()
                            .when(on, |d| d.bg(rgb(theme::surface())))
                            .hover(|s| s.bg(rgb(theme::hover())))
                            .when(on, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .left(u(0.))
                                        .top(u(10.))
                                        .bottom(u(10.))
                                        .w(u(3.))
                                        .rounded_full()
                                        .bg(rgb(theme::accent())),
                                )
                            })
                            .child(ja(pg.kanji(), on, false))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(u(1.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(u(13.5))
                                            .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                            .text_color(rgb(if on { theme::text() } else { theme::body() }))
                                            .child(pg.title()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(u(11.5))
                                            .text_color(rgb(if on { theme::muted() } else { theme::faint() }))
                                            .child(sub),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.go_to(pg, cx)))
                    })),
            );

        // Right detail pane: only build the active page or search results.
        let content = if !q.is_empty() {
            let hits = search_matches(&q);
            let hit_count = hits.len();
            let body: AnyElement = if hits.is_empty() {
                ui::empty_state(
                    "icons/search.svg",
                    "No matching settings",
                    format!("No settings match \"{q}\". Try searching for theme, DoH, WebDAV, Hello or CBZ."),
                    None,
                )
                .into_any_element()
            } else {
                card(
                    hits.into_iter()
                        .enumerate()
                        .map(|(hi, &(name, kw, pg))| {
                            div()
                                .id(("set-hit", hi))
                                .w_full()
                                .px(u(10.))
                                .mx(u(-10.))
                                .my(u(2.))
                                .py(u(10.))
                                .rounded(u(8.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(u(12.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(theme::hover())))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(u(2.))
                                        .child(div().text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).child(name))
                                        .child(div().text_size(u(12.)).text_color(rgb(theme::faint())).truncate().child(kw)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .px(u(9.))
                                        .py(u(3.))
                                        .rounded(u(10.))
                                        .bg(rgb(theme::surface()))
                                        .border_1()
                                        .border_color(rgb(theme::line()))
                                        .font_family(fonts::mono())
                                        .text_size(u(11.))
                                        .text_color(rgb(theme::accent_text()))
                                        .child(pg.title()),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| this.go_to(pg, cx)))
                                .into_any_element()
                        })
                        .collect(),
                )
                .into_any_element()
            };
            div()
                .w_full()
                .max_w(u(920.))
                .flex()
                .flex_col()
                .gap(u(20.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(4.))
                        .child(ui::page_header(
                            "Search results",
                            if hit_count == 1 { "1 match".to_string() } else { format!("{hit_count} matches") },
                        ))
                        .child(div().text_size(u(13.5)).text_color(rgb(theme::muted())).child("Click any match to jump straight to its category.")),
                )
                .child(body)
        } else {
            let pg = self.page;
            let sections = match pg {
                SettingsPage::Appearance => self.page_appearance(window, cx),
                SettingsPage::Library => self.page_library(cx),
                SettingsPage::Reader => self.page_reader(cx),
                SettingsPage::Downloads => self.page_downloads(cx),
                SettingsPage::Tracking => self.page_tracking(cx),
                SettingsPage::Connections => self.page_connections(cx),
                SettingsPage::Browse => self.page_browse(cx),
                SettingsPage::DataStorage => self.page_data(cx),
                SettingsPage::Security => self.page_security(cx),
                SettingsPage::Advanced => self.page_advanced(cx),
                SettingsPage::About => self.page_about(window, cx),
            };
            div()
                .w_full()
                .max_w(u(920.))
                .flex()
                .flex_col()
                .gap(u(26.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(4.))
                        .child(ui::page_header(pg.title(), pg.kanji()))
                        .child(div().text_size(u(13.5)).text_color(rgb(theme::muted())).child(pg.description())),
                )
                .children(sections)
        };

        div()
            .size_full()
            .flex()
            .pl(u(PAD - 8.))
            .child(menu)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("settings-page")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pl(u(28.))
                            .pr(u(PAD))
                            .pt(u(26.))
                            .pb(u(48.))
                            .child(content),
                    )
                    .child(crate::scrollbar("settings-scroll", self.scroll.clone())),
            )
    }
}

/// A title over a quieter line, taking the room its controls leave.
fn label(title: impl Into<SharedString>, note: impl Into<SharedString>) -> gpui::Div {
    let note: SharedString = note.into();
    div()
        .flex_1()
        .min_w(u(140.))
        .flex()
        .flex_col()
        .gap(u(3.))
        .child(div().text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).child(title.into()))
        .when(!note.is_empty(), |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).child(note)))
}

fn note_line(text: &str) -> gpui::Div {
    div().text_size(u(12.5)).text_color(rgb(theme::accent_text())).child(text.to_string())
}

fn warn_line(text: &str) -> gpui::Div {
    div().text_size(u(12.)).text_color(rgb(0xF59E0B)).child(text.to_string())
}

fn row(title: &'static str, note: impl Into<SharedString>, controls: gpui::Div) -> gpui::Div {
    let text = label(title, note).min_w(u(220.));
    div()
        .w_full()
        .py(u(14.))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_4()
        .child(text)
        .child(controls.flex_none())
}

/// Rounded pill track for mutually-exclusive value options (matches KuroYomi Segmented style).
fn choice_group(items: Vec<AnyElement>) -> gpui::Div {
    div()
        .self_start()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(u(2.))
        .p(u(3.))
        .rounded(u(ui::CTRL_H / 2.))
        .bg(rgb(theme::bg()))
        .border_1()
        .border_color(rgb(theme::rule()))
        .children(items)
}

fn choice_item(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .h(u(ui::SEG_INNER_H))
        .px(u(11.))
        .rounded(u(ui::SEG_INNER_H / 2.))
        .flex()
        .items_center()
        .justify_center()
        .font_family(fonts::sans())
        .text_size(u(12.))
        .cursor_pointer()
        .when(on, |d| {
            d.bg(rgb(theme::accent()))
                .text_color(rgb(theme::on(theme::accent())))
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!on, |d| {
            d.text_color(rgb(theme::muted()))
                .hover(|s| s.bg(rgb(theme::hover())).text_color(rgb(theme::text())))
        })
        .child(label.into())
}

/// A bordered rounded card with hairlines between rows.
fn card(rows: Vec<AnyElement>) -> gpui::Div {
    div()
        .w_full()
        .rounded(u(ui::CARD_RADIUS))
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::panel_bg()))
        .children(rows.into_iter().enumerate().map(|(i, r)| {
            div()
                .w_full()
                .px(u(16.))
                .when(i > 0, |d| d.border_t_1().border_color(rgb(theme::border())))
                .child(r)
        }))
}

fn one(r: gpui::Div) -> gpui::Div {
    card(vec![r.into_any_element()])
}

fn many(rows: Vec<gpui::Div>) -> gpui::Div {
    card(rows.into_iter().map(IntoElement::into_any_element).collect())
}

/// A card under a standard uppercase monospace section label.
fn section(title: &'static str, note: impl Into<SharedString>, body: gpui::Div) -> gpui::Div {
    let note: SharedString = note.into();
    let head = div()
        .flex()
        .flex_col()
        .gap(u(2.))
        .child(ui::section_label(title, None))
        .when(!note.is_empty(), |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).child(note)));
    div().w_full().flex().flex_col().gap(u(8.)).child(head).child(body)
}

fn tile(icon: &'static str, size: f32) -> gpui::Div {
    let icon = gpui::svg().path(icon).size(u(size)).text_color(rgb(theme::muted()));
    div()
        .flex_none()
        .size(u(34.))
        .rounded(u(8.))
        .bg(rgb(theme::surface()))
        .flex()
        .items_center()
        .justify_center()
        .child(icon)
}

/// A dot and concise label saying where things stand.
fn status(text: impl Into<SharedString>, dot: u32) -> gpui::Div {
    div()
        .min_w_0()
        .max_w(u(320.))
        .h(u(24.))
        .px(u(10.))
        .rounded(u(12.))
        .border_1()
        .border_color(rgb(theme::line()))
        .flex()
        .items_center()
        .gap(u(6.))
        .text_size(u(12.))
        .text_color(rgb(theme::muted()))
        .child(div().flex_none().size(u(6.)).rounded(u(3.)).bg(rgb(dot)))
        .child(div().min_w_0().truncate().child(text.into()))
}

/// Saves a download setting and applies it to the queue straight away.
fn set_downloads(store: &Entity<Store>, cx: &mut gpui::App, f: impl FnOnce(&mut crate::store::Prefs)) {
    store.update(cx, |s, cx| s.edit_prefs(cx, f));
    let prefs = store.read(cx).prefs();
    crate::downloads::apply(&prefs.download_dir, prefs.download_format);
}

/// Hierarchical checkbox row reserved for nested filter trees (NSFW).
fn checkbox(
    id: impl Into<gpui::ElementId>,
    title: impl Into<SharedString>,
    note: &'static str,
    on: bool,
    locked: bool,
    nested: bool,
) -> Stateful<gpui::Div> {
    let line = u(22.);
    let title: SharedString = title.into();
    div()
        .id(id)
        .py(u(if nested { 5. } else { 6. }))
        .flex()
        .items_start()
        .gap(u(12.))
        .when(locked, |d| d.opacity(0.45))
        .when(!locked, |d| d.cursor_pointer())
        .child(
            div().flex_none().h(line).flex().items_center().child(
                div()
                    .size(u(18.))
                    .rounded(u(5.))
                    .border_1()
                    .border_color(rgb(if on { theme::accent() } else { theme::muted() }))
                    .when(on, |d| d.bg(rgb(theme::accent())))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(on, |d| d.child(crate::check(13., theme::on(theme::accent())))),
            ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(u(1.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(u(10.))
                        .line_height(line)
                        .child(div().text_size(u(if nested { 13.5 } else { 14.5 })).font_weight(if nested { FontWeight::MEDIUM } else { FontWeight::SEMIBOLD }).child(title))
                        .when(nested && !note.is_empty(), |d| d.child(div().min_w_0().truncate().text_size(u(12.)).text_color(rgb(theme::faint())).child(note))),
                )
                .when(!nested && !note.is_empty(), |d| d.child(div().text_size(u(12.5)).text_color(rgb(theme::muted())).child(note))),
        )
}

fn search_matches(query: &str) -> Vec<&'static (&'static str, &'static str, SettingsPage)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return vec![];
    }
    let direct: Vec<_> = SETTING_INDEX
        .iter()
        .filter(|(name, kw, _)| name.to_lowercase().contains(&q) || kw.to_lowercase().contains(&q))
        .collect();
    if !direct.is_empty() {
        return direct;
    }
    SETTING_INDEX
        .iter()
        .filter(|(_, _, pg)| pg.title().to_lowercase().contains(&q) || pg.subtitle().to_lowercase().contains(&q))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_pages_are_unique_and_indexed() {
        assert_eq!(SettingsPage::ALL.len(), 11);
        for (i, &pg) in SettingsPage::ALL.iter().enumerate() {
            assert_eq!(pg.key(), i);
            assert!(!pg.title().is_empty());
            assert!(!pg.subtitle().is_empty());
            assert!(!pg.description().is_empty());
            assert!(!pg.kanji().is_empty());
            assert!(
                SETTING_INDEX.iter().any(|(_, _, p)| *p == pg),
                "page {:?} should appear in SETTING_INDEX",
                pg
            );
        }
        for &(name, kw, _) in SETTING_INDEX {
            assert!(!name.is_empty() && !kw.is_empty());
        }
    }

    #[test]
    fn insecure_http_warns_only_off_localhost() {
        assert!(insecure_http_url("http://example.com:8282"));
        assert!(insecure_http_url("HTTP://192.168.1.5/dav"));
        assert!(!insecure_http_url("https://example.com"));
        assert!(!insecure_http_url("http://localhost:8282"));
        assert!(!insecure_http_url("http://127.0.0.1:8080"));
        assert!(!insecure_http_url("http://[::1]:8080"));
        assert!(!insecure_http_url(""));
    }

    #[test]
    fn slide_targets_shifts_neighbors_cleanly() {
        assert_eq!(slide_targets(4, 0, 2), vec![2., -1., -1., 0.]);
        assert_eq!(slide_targets(4, 3, 1), vec![0., 1., 1., -2.]);
        assert_eq!(slide_targets(4, 1, 1), vec![0., 0., 0., 0.]);
    }

    #[test]
    fn search_prefers_direct_matches_over_category_subtitles() {
        let hits = search_matches("hello");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "App Lock & Windows Hello");
        assert_eq!(hits[0].2, SettingsPage::Security);
        assert!(!search_matches("appearance").is_empty());
    }
}
