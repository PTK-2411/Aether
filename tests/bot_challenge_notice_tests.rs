//! A bot wall answers with a page of almost nothing. The old behaviour was a
//! blank grey sheet, which reads as an Aether bug. These fixtures are the
//! shapes recorded from real 403 responses, kept offline.

use rust_browser::css::CssParser;
use rust_browser::default_style::DEFAULT_USER_AGENT_CSS;
use rust_browser::html_parser::HtmlParser;
use rust_browser::layout::{
    Dimensions, EdgeSizes, Rect, build_layout_tree, content_height, resolve_absolute_containing_blocks,
};
use rust_browser::network::{blocked_by_site_html, challenge_page_reason};
use rust_browser::render::build_display_list;
use rust_browser::style::style_tree;

/// The Stack Overflow response captured from this machine: a 403 whose whole
/// readable content is the challenge's own caption.
const CF_CHALLENGE: &str = r#"<html><head><title>Just a moment...</title><meta http-equiv="Content-Type" content="text/html; charset=UTF-8"></head>
<body><div class="cf-browser-verification"><h1>Just a moment...</h1>
<p>Enable JavaScript and cookies to continue</p>
<script>(function(){window._cf_chl_opt={cRay:'8f0a'};})();</script></div></body></html>"#;

const CLOUDFLARE_HEADERS: &[(&str, &str)] = &[
    ("cf-mitigated", "challenge"),
    ("server", "cloudflare"),
    ("content-type", "text/html; charset=UTF-8"),
];

fn owned(headers: &[(&str, &str)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// How many glyphs the page actually paints.
fn painted_text_len(html: &str, width: f32) -> (usize, f32) {
    let dom = HtmlParser::parse(html);
    let styled = style_tree(&dom, &CssParser::parse(DEFAULT_USER_AGENT_CSS));
    let mut root = build_layout_tree(&styled).expect("a layout tree");
    root.layout(Dimensions {
        content: Rect::new(0.0, 0.0, width, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    });
    resolve_absolute_containing_blocks(&mut root);
    let height = content_height(&root);
    let chars = build_display_list(&root)
        .items
        .iter()
        .filter_map(|item| match item {
            rust_browser::render::DisplayItem::Text { text, .. } => Some(text.chars().count()),
            _ => None,
        })
        .sum();
    (chars, height)
}

#[test]
fn a_cloudflare_challenge_is_named_instead_of_painted_blank() {
    let reason = challenge_page_reason(&owned(CLOUDFLARE_HEADERS), CF_CHALLENGE)
        .expect("the recorded 403 must be recognised");
    assert!(reason.contains("Cloudflare"), "{reason}");

    let (challenge_chars, _) = painted_text_len(CF_CHALLENGE, 1200.0);
    assert!(
        challenge_chars < 120,
        "the challenge body is meant to be nearly empty, got {challenge_chars}"
    );

    let notice = blocked_by_site_html(
        "https://stackoverflow.com/questions/tagged/rust",
        "stackoverflow.com",
        403,
        &reason,
    );
    let (notice_chars, height) = painted_text_len(&notice, 1200.0);
    assert!(notice_chars > 200, "the notice paints {notice_chars} glyphs");
    assert!(height > 150.0, "the notice is {height} tall");
    assert!(notice.contains("stackoverflow.com"));
    assert!(notice.contains("403"));
}

/// Without the header, the page's own words still give it away.
#[test]
fn the_challenge_body_alone_is_enough_when_the_header_is_stripped() {
    let reason = challenge_page_reason(&owned(&[("server", "cloudflare")]), CF_CHALLENGE)
        .expect("the body says what it is");
    assert!(reason.contains("challenge"), "{reason}");
}

#[test]
fn an_ordinary_page_is_left_alone() {
    let real = r#"<html><head><title>Example Domain</title></head><body>
    <h1>Example Domain</h1><p>This domain is for use in illustrative examples.</p>
    <p>In documents in examples, use example.com.</p><a href="https://www.iana.org/">More information...</a>
    </body></html>"#;
    assert!(
        challenge_page_reason(&owned(&[("content-type", "text/html")]), real).is_none(),
        "a plain page must pass through untouched"
    );
}

/// A page that mentions a challenge in prose, but serves content, is not blocked.
#[test]
fn a_site_discussing_cloudflare_is_not_reported_as_blocked() {
    let article = r#"<html><body><h1>Behind Cloudflare</h1>
    <p>Operators use the service to filter bots, and the trick is less clever than its
    reputation. A visitor arrives, the edge replies with an interstitial, and the browser
    is asked to prove it is a browser before the origin ever sees the request. Many
    visitors see a page that says "Just a moment..." while the script runs, then the
    real document arrives a second later on a fresh request with a token attached.</p>
    <p>What that means for a reader is that the wall is only a wall to clients that stop
    there. An article about the product still contains its article: the paragraphs above
    were written by an author, served by the origin, and survive any amount of script
    that happens to sit in front of them. The words are the content, not the caption.</p>
    <p>So a user agent that cannot run the check should say which site withheld the page
    rather than render the caption as though it were the story, which is exactly what
    this document argues for and what the test on the next screen demonstrates.</p>
    </body></html>"#;
    let headers = owned(&[("server", "nginx")]);
    assert!(
        challenge_page_reason(&headers, article).is_none(),
        "prose about a challenge is not a challenge"
    );
}

#[test]
fn the_notice_survives_a_narrow_viewport() {
    let notice = blocked_by_site_html(
        "https://stackoverflow.com/questions/tagged/rust",
        "stackoverflow.com",
        403,
        "Cloudflare's browser check answered with a challenge page.",
    );
    let (_, wide) = painted_text_len(&notice, 1200.0);
    let (narrow_chars, narrow) = painted_text_len(&notice, 420.0);
    assert!(narrow > wide, "text must wrap: {narrow} <= {wide}");
    assert!(narrow_chars > 200);
}
