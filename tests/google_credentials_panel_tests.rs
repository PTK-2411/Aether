//! The credentials panel is the only route left to real Google web results, so
//! the promise it makes on screen has to hold: after saving, the page that asked
//! for the key must stop showing the answer that was written without it.

use rust_browser::app::BrowserApp;

#[test]
fn a_google_answer_is_marked_for_a_redraw_after_saving() {
    let mut app = BrowserApp::new();
    app.tabs[app.active_tab_idx].url = "https://www.google.com/search?q=rust+programming".to_string();
    assert!(
        app.visible_page_should_redraw_after_credentials(),
        "the page on screen was written by Google's refusal and must not survive the save"
    );
}

/// An answer from a third engine under a search address is the other page that
/// a saved Google key makes wrong.
#[test]
fn an_answer_from_another_engine_is_marked_too() {
    let mut app = BrowserApp::new();
    app.tabs[app.active_tab_idx].url = "https://www.bing.com/search?q=camels".to_string();
    assert!(app.visible_page_should_redraw_after_credentials());
}

/// A normal page never became a search answer, so reloading it after a save
/// would throw away the reader's scroll position for no reason.
#[test]
fn an_ordinary_page_is_left_where_it_is() {
    let mut app = BrowserApp::new();
    app.tabs[app.active_tab_idx].url = "https://example.com/".to_string();
    assert!(!app.visible_page_should_redraw_after_credentials());
    app.tabs[app.active_tab_idx].url =
        "https://en.wikipedia.org/wiki/Rust_(programming_language)".to_string();
    assert!(!app.visible_page_should_redraw_after_credentials());
}

/// A rejected value must leave a message the reader can act on and must not
/// claim the page is about to change.
#[test]
fn a_rejected_key_is_reported_and_changes_nothing() {
    let mut app = BrowserApp::new();
    app.tabs[app.active_tab_idx].url = "https://www.google.com/search?q=ads".to_string();
    let redraw = app
        .store_google_credentials("", "some-engine")
        .expect("the panel always answers with a message");
    assert!(!redraw, "a failed save must not reload the page");
    let (ok, message) = app.google_setup_status().expect("a message was left");
    assert!(!ok, "{message}");
    assert!(!message.is_empty(), "an empty message tells the reader nothing");
}

// Removing credentials uses the same decision as saving them, and neither one
// may reload a page that never asked. The Forget path shares
// `visible_page_should_redraw_after_credentials` with Save; its own file
// effects are covered by the save/clear tests in the network layer, and it is
// not called here so that a real saved key on this machine stays untouched.
