//! Right-clicking the page used to do nothing at all: only left clicks were
//! handled. These pin the pieces the new context menu is built from — what a
//! click lands on (link first, then image) and the rule that navigation
//! dismisses an open menu.

use rust_browser::app::{hit_test_display_list, BrowserApp, PageContextMenu};
use eframe::egui;
use rust_browser::layout::Rect;
use rust_browser::render::{DisplayItem, DisplayList, InteractiveLink};

const OFFSET: egui::Vec2 = egui::Vec2::new(10.0, 20.0);
const FIXED_OFFSET: egui::Vec2 = egui::Vec2::new(0.0, 0.0);

fn list() -> DisplayList {
    DisplayList {
        items: vec![DisplayItem::Image {
            rect: Rect::new(40.0, 40.0, 20.0, 20.0),
            src: "img.png".to_string(),
            alt: String::new(),
        }],
        fixed: vec![DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 100.0, 10.0),
            src: "banner.png".to_string(),
            alt: String::new(),
        }],
        links: vec![
            InteractiveLink {
                rect: Rect::new(0.0, 100.0, 50.0, 12.0),
                href: "/docs".to_string(),
                fixed: false,
            },
            InteractiveLink {
                rect: Rect::new(0.0, 0.0, 100.0, 10.0),
                href: "https://example.com/banner".to_string(),
                fixed: true,
            },
        ],
    }
}

/// The click lands at screen coordinates; page coordinates divide by zoom.
fn screen_at(x: f32, y: f32) -> egui::Pos2 {
    egui::Pos2::new(x, y)
}

#[test]
fn a_link_beats_the_image_it_sits_on() {
    // The fixed banner link and the fixed banner image cover the same rect.
    let (href, img) = hit_test_display_list(&list(), screen_at(5.0, 5.0), OFFSET, FIXED_OFFSET, 1.0);
    assert_eq!(href.as_deref(), Some("https://example.com/banner"));
    assert!(img.is_none(), "a link wrapped around an image is a link");
}

#[test]
fn an_image_without_a_link_reports_its_own_address() {
    // Page point (50, 50) inside the image rect (40..60, 40..60); the screen
    // position adds the document offset the painter uses.
    let (href, img) = hit_test_display_list(&list(), screen_at(60.0, 70.0), OFFSET, FIXED_OFFSET, 1.0);
    assert!(href.is_none());
    assert_eq!(img.as_deref(), Some("img.png"));
}

#[test]
fn zoom_scales_the_hit_point() {
    // Same page point as the zoom-1 test, but screen distance = page * zoom
    // because the page is painted at zoom 2.
    let (href, img) = hit_test_display_list(&list(), screen_at(110.0, 120.0), OFFSET, FIXED_OFFSET, 2.0);
    assert!(href.is_none());
    assert_eq!(img.as_deref(), Some("img.png"));
}

#[test]
fn nothing_under_the_cursor_hits_nothing() {
    let (href, img) = hit_test_display_list(&list(), screen_at(1000.0, 1000.0), OFFSET, FIXED_OFFSET, 1.0);
    assert!(href.is_none() && img.is_none());
}

#[test]
fn navigation_dismisses_an_open_menu() {
    let mut app = BrowserApp::new();
    app.open_new_tab("about:blank".to_string());
    let open = PageContextMenu {
        pos: egui::Pos2::new(50.0, 50.0),
        href: Some("/docs".to_string()),
        image_src: None,
    };
    app.page_context_menu = Some(open.clone());

    app.reload();
    assert!(app.page_context_menu.is_none(), "reload must close the menu");
    app.page_context_menu = Some(open.clone());
    app.navigate_active_tab("https://example.com");
    assert!(app.page_context_menu.is_none(), "navigating must close the menu");
    app.page_context_menu = Some(open.clone());
    app.go_back();
    assert!(app.page_context_menu.is_none(), "going back must close the menu");
    app.page_context_menu = Some(open.clone());
    app.go_forward();
    assert!(app.page_context_menu.is_none(), "going forward must close the menu");
    app.page_context_menu = Some(open);
    app.open_new_tab("about:blank".to_string());
    assert!(app.page_context_menu.is_none(), "opening a tab must close the menu");
}
