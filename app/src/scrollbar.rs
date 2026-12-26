//! The thin draggable bar down the right of anything that scrolls.

use std::cell::RefCell;

use gpui::{
    Bounds, Corners, DispatchPhase, EntityId, HitboxBehavior, Hsla, IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollHandle, Styled, UniformListScrollHandle, canvas, fill, point, px, rgb, size,
};

use crate::{theme, u};

/// Anything that scrolls up and down and can say how far
pub(crate) trait Scrolls: Clone + 'static {
    /// The box on screen that scrolls
    fn view(&self) -> Bounds<Pixels>;
    /// The furthest it can go
    fn max(&self) -> Pixels;
    /// How far down it is now
    fn at(&self) -> Pixels;
    fn go(&self, y: Pixels);
    fn held(&self, _on: bool) {}
}

impl Scrolls for ScrollHandle {
    fn view(&self) -> Bounds<Pixels> {
        self.bounds()
    }
    fn max(&self) -> Pixels {
        self.max_offset().y
    }
    fn at(&self) -> Pixels {
        -self.offset().y
    }
    fn go(&self, y: Pixels) {
        self.set_offset(point(self.offset().x, -y));
    }
}

impl Scrolls for UniformListScrollHandle {
    fn view(&self) -> Bounds<Pixels> {
        self.0.borrow().base_handle.view()
    }
    fn max(&self) -> Pixels {
        self.0.borrow().base_handle.max()
    }
    fn at(&self) -> Pixels {
        self.0.borrow().base_handle.at()
    }
    fn go(&self, y: Pixels) {
        self.0.borrow().base_handle.go(y);
    }
}

impl Scrolls for ListState {
    fn view(&self) -> Bounds<Pixels> {
        self.viewport_bounds()
    }
    fn max(&self) -> Pixels {
        self.max_offset_for_scrollbar().y
    }
    fn at(&self) -> Pixels {
        -self.scroll_px_offset_for_scrollbar().y
    }
    fn go(&self, y: Pixels) {
        self.set_offset_from_scrollbar(point(px(0.), -y));
    }
    // Holds the list's height still, so rows measured mid-drag don't move the thumb
    fn held(&self, on: bool) {
        if on { self.scrollbar_drag_started() } else { self.scrollbar_drag_ended() }
    }
}

