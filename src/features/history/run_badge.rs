//! Where a run, a job or a step stands, as a round badge: a filled disc with
//! a check or a cross once it is over, a turning arc while it runs, a ring
//! while it waits, a struck-out ring when it was cancelled or skipped.
//!
//! Drawn here rather than shipped as glyphs, so the shapes are this app's own
//! and the colours come from the theme's run roles.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Bounds, ElementId, Hsla, IntoElement, PathBuilder,
    Pixels, Point, Window, canvas, div, point, prelude::*, px,
};

use crate::git::runs::{AnnotationLevel, RunState};
use crate::ui::theme::Theme;

/// One turn of the running arc.
const TURN: Duration = Duration::from_millis(900);
/// The ring's stroke, as a share of the badge.
const STROKE: f32 = 0.14;
/// The stroke of the mark cut out of a disc, as a share of the badge.
const MARK_STROKE: f32 = 0.14;

pub(super) fn run_badge(
    id: impl Into<ElementId>,
    state: RunState,
    size: f32,
    theme: &Theme,
) -> AnyElement {
    let tones = theme.runs;
    let stroke = (size * STROKE).max(1.5);
    match state {
        RunState::Success => disc(Mark::Check, tones.success, size, theme.bg),
        RunState::Failure => disc(Mark::Cross, tones.failure, size, theme.bg),
        RunState::Running => {
            let color = tones.running;
            div()
                .id(id.into())
                .flex_none()
                .size(px(size))
                .with_animation("turn", Animation::new(TURN).repeat(), move |badge, t| {
                    badge.child(ring(color, stroke, Some(t * TAU)))
                })
                .into_any_element()
        }
        RunState::Queued => div()
            .flex_none()
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border(px(stroke))
            .border_color(tones.running)
            .child(div().size(px(size * 0.3)).rounded_full().bg(tones.running))
            .into_any_element(),
        // GitHub marks a cancelled job, one that never got a runner
        // included, with a ring around a "!".
        RunState::Cancelled => marked_ring(tones.neutral, size, stroke),
        RunState::Skipped => div()
            .flex_none()
            .size(px(size))
            .child(struck(tones.neutral, stroke))
            .into_any_element(),
    }
}

/// An annotation's badge: a red disc with a cross for an error, a ring with
/// a "!" for a warning or a notice.
pub(super) fn note_badge(level: AnnotationLevel, size: f32, theme: &Theme) -> AnyElement {
    let tones = theme.runs;
    let stroke = (size * STROKE).max(1.5);
    match level {
        AnnotationLevel::Failure => disc(Mark::Cross, tones.failure, size, theme.bg),
        AnnotationLevel::Warning => marked_ring(tones.running, size, stroke),
        AnnotationLevel::Notice => marked_ring(tones.neutral, size, stroke),
    }
}

/// A ring with an upright "!" in it.
fn marked_ring(color: Hsla, size: f32, stroke: f32) -> AnyElement {
    let mark = canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let (centre, radius) = circle_in(bounds, stroke);
            let mut path = PathBuilder::stroke(px(stroke));
            full_circle(&mut path, centre, radius);
            path.move_to(point(centre.x, centre.y - px(radius * 0.5)));
            path.line_to(point(centre.x, centre.y + px(radius * 0.1)));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
            let dot = stroke * 0.75;
            let mut point_of = PathBuilder::fill();
            let at = point(centre.x, centre.y + px(radius * 0.45));
            full_circle(&mut point_of, at, dot);
            if let Ok(path) = point_of.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full();
    div()
        .flex_none()
        .size(px(size))
        .child(mark)
        .into_any_element()
}

/// What a disc has cut out of it.
#[derive(Clone, Copy)]
enum Mark {
    Check,
    Cross,
}

impl Mark {
    /// The strokes, in shares of the badge, drawn about its centre.
    fn strokes(self) -> &'static [&'static [(f32, f32)]] {
        match self {
            Self::Check => &[&[(0.29, 0.52), (0.44, 0.66), (0.71, 0.37)]],
            Self::Cross => &[&[(0.35, 0.35), (0.65, 0.65)], &[(0.65, 0.35), (0.35, 0.65)]],
        }
    }
}

