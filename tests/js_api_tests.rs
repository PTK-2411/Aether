//! The APIs this round added are the ones a modern page reaches for before it
//! paints anything: custom elements with their lifecycle, `new Event(...)`,
//! `NodeFilter`, `DOMParser`, `document.implementation`, an animation handle.
//! Each test below is a page that cannot render without the API, so a missing
//! shim shows up as an empty page instead of a silent pass.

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

/// A page whose `<div id="app">` is filled only if the API under test works.
fn page(body_script: &str) -> String {
    format!(
        r#"<html><body><div id="app"></div><script>{body_script}</script></body></html>"#
    )
}

fn run(html: &str) -> Outcome {
    let dom = HtmlParser::parse(html);
    run_scripts(&dom, PAGE, &mut |_| None)
}

fn painted(html: &str, width: f32) -> Vec<String> {
    let dom = HtmlParser::parse(html);
    let styled = style_tree(&dom, &CssParser::parse(DEFAULT_USER_AGENT_CSS));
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
            DisplayItem::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn renders(html: &str, needle: &str) -> bool {
    painted(html, 1000.0).iter().any(|run| run.contains(needle))
}

/// A page that throws says which of its files threw; without that, the console
/// of a real site is a list of unattributed TypeErrors.
#[test]
fn a_script_that_throws_is_named_by_its_url() {
    let html = r#"<html><body><div id="app"></div><script src="/bad.js"></script></body></html>"#;
    let dom = HtmlParser::parse(html);
    let outcome = run_scripts(&dom, PAGE, &mut |url| {
        if url == "https://example.test/bad.js" {
            Some("throw new Error('BOOMHERE');".to_string())
        } else {
            None
        }
    });
    assert_eq!(outcome.scripts_run, 1, "the wrapper must catch, not abort");
    assert!(
        outcome
            .console
            .iter()
            .any(|m| m.text.contains("BOOMHERE") && m.text.contains("/bad.js")),
        "the failing file has to be named: {:?}",
        outcome
            .console
            .iter()
            .map(|m| m.text.clone())
            .collect::<Vec<_>>()
    );
}

/// A page's `var` has to land on the window: bundled sites declare one global
/// config object in the first script and read it from every script after.
#[test]
fn a_global_var_reaches_the_next_script() {
    let html = r#"<html><body><div id="app"></div>
<script>var ytcfg = { MSG: 'GLOBAKVARS' };</script>
<script>document.getElementById('app').textContent = ytcfg.MSG;</script>
</body></html>"#;
    let outcome = run(html);
    assert_eq!(outcome.scripts_run, 2);
    assert!(
        renders(&outcome.html, "GLOBAKVARS"),
        "the second script must see the first script's global: {}",
        outcome.html
    );
}

#[test]
fn a_custom_element_upgrades_and_gets_its_connected_callback() {
    let outcome = run(&page(
        r#"class YtBadge extends HTMLElement {
             connectedCallback() { this.textContent = 'BADGEWORKS'; }
           }
           customElements.define('yt-badge', YtBadge);
           document.getElementById('app').appendChild(document.createElement('yt-badge'));"#,
    ));
    assert!(
        renders(&outcome.html, "BADGEWORKS"),
        "the class body must run: {}",
        outcome.html
    );
}

/// Polymer-style pages put their tags in the served HTML and register the
/// classes later, so defining a class has to retrofit the elements already
/// parsed — that is what an upgrade means.
#[test]
fn a_tag_already_in_the_markup_is_upgraded_when_its_class_arrives() {
    let html = r#"<html><body><div id="app"><yt-card></yt-card></div><script>
class YtCard extends HTMLElement {
  connectedCallback() { this.innerHTML = '<h1>CARDFILLED</h1>'; }
}
customElements.define('yt-card', YtCard);
</script></body></html>"#;
    let outcome = run(html);
    assert!(
        renders(&outcome.html, "CARDFILLED"),
        "define() must upgrade the parsed element: {}",
        outcome.html
    );
}

