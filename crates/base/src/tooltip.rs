use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    AnyElement, AnyView, App, Bounds, Context, DispatchPhase, Display, Div, Edges, Element,
    ElementId, Entity, Global, GlobalElementId, Half as _, InspectorElementId, InteractiveElement,
    IntoElement, LayoutId, MouseDownEvent, MouseMoveEvent, NativeViewCover, ParentElement, Pixels,
    Point, Position, Render, RenderOnce, Role, ScrollEvent, Size, Stateful,
    StatefulInteractiveElement, Style, Styled, Task, Window, canvas, deferred, div,
    native_occlusion_row_gap, point, prelude::FluentBuilder as _,
    px,
};

use crate::{
    Placement, Positioner, Root, RootPlugin,
    positioner::{clamp, frame_insets, resolve_side},
};

const TOOLTIP_PRIORITY: usize = 200;
const WINDOW_MARGIN: Pixels = px(4.);
/// How far a resting hand moves the pointer without meaning to.
const RESTING_DRIFT: Pixels = px(4.);

type TooltipBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;
type TooltipRenderer = Rc<dyn Fn(AnyView, TooltipTransition, &mut Window, &mut App) -> AnyElement>;

/// An unstyled tooltip popup.
///
/// This corresponds to Base UI's `Tooltip.Popup`: it owns the accessible
/// tooltip role and accepts application-owned content and presentation.
#[derive(IntoElement)]
pub struct Tooltip {
    base: Stateful<Div>,
}

impl Tooltip {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            base: div().id(id).role(Role::Tooltip),
        }
    }
}

impl Styled for Tooltip {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for Tooltip {
    fn extend(&mut self, children: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(children);
    }
}

impl RenderOnce for Tooltip {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.base
    }
}

/// Positions a managed tooltip relative to the bounds of its trigger element.
///
/// Every placement but [`ManagedTooltipPlacement::Auto`] and
/// [`ManagedTooltipPlacement::Preferred`] keeps its side and only shifts to
/// stay inside the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ManagedTooltipPlacement {
    /// Preserve the overlay's automatic above/below placement.
    #[default]
    Auto,
    /// Place the tooltip on this side of the trigger, centered on it, flipped to
    /// the opposite side when it does not fit (GPUI Kit's own tooltip placement).
    Preferred(Placement),
    /// Place the tooltip to the left, vertically centered on the trigger.
    Left,
    /// Place the tooltip to the right, vertically centered on the trigger.
    Right,
    /// Place the tooltip beside the trigger, vertically centered on it, on whichever side has more
    /// room in the window. For a trigger in a row whose neighbours above and below are covered by
    /// something the tooltip cannot draw over, so it must stay in that row.
    WiderSide,
    /// Place the tooltip below the trigger, horizontally centered on it.
    Below,
    /// Place the tooltip above the trigger with their right edges aligned.
    AboveLeft,
    /// Place the tooltip below the trigger with their right edges aligned.
    BelowLeft,
    /// Place the tooltip below the trigger with their left edges aligned.
    BelowRight,
    /// Place the tooltip below the trigger with their left edges aligned, then
    /// shift it horizontally so it stays between `left` and `right` (window
    /// coordinates). Keeps a tooltip inside the panel that owns its trigger.
    BelowWithin { left: Pixels, right: Pixels },
}

impl From<Placement> for ManagedTooltipPlacement {
    fn from(placement: Placement) -> Self {
        Self::Preferred(placement)
    }
}

impl From<Option<Placement>> for ManagedTooltipPlacement {
    fn from(placement: Option<Placement>) -> Self {
        placement.map_or(Self::Auto, Self::Preferred)
    }
}