type DragKey = (EntityId, &'static str);

struct ActiveDrag {
    key: DragKey,
    grab: Pixels,
    release: Box<dyn FnOnce()>,
}

thread_local! {
    /// The active scrollbar drag `(view_entity, id)`, pointer offset on its thumb, and release hook
    /// so unmounting a view or switching drags always calls `held(false)`.
    static DRAG: RefCell<Option<ActiveDrag>> = const { RefCell::new(None) };
}

fn drag_key() -> Option<DragKey> {
    DRAG.with_borrow(|d| d.as_ref().map(|a| a.key))
}

fn drag_grab(key: DragKey) -> Option<Pixels> {
    DRAG.with_borrow(|d| d.as_ref().filter(|a| a.key == key).map(|a| a.grab))
}

fn clear_drag() {
    let prev = DRAG.with_borrow_mut(Option::take);
    if let Some(a) = prev {
        (a.release)();
    }
}

fn set_drag(next: ActiveDrag) {
    let prev = DRAG.with_borrow_mut(|slot| slot.replace(next));
    if let Some(a) = prev {
        (a.release)();
    }
}

/// The thumb's length and how far down its track it sits, clamped non-negative for tiny or empty views.
fn thumb(track: Pixels, view: Pixels, max: Pixels, at: Pixels, least: Pixels) -> (Pixels, Pixels) {
    let track = track.max(px(0.));
    let view = view.max(px(0.));
    let least = least.max(px(0.));
    if track <= px(0.) || max <= px(0.) {
        return (px(0.), px(0.));
    }
    let len = (track * (view / (view + max))).max(least).min(track);
    (len, (track - len) * (at / max).clamp(0., 1.))
}

/// Goes after the thing it scrolls, and shows only when there is more to see
pub(crate) fn scrollbar(id: &'static str, scroll: impl Scrolls) -> impl IntoElement {
    tinted(id, scroll, theme::faint())
}

pub(crate) fn tinted(id: &'static str, scroll: impl Scrolls, color: u32) -> impl IntoElement {
    canvas(
        move |_, window, _| {
            let drag_id = (window.current_view(), id);
            let (view, max) = (scroll.view(), scroll.max());
            let inset = u(4.);
            let track = (view.size.height - inset * 2.).max(px(0.));
            if max <= px(0.) || track <= px(0.) {
                if drag_key() == Some(drag_id) {
                    clear_drag();
                }
                return None;
            }
            let strip = Bounds::new(point(view.right() - u(12.), view.top()), size(u(12.), view.size.height.max(px(0.))));
            Some((window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll), view, max, track, drag_id, scroll))
        },
        move |_, shown, window, _| {
            let Some((hit, view, max, track, drag_id, scroll)) = shown else { return };
            let inset = u(4.);
            let (len, down) = thumb(track, view.size.height, max, scroll.at(), u(32.));
            let top = view.top() + inset + down;
            let hot = drag_key() == Some(drag_id) || hit.is_hovered(window);
            let width = u(if hot { 8. } else { 5. });
            let colour: Hsla = rgb(color).into();
            let mut bar = fill(Bounds::new(point(view.right() - width - u(2.), top), size(width, len)), colour.opacity(if hot { 0.8 } else { 0.45 }));
            bar.corner_radii = Corners::all(width / 2.);
            window.paint_quad(bar);

            // Keeps the held spot of the thumb under the pointer
            let follow = {
                let scroll = scroll.clone();
                move |y: Pixels, grab: Pixels| scroll.go(max * ((y - grab - view.top() - inset) / (track - len).max(px(1.))).clamp(0., 1.))
            };
            window.on_mouse_event({
                let (hit, scroll, follow) = (hit.clone(), scroll.clone(), follow.clone());
                move |e: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && e.button == MouseButton::Left && hit.is_hovered(window) {
                        // A click beside the thumb jumps its middle there
                        let grab = if e.position.y >= top && e.position.y <= top + len { e.position.y - top } else { len / 2. };
                        let rel = scroll.clone();
                        set_drag(ActiveDrag { key: drag_id, grab, release: Box::new(move || rel.held(false)) });
                        scroll.held(true);
                        follow(e.position.y, grab);
                        cx.stop_propagation();
                        window.refresh();
                    }
                }
            });
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some(grab) = drag_grab(drag_id) {
                    if e.pressed_button == Some(MouseButton::Left) {
                        follow(e.position.y, grab);
                        cx.stop_propagation();
                    } else {
                        clear_drag();
                    }
                    window.refresh();
                } else if hit.is_hovered(window) != hot {
                    // Repaint as the pointer comes and goes, to widen the thumb
                    window.refresh();
                }
            });
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, _| {
                if phase == DispatchPhase::Capture && e.button == MouseButton::Left && drag_key().is_some() {
                    clear_drag();
                    window.refresh();
                }
            });
        },
    )
    // No size, so it never adds to what the parent has to scroll
    .absolute()
    .top_0()
    .left_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_stays_on_its_track() {
        let (track, view, max) = (px(392.), px(400.), px(1600.));
        assert_eq!(thumb(track, view, max, px(0.), px(32.)).1, px(0.));
        let (len, down) = thumb(track, view, max, max, px(32.));
        assert_eq!(len + down, track);
        // A view shorter than the smallest thumb fills the track and no more
        assert_eq!(thumb(px(20.), px(28.), max, max, px(32.)), (px(20.), px(0.)));
    }

    #[test]
    fn thumb_clamps_negative_and_zero_dimensions() {
        assert_eq!(thumb(px(-10.), px(100.), px(500.), px(0.), px(32.)), (px(0.), px(0.)));
        assert_eq!(thumb(px(0.), px(-20.), px(500.), px(10.), px(32.)), (px(0.), px(0.)));
        assert_eq!(thumb(px(100.), px(50.), px(0.), px(0.), px(32.)), (px(0.), px(0.)));
        assert_eq!(thumb(px(100.), px(50.), px(-10.), px(0.), px(32.)), (px(0.), px(0.)));
    }
}
