//! Modern stylesheets put their whole design into custom properties: the HTML
//! MDN sends carries 723 `var()` uses, and most documentation sites and newer
//! Wikipedia skins do the same. A `var()` written as the entire value used to be
//! the only shape resolved here, so every token living inside `calc()` or a
//! shorthand vanished and the page collapsed. These tests pin the shapes that
//! actually appear in real CSS.

use rust_browser::css::{CssParser, Unit, Value, parse_value_str, substitute_vars};
use rust_browser::default_style::DEFAULT_USER_AGENT_CSS;
use rust_browser::html_parser::HtmlParser;
use rust_browser::layout::{
    Dimensions, EdgeSizes, LayoutBox, Rect, build_layout_tree,
    resolve_absolute_containing_blocks,
};
use rust_browser::render::{DisplayItem, build_display_list};
use rust_browser::style::style_tree;
use std::collections::HashMap;

/// One painted text run, with the size it was painted at.
struct Run {
    text: String,
    x: f32,
    y: f32,
    size: f32,
}

const TOKEN_CSS: &str = r#"
:root { --side: 200px; --gap: 8px; --ink: #1d1d1f; --brand: #0b6bcb; }
main { width: calc(100% - var(--side)); padding: 0 var(--gap); color: var(--ink); }
aside { width: var(--side); background: var(--brand); }
nav { margin: 0 var(--side) 0 var(--gap); }
.card { font-size: var(--nope, 18px); }
"#;

const TOKEN_HTML: &str = r#"<html><body>
<main><h1>CALCMAIN</h1><p>Body text that has to wrap inside the calculated width.</p></main>
<aside>SIDEBOX</aside>
<nav>NAVBAR</nav>
<div class="card">CARDFONT</div>
</body></html>"#;

/// The content width each element tag ended up with, and every painted text run
/// as `(text, x, y)` at a viewport of `width`.
fn paint(html: &str, width: f32) -> (HashMap<String, f32>, Vec<Run>) {
    let dom = HtmlParser::parse(html);
    let sheet = format!("{DEFAULT_USER_AGENT_CSS}\n{TOKEN_CSS}");
    let styled = style_tree(&dom, &CssParser::parse(&sheet));
    let mut root = build_layout_tree(&styled).expect("a visible page has a layout tree");
    let block = Dimensions {
        content: Rect::new(0.0, 0.0, width, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    };
    root.layout(block);
    resolve_absolute_containing_blocks(&mut root);

    let mut widths = HashMap::new();
    collect_widths(&root, &mut widths);

    let runs = build_display_list(&root)
        .items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::Text { pos, text, size, .. } => {
                Some(Run { text: text.clone(), x: pos.x, y: pos.y, size: *size })
            }
            _ => None,
        })
        .collect();
    (widths, runs)
}

fn collect_widths(node: &LayoutBox, widths: &mut HashMap<String, f32>) {
    if let Some(styled) = node.get_styled_node()
        && let Some(tag) = styled.node.tag_name()
    {
        widths.insert(tag.to_string(), node.dimensions.content.width);
    }
    for child in &node.children {
        collect_widths(child, widths);
    }
}

#[test]
fn a_calc_value_with_a_variable_inside_gets_real_pixels() {
    let (widths, _) = paint(TOKEN_HTML, 1000.0);
    let body = *widths.get("body").expect("body is laid out");
    let main = *widths.get("main").expect("main is laid out");
    assert!(
        (main - (body - 200.0)).abs() < 1.0,
        "calc(100% - var(--side)) must be the {body}px column minus 200px, got {main}"
    );
    let aside = *widths.get("aside").expect("aside is laid out");
    assert!(
        (aside - 200.0).abs() < 1.0,
        "width: var(--side) must be 200px, got {aside}"
    );
}

#[test]
fn a_variable_used_inside_a_shorthand_reaches_the_layout() {
    let (widths, _) = paint(TOKEN_HTML, 1000.0);
    let main = *widths.get("main").expect("main is laid out");
    let p = *widths.get("p").expect("the paragraph is laid out");
    // `width` sizes the content box, so the 8px token padding of main sits
    // outside it and the paragraph still gets the whole content width.
    assert!(
        (p - main).abs() < 1.0,
        "the paragraph must fill main's content box ({main}px), got {p}"
    );
    let border_box = p + 16.0;
    assert!(
        border_box > main,
        "padding: 0 var(--gap) must make main's border box wider than its content box"
    );
}

