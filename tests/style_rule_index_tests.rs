//! The style matcher consults a `RuleIndex` instead of scanning every rule per
//! element. These tests pin the two properties that make the index safe to
//! trust: it enumerates exactly the rules a full scan would, and it stays fast
//! on github-sized input, where the naive scan measured 3.9 s in a release
//! build and froze the whole window.

use rust_browser::css::{CssParser, Selector, SelectorPart, SimpleSelector, Stylesheet};
use rust_browser::dom::{Node, NodeType};
use rust_browser::html_parser::HtmlParser;
use rust_browser::style::{get_matched_rules, rules_from_a_full_scan, style_tree};

#[test]
fn the_rule_index_enumerates_the_same_rules_a_full_scan_would() {
    let sheet = CssParser::parse(
        r#"
        div { color: blue; }
        .card { margin: 4px; }
        .card.active { padding: 2px; }
        #lead { font-size: 20px; }
        div.card { border: 1px; }
        [data-kind=hero] { background: red; }
        [hidden] { display: none; }
        * { box-sizing: border-box; }
        html { --tone: dark; }
        :root { --root-prop: yes; }
        ul li { list-style: none; }
        nav > a { text-decoration: none; }
        a:hover { color: green; }
        .ghost::before { content: ""; }
        button:focus-visible { outline: 2px; }
        span, em { font-style: italic; }
        [data-kind=hero][data-kind=hero] { letter-spacing: 1px; }
        "#,
    );

    let html = r#"<html><body>
        <div class="card active" data-kind="hero" id="lead">lead</div>
        <nav><a href="x">link</a></nav>
        <ul><li>item</li></ul>
        <span data-kind="hero">hero span</span>
        <em>emphasis</em>
        <p hidden>gone</p>
        <section class="card"><button>press</button></section>
        </body></html>"#;
    let dom = HtmlParser::parse(html);

    // Compare, element by element, the rules the index finds against the full
    // scan. Both sides use the same selector matcher, so any difference comes
    // from the index's candidate enumeration, which is what must not drift.
    compare_subtree(&dom, &[], &sheet);
}

fn compare_subtree<'a>(node: &'a Node, ancestors: &[&'a Node], sheet: &'a Stylesheet) -> bool {
    let mut with_self: Vec<&'a Node> = ancestors.to_vec();
    with_self.push(node);

    if matches!(node.node_type, NodeType::Element(_)) {
        let indexed = get_matched_rules(node, ancestors, sheet);
        let full = rules_from_a_full_scan(node, ancestors, sheet);
        // Compare the rule SETS (same rules, same multiplicities). Cascade
        // order itself is exercised elsewhere; any difference here can only
        // come from the index's candidate enumeration.
        let indexed_sels: Vec<String> = indexed
            .iter()
            .map(|(_, rule)| rule.selectors.iter().map(describe_selector).collect::<Vec<_>>().join("|"))
            .collect();
        let full_sels: Vec<String> = full
            .iter()
            .map(|(_, rule)| rule.selectors.iter().map(describe_selector).collect::<Vec<_>>().join("|"))
            .collect();
        let mut indexed_sorted = indexed_sels.clone();
        indexed_sorted.sort();
        let mut full_sorted = full_sels.clone();
        full_sorted.sort();
        assert_eq!(
            indexed_sorted, full_sorted,
            "the index disagreed with a full scan on <{} class={:?} id={:?}>",
            node.tag_name().unwrap_or("?"),
            node.get_attribute("class"),
            node.id(),
        );
    }

    for child in &node.children {
        compare_subtree(child, &with_self, sheet);
    }
    true
}


fn describe_selector(selector: &Selector) -> String {
    selector
        .parts
        .iter()
        .map(|part| match part {
            SelectorPart::Simple(simple) => describe_simple(simple),
            SelectorPart::ChildCombinator => ">".to_string(),
            SelectorPart::DescendantCombinator => " ".to_string(),
            SelectorPart::AdjacentSiblingCombinator => "+".to_string(),
            SelectorPart::GeneralSiblingCombinator => "~".to_string(),
        })
        .collect::<Vec<_>>()
        .join("")
}

fn describe_simple(simple: &SimpleSelector) -> String {
    let mut out = String::new();
    if simple.universal {
        out.push('*');
    }
    if let Some(tag) = &simple.tag_name {
        out.push_str(tag);
    }
    if let Some(id) = &simple.id {
        out.push('#');
        out.push_str(id);
    }
    for class in &simple.classes {
        out.push('.');
        out.push_str(class);
    }
    for attr in &simple.attributes {
        out.push_str(&format!("[{}]", attr.name));
    }
    for pseudo in &simple.pseudo_classes {
        out.push(':');
        out.push_str(pseudo);
    }
    if let Some(pe) = &simple.pseudo_element {
        out.push_str("::");
        out.push_str(pe);
    }
    out
}

#[test]
fn styling_a_github_sized_page_stays_inside_a_frame() {
    // 5000 rules of the shapes github's sheets actually use, over 2200 nodes.
    let mut css = String::with_capacity(160_000);
    for i in 0..5000 {
        css.push_str(&format!(
            ".c{i} {{ color: #{:06x}; }}\n[data-attr{i}] {{ margin: {i}px; }}\n",
            i % 0xFFFFFF
        ));
    }
    let mut html = String::from("<html><body>");
    for i in 0..2200 {
        if i % 5 == 0 {
            html.push_str(&format!(
                "<div class=\"c{}\" data-attr{}>t</div>",
                i % 5000,
                i % 5000
            ));
        } else {
            html.push_str("<div><p>w</p></div>");
        }
    }
    html.push_str("</body></html>");

    let dom = HtmlParser::parse(&html);
    let sheet = CssParser::parse(&css);
    let started = std::time::Instant::now();
    let styled = style_tree(&dom, &sheet);
    let elapsed = started.elapsed();
    // The naive scan needs several seconds for this shape in a debug build.
    // The index does the same job in tens of milliseconds, so this bound is
    // generous on purpose: it exists to catch the naive scan coming back,
    // not to measure the matcher precisely.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "style_tree took {elapsed:?} on 5000 rules × 2200 nodes"
    );
    // And the styling itself must have happened, not been skipped.
    assert!(!styled.children.is_empty());
}
