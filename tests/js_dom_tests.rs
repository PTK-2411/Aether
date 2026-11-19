//! A page that builds its own text is the case where "no JavaScript" and
//! "JavaScript" are visibly different: without a script the body is an empty
//! `<div>`, with one it has a headline. These tests run the real engine over
//! the real render pipeline, so they fail if either half regresses.

use rust_browser::css::CssParser;
use rust_browser::default_style::DEFAULT_USER_AGENT_CSS;
use rust_browser::html_parser::HtmlParser;
use rust_browser::js::{Outcome, run_scripts};
use rust_browser::layout::{
    Dimensions, EdgeSizes, Rect, build_layout_tree, resolve_absolute_containing_blocks,
};
use rust_browser::render::{DisplayItem, build_display_list};
use rust_browser::style::style_tree;

const PAGE: &str = "https://example.test/app";

fn run(html: &str) -> Outcome {
    let dom = HtmlParser::parse(html);
    run_scripts(&dom, PAGE, &mut |_| None)
}

/// Every text run the engine-rendered page paints, at a viewport of `width`.
fn painted(html: &str, css: &str, width: f32) -> Vec<(String, f32)> {
    let dom = HtmlParser::parse(html);
    let sheet = format!("{DEFAULT_USER_AGENT_CSS}\n{css}");
    let styled = style_tree(&dom, &CssParser::parse(&sheet));
    let mut root = build_layout_tree(&styled).expect("a visible page has a layout tree");
    root.layout(Dimensions {
        content: Rect::new(0.0, 0.0, width, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    });
    resolve_absolute_containing_blocks(&mut root);
    build_display_list(&root)
        .items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::Text { text, size, .. } => Some((text.clone(), *size)),
            _ => None,
        })
        .collect()
}

fn renders(html: &str, css: &str, needle: &str) -> bool {
    painted(html, css, 1000.0)
        .iter()
        .any(|run| run.0.contains(needle))
}

/// Without the engine this page paints nothing at all, which is the whole
/// point of running it.
#[test]
fn the_same_page_without_scripts_paints_an_empty_body() {
    let html = r#"<html><body><div id="app"></div><script>
document.getElementById('app').innerHTML = '<h1>REALTITLE</h1><p>REALBODY</p>';
</script></body></html>"#;
    assert!(
        !renders(html, "", "REALTITLE"),
        "the fixture must be a page that only a script can fill"
    );
}

#[test]
fn a_page_that_builds_its_text_in_a_script_reaches_the_screen() {
    let html = r#"<html><body><div id="app"></div><script>
document.getElementById('app').innerHTML = '<h1>REALTITLE</h1><p>REALBODY</p>';
</script></body></html>"#;
    let outcome = run(html);
    assert_eq!(outcome.scripts_run, 1, "the inline script has to run");
    assert!(
        renders(&outcome.html, "", "REALTITLE"),
        "innerHTML written by a script must reach the render pipeline: {}",
        outcome.html
    );
    assert!(renders(&outcome.html, "", "REALBODY"));
}

#[test]
fn a_class_that_only_exists_after_a_script_gains_the_stylesheets_rules() {
    let html = r#"<html><body><script>
var d = document.createElement('div');
d.textContent = 'MADEBYJS';
d.className = 'note';
document.body.appendChild(d);
</script></body></html>"#;
    let outcome = run(html);
    let runs = painted(&outcome.html, ".note { font-size: 22px }", 1000.0);
    let made = runs.iter().find(|run| run.0.contains("MADEBYJS"));
    assert!(
        made.is_some(),
        "a createElement/appendChild pair must land in the body: {}",
        outcome.html
    );
    assert!(
        (made.unwrap().1 - 22.0).abs() < 0.5,
        "the class the script set has to match the author rule, got {}px",
        made.unwrap().1
    );
}

