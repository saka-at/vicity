//! The window at its start fits the screen it opens on. `tauri.conf.json` asks for 1360x884 (minimum 860x580)
//! logical pixels, which a small screen at a high display scale does not have (1366x768 at 150% leaves about
//! 910x480 above the taskbar). A window taller than the screen's work area would put Play under the taskbar or
//! below the screen's edge, so the size, the minimum and the position are brought inside the work area first. The
//! window keeps no size or position of its own between starts, so this is all there is to correct.

use tauri::{LogicalSize, PhysicalPosition, PhysicalSize, WebviewWindow};

/// A rectangle in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// What to change; `None` leaves that as it is.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fit {
    pub min: Option<(u32, u32)>,
    pub size: Option<(u32, u32)>,
    pub pos: Option<(i32, i32)>,
}

/// The window `win` with the minimum size `min` inside the work area `work`: the minimum no larger than the work
/// area, the size no larger either, and the window moved (as little as it takes) to lie inside it.
pub fn fit(win: Rect, min: (u32, u32), work: Rect) -> Fit {
    let mut out = Fit::default();
    if work.w == 0 || work.h == 0 {
        return out;
    }
    let new_min = (min.0.min(work.w), min.1.min(work.h));
    if new_min != min {
        out.min = Some(new_min);
    }
    let w = win.w.min(work.w).max(new_min.0);
    let h = win.h.min(work.h).max(new_min.1);
    if (w, h) != (win.w, win.h) {
        out.size = Some((w, h));
    }
    let clamp = |at: i32, len: u32, from: i32, room: u32| -> i32 {
        let last = from.saturating_add(room.saturating_sub(len) as i32);
        at.clamp(from, last)
    };
    let x = clamp(win.x, w, work.x, work.w);
    let y = clamp(win.y, h, work.y, work.h);
    if (x, y) != (win.x, win.y) {
        out.pos = Some((x, y));
    }
    out
}

/// Fits the window to the screen it is on (else the main one). Logical 860x580 is `tauri.conf.json`'s minimum.
/// [`fit`] works on the outer size (the frame's invisible resize borders included, which must fit too); the window's
/// size and minimum are set as inner sizes, so the frame is taken off again.
pub fn apply(window: &WebviewWindow) {
    let monitor = match window.current_monitor() {
        Ok(Some(m)) => m,
        _ => match window.primary_monitor() {
            Ok(Some(m)) => m,
            _ => return,
        },
    };
    let (Ok(pos), Ok(outer), Ok(inner)) = (
        window.outer_position(),
        window.outer_size(),
        window.inner_size(),
    ) else {
        return;
    };
    if window.is_maximized().unwrap_or(false) {
        return;
    }
    let frame = (
        outer.width.saturating_sub(inner.width),
        outer.height.saturating_sub(inner.height),
    );
    let scale = window.scale_factor().unwrap_or(1.0);
    let min = (
        (860.0 * scale).round() as u32 + frame.0,
        (580.0 * scale).round() as u32 + frame.1,
    );
    let area = monitor.work_area();
    let work = Rect {
        x: area.position.x,
        y: area.position.y,
        w: area.size.width,
        h: area.size.height,
    };
    let win = Rect {
        x: pos.x,
        y: pos.y,
        w: outer.width,
        h: outer.height,
    };
    let f = fit(win, min, work);
    let inner_of = |(w, h): (u32, u32)| {
        PhysicalSize::new(w.saturating_sub(frame.0), h.saturating_sub(frame.1))
    };
    // The minimum in logical pixels: a physical one would stay as it is when the window moves to a screen of
    // another scale (and be too large or too small there).
    if let Some(m) = f.min {
        let m = inner_of(m);
        let _ = window.set_min_size(Some(LogicalSize::new(
            f64::from(m.width) / scale,
            f64::from(m.height) / scale,
        )));
    }
    if let Some(s) = f.size {
        let _ = window.set_size(inner_of(s));
    }
    if let Some((x, y)) = f.pos {
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: fn(i32, i32, u32, u32) -> Rect = |x, y, w, h| Rect { x, y, w, h };

    #[test]
    fn a_window_that_fits_is_left_alone() {
        // 1920x1080 at 100%, the taskbar 48 high; the window centred.
        let work = R(0, 0, 1920, 1032);
        assert_eq!(
            fit(R(280, 74, 1360, 884), (860, 580), work),
            Fit::default()
        );
    }

    #[test]
    fn a_window_taller_than_the_screen_is_made_smaller_and_moved_in() {
        // A 1366x768 screen at 150% leaves 1366x720 physical (910x480 logical).
        // Request 1360x884 logical or 2040x1326 physical with a 1290x870 minimum.
        let work = R(0, 0, 1366, 720);
        let f = fit(R(-337, -303, 2040, 1326), (1290, 870), work);
        assert_eq!(f.min, Some((1290, 720)));
        assert_eq!(f.size, Some((1366, 720)));
        assert_eq!(f.pos, Some((0, 0)));
    }

    #[test]
    fn a_window_off_the_screen_comes_back() {
        let work = R(0, 0, 1920, 1032);
        // past the right and the bottom edge
        let f = fit(R(1500, 900, 1080, 700), (860, 580), work);
        assert_eq!(f.size, None);
        assert_eq!(f.pos, Some((840, 332)));
        // above and left of a second screen at the left (negative coordinates)
        let left = R(-1920, 0, 1920, 1040);
        assert_eq!(
            fit(R(-2500, -50, 1080, 700), (860, 580), left).pos,
            Some((-1920, 0))
        );
    }

    #[test]
    fn a_minimum_larger_than_the_screen_is_lowered_to_it() {
        let work = R(0, 0, 800, 560);
        let f = fit(R(0, 0, 860, 580), (860, 580), work);
        assert_eq!(f.min, Some((800, 560)));
        assert_eq!(f.size, Some((800, 560)));
        assert_eq!(f.pos, None);
    }

    #[test]
    fn no_work_area_changes_nothing() {
        assert_eq!(
            fit(R(0, 0, 1080, 700), (860, 580), R(0, 0, 0, 0)),
            Fit::default()
        );
    }
}