#[test]
fn a_removed_element_is_told_it_left_and_a_moved_one_arrives_again() {
    let outcome = run(&page(
        r#"var log = [];
           class Ticker extends HTMLElement {
             connectedCallback() { log.push('in'); }
             disconnectedCallback() { log.push('out'); }
           }
           customElements.define('x-ticker', Ticker);
           var host = document.getElementById('app');
           var other = document.createElement('div');
           var t = document.createElement('x-ticker');
           host.appendChild(t);
           host.removeChild(t);
           other.appendChild(t);
           host.appendChild(t);
           document.getElementById('app').dataset.state = log.join(',');
           if (log.join(',') !== 'in,out,in') {
             host.textContent = 'SEQUENCEBAD:' + log.join(',');
           } else {
             host.textContent = 'SEQUENCEOK';
           }"#,
    ));
    assert!(
        renders(&outcome.html, "SEQUENCEOK"),
        "lifecycle order wrong: {}",
        outcome.html
    );
}

#[test]
fn an_event_object_can_be_constructed_and_dispatched() {
    let outcome = run(&page(
        r#"var got = '';
           document.addEventListener('ping', function (e) { got = e.detail; });
           document.dispatchEvent(new CustomEvent('ping', { detail: 'EVENTFIRED' }));
           var click = new MouseEvent('click', { bubbles: true, clientX: 42 });
           document.getElementById('app').textContent = got + ':' + click.clientX + ':' + click.bubbles;"#,
    ));
    assert!(
        renders(&outcome.html, "EVENTFIRED:42:true"),
        "constructed events must carry their init: {}",
        outcome.html
    );
}

#[test]
fn nodefilter_and_a_treewalker_count_the_elements_a_page_asks_for() {
    let outcome = run(&page(
        r#"var app = document.getElementById('app');
           app.innerHTML = '<p>one</p><span>two</span><p>three</p>';
           var seen = 0;
           var walker = document.createTreeWalker(app, NodeFilter.SHOW_ELEMENT, {
             acceptNode: function (node) {
               if (node.tagName === 'P') { seen++; return NodeFilter.FILTER_ACCEPT; }
               return NodeFilter.FILTER_REJECT;
             }
           });
           while (walker.nextNode()) {}
           app.appendChild(document.createTextNode('NODES' + seen));"#,
    ));
    assert!(
        renders(&outcome.html, "NODES2"),
        "the walker must visit p elements twice: {}",
        outcome.html
    );
}

/// Two ways a page turns markup into nodes; both are used before the page
/// writes anything it wants painted.
#[test]
fn domparser_and_implementation_create_a_tree_a_page_can_use() {
    let outcome = run(&page(
        r#"var parsed = new DOMParser().parseFromString('<div><p>PARSEDTEXT</p></div>', 'text/html');
           var blank = document.implementation.createHTMLDocument('untitled');
           blank.body.appendChild(parsed.body.firstChild);
           var counts = parsed.querySelectorAll('p').length + '/' + blank.getElementsByTagName('p').length;
           document.getElementById('app').textContent = blank.body.textContent + counts;"#,
    ));
    assert!(
        renders(&outcome.html, "PARSEDTEXT"),
        "parseFromString has to build real nodes: {}",
        outcome.html
    );
    // 0 in the source document: appending moves the node, it does not copy it.
    // 1 in the new document: a detached document is searchable like the live one.
    assert!(
        renders(&outcome.html, "PARSEDTEXT0/1"),
        "the detached document must be searchable: {}",
        outcome.html
    );
}