/// A filled disc with a mark cut out of it in the background's colour.
/// Drawn rather than an icon: a glyph carries its own margins, which put it
/// off centre, and its stroke is too thin at this size.
fn disc(mark: Mark, color: Hsla, size: f32, cut: Hsla) -> AnyElement {
    let shape = canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let side = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
            let centre = bounds.center();
            let mut fill = PathBuilder::fill();
            full_circle(&mut fill, centre, side / 2.0);
            if let Ok(path) = fill.build() {
                window.paint_path(path, color);
            }
            let width = side * MARK_STROKE;
            let at = |(x, y): (f32, f32)| {
                point(
                    centre.x + px((x - 0.5) * side),
                    centre.y + px((y - 0.5) * side),
                )
            };
            let mut lines = PathBuilder::stroke(px(width));
            // Round ends and corners: GPUI leaves the stroke's caps square,
            // so each point gets a dot as wide as the line.
            let mut ends = PathBuilder::fill();
            for stroke in mark.strokes() {
                let Some((&first, rest)) = stroke.split_first() else {
                    continue;
                };
                lines.move_to(at(first));
                for &next in rest {
                    lines.line_to(at(next));
                }
                for &spot in *stroke {
                    full_circle(&mut ends, at(spot), width / 2.0);
                }
            }
            if let Ok(path) = lines.build() {
                window.paint_path(path, cut);
            }
            if let Ok(path) = ends.build() {
                window.paint_path(path, cut);
            }
        },
    )
    .size_full();
    div()
        .flex_none()
        .size(px(size))
        .child(shape)
        .into_any_element()
}

/// A faint full ring, and over it a quarter arc starting at `arc`, if any.
fn ring(color: Hsla, stroke: f32, arc: Option<f32>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let (centre, radius) = circle_in(bounds, stroke);
            let mut track = PathBuilder::stroke(px(stroke));
            full_circle(&mut track, centre, radius);
            if let Ok(path) = track.build() {
                window.paint_path(path, color.opacity(0.28));
            }
            let Some(start) = arc else {
                return;
            };
            let mut sweep = PathBuilder::stroke(px(stroke));
            sweep.move_to(on_circle(centre, radius, start));
            sweep.arc_to(
                point(px(radius), px(radius)),
                px(0.0),
                false,
                true,
                on_circle(centre, radius, start + FRAC_PI_2 * 1.2),
            );
            if let Ok(path) = sweep.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
}

/// A ring with a stroke across it, top right to bottom left.
fn struck(color: Hsla, stroke: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let (centre, radius) = circle_in(bounds, stroke);
            let mut path = PathBuilder::stroke(px(stroke));
            full_circle(&mut path, centre, radius);
            let reach = PI / 4.0;
            path.move_to(on_circle(centre, radius, -reach));
            path.line_to(on_circle(centre, radius, PI - reach));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
}

/// The centre and radius of the circle a stroke of this width fits in.
fn circle_in(bounds: Bounds<Pixels>, stroke: f32) -> (Point<Pixels>, f32) {
    let side = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
    (bounds.center(), (side - stroke) / 2.0)
}

fn full_circle(path: &mut PathBuilder, centre: Point<Pixels>, radius: f32) {
    let radii = point(px(radius), px(radius));
    path.move_to(on_circle(centre, radius, 0.0));
    path.arc_to(radii, px(0.0), false, true, on_circle(centre, radius, PI));
    path.arc_to(radii, px(0.0), false, true, on_circle(centre, radius, TAU));
}

/// The point at `angle` radians, clockwise from three o'clock.
fn on_circle(centre: Point<Pixels>, radius: f32, angle: f32) -> Point<Pixels> {
    point(
        centre.x + px(radius * angle.cos()),
        centre.y + px(radius * angle.sin()),
    )
}
