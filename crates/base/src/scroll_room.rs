//! What scrolls sideways under the pointer, for a host that would otherwise take a swipe to the
//! side before the views under it see it, such as a strip of panes.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gpui::{
    Hitbox, HitboxBehavior, IntoElement, Pixels, ScrollEvent, Styled as _, Window, WindowId,
    canvas, px,
};

use crate::ScrollbarHandle;

/// Less than this is no room: an edge is rarely reached to the last fraction.
const LEAST: Pixels = px(1.);

/// Which ways something can still scroll sideways.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HorizontalScrollRoom {
    /// There is more to see towards its start.
    pub to_start: bool,
    /// There is more to see towards its end.
    pub to_end: bool,
}

/// A sideways scroller of a frame on screen.
pub(crate) struct HorizontalScroller {
    window: WindowId,
    hitbox: Hitbox,
    room: Box<dyn Fn() -> HorizontalScrollRoom>,
}

thread_local! {
    static ON_SCREEN: RefCell<Vec<Weak<HorizontalScroller>>> = const { RefCell::new(Vec::new()) };
}

impl HorizontalScroller {
    /// Lets [`horizontal_scroll_room`] find the scroller `handle` tracks, for as long as the
    /// result lives.
    ///
    /// A view drawn from its cache paints none of its elements again but keeps their listeners.
    /// So a listener of the frame must hold the result: it goes with the last frame it was in.
    pub(crate) fn on_screen<H: ScrollbarHandle + Clone>(
        hitbox: Hitbox,
        handle: &H,
        window: &Window,
    ) -> Rc<Self> {
        let handle = handle.clone();
        let scroller = Rc::new(Self {
            window: window.window_handle().window_id(),
            hitbox,
            room: Box::new(move || {
                let gone = -handle.offset().x;
                let most = handle.content_size().width - handle.viewport_bounds().size.width;
                HorizontalScrollRoom {
                    to_start: gone > LEAST,
                    to_end: most - gone > LEAST,
                }
            }),
        });
        ON_SCREEN.with_borrow_mut(|all| {
            all.retain(|other| other.strong_count() > 0);
            all.push(Rc::downgrade(&scroller));
        });
        scroller
    }
}

/// An invisible sibling laid over the native sideways scroller `handle` tracks, inside a
/// `relative()` parent, by which [`horizontal_scroll_room`] finds it. A horizontal
/// [`crate::ScrollableMask`] is found without one.
pub fn horizontal_scroller<H: ScrollbarHandle + Clone>(handle: &H) -> impl IntoElement + use<H> {
    let handle = handle.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let scroller = HorizontalScroller::on_screen(hitbox, &handle, window);
            window.on_mouse_event(move |_: &ScrollEvent, _, _, _| {
                let _in_this_frame = &scroller;
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The room of the sideways scrollers under the pointer; `None` when there are none.
pub fn horizontal_scroll_room(window: &Window) -> Option<HorizontalScrollRoom> {
    let here = window.window_handle().window_id();
    ON_SCREEN.with_borrow(|all| {
        all.iter()
            .filter_map(Weak::upgrade)
            .filter(|of| of.window == here && of.hitbox.should_handle_scroll(window))
            .map(|of| (of.room)())
            .reduce(|a, b| HorizontalScrollRoom {
                to_start: a.to_start || b.to_start,
                to_end: a.to_end || b.to_end,
            })
    })
}