/// The bare tag form of a selector used to match every element in the tree,
/// which is the kind of mistake that makes a page paint the wrong nodes.
#[test]
fn selectors_match_the_tag_they_name_and_nothing_else() {
    let outcome = run(
        r#"<html><body><p id="one">A</p><div><p>B</p><span>C</span></div><script>
           var counts = [
             document.querySelectorAll('p').length,
             document.querySelectorAll('div').length,
             document.querySelectorAll('body p').length,
             document.querySelectorAll('*').length,
             document.querySelectorAll('h1').length
           ].join(',');
           document.body.insertAdjacentHTML('beforeend', '<b id="tally">' + counts + '</b>');
           </script></body></html>"#,
    );
    assert!(
        renders(&outcome.html, "2,1,2,7,0"),
        "want 2 p, 1 div, 2 descendant p, 7 elements (the script tag counts), 0 h1: {}",
        outcome.html
    );
}

/// The Web Animations polyfill Google ships probes exactly these before it
/// installs anything, so the shapes have to be there and consistent.
#[test]
fn the_animation_surfaces_a_polyfill_probes_for_are_present() {
    let outcome = run(&page(
        r#"var a = document.createElement('div').animate([{opacity:'0'}, {opacity:'1'}], {duration: 1});
           var probes = [
             typeof document.timeline === 'object',
             typeof document.timeline.now === 'function',
             typeof document.timeline._play === 'function',
             typeof a.cancel === 'function',
             typeof a.finish === 'function',
             a.oncancel === null,
             typeof a.finished.then === 'function',
             getComputedStyle(document.documentElement).getPropertyValue('opacity') === ''
           ];
           document.getElementById('app').textContent = probes.every(Boolean) ? 'TIMELINEOK' : probes.join(',');"#,
    ));
    assert!(
        renders(&outcome.html, "TIMELINEOK"),
        "probe results: {}",
        outcome.html
    );
    assert!(
        outcome.console.is_empty(),
        "the probe page throws nothing: {:?}",
        outcome
            .console
            .iter()
            .map(|m| m.text.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_script_file_beyond_the_size_limit_is_left_alone_and_said() {
    let html = r#"<html><body><div id="app"></div><script src="/huge.js"></script></body></html>"#;
    let dom = HtmlParser::parse(html);
    let big = "x".repeat(16 * 1024 * 1024 + 1);
    let outcome = run_scripts(&dom, PAGE, &mut |url| {
        if url == "https://example.test/huge.js" {
            Some(big.clone())
        } else {
            None
        }
    });
    assert_eq!(outcome.scripts_run, 0, "an over-limit file must not run");
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("https://example.test/huge.js") && note.contains("16777217")),
        "the skip has to name the file and its size: {:?}",
        outcome.notes
    );
}

/// A page's scripts read `navigator` long before the server's view of our
/// headers ever reaches a human: if the two disagree, the disagreement itself
/// is the bot check that catches us. Both must come from one set of constants.
#[test]
fn navigator_reads_the_same_identity_the_http_headers_carry() {
    let html = r#"<html><body><div id="app"></div><script>
document.getElementById('app').textContent =
  navigator.userAgent + '|' + navigator.userAgentData.brands.length + '|' + navigator.platform + '|' + (window.chrome ? 'chrome' : 'none');
</script></body></html>"#;
    let dom = HtmlParser::parse(html);
    let outcome = run_scripts(&dom, PAGE, &mut |_| None);
    assert_eq!(outcome.scripts_run, 1, "the identity probe must run");
    let painted = outcome.html;
    assert!(
        painted.contains(rust_browser::network::chrome_ua()),
        "navigator.userAgent must equal the UA the HTTP client sends: {painted}"
    );
    assert!(
        painted.contains("|3|"),
        "userAgentData must list three brands (Not=A?Brand, Aether, Chromium): {painted}"
    );
    assert!(
        painted.contains(rust_browser::network::navigator_platform()),
        "navigator.platform must be this machine's Chromium value: {painted}"
    );
    assert!(
        painted.contains("|chrome"),
        "a Chromium build answers to window.chrome: {painted}"
    );
}