/// Where a tooltip of `tooltip_size` goes for `placement`, kept `margin` inside the viewport.
/// `clamp_x` false keeps an explicit placement's horizontal position (Ghostex: a presented
/// tooltip, which its host keeps inside the app window, may reach past this window's edges).
fn tooltip_bounds(
    trigger_bounds: Bounds<Pixels>,
    tooltip_size: Size<Pixels>,
    viewport_size: Size<Pixels>,
    margin: Edges<Pixels>,
    placement: ManagedTooltipPlacement,
    clamp_x: bool,
) -> Bounds<Pixels> {
    let preferred = match placement {
        ManagedTooltipPlacement::Auto => Some(None),
        ManagedTooltipPlacement::Preferred(placement) => Some(Some(placement)),
        _ => None,
    };
    if let Some(preferred) = preferred {
        return resolve_side(
            trigger_bounds,
            tooltip_size,
            viewport_size,
            margin,
            preferred,
        )
        .bounds;
    }

    let centered_y = trigger_bounds.center().y - tooltip_size.height.half();
    let left_of = point(trigger_bounds.left() - tooltip_size.width, centered_y);
    let right_of = point(trigger_bounds.right(), centered_y);
    let origin = match placement {
        ManagedTooltipPlacement::Auto | ManagedTooltipPlacement::Preferred(_) => unreachable!(),
        ManagedTooltipPlacement::Left => left_of,
        ManagedTooltipPlacement::Right => right_of,
        ManagedTooltipPlacement::WiderSide => {
            let room_left = trigger_bounds.left();
            let room_right = viewport_size.width - trigger_bounds.right();
            if room_right >= room_left {
                right_of
            } else {
                left_of
            }
        }
        ManagedTooltipPlacement::Below => point(
            trigger_bounds.center().x - tooltip_size.width.half(),
            trigger_bounds.bottom(),
        ),
        ManagedTooltipPlacement::AboveLeft => point(
            trigger_bounds.right() - tooltip_size.width,
            trigger_bounds.top() - tooltip_size.height,
        ),
        ManagedTooltipPlacement::BelowLeft => point(
            trigger_bounds.right() - tooltip_size.width,
            trigger_bounds.bottom(),
        ),
        ManagedTooltipPlacement::BelowRight => {
            point(trigger_bounds.left(), trigger_bounds.bottom())
        }
        ManagedTooltipPlacement::BelowWithin { left, right } => {
            let max_x = (right - tooltip_size.width).max(left);
            let x = trigger_bounds.left().min(max_x).max(left);
            point(x, trigger_bounds.bottom())
        }
    };

    let bounds = Bounds::new(origin, tooltip_size);
    let clamped = clamp(bounds, viewport_size, margin);
    if clamp_x {
        clamped
    } else {
        Bounds::new(point(bounds.origin.x, clamped.origin.y), tooltip_size)
    }
}

/// Application-wide timing for tooltips shown through [`TooltipOverlay`].
///
/// Read on every show and hide request, so installing new defaults takes
/// effect in windows that are already open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooltipDefaults {
    show_delay: Duration,
    grace_period: Duration,
}

impl Global for TooltipDefaults {}

impl TooltipDefaults {
    /// Creates the Base defaults: a 500 ms show delay and a 300 ms grace period.
    pub fn new() -> Self {
        Self {
            show_delay: Duration::from_millis(500),
            grace_period: Duration::from_millis(300),
        }
    }

    /// Sets how long the pointer must rest on a trigger before its tooltip shows.
    pub fn with_show_delay(mut self, delay: Duration) -> Self {
        self.show_delay = delay;
        self
    }

    /// Sets how long a tooltip stays after the pointer leaves its trigger.
    ///
    /// Entering another trigger within this period switches to its tooltip
    /// without waiting for the show delay.
    pub fn with_grace_period(mut self, period: Duration) -> Self {
        self.grace_period = period;
        self
    }

    /// How long the pointer must rest on a trigger before its tooltip shows.
    pub fn show_delay(&self) -> Duration {
        self.show_delay
    }

    /// How long a tooltip stays after the pointer leaves its trigger.
    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

    /// Installs these defaults for the whole application.
    pub fn install(self, cx: &mut App) {
        cx.set_global(self);
    }

    /// Returns the installed defaults, or the Base ones when none were.
    pub fn global(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }
}

impl Default for TooltipDefaults {
    fn default() -> Self {
        Self::new()
    }
}

/// Content requested by a tooltip trigger.
#[derive(Clone)]
pub struct TooltipRequest {
    build: TooltipBuilder,
    trigger_bounds: Bounds<Pixels>,
    placement: ManagedTooltipPlacement,
    discrete_show_delay: Option<Duration>,
    show_delay: Option<Duration>,
    stays_on_press: bool,
}

