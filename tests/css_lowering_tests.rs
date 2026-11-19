//! The modern-CSS front-end (`css_convert`) must hand the engine text it can
//! actually read. lightningcss re-spells every color it serializes — `#ff0000`
//! becomes `red`, `#ffc0cb` becomes `pink` — and Aether's reader knows neither
//! `pink` nor the palette's idea of `red`, so a lowering that passed those
//! through unchanged silently deleted colors on real sites.

use rust_browser::css::{CssColor, CssParser, parse_color};
use rust_browser::html_parser::HtmlParser;
use rust_browser::style::style_tree;

/// The text color of the `index`-th child of the first element, after parsing
/// `css` the way a page's stylesheet is parsed.
fn color_of(css: &str, body_html: &str, index: usize) -> CssColor {
    let sheet = CssParser::parse(css);
    let dom = HtmlParser::parse(body_html);
    let styled = style_tree(&dom, &sheet);
    styled.children[0].children[index].color(None)
}

#[test]
fn lowered_sheet_colors_keep_their_css_value() {
    // `:is()` forces the lightningcss front-end, exactly like a real sheet.
    let css = r#"
        :is(html) .a { color: #ff0000; }
        :is(html) .b { color: #ffc0cb; }
        :is(html) .c { color: #ffd700; }
        :is(html) .d { color: #008000; }
    "#;
    let html = r#"<div><p class="a"></p><p class="b"></p><p class="c"></p><p class="d"></p></div>"#;

    assert_eq!(
        color_of(css, html, 0),
        CssColor::new(255, 0, 0, 255),
        "CSS red must not become the engine's palette red"
    );
    assert_eq!(
        color_of(css, html, 1),
        CssColor::new(255, 192, 203, 255),
        "`pink` is a color name the engine does not know; it must be lowered to hex"
    );
    assert_eq!(color_of(css, html, 2), CssColor::new(255, 215, 0, 255));
    assert_eq!(
        color_of(css, html, 3),
        CssColor::new(0, 128, 0, 255),
        "CSS green must keep its value, not the palette's shade"
    );
}

#[test]
fn modern_color_functions_are_lowered_to_hex() {
    let css = ":is(html) p { color: oklch(0.7 0.1 200); }";
    let html = "<div><p></p></div>";
    let lowered = color_of(css, html, 0);
    assert_ne!(
        lowered,
        CssColor::new(32, 33, 36, 255),
        "an oklch() color must not fall back to the default text color"
    );
    assert_eq!(lowered.a, 255, "an opaque oklch() color stays opaque");
}

#[test]
fn classic_sheets_keep_the_authors_own_text() {
    // No modern construct, so nothing is lowered and `hsl()` reaches the
    // engine exactly as written.
    let css = "p { color: hsl(0, 100%, 50%); }";
    assert_eq!(
        color_of(css, "<div><p></p></div>", 0),
        CssColor::new(255, 0, 0, 255)
    );
}

#[test]
fn four_digit_hex_is_a_color() {
    assert_eq!(parse_color("#abcd"), Some(CssColor::new(170, 187, 204, 221)));
    assert_eq!(parse_color("#abc"), Some(CssColor::new(170, 187, 204, 255)));
}

#[test]
fn crlf_and_form_feed_lines_keep_their_rules_apart() {
    // cssparser counts `\r`, `\n` and a form feed as line breaks (`\r\n` once),
    // so the source index has to count them the same way.
    let css = ".a{color:#ff0000}\r\n.b{color:#008000}\r\n\u{c}.c{color:#0000ff}\r\n";
    let html = r#"<div><p class="a"></p><p class="b"></p><p class="c"></p></div>"#;

    assert_eq!(color_of(css, html, 0), CssColor::new(255, 0, 0, 255));
    assert_eq!(color_of(css, html, 1), CssColor::new(0, 128, 0, 255));
    assert_eq!(color_of(css, html, 2), CssColor::new(0, 0, 255, 255));
}

#[test]
fn minified_sheet_keeps_each_rules_own_declarations() {
    // Real-world sheets are minified onto one enormous line, and the front-end
    // recovers each rule's declarations from its source location. Columns then
    // run into the hundreds of thousands, and a single non-ASCII character
    // (here the `✓` in `content`) makes byte offsets and UTF-16 columns
    // disagree for the rest of the line — both must still land on the right
    // block.
    let css = concat!(
        ":root{--pad:4px}",
        ".a{color:#ff0000;padding:var(--pad)}",
        ".b{content:\"✓\";color:#008000}",
        ".c{color:#0000ff}",
        "@media (min-width:800px){.d{color:#ffd700}}",
        ".e{color:hsl(0,100%,50%)}",
    );
    let html = r#"<div><p class="a"></p><p class="b"></p><p class="c"></p><p class="d"></p><p class="e"></p></div>"#;

    assert_eq!(color_of(css, html, 0), CssColor::new(255, 0, 0, 255));
    assert_eq!(
        color_of(css, html, 1),
        CssColor::new(0, 128, 0, 255),
        "the rule after a non-ASCII character must keep its own declarations"
    );
    assert_eq!(color_of(css, html, 2), CssColor::new(0, 0, 255, 255));
    assert_eq!(color_of(css, html, 3), CssColor::new(255, 215, 0, 255));
    assert_eq!(
        color_of(css, html, 4),
        CssColor::new(255, 0, 0, 255),
        "the last rule on the line must not inherit a neighbour's block"
    );
}
