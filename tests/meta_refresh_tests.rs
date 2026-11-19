//! Redirects written in markup instead of a 30x status, and the reason Google
//! gives when it refuses to answer a scriptless client. Fixtures are the shapes
//! recorded from live responses, kept offline.

use rust_browser::network::{js_gate_reason, meta_refresh_target};

const GOOGLE_INTERSTITIAL: &str = r#"<html><head><meta http-equiv="content-type" content="text/html; charset=UTF-8">
<meta http-equiv="refresh" content="0;url=/httpservice/retry/enablejs?sei=olvtaoqIPMTm1e8PssmWqAk">
<title>Please click here if you are not redirected within a few seconds</title></head>
<body><div class="emsg" data-emsg="SG_REL"></div></body></html>"#;

#[test]
fn a_refresh_in_markup_is_read_as_a_redirect() {
    assert_eq!(
        meta_refresh_target(GOOGLE_INTERSTITIAL).as_deref(),
        Some("/httpservice/retry/enablejs?sei=olvtaoqIPMTm1e8PssmWqAk")
    );
}

/// The capitalisation of the address is part of the address, and the charset
/// meta sits in front of the refresh meta without being one.
#[test]
fn the_address_keeps_its_case_and_the_wrong_meta_is_skipped() {
    let page = r#"<html><head>
    <meta http-equiv="Content-Type" content="text/html; charset=UTF-8">
    <META HTTP-EQUIV="REFRESH" CONTENT="5;URL=/Next/Page?ID=42">
    </head><body>Hop</body></html>"#;
    assert_eq!(meta_refresh_target(page).as_deref(), Some("/Next/Page?ID=42"));
}

#[test]
fn a_page_without_a_refresh_directive_points_nowhere() {
    assert_eq!(meta_refresh_target("<html><body><p>Nothing scheduled</p></body></html>"), None);
    let decoy = r#"<html><head><meta name="description" content="url=/fake">
    <meta charset="utf-8"></head><body>x</body></html>"#;
    assert_eq!(meta_refresh_target(decoy), None);
}

/// An empty target is not a redirect to the same page, which would loop.
#[test]
fn an_empty_target_is_refused() {
    let page = r#"<html><head><meta http-equiv="refresh" content="0;url="></head><body>x</body></html>"#;
    assert_eq!(meta_refresh_target(page), None);
}

#[test]
fn googles_own_words_about_the_javascript_gate_are_reported() {
    let reason = js_gate_reason(GOOGLE_INTERSTITIAL).expect("the interstitial says what it is");
    assert!(reason.contains("enable JavaScript"), "{reason}");
    assert!(reason.contains("no results"), "{reason}");
}

/// A real results page, or a page merely mentioning the path, is not the gate.
#[test]
fn a_page_that_answers_is_not_read_as_a_gate() {
    let real = r#"<html><body><div id="search"><a href="https://example.com/a">Result A</a>
    <a href="https://example.com/b">Result B</a><a href="https://example.com/c">Result C</a>
    </div></body></html>"#;
    assert_eq!(js_gate_reason(real), None);
    let discussing = "<html><body><p>We used to hit /httpservice/retry/enablejs years ago.</p></body></html>";
    assert!(js_gate_reason(discussing).is_some(), "a deliberate trade: the marker alone counts");
}