impl TooltipRequest {
    pub fn new(
        trigger_bounds: Bounds<Pixels>,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        Self {
            build: Rc::new(build),
            trigger_bounds,
            placement: ManagedTooltipPlacement::Auto,
            discrete_show_delay: None,
            show_delay: None,
            stays_on_press: false,
        }
    }

    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = ManagedTooltipPlacement::Preferred(placement);
        self
    }

    /// Position the tooltip with a [`ManagedTooltipPlacement`].
    pub fn managed_placement(mut self, placement: ManagedTooltipPlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Show the tooltip after `show_delay` every time, including when the pointer
    /// comes from another trigger, and hide it as soon as its trigger is left.
    pub fn discrete(mut self, show_delay: Duration) -> Self {
        self.discrete_show_delay = Some(show_delay);
        self
    }

    /// The bounds of the trigger, in window coordinates.
    pub fn trigger_bounds(&self) -> Bounds<Pixels> {
        self.trigger_bounds
    }

    /// Prefers a side for the tooltip, falling back when it does not fit.
    pub fn with_placement(self, placement: Placement) -> Self {
        self.placement(placement)
    }

    /// Overrides [`TooltipDefaults::show_delay`] for this trigger.
    pub fn with_show_delay(mut self, delay: Duration) -> Self {
        self.show_delay = Some(delay);
        self
    }

    /// Ghostex: a press on the trigger leaves the tooltip showing, for a trigger whose press
    /// does nothing (an info icon). Other tooltips hide on any press.
    pub fn with_stays_on_press(mut self, stays_on_press: bool) -> Self {
        self.stays_on_press = stays_on_press;
        self
    }

    /// Whether a press on the trigger leaves the tooltip showing.
    pub fn is_staying_on_press(&self) -> bool {
        self.stays_on_press
    }
}

/// Presentation transition requested by the Base tooltip lifecycle.
#[derive(Clone, Copy, Debug)]
pub enum TooltipTransition {
    Enter {
        epoch: usize,
    },
    Switch {
        epoch: usize,
        previous: Bounds<Pixels>,
        current: Bounds<Pixels>,
    },
}

/// Per-window tooltip provider and overlay.
///
/// Show requests are ignored on iOS and Android, where touch input must not
/// open hover tooltips. This does not control GPUI's native `.tooltip()` API.
///
/// Registered as a [`RootPlugin`], it is the window's managed-tooltip overlay
/// that [`Root::tooltip_overlay`] and the other `Root` tooltip helpers reach.
pub struct TooltipOverlay {
    enabled: bool,
    content: Option<TooltipRequest>,
    /// The trigger the pointer entered last, whose tooltip is shown or pending.
    active_trigger_bounds: Option<Bounds<Pixels>>,
    previous_bounds: Option<Bounds<Pixels>>,
    epoch: usize,
    had_recent_tooltip: bool,
    animation_epoch: usize,
    is_switching: bool,
    /// The trigger the last press landed on, for [`TooltipOverlay::flash_pressed`].
    pressed: Option<TooltipRequest>,
    /// Whether a mouse move is being handled right now, so a hover that starts is the pointer's doing.
    pointer_moving: Rc<Cell<bool>>,
    /// The trigger that came under a resting pointer, and where the pointer rests: its tooltip
    /// waits for a move ([`TooltipOverlay::request_show_on_hover`]).
    resting: Option<(TooltipRequest, Point<Pixels>)>,
    show_task: Option<Task<()>>,
    hide_task: Option<Task<()>>,
    renderer: TooltipRenderer,
}

impl TooltipOverlay {
    pub fn new() -> Self {
        Self {
            enabled: !crate::is_mobile(),
            content: None,
            active_trigger_bounds: None,
            previous_bounds: None,
            epoch: 0,
            had_recent_tooltip: false,
            animation_epoch: 0,
            is_switching: false,
            pressed: None,
            pointer_moving: Rc::default(),
            resting: None,
            show_task: None,
            hide_task: None,
            renderer: Rc::new(|view, _, _, _| div().child(view).into_any_element()),
        }
    }

