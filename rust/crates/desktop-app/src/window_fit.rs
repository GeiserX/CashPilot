//! L02: `DomReady` window sizing and primary-screen placement.
//!
//! Matches Go `window_fit.go` (`fitWindow`, `logicalPixels`) and `app.go:443-461`
//! (`DomReady`).

use serde::{Deserialize, Serialize};

pub const WINDOW_WIDTH: i32 = 1200;
pub const WINDOW_HEIGHT: i32 = 800;
pub const WINDOW_MIN_WIDTH: i32 = 900;
pub const WINDOW_MIN_HEIGHT: i32 = 640;

/// Desired window geometry and minimum bounds in logical (96-DPI) pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFit {
    pub w: i32,
    pub h: i32,
    pub min_w: i32,
    pub min_h: i32,
}

/// Result of `DesktopApp::dom_ready`: exact actions the window host should apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomReadyPlan {
    pub fit: WindowFit,
    pub resize_needed: bool,
    pub show: bool,
    pub position_primary: bool,
    pub tray_show_label: String,
    pub tray_quit_label: String,
}

/// Fit the main window into a work area of `work_w` x `work_h` logical pixels.
///
/// Returns `(fit, changed)` where `changed` is `false` when the default size
/// already fits or the work area is unknown (`<= 0`).
pub fn fit_window(work_w: i32, work_h: i32) -> (WindowFit, bool) {
    let mut fit = WindowFit {
        w: WINDOW_WIDTH,
        h: WINDOW_HEIGHT,
        min_w: WINDOW_MIN_WIDTH,
        min_h: WINDOW_MIN_HEIGHT,
    };
    if work_w <= 0 || work_h <= 0 {
        return (fit, false);
    }
    let mut changed = false;
    if fit.w > work_w {
        fit.w = work_w;
        changed = true;
    }
    if fit.h > work_h {
        fit.h = work_h;
        changed = true;
    }
    fit.min_w = fit.min_w.min(fit.w);
    fit.min_h = fit.min_h.min(fit.h);
    (fit, changed)
}

/// Convert physical screen pixels into 96-DPI logical pixels.
/// The product is taken in `i64`, so no input overflows; a quotient outside `i32`
/// saturates at its bound.
pub fn logical_pixels(physical: i32, dpi: i32) -> i32 {
    let effective_dpi = if dpi <= 0 { 96 } else { i64::from(dpi) };
    let logical = i64::from(physical) * 96 / effective_dpi;
    logical.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}
