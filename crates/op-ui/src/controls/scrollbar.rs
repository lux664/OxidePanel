//! A thin overlay scrollbar for any scrolled element: hidden until the
//! pointer is over the scrolled area or it scrolls, then a slim thumb on
//! the right edge that widens when the pointer reaches it. Drag the thumb
//! to scroll; click the track above or below it to move a page.
//!
//! The bar is drawn over the content, not beside it, so showing it never
//! moves anything. Put the scrolled element and the bar in one `relative()`
//! parent, the bar last:
//!
//! ```ignore
//! div()
//!     .relative()
//!     .size_full()
//!     .child(div().id("page").size_full().overflow_y_scroll().track_scroll(&scroll))
//!     .child(Scrollbar::new("page-bar", &scroll))
//! ```
//!
//! For a `uniform_list`, use [`Scrollbar::uniform`] with its
//! `UniformListScrollHandle`. The bar reads the handle while painting, after
//! the scrolled element has laid out, so it never lags a frame behind.

use crate::theme::ActiveThemeExt;
use gpui::{
    App, Bounds, DispatchPhase, ElementId, Hitbox, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle, SharedString,
    UniformListScrollHandle, Window, bounds, canvas, fill, point, prelude::*, px, size,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long the bar stays after the content stops scrolling.
pub const SCROLLBAR_LINGER: Duration = Duration::from_millis(1000);
/// The strip along the right edge that takes the pointer.
pub const SCROLLBAR_HIT_WIDTH: Pixels = px(12.);
const THIN: Pixels = px(3.);
const WIDE: Pixels = px(7.);
const INSET: Pixels = px(2.);
const MIN_THUMB: Pixels = px(24.);
/// The least overflow a list has before its bar shows a thumb at rest.
const REST_MIN_OVERFLOW: Pixels = px(4.);

/// Where the track and thumb sit for a viewport scrolled by `offset_y`
/// (zero or negative) out of `max_y`. `None` when nothing needs scrolling.
pub fn scrollbar_geometry(
    viewport: Bounds<Pixels>,
    offset_y: Pixels,
    max_y: Pixels,
) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    let vh = viewport.size.height;
    if max_y <= px(0.5) || vh <= MIN_THUMB + INSET * 2. {
        return None;
    }
    let track = bounds(
        point(
            viewport.right() - SCROLLBAR_HIT_WIDTH,
            viewport.top() + INSET,
        ),
        size(SCROLLBAR_HIT_WIDTH, vh - INSET * 2.),
    );
    let th = track.size.height;
    let thumb_h = (th * (vh / (vh + max_y))).max(MIN_THUMB).min(th);
    let frac = (-offset_y / max_y).clamp(0., 1.);
    let thumb = bounds(
        point(track.left(), track.top() + (th - thumb_h) * frac),
        size(SCROLLBAR_HIT_WIDTH, thumb_h),
    );
    Some((track, thumb))
}

/// What prepaint hands to paint: track, thumb, the hitbox when the bar is
/// visible, and whether the content scrolled since the last frame.
type Painted = (Bounds<Pixels>, Bounds<Pixels>, Option<Hitbox>, bool);

#[derive(Default)]
struct BarState {
    last_offset: Cell<Option<Pixels>>,
    last_scroll: Cell<Option<Instant>>,
    hovered: Cell<bool>,
    over_track: Cell<bool>,
    /// Pointer y and scroll offset when a thumb drag began.
    drag: Cell<Option<(Pixels, Pixels)>>,
}

/// See the module documentation.
#[derive(IntoElement)]
pub struct Scrollbar {
    id: ElementId,
    handle: ScrollHandle,
    rest: bool,
}

impl Scrollbar {
    /// A bar for an element tracking `handle` with `track_scroll`.
    pub fn new(id: impl Into<ElementId>, handle: &ScrollHandle) -> Scrollbar {
        Scrollbar {
            id: id.into(),
            handle: handle.clone(),
            rest: false,
        }
    }

    /// Keeps a faint thumb on screen while the bar is otherwise hidden, so
    /// a list that scrolls inside a page says so at rest. The faint thumb
    /// is paint only: clicks still reach the content under it.
    pub fn visible_at_rest(mut self) -> Self {
        self.rest = true;
        self
    }

    /// A bar for a `uniform_list` tracking `handle`.
    pub fn uniform(id: impl Into<ElementId>, handle: &UniformListScrollHandle) -> Scrollbar {
        Scrollbar::new(id, &handle.0.borrow().base_handle)
    }
}

