//! What the one app window shows (OS3h-2). No Tauri types.
//!
//! The window holds the shell's own webview (its local pages) and one webview per Wrapt that was
//! opened. Exactly one of them is in front. A Wrapt that goes behind stays loaded, like a
//! background tab, until it is closed or the window closes.

/// What is in front of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Front {
    /// One of the shell's own pages (Start, the Wrapt list, Starting, a notice).
    Page,
    /// The webview of this Wrapt.
    Wrapt(String),
}

/// The window's state. `loaded` is in order of last use, the Wrapt most recently in front last.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Screen {
    front: Option<Front>,
    loaded: Vec<String>,
}

impl Screen {
    /// What is in front, `None` while there is no window.
    #[must_use]
    pub const fn front(&self) -> Option<&Front> {
        self.front.as_ref()
    }

    /// Whether the Wrapt's webview exists.
    #[must_use]
    pub fn is_loaded(&self, id: &str) -> bool {
        self.loaded.iter().any(|l| l == id)
    }

    /// The Wrapts whose webviews exist, least recently in front first.
    #[must_use]
    pub fn loaded(&self) -> &[String] {
        &self.loaded
    }

    /// The Wrapt "Back" returns to: the one most recently in front, if it is still loaded.
    #[must_use]
    pub fn return_target(&self) -> Option<&str> {
        self.loaded.last().map(String::as_str)
    }

    /// A shell page comes to the front; every Wrapt stays loaded and keeps its place.
    pub fn show_page(&mut self) {
        self.front = Some(Front::Page);
    }

    /// The Wrapt comes to the front. Returns whether its webview is new.
    pub fn show_wrapt(&mut self, id: &str) -> bool {
        let existed = self.is_loaded(id);
        self.loaded.retain(|l| l != id);
        self.loaded.push(id.to_owned());
        self.front = Some(Front::Wrapt(id.to_owned()));
        !existed
    }

    /// The Wrapt's webview is gone. Returns whether it was in front, in which case the list of
    /// Wrapts comes to the front.
    pub fn close_wrapt(&mut self, id: &str) -> bool {
        self.loaded.retain(|l| l != id);
        let was_front = self.front == Some(Front::Wrapt(id.to_owned()));
        if was_front {
            self.front = Some(Front::Page);
        }
        was_front
    }

    /// The window closed, and every webview with it.
    pub fn window_closed(&mut self) {
        self.front = None;
        self.loaded.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_shows_and_nothing_is_loaded() {
        let mut s = Screen::default();
        assert_eq!(s.front(), None);
        s.show_page();
        assert_eq!(s.front(), Some(&Front::Page));
        assert!(s.loaded().is_empty());
        assert_eq!(s.return_target(), None);
    }

    #[test]
    fn opening_a_wrapt_shows_and_loads_it_once() {
        let mut s = Screen::default();
        assert!(s.show_wrapt("a"));
        assert_eq!(s.front(), Some(&Front::Wrapt("a".into())));
        assert!(!s.show_wrapt("a"), "the second open reuses the webview");
        assert_eq!(s.loaded(), ["a"]);
    }

    #[test]
    fn opening_another_hides_the_first_and_keeps_it_loaded() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_wrapt("b");
        assert_eq!(s.front(), Some(&Front::Wrapt("b".into())));
        assert!(s.is_loaded("a"));
        assert_eq!(s.loaded(), ["a", "b"]);
    }

    #[test]
    fn the_list_over_a_wrapt_keeps_it_as_the_return_target() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_wrapt("b");
        s.show_page();
        assert_eq!(s.front(), Some(&Front::Page));
        assert_eq!(s.return_target(), Some("b"));
    }

    #[test]
    fn back_returns_to_the_wrapt_most_recently_in_front() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_wrapt("b");
        s.show_wrapt("a");
        s.show_page();
        assert_eq!(s.return_target(), Some("a"));
        // Closing the return target while the list is up falls back to the one before it.
        assert!(!s.close_wrapt("a"));
        assert_eq!(s.front(), Some(&Front::Page));
        assert_eq!(s.return_target(), Some("b"));
    }

    #[test]
    fn closing_the_wrapt_in_front_shows_the_list_and_keeps_the_others() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_wrapt("b");
        assert!(s.close_wrapt("b"));
        assert_eq!(s.front(), Some(&Front::Page));
        assert_eq!(s.loaded(), ["a"]);
    }

    #[test]
    fn closing_a_hidden_wrapt_changes_nothing_in_front() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_wrapt("b");
        assert!(!s.close_wrapt("a"));
        assert_eq!(s.front(), Some(&Front::Wrapt("b".into())));
        assert!(!s.close_wrapt("never-opened"));
        assert_eq!(s.loaded(), ["b"]);
    }

    #[test]
    fn nothing_loaded_means_no_return_target() {
        let mut s = Screen::default();
        s.show_page();
        assert_eq!(s.return_target(), None);
        s.show_wrapt("a");
        s.close_wrapt("a");
        assert_eq!(s.return_target(), None);
    }

    #[test]
    fn the_window_closing_clears_everything() {
        let mut s = Screen::default();
        s.show_wrapt("a");
        s.show_page();
        s.window_closed();
        assert_eq!(s.front(), None);
        assert!(s.loaded().is_empty());
        assert_eq!(s.return_target(), None);
    }
}
