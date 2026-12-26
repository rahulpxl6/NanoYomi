//! Reading history, Timeline events, session stats, and library/history undo snapshots.

use super::*;

/// How long a removal can be undone
const UNDO_FOR: Duration = Duration::from_secs(8);

impl Store {
    pub fn read_events(&self, limit: usize, cx: &gpui::App) -> gpui::Task<Vec<ReadEvent>> {
        let db = self.db.clone();
        cx.background_executor().spawn(async move {
            db.read_events_ro(limit)
        })
    }

    pub fn remove_history_selection(
        &mut self,
        ids: &[i64],
        timeline: bool,
        keys: &std::collections::HashSet<(String, String)>,
        cx: &mut Context<Self>,
    ) -> bool {
        // Flush any coalesced event before deleting so the snapshot reflects latest state.
        self.flush_read_event();
        let deleted_events = if ids.is_empty() {
            vec![]
        } else {
            match self.db.snapshot_and_delete_read_events(ids.to_vec()) {
                Ok(ev) => ev,
                Err(e) => {
                    tracing::warn!(target: "store", "could not snapshot/delete read events: {e}");
                    return false;
                }
            }
        };
        let at = now_ms();
        let merged_keys = self.merged_target_keys();
        let mut dropped = false;
        let mut removed_any = !deleted_events.is_empty();
        self.history_events_undo.extend(deleted_events);
        for series in &mut self.data.series {
            if series.progress.is_none() { continue }
            let key = (series.source.clone(), series.url().to_string());
            if keys.contains(&key) && let Some(entry) = take_progress(series, at, timeline) {
                dropped |= !Self::keep_series(series, &merged_keys);
                self.history_undo.push(entry);
                self.dirty_series_keys.insert(key);
                removed_any = true;
            }
        }
        if dropped {
            self.data.series.retain(|s| Self::keep_series(s, &merged_keys));
            self.series_dirty_all = true;
        }
        if removed_any {
            if !keys.is_empty() {
                self.save_soon(cx);
            }
            self.schedule_undo_dismiss(cx);
        }
        cx.notify();
        true
    }

    pub fn record_session(&self, source: &str, url: &str, seconds: u64, pages: u64, chapters: u64) {
        if self.data.prefs.incognito || (seconds == 0 && pages == 0 && chapters == 0) {
            return;
        }
        let day = crate::manga::ymd(now_ms());
        let key = format!("{source}\u{1}{url}");
        // Routed strictly through the single-writer actor FIFO — zero detached thread races.
        self.db.record_session(day, key, seconds, pages, chapters);
    }

    pub fn session_stats(&self, cx: &gpui::App) -> gpui::Task<Vec<SessionStat>> {
        let db = self.db.clone();
        cx.background_executor().spawn(async move {
            db.session_stats_ro()
        })
    }


    pub fn library_undo(&self) -> &[Series] {
        &self.library_undo
    }

