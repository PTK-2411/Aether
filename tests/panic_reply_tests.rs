//! A tab stuck on "Loading..." forever is not a slow page: it is a reply that
//! will never arrive. The loader runs on its own thread and the only thing that
//! ends a tab's loading state is the message that thread sends back, so a panic
//! inside it has to become that message instead of the end of the thread.

use rust_browser::network::{LoadError, PageResponse, guarded_load};

fn page(url: &str) -> PageResponse {
    PageResponse {
        url: url.to_string(),
        html: "<html><body><p>done</p></body></html>".to_string(),
        external_css: Vec::new(),
        title: "done".to_string(),
        status: 200,
        status_text: "OK".to_string(),
        headers: Vec::new(),
        duration_ms: 5,
        js: Default::default(),
    }
}

/// The panics below are the expected input, so each test swaps the default hook
/// out for one that stays quiet and puts the original back afterwards.
fn quiet_hook() -> Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync + 'static> {
    std::panic::take_hook()
}

#[test]
fn a_panicking_loader_answers_with_an_error_instead_of_silence() {
    let previous = quiet_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let outcome =
        guarded_load("https://www.youtube.com/watch?v=deadbeef", |_| -> Result<PageResponse, LoadError> {
            panic!("index out of bounds: the len is 0 but the index is 7")
        });
    std::panic::set_hook(previous);

    let err = match outcome {
        Ok(_) => panic!("a panic cannot produce a page"),
        Err(err) => err,
    };
    assert_eq!(err.code, "ERR_AETHER_CRASH");
    assert!(
        err.description.contains("index out of bounds"),
        "the crash message must reach the page: {}",
        err.description
    );
    assert!(
        err.description.contains("youtube.com"),
        "the reader needs to know which site did it: {}",
        err.description
    );
    assert!(
        err.hint().contains("Reloading"),
        "a crash is not a network problem, so the advice must differ: {}",
        err.hint()
    );
}

/// A panic payload is not always a string literal; the guard must still answer.
#[test]
fn a_non_string_panic_still_produces_a_reply() {
    let previous = quiet_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let outcome = guarded_load("https://example.com/", |_| -> Result<PageResponse, LoadError> {
        panic!("{}", 404u16)
    });
    std::panic::set_hook(previous);

    let err = outcome.expect_err("a panicking loader must answer with an error");
    assert_eq!(err.code, "ERR_AETHER_CRASH");
    assert!(!err.detail.is_empty());
}

/// The guard is a wrapper, not a filter: a page that loaded is the page the tab
/// gets, and a transport error keeps its own Chrome-style code.
#[test]
fn a_clean_load_and_an_ordinary_error_pass_through_unchanged() {
    let ok = guarded_load("https://example.com/", |url| Ok(page(url)))
        .expect("the loader said the page is fine");
    assert_eq!(ok.url, "https://example.com/");
    assert_eq!(ok.status, 200);

    let refused = LoadError {
        code: "ERR_CONNECTION_REFUSED".to_string(),
        title: "This site can't be reached".to_string(),
        description: "news.bbc.co.uk refused the connection.".to_string(),
        detail: "tcp reset".to_string(),
        url: "https://news.bbc.co.uk/".to_string(),
    };
    let outcome = guarded_load("https://news.bbc.co.uk/", |_| Err(refused));
    let err = outcome.expect_err("an error stays an error");
    assert_eq!(err.code, "ERR_CONNECTION_REFUSED");
    assert_eq!(err.url, "https://news.bbc.co.uk/");
}