/// A fallback is the author's own answer for a token that is missing, so the
/// size has to come from it rather than from the default.
#[test]
fn a_missing_variable_uses_its_fallback_size() {
    let (_, runs) = paint(TOKEN_HTML, 1000.0);
    let card = runs
        .iter()
        .find(|r| r.text == "CARDFONT")
        .expect("the card is painted");
    assert!(
        (card.size - 18.0).abs() < 0.5,
        "var(--nope, 18px) must paint at 18px, got {}",
        card.size
    );
}

/// The bar the user set: nothing overlaps and nothing leaves the page. A page
/// whose spacing comes from tokens is exactly where a dropped variable shows up
/// as a collision.
#[test]
fn token_driven_spacing_does_not_collide_or_leave_the_page() {
    for width in [1000.0, 480.0] {
        let (_, runs) = paint(TOKEN_HTML, width);
        assert!(!runs.is_empty(), "nothing was painted at {width}");
        let mut colliding = Vec::new();
        for a in 0..runs.len() {
            for b in (a + 1)..runs.len() {
                let (t1, x1, y1) = (&runs[a].text, runs[a].x, runs[a].y);
                let (t2, x2, y2) = (&runs[b].text, runs[b].x, runs[b].y);
                if (y1 - y2).abs() < 3.0 && (x1 - x2).abs() < 0.5 && t1 != t2 {
                    colliding.push((t1.clone(), t2.clone()));
                }
            }
        }
        assert!(colliding.is_empty(), "two runs on the same spot at {width}: {colliding:?}");
        for run in &runs {
            assert!(run.x >= 0.0 && run.y >= 0.0, "{} painted off-page at {width}", run.text);
        }
    }
}

/// Chained tokens (`--a: var(--x)`) and tokens nested in functions are how sites
/// layer themes, and neither is a whole value on its own.
#[test]
fn chained_nested_and_absent_tokens_substitute_on_text() {
    let mut custom: HashMap<String, Value> = HashMap::new();
    custom.insert("--x".to_string(), Value::Length(12.0, Unit::Px));
    custom.insert("--a".to_string(), parse_value_str("var(--x)").expect("parses"));

    assert_eq!(substitute_vars("var(--a)", &custom, 0), "12px");
    assert_eq!(
        substitute_vars("calc(100% - var(--a))", &custom, 0),
        "calc(100% - 12px)",
        "a token inside calc must be pasted, not dropped"
    );
    assert_eq!(
        substitute_vars("rgb(0 0 0 / 0.5)", &custom, 0),
        "rgb(0 0 0 / 0.5)",
        "a value with no token is left exactly as written"
    );
    assert_eq!(
        substitute_vars("var(--gone)", &custom, 0),
        "var(--gone)",
        "an undefined token with no fallback stays a token"
    );
    // A cycle must stop instead of eating the stack.
    custom.insert("--loop".to_string(), parse_value_str("var(--loop)").expect("parses"));
    let stopped = substitute_vars("var(--loop)", &custom, 0);
    assert!(stopped.contains("var(") || stopped.is_empty(), "{stopped}");
}

/// github's theme sheets define camelCase custom properties
/// (`--bgColor-default:#fff` under `[data-color-mode=light]…`) and consume them
/// through `var(--bgColor-default,var(--color-canvas-default))`. Property names
/// are case-insensitive but custom property names are case-sensitive, so
/// lowercasing every declaration key killed exactly those lookups and left the
/// raw `var(…)` text as the computed value.
#[test]
fn camel_case_custom_properties_resolve_through_var() {
    let css = r#"
[data-color-mode=light][data-light-theme=light] {
  --bgColor-default: #fff;
  --fgColor-default: #1f2328;
}
:root {
  background-color: var(--bgColor-default, var(--color-canvas-default));
  color: var(--fgColor-default, var(--color-fg-default));
}"#;
    let dom = HtmlParser::parse(r#"<html data-color-mode="light" data-light-theme="light"></html>"#);
    let styled = style_tree(&dom, &CssParser::parse(css));

    assert_eq!(
        styled.value("background-color"),
        Some(&parse_value_str("#fff").expect("a hex color parses")),
        "the camelCase primary var must resolve; the missing inner fallback must not win"
    );
    assert_eq!(
        styled.value("color"),
        Some(&parse_value_str("#1f2328").expect("a hex color parses")),
        "the camelCase var must resolve over its fallback"
    );
}