    pub fn remove_from_library(&mut self, source: &str, url: &str, cx: &mut Context<Self>) {
        let now = now_ms();
        let removed = self.edit_series(cx, |series| {
            let s = series.iter_mut().find(|s| s.source == source && s.url() == url && s.in_library)?;
            let old = s.clone();
            s.in_library = false;
            s.added_at = now;
            Some(old)
        });
        let Some(old) = removed else { return };
        self.library_undo.push(old);
        let stamp = Instant::now();
        self.library_undo_at = stamp;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |s, cx| {
                if s.library_undo_at == stamp {
                    s.dismiss_library_undo(cx);
                }
            });
        })
        .detach();
    }

    pub fn undo_library_removal(&mut self, cx: &mut Context<Self>) {
        let removed = std::mem::take(&mut self.library_undo);
        self.edit_series(cx, |series| restore_removed(series, removed));
    }

    pub(super) fn take_library_undo_deletes(&mut self) -> Vec<(String, String, String)> {
        let removed = std::mem::take(&mut self.library_undo);
        if !self.data.prefs.auto_delete_on_remove || removed.is_empty() {
            return vec![];
        }
        let excluded = self.data.prefs.auto_delete_excluded_cats.clone();
        removed
            .into_iter()
            .filter(|s| excluded.is_empty() || !s.categories.iter().any(|c| excluded.contains(c)))
            .map(|s| (s.source.clone(), s.source_name.clone(), s.title().to_string()))
            .collect()
    }

    pub fn dismiss_library_undo(&mut self, cx: &mut Context<Self>) {
        let dirs_to_delete = self.take_library_undo_deletes();
        if !dirs_to_delete.is_empty() {
            spawn_bg("undo-auto-delete", move || {
                for (id, name, title) in dirs_to_delete {
                    crate::downloads::delete_series_by_name(&id, &name, &title);
                }
            });
        }
        cx.notify();
    }

    pub fn history_undo_count(&self) -> usize {
        if !self.history_undo.is_empty() {
            self.history_undo.len()
        } else {
            self.history_events_undo.len()
        }
    }

    pub fn remove_from_history(&mut self, source: &str, url: &str, cx: &mut Context<Self>) {
        self.flush_read_event();
        let at = now_ms();
        if let Some(entry) =
            self.edit_series(cx, |series| clear_progress_for(series, source, url, at))
        {
            self.history_undo.push(entry);
            self.schedule_undo_dismiss(cx);
        }
    }

    /// Clears reading progress and Timeline events, keeping snapshots of both for Undo.
    /// Returns `false` (leaving series progress untouched) if snapshotting/clearing Timeline events fails.
    pub fn clear_history(&mut self, cx: &mut Context<Self>) -> bool {
        self.flush_read_event();
        let events = match self.db.snapshot_and_clear_read_events() {
            Ok(snap) => snap,
            Err(e) => {
                tracing::error!(target: "store", "could not snapshot/clear read events: {e}");
                return false;
            }
        };
        let at = now_ms();
        let cleared = self.edit_series(cx, |series| clear_all_progress(series, at));
        let any = !cleared.is_empty() || !events.is_empty();
        self.history_undo.extend(cleared);
        self.history_events_undo.extend(events);
        if any {
            self.schedule_undo_dismiss(cx);
        }
        true
    }

    /// Restores series progress and Timeline events from the current Undo snapshot without overwriting newer reading progress.
    pub fn undo_history(&mut self, cx: &mut Context<Self>) {
        if self.history_undo.is_empty() && self.history_events_undo.is_empty() {
            return;
        }
        let saved_events = std::mem::take(&mut self.history_events_undo);
        if !saved_events.is_empty()
            && let Err(e) = self.db.restore_read_events(saved_events.clone())
        {
            tracing::error!(target: "store", "could not restore read events on undo: {e}");
            self.history_events_undo = saved_events;
        }
        let saved = std::mem::take(&mut self.history_undo);
        if !saved.is_empty() {
            self.edit_series(cx, |series| restore_progress_entries(series, saved));
        } else {
            cx.notify();
        }
    }

    pub fn dismiss_history_undo(&mut self, cx: &mut Context<Self>) {
        if !self.history_undo.is_empty() || !self.history_events_undo.is_empty() {
            self.history_undo.clear();
            self.history_events_undo.clear();
            cx.notify();
        }
    }

    fn schedule_undo_dismiss(&mut self, cx: &mut Context<Self>) {
        self.history_undo_gen = self.history_undo_gen.wrapping_add(1);
        let stamp = self.history_undo_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |s, cx| {
                if s.history_undo_gen == stamp {
                    s.dismiss_history_undo(cx);
                }
            });
        })
        .detach();
    }

}

