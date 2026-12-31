//! Scrolling for very long lists.
//!
//! GPUI positions are `f32` pixels. A log with 10 million lines is 200 million
//! pixels tall, and `f32` is not exact at that size: rows would jump. So we
//! keep the position as a row number (`f64`), and draw only the visible rows.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::{Bounds, Pixels, Point, Size, component::scroll::ScrollbarHandle, point, px, size};

/// The scrollbar sees a list that is never taller than this.
const MAX_SCROLLBAR_HEIGHT: f64 = 2_000_000.;

struct State {
    row_height: f32,
    bounds: Bounds<Pixels>,
    rows: usize,
    content_width: f32,
    /// The first visible row. 10.5 means that half of row 10 is hidden.
    top: f64,
    left: f32,
    /// Stay at the end when new lines arrive.
    follow: bool,
    /// Keep this row on the screen when the list changes its size, for example
    /// when the details panel opens. Forgotten when the user scrolls.
    keep: Option<usize>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            row_height: 20.,
            bounds: Bounds::default(),
            rows: 0,
            content_width: 0.,
            top: 0.,
            left: 0.,
            follow: false,
            keep: None,
        }
    }
}

impl State {
    fn show(&mut self, row: usize) {
        let row = row as f64;
        if row < self.top {
            self.set_top(row);
        } else if row + 1. > self.top + self.page() {
            self.set_top(row + 1. - self.page());
        }
    }

    fn page(&self) -> f64 {
        (self.bounds.size.height.as_f32() / self.row_height) as f64
    }

    fn max_top(&self) -> f64 {
        (self.rows as f64 - self.page()).max(0.)
    }

    fn set_top(&mut self, top: f64) {
        self.top = top.clamp(0., self.max_top());
    }

    fn set_left(&mut self, left: f32) {
        let max = (self.content_width - self.bounds.size.width.as_f32()).max(0.);
        self.left = left.clamp(0., max);
    }

    fn scrollbar_height(&self) -> f64 {
        (self.rows as f64 * self.row_height as f64).min(MAX_SCROLLBAR_HEIGHT)
    }
}

#[derive(Clone, Default)]
pub struct LogScroll(Rc<RefCell<State>>);

impl LogScroll {
    /// Update the sizes before drawing.
    pub fn set_content(&self, rows: usize, content_width: f32) {
        let mut state = self.0.borrow_mut();
        if rows < state.rows {
            state.keep = None; // A filter changed the row numbers.
        }
        state.rows = rows;
        state.content_width = content_width;
        let top = if state.follow { f64::MAX } else { state.top };
        state.set_top(top);
        let left = state.left;
        state.set_left(left);
    }

    /// It changes with the size of the text.
    pub fn set_row_height(&self, row_height: Pixels) {
        let mut state = self.0.borrow_mut();
        let changed = state.row_height != row_height.as_f32();
        state.row_height = row_height.as_f32();
        if changed && let Some(row) = state.keep {
            state.show(row);
        }
    }

    /// Save the size of the list. Returns true if it changed.
    pub fn set_bounds(&self, bounds: Bounds<Pixels>) -> bool {
        let mut state = self.0.borrow_mut();
        let changed = state.bounds != bounds;
        state.bounds = bounds;
        if changed && let Some(row) = state.keep {
            state.show(row);
        }
        changed
    }

    pub fn visible_rows(&self) -> Range<usize> {
        let state = self.0.borrow();
        let first = state.top.floor() as usize;
        let last = (state.top + state.page()).ceil() as usize;
        first..last.min(state.rows)
    }

    /// Where to draw a row, in pixels from the top of the list.
    pub fn row_offset(&self, row: usize) -> Pixels {
        let state = self.0.borrow();
        px(((row as f64 - state.top) * state.row_height as f64) as f32)
    }

    pub fn left(&self) -> Pixels {
        px(self.0.borrow().left)
    }

    /// Rows in one page, for the Page Up and Page Down keys.
    pub fn page_rows(&self) -> usize {
        (self.0.borrow().page() as usize).saturating_sub(1).max(1)
    }

