use super::migrations::*;
use super::schema::*;
use super::series_io::*;
use std::collections::BTreeMap;
    use super::super::{Progress, Series};
    use super::*;
    use serde_json::json;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nano-db-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn series(url: &str, chapters: usize) -> Series {
        let mut s = Series::new("1".into(), "S".into(), json!({ "url": url, "title": url }));
        s.chapters = Arc::new((0..chapters).rev().map(|i| json!({ "url": format!("{url}/c{i}"), "name": format!("Ch.{i}") })).collect());
        s
    }

    fn data() -> Data {
        let mut d = Data::default();
        let mut a = series("/a", 5);
        a.in_library = true;
        a.progress = Some(Progress { chapter_url: "/a/c1".into(), chapter_name: "Ch.1".into(), page: 2, pages: 9, at: 100 });
        a.marks.insert("/a/c0".into(), true);
        d.series = vec![a, series("/b", 3), series("", 0), series("", 2)];
        d.zoom = Some(1.5);
        d
    }

    /// Every struct is spelled out with no `..Default::default()`, so adding a field to any of them stops this compiling until it is given a value here.
    /// Every value differs from its default, so the round trip fails for a field this file doesn't save.
    fn full() -> Data {
        use crate::{downloads::Format, extensions::Repo, store::{Nsfw, Prefs}, sync::{Config, Meta, Snapshot}, track::Login};
        let track = |n: i64| Track { tracker: n, library_id: n + 1, media_id: n + 2, url: format!("/t{n}"), title: format!("T{n}"), last_read: 1.5, total: n + 3, score: 7.5, status: n + 4, started: n + 5, finished: n + 6, private: true };
        let snapshot = |n: i64| Snapshot {
            in_library: true,
            progress: Some((format!("/s{n}/c1"), n as usize + 2, n + 300)),
            marks: [(format!("/s{n}/c1"), true), (format!("/s{n}/c2"), false)].into(),
            bookmarks: [format!("/s{n}/c3")].into(),
            categories: vec![n + 1, n + 2],
            category_orders: vec![n, n + 1],
            tracks: vec![track(n)],
        };
        let series = Series {
            source: "9".into(),
            source_name: "Source".into(),
            manga: json!({ "url": "/full", "title": "Full", "extra": { "nested": [1, 2] } }),
            in_library: true,
            added_at: 11,
            chapters: Arc::new(vec![json!({ "url": "/full/c1", "name": "Ch.1", "scanlator": "Group" })]),
            progress: Some(Progress { chapter_url: "/full/c1".into(), chapter_name: "Ch.1".into(), page: 4, pages: 20, at: 12 }),
            hidden_scanlators: vec!["Group".into(), "Other".into()],
            scanlators_chosen: true,
            sync: Some(Meta { sent: snapshot(10) }),
            sync1: Some(Meta { sent: snapshot(20) }),
            marks: [("/full/c1".to_string(), true), ("/full/c2".to_string(), false)].into(),
            bookmarks: ["/full/c1".to_string(), "/full/c2".to_string()].into(),
            categories: vec![2],
            tracks: vec![track(1), track(2)],
            independent_chapters: false,
            history_cleared_at: 13,
            chapter_progress: [("/full/c1".to_string(), ChapterProgress { page: 4, pages: 20 })].into(),
            reader: Some(ReaderPrefs { mode: "rtl".into(), double_page: Some(true), shift_pages: Some(false), page_gap: Some(8), bg: "black".into(), scale: "width".into(), column_w: Some(1100), crop_borders: Some(true), split_wide: Some(true), side_padding: Some(10), warm_strength: Some(40), page_layout: "auto".into(), rotate_wide: Some(true), zoom: Some(1.5) }),
            chapter_count: 1,
            unread_count: 0,
            chapters_loaded: true,
        };
        Data {
            series: vec![series],
            languages: [("1".to_string(), vec!["en".to_string(), "ja".to_string()]), ("2".to_string(), vec![])].into(),
            sites: [("3".to_string(), vec!["a.example".to_string()]), ("4".to_string(), vec![])].into(),
            zoom: Some(1.25),
            solver_url: "http://solver".into(),
            page_cache_mb: Some(512),
            prefs: Prefs {
                incognito: false,
                host_heap_mb: Some(2048),
                vertical_reader: true,
                right_to_left: true,
                double_page: true,
                shift_pages: true,
                page_gap: 16,
                sidebar_collapsed: true,
                auto_download: true,
                fonts: [("ui".to_string(), "Inter".to_string())].into(),
                reader_fullscreen: true,
                chapters_oldest_first: true,
                hide_cover_hero: true,
                updates_off: true,
                migrate_skip_chapters: true,
                migrate_skip_categories: true,
                migrate_delete_downloads: true,
                last_update_check: 14,
                dismissed_update: "0.9.9".into(),
                source_order: vec!["2".into(), "1".into()],
                pinned: vec!["p.two".into(), "p.one".into()],
                download_dir: "/dl".into(),
                start_on: "history".into(),
                download_format: Format::Cbz,
                download_badge: true,
                nsfw: Nsfw { all: true, mixed: true, library: true, updates: true, history: true, downloaded: true, sources: true, extensions: true },
                nsfw_sources: vec!["5".into(), "6".into()],
                mixed_sources: vec!["7".into()],
                nsfw_categories: vec![2],
                theme: "catppuccin-mocha".into(),
                accent: "violet".into(),
                adaptive_accent: true,
                library_filter: "unread".into(),
                library_sort: "title".into(),
                library_reversed: true,
                library_display: "compact".into(),
                library_card_size: "large".into(),
                category_tabs: true,
                default_category: Some(2),
                hidden_categories: vec![2],
                show_source_badge: true,
                history_list: true,
                reader_bg: "auto".into(),
                reader_scale: "width".into(),
                reader_column_w: 1100,
                reader_hud: true,
                reader_brightness: 85,
                reader_tint: "warm".into(),
                reader_tap_zones: "kindle".into(),
                auto_scroll_speed: 110,
                updates_view: "grouped".into(),
                hide_unread_badge: true,
                show_lang_badge: true,
                show_status_badge: true,
                reader_crop_borders: true,
                reader_split_wide: true,
                reader_keep_zoom: true,
                reader_zoom_start: "top".into(),
                reader_preload: 5,
                reader_mark_read_pct: 90,
                reader_side_padding: 10,
                reader_disable_vertical_zoom: true,
                reader_warm_strength: 40,
                reader_skip_read: true,
                reader_skip_duplicates: true,
                skip_fetch_metadata: true,
                skip_fetch_chapters: true,
                smart_updates: true,
                aggressive_pages: true,
                split_tall: true,
                auto_webtoon: true,
                chapter_numbers: true,
                show_excluded_updates: true,
                download_ahead: 3,
                chapter_filter: "Unread".into(),
                library_options: crate::store::LibraryOptions {
                    group: "Sources".into(),
                    separate_views: true,
                    categories: [(42, crate::store::CategoryView { sort: "total".into(), ..Default::default() })].into(),
                    times: [("key".into(), crate::store::FetchTimes { checked: 24, fetched: 12 })].into(),
                    recent_sources: vec!["source".into()],
                    ..Default::default()
                },
                mark_duplicates_read: true,
                hide_library_feed: true,
                hide_library_browse: true,
                reader_skip_filtered: true,
                auto_delete_read: true,
                auto_delete_keep_bookmarked: true,
                pure_black: true,
                relative_timestamps: true,
                date_format: "dmy".into(),
                custom_user_agent: "KuroYomi/1.0".into(),
                auto_delete_on_manual_mark: true,
                auto_delete_excluded_cats: vec![2, 5],
                reader_hidden_buttons: vec!["bookmark".into()],
                preserve_position_on_read: true,
                track_on_mark_read: true,
                track_two_way_sync: true,
                discord_rpc: true,
                discord_client_id: "12345".into(),
                tag_sort_tags: "Action, Manhwa".into(),
                show_empty_categories: true,
                reader_smart_scale: true,
                reader_invert_double: true,
                reader_center_margin: 16,
                reader_show_tap_zones: true,
                time_format: "12h".into(),
                hide_updates_nav: true,
                hide_history_nav: true,
                hide_feed_nav: true,
                allow_unredacted_logs: true,
                webdav_url: "https://dav.example.com".into(),
                webdav_user: "u".into(),
                webdav_pass: "p".into(),
                download_concurrency: 4,
                auto_backup_hours: 24,
                auto_backup_count: 7,
                auto_backup_dir: "/bk".into(),
                last_auto_backup: 18,
                auto_update_hours: 12,
                last_library_update: 19,
                update_skip_completed: true,
                update_skip_with_unread: true,
                update_skip_not_started: true,
                local_dir: "/local".into(),
                scanlator_display: "title".into(),
                auto_link_tracker: true,
                privacy_pin_hash: "abc".into(),
                custom_themes_json: "[{\"id\":\"c\"}]".into(),
                reader_page_layout: "auto".into(),
                reader_rotate_wide: true,
                reader_disable_zoom_in: true,
                reader_disable_zoom_out: true,
                reader_tap_invert: true,
                reader_tap_smaller: true,
                reader_vertical_tap_zones: "kindle".into(),
                reader_always_transition: true,
                reader_force_horizontal_seekbar: true,
                download_page_concurrency: 3,
                download_skip_queue_retry: true,
                download_group_by_source: true,
                auto_delete_on_remove: true,
                trusted_extensions: vec!["eu.kanade.tachiyomi.extension.en.localtest".into()],
                history_panorama: true,
                app_lock_enabled: true,
                app_lock_idle_mins: 15,
                app_lock_hello: true,
                cbz_password: "secret-cbz-pw".into(),
                gdrive_token: "secret-gdrive-tok".into(),
                webdav_auto_sync: true,
                webdav_last_sync: 99,
                webdav_last_etag: "\"etag-v1\"".into(),
                self_hosted_kind: "kavita".into(),
                self_hosted_url: "https://kavita.example.com".into(),
                self_hosted_user: "reader".into(),
                self_hosted_key: "secret-sh-key".into(),
                doh_provider: "cloudflare".into(),
                doh_url: "https://dns.example.com/dns-query".into(),
                proxy_url: "socks5h://proxy.example.com:1080".into(),
                use_native_certs: true,
                allow_insecure_http: true,
                data_saver: true,
                data_saver_quality: 70,
                data_saver_proxy: "https://wsrv.nl/".into(),
                log_level: "debug".into(),
                mangadex_refresh_token: "secret-md-rt".into(),
                mangadex_access_token: "secret-md-at".into(),
                mangadex_token_expires_at: 1_800_000_000_000,
                ocr_lang: "ja".into(),
                app_icon_mode: "light".into(),
                app_icon_shape: "glyph".into(),
                app_icon_glyph: "kuro".into(),
                app_icon_fixed_accent: true,
            },
            sync: Config { host: "http://sync".into(), key: "k".into(), device_id: "d".into(), cursor: 15, v1_etag: "e".into() },
            repos: vec![Repo { url: "https://r.example/index.json".into(), name: "R".into(), key: "ab".repeat(32) }],
            categories: vec![Category { id: 2, name: "Reading".into(), order: 1, flags: 2, uid: 3, version: 4, modified: 5 }],
            categories_changed: true,
            deleted_categories: vec!["Old".into(), "Older".into()],
            deleted_category_uids: vec![7, 8],
            trackers: [(1, Login { access: "a".into(), refresh: "r".into(), expires: 16, user: "u".into(), user_id: 17, score_format: "POINT_100".into() })].into(),
        }
    }

    #[test]
    fn every_field_survives_a_round_trip() {
        let path = dir("full").join("library.db");
        let d = full();
        Db::new(path.clone()).save(d.clone()).unwrap();
        let back = Db::new(path.clone()).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&d), "a field was not saved, add it to store/db/");
        // And once more through a library that was already loaded, which saves nothing it didn't change.
        let mut db = Db::new(path.clone());
        let loaded = db.load().unwrap().unwrap();
        assert_eq!(db.save(loaded).unwrap(), 0);

        #[cfg(windows)]
        {
            let raw_bytes = std::fs::read(&path).unwrap();
            let raw_lossy = String::from_utf8_lossy(&raw_bytes);
            assert!(!raw_lossy.contains("secret-cbz-pw"));
            assert!(!raw_lossy.contains("secret-gdrive-tok"));
            assert!(!raw_lossy.contains("secret-sh-key"));
            assert!(!raw_lossy.contains("secret-md-rt"));
            let conn = Connection::open(&path).unwrap();
            let stored_key: String = conn.query_row("SELECT value FROM settings WHERE key = 'sync.key'", [], |r| r.get(0)).unwrap();
            assert!(stored_key.starts_with("dpapi:"));
            let stored_tr: String = conn.query_row("SELECT access FROM trackers LIMIT 1", [], |r| r.get(0)).unwrap();
            assert!(stored_tr.starts_with("dpapi:"));
        }
    }

    fn json_of(d: &Data) -> Value {
        serde_json::to_value(d).unwrap()
    }

    #[test]
    fn everything_survives_a_round_trip_including_repeated_keys() {
        let path = dir("round").join("library.db");
        let d = data();
        Db::new(path.clone()).save(d.clone()).unwrap();
        let back = Db::new(path).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&d));
        assert_eq!(back.series.len(), 4);
        assert_eq!(back.series[3].chapters.len(), 2);
    }

    #[test]
    fn a_save_writes_only_what_changed() {
        let path = dir("incremental").join("library.db");
        let mut db = Db::new(path.clone());
        let d = data();
        assert!(db.save(d.clone()).unwrap() > 0);
        assert_eq!(db.save(d.clone()).unwrap(), 0, "nothing changed");

        // A reload must not look changed either.
        let mut db = Db::new(path);
        let mut d = db.load().unwrap().unwrap();
        assert_eq!(db.save(d.clone()).unwrap(), 0, "a loaded library saves nothing");

        // Reading on rewrites one small row and leaves the chapter list alone.
        d.series[0].progress.as_mut().unwrap().page = 3;
        assert_eq!(db.save(d.clone()).unwrap(), 1);

        // A new chapter list writes that list, and the row only if the series itself changed.
        d.series[1].chapters = Arc::new(vec![json!({ "url": "/b/c9" })]);
        assert_eq!(db.save(d.clone()).unwrap(), 1);

        // A setting is one row too.
        d.zoom = Some(2.0);
        assert_eq!(db.save(d.clone()).unwrap(), 1);

        // Removing a series removes its row and its chapters.
        d.series.remove(1);
        assert_eq!(db.save(d.clone()).unwrap(), 1 + 2, "the row, then the two series after it move up");
        let back = Db::new(db.path.clone()).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&d));
    }

    #[test]
    fn moving_a_series_only_updates_its_position() {
        let path = dir("order").join("library.db");
        let mut db = Db::new(path.clone());
        let mut d = data();
        db.save(d.clone()).unwrap();
        d.series.swap(0, 1);
        assert_eq!(db.save(d.clone()).unwrap(), 2);
        let back = Db::new(path).load().unwrap().unwrap();
        assert_eq!(back.series[0].url(), "/b");
        assert_eq!(back.series[1].url(), "/a");
    }

    #[test]
    fn a_backup_reads_back_the_same_and_replaces_the_last_one() {
        let d = dir("backup");
        let (path, copy) = (d.join("library.db"), d.join("library.db.bak"));
        let mut db = Db::new(path.clone());
        let mut data = data();
        db.save(data.clone()).unwrap();
        backup(&path, &copy).unwrap();
        data.zoom = Some(3.0);
        db.save(data.clone()).unwrap();
        backup(&path, &copy).unwrap();
        let back = Db::new(copy).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&data));
        assert!(!d.join("library.db.bak.new").exists());
    }

    /// A real layout 2 file, kept so a change to the tables that forgets its upgrade step fails here instead of for people who already have one.
    fn layout_2() -> PathBuf {
        let copy = dir("layout2").join("library.db");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/layout2.db"), &copy).unwrap();
        copy
    }

    #[test]
    fn a_layout_2_database_still_loads() {
        let path = layout_2();
        let mut db = Db::new(path.clone());
        let back = db.load().expect("add an upgrade step to MIGRATIONS for the change to the tables").unwrap();
        let mut expected = full();
        for s in &mut expected.series {
            if let Some(sync) = &mut s.sync {
                // Migration 3 drops orphaned kind=1,2 category orders instead of shifting them into unrelated IDs.
                sync.sent.categories.clear();
                sync.sent.category_orders.clear();
            }
            if let Some(sync1) = &mut s.sync1 {
                sync1.sent.categories.clear();
                sync1.sent.category_orders.clear();
            }
        }
        // Settings added since the file was written
        expected.prefs.pinned.clear();
        expected.deleted_category_uids.clear();
        expected.prefs.double_page = false;
        expected.prefs.shift_pages = false;
        expected.prefs.page_gap = 0;
        expected.prefs.hide_cover_hero = false;
        expected.prefs.start_on.clear();
        expected.prefs.download_badge = false;
        expected.prefs.theme.clear();
        expected.prefs.accent.clear();
        expected.prefs.adaptive_accent = false;
        expected.prefs.library_filter.clear();
        expected.prefs.library_sort.clear();
        expected.prefs.library_reversed = false;
        expected.prefs.library_display.clear();
        expected.prefs.library_card_size.clear();
        expected.prefs.category_tabs = false;
        expected.prefs.default_category = None;
        expected.prefs.hidden_categories.clear();
        expected.prefs.show_source_badge = false;
        expected.prefs.history_list = false;
        expected.prefs.reader_bg.clear();
        expected.prefs.reader_scale.clear();
        expected.prefs.reader_column_w = 0;
        expected.prefs.reader_hud = false;
        expected.prefs.reader_brightness = 0;
        expected.prefs.reader_tint.clear();
        expected.prefs.reader_tap_zones.clear();
        expected.prefs.auto_scroll_speed = 0;
        expected.prefs.updates_view.clear();
        expected.prefs.hide_unread_badge = false;
        expected.prefs.show_lang_badge = false;
        expected.prefs.show_status_badge = false;
        expected.prefs.reader_crop_borders = false;
        expected.prefs.reader_split_wide = false;
        expected.prefs.reader_keep_zoom = false;
        expected.prefs.reader_zoom_start.clear();
        expected.prefs.reader_preload = 0;
        expected.prefs.reader_mark_read_pct = 0;
        expected.prefs.reader_side_padding = 0;
        expected.prefs.reader_disable_vertical_zoom = false;
        expected.prefs.reader_warm_strength = 0;
        expected.prefs.reader_skip_read = false;
        expected.prefs.reader_skip_duplicates = false;
        expected.prefs.skip_fetch_metadata = Default::default();
        expected.prefs.skip_fetch_chapters = Default::default();
        expected.prefs.smart_updates = Default::default();
        expected.prefs.aggressive_pages = Default::default();
        expected.prefs.split_tall = Default::default();
        expected.prefs.auto_webtoon = Default::default();
        expected.prefs.chapter_numbers = Default::default();
        expected.prefs.show_excluded_updates = Default::default();
        expected.prefs.download_ahead = Default::default();
        expected.prefs.chapter_filter = Default::default();
        expected.prefs.library_options = Default::default();
        expected.prefs.mark_duplicates_read = false;
        expected.prefs.hide_library_feed = false;
        expected.prefs.hide_library_browse = false;
        expected.prefs.reader_skip_filtered = false;
        expected.prefs.auto_delete_read = false;
        expected.prefs.auto_delete_keep_bookmarked = false;
        expected.prefs.pure_black = false;
        expected.prefs.relative_timestamps = false;
        expected.prefs.date_format.clear();
        expected.prefs.custom_user_agent.clear();
        expected.prefs.auto_delete_on_manual_mark = false;
        expected.prefs.auto_delete_excluded_cats.clear();
        expected.prefs.reader_hidden_buttons.clear();
        expected.prefs.preserve_position_on_read = false;
        expected.prefs.track_on_mark_read = false;
        expected.prefs.track_two_way_sync = false;
        expected.prefs.discord_rpc = false;
        expected.prefs.discord_client_id.clear();
        expected.prefs.tag_sort_tags.clear();
        expected.prefs.show_empty_categories = false;
        expected.prefs.reader_smart_scale = false;
        expected.prefs.reader_invert_double = false;
        expected.prefs.reader_center_margin = 0;
        expected.prefs.reader_show_tap_zones = false;
        expected.prefs.time_format.clear();
        expected.prefs.hide_updates_nav = false;
        expected.prefs.hide_history_nav = false;
        expected.prefs.hide_feed_nav = false;
        expected.prefs.allow_unredacted_logs = false;
        expected.prefs.webdav_url.clear();
        expected.prefs.webdav_user.clear();
        expected.prefs.webdav_pass.clear();
        expected.prefs.download_concurrency = 0;
        expected.prefs.auto_backup_hours = 0;
        expected.prefs.auto_backup_count = 0;
        expected.prefs.auto_backup_dir.clear();
        expected.prefs.last_auto_backup = 0;
        expected.prefs.auto_update_hours = 0;
        expected.prefs.last_library_update = 0;
        expected.prefs.update_skip_completed = false;
        expected.prefs.update_skip_with_unread = false;
        expected.prefs.update_skip_not_started = false;
        expected.prefs.local_dir.clear();
        expected.prefs.scanlator_display.clear();
        expected.prefs.auto_link_tracker = false;
        expected.prefs.privacy_pin_hash.clear();
        expected.prefs.custom_themes_json.clear();
        expected.prefs.reader_page_layout.clear();
        expected.prefs.reader_rotate_wide = false;
        expected.prefs.reader_disable_zoom_in = false;
        expected.prefs.reader_disable_zoom_out = false;
        expected.prefs.reader_tap_invert = false;
        expected.prefs.reader_tap_smaller = false;
        expected.prefs.reader_vertical_tap_zones.clear();
        expected.prefs.reader_always_transition = false;
        expected.prefs.reader_force_horizontal_seekbar = false;
        expected.prefs.download_page_concurrency = 0;
        expected.prefs.download_skip_queue_retry = false;
        expected.prefs.download_group_by_source = false;
        expected.prefs.auto_delete_on_remove = false;
        expected.prefs.trusted_extensions.clear();
        expected.prefs.history_panorama = false;
        expected.prefs.app_lock_enabled = false;
        expected.prefs.app_lock_idle_mins = 0;
        expected.prefs.app_lock_hello = false;
        expected.prefs.cbz_password.clear();
        expected.prefs.gdrive_token.clear();
        expected.prefs.webdav_auto_sync = false;
        expected.prefs.webdav_last_sync = 0;
        expected.prefs.webdav_last_etag.clear();
        expected.prefs.self_hosted_kind.clear();
        expected.prefs.self_hosted_url.clear();
        expected.prefs.self_hosted_user.clear();
        expected.prefs.self_hosted_key.clear();
        expected.prefs.doh_provider.clear();
        expected.prefs.doh_url.clear();
        expected.prefs.proxy_url.clear();
        expected.prefs.use_native_certs = false;
        expected.prefs.allow_insecure_http = false;
        expected.prefs.data_saver = false;
        expected.prefs.data_saver_quality = 0;
        expected.prefs.data_saver_proxy.clear();
        expected.prefs.log_level.clear();
        expected.prefs.mangadex_refresh_token.clear();
        expected.prefs.mangadex_access_token.clear();
        expected.prefs.mangadex_token_expires_at = 0;
        expected.prefs.ocr_lang.clear();
        expected.prefs.app_icon_mode.clear();
        expected.prefs.app_icon_shape.clear();
        expected.prefs.app_icon_glyph.clear();
        expected.prefs.app_icon_fixed_accent = false;
        expected.series[0].reader = None;
        expected.categories[0].modified = 0;
        (expected.prefs.migrate_skip_chapters, expected.prefs.migrate_skip_categories, expected.prefs.migrate_delete_downloads) = (false, false, false);
        for l in expected.trackers.values_mut() {
            l.score_format.clear();
        }
        let s = &mut expected.series[0];
        s.chapter_progress.clear();
        if let Some(p) = &s.progress {
            s.chapter_progress.insert(p.chapter_url.clone(), ChapterProgress { page: p.page, pages: p.pages });
        }
        assert_eq!(json_of(&back), json_of(&expected), "layout 2 holds the library full() built then, update this if full() grew a field the old file can't have");
        assert_eq!(db.save(back).unwrap(), 0, "a loaded library saves nothing");
        let version: i64 = Connection::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, LATEST, "the file is marked as upgraded");
    }

    /// Run once to make testdata/layout2.db again. Don't, unless layout 2 itself changes: its point is to be the old file.
    #[test]
    #[ignore]
    fn write_the_layout_2_fixture() {
        let (src, out) = (dir("fixture").join("library.db"), concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/layout2.db"));
        Db::new(src.clone()).save(full()).unwrap();
        let _ = std::fs::remove_file(out);
        Connection::open(&src).unwrap().execute("VACUUM INTO ?1", params![out]).unwrap();
    }

    #[test]
    fn an_older_layout_is_upgraded_in_place_without_losing_anything() {
        let path = dir("upgrade").join("library.db");
        Db::new(path.clone()).save(full()).unwrap();
        let steps = ["ALTER TABLE series ADD COLUMN note TEXT NOT NULL DEFAULT 'none'", "CREATE INDEX series_source ON series(source)"];
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", FIRST).unwrap();
        prepare(&mut conn, None, &steps).unwrap();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, FIRST + 2);
        let note: String = conn.query_row("SELECT note FROM series", [], |r| r.get(0)).unwrap();
        assert_eq!(note, "none", "old rows get the default");
        assert_eq!(conn.query_row("SELECT count(*) FROM marks", [], |r| r.get::<_, i64>(0)).unwrap(), 6, "the other tables are untouched");
        prepare(&mut conn, None, &steps).unwrap();
        let again: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(again, FIRST + 2, "a second launch runs nothing");
    }

    #[test]
    fn a_step_that_fails_changes_nothing() {
        let path = dir("failing").join("library.db");
        Db::new(path.clone()).save(full()).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", FIRST).unwrap();
        let steps = ["ALTER TABLE series ADD COLUMN half TEXT; ALTER TABLE nothing_here ADD COLUMN x TEXT"];
        assert!(prepare(&mut conn, None, &steps).is_err());
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, FIRST, "still the old layout");
        assert!(conn.query_row("SELECT half FROM series", [], |r| r.get::<_, String>(0)).is_err(), "and the first half of the step was undone");
    }

    #[test]
    fn a_file_from_another_nano_is_refused() {
        let path = dir("other").join("library.db");
        Db::new(path.clone()).save(full()).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", FIRST + 5).unwrap();
        assert!(prepare(&mut conn, None, &[]).is_err(), "newer than this Nano knows");
        conn.pragma_update(None, "user_version", 0).unwrap();
        assert!(prepare(&mut conn, None, &[]).is_err(), "the unnumbered layout from before layout 2");
    }

    #[test]
    fn no_database_means_nothing_to_load() {
        assert!(Db::new(dir("none").join("library.db")).load().unwrap().is_none());
    }

    #[test]
    fn local_tables_round_trip_cleanly() {
        let path = dir("local_tables").join("library.db");
        let mut db = Db::new(path);
        db.save(data()).unwrap();
        let t0 = 1_763_337_600_000i64;
        db.record_read_event("1", "/a", "/a/c1", "Ch.1", 0, 10, t0).unwrap();
        db.record_read_event("1", "/a", "/a/c1", "Ch.1", 4, 10, t0 + 1000).unwrap();
        db.record_read_event("1", "/a", "/a/c2", "Ch.2", 1, 12, t0 + 2000).unwrap();
        let events = db.read_events(10).unwrap();
        assert_eq!(events.len(), 2, "same chapter same day collapses");
        assert_eq!(events[0].chapter_name, "Ch.2");
        assert_eq!(events[1].page, 4);
        db.record_read_event("2", "/b", "/b/c1", "Ch.1", 1, 10, t0 + 3000).unwrap();
        let newest = db.read_events(1).unwrap()[0].id;
        db.delete_read_events(&[events[0].id, newest]).unwrap();
        assert_eq!(db.read_events(10).unwrap()[0].id, events[1].id);
        assert_eq!(db.read_events(10).unwrap().len(), 1);
        let snap = db.all_read_events().unwrap();
        assert_eq!(snap.len(), 1);
        db.clear_read_events().unwrap();
        assert!(db.read_events(10).unwrap().is_empty());
        db.restore_read_events(&snap).unwrap();
        assert_eq!(db.read_events(10).unwrap().len(), 1);
        assert_eq!(db.read_events(10).unwrap()[0].id, events[1].id);
        let by_id = db.read_events_by_ids(&[events[1].id]).unwrap();
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].chapter_url, events[1].chapter_url);

        db.record_session("2026-12-22", "1\u{1}/a", 120, 15, 1).unwrap();
        db.record_session("2026-12-22", "1\u{1}/a", 60, 5, 0).unwrap();
        let stats = db.session_stats().unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!((stats[0].seconds, stats[0].pages, stats[0].chapters), (180, 20, 1));

        let ov = SeriesOverride { title: "Custom".into(), author: "A".into(), notes: "Good".into(), ..Default::default() };
        db.set_override("1\u{1}/a", &ov).unwrap();
        assert_eq!(db.load_overrides().unwrap().get(&("1".into(), "/a".into())), Some(&ov));
        db.set_override("1\u{1}/a", &SeriesOverride::default()).unwrap();
        assert!(db.load_overrides().unwrap().is_empty());

        let sid = db.add_saved_search("1", "Action", "hero", "[]", t0).unwrap();
        let saved = db.load_saved_searches().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Action");
        db.remove_saved_search(sid).unwrap();
        assert!(db.load_saved_searches().unwrap().is_empty());
    }

    #[test]
    fn undecryptable_secrets_are_preserved_across_saves_until_replaced() {
        let path = dir("preserve-secrets").join("library.db");
        let mut db = Db::new(path.clone());
        let data = Data::default();
        db.save(data).unwrap();
        let corrupt = "dpapi:!!!not-base64!!!";
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('webdav_pass', ?1)", params![corrupt]).unwrap();
            conn.execute(
                "INSERT INTO trackers(tracker, access, refresh, expires, user, user_id, score_format) VALUES(1, ?1, '', 0, 'u', '1', '')",
                params![corrupt],
            )
            .unwrap();
        }
        let mut loaded = db.load().unwrap().unwrap();
        assert_eq!(loaded.prefs.webdav_pass, "");
        assert_eq!(loaded.trackers.get(&1).unwrap().access, "");

        loaded.prefs.webdav_url = "https://dav.example/".into();
        loaded.trackers.get_mut(&1).unwrap().user = "u2".into();
        db.save_groups(&loaded).unwrap();

        let conn = Connection::open(&path).unwrap();
        let raw_pass: String = conn.query_row("SELECT value FROM settings WHERE key = 'webdav_pass'", [], |r| r.get(0)).unwrap();
        let raw_tok: String = conn.query_row("SELECT access FROM trackers WHERE tracker = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(raw_pass, corrupt);
        assert_eq!(raw_tok, corrupt);

        loaded.prefs.webdav_pass = "new-pass".into();
        db.save_groups(&loaded).unwrap();
        assert!(!db.preserved_secrets.contains_key("webdav_pass"));
        assert!(db.preserved_secrets.contains_key("tracker:1:access"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pragmas_indexes_constraints_and_pre_migration_backup_work() {
        let d = dir("l211-pragmas");
        let path = d.join("library.db");
        let mut db = Db::new(path.clone());
        db.save(full()).unwrap();
        let conn = db.open().unwrap();
        let busy: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        let limit: i64 = conn.query_row("PRAGMA journal_size_limit", [], |r| r.get(0)).unwrap();
        let av: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
        assert_eq!(busy, 5000);
        assert_eq!(limit, 67_108_864);
        assert_eq!(av, 2, "fresh DB uses INCREMENTAL auto_vacuum");
        for idx in [
            "categories_uid",
            "categories_name_nocase",
            "series_categories_category",
            "read_events_series_at",
            "reading_sessions_series",
            "saved_searches_source_at",
            "series_lib_source",
            "series_read_at",
        ] {
            let found: i64 = conn
                .query_row("SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?1", [idx], |r| r.get(0))
                .unwrap();
            assert_eq!(found, 1, "missing index {idx}");
        }
        let fk: (String, String, String, String) = conn
            .prepare("SELECT \"table\", \"from\", \"to\", on_delete FROM pragma_foreign_key_list('series_categories')")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .into_iter()
            .find(|r| r.0 == "categories")
            .expect("missing FK to categories");
        assert_eq!(fk, ("categories".into(), "category".into(), "id".into(), "CASCADE".into()));
        // Duplicate uid = 0 allowed; duplicate non-zero uid and case-insensitive duplicate name rejected.
        conn.execute("INSERT INTO categories(id, pos, name, sort, flags, uid, version, modified) VALUES(10, 10, 'Alpha', 10, 0, 0, 0, 0)", []).unwrap();
        conn.execute("INSERT INTO categories(id, pos, name, sort, flags, uid, version, modified) VALUES(11, 11, 'Beta', 11, 0, 0, 0, 0)", []).unwrap();
        assert!(conn.execute("INSERT INTO categories(id, pos, name, sort, flags, uid, version, modified) VALUES(12, 12, 'alpha', 12, 0, 99, 0, 0)", []).is_err());
        assert!(conn.execute("INSERT INTO categories(id, pos, name, sort, flags, uid, version, modified) VALUES(13, 13, 'Gamma', 13, 0, 3, 0, 0)", []).is_err());
        // Orphan kind=0 rejected by FK.
        let sid: i64 = conn.query_row("SELECT id FROM series WHERE key = '9\u{1}/full'", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("INSERT INTO series_categories(series_id, kind, pos, category) VALUES(?1, 0, 9, 999)", [sid]).is_err());
        db.checkpoint_and_close();

        // Category reorder/swap/rename keeps series_categories intact; deleting a category cascades only that category.
        let mut db = Db::new(path.clone());
        let mut loaded = db.load().unwrap().unwrap();
        loaded.categories.push(Category { id: 20, name: "SwapA".into(), order: 20, flags: 0, uid: 200, version: 1, modified: 0 });
        loaded.categories.push(Category { id: 21, name: "SwapB".into(), order: 21, flags: 0, uid: 201, version: 1, modified: 0 });
        loaded.series[0].categories = vec![2, 20];
        db.save(loaded.clone()).unwrap();
        loaded.categories.swap(0, 1);
        let (a_idx, b_idx) = (
            loaded.categories.iter().position(|c| c.id == 20).unwrap(),
            loaded.categories.iter().position(|c| c.id == 21).unwrap(),
        );
        loaded.categories[a_idx].name = "SwapB".into();
        loaded.categories[b_idx].name = "SwapA".into();
        loaded.categories[a_idx].order = 21;
        loaded.categories[b_idx].order = 20;
        loaded.categories[a_idx].uid = 201;
        loaded.categories[b_idx].uid = 200;
        db.save_groups(&loaded).unwrap();
        let back = Db::new(path.clone()).load().unwrap().unwrap();
        assert_eq!(back.series[0].categories, vec![2, 20], "category swap/rename must not cascade-wipe memberships");
        // Verify sent_categories kept non-existent remote category IDs from sync snapshots.
        assert_eq!(back.series[0].sync.as_ref().unwrap().sent.categories, vec![11, 12]);
        assert_eq!(back.series[0].sync1.as_ref().unwrap().sent.categories, vec![21, 22]);
        // Deleting a category removes its series_categories rows via FK cascade.
        let mut del_db = Db::new(path.clone());
        let mut del = del_db.load().unwrap().unwrap();
        del.categories.retain(|c| c.id != 20);
        del_db.save_groups(&del).unwrap();
        let remaining: Vec<i64> = del_db
            .open()
            .unwrap()
            .prepare("SELECT category FROM series_categories ORDER BY pos")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(remaining, vec![2]);

        // layout2 migration creates pre-migration snapshot backup and converts auto_vacuum to INCREMENTAL.
        let l2 = layout_2();
        let mut l2_db = Db::new(l2.clone());
        let _ = l2_db.load().unwrap().unwrap();
        assert!(l2.with_file_name("library.db.pre-v2.bak").is_file());
        let l2_av: i64 = l2_db.open().unwrap().query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
        assert_eq!(l2_av, 2);

        // Startup quick_check rejects corrupt DB.
        let bad = dir("corrupt-open").join("library.db");
        std::fs::write(&bad, vec![0xBAu8; 4096]).unwrap();
        assert!(Db::new(bad).load().is_err());
    }

    #[test]
    fn layout_8_migrates_category_dups_orphans_and_merged_reader_prefs() {
        let path = dir("v8-migrate").join("library.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "auto_vacuum", "NONE").unwrap();
        conn.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value);
             CREATE TABLE setting_items (key TEXT NOT NULL, sub TEXT NOT NULL, pos INTEGER NOT NULL, value, PRIMARY KEY (key, sub, pos)) WITHOUT ROWID;
             CREATE TABLE fonts (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE repos (pos INTEGER PRIMARY KEY, url TEXT NOT NULL, name TEXT NOT NULL, key TEXT NOT NULL);
             CREATE TABLE categories (id INTEGER PRIMARY KEY, pos INTEGER NOT NULL UNIQUE, name TEXT NOT NULL, sort INTEGER NOT NULL UNIQUE, flags INTEGER NOT NULL, uid INTEGER NOT NULL, version INTEGER NOT NULL, modified INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE trackers (tracker INTEGER PRIMARY KEY, access TEXT NOT NULL, refresh TEXT NOT NULL, expires INTEGER NOT NULL, user TEXT NOT NULL, user_id INTEGER NOT NULL, score_format TEXT NOT NULL DEFAULT '');
             CREATE TABLE series (key TEXT PRIMARY KEY, pos INTEGER NOT NULL, source TEXT NOT NULL, source_name TEXT NOT NULL, manga TEXT NOT NULL, in_library INTEGER NOT NULL, added_at INTEGER NOT NULL, scanlators_chosen INTEGER NOT NULL, independent_chapters INTEGER NOT NULL, history_cleared_at INTEGER NOT NULL, read_url TEXT, read_name TEXT, read_page INTEGER, read_pages INTEGER, read_at INTEGER);
             CREATE TABLE chapters (key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE, list TEXT NOT NULL);
             CREATE TABLE hidden_scanlators (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, pos INTEGER NOT NULL, name TEXT NOT NULL, PRIMARY KEY (key, pos)) WITHOUT ROWID;
             CREATE TABLE sent (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, in_library INTEGER NOT NULL, read_url TEXT, read_page INTEGER, read_at INTEGER, PRIMARY KEY (key, kind)) WITHOUT ROWID;
             CREATE TABLE marks (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, chapter TEXT NOT NULL, read INTEGER NOT NULL, PRIMARY KEY (key, kind, chapter)) WITHOUT ROWID;
             CREATE TABLE bookmarks (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, chapter TEXT NOT NULL, PRIMARY KEY (key, kind, chapter)) WITHOUT ROWID;
             CREATE TABLE chapter_progress (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, chapter TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, PRIMARY KEY (key, chapter)) WITHOUT ROWID;
             CREATE TABLE series_categories (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, pos INTEGER NOT NULL, category INTEGER NOT NULL, PRIMARY KEY (key, kind, pos)) WITHOUT ROWID;
             CREATE TABLE sent_category_orders (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, pos INTEGER NOT NULL, category_order INTEGER NOT NULL, PRIMARY KEY (key, kind, pos)) WITHOUT ROWID;
             CREATE TABLE tracks (key TEXT NOT NULL REFERENCES series(key) ON DELETE CASCADE, kind INTEGER NOT NULL, pos INTEGER NOT NULL, tracker INTEGER NOT NULL, library_id INTEGER NOT NULL, media_id INTEGER NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL, last_read REAL NOT NULL, total INTEGER NOT NULL, score REAL NOT NULL, status INTEGER NOT NULL, started INTEGER NOT NULL, finished INTEGER NOT NULL, private INTEGER NOT NULL, PRIMARY KEY (key, kind, pos)) WITHOUT ROWID;
             CREATE TABLE reader_prefs (key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE, mode TEXT NOT NULL, double_page INTEGER, shift_pages INTEGER, page_gap INTEGER, bg TEXT NOT NULL, scale TEXT NOT NULL, column_w INTEGER) WITHOUT ROWID;
             CREATE TABLE reader_prefs_ext (key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE, crop_borders INTEGER, split_wide INTEGER, side_padding INTEGER, warm_strength INTEGER) WITHOUT ROWID;
             CREATE TABLE reader_prefs_ext2 (key TEXT PRIMARY KEY REFERENCES series(key) ON DELETE CASCADE, page_layout TEXT NOT NULL DEFAULT '', rotate_wide INTEGER) WITHOUT ROWID;
             CREATE TABLE read_events (id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, url TEXT NOT NULL, chapter_url TEXT NOT NULL, chapter_name TEXT NOT NULL, page INTEGER NOT NULL, pages INTEGER NOT NULL, at INTEGER NOT NULL);
             CREATE TABLE reading_sessions (day TEXT NOT NULL, series_key TEXT NOT NULL, seconds INTEGER NOT NULL, pages INTEGER NOT NULL, chapters INTEGER NOT NULL, PRIMARY KEY (day, series_key)) WITHOUT ROWID;
             CREATE TABLE series_overrides (key TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', author TEXT NOT NULL DEFAULT '', artist TEXT NOT NULL DEFAULT '', description TEXT NOT NULL DEFAULT '', genre TEXT NOT NULL DEFAULT '', status INTEGER, cover_path TEXT NOT NULL DEFAULT '', notes TEXT NOT NULL DEFAULT '') WITHOUT ROWID;
             CREATE TABLE saved_searches (id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, name TEXT NOT NULL, query TEXT NOT NULL, filters_json TEXT NOT NULL, created_at INTEGER NOT NULL);

             INSERT INTO categories VALUES(1, 0, 'Action', 0, 0, 77, 1, 0);
             INSERT INTO categories VALUES(2, 1, 'action', 1, 0, 77, 1, 0);
             INSERT INTO categories VALUES(3, 2, 'Drama', 2, 0, 0, 1, 0);
             INSERT INTO series VALUES('1\u{1}/a', 0, '1', 'S', '{\"url\":\"/a\",\"title\":\"A\"}', 1, 1, 0, 0, 0, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO series VALUES('1\u{1}/b', 1, '1', 'S', '{\"url\":\"/b\",\"title\":\"B\"}', 1, 1, 0, 0, 0, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO series VALUES('1\u{1}/c', 2, '1', 'S', '{\"url\":\"/c\",\"title\":\"C\"}', 1, 1, 0, 0, 0, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO sent VALUES('1\u{1}/a', 1, 1, NULL, NULL, NULL);
             INSERT INTO series_categories VALUES('1\u{1}/a', 0, 0, 1);
             INSERT INTO series_categories VALUES('1\u{1}/a', 0, 1, 999);
             INSERT INTO series_categories VALUES('1\u{1}/a', 1, 0, 88);
             INSERT INTO reader_prefs VALUES('1\u{1}/a', 'rtl', 1, 0, 6, 'black', 'width', 900);
             INSERT INTO reader_prefs_ext VALUES('1\u{1}/a', 1, 0, 12, 35);
             INSERT INTO reader_prefs_ext2 VALUES('1\u{1}/a', 'double', 1);
             INSERT INTO reader_prefs_ext VALUES('1\u{1}/b', 1, NULL, 8, NULL);
             INSERT INTO reader_prefs_ext2 VALUES('1\u{1}/c', 'auto', 1);
             PRAGMA user_version = 8;",
        )
        .unwrap();
        drop(conn);

        let mut db = Db::new(path.clone());
        let loaded = db.load().unwrap().unwrap();
        assert!(path.with_file_name("library.db.pre-v8.bak").is_file());
        assert_eq!(loaded.categories[0].name, "Action");
        assert_eq!(loaded.categories[0].uid, 77);
        assert_eq!(loaded.categories[1].name, "action (2)");
        assert_eq!(loaded.categories[1].uid, 0);
        assert_eq!(loaded.series[0].categories, vec![1], "orphan kind=0 pruned");
        assert_eq!(loaded.series[0].sync.as_ref().unwrap().sent.categories, vec![88], "kind=1 snapshot preserved in sent_categories");
        let ra = loaded.series[0].reader.as_ref().unwrap();
        assert_eq!((ra.mode.as_str(), ra.double_page, ra.shift_pages, ra.page_gap, ra.bg.as_str(), ra.scale.as_str(), ra.column_w), ("rtl", Some(true), Some(false), Some(6), "black", "width", Some(900)));
        assert_eq!((ra.crop_borders, ra.split_wide, ra.side_padding, ra.warm_strength, ra.page_layout.as_str(), ra.rotate_wide), (Some(true), Some(false), Some(12), Some(35), "double", Some(true)));
        let rb = loaded.series[1].reader.as_ref().unwrap();
        assert_eq!((rb.mode.as_str(), rb.crop_borders, rb.side_padding), ("", Some(true), Some(8)));
        let rc = loaded.series[2].reader.as_ref().unwrap();
        assert_eq!((rc.page_layout.as_str(), rc.rotate_wide), ("auto", Some(true)));

        let check = db.open().unwrap();
        assert_eq!(check.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), LATEST);
        assert_eq!(check.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        let old_ext: i64 = check
            .query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ('reader_prefs_ext', 'reader_prefs_ext2')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old_ext, 0);
        let fk_issues: i64 = check
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |_| Ok(1i64))
            .unwrap()
            .count() as i64;
        assert_eq!(fk_issues, 0);
    }

    #[test]
    fn normalized_chapters_lazy_load_and_series_id_fks_work() {
        let path = dir("l212-normalized").join("library.db");
        let mut d = Data::default();
        let mut lib = Series::new("1".into(), "S".into(), json!({ "url": "/lib", "title": "Lib" }));
        lib.in_library = true;
        lib.chapters = Arc::new(vec![
            json!({ "url": "/lib/c3", "name": "Ch.3", "chapterNumber": 3.0, "scanlator": null, "dateUpload": 1000, "memo": { "a": 1 }, "custom": true }),
            json!({ "url": "/lib/c2", "name": "Ch.2", "chapterNumber": 2, "scanlator": "G" }),
            json!({ "url": "/lib/c2", "name": "Ch.2 dup", "chapterNumber": 2.5 }),
            json!({ "url": "/lib/c1", "name": "Ch.1", "chapterNumber": 1.0 }),
            json!({ "url": "", "name": "Empty URL" }),
        ]);
        lib.marks.insert("/lib/c1".into(), true);
        let mut non = Series::new("1".into(), "S".into(), json!({ "url": "/non", "title": "Non" }));
        non.in_library = false;
        non.chapters = Arc::new(vec![
            json!({ "url": "/non/c2", "name": "Ch.2", "chapterNumber": 2.0, "scanlator": null }),
            json!({ "url": "/non/c1", "name": "Ch.1", "chapterNumber": 1.0 }),
        ]);
        non.marks.insert("/non/c1".into(), true);
        let expected_lib_unread = lib.stats().unread;
        let expected_non_unread = non.stats().unread;
        let expected_non_ch = non.chapters.clone();
        let expected_lib_ch = lib.chapters.clone();
        d.series = vec![lib, non];

        let mut db = Db::new(path.clone());
        db.save(d).unwrap();

        // Check normalized schema, FKs, and materialized counts directly in SQLite.
        {
            let conn = db.open().unwrap();
            assert_eq!(conn.query_row("SELECT count(*) FROM chapters", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
            let (lib_cnt, lib_unr): (i64, i64) = conn
                .query_row("SELECT chapter_count, unread_count FROM series WHERE key = '1\u{1}/lib'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!((lib_cnt as usize, lib_unr as usize), (5, expected_lib_unread));
            for tbl in [
                "chapters",
                "hidden_scanlators",
                "sent",
                "marks",
                "bookmarks",
                "chapter_progress",
                "series_categories",
                "sent_categories",
                "sent_category_orders",
                "tracks",
                "reader_prefs",
            ] {
                let has_fk = conn
                    .prepare(&format!("SELECT \"table\", \"from\", \"to\", on_delete FROM pragma_foreign_key_list('{tbl}')"))
                    .unwrap()
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
                    .unwrap()
                    .any(|r| r.is_ok_and(|x| x == ("series".into(), "series_id".into(), "id".into(), "CASCADE".into())));
                assert!(has_fk, "missing series(id) CASCADE FK on {tbl}");
            }
        }

        // LazyAll skips all chapters yet retains materialized counts and never wipes disk on save.
        let mut lazy_db = Db::new(path.clone());
        let mut lazy_data = lazy_db.load_lazy().unwrap().unwrap();
        assert!(!lazy_data.series[0].chapters_loaded && lazy_data.series[0].chapters.is_empty());
        assert_eq!((lazy_data.series[0].chapter_count, lazy_data.series[0].unread_count), (5, expected_lib_unread));
        assert_eq!((lazy_data.series[1].chapter_count, lazy_data.series[1].unread_count), (2, expected_non_unread));
        assert_eq!(lazy_data.series[1].stats().unread, expected_non_unread);
        lazy_data.series[1].added_at = 999;
        lazy_db.save(lazy_data.clone()).unwrap();
        assert_eq!(lazy_db.open().unwrap().query_row("SELECT count(*) FROM chapters", [], |r| r.get::<_, i64>(0)).unwrap(), 7);

        // On-demand load_chapters_for reconstructs exact JSON (including scanlator: null, int chapterNumber, extra, dup/empty URLs) and caches Arc.
        let loaded_non = lazy_db.load_chapters_for("1\u{1}/non").unwrap();
        assert_eq!(*loaded_non, *expected_non_ch);
        lazy_data.series[1].chapters = loaded_non;
        lazy_data.series[1].chapters_loaded = true;
        assert_eq!(lazy_db.save(lazy_data).unwrap(), 0, "newly loaded unchanged chapters do not rewrite");

        // LazyNonLibrary eagerly loads library chapters and lazily skips non-library chapters.
        let mut partial_db = Db::new(path.clone());
        let partial = partial_db.load_lazy_non_library().unwrap().unwrap();
        assert!(partial.series[0].chapters_loaded);
        assert_eq!(*partial.series[0].chapters, *expected_lib_ch);
        assert!(!partial.series[1].chapters_loaded);
        assert!(partial.series[1].chapters.is_empty());
        assert_eq!(partial.series[1].chapter_count, 2);

        // Deleting a series cascades deleting normalized chapters rows.
        let mut del = partial;
        del.series.remove(1);
        partial_db.save(del).unwrap();
        assert_eq!(partial_db.open().unwrap().query_row("SELECT count(*) FROM chapters", [], |r| r.get::<_, i64>(0)).unwrap(), 5);

        // Direct row round-trip guard for non-object JSON chapter fallback.
        let non_obj = json!(["weird", 123]);
        let row = encode_chapter(&non_obj);
        assert_eq!(decode_chapter(row.url, row.name, row.chapter_number, row.scanlator, row.date_upload, row.memo, row.extra).unwrap(), non_obj);
    }

    /// Opt-in real-DB migration test: set `KUROYOMI_MIGRATE_TEST_DB` to a scratch copy of `library.db`.
    #[test]
    #[ignore]
    fn migrates_real_library_db_copy() {
        use std::time::Instant;
        let src = PathBuf::from(std::env::var("KUROYOMI_MIGRATE_TEST_DB").expect("set KUROYOMI_MIGRATE_TEST_DB"));
        let before_bytes = std::fs::metadata(&src).unwrap().len();
        let pre_conn = Connection::open_with_flags(&src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let pre_series: i64 = pre_conn.query_row("SELECT count(*) FROM series", [], |r| r.get(0)).unwrap();
        let pre_marks: i64 = pre_conn.query_row("SELECT count(*) FROM marks", [], |r| r.get(0)).unwrap();
        let pre_cats: i64 = pre_conn.query_row("SELECT count(*) FROM categories", [], |r| r.get(0)).unwrap();
        let pre_sc_k0: i64 = pre_conn.query_row("SELECT count(*) FROM series_categories WHERE kind = 0", [], |r| r.get(0)).unwrap();
        let pre_sc_k12: i64 = pre_conn.query_row("SELECT count(*) FROM series_categories WHERE kind != 0", [], |r| r.get(0)).unwrap();
        let pre_ch_total: usize = pre_conn
            .prepare("SELECT list FROM chapters")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str::<Vec<Value>>(&s.unwrap()).unwrap().len())
            .sum();
        drop(pre_conn);

        let t_mig = Instant::now();
        let mut db = Db::new(src.clone());
        let eager = db.load().unwrap().unwrap();
        let mig_plus_eager_ms = t_mig.elapsed().as_secs_f64() * 1000.0;
        let post_ch_total: usize = eager.series.iter().map(|s| s.chapters.len()).sum();
        assert_eq!(eager.series.len() as i64, pre_series);
        assert_eq!(eager.categories.len() as i64, pre_cats);
        assert_eq!(post_ch_total, pre_ch_total);
        // Verify re-save writes zero rows right after migration.
        assert_eq!(db.save(eager.clone()).unwrap(), 0);
        // Check SQLite integrity, FKs, schema version, and materialized counts.
        {
            let conn = db.open().unwrap();
            assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), LATEST);
            assert_eq!(conn.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
            assert_eq!(conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
            assert_eq!(conn.query_row("SELECT count(*) FROM marks", [], |r| r.get::<_, i64>(0)).unwrap(), pre_marks);
            assert_eq!(conn.query_row("SELECT count(*) FROM series_categories", [], |r| r.get::<_, i64>(0)).unwrap(), pre_sc_k0);
            assert_eq!(conn.query_row("SELECT count(*) FROM sent_categories", [], |r| r.get::<_, i64>(0)).unwrap(), pre_sc_k12);
            assert_eq!(conn.query_row("SELECT count(*) FROM chapters", [], |r| r.get::<_, i64>(0)).unwrap(), pre_ch_total as i64);
            let fk_issues = conn.prepare("PRAGMA foreign_key_check").unwrap().query_map([], |_| Ok(1i64)).unwrap().count();
            assert_eq!(fk_issues, 0);
            let mut stmt = conn.prepare("SELECT pos, chapter_count, unread_count FROM series ORDER BY pos").unwrap();
            for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).unwrap() {
                let (pos, cc, uc) = row.unwrap();
                let s = &eager.series[pos as usize];
                assert_eq!((cc as usize, uc as usize), (s.chapters.len(), s.stats().unread));
            }
        }
        db.checkpoint_and_close();
        let after_bytes = std::fs::metadata(&src).unwrap().len();

        let t_eager = Instant::now();
        let _ = Db::new(src.clone()).load().unwrap().unwrap();
        let eager_ms = t_eager.elapsed().as_secs_f64() * 1000.0;

        let t_partial = Instant::now();
        let partial = Db::new(src.clone()).load_lazy_non_library().unwrap().unwrap();
        let partial_ms = t_partial.elapsed().as_secs_f64() * 1000.0;
        let partial_loaded_ch: usize = partial.series.iter().filter(|s| s.chapters_loaded).map(|s| s.chapters.len()).sum();

        let t_lazy = Instant::now();
        let lazy = Db::new(src.clone()).load_lazy().unwrap().unwrap();
        let lazy_ms = t_lazy.elapsed().as_secs_f64() * 1000.0;
        assert!(lazy.series.iter().all(|s| !s.chapters_loaded && s.chapters.is_empty()));

        println!(
            "REAL_V11_OK before={}B after={}B mig_plus_eager={:.1}ms eager={:.1}ms lazy_non_lib={:.1}ms (loaded_ch={}/{}) lazy_all={:.1}ms series={} ch={}",
            before_bytes, after_bytes, mig_plus_eager_ms, eager_ms, partial_ms, partial_loaded_ch, pre_ch_total, lazy_ms, pre_series, pre_ch_total
        );
    }

    #[test]
    fn delta_upserts_decouple_sync_snapshots_and_hot_progress_writes() {
        let path = dir("l214-delta").join("library.db");
        let mut s = Series::new("1".into(), "S".into(), json!({ "url": "/big", "title": "Big" }));
        s.in_library = true;
        s.chapters = Arc::new((0..1000).rev().map(|i| json!({ "url": format!("/big/c{i}"), "name": format!("Ch.{i}"), "chapterNumber": i as f64 })).collect());
        let mut snap_marks = BTreeMap::new();
        for i in 0..1000 {
            let u = format!("/big/c{i}");
            s.marks.insert(u.clone(), true);
            snap_marks.insert(u, true);
        }
        s.bookmarks.insert("/big/c5".into());
        s.hidden_scanlators = vec!["ScanA".into(), "ScanB".into()];
        s.categories = vec![2];
        s.tracks = vec![Track { tracker: 1, library_id: 1, media_id: 2, url: "/t".into(), title: "Big".into(), last_read: 5.0, total: 1000, score: 8.5, status: 1, started: 0, finished: 0, private: false }];
        s.set_progress(Progress { chapter_url: "/big/c10".into(), chapter_name: "Ch.10".into(), page: 2, pages: 20, at: 1000 });
        s.sync = Some(Meta {
            sent: Snapshot {
                in_library: true,
                progress: Some(("/big/c10".into(), 2, 1000)),
                marks: snap_marks.clone(),
                bookmarks: ["/big/c5".into()].into(),
                categories: vec![2],
                category_orders: vec![1],
                tracks: s.tracks.clone(),
            },
        });
        s.sync1 = Some(Meta {
            sent: Snapshot {
                in_library: true,
                progress: Some(("/big/c10".into(), 2, 1000)),
                marks: snap_marks,
                bookmarks: ["/big/c5".into()].into(),
                categories: vec![2],
                category_orders: vec![1],
                tracks: s.tracks.clone(),
            },
        });
        s.reader = Some(ReaderPrefs { mode: "vertical".into(), ..Default::default() });
        let mut d = Data {
            categories: vec![
                Category { id: 2, name: "Reading".into(), order: 1, flags: 0, uid: 10, version: 1, modified: 0 },
                Category { id: 3, name: "Done".into(), order: 2, flags: 0, uid: 11, version: 1, modified: 0 },
            ],
            series: vec![s],
            ..Default::default()
        };

        let mut db = Db::new(path.clone());
        db.save(d.clone()).unwrap();

        // 0. No-op re-save touches zero SQLite rows.
        let c0 = db.open().unwrap().total_changes();
        assert_eq!(db.save(d.clone()).unwrap(), 0);
        assert_eq!(db.open().unwrap().total_changes() - c0, 0);

        // 1. Hot page flip updates only `series` + 1 `chapter_progress` row (not 6,000+ rows!).
        let c1 = db.open().unwrap().total_changes();
        d.series[0].set_progress(Progress { chapter_url: "/big/c10".into(), chapter_name: "Ch.10".into(), page: 3, pages: 20, at: 1001 });
        assert_eq!(db.save(d.clone()).unwrap(), 1);
        let flip_changes = db.open().unwrap().total_changes() - c1;
        assert_eq!(flip_changes, 2, "1 page flip must mutate only series + 1 chapter_progress row, got {flip_changes}");

        // 2. Single mark toggle updates only 1 `marks` row (+ 1 `unread_count` row if changed).
        let c2 = db.open().unwrap().total_changes();
        d.series[0].marks.insert("/big/c999".into(), false);
        assert_eq!(db.save(d.clone()).unwrap(), 1);
        let mark_changes = db.open().unwrap().total_changes() - c2;
        assert!(mark_changes <= 2, "1 mark toggle must mutate <=2 rows, got {mark_changes}");

        // 3. Updating sync snapshot touches only `marks(kind=1)` (1 row), never live or sync1!
        let c3 = db.open().unwrap().total_changes();
        d.series[0].sync.as_mut().unwrap().sent.marks.insert("/big/c1000".into(), true);
        assert_eq!(db.save(d.clone()).unwrap(), 1);
        let sync_changes = db.open().unwrap().total_changes() - c3;
        assert_eq!(sync_changes, 1, "1 sync mark change must mutate only 1 row, got {sync_changes}");

        // 4. Deleting marks, bookmarks, categories, tracks, hidden_scanlators, reader_prefs, and sync1 round-trips identically.
        d.series[0].marks.remove("/big/c0");
        d.series[0].bookmarks.remove("/big/c5");
        d.series[0].categories = vec![3];
        d.series[0].tracks.clear();
        d.series[0].hidden_scanlators.pop();
        d.series[0].reader = None;
        d.series[0].sync1 = None;
        db.save(d.clone()).unwrap();

        let mut verify_db = Db::new(path);
        let back = verify_db.load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&d));
        let (cc, uc): (i64, i64) = verify_db
            .open()
            .unwrap()
            .query_row("SELECT chapter_count, unread_count FROM series LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((cc as usize, uc as usize), (back.series[0].chapters.len(), back.series[0].stats().unread));
    }

    #[test]
    fn migration_3_drops_orphan_sent_category_rows() {
        let path = dir("mig3-orphans").join("library.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE categories (id INTEGER PRIMARY KEY, pos INTEGER NOT NULL UNIQUE, name TEXT NOT NULL, sort INTEGER NOT NULL UNIQUE, flags INTEGER NOT NULL, uid INTEGER NOT NULL, version INTEGER NOT NULL);
             CREATE TABLE series_categories (key TEXT NOT NULL, kind INTEGER NOT NULL, pos INTEGER NOT NULL, category INTEGER NOT NULL, PRIMARY KEY (key, kind, pos)) WITHOUT ROWID;
             CREATE TABLE setting_items (key TEXT NOT NULL, sub TEXT NOT NULL, pos INTEGER NOT NULL, value, PRIMARY KEY (key, sub, pos)) WITHOUT ROWID;
             INSERT INTO categories VALUES (1, 0, 'Keep', 0, 0, 1, 1);
             INSERT INTO categories VALUES (3, 1, 'Other', 2, 0, 2, 1);
             INSERT INTO series_categories VALUES ('s1', 0, 0, 0), ('s1', 0, 1, 1);
             INSERT INTO series_categories VALUES ('s1', 1, 0, 0), ('s1', 1, 1, 1);
             INSERT INTO series_categories VALUES ('s1', 2, 0, 2), ('s1', 2, 1, 1);",
        )
        .unwrap();
        // Order 1 was deleted, so 1 + 1 = 2 must NOT collide with real category id=3 or persist as orphan.
        conn.execute_batch(MIGRATIONS[3]).unwrap();
        let rows: Vec<(String, i64, i64)> = conn
            .prepare("SELECT key, kind, category FROM series_categories ORDER BY kind, category")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![("s1".into(), 0, 1), ("s1".into(), 1, 1), ("s1".into(), 2, 3)]);
    }

    #[test]
    fn corrupt_json_prefs_log_error_and_are_preserved_until_replaced() {
        let path = dir("corrupt-json").join("library.db");
        let mut db = Db::new(path.clone());
        db.save(Data::default()).unwrap();
        let corrupt = "{not-valid-json";
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('library_options', ?1)", params![corrupt]).unwrap();
            conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('trusted_extensions', ?1)", params![corrupt]).unwrap();
        }
        let mut loaded = db.load().unwrap().unwrap();
        let after = crate::diag::snapshot_text();
        assert!(after.contains("Corrupt JSON setting 'library_options'"), "corrupt library_options must record diagnostic error");
        assert!(after.contains("Corrupt JSON setting 'trusted_extensions'"), "corrupt trusted_extensions must record diagnostic error");
        assert!(db.preserved_secrets.contains_key("json:library_options"));
        assert!(db.preserved_secrets.contains_key("json:trusted_extensions"));

        // Unrelated setting save must preserve raw corrupt JSON on disk.
        loaded.prefs.theme = "yomi".into();
        db.save_groups(&loaded).unwrap();
        let conn = Connection::open(&path).unwrap();
        let raw_opts: String = conn.query_row("SELECT value FROM settings WHERE key = 'library_options'", [], |r| r.get(0)).unwrap();
        let raw_ext: String = conn.query_row("SELECT value FROM settings WHERE key = 'trusted_extensions'", [], |r| r.get(0)).unwrap();
        assert_eq!(raw_opts, corrupt);
        assert_eq!(raw_ext, corrupt);

        // Explicitly changing trusted_extensions replaces and clears its preserved entry.
        loaded.prefs.trusted_extensions.push("ext.ok".into());
        db.save_groups(&loaded).unwrap();
        assert!(!db.preserved_secrets.contains_key("json:trusted_extensions"));
        let replaced: String = conn.query_row("SELECT value FROM settings WHERE key = 'trusted_extensions'", [], |r| r.get(0)).unwrap();
        assert_eq!(replaced, r#"["ext.ok"]"#);
    }

    #[test]
    fn negative_progress_and_opt_integers_are_clamped_safely() {
        let path = dir("neg-ints").join("library.db");
        let mut db = Db::new(path.clone());
        let mut d = data();
        d.series[0].progress = Some(Progress { chapter_url: "/a/1".into(), chapter_name: "Ch.1".into(), page: 1, pages: 10, at: 5 });
        let mut m = Meta::default();
        m.sent.progress = Some(("/a/1".into(), 1, 5));
        d.series[0].sync = Some(m);
        db.save(d).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute("UPDATE series SET read_page = -7, read_pages = -2", []).unwrap();
            conn.execute("UPDATE sent SET read_page = -3 WHERE kind = 1", []).unwrap();
            conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('host_heap_mb', -128)", []).unwrap();
        }
        let loaded = Db::new(path).load().unwrap().unwrap();
        let p = loaded.series[0].progress.as_ref().unwrap();
        assert_eq!((p.page, p.pages), (0, 0));
        assert_eq!(loaded.series[0].sync.as_ref().unwrap().sent.progress.as_ref().unwrap().1, 0);
        assert_eq!(loaded.prefs.host_heap_mb, None);
    }

    #[test]
    fn migration_6_handles_orphan_keys_and_colliding_category_names() {
        let path = dir("mig6-edge").join("library.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE series (key TEXT PRIMARY KEY, in_library INTEGER NOT NULL DEFAULT 0, source TEXT NOT NULL DEFAULT '', read_at INTEGER);
             CREATE TABLE categories (id INTEGER PRIMARY KEY, pos INTEGER NOT NULL UNIQUE, name TEXT NOT NULL, sort INTEGER NOT NULL UNIQUE, flags INTEGER NOT NULL, uid INTEGER NOT NULL, version INTEGER NOT NULL, modified INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE series_categories (key TEXT NOT NULL, kind INTEGER NOT NULL, pos INTEGER NOT NULL, category INTEGER NOT NULL, PRIMARY KEY (key, kind, pos)) WITHOUT ROWID;
             INSERT INTO series(key) VALUES ('s1');
             INSERT INTO categories VALUES (1, 0, 'Action', 0, 0, 0, 1, 0);
             INSERT INTO categories VALUES (2, 1, 'action', 1, 0, 0, 1, 0);
             INSERT INTO categories VALUES (3, 2, 'Action (2)', 2, 0, 0, 1, 0);
             INSERT INTO series_categories VALUES ('s1', 0, 0, 1), ('orphan', 0, 0, 1), ('orphan', 1, 0, 99), ('s1', 1, 0, 99);",
        )
        .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        super::migrations::dedup_category_names(&tx).unwrap();
        tx.execute_batch(MIGRATIONS[6]).unwrap();
        tx.commit().unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM categories ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names, vec!["Action", "action (2-1)", "Action (2)"]);
        assert_eq!(conn.query_row("SELECT count(*) FROM series_categories", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT count(*) FROM sent_categories", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn save_groups_and_subset_preserve_caches_when_closed() {
        let path = dir("closed-cache").join("library.db");
        let mut db = Db::new(path);
        let d = data();
        db.save(d.clone()).unwrap();
        assert!(!db.groups.is_empty() && !db.series.is_empty());
        let g_len = db.groups.len();
        let s_len = db.series.len();
        db.checkpoint_and_close();
        assert!(db.save_groups(&d).is_err());
        assert_eq!(db.groups.len(), g_len);
        assert!(db.save_subset(Some(&d), vec![(0, d.series[0].clone())]).is_err());
        assert_eq!(db.groups.len(), g_len);
        assert_eq!(db.series.len(), s_len);
    }

    fn schema_snapshot(conn: &Connection) -> Vec<(String, String, Option<String>)> {
        conn.prepare("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn each_real_migration_step_rolls_back_cleanly_on_failure() {
        let d = dir("mig-rollback");
        let work = d.join("work.db");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/layout2.db"), &work).unwrap();
        let mut conn = Connection::open(&work).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), FIRST);

        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let from = FIRST + i as i64;
            let to = from + 1;
            let before_schema = schema_snapshot(&conn);

            // Execute the real migration + injected failure inside a transaction, then abort.
            let fail_path = d.join(format!("fail-v{to}.db"));
            let _ = std::fs::remove_file(&fail_path);
            drop(conn);
            std::fs::copy(&work, &fail_path).unwrap();
            {
                let mut fconn = Connection::open(&fail_path).unwrap();
                let res = (|| -> Res<()> {
                    let tx = fconn.transaction()?;
                    tx.execute_batch(sql)?;
                    tx.pragma_update(None, "user_version", to)?;
                    tx.execute_batch("SELECT * FROM __rollback_probe_missing__;")?;
                    tx.commit()?;
                    Ok(())
                })();
                assert!(res.is_err(), "step {from}->{to} rollback probe must fail");
                assert_eq!(fconn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), from, "user_version rolled back for {from}->{to}");
                assert_eq!(schema_snapshot(&fconn), before_schema, "schema rolled back cleanly for {from}->{to}");
                let qc: String = fconn.query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
                assert_eq!(qc, "ok", "quick_check ok after rollback {from}->{to}");
            }
            let _ = std::fs::remove_file(&fail_path);

            // Now apply step cleanly to advance to the next version.
            conn = Connection::open(&work).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(sql).unwrap();
            tx.pragma_update(None, "user_version", to).unwrap();
            tx.commit().unwrap();
            assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), to);
        }

        // Test v10 -> v11 Rust normalization rollback too.
        let before_v11 = schema_snapshot(&conn);
        let fail_v11 = d.join("fail-v11.db");
        let _ = std::fs::remove_file(&fail_v11);
        drop(conn);
        std::fs::copy(&work, &fail_v11).unwrap();
        {
            let mut fconn = Connection::open(&fail_v11).unwrap();
            fconn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            let res = (|| -> Res<()> {
                let tx = fconn.transaction()?;
                migrate_to_v11(&tx)?;
                tx.pragma_update(None, "user_version", LATEST)?;
                tx.execute_batch("SELECT * FROM __rollback_probe_missing__;")?;
                tx.commit()?;
                Ok(())
            })();
            let _ = fconn.pragma_update(None, "foreign_keys", "ON");
            assert!(res.is_err(), "v10->v11 rollback probe must fail");
            assert_eq!(fconn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), LATEST - 1);
            assert_eq!(schema_snapshot(&fconn), before_v11, "schema rolled back cleanly for v10->v11");
            let qc: String = fconn.query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
            assert_eq!(qc, "ok");
        }
        let _ = std::fs::remove_file(&fail_v11);

        // Commit v11 cleanly and confirm Db::load() succeeds with zero FK violations.
        let mut db = Db::new(work.clone());
        let loaded = db.load().unwrap().unwrap();
        assert_eq!(loaded.series.len(), 1);
        let fk: Option<String> = db.open().unwrap().query_row("PRAGMA foreign_key_check", [], |r| r.get(0)).ok();
        assert!(fk.is_none(), "expected zero FK violations, got {fk:?}");
        assert_eq!(db.open().unwrap().query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), LATEST);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore]
    fn bench_5k_series_save_load_and_hot_flip() {
        use std::time::Instant;
        let d = dir("bench-5k");
        let path = d.join("library.db");
        let mut data = Data::default();
        data.categories.push(Category { id: 1, name: "Reading".into(), order: 0, flags: 0, uid: 101, version: 1, modified: 1 });
        data.series.reserve(5_000);
        for i in 0..5_000usize {
            let mut s = Series::new(
                format!("{}", (i % 20) + 1),
                format!("Src{}", i % 20),
                json!({ "url": format!("/series/{i}"), "title": format!("Series Title {i}") }),
            );
            s.in_library = i < 1_000;
            s.added_at = 1_700_000_000_000 + i as i64;
            if s.in_library {
                s.categories.push(1);
                s.marks.insert(format!("/series/{i}/c0"), true);
                s.marks.insert(format!("/series/{i}/c1"), true);
                s.progress = Some(Progress {
                    chapter_url: format!("/series/{i}/c2"),
                    chapter_name: "Ch. 2".into(),
                    page: 3,
                    pages: 20,
                    at: 1_700_000_100_000 + i as i64,
                });
                s.chapter_progress.insert(format!("/series/{i}/c2"), ChapterProgress { page: 3, pages: 20 });
            }
            s.chapters = Arc::new(
                (0..20)
                    .rev()
                    .map(|c| json!({ "url": format!("/series/{i}/c{c}"), "name": format!("Ch. {c}"), "chapterNumber": c as f64 }))
                    .collect(),
            );
            data.series.push(s);
        }

        let mut db = Db::new(path.clone());
        let t0 = Instant::now();
        let initial_writes = db.save(data.clone()).unwrap();
        let initial_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let bytes = std::fs::metadata(&path).unwrap().len();

        let t1 = Instant::now();
        let c0 = db.open().unwrap().total_changes();
        let noop_writes = db.save(data.clone()).unwrap();
        let noop_changes = db.open().unwrap().total_changes() - c0;
        let noop_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let c1 = db.open().unwrap().total_changes();
        let mut flipped = data.series[0].clone();
        flipped.set_progress(Progress {
            chapter_url: "/series/0/c2".into(),
            chapter_name: "Ch. 2".into(),
            page: 4,
            pages: 20,
            at: 1_700_000_999_999,
        });
        let t2 = Instant::now();
        let subset_writes = db.save_subset(None, vec![(0, flipped)]).unwrap();
        let subset_changes = db.open().unwrap().total_changes() - c1;
        let subset_ms = t2.elapsed().as_secs_f64() * 1000.0;
        drop(db);

        let mut eager_db = Db::new(path.clone());
        let t3 = Instant::now();
        let eager = eager_db.load().unwrap().unwrap();
        let eager_ms = t3.elapsed().as_secs_f64() * 1000.0;
        let eager_ch: usize = eager.series.iter().map(|s| s.chapters.len()).sum();
        drop(eager_db);

        let mut lazy_db = Db::new(path.clone());
        let t4 = Instant::now();
        let lazy = lazy_db.load_lazy_non_library().unwrap().unwrap();
        let lazy_ms = t4.elapsed().as_secs_f64() * 1000.0;
        let lazy_ch: usize = lazy.series.iter().map(|s| s.chapters.len()).sum();
        let t5 = Instant::now();
        let qc: String = lazy_db.open().unwrap().query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
        let qc_ms = t5.elapsed().as_secs_f64() * 1000.0;
        drop(lazy_db);

        println!(
            "BENCH_5K series=5000 (1000 lib) total_ch=100000 db_mb={:.2} initial_save={:.1}ms({}w) noop={:.1}ms({}w/{}chg) subset_flip={:.2}ms({}w/{}chg) load_eager={:.1}ms({}ch) load_lazy={:.1}ms({}ch) quick_check={}({:.1}ms)",
            bytes as f64 / (1024.0 * 1024.0),
            initial_ms, initial_writes,
            noop_ms, noop_writes, noop_changes,
            subset_ms, subset_writes, subset_changes,
            eager_ms, eager_ch,
            lazy_ms, lazy_ch,
            qc, qc_ms,
        );
        assert_eq!(noop_writes, 0);
        assert_eq!(noop_changes, 0);
        assert_eq!(subset_changes, 2, "hot single-page flip must touch only series + chapter_progress");
        assert_eq!(eager_ch, 100_000);
        assert_eq!(lazy_ch, 20_000);
        assert_eq!(qc, "ok");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dedup_category_names_resolves_multi_collisions_and_encode_chapter_is_lossless() {
        let d = dir("dedup-cats-ch");
        let path = d.join("cats.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE categories(id INTEGER PRIMARY KEY, pos INTEGER NOT NULL, name TEXT NOT NULL, sort INTEGER NOT NULL, flags INTEGER NOT NULL, uid INTEGER NOT NULL, version INTEGER NOT NULL, modified INTEGER NOT NULL);
             INSERT INTO categories VALUES
               (1, 0, 'Action', 0, 0, 0, 0, 0),
               (2, 1, 'action', 1, 0, 0, 0, 0),
               (3, 2, 'Action (2)', 2, 0, 0, 0, 0),
               (4, 3, 'Action (2-1)', 3, 0, 0, 0, 0);",
        ).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        super::migrations::dedup_category_names(&tx).unwrap();
        tx.execute_batch("CREATE UNIQUE INDEX categories_name_nocase ON categories(name COLLATE NOCASE);").unwrap();
        tx.commit().unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM categories ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names[1], "action (2-2)");

        for sample in [
            json!({ "url": "/c1", "__raw__": 42 }),
            json!({}),
            json!({ "__kuroyomi_no_url__": "literal" }),
            json!(["array", 1, true]),
            json!(99),
        ] {
            let row = super::series_io::encode_chapter(&sample);
            let out = super::series_io::decode_chapter(row.url, row.name, row.chapter_number, row.scanlator, row.date_upload, row.memo, row.extra).unwrap();
            assert_eq!(out, sample, "lossless round-trip failed for {sample}");
        }
        drop(conn);
        let _ = std::fs::remove_dir_all(&d);
    }
