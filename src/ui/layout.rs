//! What fits at a given window size. One pure function decides, `App::relayout` applies it.

const NAV: i32 = 200; // library sidebar, minimum
const CONTENT: i32 = 400; // the page itself: two cards side by side
const PANEL: i32 = 300; // lyrics / up next, minimum

/// Below this the window is a player (art, lyric line, up next) rather than a browser.
const SMALL_WIDTH: i32 = 640;
const SMALL_HEIGHT: i32 = 480;

#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub small: bool,
    /// The library sidebar folds away so the page keeps its room next to the open panels.
    pub nav_collapsed: bool,
    /// Lyrics / up next float over the page instead of taking room from it.
    pub panels_overlay: bool,
    /// No room for lyrics and up next at once.
    pub one_panel: bool,
}

impl Layout {
    /// How many of lyrics / up next can be open.
    pub fn room(&self) -> i32 {
        match (self.small, self.one_panel) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        }
    }
}

pub fn layout(width: i32, height: i32, panels_open: i32) -> Layout {
    Layout {
        small: width < SMALL_WIDTH || height < SMALL_HEIGHT,
        nav_collapsed: width < SMALL_WIDTH || (panels_open > 0 && width < NAV + CONTENT + panels_open * PANEL),
        panels_overlay: width < CONTENT + PANEL,
        one_panel: width < CONTENT + 2 * PANEL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_keeps_its_room() {
        for w in (700..2000).step_by(10) {
            for n in 0..=2 {
                let n = n.min(layout(w, 800, 0).room());
                let l = layout(w, 800, n);
                let used = if l.nav_collapsed { 0 } else { NAV } + n * PANEL;
                assert!(w - used >= CONTENT.min(w), "{w}px with {n} panels leaves {}", w - used);
            }
        }
    }

    #[test]
    fn small_in_either_direction() {
        assert!(layout(500, 900, 0).small);
        assert!(layout(1200, 420, 0).small);
        assert!(!layout(800, 600, 0).small);
        assert!(!layout(1280, 800, 2).nav_collapsed);
    }
}