    pub fn render_with(
        mut self,
        renderer: impl Fn(AnyView, TooltipTransition, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.renderer = Rc::new(renderer);
        self
    }

    fn next_epoch(&mut self) -> usize {
        self.epoch += 1;
        self.epoch
    }

    /// [`TooltipOverlay::request_show`] for a trigger whose hover started.
    ///
    /// CDXC:Tooltips 2026-12-26 WHY:
    /// A hover also starts when the content changes under a pointer that rests: after Dismiss in Catch up, Reply came to stand where Dismiss was, and its tooltip opened over the Undo notice nobody had moved toward. So a trigger that merely appeared under the pointer shows its tooltip only once the pointer moves on it, by more than a resting hand's drift.
    pub fn request_show_on_hover(
        &mut self,
        content: TooltipRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pointer_moving.get() {
            self.resting = None;
            self.request_show(content, window, cx);
        } else {
            self.resting = Some((content, window.mouse_position()));
        }
    }

    /// The pointer moved to `position` on the trigger at `trigger_bounds`: one it rested on may
    /// show its tooltip now. The trigger itself reports this, so one that is gone never shows.
    pub fn pointer_moved_on(
        &mut self,
        trigger_bounds: Bounds<Pixels>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moved = self.resting.as_ref().is_some_and(|(content, rested_at)| {
            content.trigger_bounds == trigger_bounds
                && (position - *rested_at).magnitude() > f64::from(RESTING_DRIFT)
        });
        if !moved {
            return;
        }
        if let Some((content, _)) = self.resting.take() {
            self.request_show(content, window, cx);
        }
    }

    /// Request showing a tooltip. If another tooltip is active or was recently
    /// hidden, shows immediately with a slide animation. Otherwise starts a delay.
    /// A [`TooltipRequest::discrete`] request always waits for its own delay.
    pub fn request_show(
        &mut self,
        content: TooltipRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Gate both delayed display and the immediate grace-period switch.
        // Keep this in Base so every managed component shares the policy.
        if !self.enabled || window.tooltips_suppressed() {
            return;
        }
        self.hide_task = None;
        self.active_trigger_bounds = Some(content.trigger_bounds);

        if let Some(show_delay) = content.discrete_show_delay {
            self.content = None;
            self.previous_bounds = None;
            self.had_recent_tooltip = false;
            self.is_switching = false;
            cx.notify();
            self.show_after(show_delay, content, window, cx);
            return;
        }

        let show_delay = content
            .show_delay
            .unwrap_or_else(|| TooltipDefaults::global(cx).show_delay);
        let was_visible = self.content.is_some();
        if was_visible || self.had_recent_tooltip || show_delay.is_zero() {
            self.previous_bounds = self.content.as_ref().map(|content| content.trigger_bounds);
            self.content = Some(content);
            self.show_task = None;
            self.is_switching = was_visible;
            self.animation_epoch += 1;
            cx.notify();
            return;
        }

        self.show_after(show_delay, content, window, cx);
    }

    fn show_after(
        &mut self,
        delay: Duration,
        content: TooltipRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.next_epoch();
        self.show_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.epoch != epoch {
                    return;
                }
                // A trigger removed while hovered (a closed row) never reports
                // its leave, so the pending show must check the pointer itself.
                // A menu that opened meanwhile (a right press) suppresses it too.
                if window.tooltips_suppressed()
                    || !content.trigger_bounds.contains(&window.mouse_position())
                {
                    this.clear_state();
                    return;
                }
                this.content = Some(content);
                this.previous_bounds = None;
                this.is_switching = false;
                this.animation_epoch += 1;
                cx.notify();
            });
        }));
    }

    /// Show a tooltip anchored to `trigger_bounds`, for an element that draws its own hoverable
    /// regions instead of giving each one a child element that could carry a managed tooltip.
    pub fn show_for_bounds(
        &mut self,
        trigger_bounds: Bounds<Pixels>,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_show(TooltipRequest::new(trigger_bounds, build), window, cx);
    }

    /// Show a tooltip at once, anchored to `trigger_bounds` in this window, for a trigger drawn in
    /// a child window over it: that trigger's hover never reaches this window, and a small child
    /// window cannot hold the tooltip itself. The caller owns the show delay and the hide.
    pub fn show_now(
        &mut self,
        trigger_bounds: Bounds<Pixels>,
        placement: ManagedTooltipPlacement,
        build: Rc<dyn Fn(&mut Window, &mut App) -> AnyView>,
        cx: &mut Context<Self>,
    ) {
        self.next_epoch();
        self.show_task = None;
        self.hide_task = None;
        self.active_trigger_bounds = Some(trigger_bounds);
        self.previous_bounds = None;
        self.had_recent_tooltip = false;
        self.is_switching = false;
        self.content = Some(TooltipRequest {
            build,
            trigger_bounds,
            placement,
            discrete_show_delay: None,
            show_delay: None,
            stays_on_press: false,
        });
        self.animation_epoch += 1;
        cx.notify();
    }

    /// Request hiding the current tooltip. Starts a brief grace period so that
    /// moving to another tooltip-bearing element feels instant.
    pub fn request_hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_task = None;
        self.active_trigger_bounds = None;
        self.hide_after_grace(window, cx);
    }

    /// Request hiding the tooltip of the trigger at `trigger_bounds`, which the pointer left.
    ///
    /// A `discrete` tooltip hides at once; any other keeps the grace period of
    /// [`TooltipOverlay::request_hide`].
    pub fn request_hide_for(
        &mut self,
        trigger_bounds: Bounds<Pixels>,
        discrete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Hover transitions can deliver the previous trigger's leave after the
        // next trigger's enter. Never let that stale leave hide the new tooltip.
        // A trigger that moved while hovered (a scroll, a list reorder) reports
        // its leave with new bounds; it is only stale while the pointer really is
        // over the trigger the tooltip was shown for.
        if self.active_trigger_bounds != Some(trigger_bounds)
            && self
                .active_trigger_bounds
                .is_some_and(|active| active.contains(&window.mouse_position()))
        {
            return;
        }

        self.resting = None;
        self.show_task = None;
        self.active_trigger_bounds = None;

        if discrete {
            self.next_epoch();
            let was_visible = self.content.take().is_some();
            self.previous_bounds = None;
            self.had_recent_tooltip = false;
            self.is_switching = false;
            self.hide_task = None;
            if was_visible {
                cx.notify();
            }
            return;
        }

        self.hide_after_grace(window, cx);
    }

    fn hide_after_grace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.content.is_none() {
            return;
        }
        let epoch = self.next_epoch();
        let grace_period = TooltipDefaults::global(cx).grace_period;
        self.had_recent_tooltip = true;
        self.hide_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(grace_period).await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.epoch == epoch {
                    this.content = None;
                    this.previous_bounds = None;
                    this.had_recent_tooltip = false;
                    cx.notify();
                }
            });
        }));
    }

    /// Hide the tooltip because its trigger was pressed, and remember the trigger for
    /// [`TooltipOverlay::flash_pressed`].
    pub fn press(&mut self, trigger: TooltipRequest, cx: &mut Context<Self>) {
        self.hide(cx);
        self.pressed = Some(trigger);
    }

    /// Shows `build`'s view for `duration` in place of the tooltip of the trigger just pressed,
    /// while the pointer is still on it, then shows that trigger's own tooltip again or hides.
    /// Returns false when the pointer is not on the last pressed trigger.
    pub fn flash_pressed(
        &mut self,
        duration: Duration,
        build: Rc<dyn Fn(&mut Window, &mut App) -> AnyView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pressed) = self.pressed.take() else {
            return false;
        };
        if window.last_input_was_keyboard()
            || !pressed.trigger_bounds.contains(&window.mouse_position())
        {
            return false;
        }
        self.show_now(pressed.trigger_bounds, pressed.placement, build, cx);
        let epoch = self.epoch;
        self.hide_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.epoch != epoch {
                    return;
                }
                if pressed.trigger_bounds.contains(&window.mouse_position()) {
                    this.show_now(pressed.trigger_bounds, pressed.placement, pressed.build, cx);
                } else {
                    this.hide(cx);
                }
            });
        }));
        true
    }

    /// Dismiss the tooltip and cancel any pending show.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if self.clear_state() {
            cx.notify();
        }
    }

    fn clear_state(&mut self) -> bool {
        let changed = self.content.is_some()
            || self.active_trigger_bounds.is_some()
            || self.previous_bounds.is_some()
            || self.had_recent_tooltip
            || self.is_switching
            || self.show_task.is_some()
            || self.hide_task.is_some();
        self.content = None;
        self.active_trigger_bounds = None;
        self.previous_bounds = None;
        self.had_recent_tooltip = false;
        self.is_switching = false;
        self.resting = None;
        self.show_task = None;
        self.hide_task = None;
        changed
    }
}

