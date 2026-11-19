//! The bar the user set is that nothing may overlap or land off-page. These
//! fixtures are the shapes the search answer actually paints: a padded header,
//! stacked result blocks and inline chips that must wrap.

use rust_browser::css::CssParser;
use rust_browser::default_style::DEFAULT_USER_AGENT_CSS;
use rust_browser::html_parser::HtmlParser;
use rust_browser::layout::{
    Dimensions, EdgeSizes, Rect, build_layout_tree, content_height, resolve_absolute_containing_blocks,
};
use rust_browser::render::{DisplayItem, build_display_list};
use rust_browser::style::style_tree;
use rust_browser::text_metrics::{Face, measure_width};

const SEARCH_PAGE: &str = r#"<html><head><title>ads - Google Search</title></head><body>
<div style="padding:14px 16px;border-bottom:1px solid #dadce0;font-size:14px;color:#5f6368">
Google builds its web results for "ads" in JavaScript, which Aether does not run yet, so the page it
sent back has no links in it. Below is Google's news index and Google's own suggestions for those words.</div>
<div style="max-width:660px;margin:24px auto 0 0;padding:0 16px">
<div style="margin:0 0 22px 0"><a href="https://example.com/one" style="font-size:18px;color:#1a0dab">Ad
auction explained: how every bid is settled on the open web</a>
<div style="font-size:14px;color:#4d5156">A search ad is ranked by bid multiplied by quality, and the
mechanism that decides the price is the same one that runs on every auction of this kind.</div></div>
<div style="margin:0 0 22px 0"><a href="https://example.com/two" style="font-size:18px;color:#1a0dab">Google
Ads pricing model</a>
<div style="font-size:14px;color:#4d5156">Second price, first price and the variants in between.</div></div>
<div style="padding:8px 0 0 0;font-size:13px;color:#5f6368">Google's related searches</div>
<a href="https://www.google.com/search?q=google+ads" style="display:inline-block;padding:6px 14px;border:1px solid #dadce0;border-radius:16px;font-size:13px;color:#1a0dab">google ads</a>
<a href="https://www.google.com/search?q=adsense" style="display:inline-block;padding:6px 14px;border:1px solid #dadce0;border-radius:16px;font-size:13px;color:#1a0dab">adsense</a>
<a href="https://www.google.com/search?q=what+is+an+ad" style="display:inline-block;padding:6px 14px;border:1px solid #dadce0;border-radius:16px;font-size:13px;color:#1a0dab">what is an ad</a>
<a href="https://www.google.com/search?q=ad+network" style="display:inline-block;padding:6px 14px;border:1px solid #dadce0;border-radius:16px;font-size:13px;color:#1a0dab">ad network</a>
</div></body></html>"#;

fn runs(html: &str, width: f32) -> (Vec<(f32, f32, f32, String)>, f32) {
    let dom = HtmlParser::parse(html);
    let styled = style_tree(&dom, &CssParser::parse(DEFAULT_USER_AGENT_CSS));
    let mut root = build_layout_tree(&styled).expect("a visible page has a layout tree");
    let block = Dimensions {
        content: Rect::new(0.0, 0.0, width, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    };
    root.layout(block);
    resolve_absolute_containing_blocks(&mut root);
    let height = content_height(&root);
    let list = build_display_list(&root);
    let text = list
        .items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::Text { pos, text, size, .. } => {
                let w = measure_width(text, *size, Face::Regular, false);
                Some((pos.x, pos.y, w, text.clone()))
            }
            _ => None,
        })
        .collect();
    (text, height)
}

/// Text runs sharing a line must not sit on top of each other.
fn overlapping_pairs(runs: &[(f32, f32, f32, String)]) -> Vec<(String, String)> {
    let mut bad = Vec::new();
    for a in 0..runs.len() {
        for b in (a + 1)..runs.len() {
            let (x1, y1, w1, t1) = runs[a].clone();
            let (x2, y2, w2, t2) = runs[b].clone();
            if (y1 - y2).abs() < 3.0 && (x1 + w1).min(x2 + w2) - x1.max(x2) > 6.0 {
                bad.push((t1, t2));
            }
        }
    }
    bad
}

#[test]
fn nothing_overlaps_or_leaves_the_page_at_either_width() {
    for width in [1200.0, 760.0, 420.0] {
        let (runs, height) = runs(SEARCH_PAGE, width);
        assert!(!runs.is_empty(), "the answer page paints text at {width}");
        assert!(
            overlapping_pairs(&runs).is_empty(),
            "overlapping text at width {width}: {:?}",
            overlapping_pairs(&runs)
        );
        for (x, y, _, text) in &runs {
            assert!(*x >= 0.0 && *y >= 0.0, "{text} painted at ({x}, {y})");
        }
        assert!(height > 200.0, "page of height {height} lost its content at {width}");
    }
}

#[test]
fn a_narrower_viewport_makes_the_page_taller() {
    let (_, wide) = runs(SEARCH_PAGE, 1200.0);
    let (_, narrow) = runs(SEARCH_PAGE, 420.0);
    assert!(
        narrow > wide,
        "text must wrap instead of overflowing: {narrow} <= {wide}"
    );
}

#[test]
fn the_related_search_chips_survive_the_reflow() {
    let (runs, _) = runs(SEARCH_PAGE, 420.0);
    let painted: Vec<&str> = runs.iter().map(|(_, _, _, t)| t.as_str()).collect();
    for chip in ["google", "adsense", "network"] {
        assert!(
            painted.iter().any(|t| t.contains(chip)),
            "chip {chip} vanished: {painted:?}"
        );
    }
}

/// A gate that cannot fail proves nothing. Two blocks told to sit on the same
/// line at the same x must be reported by the detector.
#[test]
fn the_overlap_gate_itself_detects_a_collision() {
    let colliding = r#"<html><body>
    <div style="position:absolute;top:0;left:0;width:400px;font-size:16px">
    advertisement placed over the result title</div>
    <div style="position:absolute;top:0;left:0;width:400px;font-size:16px">
    the result title it sits on top of</div>
    </body></html>"#;
    let (runs, _) = runs(colliding, 1200.0);
    assert!(
        !overlapping_pairs(&runs).is_empty(),
        "the detector found no collision in a page built to collide: {runs:?}"
    );
}
