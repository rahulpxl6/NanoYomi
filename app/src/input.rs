//! Single-line and multiline text field with IME, grapheme-cluster navigation,
//! undo/redo, horizontal/vertical scrolling, and `AltGr` compatibility.

use crate::{theme, u};
use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, ClipboardKind, ContentMask, Context, DispatchPhase, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Pixels, Point, Render, ScrollEvent, ShapedLine,
    SharedString, StatefulInteractiveElement, Style, Styled, Subscription, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, canvas, div, fill, point, prelude::FluentBuilder, px, relative, rgb, size,
};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

pub enum InputEvent {
    Submit,
}

/// Emitted on `Tab` when `TextInput::accept_tab` is enabled.
pub struct TabComplete;

const MAX_UNDO: usize = 128;
const MAX_UNDO_BYTES: usize = 2 * 1024 * 1024;

fn clamp_char_boundary(text: &str, byte_offset: usize) -> usize {
    let mut i = byte_offset.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn offset_from_utf16(text: &str, offset_utf16: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;
    for ch in text.chars() {
        if utf16_count >= offset_utf16 {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }
    utf8_offset
}

fn offset_to_utf16(text: &str, offset_utf8: usize) -> usize {
    let target = clamp_char_boundary(text, offset_utf8);
    let mut utf16_offset = 0;
    let mut utf8_count = 0;
    for ch in text.chars() {
        if utf8_count >= target {
            break;
        }
        utf8_count += ch.len_utf8();
        utf16_offset += ch.len_utf16();
    }
    utf16_offset
}

fn range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    offset_to_utf16(text, range.start)..offset_to_utf16(text, range.end)
}

fn range_from_utf16(text: &str, range_utf16: &Range<usize>) -> Range<usize> {
    let a = offset_from_utf16(text, range_utf16.start);
    let b = offset_from_utf16(text, range_utf16.end);
    a.min(b)..a.max(b)
}

/// Joins pasted multi-line text with spaces for single-line fields while stripping control chars.
fn sanitize_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            if !out.is_empty() {
                pending_space = true;
            }
        } else if c == '\n' {
            if !out.is_empty() {
                pending_space = true;
            }
        } else if !c.is_control() {
            if pending_space {
                if !out.ends_with(' ') && c != ' ' {
                    out.push(' ');
                }
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

fn sanitize_multiline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else if c == '\n' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

fn valid_range(text: &str, range: &Option<Range<usize>>) -> Option<Range<usize>> {
    range
        .clone()
        .filter(|r| r.start <= r.end && r.end <= text.len() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
}

fn normalize_numeric_char(c: char) -> char {
    match c {
        '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
        _ => c,
    }
}

/// Returns the byte offset of the previous grapheme cluster boundary before `byte`.
fn prev_grapheme(text: &str, byte: usize) -> usize {
    let pos = clamp_char_boundary(text, byte);
    if pos == 0 {
        return 0;
    }
    text[..pos]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(i, _)| i)
}

/// Returns the byte offset of the next grapheme cluster boundary after `byte`.
fn next_grapheme(text: &str, byte: usize) -> usize {
    let pos = clamp_char_boundary(text, byte);
    if pos >= text.len() {
        return text.len();
    }
    text[pos..]
        .grapheme_indices(true)
        .nth(1)
        .map_or(text.len(), |(i, _)| pos + i)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punct,
}

fn grapheme_class(g: &str) -> CharClass {
    if g.chars().all(char::is_whitespace) {
        CharClass::Space
    } else if g.chars().any(|c| c.is_alphanumeric() || c == '_') {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

fn prev_word_boundary(text: &str, byte: usize) -> usize {
    let pos = clamp_char_boundary(text, byte);
    if pos == 0 {
        return 0;
    }
    let graphemes: Vec<(usize, &str)> = text[..pos].grapheme_indices(true).collect();
    let mut i = graphemes.len();
    while i > 0 && grapheme_class(graphemes[i - 1].1) == CharClass::Space {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let cls = grapheme_class(graphemes[i - 1].1);
    while i > 0 && grapheme_class(graphemes[i - 1].1) == cls {
        i -= 1;
    }
    graphemes[i].0
}

fn next_word_boundary(text: &str, byte: usize) -> usize {
    let pos = clamp_char_boundary(text, byte);
    if pos >= text.len() {
        return text.len();
    }
    let graphemes: Vec<(usize, &str)> = text[pos..].grapheme_indices(true).collect();
    let mut i = 0;
    while i < graphemes.len() && grapheme_class(graphemes[i].1) == CharClass::Space {
        i += 1;
    }
    if i >= graphemes.len() {
        return text.len();
    }
    let cls = grapheme_class(graphemes[i].1);
    while i < graphemes.len() && grapheme_class(graphemes[i].1) == cls {
        i += 1;
    }
    graphemes.get(i).map_or(text.len(), |(off, _)| pos + *off)
}

fn word_range_at(text: &str, byte: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let pos = clamp_char_boundary(text, byte).min(text.len());
    let all: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
    if all.is_empty() {
        return 0..0;
    }
    let ix = all
        .iter()
        .position(|(off, g)| pos >= *off && pos < *off + g.len())
        .unwrap_or(all.len() - 1);
    let cls = grapheme_class(all[ix].1);
    let mut s = ix;
    while s > 0 && grapheme_class(all[s - 1].1) == cls {
        s -= 1;
    }
    let mut e = ix + 1;
    while e < all.len() && grapheme_class(all[e].1) == cls {
        e += 1;
    }
    let start = all[s].0;
    let end = all.get(e).map_or(text.len(), |(off, _)| *off);
    start..end
}

fn line_range_at(text: &str, byte: usize, multiline: bool) -> Range<usize> {
    if !multiline {
        return 0..text.len();
    }
    let pos = clamp_char_boundary(text, byte);
    let start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
    start..end
}

/// Returns true when a keystroke represents Windows `AltGr` (`Ctrl+Alt` without `platform`).
fn is_alt_gr(control: bool, alt: bool, platform: bool) -> bool {
    cfg!(windows) && control && alt && !platform
}

struct InputBuf<'a> {
    text: &'a mut String,
    /// O(1) UTF-8 byte offset of caret.
    cursor: &'a mut usize,
    /// O(1) UTF-8 byte offset of selection anchor.
    anchor: &'a mut Option<usize>,
    marked_range: &'a mut Option<Range<usize>>,
    numeric: bool,
    decimal: bool,
    secret: bool,
    multiline: bool,
    read_only: bool,
}

impl InputBuf<'_> {
    fn caret(&self) -> usize {
        clamp_char_boundary(self.text, *self.cursor)
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let a = clamp_char_boundary(self.text, (*self.anchor)?);
        let b = self.caret();
        (a != b).then_some((a.min(b), a.max(b)))
    }

    fn selected_range(&self) -> Range<usize> {
        match self.selection() {
            Some((a, b)) => a..b,
            None => {
                let c = self.caret();
                c..c
            }
        }
    }

    fn selection_reversed(&self) -> bool {
        self.anchor.is_some_and(|a| clamp_char_boundary(self.text, a) > self.caret())
    }

    fn valid_marked_range(&self) -> Option<Range<usize>> {
        valid_range(self.text, self.marked_range)
    }

    fn set_selected_byte_range(&mut self, range: Range<usize>, reversed: bool) {
        let a = clamp_char_boundary(self.text, range.start);
        let b = clamp_char_boundary(self.text, range.end);
        let (start, end) = (a.min(b), a.max(b));
        if start == end {
            *self.cursor = start;
            *self.anchor = None;
        } else if reversed {
            *self.anchor = Some(end);
            *self.cursor = start;
        } else {
            *self.anchor = Some(start);
            *self.cursor = end;
        }
    }

    fn filter_numeric(&self, s: &str, replace_range: &Range<usize>) -> String {
        if self.decimal {
            let mut has_dot = self.text[..replace_range.start].contains('.') || self.text[replace_range.end..].contains('.');
            s.chars()
                .map(|c| match normalize_numeric_char(c) {
                    ',' | '，' | '．' | '。' => '.',
                    other => other,
                })
                .filter(|&c| {
                    if c.is_ascii_digit() {
                        true
                    } else if c == '.' && !has_dot {
                        has_dot = true;
                        true
                    } else {
                        false
                    }
                })
                .collect()
        } else if self.numeric {
            s.chars().map(normalize_numeric_char).filter(char::is_ascii_digit).collect()
        } else {
            s.to_string()
        }
    }

    fn text_for_range(&self, range_utf16: Range<usize>, adjusted_range: &mut Option<Range<usize>>) -> Option<String> {
        if self.secret {
            return None;
        }
        let range = range_from_utf16(self.text, &range_utf16);
        *adjusted_range = Some(range_to_utf16(self.text, &range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(&self) -> UTF16Selection {
        UTF16Selection {
            range: range_to_utf16(self.text, &self.selected_range()),
            reversed: self.selection_reversed(),
        }
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>) {
        let r = range_from_utf16(self.text, &range_utf16);
        self.set_selected_byte_range(r, false);
    }

    #[cfg(test)]
    fn marked_text_range(&self) -> Option<Range<usize>> {
        self.valid_marked_range().map(|r| range_to_utf16(self.text, &r))
    }

    fn unmark_text(&mut self) -> bool {
        let marked = self.valid_marked_range();
        *self.marked_range = None;
        let Some(m) = marked else { return false };
        if !self.read_only && (self.numeric || self.decimal) {
            let raw = self.text[m.clone()].to_string();
            let filtered = self.filter_numeric(&raw, &m);
            if filtered != raw {
                self.text.replace_range(m.clone(), &filtered);
                let cursor = m.start + filtered.len();
                self.set_selected_byte_range(cursor..cursor, false);
            }
        }
        true
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str) -> bool {
        if self.read_only {
            return false;
        }
        let had_marked = self.valid_marked_range();
        let clean = if self.multiline { sanitize_multiline(text) } else { sanitize_single_line(text) };
        if !text.is_empty() && clean.is_empty() {
            return false;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| range_from_utf16(self.text, r))
            .or_else(|| had_marked.clone())
            .unwrap_or_else(|| self.selected_range());
        let inserted = if self.numeric || self.decimal { self.filter_numeric(&clean, &range) } else { clean };
        if (self.numeric || self.decimal) && !text.is_empty() && inserted.is_empty() && had_marked.is_none() && range_utf16.is_none() {
            return false;
        }
        self.text.replace_range(range.clone(), &inserted);
        *self.marked_range = None;
        let cursor = range.start + inserted.len();
        self.set_selected_byte_range(cursor..cursor, false);
        true
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) -> bool {
        if self.read_only {
            return false;
        }
        let had_marked = self.valid_marked_range();
        let clean = if self.multiline { sanitize_multiline(new_text) } else { sanitize_single_line(new_text) };
        if !new_text.is_empty() && clean.is_empty() {
            return false;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| range_from_utf16(self.text, r))
            .or(had_marked)
            .unwrap_or_else(|| self.selected_range());
        self.text.replace_range(range.clone(), &clean);
        if !clean.is_empty() {
            *self.marked_range = Some(range.start..range.start + clean.len());
        } else {
            *self.marked_range = None;
        }
        let sel = if let Some(rel) = new_selected_range_utf16 {
            let insertion_start_utf16 = offset_to_utf16(self.text, range.start);
            let inserted_len_utf16 = clean.encode_utf16().count();
            let rel_start = rel.start.min(inserted_len_utf16);
            let rel_end = rel.end.min(inserted_len_utf16);
            let (a, b) = (rel_start.min(rel_end), rel_start.max(rel_end));
            range_from_utf16(self.text, &(insertion_start_utf16 + a..insertion_start_utf16 + b))
        } else {
            let end = range.start + clean.len();
            end..end
        };
        self.set_selected_byte_range(sel, false);
        true
    }
}

#[derive(Clone)]
struct ParaLayout {
    byte_start: usize,
    byte_end: usize,
    y: f32,
    height: f32,
    wrapped: Arc<WrappedLine>,
}

#[derive(Clone)]
struct CachedLayout {
    shown: String,
    line_height: Pixels,
    wrap_width: Pixels,
    single: Option<ShapedLine>,
    paras: Vec<ParaLayout>,
    total_height: f32,
}

impl CachedLayout {
    fn caret_rect(&self, shown_byte: usize, height: Pixels) -> (f32, f32, f32) {
        let lh = f32::from(self.line_height).max(1.);
        if let Some(line) = &self.single {
            let x = f32::from(line.x_for_index(shown_byte.min(line.len())));
            return (x, 0., f32::from(height).min(lh));
        }
        if let Some(para) = self
            .paras
            .iter()
            .find(|p| shown_byte >= p.byte_start && shown_byte <= p.byte_end)
            .or_else(|| self.paras.last())
        {
            let local = shown_byte.saturating_sub(para.byte_start).min(para.wrapped.len());
            if let Some(pos) = para.wrapped.position_for_index(local, self.line_height) {
                return (f32::from(pos.x), para.y + f32::from(pos.y), lh);
            }
            return (0., para.y, lh);
        }
        (0., 0., lh)
    }

    fn hit_test(&self, rel: Point<Pixels>) -> usize {
        if let Some(line) = &self.single {
            return line.closest_index_for_x(rel.x);
        }
        if self.paras.is_empty() {
            return 0;
        }
        let y = f32::from(rel.y).max(0.);
        let para = self
            .paras
            .iter()
            .find(|p| y >= p.y && y < p.y + p.height)
            .unwrap_or_else(|| {
                if y < self.paras[0].y {
                    &self.paras[0]
                } else {
                    self.paras.last().expect("non-empty")
                }
            });
        let local_pos = point(rel.x.max(px(0.)), px((y - para.y).max(0.)));
        let local_ix = match para.wrapped.closest_index_for_position(local_pos, self.line_height) {
            Ok(i) | Err(i) => i,
        };
        (para.byte_start + local_ix).min(para.byte_end)
    }

    fn step_vertical(&self, shown_byte: usize, delta_rows: i32, preferred_x: f32) -> usize {
        let lh = f32::from(self.line_height).max(1.);
        let (_, cur_y, _) = self.caret_rect(shown_byte, self.line_height);
        let max_y = (self.total_height - lh * 0.5).max(0.);
        let target_y = (cur_y + lh * (delta_rows as f32) + lh * 0.25).clamp(0., max_y);
        self.hit_test(point(px(preferred_x.max(0.)), px(target_y)))
    }

    fn visual_line_range(&self, shown_byte: usize) -> Range<usize> {
        let Some(para) = self
            .paras
            .iter()
            .find(|p| shown_byte >= p.byte_start && shown_byte <= p.byte_end)
        else {
            return 0..self.shown.len();
        };
        let (_, cur_y, _) = self.caret_rect(shown_byte, self.line_height);
        let row_mid = (cur_y - para.y + f32::from(self.line_height) * 0.25).max(0.);
        let start = match para.wrapped.closest_index_for_position(point(px(0.), px(row_mid)), self.line_height) {
            Ok(i) | Err(i) => i,
        };
        let far_x = self.wrap_width.max(px(10_000.));
        let end = match para.wrapped.closest_index_for_position(point(far_x, px(row_mid)), self.line_height) {
            Ok(i) | Err(i) => i,
        };
        let a = (para.byte_start + start).min(para.byte_end);
        let b = (para.byte_start + end).min(para.byte_end);
        a.min(b)..a.max(b)
    }
}

pub struct TextInput {
    focus: FocusHandle,
    pub text: String,
    pub placeholder: SharedString,
    pub icon: bool,
    pub numeric: bool,
    pub decimal: bool,
    pub compact: bool,
    /// Shows dots instead of the text, for passwords.
    pub secret: bool,
    /// Allows selection & copying while blocking all edits.
    pub read_only: bool,
    /// When true, `Tab` emits `TabComplete` instead of leaving the field.
    pub accept_tab: bool,
    /// Allows newlines (`Enter` inserts `\n`, `Ctrl+Enter` submits).
    pub multiline: bool,
    /// Visible line count when `multiline` is true.
    pub lines_shown: usize,
    /// Never drawn, so it has no cursor to blink.
    unseen: bool,
    /// O(1) UTF-8 byte offset of caret.
    cursor: usize,
    /// O(1) UTF-8 byte offset of selection anchor.
    anchor: Option<usize>,
    marked_range: Option<Range<usize>>,
    undo: Vec<(String, usize, Option<usize>)>,
    redo: Vec<(String, usize, Option<usize>)>,
    dragging: bool,
    blink_on: bool,
    blink_gen: u64,
    blink_task: Option<gpui::Task<()>>,
    focus_wired: bool,
    _focus_subs: Vec<Subscription>,
    scroll_x: f32,
    scroll_y: f32,
    preferred_x: Option<f32>,
    last_layout: Option<CachedLayout>,
    last_bounds: Option<Bounds<Pixels>>,
    last_font: Option<(gpui::Font, Pixels)>,
    pending_scroll_into_view: bool,
}

impl EventEmitter<InputEvent> for TextInput {}
impl EventEmitter<TabComplete> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        TextInput {
            focus: cx.focus_handle(),
            text: String::new(),
            placeholder: placeholder.into(),
            icon: true,
            numeric: false,
            decimal: false,
            compact: false,
            secret: false,
            read_only: false,
            accept_tab: false,
            multiline: false,
            lines_shown: 4,
            unseen: false,
            cursor: 0,
            anchor: None,
            marked_range: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dragging: false,
            blink_on: true,
            blink_gen: 0,
            blink_task: None,
            focus_wired: false,
            _focus_subs: Vec::new(),
            scroll_x: 0.,
            scroll_y: 0.,
            preferred_x: None,
            last_layout: None,
            last_bounds: None,
            last_font: None,
            pending_scroll_into_view: false,
        }
    }

    /// Holds what is typed into a list that has no field of its own, while `focus` has the keyboard.
    pub fn unseen(focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        TextInput { focus, unseen: true, ..Self::new("", cx) }
    }

    /// The text with what's still being composed underlined, for a list that draws it itself.
    pub fn composed(&self) -> gpui::Div {
        let marked = valid_range(&self.text, &self.marked_range).unwrap_or(0..0);
        let part = |range: Range<usize>| div().flex_none().child(self.text[range].to_string());
        div()
            .flex()
            .child(part(0..marked.start))
            .child(part(marked.clone()).border_b_1().border_color(rgb(theme::text())))
            .child(part(marked.end..self.text.len()))
    }

    fn ensure_focus_subs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_wired || self.unseen {
            return;
        }
        self.focus_wired = true;
        let handle = self.focus.clone();
        let on_in = cx.on_focus(&handle, window, |this, _, cx| {
            this.reset_blink(cx);
            cx.notify();
        });
        let on_out = cx.on_blur(&handle, window, |this, window, cx| {
            this.blink_task = None;
            this.blink_on = true;
            this.blink_gen = this.blink_gen.wrapping_add(1);
            this.dragging = false;
            if this.buf().unmark_text() {
                window.notify_text_input_changed(&this.focus);
            }
            cx.notify();
        });
        self._focus_subs.push(on_in);
        self._focus_subs.push(on_out);
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_focus_subs(window, cx);
        self.focus.focus(window, cx);
        self.reset_blink(cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        let before = (!self.text.is_empty()).then(|| (self.text.clone(), self.caret(), self.anchor));
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
        self.marked_range = None;
        self.scroll_x = 0.;
        self.scroll_y = 0.;
        self.preferred_x = None;
        if let Some(snap) = before {
            self.push_undo_snapshot(snap);
        }
        cx.notify();
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let raw = text.into();
        let next = if self.multiline { sanitize_multiline(&raw) } else { sanitize_single_line(&raw) };
        self.cursor = if self.read_only { 0 } else { next.len() };
        self.text = next;
        self.anchor = None;
        self.marked_range = None;
        self.undo.clear();
        self.redo.clear();
        self.scroll_x = 0.;
        self.scroll_y = 0.;
        self.preferred_x = None;
        self.pending_scroll_into_view = !self.read_only && !self.text.is_empty();
        cx.notify();
    }

    pub fn set_secret(&mut self, secret: bool) {
        self.secret = secret;
        if secret {
            self.undo.clear();
            self.redo.clear();
        }
    }

    pub fn is_composing(&self) -> bool {
        valid_range(&self.text, &self.marked_range).is_some()
    }

    fn push_undo_snapshot(&mut self, snap: (String, usize, Option<usize>)) {
        if self.secret || self.read_only || snap.0 == self.text {
            return;
        }
        if self.undo.last().is_none_or(|last| last.0 != snap.0) {
            self.undo.push(snap);
            let mut total_bytes: usize = self.undo.iter().map(|u| u.0.len()).sum();
            while self.undo.len() > MAX_UNDO || (self.undo.len() > 1 && total_bytes > MAX_UNDO_BYTES) {
                total_bytes = total_bytes.saturating_sub(self.undo.remove(0).0.len());
            }
        }
        self.redo.clear();
    }

    fn buf(&mut self) -> InputBuf<'_> {
        InputBuf {
            text: &mut self.text,
            cursor: &mut self.cursor,
            anchor: &mut self.anchor,
            marked_range: &mut self.marked_range,
            numeric: self.numeric,
            decimal: self.decimal,
            secret: self.secret,
            multiline: self.multiline,
            read_only: self.read_only,
        }
    }

    /// Drives the 2 Hz cursor blink with a timer instead of a per-frame display animation.
    fn reset_blink(&mut self, cx: &mut Context<Self>) {
        if self.unseen {
            return;
        }
        self.blink_on = true;
        self.blink_gen = self.blink_gen.wrapping_add(1);
        let stamp = self.blink_gen;
        self.blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.blink_gen != stamp {
                            return false;
                        }
                        this.blink_on = !this.blink_on;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn caret(&self) -> usize {
        clamp_char_boundary(&self.text, self.cursor)
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let a = clamp_char_boundary(&self.text, self.anchor?);
        let b = self.caret();
        (a != b).then_some((a.min(b), a.max(b)))
    }

    /// What's drawn, which is dots for a secret (preserving newlines in multiline secrets).
    fn shown(&self) -> String {
        if self.secret {
            self.text.chars().map(|c| if self.multiline && c == '\n' { '\n' } else { '•' }).collect()
        } else {
            self.text.clone()
        }
    }

    fn text_byte_to_shown_byte(&self, byte_offset: usize) -> usize {
        let clamped = clamp_char_boundary(&self.text, byte_offset);
        if self.secret {
            self.text[..clamped].chars().count() * '•'.len_utf8()
        } else {
            clamped
        }
    }

    fn shown_byte_to_text_byte(&self, shown: &str, shown_byte: usize) -> usize {
        let clamped = clamp_char_boundary(shown, shown_byte);
        if self.secret {
            let chars = shown[..clamped].chars().count();
            self.text.char_indices().nth(chars).map_or(self.text.len(), |(i, _)| i)
        } else {
            clamp_char_boundary(&self.text, clamped)
        }
    }

    fn byte_at_point(&self, pos: Point<Pixels>) -> usize {
        if self.text.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return self.text.len();
        };
        if layout.shown != self.shown() {
            return self.caret();
        }
        let rel = if self.multiline {
            point(pos.x - bounds.left(), pos.y - bounds.top() + px(self.scroll_y))
        } else {
            point(pos.x - bounds.left() + px(self.scroll_x), pos.y - bounds.top())
        };
        let shown_ix = layout.hit_test(rel);
        self.shown_byte_to_text_byte(&layout.shown, shown_ix)
    }

    fn move_to(&mut self, next: usize, extend: bool) {
        let next = clamp_char_boundary(&self.text, next);
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret());
            }
            self.cursor = next;
            if self.anchor == Some(self.cursor) {
                self.anchor = None;
            }
        } else {
            self.cursor = next;
            self.anchor = None;
        }
        self.pending_scroll_into_view = true;
    }

    fn ensure_caret_visible(&mut self) {
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return;
        };
        let shown_caret = self.text_byte_to_shown_byte(self.caret());
        let (cx_px, cy_px, ch_px) = layout.caret_rect(shown_caret, bounds.size.height);
        if self.multiline {
            let vh = f32::from(bounds.size.height).max(1.);
            let max_y = (layout.total_height - vh).max(0.);
            if cy_px < self.scroll_y {
                self.scroll_y = cy_px;
            } else if cy_px + ch_px > self.scroll_y + vh {
                self.scroll_y = cy_px + ch_px - vh;
            }
            self.scroll_y = self.scroll_y.clamp(0., max_y);
        } else if let Some(line) = &layout.single {
            let vw = f32::from(bounds.size.width).max(1.);
            let pad = 6.0f32.min(vw * 0.25);
            let max_x = (f32::from(line.width()) - vw + 4.).max(0.);
            if cx_px < self.scroll_x + pad {
                self.scroll_x = cx_px - pad;
            } else if cx_px > self.scroll_x + vw - pad {
                self.scroll_x = cx_px - vw + pad;
            }
            self.scroll_x = self.scroll_x.clamp(0., max_x);
        }
    }

    fn scroll_by(&mut self, dy: f32, cx: &mut Context<Self>) -> bool {
        if !self.multiline {
            return false;
        }
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return false;
        };
        let vh = f32::from(bounds.size.height).max(1.);
        let max_y = (layout.total_height - vh).max(0.);
        let next = (self.scroll_y + dy).clamp(0., max_y);
        if (next - self.scroll_y).abs() < 0.01 {
            return false;
        }
        self.scroll_y = next;
        cx.notify();
        true
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.text.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = None;
        self.pending_scroll_into_view = true;
        true
    }

    pub fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_focus_subs(window, cx);
        let k = &ev.keystroke;
        // On Windows, AltGr arrives as Ctrl+Alt; never intercept it as a shortcut.
        if is_alt_gr(k.modifiers.control, k.modifiers.alt, k.modifiers.platform) {
            return;
        }
        let cmd = k.modifiers.platform || (k.modifiers.control && !k.modifiers.alt);
        let shift = k.modifiers.shift;
        if let Some(marked) = valid_range(&self.text, &self.marked_range) {
            if !cmd {
                if k.key == "escape" {
                    let range_utf16 = range_to_utf16(&self.text, &marked);
                    self.replace_text_in_range(Some(range_utf16), "", window, cx);
                    cx.stop_propagation();
                }
                return;
            }
            let handled_cmd = matches!(
                (k.key.as_str(), shift),
                ("backspace", _)
                    | ("delete", _)
                    | ("left", _)
                    | ("right", _)
                    | ("home", _)
                    | ("end", _)
                    | ("enter", _)
                    | ("a", false)
                    | ("c", false)
                    | ("insert", false)
                    | ("x", false)
                    | ("v", false)
                    | ("z", _)
                    | ("y", false)
            );
            if !handled_cmd {
                return;
            }
            if self.buf().unmark_text() {
                window.notify_text_input_changed(&self.focus);
            }
        }
        self.cursor = self.caret();
        let mut edited = false;
        let mut clear_pref_x = true;
        let before = (!self.secret && !self.read_only).then(|| (self.text.clone(), self.caret(), self.anchor));

        match (k.key.as_str(), cmd, shift) {
            ("escape", false, _) => {
                if !self.text.is_empty() && !self.read_only {
                    self.text.clear();
                    self.cursor = 0;
                    self.anchor = None;
                    self.scroll_x = 0.;
                    self.scroll_y = 0.;
                    edited = true;
                } else {
                    // Let parent modals, palettes, or drawers handle Escape when empty/read-only.
                    return;
                }
            }
            ("backspace", true, _) if !self.read_only => {
                if self.delete_selection() {
                    edited = true;
                } else {
                    let at = self.caret();
                    let prev = prev_word_boundary(&self.text, at);
                    if prev < at {
                        self.text.replace_range(prev..at, "");
                        self.cursor = prev;
                        edited = true;
                    }
                }
            }
            ("backspace", false, _) if !self.read_only => {
                if self.delete_selection() {
                    edited = true;
                } else {
                    let at = self.caret();
                    let prev = prev_grapheme(&self.text, at);
                    if prev < at {
                        self.text.replace_range(prev..at, "");
                        self.cursor = prev;
                        edited = true;
                    }
                }
            }
            ("delete", true, _) if !self.read_only => {
                if self.delete_selection() {
                    edited = true;
                } else {
                    let at = self.caret();
                    let next = next_word_boundary(&self.text, at);
                    if next > at {
                        self.text.replace_range(at..next, "");
                        edited = true;
                    }
                }
            }
            ("delete", false, _) if !self.read_only => {
                if self.delete_selection() {
                    edited = true;
                } else {
                    let at = self.caret();
                    let next = next_grapheme(&self.text, at);
                    if next > at {
                        self.text.replace_range(at..next, "");
                        edited = true;
                    }
                }
            }
            ("left", false, false) => {
                if let Some((a, _)) = self.selection() {
                    self.move_to(a, false);
                } else {
                    let next = prev_grapheme(&self.text, self.caret());
                    self.move_to(next, false);
                }
            }
            ("right", false, false) => {
                if let Some((_, b)) = self.selection() {
                    self.move_to(b, false);
                } else {
                    let next = next_grapheme(&self.text, self.caret());
                    self.move_to(next, false);
                }
            }
            ("left", false, true) => {
                let next = prev_grapheme(&self.text, self.caret());
                self.move_to(next, true);
            }
            ("right", false, true) => {
                let next = next_grapheme(&self.text, self.caret());
                self.move_to(next, true);
            }
            ("left", true, sh) => {
                let next = prev_word_boundary(&self.text, self.caret());
                self.move_to(next, sh);
            }
            ("right", true, sh) => {
                let next = next_word_boundary(&self.text, self.caret());
                self.move_to(next, sh);
            }
            ("up", false, sh) if self.multiline => {
                clear_pref_x = false;
                let shown_now = self.shown();
                if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown_now) {
                    let shown_c = self.text_byte_to_shown_byte(self.caret());
                    let cur_x = layout.caret_rect(shown_c, layout.line_height).0;
                    let pref = self.preferred_x.unwrap_or(cur_x);
                    self.preferred_x = Some(pref);
                    let next_shown = layout.step_vertical(shown_c, -1, pref);
                    let next = self.shown_byte_to_text_byte(&layout.shown, next_shown);
                    self.move_to(next, sh);
                } else {
                    self.move_to(0, sh);
                }
            }
            ("down", false, sh) if self.multiline => {
                clear_pref_x = false;
                let shown_now = self.shown();
                if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown_now) {
                    let shown_c = self.text_byte_to_shown_byte(self.caret());
                    let cur_x = layout.caret_rect(shown_c, layout.line_height).0;
                    let pref = self.preferred_x.unwrap_or(cur_x);
                    self.preferred_x = Some(pref);
                    let next_shown = layout.step_vertical(shown_c, 1, pref);
                    let next = self.shown_byte_to_text_byte(&layout.shown, next_shown);
                    self.move_to(next, sh);
                } else {
                    self.move_to(self.text.len(), sh);
                }
            }
            ("home", false, sh) => {
                let next = if self.multiline {
                    let shown_now = self.shown();
                    if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown_now) {
                        let shown_c = self.text_byte_to_shown_byte(self.caret());
                        let r = layout.visual_line_range(shown_c);
                        self.shown_byte_to_text_byte(&layout.shown, r.start)
                    } else {
                        line_range_at(&self.text, self.caret(), true).start
                    }
                } else {
                    0
                };
                self.move_to(next, sh);
            }
            ("end", false, sh) => {
                let next = if self.multiline {
                    let shown_now = self.shown();
                    if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown_now) {
                        let shown_c = self.text_byte_to_shown_byte(self.caret());
                        let r = layout.visual_line_range(shown_c);
                        self.shown_byte_to_text_byte(&layout.shown, r.end)
                    } else {
                        line_range_at(&self.text, self.caret(), true).end
                    }
                } else {
                    self.text.len()
                };
                self.move_to(next, sh);
            }
            ("home", true, sh) => self.move_to(0, sh),
            ("end", true, sh) => self.move_to(self.text.len(), sh),
            ("tab", false, false) if self.accept_tab => {
                cx.emit(TabComplete);
                cx.stop_propagation();
                return;
            }
            ("enter", false, _) if self.multiline && !self.read_only => {
                self.delete_selection();
                let at = self.caret();
                self.text.insert(at, '\n');
                self.cursor = at + 1;
                edited = true;
            }
            ("enter", _, _) => {
                if !self.read_only {
                    cx.emit(InputEvent::Submit);
                }
                cx.stop_propagation();
                return;
            }
            ("a", true, false) => {
                if !self.text.is_empty() {
                    self.anchor = Some(0);
                    self.cursor = self.text.len();
                }
            }
            ("c", true, false) | ("insert", true, false) => {
                if !self.secret
                    && let Some((a, b)) = self.selection()
                {
                    cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_string(self.text[a..b].to_string()));
                }
                cx.stop_propagation();
                return;
            }
            ("x", true, false) if !self.read_only => {
                if !self.secret
                    && let Some((a, b)) = self.selection()
                {
                    cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_string(self.text[a..b].to_string()));
                    self.delete_selection();
                    edited = true;
                } else {
                    cx.stop_propagation();
                    return;
                }
            }
            ("v", true, false) | ("insert", false, true) if !self.read_only => {
                if let Some(t) = cx.read_clipboard(ClipboardKind::Standard).and_then(|c| c.text()) {
                    self.replace_text_in_range(None, &t, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            ("z", true, false) if !self.read_only && !self.secret => {
                let Some((text, cursor, anchor)) = self.undo.pop() else {
                    cx.stop_propagation();
                    return;
                };
                self.redo.push((self.text.clone(), self.caret(), self.anchor));
                self.text = text;
                self.cursor = clamp_char_boundary(&self.text, cursor);
                self.anchor = anchor.map(|a| clamp_char_boundary(&self.text, a));
                self.marked_range = None;
                self.pending_scroll_into_view = true;
                window.notify_text_input_changed(&self.focus);
                self.reset_blink(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            ("y", true, false) | ("z", true, true) if !self.read_only && !self.secret => {
                let Some((text, cursor, anchor)) = self.redo.pop() else {
                    cx.stop_propagation();
                    return;
                };
                self.undo.push((self.text.clone(), self.caret(), self.anchor));
                self.text = text;
                self.cursor = clamp_char_boundary(&self.text, cursor);
                self.anchor = anchor.map(|a| clamp_char_boundary(&self.text, a));
                self.marked_range = None;
                self.pending_scroll_into_view = true;
                window.notify_text_input_changed(&self.focus);
                self.reset_blink(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            _ => return,
        }
        if edited && let Some(snap) = before {
            self.push_undo_snapshot(snap);
        }
        if clear_pref_x {
            self.preferred_x = None;
        }
        if edited {
            self.pending_scroll_into_view = true;
            window.notify_text_input_changed(&self.focus);
        } else {
            window.notify_text_selection_changed(&self.focus);
        }
        self.reset_blink(cx);
        cx.stop_propagation();
        cx.notify();
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        self.buf().text_for_range(range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(self.buf().selected_text_range())
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.buf().set_selected_text_range(range_utf16);
        self.pending_scroll_into_view = true;
        window.notify_text_selection_changed(&self.focus);
        self.reset_blink(cx);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        valid_range(&self.text, &self.marked_range).map(|r| range_to_utf16(&self.text, &r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buf().unmark_text();
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let snap = (!self.secret).then(|| (self.text.clone(), self.caret(), self.anchor));
        if self.buf().replace_text_in_range(range, text) {
            if let Some(s) = snap {
                self.push_undo_snapshot(s);
            }
            self.preferred_x = None;
            self.pending_scroll_into_view = true;
            self.reset_blink(cx);
            window.notify_text_input_changed(&self.focus);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let snap = (self.marked_range.is_none() && !self.secret).then(|| (self.text.clone(), self.caret(), self.anchor));
        if self.buf().replace_and_mark_text_in_range(range, new_text, new_selected_range) {
            if let Some(s) = snap {
                self.push_undo_snapshot(s);
            }
            self.preferred_x = None;
            self.pending_scroll_into_view = true;
            self.reset_blink(cx);
            window.notify_text_input_changed(&self.focus);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let rects = self.selection_bounds_for_range(range_utf16, element_bounds, window, cx);
        rects.first().copied()
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        if self.text.is_empty() {
            return vec![Bounds::new(element_bounds.origin, size(px(0.), window.line_height().min(element_bounds.size.height)))];
        }
        let range_utf8 = range_from_utf16(&self.text, &range_utf16);
        let shown_start = self.text_byte_to_shown_byte(range_utf8.start);
        let shown_end = self.text_byte_to_shown_byte(range_utf8.end);
        let shown = self.shown();
        let line_height = window.line_height();
        let lh = f32::from(line_height).max(1.);
        if self.multiline {
            if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown) {
                let mut out = Vec::new();
                for para in &layout.paras {
                    let ov_s = shown_start.max(para.byte_start);
                    let ov_e = shown_end.min(para.byte_end);
                    let is_caret = shown_start == shown_end && shown_start >= para.byte_start && shown_start <= para.byte_end;
                    if is_caret || ov_s < ov_e || (shown_start < para.byte_start && shown_end > para.byte_end) {
                        let ls = ov_s.saturating_sub(para.byte_start).min(para.wrapped.len());
                        let le = ov_e.saturating_sub(para.byte_start).min(para.wrapped.len());
                        let p0 = para.wrapped.position_for_index(ls, line_height).unwrap_or_default();
                        let p1 = para.wrapped.position_for_index(le, line_height).unwrap_or(p0);
                        let r0 = (f32::from(p0.y) / lh).round() as usize;
                        let r1 = (f32::from(p1.y) / lh).round() as usize;
                        for row in r0..=r1 {
                            let top = element_bounds.top() + px(para.y + row as f32 * lh - self.scroll_y);
                            let left = if row == r0 { element_bounds.left() + p0.x } else { element_bounds.left() };
                            let right = if row == r1 { element_bounds.left() + p1.x } else { element_bounds.right() };
                            out.push(Bounds::from_corners(point(left, top), point(right.max(left), top + line_height)));
                        }
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
            // Multiline fallback when cached layout is absent/stale: shape paragraphs with wrap_width & scroll_y.
            let (font, font_size) = self.last_font.clone().unwrap_or_else(|| {
                let style = window.text_style();
                (style.font(), style.font_size.to_pixels(window.rem_size()))
            });
            let wrap_w = element_bounds.size.width.max(px(16.));
            let mut y = 0.0f32;
            let mut offset = 0usize;
            for seg in shown.split('\n') {
                let seg_end = offset + seg.len();
                let run = TextRun {
                    len: seg.len().max(1),
                    font: font.clone(),
                    color: rgb(theme::text()).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let s = if seg.is_empty() { SharedString::from(" ") } else { SharedString::from(seg.to_owned()) };
                let wrapped = window
                    .text_system()
                    .shape_text(s, font_size, &[run], Some(wrap_w), None)
                    .ok()
                    .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)));
                let h = wrapped.as_ref().map_or(lh, |w| f32::from(w.size(line_height).height).max(lh));
                if shown_start >= offset && shown_start <= seg_end {
                    let local = shown_start.saturating_sub(offset);
                    let pos = wrapped.as_ref().and_then(|w| w.position_for_index(local.min(w.len()), line_height)).unwrap_or_default();
                    let top = element_bounds.top() + px(y + f32::from(pos.y) - self.scroll_y);
                    return vec![Bounds::new(point(element_bounds.left() + pos.x, top), size(px(0.), line_height))];
                }
                y += h;
                offset = seg_end + 1;
            }
            return vec![Bounds::new(element_bounds.origin, size(px(0.), line_height))];
        }
        if let Some(layout) = self.last_layout.as_ref().filter(|l| l.shown == shown)
            && let Some(line) = &layout.single
        {
            let x0 = line.x_for_index(shown_start.min(line.len())) - px(self.scroll_x);
            let x1 = line.x_for_index(shown_end.min(line.len())) - px(self.scroll_x);
            return vec![Bounds::from_corners(
                point(element_bounds.left() + x0, element_bounds.top()),
                point(element_bounds.left() + x1, element_bounds.bottom()),
            )];
        }
        let (font, font_size) = self.last_font.clone().unwrap_or_else(|| {
            let style = window.text_style();
            (style.font(), style.font_size.to_pixels(window.rem_size()))
        });
        let run = TextRun {
            len: shown.len(),
            font,
            color: rgb(theme::text()).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(SharedString::from(shown), font_size, &[run], None);
        let x0 = line.x_for_index(shown_start.min(line.len())) - px(self.scroll_x);
        let x1 = line.x_for_index(shown_end.min(line.len())) - px(self.scroll_x);
        vec![Bounds::from_corners(
            point(element_bounds.left() + x0, element_bounds.top()),
            point(element_bounds.left() + x1, element_bounds.bottom()),
        )]
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        if self.text.is_empty() {
            return Some(0);
        }
        let layout = self.last_layout.as_ref()?;
        let shown = self.shown();
        if layout.shown != shown {
            return None;
        }
        let rel = if self.multiline {
            gpui::point(line_point.x, line_point.y + px(self.scroll_y))
        } else {
            gpui::point(line_point.x + px(self.scroll_x), line_point.y)
        };
        let shown_idx = layout.hit_test(rel);
        let text_idx = self.shown_byte_to_text_byte(&shown, shown_idx);
        Some(offset_to_utf16(&self.text, text_idx))
    }
}

/// Lets the input method type into an unseen `input`, showing its candidates here.
pub fn ime_hook(input: Entity<TextInput>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let focus = input.read(cx).focus.clone();
            window.handle_input(&focus, ElementInputHandler::new(bounds, input), cx);
        },
    )
    .absolute()
    .size_full()
}

struct TextFieldElement {
    input: Entity<TextInput>,
}

struct TextPrepaint {
    layout: CachedLayout,
    empty: bool,
    font: gpui::Font,
    font_size: Pixels,
    scroll_x: f32,
    scroll_y: f32,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
    needs_focus_wire: bool,
}

fn build_runs(
    len: usize,
    offset_in_full: usize,
    marked_in_shown: Option<(usize, usize)>,
    font: &gpui::Font,
    color: Hsla,
) -> Vec<TextRun> {
    let base = TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let Some((ms, me)) = marked_in_shown else {
        return vec![base];
    };
    let seg_end = offset_in_full + len;
    let ov_s = ms.max(offset_in_full).saturating_sub(offset_in_full);
    let ov_e = me.min(seg_end).saturating_sub(offset_in_full);
    if ov_s >= ov_e {
        return vec![base];
    }
    vec![
        TextRun { len: ov_s, ..base.clone() },
        TextRun {
            len: ov_e - ov_s,
            underline: Some(UnderlineStyle {
                color: Some(color),
                thickness: px(1.),
                wavy: false,
            }),
            ..base.clone()
        },
        TextRun { len: len - ov_e, ..base },
    ]
    .into_iter()
    .filter(|r| r.len > 0)
    .collect()
}

impl Element for TextFieldElement {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (multiline, rows) = {
            let input = self.input.read(cx);
            (input.multiline, input.lines_shown.max(2) as f32)
        };
        style.size.height = if multiline { window.line_height() * rows } else { window.line_height() }.into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let focused = input.focus.is_focused(window);
        let empty = input.text.is_empty();
        let shown = input.shown();
        let style = window.text_style();
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let lh = f32::from(line_height).max(1.);
        let highlight: Hsla = rgb(theme::accent()).into();
        let marked_in_shown = if !empty {
            valid_range(&input.text, &input.marked_range).and_then(|m| {
                let s = input.text_byte_to_shown_byte(m.start);
                let e = input.text_byte_to_shown_byte(m.end);
                (s < e).then_some((s, e))
            })
        } else {
            None
        };
        let wrap_width = bounds.size.width.max(px(16.));
        let mut scroll_x = input.scroll_x;
        let mut scroll_y = input.scroll_y;
        let needs_focus_wire = !input.focus_wired && !input.unseen;
        let color = if empty {
            Hsla::from(rgb(theme::faint()))
        } else {
            Hsla::from(rgb(theme::text()))
        };

        if input.multiline {
            let display_str = if empty { input.placeholder.to_string() } else { shown.clone() };
            let mut paras = Vec::new();
            let mut y = 0.0f32;
            let mut offset = 0usize;
            for seg in display_str.split('\n') {
                let para_len = seg.len();
                let (shape_str, runs) = if para_len == 0 {
                    (
                        SharedString::from(" "),
                        vec![TextRun {
                            len: 1,
                            font: font.clone(),
                            color: Hsla::transparent_black(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                    )
                } else {
                    (
                        SharedString::from(seg.to_owned()),
                        build_runs(para_len, offset, if empty { None } else { marked_in_shown }, &font, color),
                    )
                };
                let wrapped = Arc::new(
                    window
                        .text_system()
                        .shape_text(shape_str, font_size, &runs, Some(wrap_width), None)
                        .ok()
                        .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)))
                        .unwrap_or_default(),
                );
                let height = f32::from(wrapped.size(line_height).height).max(lh);
                paras.push(ParaLayout {
                    byte_start: offset,
                    byte_end: offset + para_len,
                    y,
                    height,
                    wrapped,
                });
                y += height;
                offset += para_len + 1;
            }
            let total_height = y.max(lh);
            let max_y = (total_height - f32::from(bounds.size.height)).max(0.);
            let layout = CachedLayout {
                shown,
                line_height,
                wrap_width,
                single: None,
                paras,
                total_height,
            };
            if input.pending_scroll_into_view && !empty {
                let sc = input.text_byte_to_shown_byte(input.caret());
                let (_, cy, ch) = layout.caret_rect(sc, bounds.size.height);
                let vh = f32::from(bounds.size.height).max(1.);
                if cy < scroll_y {
                    scroll_y = cy;
                } else if cy + ch > scroll_y + vh {
                    scroll_y = cy + ch - vh;
                }
            }
            scroll_y = scroll_y.clamp(0., max_y);

            let mut cursor = None;
            let mut selection = Vec::new();
            if empty {
                if focused && input.blink_on {
                    cursor = Some(fill(
                        Bounds::new(point(bounds.left(), bounds.top() + u(2.)), size(u(2.), u(16.).min(line_height))),
                        highlight,
                    ));
                }
            } else if let Some((a, b)) = input.selection() {
                let sa = input.text_byte_to_shown_byte(a);
                let sb = input.text_byte_to_shown_byte(b);
                for para in &layout.paras {
                    let ov_s = sa.max(para.byte_start);
                    let ov_e = sb.min(para.byte_end);
                    if ov_s < ov_e || (sa < para.byte_start && sb > para.byte_end) {
                        let ls = ov_s.saturating_sub(para.byte_start).min(para.wrapped.len());
                        let le = ov_e.saturating_sub(para.byte_start).min(para.wrapped.len());
                        let p0 = para.wrapped.position_for_index(ls, line_height).unwrap_or_default();
                        let p1 = para.wrapped.position_for_index(le, line_height).unwrap_or(p0);
                        let r0 = (f32::from(p0.y) / lh).round() as usize;
                        let r1 = (f32::from(p1.y) / lh).round() as usize;
                        if r0 == r1 {
                            let top = bounds.top() + px(para.y + f32::from(p0.y) - scroll_y);
                            let x1 = p0.x;
                            let x2 = p1.x.max(x1 + u(4.));
                            selection.push(fill(
                                Bounds::from_corners(point(bounds.left() + x1, top), point(bounds.left() + x2, top + line_height)),
                                highlight.opacity(0.35),
                            ));
                        } else {
                            for row in r0..=r1 {
                                let ry = row as f32 * lh;
                                let top = bounds.top() + px(para.y + ry - scroll_y);
                                let left = if row == r0 { bounds.left() + p0.x } else { bounds.left() };
                                let right = if row == r1 {
                                    bounds.left() + p1.x.max(u(4.))
                                } else {
                                    bounds.right()
                                };
                                selection.push(fill(
                                    Bounds::from_corners(point(left, top), point(right, top + line_height)),
                                    highlight.opacity(0.35),
                                ));
                            }
                        }
                    }
                }
            } else if focused && input.blink_on {
                let sc = input.text_byte_to_shown_byte(input.caret());
                let (cx_px, cy_px, _) = layout.caret_rect(sc, bounds.size.height);
                let top = bounds.top() + px(cy_px - scroll_y) + u(2.);
                cursor = Some(fill(
                    Bounds::new(point(bounds.left() + px(cx_px), top), size(u(2.), u(16.).min(line_height))),
                    highlight,
                ));
            }
            return TextPrepaint {
                layout,
                empty,
                font,
                font_size,
                scroll_x: 0.,
                scroll_y,
                cursor,
                selection,
                needs_focus_wire,
            };
        }

        let display_text = if empty { input.placeholder.clone() } else { SharedString::from(shown.clone()) };
        let line = (!display_text.is_empty()).then(|| {
            let runs = if empty {
                vec![TextRun {
                    len: display_text.len(),
                    font: font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }]
            } else {
                build_runs(display_text.len(), 0, marked_in_shown, &font, color)
            };
            window.text_system().shape_line(display_text, font_size, &runs, None)
        });
        let max_x = line
            .as_ref()
            .filter(|_| !empty)
            .map_or(0., |l| (f32::from(l.width()) - f32::from(bounds.size.width) + 4.).max(0.));
        if input.pending_scroll_into_view && !empty
            && let Some(l) = &line
        {
            let cx_px = f32::from(l.x_for_index(input.text_byte_to_shown_byte(input.caret()).min(l.len())));
            let vw = f32::from(bounds.size.width).max(1.);
            let pad = 6.0f32.min(vw * 0.25);
            if cx_px < scroll_x + pad {
                scroll_x = cx_px - pad;
            } else if cx_px > scroll_x + vw - pad {
                scroll_x = cx_px - vw + pad;
            }
        }
        scroll_x = scroll_x.clamp(0., max_x);

        let caret_h = u(18.).min(bounds.size.height);
        let caret_top = bounds.top() + (bounds.size.height - caret_h) / 2.;
        let (selection, cursor) = if empty {
            let caret = (focused && input.blink_on).then(|| {
                fill(Bounds::new(point(bounds.left(), caret_top), size(u(2.), caret_h)), highlight)
            });
            (vec![], caret)
        } else if let Some((a, b)) = input.selection() {
            let sel_s = input.text_byte_to_shown_byte(a);
            let sel_e = input.text_byte_to_shown_byte(b);
            let quad = line.as_ref().map(|l| {
                fill(
                    Bounds::from_corners(
                        point(bounds.left() + l.x_for_index(sel_s.min(l.len())) - px(scroll_x), bounds.top()),
                        point(bounds.left() + l.x_for_index(sel_e.min(l.len())) - px(scroll_x), bounds.bottom()),
                    ),
                    highlight.opacity(0.35),
                )
            });
            (quad.into_iter().collect(), None)
        } else {
            let caret = (focused && input.blink_on).then(|| {
                let x = line
                    .as_ref()
                    .map_or(px(0.), |l| l.x_for_index(input.text_byte_to_shown_byte(input.caret()).min(l.len())))
                    - px(scroll_x);
                fill(Bounds::new(point(bounds.left() + x, caret_top), size(u(2.), caret_h)), highlight)
            });
            (vec![], caret)
        };
        let layout = CachedLayout {
            shown,
            line_height,
            wrap_width,
            single: (!empty).then_some(line).flatten(),
            paras: Vec::new(),
            total_height: lh,
        };
        // Keep placeholder line painted even when empty.
        let mut prepaint = TextPrepaint {
            layout,
            empty,
            font,
            font_size,
            scroll_x,
            scroll_y: 0.,
            cursor,
            selection,
            needs_focus_wire,
        };
        if empty {
            prepaint.layout.single = line_for_empty_placeholder(&mut prepaint, window, input.placeholder.clone(), color);
        }
        prepaint
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus.clone();
        let multiline = self.input.read(cx).multiline;
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        if multiline {
            let hitbox = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
            let e = self.input.clone();
            window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    let delta = ev.delta.pixel_delta(px(36.), window.viewport_size());
                    let consumed = e.update(cx, |inp, cx| inp.scroll_by(-f32::from(delta.y), cx));
                    if consumed {
                        cx.stop_propagation();
                    }
                }
            });
        }

        let lh = prepaint.layout.line_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for selection in prepaint.selection.drain(..) {
                window.paint_quad(selection);
            }
            if multiline {
                for para in &prepaint.layout.paras {
                    let top = bounds.top() + px(para.y - prepaint.scroll_y);
                    let bottom = top + px(para.height);
                    if bottom < bounds.top() || top > bounds.bottom() {
                        continue;
                    }
                    let para_bounds = Bounds::new(point(bounds.left(), top), size(bounds.size.width, px(para.height)));
                    let _ = para.wrapped.paint(
                        point(bounds.left(), top),
                        lh,
                        TextAlign::Left,
                        Some(para_bounds),
                        window,
                        cx,
                    );
                }
            } else if let Some(line) = &prepaint.layout.single {
                let _ = line.paint(
                    point(bounds.left() - px(prepaint.scroll_x), bounds.top()),
                    lh,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        });

        let mut layout = prepaint.layout.clone();
        if prepaint.empty && !multiline {
            layout.single = None;
        }
        let font = prepaint.font.clone();
        let font_size = prepaint.font_size;
        let sx = prepaint.scroll_x;
        let sy = prepaint.scroll_y;
        let needs_wire = prepaint.needs_focus_wire;
        self.input.update(cx, |input, _| {
            input.last_layout = Some(layout);
            input.last_bounds = Some(bounds);
            input.last_font = Some((font, font_size));
            input.scroll_x = sx;
            input.scroll_y = sy;
            input.pending_scroll_into_view = false;
        });
        if needs_wire {
            let e = self.input.clone();
            window.defer(cx, move |window, cx| {
                e.update(cx, |inp, cx| inp.ensure_focus_subs(window, cx));
            });
        }
    }
}

fn line_for_empty_placeholder(
    prepaint: &mut TextPrepaint,
    window: &mut Window,
    placeholder: SharedString,
    color: Hsla,
) -> Option<ShapedLine> {
    if placeholder.is_empty() {
        return None;
    }
    let run = TextRun {
        len: placeholder.len(),
        font: prepaint.font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    Some(window.text_system().shape_line(placeholder, prepaint.font_size, &[run], None))
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        div()
            .id("input")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.focus(window, cx);
                if this.buf().unmark_text() {
                    window.notify_text_input_changed(&this.focus);
                }
                let hit = this.byte_at_point(ev.position);
                match ev.click_count {
                    2 => {
                        if this.secret {
                            this.anchor = (!this.text.is_empty()).then_some(0);
                            this.cursor = this.text.len();
                        } else {
                            let r = word_range_at(&this.text, hit);
                            this.anchor = (r.start != r.end).then_some(r.start);
                            this.cursor = r.end;
                        }
                        this.dragging = false;
                    }
                    3 => {
                        let r = line_range_at(&this.text, hit, this.multiline);
                        this.anchor = (r.start != r.end).then_some(r.start);
                        this.cursor = r.end;
                        this.dragging = false;
                    }
                    _ => {
                        if ev.modifiers.shift {
                            if this.anchor.is_none() {
                                this.anchor = Some(this.caret());
                            }
                            this.cursor = hit;
                        } else {
                            this.cursor = hit;
                            this.anchor = Some(hit);
                            this.dragging = true;
                        }
                    }
                }
                this.preferred_x = None;
                this.ensure_caret_visible();
                window.notify_text_selection_changed(&this.focus);
                this.reset_blink(cx);
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.dragging && ev.pressed_button == Some(MouseButton::Left) {
                    this.cursor = this.byte_at_point(ev.position);
                    this.ensure_caret_visible();
                    window.notify_text_selection_changed(&this.focus);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.dragging = false;
                if this.anchor == Some(this.caret()) {
                    this.anchor = None;
                }
                cx.notify();
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.dragging = false;
                if this.anchor == Some(this.caret()) {
                    this.anchor = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
            }))
            .when(self.multiline, |d| {
                d.py(u(8.))
                    .px(u(12.))
                    .rounded(u(10.))
                    .items_start()
                    .overflow_hidden()
            })
            .when(!self.multiline, |d| {
                d.h(u(if self.compact { crate::ui::BTN_H } else { crate::ui::CTRL_H }))
                    .px(u(if self.compact { 12. } else { crate::ui::CTRL_H / 2. }))
                    .rounded(u(if self.compact { crate::ui::BTN_H / 2. } else { crate::ui::CTRL_H / 2. }))
                    .items_center()
            })
            .border_1()
            .border_color(rgb(if focused { theme::mix(theme::line(), theme::text(), 0.35) } else { theme::line() }))
            .bg(rgb(theme::mix(theme::bg(), theme::surface(), 0.45)))
            .flex()
            .gap_2()
            .cursor_text()
            .children(self.icon.then(crate::search_icon))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .when(!self.multiline, |d| d.items_center())
                    .overflow_hidden()
                    .child(TextFieldElement { input: cx.entity() }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestState {
        text: String,
        cursor: usize,
        anchor: Option<usize>,
        marked_range: Option<Range<usize>>,
        numeric: bool,
        decimal: bool,
        secret: bool,
        multiline: bool,
        read_only: bool,
    }

    impl TestState {
        fn new(text: &str) -> Self {
            TestState {
                cursor: text.len(),
                text: text.to_string(),
                anchor: None,
                marked_range: None,
                numeric: false,
                decimal: false,
                secret: false,
                multiline: false,
                read_only: false,
            }
        }

        fn buf(&mut self) -> InputBuf<'_> {
            InputBuf {
                text: &mut self.text,
                cursor: &mut self.cursor,
                anchor: &mut self.anchor,
                marked_range: &mut self.marked_range,
                numeric: self.numeric,
                decimal: self.decimal,
                secret: self.secret,
                multiline: self.multiline,
                read_only: self.read_only,
            }
        }
    }

    #[test]
    fn utf16_utf8_roundtrip_ascii_cjk_emoji() {
        let s = "a漢🙂z";
        assert_eq!(s.encode_utf16().count(), 5);
        assert_eq!(offset_from_utf16(s, 0), 0);
        assert_eq!(offset_from_utf16(s, 1), 1);
        assert_eq!(offset_from_utf16(s, 2), 4);
        assert_eq!(offset_from_utf16(s, 4), 8);
        assert_eq!(offset_from_utf16(s, 5), 9);
        assert_eq!(offset_from_utf16(s, 99), 9);

        assert_eq!(offset_to_utf16(s, 0), 0);
        assert_eq!(offset_to_utf16(s, 1), 1);
        assert_eq!(offset_to_utf16(s, 4), 2);
        assert_eq!(offset_to_utf16(s, 8), 4);
        assert_eq!(offset_to_utf16(s, 9), 5);
        assert_eq!(offset_to_utf16(s, 6), 2);
        #[allow(clippy::reversed_empty_ranges)]
        let reversed = 4..1;
        assert_eq!(range_from_utf16(s, &reversed), 1..8);
        assert_eq!(range_to_utf16(s, &(1..8)), 1..4);
    }

    #[test]
    fn grapheme_and_word_boundaries_handle_combining_zwj_and_alt_gr() {
        let s = "e\u{0301} 🇯🇵 👨‍👩‍👧‍👦 hi!";
        let g1 = next_grapheme(s, 0);
        assert_eq!(&s[..g1], "e\u{0301}");
        assert_eq!(prev_grapheme(s, g1), 0);
        let flag_start = g1 + 1;
        let flag_end = next_grapheme(s, flag_start);
        assert_eq!(&s[flag_start..flag_end], "🇯🇵");
        let fam_start = flag_end + 1;
        let fam_end = next_grapheme(s, fam_start);
        assert_eq!(&s[fam_start..fam_end], "👨‍👩‍👧‍👦");
        assert_eq!(prev_grapheme(s, fam_end), fam_start);

        let line = "hello  world_2! end";
        assert_eq!(prev_word_boundary(line, line.len()), 16);
        assert_eq!(prev_word_boundary(line, 15), 14);
        assert_eq!(prev_word_boundary(line, 14), 7);
        assert_eq!(next_word_boundary(line, 0), 5);
        assert_eq!(next_word_boundary(line, 5), 14);
        assert_eq!(word_range_at(line, 9), 7..14);
        assert_eq!(line_range_at("one\ntwo\nthree", 5, true), 4..7);
        assert_eq!(line_range_at("one\ntwo\nthree", 5, false), 0..13);

        assert_eq!(is_alt_gr(true, true, false), cfg!(windows));
        assert!(!is_alt_gr(true, false, false));
        assert!(!is_alt_gr(true, true, true));
    }

    #[test]
    fn single_line_paste_joins_newlines_with_spaces() {
        assert_eq!(sanitize_single_line("line 1\r\nline 2\nline 3"), "line 1 line 2 line 3");
        assert_eq!(sanitize_single_line("\nhello\t\nworld\r"), "hello world");
    }

    #[test]
    fn marked_text_lifecycle_and_relative_selection() {
        let mut st = TestState::new("A🙂Z");
        assert!(st.buf().replace_and_mark_text_in_range(Some(1..3), "é🙂", Some(1..3)));
        assert_eq!(st.text, "Aé🙂Z");
        assert_eq!(st.marked_range, Some(1..7));
        assert_eq!(st.buf().selected_text_range().range, 2..4);
        assert_eq!(st.buf().marked_text_range(), Some(1..4));

        assert!(st.buf().replace_and_mark_text_in_range(None, "漢", Some(1..1)));
        assert_eq!(st.text, "A漢Z");
        assert_eq!(st.marked_range, Some(1..4));
        assert_eq!(st.buf().selected_text_range().range, 2..2);

        assert!(st.buf().replace_text_in_range(None, "漢字"));
        assert_eq!(st.text, "A漢字Z");
        assert_eq!(st.marked_range, None);
        assert_eq!(st.buf().selected_text_range().range, 3..3);

        assert!(st.buf().replace_and_mark_text_in_range(None, "か", Some(1..1)));
        assert_eq!(st.text, "A漢字かZ");
        assert!(st.buf().replace_and_mark_text_in_range(None, "", Some(0..0)));
        assert_eq!(st.text, "A漢字Z");
        assert_eq!(st.marked_range, None);

        assert!(st.buf().replace_and_mark_text_in_range(None, "き", Some(1..1)));
        assert!(st.buf().replace_text_in_range(None, ""));
        assert_eq!(st.text, "A漢字Z");
        assert_eq!(st.marked_range, None);
    }

    #[test]
    fn explicit_replacement_range() {
        let mut st = TestState::new("cafe");
        assert!(st.buf().replace_text_in_range(Some(3..4), "é"));
        assert_eq!(st.text, "café");
        assert_eq!(st.buf().selected_text_range().range, 4..4);
    }

    #[test]
    fn control_chars_do_not_wipe_selection_and_read_only_blocks_edits() {
        let mut st = TestState::new("hello");
        st.buf().set_selected_text_range(1..4);
        assert!(!st.buf().replace_text_in_range(None, "\t"));
        assert!(!st.buf().replace_text_in_range(None, "\n"));
        assert_eq!(st.text, "hello");
        assert_eq!(st.buf().selected_text_range().range, 1..4);

        st.read_only = true;
        assert!(!st.buf().replace_text_in_range(None, "x"));
        assert_eq!(st.text, "hello");

        st.read_only = false;
        assert!(st.buf().replace_text_in_range(None, ""));
        assert_eq!(st.text, "ho");
    }

    #[test]
    fn numeric_and_decimal_ime_fullwidth_and_preedit() {
        let mut st = TestState::new("");
        st.decimal = true;
        assert!(st.buf().replace_and_mark_text_in_range(None, "１２．５", None));
        assert_eq!(st.text, "１２．５");
        assert!(st.buf().marked_text_range().is_some());

        assert!(st.buf().replace_text_in_range(None, "１２．５"));
        assert_eq!(st.text, "12.5");
        assert!(st.buf().marked_text_range().is_none());

        assert!(!st.buf().replace_text_in_range(None, "．"));
        assert_eq!(st.text, "12.5");

        assert!(st.buf().replace_and_mark_text_in_range(None, "あ", None));
        assert_eq!(st.text, "12.5あ");
        assert!(st.buf().replace_text_in_range(None, "あ"));
        assert_eq!(st.text, "12.5");
        assert_eq!(st.marked_range, None);

        assert!(st.buf().replace_and_mark_text_in_range(None, "い", None));
        assert!(st.buf().unmark_text());
        assert_eq!(st.text, "12.5");
        assert_eq!(st.marked_range, None);

        st.buf().set_selected_text_range(0..4);
        assert!(!st.buf().replace_text_in_range(None, "a"));
        assert_eq!(st.text, "12.5");
    }

    #[test]
    fn secret_hides_text_for_range() {
        let mut st = TestState::new("hunter2");
        st.secret = true;
        let mut adjusted = None;
        assert_eq!(st.buf().text_for_range(0..7, &mut adjusted), None);
        assert_eq!(adjusted, None);
    }

    #[test]
    fn external_text_mutation_does_not_panic() {
        let mut st = TestState::new("あいうえお");
        st.buf().replace_and_mark_text_in_range(Some(0..5), "かきく", None);
        st.text = "x".to_string();
        assert_eq!(st.buf().marked_text_range(), None);
        assert!(st.buf().replace_text_in_range(None, "y"));
        assert_eq!(st.text, "xy");
    }
}