#[test]
fn an_inline_style_written_by_script_changes_the_layout() {
    let html = r#"<html><body><div id="box">BOXTEXT</div><script>
document.getElementById('box').style.width = '300px';
</script></body></html>"#;
    let outcome = run(html);
    let dom = HtmlParser::parse(&outcome.html);
    let styled = style_tree(&dom, &CssParser::parse(DEFAULT_USER_AGENT_CSS));
    let mut root = build_layout_tree(&styled).expect("layout tree");
    root.layout(Dimensions {
        content: Rect::new(0.0, 0.0, 1000.0, 0.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    });
    let mut width = 0.0;
    collect(&root, "div", &mut width);
    assert!(
        (width - 300.0).abs() < 0.5,
        "style.width set by a script must size the box, measured {width}: {}",
        outcome.html
    );
}

fn collect(node: &rust_browser::layout::LayoutBox, tag: &str, out: &mut f32) {
    if let Some(styled) = node.get_styled_node()
        && styled.node.tag_name() == Some(tag)
    {
        *out = node.dimensions.content.width;
    }
    for child in &node.children {
        collect(child, tag, out);
    }
}

#[test]
fn a_settimeout_that_fills_the_page_still_reaches_the_screen() {
    let html = r#"<html><body><div id="app"></div><script>
setTimeout(function () {
  document.getElementById('app').textContent = 'AFTERATICK';
}, 0);
</script></body></html>"#;
    let outcome = run(html);
    assert!(outcome.timers_run >= 1, "the timer callback has to run");
    assert!(
        renders(&outcome.html, "", "AFTERATICK"),
        "text created inside a timer must survive: {}",
        outcome.html
    );
}

#[test]
fn document_write_reaches_the_page() {
    let html = r#"<html><body><script>document.write('<h2>WRITTEN</h2>');</script></body></html>"#;
    let outcome = run(html);
    assert!(
        renders(&outcome.html, "", "WRITTEN"),
        "document.write must land in the body: {}",
        outcome.html
    );
}

#[test]
fn a_query_selector_and_class_toggle_drive_a_css_rule() {
    let html = r#"<html><body><ul><li class="row">ONE</li><li>ROW2</li></ul><script>
var items = document.querySelectorAll('li');
items[1].classList.add('row');
items[1].textContent = 'TWO';
</script></body></html>"#;
    let outcome = run(html);
    let runs = painted(&outcome.html, ".row { font-size: 20px }", 1000.0);
    let two = runs.iter().find(|run| run.0.contains("TWO"));
    assert!(two.is_some(), "the second item must be painted: {}", outcome.html);
    assert!(
        (two.unwrap().1 - 20.0).abs() < 0.5,
        "classList.add has to reach the cascade, got {}px",
        two.unwrap().1
    );
}

#[test]
fn console_output_from_a_page_is_captured() {
    let html = r#"<html><body><script>console.log('HELLO', {a: 1});</script></body></html>"#;
    let outcome = run(html);
    let entry = outcome
        .console
        .iter()
        .find(|message| message.level == "log")
        .expect("a console.log call has to be recorded");
    assert!(entry.text.contains("HELLO"), "got {:?}", entry.text);
    assert!(entry.text.contains("a"), "objects are described, got {:?}", entry.text);
}

#[test]
fn a_script_that_moves_to_another_address_is_reported_to_the_loader() {
    let html = r#"<html><body><script>location.href = 'https://other.example/x';</script></body></html>"#;
    let outcome = run(html);
    assert_eq!(
        outcome.navigated_to.as_deref(),
        Some("https://other.example/x"),
        "a script-driven location change must come back as one navigation"
    );
}

#[test]
fn a_script_that_never_stops_is_cut_off_and_the_page_still_answers() {
    let html = r#"<html><body><p>ORIGINALTEXT</p><script>while (true) {}</script></body></html>"#;
    let started = std::time::Instant::now();
    let outcome = run(html);
    let took = started.elapsed();
    assert!(outcome.timed_out, "the engine has to stop a runaway script");
    assert!(
        took < std::time::Duration::from_secs(10),
        "a runaway script cost {took:?}; the page must not hang"
    );
    assert!(
        !outcome.notes.is_empty(),
        "the cut-off has to be said out loud"
    );
    assert!(
        renders(&outcome.html, "", "ORIGINALTEXT"),
        "the markup before the loop must still render: {}",
        outcome.html
    );
}

#[test]
fn a_module_script_is_left_alone_and_said() {
    let html = r#"<html><body><div id="app"></div><script type="module">
document.getElementById('app').textContent = 'MODULETEXT';
</script></body></html>"#;
    let outcome = run(html);
    assert_eq!(outcome.scripts_run, 0, "ES modules are not executed yet");
    assert!(
        outcome.notes.iter().any(|note| note.contains("module")),
        "skipping a module script has to be reported, got {:?}",
        outcome.notes
    );
    assert!(
        !renders(&outcome.html, "", "MODULETEXT"),
        "an unrun module must not fake a filled page"
    );
}

#[test]
fn a_page_with_no_scripts_is_returned_unchanged() {
    let html = "<html><body><p>PLAIN</p></body></html>";
    let outcome = run(html);
    assert_eq!(outcome.scripts_run, 0);
    assert!(outcome.notes.is_empty());
    assert!(renders(&outcome.html, "", "PLAIN"));
}

#[test]
fn a_script_in_an_external_file_without_a_loader_is_said_not_guessed() {
    let html = r#"<html><body><div id="app"></div><script src="/app.js"></script></body></html>"#;
    let dom = HtmlParser::parse(html);
    let outcome = run_scripts(&dom, PAGE, &mut |_| None);
    assert_eq!(outcome.scripts_run, 0);
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("https://example.test/app.js")),
        "the missing file has to be named, got {:?}",
        outcome.notes
    );
}

#[test]
fn an_external_script_that_the_loader_supplies_does_run() {
    let html = r#"<html><body><div id="app"></div><script src="/app.js"></script></body></html>"#;
    let dom = HtmlParser::parse(html);
    let outcome = run_scripts(&dom, PAGE, &mut |url| {
        if url == "https://example.test/app.js" {
            Some("document.getElementById('app').textContent = 'FROMFILE';".to_string())
        } else {
            None
        }
    });
    assert_eq!(outcome.scripts_run, 1);
    assert!(
        renders(&outcome.html, "", "FROMFILE"),
        "a fetched script must run: {}",
        outcome.html
    );
}