impl Default for TooltipOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl RootPlugin for TooltipOverlay {}

impl Render for TooltipOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Hover listeners run in the bubble phase of the same move, before the deferred reset.
        let pointer_moving = self.pointer_moving.clone();
        let move_watch = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        pointer_moving.set(true);
                        let pointer_moving = pointer_moving.clone();
                        cx.defer(move |_| pointer_moving.set(false));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        if window.tooltips_suppressed() {
            return div().child(move_watch).into_any_element();
        }
        let Some(content) = self.content.as_ref() else {
            return div().child(move_watch).into_any_element();
        };
        let view = (content.build)(window, cx);
        let presented_view = view.clone();
        let trigger_bounds = content.trigger_bounds;
        let placement = content.placement;
        let stays_on_press = content.stays_on_press;
        let transition = match (self.is_switching, self.previous_bounds) {
            (true, Some(previous)) => TooltipTransition::Switch {
                epoch: self.animation_epoch,
                previous,
                current: trigger_bounds,
            },
            _ => TooltipTransition::Enter {
                epoch: self.animation_epoch,
            },
        };
        let rendered = (self.renderer)(view, transition, window, cx);

        // A managed tooltip otherwise only hides on its trigger's hover-leave, which
        // never arrives when the trigger is removed or replaced while hovered (a list
        // row closed from under the pointer). While one is showing, the overlay itself
        // dismisses it on any press, on any scroll, and once the pointer is off the trigger.
        let overlay = cx.entity().downgrade();
        let dismiss_guard = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let on_press = overlay.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && !(stays_on_press && trigger_bounds.contains(&event.position))
                    {
                        let _ = on_press.update(cx, |overlay, cx| overlay.hide(cx));
                    }
                });
                // A scroll moves the content out from under the tooltip it belongs to.
                let on_scroll = overlay.clone();
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = on_scroll.update(cx, |overlay, cx| overlay.hide(cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && !trigger_bounds.contains(&event.position)
                    {
                        let _ = overlay.update(cx, |overlay, cx| overlay.hide(cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();

        // The room between the native views on the trigger's row; a bubble wider than it wraps
        // (the component `Tooltip::render` explains the min-width chain that lets it).
        // CDXC:Tooltips 2026-11-21 WHY: the user saw the sidebar rail's tooltips "very squished"
        // (one letter a line) with the sidebar collapsed: a page's native browser view starts
        // right at the rail, so the room was the rail's width. A presented tooltip draws in a
        // window of its own above native views and keeps its placement (see the positioner), so
        // only the window's width bounds it, as on a row with no native view.
        let occlusions: &[Bounds<Pixels>] = if window.tooltip_presenter_active() {
            &[]
        } else {
            window.native_occlusions()
        };
        let gap = native_occlusion_row_gap(trigger_bounds, occlusions, window.viewport_size());
        let mut room = gap.end - gap.start - WINDOW_MARGIN * 2.;
        // Too narrow to read in (the rail beside a page, CDXC:Tooltips 2026-12-05 on gpui's
        // `NativeViewCover`): take the window's width and cover the views instead.
        let cover = NativeViewCover::for_room(room, cx);
        if cover.is_some() {
            room = window.viewport_size().width - WINDOW_MARGIN * 2.;
        }
        let rendered = div()
            .flex()
            .min_w_0()
            .when(room > px(0.), |el| el.max_w(room))
            .child(rendered)
            .into_any_element();

        let tooltip = deferred(
            TooltipOverlayPositioner {
                trigger_bounds,
                placement,
                children: vec![rendered],
                view: Some(presented_view),
                cover,
            }
            .into_any_element(),
        )
        .with_priority(TOOLTIP_PRIORITY);

        div()
            .child(move_watch)
            .child(dismiss_guard)
            .child(tooltip)
            .into_any_element()
    }
}

impl Root {
    /// The window's managed-tooltip overlay, when its root mounts one.
    pub fn tooltip_overlay(window: &Window, cx: &App) -> Option<Entity<TooltipOverlay>> {
        window.root::<Root>()??.read(cx).plugin::<TooltipOverlay>()
    }

    /// Dismiss the window's managed tooltip and cancel any pending show.
    ///
    /// A managed tooltip only hides on its trigger's hover-leave, which never
    /// arrives when the trigger is removed from the tree while hovered; callers
    /// that remove a trigger (a view switch, a closing menu) dismiss it here.
    pub fn hide_tooltip(window: &Window, cx: &mut App) {
        if let Some(overlay) = Self::tooltip_overlay(window, cx) {
            overlay.update(cx, |overlay, cx| overlay.hide(cx));
        }
    }

    /// Hide this window's tooltips, managed and element ones alike, until the returned guard drops.
    ///
    /// Held by a menu for the window it was opened from: a tooltip pending on the pressed trigger
    /// would otherwise show over the menu, since that trigger never reports a hover-leave while the
    /// menu covers it.
    ///
    /// CDXC:Tooltips 2026-09-30 DECISION:
    /// User: "fix gpui chat view so tooltip doesn't appear when context menu is shown ... in the sidebar too make sure this doesn't happen and the files list in docs". The chat's menus (`native_chat/option_menu/window.rs`), the sidebar's menu (`native_sidebar/menus.rs`) and every app context menu (`context_menu.rs`, with Docs' files list drawer added by `native_docs/actions.rs`) each hold this guard while they are open.
    pub fn suppress_tooltips(window: &mut Window, cx: &mut App) -> gpui::TooltipSuppression {
        Self::hide_tooltip(window, cx);
        window.suppress_tooltips()
    }

    /// Show a managed tooltip in this window at once, anchored to `trigger_bounds` (in this
    /// window's coordinates), for a trigger that lives in a child window over it and so never
    /// reports its hover here. The caller owns the delay; dismiss it with [`Root::hide_tooltip`].
    pub fn show_tooltip_for_bounds(
        window: &Window,
        cx: &mut App,
        trigger_bounds: Bounds<Pixels>,
        placement: ManagedTooltipPlacement,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) {
        if let Some(overlay) = Self::tooltip_overlay(window, cx) {
            overlay.update(cx, |overlay, cx| {
                overlay.show_now(trigger_bounds, placement, Rc::new(build), cx)
            });
        }
    }

    /// Shows `build`'s view for `duration` as the tooltip of the managed-tooltip trigger the last
    /// press in this window landed on, when the pointer is still on it, then gives the trigger its
    /// own tooltip back. Returns false, showing nothing, otherwise.
    pub fn flash_pressed_tooltip(
        window: &mut Window,
        cx: &mut App,
        duration: Duration,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> bool {
        let Some(overlay) = Self::tooltip_overlay(window, cx) else {
            return false;
        };
        overlay.update(cx, |overlay, cx| {
            overlay.flash_pressed(duration, Rc::new(build), window, cx)
        })
    }
}

/// Lays out a managed tooltip against its trigger for its [`ManagedTooltipPlacement`].
struct TooltipOverlayPositioner {
    trigger_bounds: Bounds<Pixels>,
    placement: ManagedTooltipPlacement,
    children: Vec<AnyElement>,
    /// The tooltip's view, handed to the window's tooltip presenter when one is set.
    view: Option<AnyView>,
    /// Set when the tooltip covers the native views it overlaps instead of moving out of them.
    cover: Option<NativeViewCover>,
}

impl IntoElement for TooltipOverlayPositioner {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TooltipOverlayPositioner {
    type RequestLayoutState = Vec<LayoutId>;
    /// Whether the tooltip went to the window's presenter instead of being painted here.
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout_ids = self
            .children
            .iter_mut()
            .map(|child| child.request_layout(window, cx))
            .collect::<Vec<_>>();
        let layout_id = window.request_layout(
            Style {
                position: Position::Absolute,
                display: Display::Flex,
                ..Style::default()
            },
            child_layout_ids.iter().copied(),
            cx,
        );
        (layout_id, child_layout_ids)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout_ids: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if child_layout_ids.is_empty() {
            return false;
        }

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        for child_layout_id in child_layout_ids.iter() {
            let child_bounds = window.layout_bounds(*child_layout_id);
            child_min = child_min.min(&child_bounds.origin);
            child_max = child_max.max(&child_bounds.bottom_right());
        }

        let tooltip_size = (child_max - child_min).into();
        let frame = frame_insets(
            window.window_decorations(),
            window.client_inset().unwrap_or(px(0.)),
        );
        // CDXC:Tooltips 2026-10-25 WHY: a presented tooltip draws in its own window (Ghostex's frosted tooltip host), which keeps it inside the app's main window; clamping it to this window too pinned a card wider than a narrow child window (the floating Files list) to that window's left edge, so it ran past the main window's right edge instead of opening leftwards under its trigger.
        let tooltip_bounds = tooltip_bounds(
            self.trigger_bounds,
            tooltip_size,
            window.viewport_size(),
            frame.map(|inset| *inset + WINDOW_MARGIN),
            self.placement,
            !window.tooltip_presenter_active(),
        );
        // CDXC:Tooltips 2026-09-24 SEE-ALSO: gpui's `Window::occlude_native_region` and its stock tooltip prepaint (`window.rs`), which dodge the same regions the same way; the desktop's CEF element records them.
        // CDXC:Tooltips 2026-10-25 WHY: a presented tooltip draws in a window of its own above
        // native views (Ghostex's frosted tooltip host), so it keeps its placement instead of being
        // pushed out of their frames (gpui's stock tooltip prepaint does the same).
        let tooltip_bounds = if window.tooltip_presenter_active() {
            tooltip_bounds
        } else if let Some(cover) = self.cover.as_ref() {
            cover.cover_overlapped(tooltip_bounds, window);
            tooltip_bounds
        } else {
            // No place clears a page that fills the window under the trigger's bar: cover it
            // (CDXC:Tooltips 2026-12-25 on gpui's `NativeViewCover::dodge_or_cover`).
            let (tooltip_bounds, cover) = NativeViewCover::dodge_or_cover(
                tooltip_bounds,
                window.native_occlusions(),
                Bounds::new(Point::default(), window.viewport_size()),
                Some(self.trigger_bounds),
                cx,
            );
            if let Some(cover) = cover {
                cover.cover_overlapped(tooltip_bounds, window);
            }
            tooltip_bounds
        };

        // Ghostex: a window with a tooltip presenter draws its tooltips in a window of their own
        // (the desktop's frosted tooltip host), so this one only reports where it would go.
        if window.tooltip_presenter_active()
            && let Some(view) = self.view.clone()
        {
            window.present_tooltip(view, tooltip_bounds);
            return true;
        }

        let offset = tooltip_bounds.origin - bounds.origin;
        let offset = point(offset.x.round(), offset.y.round());
        window.with_element_offset(offset, |window| {
            for child in &mut self.children {
                child.prepaint(window, cx);
            }
        });
        false
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        presented: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *presented {
            return;
        }
        for child in &mut self.children {
            child.paint(window, cx);
        }
    }
}

/// An unstyled tooltip positioner with viewport-aware flipping and clamping.
///
/// This is a tooltip-named view of [`crate::Positioner`]'s side placement. It
/// adds no element of its own; the shared positioner is what gets rendered.
pub struct TooltipPositioner(Positioner);

impl TooltipPositioner {
    pub fn new(trigger_bounds: Bounds<Pixels>) -> Self {
        Self(Positioner::side(trigger_bounds).margin(WINDOW_MARGIN))
    }

    pub fn placement(mut self, placement: Placement) -> Self {
        self.0 = self.0.placement(placement);
        self
    }
}

impl ParentElement for TooltipPositioner {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.0.extend(elements);
    }
}

impl IntoElement for TooltipPositioner {
    type Element = Positioner;

    fn into_element(self) -> Self::Element {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, point, size};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[gpui::test]
    fn provider_owns_grace_switch_and_dismiss(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| TooltipOverlay::new()));
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            state.update(cx, |tooltip, cx| {
                tooltip.had_recent_tooltip = true;
                tooltip.request_show(
                    TooltipRequest::new(bounds(0., 0., 20., 20.), |_, _| {
                        panic!("content is not rendered by this lifecycle test")
                    }),
                    window,
                    cx,
                );
            });
        });
        cx.update(|_, cx| assert!(state.read(cx).content.is_some()));

        cx.update(|_, cx| {
            state.update(cx, |tooltip, cx| tooltip.hide(cx));
        });
        cx.update(|_, cx| assert!(state.read(cx).content.is_none()));
    }

    #[gpui::test]
    fn show_delay_follows_defaults_and_request_override(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            TooltipDefaults::new()
                .with_show_delay(Duration::from_millis(100))
                .install(cx)
        });
        // The delayed show updates the overlay in the window it was drawn in.
        let (state, cx) = cx.add_window_view(|_, _| TooltipOverlay::new());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let request = || {
            TooltipRequest::new(bounds(0., 0., 20., 20.), |_, cx| {
                cx.new(|_| gpui::Empty).into()
            })
        };

        cx.update(|window, cx| {
            state.update(cx, |tooltip, cx| {
                tooltip.request_show(request(), window, cx)
            });
        });
        cx.executor().advance_clock(Duration::from_millis(99));
        cx.run_until_parked();
        cx.update(|_, cx| assert!(state.read(cx).content.is_none()));
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        cx.update(|_, cx| assert!(state.read(cx).content.is_some()));

        cx.update(|_, cx| state.update(cx, |tooltip, cx| tooltip.hide(cx)));
        cx.update(|window, cx| {
            state.update(cx, |tooltip, cx| {
                tooltip.request_show(request().with_show_delay(Duration::ZERO), window, cx);
                assert!(tooltip.content.is_some());
                assert!(tooltip.show_task.is_none());
            });
        });
    }

    #[test]
    fn tooltip_priority_exceeds_popup_layer() {
        assert!(TOOLTIP_PRIORITY > crate::POPUP_PRIORITY);
    }

    #[gpui::test]
    fn disabled_provider_ignores_delayed_and_immediate_requests(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| {
            cx.new(|_| TooltipOverlay {
                enabled: false,
                ..TooltipOverlay::new()
            })
        });
        let cx = cx.add_empty_window();
        for had_recent_tooltip in [false, true] {
            cx.update(|window, cx| {
                state.update(cx, |tooltip, cx| {
                    tooltip.had_recent_tooltip = had_recent_tooltip;
                    tooltip.request_show(
                        TooltipRequest::new(bounds(0., 0., 20., 20.), |_, _| {
                            panic!("disabled tooltips must not build content")
                        }),
                        window,
                        cx,
                    );
                    assert!(tooltip.content.is_none());
                    assert!(tooltip.show_task.is_none());
                    assert!(tooltip.hide_task.is_none());
                    assert_eq!(tooltip.animation_epoch, 0);
                });
            });
        }
    }
}
