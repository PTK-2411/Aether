//! Aether used to apply every `@media` block unconditionally (minus print), so
//! a phone-only `max-width: 425px` rule and a desktop `min-width: 1200px` rule
//! both entered the cascade and fought in document order. Mobile-first sites
//! like duckduckgo.com came out as a pile of overlapping contradictory styles.
//! These pin the viewport-driven evaluation that replaced that.

use rust_browser::css::CssParser;
use rust_browser::html_parser::HtmlParser;
use rust_browser::layout::viewport_size;
use rust_browser::style::style_tree;

const CSS: &str = r#"
@media screen and (min-width:800px) { .r { color: #010101; } }
@media screen and (max-width:425px) { .r { color: #020202; } }
@media (min-width:640px) and (max-height:700px) { .r { background-color: #030303; } }
@media (min-width:1200px), (max-width:300px) { .r { border-top-width: 1px; } }
@media (prefers-color-scheme:dark) { .r { border-bottom-width: 1px; } }
@media only screen and (min-width:20em) { .r { border-left-width: 1px; } }
@media print { .r { border-right-width: 1px; } }
"#;

fn rule_colors_at(width: f32, height: f32) -> Vec<(String, String)> {
    rust_browser::layout::set_viewport(width, height);
    let dom = HtmlParser::parse(r#"<html><body><div class="r">x</div></body></html>"#);
    let sheet = CssParser::parse(CSS);
    let styled = style_tree(&dom, &sheet);
    let body = &styled.children[0];
    let div = &body.children[0];
    let mut props: Vec<(String, String)> = div
        .specified_values
        .iter()
        .map(|(k, v)| (k.clone(), format!("{v:?}")))
        .collect();
    props.sort();
    props
}

fn color_of(props: &[(String, String)]) -> Option<&str> {
    props
        .iter()
        .find(|(k, _)| k == "color")
        .map(|(_, v)| v.as_str())
}

fn list_has(props: &[(String, String)], key: &str) -> bool {
    props.iter().any(|(k, _)| k == key)
}

#[test]
fn a_desktop_viewport_applies_desktop_rules_and_skips_phone_ones() {
    let props = rule_colors_at(1280.0, 800.0);
    assert_eq!(
        color_of(&props),
        Some("ColorValue(CssColor { r: 1, g: 1, b: 1, a: 255 })"),
        "min-width:800px matches at 1280"
    );
    assert!(list_has(&props, "border-top-width"), "comma alternative min-width:1200px matches at 1280");
    assert!(list_has(&props, "border-left-width"), "em length 20em = 320px matches at 1280");
    assert!(!list_has(&props, "border-right-width"), "print blocks never apply");
    assert!(!list_has(&props, "border-bottom-width"), "dark-scheme blocks stay out of a light engine");
}

#[test]
fn a_phone_viewport_applies_phone_rules_and_skips_desktop_ones() {
    let props = rule_colors_at(375.0, 800.0);
    assert_eq!(
        color_of(&props),
        Some("ColorValue(CssColor { r: 2, g: 2, b: 2, a: 255 })"),
        "max-width:425px matches at 375"
    );
    assert!(!list_has(&props, "border-top-width"), "neither comma alternative matches at 375");
}

#[test]
fn height_conditions_use_the_real_viewport_height() {
    let tall = rule_colors_at(1280.0, 900.0);
    assert!(!list_has(&tall, "background-color"), "max-height:700px must not match a 900px viewport");
    let short = rule_colors_at(1280.0, 700.0);
    assert!(list_has(&short, "background-color"), "max-height:700px matches a 700px viewport");
}

#[test]
fn viewport_size_has_a_sane_default_outside_the_window() {
    // 1000x800 default: min-width:800 matches, max-height:700 does not.
    let props = rule_colors_at(viewport_size().0, viewport_size().1);
    assert_eq!(
        color_of(&props),
        Some("ColorValue(CssColor { r: 1, g: 1, b: 1, a: 255 })")
    );
}
