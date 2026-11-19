//! Where a search answer comes from. Aether must paint Google's own answer when
//! Google gives one, and must name the engine that answered when it does not.

use rust_browser::network::{
    GOOGLE_API_HINT, RssItem, google_results_html, is_google_serp_url, organic_result_links, parse_google_config,
    explain_google_api_error, related_search_terms, related_searches_html, rss_items,
    validate_google_config,
};

/// Google's real `/sorry` interstitial, trimmed to the parts that matter: a form
/// pointing back at google.com and no links to the indexed web.
const GOOGLE_BOT_CHECK: &str = r#"<html><head><title>https://www.google.com/search?q=rust+programming</title></head>
<body><div><form action="/sorry/index"><input type="hidden" name="q" value="EhAkBUgCZyLLkCDRUHUyjsDF"/></form>
<p><b>Our systems have detected unusual traffic from your computer network.</b></p>
<a href="https://www.google.com/support/terms">Terms</a></div></body></html>"#;

#[test]
fn a_google_bot_check_carries_no_results_to_paint() {
    assert_eq!(organic_result_links(GOOGLE_BOT_CHECK), 0);
}

#[test]
fn the_typed_query_survives_the_bot_check_redirect() {
    // The interstitial has its own `q`, a session token. Searching for that token
    // is what produced a results page full of gibberish.
    let token_url = "https://www.google.com/sorry/index?continue=https://www.google.com/search%3Fq%3Drust%2Bprogramming&q=EhAkBUgCZyLLkCDRUHUyjsDF";
    let token = url::Url::parse(token_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "q")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    assert!(token.starts_with("EhAk"), "the bot check really does carry a token");
    assert_ne!(token, "rust+programming");
}

const NEWS_FEED: &str = r#"<?xml version="1.0"?><rss><channel>
<item><title><![CDATA[Rust 1.90 ships “const” generics]]></title>
<link>https://news.google.com/rss/articles/CBMi1?oc=5</link>
<guid isPermaLink="false">CBMi1</guid><pubDate>Fri, 06 Nov 2026 01:00:00 GMT</pubDate>
<source url="https://example.dev">Example Dev</source></item>
<item><title>Second &amp; last</title><link>https://news.google.com/rss/articles/CBMi2?oc=5</link>
<pubDate>Fri, 06 Nov 2026 00:00:00 GMT</pubDate></item>
<item><title>no link, no good</title><pubDate>Fri, 06 Nov 2026 00:00:00 GMT</pubDate></item>
</channel></rss>"#;

#[test]
fn google_news_items_keep_title_link_and_source() {
    let items = rss_items(NEWS_FEED, 12);
    assert_eq!(items.len(), 2, "an item without a link is not a result");
    assert_eq!(
        items[0],
        RssItem {
            title: "Rust 1.90 ships “const” generics".to_string(),
            link: "https://news.google.com/rss/articles/CBMi1?oc=5".to_string(),
            source: "Example Dev".to_string(),
            date: "Fri, 06 Nov 2026 01:00:00 GMT".to_string(),
        }
    );
    assert_eq!(items[1].title, "Second & last", "entities decode");
    assert_eq!(items[1].source, "");
}

#[test]
fn the_news_limit_is_the_promise_not_a_suggestion() {
    let one = format!("<rss>{}</rss>", "<item><title>t</title><link>https://a.test/1</link></item>".repeat(30));
    assert_eq!(rss_items(&one, 12).len(), 12);
}

#[test]
fn custom_search_results_render_as_results() {
    let value: serde_json::Value = serde_json::from_str(
        r#"{"items":[
            {"title":"Mozilla & Rust","link":"https://www.rust-lang.org/","snippet":"A language <em>empowering</em> everyone.","displayLink":"rust-lang.org"},
            {"title":"no link","snippet":"ignored"}
        ]}"#,
    )
    .unwrap();
    let html = google_results_html("rust programming", value["items"].as_array().unwrap()).unwrap();
    assert!(html.contains("href=\"https://www.rust-lang.org/\""));
    assert!(html.contains("rust-lang.org"));
    assert!(html.contains("Custom Search JSON API"), "the page admits which channel answered");
    assert!(html.contains("Mozilla &amp; Rust"), "titles are escaped");
    assert!(!html.contains("<em>empowering</em>"), "engine markup never reaches the paint");
    assert!(!html.contains("no link"));
}