    pub fn scroll_by(&self, delta: Point<Pixels>) {
        let mut state = self.0.borrow_mut();
        state.keep = None;
        if delta.y > px(0.) {
            state.follow = false;
        }
        let top = state.top - (delta.y.as_f32() / state.row_height) as f64;
        state.set_top(top);
        let left = state.left - delta.x.as_f32();
        state.set_left(left);
    }

    /// Move only if needed, so that the row is on the screen.
    pub fn reveal(&self, row: usize) {
        let mut state = self.0.borrow_mut();
        state.follow = false;
        state.keep = Some(row);
        state.show(row);
    }

    pub fn center(&self, row: usize) {
        let mut state = self.0.borrow_mut();
        state.follow = false;
        state.keep = Some(row);
        let top = row as f64 - (state.page() / 2.).floor();
        state.set_top(top);
    }

    pub fn follow(&self) -> bool {
        self.0.borrow().follow
    }

    pub fn set_follow(&self, follow: bool) {
        let mut state = self.0.borrow_mut();
        state.follow = follow;
        state.keep = None;
    }
}

impl ScrollbarHandle for LogScroll {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().bounds
    }

    fn content_size(&self) -> Size<Pixels> {
        let state = self.0.borrow();
        size(px(state.content_width), px(state.scrollbar_height() as f32))
    }

    fn offset(&self) -> Point<Pixels> {
        let state = self.0.borrow();
        let hidden = state.scrollbar_height() - state.bounds.size.height.as_f32() as f64;
        let part = if state.max_top() > 0. {
            state.top / state.max_top()
        } else {
            0.
        };
        point(px(-state.left), px(-(part * hidden) as f32))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let mut state = self.0.borrow_mut();
        state.keep = None;
        let hidden = state.scrollbar_height() - state.bounds.size.height.as_f32() as f64;
        if hidden > 0. {
            let top = -offset.y.as_f32() as f64 / hidden * state.max_top();
            state.follow &= top >= state.max_top();
            state.set_top(top);
        }
        state.set_left(-offset.x.as_f32());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll(rows: usize) -> LogScroll {
        let scroll = LogScroll::default();
        scroll.set_bounds(Bounds::new(point(px(0.), px(0.)), size(px(500.), px(400.))));
        scroll.set_content(rows, 1000.);
        scroll
    }

    #[test]
    fn rows_are_exact_in_huge_logs() {
        let scroll = scroll(500_000_000);
        scroll.center(499_999_000);
        let rows = scroll.visible_rows();
        assert_eq!(rows, 499_998_990..499_999_010);
        assert_eq!(scroll.row_offset(499_998_991), px(20.));
    }

    #[test]
    fn scrollbar_reaches_both_ends() {
        let scroll = scroll(500_000_000);
        scroll.set_offset(point(px(0.), px(-(2_000_000. - 400.))));
        assert_eq!(scroll.visible_rows().end, 500_000_000);
        scroll.set_offset(point(px(0.), px(0.)));
        assert_eq!(scroll.visible_rows().start, 0);
    }

    #[test]
    fn the_chosen_row_stays_visible() {
        let bounds = |height| Bounds::new(point(px(0.), px(0.)), size(px(500.), px(height)));
        let scroll = scroll(1000);
        scroll.center(998);
        scroll.set_bounds(bounds(200.));
        assert_eq!(scroll.visible_rows(), 989..999);
        scroll.scroll_by(point(px(0.), px(2000.)));
        scroll.set_bounds(bounds(100.));
        assert_eq!(scroll.visible_rows(), 889..894);
    }

    #[test]
    fn follow_stops_when_the_user_scrolls_up() {
        let scroll = scroll(100);
        scroll.set_follow(true);
        scroll.set_content(200, 1000.);
        assert_eq!(scroll.visible_rows(), 180..200);
        scroll.scroll_by(point(px(0.), px(20.)));
        scroll.set_content(300, 1000.);
        assert_eq!(scroll.visible_rows(), 179..199);
        assert!(!scroll.follow());
    }
}
