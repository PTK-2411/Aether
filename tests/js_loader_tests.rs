//! The loader decides what a user sees: the server's body, the body after its
//! own scripts ran, or an explanation. These tests drive that decision offline
//! — no socket, no engine-side network — which is only possible because
//! `compose_page` takes the sub-resource fetcher as an argument.

use rust_browser::network::compose_page;

const URL: &str = "https://example.test/watch";

/// A shell that only a script can fill: `id="app"` plus no readable text.
const SHELL: &str = r#"<html><head><title>Tube</title></head><body><div id="app"></div><script>
var out = '';
for (var i = 0; i < 40; i++) out += 'REALVIDEO CHUNK ' + i + ' of the description ';
document.getElementById('app').textContent = out;
</script></body></html>"#;

fn compose(body: &str, status: u16, headers: &[(String, String)], src: Option<&str>) -> (String, bool, rust_browser::js::JsReport) {
    let wanted = src.map(|s| s.to_string());
    compose_page(body, URL, status, headers, &mut |url| {
        wanted
            .as_deref()
            .filter(|want| *want == url)
            .map(|_| {
                "var s = ''; for (var i = 0; i < 30; i++) s += 'FROMFILE CHUNK ' + i + ' ';"
                    .to_string()
                    + "document.getElementById('app').textContent = s;"
            })
    })
}

#[test]
fn a_shell_that_scripts_fill_is_rendered_instead_of_announced() {
    let (html, composed, js) = compose(SHELL, 200, &[], None);
    assert!(
        !composed,
        "the scripts filled the page, so no notice may replace it: {html}"
    );
    assert!(
        html.contains("REALVIDEO CHUNK 39"),
        "text built by a loop has to survive the round trip: {html}"
    );
    assert!(js.notes.is_empty(), "nothing was skipped, got {:?}", js.notes);
}

#[test]
fn a_shell_the_scripts_cannot_fill_still_gets_an_explanation() {
    let body = r#"<html><head><title>Tube</title></head><body><div id="app"></div><script>
var unused = 1;
</script></body></html>"#;
    let (html, composed, _) = compose(body, 200, &[], None);
    assert!(composed, "an empty shell after the scripts needs the notice");
    assert!(
        html.contains("after its scripts ran"),
        "the notice must describe what actually happened: {html}"
    );
    assert!(
        html.contains(URL),
        "the notice has to carry a link to the real page"
    );
}

#[test]
fn a_blocked_page_is_not_handed_to_the_engine() {
    let body = r#"<html><body><script>document.body.textContent = 'HIJACKEDTEXT';</script></body></html>"#;
    let headers = vec![("server".to_string(), "cloudflare".to_string())];
    let (html, composed, js) = compose(body, 403, &headers, None);
    assert!(composed, "a refusal stays a refusal");
    assert!(
        !html.contains("HIJACKEDTEXT"),
        "a page Aether refused must not be executed: {html}"
    );
    assert!(js.notes.is_empty() && js.console.is_empty());
}

#[test]
fn an_external_script_the_loader_answers_does_run() {
    let body = r#"<html><body><div id="app"></div><script src="/app.js"></script></body></html>"#;
    let (html, composed, js) = compose(
        body,
        200,
        &[],
        Some("https://example.test/app.js"),
    );
    assert!(
        html.contains("FROMFILE CHUNK 29"),
        "a script file the loader returned has to run: {html}"
    );
    assert!(js.notes.iter().all(|n| !n.contains("could not be fetched")));
    let _ = composed;
}

#[test]
fn an_external_script_that_never_arrived_is_named() {
    let body = r#"<html><body><div id="app"></div><script src="/missing.js"></script></body></html>"#;
    let (_, _, js) = compose(body, 200, &[], None);
    assert!(
        js.notes
            .iter()
            .any(|note| note.contains("https://example.test/missing.js")),
        "a script file that could not be loaded has to be named, got {:?}",
        js.notes
    );
}

#[test]
fn a_plain_html_page_is_returned_byte_for_byte() {
    let body = "<html><body><p>Just text, no scripts at all.</p></body></html>";
    let (html, composed, js) = compose(body, 200, &[], None);
    assert_eq!(html, body, "a page with no scripts must not be rewritten");
    assert!(!composed);
    assert!(js.notes.is_empty() && js.console.is_empty());
}