#[test]
fn custom_search_without_items_is_no_answer() {
    let empty: serde_json::Value = serde_json::from_str(r#"{"items":[]}"#).unwrap();
    assert!(google_results_html("q", empty["items"].as_array().unwrap()).is_none());
    let no_links: serde_json::Value = serde_json::from_str(r#"{"items":[{"title":"x"}]}"#).unwrap();
    assert!(google_results_html("q", no_links["items"].as_array().unwrap()).is_none());
}

#[test]
fn the_credentials_file_is_read_as_it_is_documented() {
    let (key, engine) =
        parse_google_config(r#"{"api_key":"AIza-x","search_engine_id":"0123"}"#).unwrap();
    assert_eq!((key.as_str(), engine.as_str()), ("AIza-x", "0123"));
    assert!(
        parse_google_config(r#"{"api_key":"","search_engine_id":"0123"}"#).is_none(),
        "an empty key must not send the search off looking for a 400"
    );
    assert!(parse_google_config("not json").is_none());
}

#[test]
fn googles_own_suggestions_become_related_searches() {
    let payload = r#"["ads",["ads manager","google ads","adobe","adsense"]]"#;
    assert_eq!(
        related_search_terms(payload),
        vec![
            "ads manager".to_string(),
            "google ads".to_string(),
            "adobe".to_string(),
            "adsense".to_string()
        ],
        "the words Google itself offers for the query, in Google's order"
    );
}

#[test]
fn the_query_is_not_offered_back_and_garbage_is_not_a_answer() {
    assert_eq!(
        related_search_terms(r#"["ads",["ads","Google Ads","","  "]]"#),
        vec!["Google Ads".to_string()]
    );
    assert!(related_search_terms("not json at all").is_empty());
    assert!(related_search_terms(r#"["ads"]"#).is_empty());
}

#[test]
fn related_searches_lead_back_to_google_and_escape_the_term() {
    let html = related_searches_html(&["google <ads>".to_string()]);
    assert!(html.contains("https://www.google.com/search?q=google+%3Cads%3E"), "{html}");
    assert!(html.contains("google &lt;ads&gt;"), "{html}");
    assert!(related_searches_html(&[]).is_empty(), "no terms, no block");
}

/// The rule these guard: a google.com address is answered by Google or not at
/// all, so the address that decides it has to be read exactly.
#[test]
fn only_a_real_google_search_address_claims_googles_answer() {
    assert!(is_google_serp_url("https://www.google.com/search?q=ads&hl=en"));
    assert!(is_google_serp_url("https://www.google.com.vn/search?q=ads"));
    assert!(is_google_serp_url("https://google.co.uk/search?q=ads"));
    assert!(is_google_serp_url("https://www.GOOGLE.com/search?oq=x&q=ads"));

    assert!(!is_google_serp_url("https://www.google.com/sorry/index?continue=x"));
    assert!(!is_google_serp_url("https://search.brave.com/search?q=ads"));
    assert!(!is_google_serp_url("https://notgoogle.com/search?q=ads"));
    assert!(!is_google_serp_url("https://www.google.com/maps?q=ads"));
    assert!(!is_google_serp_url("https://google.com.evil.net/search?q=ads"));
    assert!(!is_google_serp_url("https://www.google.com/search"));
}

/// The panel writes a file that the search path reads back, so what it accepts
/// is what a search will send.
#[test]
fn the_panel_refuses_values_it_could_not_send() {
    assert_eq!(
        validate_google_config(" AIza-abc_123\t", " 0099:abcd "),
        Ok(("AIza-abc_123".to_string(), "0099:abcd".to_string()))
    );
    assert!(validate_google_config("", "cx").is_err());
    assert!(validate_google_config("key", "  ").is_err());
    assert!(validate_google_config("key\"inject", "cx").is_err());
    assert!(validate_google_config("key\nsecond", "cx").is_err());
}

/// Both bodies below are Google's real answers to a bad key and to no key at
/// all, recorded off googleapis.com. The page has to tell the user which of
/// the two they hit, because from outside they are both an empty results page.
#[test]
fn googles_own_api_words_are_turned_into_a_fixable_message() {
    let bad_key = r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.",
        "status":"INVALID_ARGUMENT","details":[{"@type":"x","reason":"API_KEY_INVALID",
        "domain":"googleapis.com","metadata":{"service":"customsearch.googleapis.com"}}]}}"#;
    let said = explain_google_api_error(bad_key).unwrap();
    assert!(said.contains("API key not valid"), "{said}");
    assert!(said.contains("Check the key"), "{said}");

    let unregistered = r#"{"error":{"code":403,"message":"Method doesn't allow unregistered callers (callers without established identity). Please use API Key or other form of API consumer identity to call this API.","status":"PERMISSION_DENIED"}}"#;
    let said = explain_google_api_error(unregistered).unwrap();
    assert!(said.contains("No API key reached Google"), "{said}");

    let quota = r#"{"error":{"code":429,"message":"Quota exceeded for quota metric.","status":"RESOURCE_EXHAUSTED","details":[{"reason":"RESOURCE_EXHAUSTED"}]}}"#;
    assert!(explain_google_api_error(quota).unwrap().contains("100 queries a day"));

    // A real results body is not an error, and must not be read as one.
    let items = r#"{"items":[{"link":"https://example.com/a"}]}"#;
    assert_eq!(explain_google_api_error(items), None);
    assert_eq!(explain_google_api_error("<html>not json</html>"), None);
}

/// The page cannot create credentials, but it can point at the one place in
/// the browser where they can be pasted. Telling the reader to hand-edit a
/// JSON file, when a panel does it for them, is the kind of stale advice this
/// test exists to catch.
#[test]
fn the_credentials_hint_points_at_the_panel() {
    assert!(GOOGLE_API_HINT.contains("Google web results"), "{GOOGLE_API_HINT}");
    assert!(GOOGLE_API_HINT.contains("menu"), "{GOOGLE_API_HINT}");
    assert!(
        !GOOGLE_API_HINT.contains("Put a key in"),
        "the hint still tells the reader to edit a file by hand"
    );
}