#[derive(Clone)]
pub enum HistoryEntry {
    /// Series stays in `data.series`, so only progress fields are kept for Undo.
    Progress {
        source: String,
        url: String,
        progress: Progress,
        chapter_progress: std::collections::BTreeMap<String, ChapterProgress>,
        cleared_at: i64,
    },
    /// Series will be dropped by `Series::kept`, so keep the full record to re-insert on Undo.
    Dropped(Box<Series>),
}

fn take_history_entry(s: &mut Series, at: i64) -> Option<HistoryEntry> {
    take_progress(s, at, false)
}

pub(super) fn take_progress(s: &mut Series, at: i64, timeline: bool) -> Option<HistoryEntry> {
    let progress = s.progress.clone()?;
    let chapter_progress = s.chapter_progress.clone();
    let prev_cleared_at = s.history_cleared_at;
    if timeline {
        s.progress = None;
        s.chapter_progress.remove(&progress.chapter_url);
    } else {
        s.clear_progress();
    }
    s.history_cleared_at = prev_cleared_at.max(at).max(progress.at);
    if s.kept() {
        Some(HistoryEntry::Progress {
            source: s.source.clone(),
            url: s.url().to_string(),
            progress,
            chapter_progress,
            cleared_at: prev_cleared_at,
        })
    } else {
        let mut snapshot = s.clone();
        snapshot.progress = Some(progress);
        snapshot.chapter_progress = chapter_progress;
        snapshot.history_cleared_at = prev_cleared_at;
        Some(HistoryEntry::Dropped(Box::new(snapshot)))
    }
}

pub(crate) fn clear_progress_for(
    series: &mut [Series],
    source: &str,
    url: &str,
    at: i64,
) -> Option<HistoryEntry> {
    series
        .iter_mut()
        .find(|s| s.source == source && s.url() == url)
        .and_then(|s| take_history_entry(s, at))
}

pub(crate) fn clear_all_progress(series: &mut [Series], at: i64) -> Vec<HistoryEntry> {
    series
        .iter_mut()
        .filter_map(|s| take_history_entry(s, at))
        .collect()
}

pub(crate) fn restore_removed(series: &mut Vec<Series>, removed: Vec<Series>) {
    for mut old in removed {
        match series.iter_mut().find(|s| s.source == old.source && s.url() == old.url()) {
            Some(s) => {
                s.in_library = true;
                s.added_at = old.added_at;
            }
            None => {
                // The removal may already have been synced, so send the series again
                for meta in [&mut old.sync, &mut old.sync1].into_iter().flatten() {
                    meta.sent.in_library = false;
                }
                series.push(old);
            }
        }
    }
}

pub(crate) fn restore_progress_entries(series: &mut Vec<Series>, saved: Vec<HistoryEntry>) {
    for entry in saved {
        let (source, url, progress, chapter_progress, cleared_at, dropped) = match entry {
            HistoryEntry::Progress {
                source,
                url,
                progress,
                chapter_progress,
                cleared_at,
            } => (source, url, progress, chapter_progress, cleared_at, None),
            HistoryEntry::Dropped(mut old) => {
                let Some(progress) = old.progress.take() else {
                    continue;
                };
                let chapter_progress = std::mem::take(&mut old.chapter_progress);
                let cleared_at = old.history_cleared_at;
                (
                    old.source.clone(),
                    old.url().to_string(),
                    progress,
                    chapter_progress,
                    cleared_at,
                    Some(old),
                )
            }
        };
        match series
            .iter_mut()
            .find(|s| s.source == source && s.url() == url)
        {
            Some(s) if s.progress.is_none() => {
                s.progress = Some(progress);
                s.chapter_progress = chapter_progress;
                s.history_cleared_at = cleared_at;
            }
            Some(_) => {} // read again after clearing; keep the newer progress
            None => {
                if let Some(mut old) = dropped {
                    old.progress = Some(progress);
                    old.chapter_progress = chapter_progress;
                    old.history_cleared_at = cleared_at;
                    series.push(*old);
                }
            }
        }
    }
}
