//! An absolutely positioned box belongs to the nearest positioned ancestor,
//! not to whichever element happens to wrap it. Search results pages nest
//! their badges and links two or three static divs deep, and anchoring on the
//! parent instead lands them all on top of each other.
use rust_browser::css::CssParser;
use rust_browser::default_style::DEFAULT_USER_AGENT_CSS;
use rust_browser::html_parser::HtmlParser;
use rust_browser::layout::{
    build_layout_tree, resolve_absolute_containing_blocks, Dimensions, EdgeSizes, Rect,
};
use rust_browser::style::style_tree;

fn absolute_rect(html: &str) -> (f32, f32) {
    let dom = HtmlParser::parse(html);
    let stylesheet = CssParser::parse(DEFAULT_USER_AGENT_CSS);
    let styled = style_tree(&dom, &stylesheet);
    let mut root = build_layout_tree(&styled).unwrap();
    root.layout(Dimensions {
        content: Rect::new(0.0, 0.0, 1280.0, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    });
    resolve_absolute_containing_blocks(&mut root);

    fn find(node: &rust_browser::layout::LayoutBox) -> Option<(f32, f32)> {
        let absolute = node
            .get_styled_node()
            .and_then(|styled| styled.value("position"))
            .map_or(false, |value| format!("{value:?}").contains("absolute"));
        if absolute {
            return Some((node.dimensions.content.x, node.dimensions.content.y));
        }
        node.children.iter().find_map(find)
    }
    find(&root).expect("the page has an absolutely positioned box")
}

const TAG: &str = r#"<div class="tag" style="position:absolute; left:10px; top:5px; width:50px; height:20px"></div>"#;

#[test]
fn static_wrappers_do_not_become_the_containing_block() {
    let directly = format!(
        r#"<div style="position:relative; width:600px; height:100px">{TAG}</div>"#
    );
    let nested = format!(
        r#"<div style="position:relative; width:600px; height:100px">
             <div style="margin-left:200px; margin-top:50px">{TAG}</div>
         </div>"#
    );
    let expected = absolute_rect(&directly);
    assert_eq!(
        absolute_rect(&nested),
        expected,
        "the same tag inside a shifted static wrapper must not move by the wrapper's margins"
    );
}

#[test]
fn with_no_positioned_ancestor_the_initial_containing_block_anchors() {
    let nested = r#"<div>
        <div style="margin-left:200px; margin-top:50px">
            <div class="tag" style="position:absolute; left:10px; top:5px; width:50px; height:20px"></div>
        </div>
    </div>"#;
    assert_eq!(
        absolute_rect(nested),
        (10.0, 5.0),
        "with nothing positioned above it, left/top count from the document origin"
    );
}

#[test]
fn a_right_edge_offset_counts_from_the_positioned_ancestor() {
    let html = r#"<div style="position:relative; width:600px; height:100px">
        <div style="margin-left:200px">
            <div class="tag" style="position:absolute; right:10px; top:5px; width:50px; height:20px"></div>
        </div>
    </div>"#;
    let (x, y) = absolute_rect(html);
    let body_margin = 8.0;
    assert_eq!(
        (x, y),
        (body_margin + 600.0 - 10.0 - 50.0, body_margin + 5.0),
        "right:10px inside a 600px positioned box leaves 10px on its right"
    );
}