impl RenderOnce for Scrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state: Rc<BarState> = window
            .use_keyed_state(
                (
                    SharedString::from(format!("{:?}-scrollbar", self.id)),
                    0usize,
                ),
                cx,
                |_, _| Rc::new(BarState::default()),
            )
            .read(cx)
            .clone();
        let c = cx.theme().colors.clone();
        // A pill where the theme is round, a bar where it is square.
        let round = cx.theme().radius.small > px(0.);
        let handle = self.handle;
        let rest = self.rest;
        let rest_handle = handle.clone();
        let prepaint_handle = handle.clone();
        let prepaint_state = state.clone();
        canvas(
            move |_, window, _| {
                let handle = prepaint_handle;
                let state = prepaint_state;
                let offset = handle.offset().y;
                let scrolled = state
                    .last_offset
                    .replace(Some(offset))
                    .is_some_and(|o| o != offset);
                if scrolled {
                    state.last_scroll.set(Some(Instant::now()));
                }
                let (track, thumb) =
                    scrollbar_geometry(handle.bounds(), offset, handle.max_offset().y)?;
                let recent = state
                    .last_scroll
                    .get()
                    .is_some_and(|t| t.elapsed() < SCROLLBAR_LINGER);
                let visible = state.hovered.get() || state.drag.get().is_some() || recent;
                // Only a visible bar takes the pointer: a hidden one lets
                // clicks reach the content under it. Wheel events always
                // reach the content.
                let hitbox = visible
                    .then(|| window.insert_hitbox(track, HitboxBehavior::BlockMouseExceptScroll));
                Some((track, thumb, hitbox, scrolled))
            },
            move |area, geometry: Option<Painted>, window, cx| {
                let pointer = window.mouse_position();
                state.hovered.set(area.contains(&pointer));
                // Show and hide as the pointer enters and leaves the area or
                // the track; drag the thumb.
                {
                    let state = state.clone();
                    let handle = handle.clone();
                    let track = geometry.as_ref().map(|g| g.0);
                    let thumb = geometry.as_ref().map(|g| g.1);
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let inside = area.contains(&e.position);
                        let over = track.is_some_and(|t| t.contains(&e.position));
                        if state.hovered.replace(inside) != inside
                            || state.over_track.replace(over) != over
                        {
                            window.refresh();
                        }
                        if let (Some((y0, off0)), Some(track), Some(thumb)) =
                            (state.drag.get(), track, thumb)
                        {
                            let travel = track.size.height - thumb.size.height;
                            let max = handle.max_offset().y;
                            if travel > px(0.) {
                                let y = (off0 - (e.position.y - y0) * (max / travel))
                                    .clamp(-max, px(0.));
                                let x = handle.offset().x;
                                handle.set_offset(point(x, y));
                                window.refresh();
                            }
                        }
                    });
                }
                {
                    let state = state.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, _| {
                        if phase == DispatchPhase::Bubble
                            && e.button == MouseButton::Left
                            && state.drag.take().is_some()
                        {
                            window.refresh();
                        }
                    });
                }
                let Some((track, thumb, hitbox, scrolled)) = geometry else {
                    return;
                };
                let Some(hitbox) = hitbox else {
                    // At rest the thumb says "there is more": only when
                    // there is more than a few pixels of it.
                    if rest && rest_handle.max_offset().y > REST_MIN_OVERFLOW {
                        window.paint_quad(
                            fill(
                                bounds(
                                    point(thumb.right() - THIN - INSET, thumb.top()),
                                    size(THIN, thumb.size.height),
                                ),
                                c.text_muted.opacity(0.3),
                            )
                            .corner_radii(if round {
                                THIN / 2.
                            } else {
                                px(0.)
                            }),
                        );
                    }
                    return;
                };
                if scrolled {
                    // Repaint once the linger time is up, to hide the bar.
                    window
                        .spawn(cx, async move |cx| {
                            cx.background_executor().timer(SCROLLBAR_LINGER).await;
                            cx.update(|window, _| window.refresh()).ok();
                        })
                        .detach();
                }
                {
                    let state = state.clone();
                    let handle = handle.clone();
                    let hitbox = hitbox.clone();
                    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || e.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        let off = handle.offset();
                        if e.position.y >= thumb.top() && e.position.y <= thumb.bottom() {
                            state.drag.set(Some((e.position.y, off.y)));
                        } else {
                            // Page towards the click, like Windows.
                            let page = handle.bounds().size.height * 0.9;
                            let max = handle.max_offset().y;
                            let y = if e.position.y < thumb.top() {
                                off.y + page
                            } else {
                                off.y - page
                            };
                            handle.set_offset(point(off.x, y.clamp(-max, px(0.))));
                        }
                        cx.stop_propagation();
                        window.refresh();
                    });
                }
                let wide = state.over_track.get() || state.drag.get().is_some();
                let w = if wide { WIDE } else { THIN };
                if wide {
                    window.paint_quad(
                        fill(
                            bounds(
                                point(track.right() - WIDE - INSET * 2., track.top()),
                                size(WIDE + INSET * 2., track.size.height),
                            ),
                            c.text_muted.opacity(0.10),
                        )
                        .corner_radii(if round {
                            (WIDE + INSET * 2.) / 2.
                        } else {
                            px(0.)
                        }),
                    );
                }
                window.paint_quad(
                    fill(
                        bounds(
                            point(thumb.right() - w - INSET, thumb.top()),
                            size(w, thumb.size.height),
                        ),
                        c.text_muted.opacity(if wide { 0.85 } else { 0.55 }),
                    )
                    .corner_radii(if round { w / 2. } else { px(0.) }),
                );
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp(h: f32) -> Bounds<Pixels> {
        bounds(point(px(0.), px(100.)), size(px(400.), px(h)))
    }

    #[test]
    fn nothing_to_scroll_means_no_bar() {
        assert!(scrollbar_geometry(vp(300.), px(0.), px(0.)).is_none());
        assert!(scrollbar_geometry(vp(20.), px(0.), px(500.)).is_none());
    }

    #[test]
    fn the_thumb_matches_the_visible_share_and_position() {
        // Half the content visible: the thumb is half the track.
        let (track, thumb) = scrollbar_geometry(vp(304.), px(0.), px(304.)).unwrap();
        assert_eq!(track.size.height, px(300.));
        assert_eq!(thumb.size.height, px(150.));
        assert_eq!(thumb.top(), track.top());
        assert_eq!(track.right(), px(400.));
        // Scrolled to the end: the thumb touches the bottom.
        let (track, thumb) = scrollbar_geometry(vp(304.), px(-304.), px(304.)).unwrap();
        assert_eq!(thumb.bottom(), track.bottom());
        // Very long content: the thumb keeps a usable minimum.
        let (_, thumb) = scrollbar_geometry(vp(304.), px(0.), px(100_000.)).unwrap();
        assert_eq!(thumb.size.height, MIN_THUMB);
    }
}
