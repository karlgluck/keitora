//! The rail's width, dragged from the handle on its right edge. The width is kept between
//! [`RAIL_MIN_WIDTH`] and [`RAIL_MAX_WIDTH`], and never so wide that the stage beside it
//! gets narrower than [`STAGE_MIN_WIDTH`]. A double-click on the handle puts it back to
//! the default.

use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::config::RAIL_WIDTH;

pub const RAIL_MIN_WIDTH: f32 = 220.0;
pub const RAIL_MAX_WIDTH: f32 = 640.0;
/// The narrowest the stage beside the rail is squeezed to by a wider rail.
pub const STAGE_MIN_WIDTH: f32 = 360.0;
/// The handle's grab width, straddling the rail's border.
pub const HANDLE_WIDTH: f32 = 6.0;

/// What the rail's handle carries while it is dragged (GPUI's typed drag payload).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailResize;

/// The drag shows nothing under the pointer: the rail itself follows it.
pub struct RailResizeGhost;

impl Render for RailResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// `width` kept in range for a window `window_width` wide.
pub fn clamp_rail_width(width: f32, window_width: f32) -> f32 {
    if !width.is_finite() {
        return RAIL_WIDTH;
    }
    let max = (window_width - STAGE_MIN_WIDTH).min(RAIL_MAX_WIDTH);
    width.min(max).max(RAIL_MIN_WIDTH)
}

/// A stored width: a finite number in range, else nothing (the default applies).
pub fn rail_width_from_stored(v: Option<&serde_json::Value>) -> Option<f32> {
    let w = v?.as_f64()? as f32;
    (w.is_finite() && (RAIL_MIN_WIDTH..=RAIL_MAX_WIDTH).contains(&w)).then_some(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_width_in_range_is_kept() {
        assert_eq!(clamp_rail_width(400.0, 1600.0), 400.0);
    }

    #[test]
    fn a_width_is_held_between_the_bounds() {
        assert_eq!(clamp_rail_width(100.0, 1600.0), RAIL_MIN_WIDTH);
        assert_eq!(clamp_rail_width(2000.0, 4000.0), RAIL_MAX_WIDTH);
    }

    #[test]
    fn the_stage_keeps_its_minimum_in_a_narrow_window() {
        assert_eq!(clamp_rail_width(600.0, 900.0), 900.0 - STAGE_MIN_WIDTH);
    }

    #[test]
    fn a_window_too_narrow_for_both_still_gets_the_minimum_rail() {
        assert_eq!(clamp_rail_width(400.0, 300.0), RAIL_MIN_WIDTH);
    }

    #[test]
    fn a_width_that_is_not_a_number_falls_back_to_the_default() {
        assert_eq!(clamp_rail_width(f32::NAN, 1600.0), RAIL_WIDTH);
    }

    #[test]
    fn only_a_width_in_range_is_read_back() {
        assert_eq!(rail_width_from_stored(Some(&json!(420.0))), Some(420.0));
        assert_eq!(rail_width_from_stored(Some(&json!(10))), None);
        assert_eq!(rail_width_from_stored(Some(&json!(9999))), None);
        assert_eq!(rail_width_from_stored(Some(&json!("wide"))), None);
        assert_eq!(rail_width_from_stored(None), None);
    }
}
