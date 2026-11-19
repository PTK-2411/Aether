use std::net::Ipv4Addr;
use eframe::egui;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use url::Url;

/// The web introduces itself to servers as one of a few known engines, and a
/// site's bot filter, CDN or paywall reads those few header strings to decide
/// whether the request is worth serving: an unknown brand gets a challenge
/// page or an empty shell. Every client that speaks for a web page borrows the
/// identity below, and the JS layer (`navigator.userAgent`, `.userAgentData`)
/// is spliced from the same constants, so a script check and a header check
/// can never disagree. `plain_reader_client` is the deliberate exception: the
/// plain-HTML endpoints Aether's search falls back to are built for honest
/// readers, and Google rejects a claimed Chrome that arrives with a Rust TLS
/// fingerprint.
/// The Chromium major version the whole identity claims.
pub const CHROME_VERSION: &str = "151";
/// Full User-Agent string, written the way Chrome on *this* operating system
/// writes it. The frozen parts are Chrome's own freezes: Windows 11 still
/// reports `NT 10.0`, macOS still reports `10_15_7` even on Apple silicon, and
/// Linux reports `X11; Linux x86_64` under Wayland too — copying those freezes
/// is what keeps the string consistent with the machine it runs on.
pub fn chrome_ua() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
        "macos" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
        _ => "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
    }
}
/// What `navigator.appVersion` reads: the UA minus its `Mozilla/5.0 (` head.
pub fn chrome_app_version() -> &'static str {
    match std::env::consts::OS {
        "windows" => "5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
        "macos" => "5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
        _ => "5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36",
    }
}
/// The brand list sent as `sec-ch-ua` (and read by scripts as
/// `navigator.userAgentData.brands`). Aether keeps its own seat the way a
/// Chromium-based build lists itself, at the same major version as Chromium.
pub const SEC_CH_UA: &str = "\"Not=A?Brand\";v=\"99\", \"Aether\";v=\"151\", \"Chromium\";v=\"151\"";
/// The brand list as a JS array literal for `userAgentData.brands`.
pub const CHROME_BRANDS_JS: &str = "[{ brand: \"Not=A?Brand\", version: \"99\" }, { brand: \"Aether\", version: \"151\" }, { brand: \"Chromium\", version: \"151\" }]";
/// `sec-ch-ua-platform` for this machine: the quoted OS name Chrome reports.
pub fn sec_ch_ua_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "\"Windows\"",
        "macos" => "\"macOS\"",
        _ => "\"Linux\"",
    }
}
/// What `navigator.platform` reads on this machine — the value a real Chrome
/// on the same OS reports (Win32 and MacIntel even on 64-bit/silicon builds).
pub fn navigator_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Win32",
        "macos" => "MacIntel",
        _ => "Linux x86_64",
    }
}
const SEC_CH_UA_MOBILE: &str = "?0";

/// The client-hint headers a Chromium navigation carries. Real Chrome only
/// sends them on secure origins; callers keep that rule.
fn chromium_hint_headers() -> [(&'static str, &'static str); 3] {
    [
        ("sec-ch-ua", SEC_CH_UA),
        ("sec-ch-ua-mobile", SEC_CH_UA_MOBILE),
        ("sec-ch-ua-platform", sec_ch_ua_platform()),
    ]
}

/// The one place a web-page client is born: Chromium identity baked in at
/// client level, so every request a client makes agrees with every other.
pub fn chromium_client_builder() -> reqwest::blocking::ClientBuilder {
    let mut hints = reqwest::header::HeaderMap::new();
    for (name, value) in chromium_hint_headers() {
        hints.insert(name, reqwest::header::HeaderValue::from_static(value));
    }
    reqwest::blocking::Client::builder()
        .user_agent(chrome_ua())
        .default_headers(hints)
}

/// A top-level navigation — the user typed or clicked an address — carries the
/// sec-fetch set and `Upgrade-Insecure-Requests` exactly as Chromium does.
fn apply_document_headers(req: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
    let mut req = req
        .header("Upgrade-Insecure-Requests", "1")
        .header("sec-fetch-dest", "document")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-site", "none")
        .header("sec-fetch-user", "?1");
    for (name, value) in chromium_hint_headers() {
        req = req.header(name, value);
    }
    req
}

/// A sub-resource (script, sheet, image) says who asked for it through the
/// sec-fetch trio, with `sec-fetch-site` computed the way Chromium computes it:
/// same host is `same-origin`, a host sharing the last two labels is the
/// closest a headerless guess gets to `same-site` (a public-suffix list would
/// be needed to do better), everything else is `cross-site`.
fn apply_subresource_headers(
    req: reqwest::blocking::RequestBuilder,
    page_url: &str,
    resource_url: &str,
    dest: &'static str,
) -> reqwest::blocking::RequestBuilder {
    req.header("sec-fetch-dest", dest)
        .header("sec-fetch-mode", "no-cors")
        .header("sec-fetch-site", sec_fetch_site_for(page_url, resource_url))
}

fn origin_host(address: &str) -> Option<String> {
    Some(Url::parse(address).ok()?.host_str()?.to_ascii_lowercase())
}

fn registrable_host(host: &str) -> String {
    if host.parse::<Ipv4Addr>().is_ok() || !host.contains('.') {
        return host.to_string();
    }
    let labels: Vec<&str> = host.split('.').collect();
    let start = labels.len() - 2;
    labels[start..].join(".")
}

pub fn sec_fetch_site_for(page_url: &str, resource_url: &str) -> &'static str {
    match (origin_host(page_url), origin_host(resource_url)) {
        (Some(page), Some(res)) if page == res => "same-origin",
        (Some(page), Some(res)) if registrable_host(&page) == registrable_host(&res) => "same-site",
        _ => "cross-site",
    }
}

#[derive(Debug, Clone)]
pub struct PageResponse {
    pub url: String,
    pub html: String,
    pub external_css: Vec<String>,
    pub title: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub duration_ms: u64,
    /// What the JavaScript engine did with this page.
    pub js: crate::js::JsReport,
}

pub enum NetworkMessage {
    PageLoaded {
        tab_id: usize,
        result: Result<PageResponse, LoadError>,
    },
}

pub struct NetworkManager {
    sender: Sender<NetworkMessage>,
    receiver: Receiver<NetworkMessage>,
    repaint: Option<egui::Context>,
}

impl NetworkManager {
    pub fn new() -> Self {
        let (sender, receiver) = channel();
        NetworkManager { sender, receiver, repaint: None }
    }

    /// egui only runs `update` when it decides something is worth repainting. A reply
    /// that lands after the last frame would sit unread in the channel, which looks
    /// like a tab frozen on "Loading..." in an idle window. The context lets the
    /// worker thread ask for the frame that will read it.
    pub fn set_repaint_context(&mut self, ctx: egui::Context) {
        self.repaint = Some(ctx);
    }

    pub fn try_recv(&self) -> Option<NetworkMessage> {
        self.receiver.try_recv().ok()
    }

    pub fn fetch(&self, tab_id: usize, raw_url: &str) {
        let tx = self.sender.clone();
        let repaint = self.repaint.clone();
        let target_url = normalize_url(raw_url);

        thread::spawn(move || {
            let res = guarded_load(&target_url, fetch_url_content);
            let _ = tx.send(NetworkMessage::PageLoaded {
                tab_id,
                result: res,
            });
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }
}

fn is_valid_domain_or_ip(trimmed: &str) -> bool {
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return false;
    }

    let authority = match trimmed.find(|c| c == '/' || c == '?' || c == '#') {
        Some(idx) => &trimmed[..idx],
        None => trimmed,
    };

    if authority.is_empty() {
        return false;
    }

    let host = match authority.rsplit_once(':') {
        Some((h, port_str)) => {
            if port_str.parse::<u16>().is_ok() {
                h
            } else {
                return false;
            }
        }
        None => authority,
    };

    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }

    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return false;
    }

    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }

    for label in &labels {
        if label.is_empty() {
            return false;
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
    }

    let tld = labels.last().unwrap();
    if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }

    true
}

pub fn normalize_url(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "about:newtab".to_string();
    }

    if trimmed == "about:welcome" || trimmed == "about:newtab" || trimmed == "about:home" {
        return "about:newtab".to_string();
    }

    if trimmed.starts_with("about:") {
        return trimmed.to_string();
    }

    if trimmed.starts_with("file://") {
        return trimmed.to_string();
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }

    // Localhost handling (e.g. "localhost", "localhost:8080", "localhost/dashboard")
    if trimmed == "localhost" || trimmed.starts_with("localhost:") || trimmed.starts_with("localhost/") {
        return format!("http://{}", trimmed);
    }

    // If it looks like a valid domain or IPv4 address, navigate directly via HTTPS
    if is_valid_domain_or_ip(trimmed) {
        return format!("https://{}", trimmed);
    }

    // Otherwise treat as search query on Google Search
    let encoded = url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect::<String>();
    format!("https://www.google.com/search?q={}", encoded)
}

pub fn resolve_relative_url(base_url: &str, href: &str) -> String {
    let trimmed_href = href.trim();
    if trimmed_href.starts_with("about:")
        || trimmed_href.starts_with("http://")
        || trimmed_href.starts_with("https://")
        || trimmed_href.starts_with("file://")
    {
        return trimmed_href.to_string();
    }

    if trimmed_href.starts_with("//") {
        if base_url.starts_with("http://") {
            return format!("http:{}", trimmed_href);
        } else {
            return format!("https:{}", trimmed_href);
        }
    }

    if let Ok(base) = Url::parse(base_url) {
        if let Ok(resolved) = base.join(trimmed_href) {
            return resolved.to_string();
        }
    }

    trimmed_href.to_string()
}

#[derive(Debug, Clone)]
pub struct LoadError {
    /// Chrome-style net error code, e.g. `ERR_NAME_NOT_RESOLVED`.
    pub code: String,
    /// Heading shown on the error page, e.g. "This site can't be reached".
    pub title: String,
    /// One-sentence explanation of what went wrong.
    pub description: String,
    /// Underlying transport message, kept for DevTools/console.
    pub detail: String,
    pub url: String,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.description)
    }
}

impl LoadError {
    /// Practical next step, shown under the error code like Chrome does.
    pub fn hint(&self) -> &'static str {
        match self.code.as_str() {
            "ERR_NAME_NOT_RESOLVED" => {
                "Try checking the address for typos, or verify that your network's DNS server is reachable."
            }
            "ERR_CONNECTION_TIMED_OUT" => {
                "Try reloading once the server is back; a firewall or an idle host can cause this."
            }
            _ if self.code.starts_with("NET::ERR_CERT") => {
                "If you own this site, its certificate must list this hostname — a certificate issued for another domain will always be rejected."
            }
            "ERR_CONNECTION_REFUSED" => {
                "Make sure the server is running and accepting connections on this port."
            }
            "ERR_TOO_MANY_REDIRECTS" => {
                "Clearing cookies for this site usually breaks a redirect loop."
            }
            "ERR_AETHER_CRASH" => {
                "Reloading usually works; if it keeps happening, the page has something in it that Aether's parser cannot handle yet."
            }
            "ERR_FILE_NOT_FOUND" => {
                "Check the path, or drag the file onto the window to open it."
            }
            _ => "Try reloading the page, then check your internet connection.",
        }
    }
}

pub(crate) fn host_of(url_str: &str) -> String {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| url_str.to_string())
}

/// Turns a reqwest failure into the closest Chrome net-error code plus a
/// human-readable explanation, instead of leaking the raw transport string.
fn classify_load_error(err: &reqwest::Error, url_str: &str) -> LoadError {
    let mut detail = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(s) = source {
        let msg = s.to_string();
        if !detail.contains(&msg) {
            detail.push_str(&format!(" — {}", msg));
        }
        source = std::error::Error::source(s);
    }
    let lower = detail.to_ascii_lowercase();
    let host = host_of(url_str);

    let (code, title, description) = if lower.contains("invalid peer certificate")
        || lower.contains("certificate")
        || lower.contains("rustls")
    {
        let (cert_code, reason) = if lower.contains("not valid for name")
            || lower.contains("common name")
            || lower.contains("hostname mismatch")
        {
            (
                "NET::ERR_CERT_COMMON_NAME_INVALID",
                format!(
                    "{}'s security certificate isn't valid for this hostname — it was issued for a different site, so the connection was blocked.",
                    host
                ),
            )
        } else if lower.contains("expired") {
            (
                "NET::ERR_CERT_DATE_INVALID",
                format!("{}'s security certificate has expired.", host),
            )
        } else {
            (
                "NET::ERR_CERT_AUTHORITY_INVALID",
                format!(
                    "{}'s security certificate isn't trusted, so the connection was blocked.",
                    host
                ),
            )
        };
        (cert_code, "Your connection isn't private", reason)
    } else if lower.contains("failed to lookup address information")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname")
        || lower.contains("no address associated")
        || lower.contains("dns error")
    {
        (
            "ERR_NAME_NOT_RESOLVED",
            "This site can't be reached",
            format!("{}'s server IP address could not be found. Check the spelling, the network connection, or the DNS settings.", host),
        )
    } else if err.is_timeout() {
        (
            "ERR_CONNECTION_TIMED_OUT",
            "This site can't be reached",
            format!("{} took too long to respond.", host),
        )
    } else if lower.contains("connection refused") {
        (
            "ERR_CONNECTION_REFUSED",
            "This site can't be reached",
            format!("{} refused the connection.", host),
        )
    } else if lower.contains("reset") || lower.contains("broken pipe") {
        (
            "ERR_CONNECTION_RESET",
            "The connection was reset",
            format!("The connection to {} was closed unexpectedly.", host),
        )
    } else if lower.contains("invalid data") || lower.contains("malformed") {
        (
            "ERR_INVALID_RESPONSE",
            "This page isn't working",
            format!("{} sent a response that Aether couldn't understand.", host),
        )
    } else if err.is_redirect() {
        (
            "ERR_TOO_MANY_REDIRECTS",
            "The page isn't redirecting properly",
            format!("{} has redirected too many times to load the page.", host),
        )
    } else if err.is_decode() {
        (
            "ERR_CONTENT_DECODING_FAILED",
            "This page isn't working",
            format!("{} sent compressed data that couldn't be decoded.", host),
        )
    } else {
        (
            "ERR_NETWORK",
            "This site can't be reached",
            format!("Aether could not open the page at {} because the network connection failed.", host),
        )
    };

    LoadError {
        code: code.to_string(),
        title: title.to_string(),
        description,
        detail,
        url: url_str.to_string(),
    }
}

/// A loader that panicked used to end its thread before it could reply, and the
/// tab it belonged to then waited for a message that could never arrive. Catching
/// the panic turns that crash into an ordinary error page the tab can render.
pub fn guarded_load<F>(url_str: &str, load: F) -> Result<PageResponse, LoadError>
where
    F: FnOnce(&str) -> Result<PageResponse, LoadError>,
{
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(url_str)));
    match outcome {
        Ok(res) => res,
        Err(payload) => {
            // `&payload` would be a reference to the box itself, which is its own
            // `Any` and hides the panic message, so the box is dereferenced here.
            let message = panic_message(&*payload);
            Err(LoadError {
                code: "ERR_AETHER_CRASH".to_string(),
                title: "This page made Aether give up".to_string(),
                description: format!(
                    "Aether stopped loading {} while working on the response: {}",
                    host_of(url_str),
                    message
                ),
                detail: message,
                url: url_str.to_string(),
            })
        }
    }
}

fn panic_message(payload: &dyn std::any::Any) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "the loader stopped without a message".to_string()
    }
}

/// `<meta http-equiv="refresh" content="0;url=/next">` is a redirect written in
/// markup instead of a 30x status, so the HTTP layer never follows it. Google's
/// own scriptless answer is one of these, and so are many upgrade notices.
/// Addresses are cut from the original bytes, never from the lowercased copy,
/// because a URL's capitalisation is part of it.
pub fn meta_refresh_target(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("<meta") {
        let start = search + rel;
        let end = (start + 400).min(lower.len());
        search = start + "<meta".len();
        let tag = &lower[start..end];
        if !tag.contains("http-equiv=\"refresh\"") && !tag.contains("http-equiv='refresh'") {
            continue;
        }
        let Some(content_at) = tag.find("content=") else { continue };
        let value_start = start + content_at + "content=".len();
        let raw = &html[value_start..];
        let quoted = raw.trim_start_matches(['"', '\'']);
        let field: String = quoted
            .chars()
            .take_while(|c| *c != '"' && *c != '\'' && *c != '>')
            .collect();
        for part in field.split(';') {
            let part = part.trim();
            let Some((key, value)) = part.split_once('=') else { continue };
            if key.trim().eq_ignore_ascii_case("url") {
                let url = value.trim().trim_matches(['\'', '"']);
                if !url.is_empty() {
                    return Some(url.to_string());
                }
            }
        }
    }
    None
}

/// Chrome follows refresh markup the same way it follows a 301, and stops after
/// a few hops when the page refreshes to itself.
const MAX_META_REFRESH_HOPS: usize = 3;

/// `#section` moves are a scroll, not a new page; following them would refetch
/// the document the scripts already ran on.
fn same_page_ignoring_fragment(current: &str, next: &str) -> bool {
    let without = |u: &str| {
        Url::parse(u)
            .ok()
            .map(|mut parsed| {
                parsed.set_fragment(None);
                parsed.to_string()
            })
    };
    let (Some(a), Some(b)) = (without(current), without(next)) else {
        return false;
    };
    a == b
}

fn fetch_url_content(url_str: &str) -> Result<PageResponse, LoadError> {
    let mut page = fetch_url_once(url_str)?;
    for _ in 0..MAX_META_REFRESH_HOPS {
        // A script that set `location.href` is a redirect the same way a 301
        // is, so it is followed with the same budget and the same stop rule.
        let Some(target) = meta_refresh_target(&page.html).or_else(|| page.js.navigated_to.take()) else {
            return Ok(page);
        };
        let next = resolve_relative_url(&page.url, &target);
        if next == page.url
            || !next.starts_with("http")
            || same_page_ignoring_fragment(&page.url, &next)
        {
            return Ok(page);
        }
        match fetch_url_once(&next) {
            Ok(next_page) => page = next_page,
            // The refresh target failed to load; the page that announced it is
            // still a real answer, so keep it instead of replacing it with an
            // error for a URL the user never typed.
            Err(_) => return Ok(page),
        }
    }
    Ok(page)
}

/// The page a user ends up seeing: the server's body with its own scripts run,
/// or an explanation when there is nothing runnable to show. `fetch_src` is how
/// a `<script src>` reaches the network, so tests can answer it offline.
///
/// Returns `(html, notice_composed_by_aether, what_the_engine_said)`.
pub fn compose_page(
    body: &str,
    url: &str,
    status: u16,
    headers: &[(String, String)],
    fetch_src: &mut dyn FnMut(&str) -> Option<String>,
) -> (String, bool, crate::js::JsReport) {
    let page_title = extract_title_or(body, url);

    let lower = body.to_ascii_lowercase();
    let has_scripts = lower.contains("<script");
    let is_script_heavy = body.len() > 60_000
        || lower.contains("id=\"root\"")
        || lower.contains("id=\"app\"")
        || lower.contains("data-reactroot")
        || lower.contains("ng-app");
    let near_empty_denial = !matches!(status, 200..=299) && visible_text_len(&body) < 200;
    // A page we write ourselves needs no style sheets from its origin, and
    // fetching those sheets is what turned a blocked site into a spinner.
    let mut composed_notice = false;
    let mut final_html = if let Some(reason) = challenge_page_reason(headers, body) {
        composed_notice = true;
        blocked_by_site_html(url, &host_of(url), status, &reason)
    } else if near_empty_denial {
        composed_notice = true;
        blocked_by_site_html(
            url,
            &host_of(url),
            status,
            "The server answered with an error status and almost no readable text.",
        )
    } else {
        body.to_string()
    };

    // An empty shell is precisely the case the engine exists for, so scripts
    // run before Aether decides a page has nothing to show. Their own copy of
    // the tree comes back as markup, which the parser then reads as usual.
    let mut js = crate::js::JsReport::default();
    if !composed_notice
        && has_scripts
        && (url.starts_with("http://") || url.starts_with("https://"))
    {
        let dom = crate::html_parser::HtmlParser::parse(&final_html);
        let outcome = crate::js::run_scripts(&dom, url, fetch_src);
        js = crate::js::JsReport::of(&outcome);
        final_html = outcome.html;
    }

    // Only now, if the page is still an empty shell, tell the user why.
    if !composed_notice
        && visible_text_len(&final_html) < 250
        && has_scripts
        && is_script_heavy
    {
        final_html = embedded_json_content_html(url, body)
            .unwrap_or_else(|| spa_notice_html(url, &page_title));
        composed_notice = true;
    }

    (final_html, composed_notice, js)
}

fn fetch_url_once(url_str: &str) -> Result<PageResponse, LoadError> {
    if url_str == "about:welcome" || url_str == "about:home" || url_str == "about:newtab" {
        return Ok(PageResponse {
            url: "about:newtab".to_string(),
            html: WELCOME_HTML.to_string(),
            external_css: Vec::new(),
            title: "New Tab".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
            duration_ms: 1,
            js: Default::default(),
        });
    }

    if url_str == "about:ai" || url_str.contains("gemini.google.com") {
        return Ok(PageResponse {
            url: "about:ai".to_string(),
            html: AI_MODE_HTML.to_string(),
            external_css: Vec::new(),
            title: "Aether AI Mode".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
            duration_ms: 1,
            js: Default::default(),
        });
    }

    if url_str == "about:test" || url_str == "about:acid" {
        return Ok(PageResponse {
            url: url_str.to_string(),
            html: TEST_SUITE_HTML.to_string(),
            external_css: Vec::new(),
            title: "CSS & DOM Test Suite".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
            duration_ms: 1,
            js: Default::default(),
        });
    }

    if url_str == "about:credits" {
        return Ok(PageResponse {
            url: url_str.to_string(),
            html: CREDITS_HTML.to_string(),
            external_css: Vec::new(),
            title: "Credits & Engine Architecture".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
            duration_ms: 1,
            js: Default::default(),
        });
    }

    if url_str == "about:blank" {
        return Ok(PageResponse {
            url: url_str.to_string(),
            html: "<html><body></body></html>".to_string(),
            external_css: Vec::new(),
            title: "Blank Tab".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
            duration_ms: 1,
            js: Default::default(),
        });
    }

    if let Some(file_path) = url_str.strip_prefix("file://") {
        match std::fs::read(file_path) {
            Ok(bytes) => {
                let content = decode_body(&bytes, None);
                let sheet_urls = extract_stylesheet_urls(&content);
                let mut external_css = Vec::new();
                let base_path = std::path::Path::new(file_path).parent().unwrap_or(std::path::Path::new(""));
                for raw_href in sheet_urls {
                    let resolved_path = base_path.join(&raw_href);
                    if let Ok(css_text) = std::fs::read_to_string(resolved_path) {
                        external_css.push(css_text);
                    }
                }

                return Ok(PageResponse {
                    url: url_str.to_string(),
                    title: file_path.to_string(),
                    html: content,
                    external_css,
                    status: 200,
                    status_text: "OK".to_string(),
                    headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
                    duration_ms: 1,
                    js: Default::default(),
                });
            }
            Err(e) => {
                return Err(LoadError {
                    code: "ERR_FILE_NOT_FOUND".to_string(),
                    title: "This site isn't available".to_string(),
                    description: format!("Aether could not open the local file {}.", file_path),
                    detail: e.to_string(),
                    url: url_str.to_string(),
                });
            }
        }
    }

    // HTTP / HTTPS fetching via reqwest
    let start_time = std::time::Instant::now();
    let client = chromium_client_builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| LoadError {
            code: "ERR_INTERNET_DISCONNECTED".to_string(),
            title: "Aether can't connect to the network".to_string(),
            description: "The browser could not set up a secure connection.".to_string(),
            detail: e.to_string(),
            url: url_str.to_string(),
        })?;

    let response = apply_document_headers(
        client
            .get(url_str)
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
            .header("Accept-Language", "en-US,en;q=0.9,vi;q=0.8"),
    )
    .send()
    .map_err(|e| classify_load_error(&e, url_str))?;
    let status = response.status().as_u16();
    let status_text = response.status().canonical_reason().unwrap_or("").to_string();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let final_url = response.url().to_string();
    let body_bytes = response.bytes().map_err(|e| classify_load_error(&e, url_str))?;
    let content_type = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    let body = decode_body(&body_bytes, content_type);
    let duration_ms = start_time.elapsed().as_millis() as u64;

    // Search engines answer a scriptless client with an empty shell. Rather
    // than painting a blank page, replay the same query against engines that
    // do serve plain HTML, and say on the page which one answered. Every
    // result below comes from a live engine; nothing is composed here.
    let (final_url, body) = if is_search_results_url(&final_url) || is_search_results_url(url_str) {
        live_search_body(url_str, &final_url, body)
    } else {
        (final_url, body)
    };

    // A style sheet and a script are both decoration on a page that is already
    // in hand. The main client's twelve-second fuse applied once per
    // sub-resource is how a tab with six sheets stayed on "Loading..." for the
    // better part of a minute, so sub-resources get a short client.
    let sub_client = chromium_client_builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| client.clone());

    let fetched_at = std::time::Instant::now();
    let mut fetched = 0usize;
    let (final_html, composed_notice, js) = compose_page(&body, &final_url, status, &headers, &mut |src| {
        if fetched >= 8 || fetched_at.elapsed() > std::time::Duration::from_secs(8) {
            return None;
        }
        fetched += 1;
        apply_subresource_headers(sub_client.get(src).header("Accept", "*/*"), &final_url, src, "script")
            .send()
            .ok()
            .and_then(|resp| resp.text().ok())
    });
    let title = extract_title_or(&final_html, &final_url);

    let mut external_css = Vec::new();
    let sheet_urls = if composed_notice {
        Vec::new()
    } else {
        extract_stylesheet_urls(&final_html)
    };
    // A style sheet is decoration on a page that is already in hand. The main
    // client's twelve-second fuse applied once per sheet is how a tab with six
    // sheets stayed on "Loading..." for the better part of a minute, so
    // sub-resources get a short client and the whole pass a hard budget.
    let css_start = std::time::Instant::now();
    let budget = std::time::Duration::from_secs(6);
    for raw_href in sheet_urls.into_iter().take(8) {
        if css_start.elapsed() >= budget {
            break;
        }
        let resolved = resolve_relative_url(&final_url, &raw_href);
        if resolved.starts_with("http://") || resolved.starts_with("https://") {
            if let Ok(css_resp) = apply_subresource_headers(sub_client.get(&resolved).header("Accept", "text/css,*/*;q=0.1"), &final_url, &resolved, "style").send() {
                if css_resp.status().is_success() {
                    if let Ok(css_text) = css_resp.text() {
                        let nested_imports = extract_css_imports(&css_text);
                        for imp in nested_imports.into_iter().take(4) {
                            if css_start.elapsed() >= budget {
                                break;
                            }
                            let imp_res = resolve_relative_url(&resolved, &imp);
                            if imp_res.starts_with("http://") || imp_res.starts_with("https://") {
                                if let Ok(n_resp) = apply_subresource_headers(sub_client.get(&imp_res).header("Accept", "text/css,*/*;q=0.1"), &final_url, &imp_res, "style").send() {
                                    if n_resp.status().is_success() {
                                        if let Ok(n_text) = n_resp.text() {
                                            external_css.push(n_text);
                                        }
                                    }
                                }
                            }
                        }
                        external_css.push(css_text);
                    }
                }
            }
        }
    }

    Ok(PageResponse {
        url: final_url,
        html: final_html,
        external_css,
        title,
        status,
        status_text,
        headers,
        duration_ms,
        js,
    })
}

/// Decode a response body using the charset from the HTTP header, an HTML
/// `<meta charset>` declaration, or UTF-8 as a last resort.
pub fn decode_body(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some(label) = content_type.and_then(charset_from_content_type) {
        if let Some(decoded) = decode_with_label(bytes, &label) {
            return decoded;
        }
    }
    if let Some(label) = sniff_meta_charset(bytes) {
        if let Some(decoded) = decode_with_label(bytes, &label) {
            return decoded;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn charset_from_content_type(content_type: &str) -> Option<String> {
    content_type
        .to_ascii_lowercase()
        .split(';')
        .find_map(|part| part.trim().strip_prefix("charset=").map(|c| c.trim_matches('"').to_string()))
}

/// Looks for `<meta charset=...>` or `<meta http-equiv=content-type; charset=...>`
/// in the leading bytes, where such declarations must appear to be honoured.
fn sniff_meta_charset(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find("<meta") {
        let start = search_from + rel;
        let end = text[start..].find('>').map(|r| start + r + 1).unwrap_or(text.len());
        let tag = &text[start..end];
        if let Some(idx) = tag.find("charset") {
            let rest = tag[idx + 7..].trim_start_matches([' ', '=', '"', '\'']);
            let label: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
                .collect();
            if !label.is_empty() {
                return Some(label);
            }
        }
        search_from = end;
    }
    None
}

/// Latin-1 / windows-1252 byte-to-codepoint tables differ only in 0x80..0x9F;
/// the printable half is identical to Unicode, so a 128-entry table suffices.
const WINDOWS_1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}', '\u{017D}', '\u{FFFD}',
    '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
];

fn byte_to_char(b: u8, windows_1252: bool) -> char {
    if b < 0x80 {
        b as char
    } else if windows_1252 && (b as usize) < 0xA0 {
        WINDOWS_1252_HIGH[b as usize - 0x80]
    } else {
        b as char
    }
}

fn decode_with_label(bytes: &[u8], label: &str) -> Option<String> {
    let norm = label.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    match norm.as_str() {
        "utf-8" | "utf8" => Some(
            String::from_utf8(bytes.to_vec())
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        ),
        "iso-8859-1" | "latin1" => Some(bytes.iter().map(|&b| byte_to_char(b, false)).collect()),
        "windows-1252" | "win-1252" | "cp1252" => {
            Some(bytes.iter().map(|&b| byte_to_char(b, true)).collect())
        }
        "us-ascii" | "ascii" => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

/// Length of the text a no-JS renderer can actually show: script/style/template
/// payloads and comments are dropped, then tags are stripped and whitespace
/// collapsed. Used to detect pages whose content only exists after JS runs.
pub fn visible_text_len(html: &str) -> usize {
    let without_comments = strip_comments(html);
    let without_scripts = strip_element_bodies(&without_comments, &["script", "style", "template", "noscript"]);
    let without_tags = strip_tags(&without_scripts);
    without_tags.split_whitespace().map(|w| w.chars().count()).sum()
}

fn strip_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find("-->")
            .map(|r| start + r + 3)
            .unwrap_or(rest.len());
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn strip_element_bodies(html: &str, tags: &[&str]) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while pos < html.len() {
        let mut nearest: Option<(usize, &str)> = None;
        for tag in tags {
            let open = format!("<{}", tag);
            if let Some(rel) = lower[pos..].find(&open) {
                let abs = pos + rel;
                let followed_by_boundary = lower[abs + open.len()..]
                    .chars()
                    .next()
                    .map_or(true, |c| c == '>' || c.is_whitespace() || c == '/');
                if followed_by_boundary && nearest.map_or(true, |(n, _)| abs < n) {
                    nearest = Some((abs, *tag));
                }
            }
        }
        let Some((start, tag)) = nearest else {
            out.push_str(&html[pos..]);
            break;
        };
        out.push_str(&html[pos..start]);
        let open_end = lower[start..].find('>').map(|r| start + r + 1).unwrap_or(html.len());
        let close = format!("</{}>", tag);
        let resume = lower[open_end..]
            .find(&close)
            .map(|r| open_end + r + close.len())
            .unwrap_or(html.len());
        pos = resume.min(html.len());
    }
    out
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Notice shown instead of a JS-only page, whose static HTML has no content.
fn spa_notice_html(url: &str, title: &str) -> String {
    let host = host_of(url);
    let safe_title = title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        "<html><head><title>{safe_title}</title></head><body style='background-color: #202124; color: #e8eaed; font-family: sans-serif; margin: 0;'><div style='max-width: 560px; margin: 64px 0 0 64px;'><h1 style='font-size: 22px; color: #e8eaed; margin: 0 0 16px 0;'>{host} had nothing to show after its scripts ran</h1><p style='font-size: 14px; color: #9aa0a6; margin: 0 0 12px 0;'>Aether ran this page's JavaScript and rendered what came back. What is left is an empty shell: the page fills it with data its scripts request, and the engine here has no network of its own, so only placeholders would be visible.</p><p style='font-size: 13px; color: #9aa0a6; margin: 0;'>Open the original page in a JavaScript-capable browser: <a href='{url}' style='color: #8ab4f8;'>{url}</a></p></div></body></html>"
    )
}

/// A site that refuses a scriptless visitor answers with a challenge page
/// instead of its content: a 403, a `cf-mitigated: challenge` header and a
/// body holding only "Just a moment...". That body is long enough to look like
/// a real page to the SPA detector and short enough to paint as a blank grey
/// sheet, so the reason has to be read out of the response and named.
pub fn challenge_page_reason(headers: &[(String, String)], html: &str) -> Option<String> {
    let mitigated = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cf-mitigated") && v.to_ascii_lowercase().contains("challenge")
    });
    let lower = html.to_ascii_lowercase();
    let served_a_challenge = mitigated
        || lower.contains("just a moment")
        || lower.contains("enable javascript and cookies to continue")
        || lower.contains("checking your browser before connecting")
        || lower.contains("__cf_chl_opt");
    if !served_a_challenge {
        return None;
    }
    // An article quoting the challenge's caption is still an article. Only a
    // response that carries no readable content of its own is a wall.
    if visible_text_len(html) > 600 {
        return None;
    }
    let who = if mitigated || lower.contains("cloudflare") {
        "Cloudflare's browser check"
    } else {
        "the site's bot check"
    };
    Some(format!(
        "{who} answered this request with a challenge page instead of the article."
    ))
}

/// The explanation shown in place of a challenge page. It reports what the
/// server did, not what we think the page contains, and links the original
/// address so a JavaScript-capable browser can settle the check.
pub fn blocked_by_site_html(url: &str, host: &str, status: u16, reason: &str) -> String {
    let safe_host = escape_html_text(host);
    let safe_reason = escape_html_text(reason);
    format!(
        "<html><head><title>{safe_host} blocked this request</title></head><body style='background-color: #202124; color: #e8eaed; font-family: sans-serif; margin: 0;'><div style='max-width: 560px; margin: 64px 0 0 64px;'><h1 style='font-size: 22px; color: #e8eaed; margin: 0 0 16px 0;'>{safe_host} sent HTTP {status} and a challenge, not a page</h1><p style='font-size: 14px; color: #9aa0a6; margin: 0 0 12px 0;'>{safe_reason} Aether asks for pages with plain HTTP and no JavaScript engine, so it cannot run that check and would only paint the challenge's few words.</p><p style='font-size: 13px; color: #9aa0a6; margin: 0 0 12px 0;'>Nothing about this site was invented or fetched from elsewhere: the page below is empty because the server withheld it.</p><p style='font-size: 13px; color: #9aa0a6; margin: 0;'>Open the original page in a JavaScript-capable browser: <a href='{url}' style='color: #8ab4f8;'>{url}</a></p></div></body></html>"
    )
}

/// Sites that build themselves in JavaScript still ship their real content as
/// a JSON blob in the first response. Reading that blob shows true page data;
/// nothing here is invented.
pub fn embedded_json_content_html(url: &str, html: &str) -> Option<String> {
    if !url.contains("youtube.com") {
        return None;
    }
    let (page_title, content) = if url.contains("/watch") {
        watch_page_content(html)?
    } else {
        feed_page_content(url, html)?
    };
    let banner = format!(
        "<div style=\"background:#e8f0fe;color:#11274f;padding:10px 16px;font-size:13px\">Real page data embedded by YouTube in its first response. The player needs JavaScript, so to watch: <a href=\"{url}\">{url}</a></div>"
    );
    Some(format!(
        "<html><head><title>{}</title></head><body>{banner}{}</body></html>",
        escape_html_text(&page_title),
        content
    ))
}

/// The JSON object that starts just after an assignment such as
/// `var ytInitialData =`. Braces inside strings are ignored.
fn extract_json_object_after(html: &str, marker: &str) -> Option<serde_json::Value> {
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    let open = rest.find('{')?;
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in bytes[open..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let slice = &rest[open..open + offset + 1];
                    return serde_json::from_str(slice).ok();
                }
            }
            _ => {}
        }
    }
    None
}

fn json_str(value: &serde_json::Value, path: &str) -> String {
    value
        .get(path)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

fn runs_text(value: &serde_json::Value) -> String {
    value
        .get("runs")
        .and_then(|runs| runs.get(0))
        .and_then(|run| run.get("text"))
        .and_then(|text| text.as_str())
        .unwrap_or_default()
        .to_string()
}

fn watch_page_content(html: &str) -> Option<(String, String)> {
    let player = extract_json_object_after(html, "var ytInitialPlayerResponse")?;
    let details = player.get("videoDetails")?;
    let title = json_str(details, "title");
    if title.trim().is_empty() {
        return None;
    }
    let author = json_str(details, "author");
    let views = json_str(details, "viewCount");
    let channel = json_str(details, "channelId");
    let seconds: u64 = json_str(details, "lengthSeconds").parse().unwrap_or(0);
    let description = json_str(details, "shortDescription");
    let author_link = if channel.is_empty() {
        escape_html_text(&author)
    } else {
        format!(
            "<a href=\"https://www.youtube.com/channel/{channel}\">{}</a>",
            escape_html_text(&author)
        )
    };
    let body = description
        .lines()
        .map(escape_html_text)
        .collect::<Vec<String>>()
        .join("<br>");
    let content = format!(
        "<div style=\"max-width:760px;margin:24px auto;font-family:sans-serif\"><h1>{}</h1><p>{} · {} views · {} min</p><div>{}</div></div>",
        escape_html_text(&title),
        author_link,
        views,
        seconds / 60,
        body
    );
    Some((title, content))
}

fn feed_page_content(url: &str, html: &str) -> Option<(String, String)> {
    let data = extract_json_object_after(html, "var ytInitialData")?;
    let mut entries: Vec<(String, String, String)> = Vec::new();
    collect_video_renderers(&data, 0, &mut entries);
    if entries.is_empty() {
        return None;
    }
    let heading = match extract_query_param(url, "search_query") {
        Some(q) if !q.trim().is_empty() => format!("{q} - YouTube search results"),
        _ => "YouTube".to_string(),
    };
    let items = entries
        .iter()
        .map(|(video_id, title, meta)| {
            format!(
                "<li style=\"margin:0 0 14px 0\"><a href=\"https://www.youtube.com/watch?v={video_id}\">{}</a><div style=\"font-size:13px;color:#606060\">{}</div></li>",
                escape_html_text(title),
                escape_html_text(meta)
            )
        })
        .collect::<Vec<String>>()
        .join("");
    Some((
        heading.clone(),
        format!(
            "<div style=\"max-width:760px;margin:24px auto;font-family:sans-serif\"><h1>{}</h1><ul>{items}</ul></div>",
            escape_html_text(&heading)
        ),
    ))
}

fn collect_video_renderers(
    value: &serde_json::Value,
    depth: u32,
    out: &mut Vec<(String, String, String)>,
) {
    if depth > 40 || out.len() >= 30 {
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            if let Some(video) = map.get("videoRenderer") {
                let title = runs_text(video.get("title").unwrap_or(&serde_json::Value::Null));
                let video_id = json_str(video, "videoId");
                if !title.trim().is_empty() && !video_id.is_empty() {
                    let owner = runs_text(
                        video
                            .get("ownerText")
                            .unwrap_or(&serde_json::Value::Null),
                    );
                    let published = json_str(
                        video
                            .get("publishedTimeText")
                            .unwrap_or(&serde_json::Value::Null),
                        "simpleText",
                    );
                    out.push((video_id, title, format!("{owner} {published}").trim().to_string()));
                }
            }
            for child in map.values() {
                collect_video_renderers(child, depth + 1, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_video_renderers(item, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn extract_css_imports(css: &str) -> Vec<String> {
    let mut imports = Vec::new();
    let mut search_pos = 0;
    let lower = css.to_ascii_lowercase();
    while let Some(idx) = lower[search_pos..].find("@import") {
        let start = search_pos + idx + 7;
        let end = match css[start..].find(';') {
            Some(i) => start + i,
            None => break,
        };
        let slice = css[start..end].trim();
        let url = if slice.starts_with("url(") && slice.ends_with(')') {
            let inner = slice[4..slice.len() - 1].trim();
            inner.trim_matches('"').trim_matches('\'').to_string()
        } else {
            slice.trim_matches('"').trim_matches('\'').to_string()
        };
        if !url.is_empty() {
            imports.push(url);
        }
        search_pos = end + 1;
    }
    imports
}

fn extract_stylesheet_urls(html: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut search_pos = 0;
    while let Some(link_idx) = lower[search_pos..].find("<link") {
        let abs_start = search_pos + link_idx;
        let end_idx = match lower[abs_start..].find('>') {
            Some(i) => abs_start + i,
            None => break,
        };
        let tag_slice = &html[abs_start..=end_idx];

        let mut tag_for_parser = tag_slice.to_string();
        if !tag_for_parser.ends_with("/>") && tag_for_parser.ends_with('>') {
            tag_for_parser.insert(tag_for_parser.len() - 1, '/');
        }
        let parsed = crate::html_parser::HtmlParser::parse(&tag_for_parser);
        if let Some(link_node) = parsed.children.first() {
            let rel = link_node.get_attribute("rel").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let as_attr = link_node.get_attribute("as").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let media = link_node.get_attribute("media").map(|s| s.to_ascii_lowercase()).unwrap_or_default();

            // Ignore print-only stylesheets
            let is_print_only = media.contains("print") && !media.contains("screen") && !media.contains("all");
            let is_stylesheet = rel.split_whitespace().any(|r| r == "stylesheet")
                || (rel.split_whitespace().any(|r| r == "preload") && as_attr == "style");

            if is_stylesheet && !is_print_only {
                if let Some(href_val) = link_node.get_attribute("href") {
                    if !href_val.is_empty() {
                        let decoded = crate::html_parser::HtmlParser::decode_string_entities(href_val);
                        urls.push(decoded);
                    }
                }
            }
        }
        search_pos = end_idx + 1;
    }
    urls
}

fn extract_title_or(html: &str, default_title: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if let Some(start) = lower.find("<title>") {
        if let Some(end) = lower[start..].find("</title>") {
            let title_content = &html[start + 7..start + end];
            let cleaned: String = title_content
                .chars()
                .filter(|c| {
                    !c.is_control()
                        && !matches!(
                            *c,
                            '\u{200B}'
                                | '\u{200C}'
                                | '\u{200D}'
                                | '\u{200E}'
                                | '\u{200F}'
                                | '\u{202A}'..='\u{202E}'
                                | '\u{2060}'..='\u{206F}'
                                | '\u{FEFF}'
                                | '\u{00AD}'
                        )
                })
                .collect();
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    default_title.to_string()
}

fn extract_query_param(url_str: &str, param: &str) -> Option<String> {
    if let Ok(parsed) = Url::parse(url_str) {
        for (k, v) in parsed.query_pairs() {
            if k == param {
                return Some(v.into_owned());
            }
        }
    }
    None
}

/// A search results page, whichever engine produced it.
pub fn is_search_results_url(url_str: &str) -> bool {
    const RESULTS_PATHS: [&str; 8] = [
        "google.com/search",
        "bing.com/search",
        "duckduckgo.com/html",
        "duckduckgo.com/lite",
        "search.yahoo.com/search",
        "ecosia.org/search",
        "mojeek.com/search",
        "brave.com/search",
    ];
    let lower = url_str.to_ascii_lowercase();
    RESULTS_PATHS.iter().any(|path| lower.contains(path))
}

/// The address the user actually searched Google on, as opposed to a page that
/// merely mentions Google. A `sorry` interstitial keeps `google.com` in the
/// address but changes the path, so it is not treated as the search itself.
pub fn is_google_serp_url(url_str: &str) -> bool {
    let lower = url_str.to_ascii_lowercase();
    let Some(host) = lower.split("://").nth(1).and_then(|rest| rest.split('/').next()) else {
        return false;
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    let has_query = lower.contains("?q=") || lower.contains("&q=");
    // `google` plus at most two short labels: google.com, google.fr,
    // google.com.vn, google.co.uk, and not google.com.evil.net.
    let labels: Vec<&str> = host.split('.').collect();
    let google_host = labels.len() <= 3
        && labels.first() == Some(&"google")
        && labels[1..].iter().all(|label| (2..=3).contains(&label.len()));
    google_host && has_query && lower.contains("/search")
}

/// Links that point at the indexed web instead of at the engine itself. A
/// response with none of these carries no results, whatever its status code.
pub fn organic_result_links(html: &str) -> usize {
    const ENGINE_HOSTS: [&str; 9] = [
        "google.com",
        "googleusercontent.com",
        "gstatic.com",
        "bing.com",
        "duckduckgo.com",
        "yahoo.com",
        "ecosia.org",
        "mojeek.com",
        "brave.com",
    ];
    let mut count = 0usize;
    let mut rest = html;
    while let Some(start) = rest.find("href=\"http") {
        let after = &rest[start + 6..];
        let Some(end) = after.find('"') else { break };
        let href = &after[..end];
        if !ENGINE_HOSTS.iter().any(|host| href.contains(host)) {
            count += 1;
        }
        rest = &after[end..];
    }
    count
}

const MIN_ORGANIC_RESULTS: usize = 3;

/// Search engines reject an address that claims to be Chrome but arrives with
/// a Rust TLS fingerprint, and accept one that says what it is. Being truthful
/// is also what these plain-HTML endpoints are built for.
fn plain_reader_client() -> reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .user_agent("Aether/1.0 (scriptless HTML reader)")
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .expect("client with only defaults builds")
        })
        .clone()
}

/// The browser-shaped client, kept separate so a search can be re-asked with
/// both identities instead of inheriting whichever one the first request used.
fn serp_browser_client() -> reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            chromium_client_builder()
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .expect("client with only defaults builds")
        })
        .clone()
}

/// Google's answer to one address is not stable: the same query returns a page
/// that needs JavaScript, or a 429, and then a full results page moments later.
/// Re-asking Google in the plain-HTML dialects it still serves is what keeps a
/// Google search Google's own answer rather than another engine's.
///
/// Four requests is the ceiling on purpose. Past that the retries are what keep
/// the address on the throttled list, and the search gets worse, not better.
///
/// The same logic sets the cooldown: when a search exhausts the retries, the
/// address is demonstrably on the list, so the next searches ask Google nothing
/// at all. Hammering a refusal is how a temporary block becomes a permanent one.
fn google_answers_again(url_str: &str) -> Option<String> {
    if !url_str.to_ascii_lowercase().contains("google.com/search") {
        return None;
    }
    if google_is_refusing_us() {
        return None;
    }
    let sep = if url_str.contains('?') { '&' } else { '?' };
    let attempts = [
        url_str.to_string(),
        format!("{url_str}{sep}gbv=1&num=20"),
    ];
    let reader = plain_reader_client();
    let browser = serp_browser_client();
    for (index, target) in attempts.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        for client in [&browser, &reader] {
            let Ok(response) = client
                .get(target)
                .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
                .header("Accept-Language", "en-US,en;q=0.9")
                .send()
            else {
                continue;
            };
            let Ok(text) = response.text() else { continue };
            if organic_result_links(&text) >= MIN_ORGANIC_RESULTS {
                GOOGLE_REFUSED_UNTIL_MS.store(0, std::sync::atomic::Ordering::Relaxed);
                return Some(text);
            }
        }
    }
    GOOGLE_REFUSED_UNTIL_MS.store(
        now_ms() + GOOGLE_REFUSION_COOLDOWN_MS,
        std::sync::atomic::Ordering::Relaxed,
    );
    None
}

const GOOGLE_REFUSION_COOLDOWN_MS: i64 = 4 * 60 * 1000;

static GOOGLE_REFUSED_UNTIL_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn google_is_refusing_us() -> bool {
    now_ms() < GOOGLE_REFUSED_UNTIL_MS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Keeps the engine's own answer when it contains results; otherwise replays
/// the query against plain-HTML engines and returns their live page.
/// Credentials for Google's official search API. Environment first (a shell can
/// export them), then `~/.config/aether/google.json` with
/// `{"api_key": "...", "search_engine_id": "..."}`, because a window manager
/// launch does not carry a shell environment.
fn google_search_api_config() -> Option<(String, String)> {
    let from_env = || {
        let key = std::env::var("AETHER_GOOGLE_API_KEY").ok().filter(|k| !k.is_empty())?;
        let engine = std::env::var("AETHER_GOOGLE_CSE_ID").ok().filter(|e| !e.is_empty())?;
        Some((key, engine))
    };
    if let Some(config) = from_env() {
        return Some(config);
    }
    let text = std::fs::read_to_string(google_config_path()?).ok()?;
    parse_google_config(&text)
}

/// Shape of `~/.config/aether/google.json`.
pub fn parse_google_config(text: &str) -> Option<(String, String)> {
    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let key = value.get("api_key").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?.to_string();
    let engine = value
        .get("search_engine_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    Some((key, engine))
}

/// Where the credentials live, or None on a machine with no home directory.
pub fn google_config_path() -> Option<String> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    Some(format!("{home}/.config/aether/google.json"))
}

/// What the settings panel accepts: two non-empty values made of characters
/// Google's own keys use, so a paste that picked up a quote or a newline is
/// refused instead of written into the config file.
pub fn validate_google_config(api_key: &str, engine_id: &str) -> Result<(String, String), String> {
    let key = api_key.trim();
    let engine = engine_id.trim();
    if key.is_empty() || engine.is_empty() {
        return Err("Both the API key and the search engine ID are required.".to_string());
    }
    // Characters that could break out of the JSON string or the header it ends
    // up in; a real Google key is alphanumerics plus a few marks.
    let safe = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c));
    if !safe(key) || !safe(engine) {
        return Err("The key and ID contain characters Google does not use.".to_string());
    }
    Ok((key.to_string(), engine.to_string()))
}

/// Persist the credentials the settings panel collects. The file holds a secret,
/// so it is created private and written whole, never appended to an old key.
pub fn save_google_config(api_key: &str, engine_id: &str) -> Result<String, String> {
    let (key, engine) = validate_google_config(api_key, engine_id)?;
    let path = google_config_path().ok_or("No home directory to store the key in.")?;
    let dir = std::path::Path::new(&path)
        .parent()
        .ok_or("Config path has no directory.")?
        .to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {dir:?}: {e}"))?;
    let json = format!(
        "{{\n  \"api_key\": \"{key}\",\n  \"search_engine_id\": \"{engine}\"\n}}\n"
    );
    std::fs::write(&path, json).map_err(|e| format!("Could not write {path}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Forget the credentials, so a search goes back to Google's free surfaces.
pub fn clear_google_config() -> Result<(), String> {
    let Some(path) = google_config_path() else { return Ok(()) };
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove {path}: {e}")),
    }
}

/// The credentials already on disk, for a panel that must not echo a secret it
/// did not type in. Returns only whether each field is set.
pub fn google_config_saved() -> (bool, bool) {
    let text = google_config_path().and_then(|p| std::fs::read_to_string(p).ok());
    match text.as_deref().and_then(parse_google_config) {
        Some((key, engine)) => (!key.is_empty(), !engine.is_empty()),
        None => (false, false),
    }
}

/// Google's own autocomplete answers a scriptless client without a bot check,
/// so its related searches join the news items as Google's contribution to a
/// page whose web results had to be borrowed from another engine.
pub fn google_related_searches(query: &str) -> Vec<String> {
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    let url = format!("https://suggestqueries.google.com/complete/search?client=firefox&q={encoded}");
    let Ok(response) = plain_reader_client().get(&url).send() else {
        return Vec::new();
    };
    if !response.status().is_success() {
        return Vec::new();
    }
    let Ok(text) = response.text() else {
        return Vec::new();
    };
    related_search_terms(&text)
}

/// The terms Google suggests for a query, without the query itself.
pub fn related_search_terms(payload: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return Vec::new();
    };
    let Some(list) = value.get(1).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let asked = value
        .get(0)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    list.iter()
        .filter_map(|item| item.as_str())
        .map(str::trim)
        .filter(|term| !term.is_empty() && term.to_ascii_lowercase() != asked)
        .take(8)
        .map(String::from)
        .collect()
}

/// Related searches as Google renders them: words that lead back to Google.
pub fn related_searches_html(terms: &[String]) -> String {
    if terms.is_empty() {
        return String::new();
    }
    let items = terms
        .iter()
        .map(|term| {
            let encoded = url::form_urlencoded::byte_serialize(term.as_bytes()).collect::<String>();
            format!(
                "<a href=\"https://www.google.com/search?q={encoded}\" style=\"display:inline-block;margin:2px 8px 2px 0;padding:4px 10px;font-size:13px\">{}</a>",
                escape_html_text(term)
            )
        })
        .collect::<Vec<_>>()
        .join("");
    format!(
        "<div style=\"max-width:660px;padding:12px 16px 4px 16px\">\
         <div style=\"font-size:14px;color:#202124;margin-bottom:6px\">Google\u{2019}s related searches</div>\
         {items}</div>"
    )
}

/// Google's news index for the same words, from Google News RSS. This is Google's
/// own answer and it answers a scriptless client without a bot check, so it is
/// worth showing when the web SERP refuses to.
fn google_news_results(query: &str) -> Option<(String, String)> {
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    let feed = format!(
        "https://news.google.com/rss/search?q={encoded}&hl=en-US&gl=US&ceid=US:en"
    );
    let response = plain_reader_client().get(&feed).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let xml = response.text().ok()?;
    let items = rss_items(&xml, 12);
    if items.is_empty() {
        return None;
    }
    let block = items
        .iter()
        .map(|item| {
            format!(
                "<div style=\"margin:0 0 22px 0\"><a href=\"{link}\" style=\"font-size:18px;color:#1a0dab\">{title}</a>\
                 <div style=\"font-size:12px;color:#70757a\">{source} &middot; {date}</div></div>",
                link = escape_html_text(&item.link),
                title = escape_html_text(&item.title),
                source = escape_html_text(&item.source),
                date = escape_html_text(&item.date),
            )
        })
        .collect::<String>();
    Some((format!("https://news.google.com/search?q={encoded}"), block))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RssItem {
    pub title: String,
    pub link: String,
    pub source: String,
    pub date: String,
}

/// `<item>` entries of an RSS feed, in feed order.
pub fn rss_items(xml: &str, limit: usize) -> Vec<RssItem> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<item>") {
        let after = &rest[start + 6..];
        let Some(end) = after.find("</item>") else { break };
        let item = &after[..end];
        let field = |tag: &str| -> Option<String> {
            // Google News writes `<source url="https://…">Name</source>`, so the
            // tag name alone is not enough to find the value.
            let open = format!("<{tag}");
            let start = item.find(&open)?;
            let after_name = &item[start + open.len()..];
            if !after_name.starts_with('>') && !after_name.starts_with(' ') {
                return None;
            }
            let gt = after_name.find('>')?;
            let value_from = start + open.len() + gt + 1;
            let value_to = value_from + item[value_from..].find(&format!("</{tag}>"))?;
            Some(xml_text(&item[value_from..value_to]).trim().to_string())
        };
        let (Some(title), Some(link)) = (field("title"), field("link")) else {
            rest = &after[end..];
            continue;
        };
        out.push(RssItem {
            title,
            link,
            source: field("source").unwrap_or_default(),
            date: field("pubDate").unwrap_or_default(),
        });
        rest = &after[end..];
        if out.len() == limit {
            break;
        }
    }
    out
}

/// The block Google News produces, wrapped as a page of its own for the case
/// where no other engine answers either.
fn google_news_page(query: &str, block: &str) -> String {
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    format!(
        "<html><head><title>{q} - Google News</title></head><body>\
         <div style=\"padding:14px 16px;border-bottom:1px solid #dadce0;font-size:14px;color:#5f6368\">\
         Google\u{2019}s web results for \u{201c}{q}\u{201d} sit behind a bot check from this network, so this is \
         Google\u{2019}s own news index &mdash; <a href=\"https://www.google.com/search?q={encoded}\">open the web search</a>.\
         </div>\
         <div style=\"max-width:660px;margin:24px auto 0 0;padding:0 16px\">{block}</div>\
         </body></html>",
        q = escape_html_text(query),
        encoded = encoded,
        block = block,
    )
}

/// Google's own answer when its web SERP will not speak to a client that
/// cannot run JavaScript: the news index and the related searches Google
/// suggests, plus a link to the page Google does serve to browsers. Nothing
/// here comes from another engine's index, which is the point.
/// Google's scriptless answer is a page whose only content is a refresh
/// directive pointing at `/httpservice/retry/enablejs`, and that target page
/// holds no script and no results either: it is Google's own instruction to
/// turn JavaScript on. Saying so is the truest description of what happened,
/// and it rules out the one route that looked promising.
pub fn js_gate_reason(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("/httpservice/retry/enablejs") && !lower.contains("emsg=sg_rel") {
        return None;
    }
    Some(
        "Google's server returned a page whose only instruction is a refresh to /httpservice/retry/enablejs, \
         and that address answers with a notice telling the visitor to enable JavaScript. It carries no \
         results and no script that could fetch them, so Google's web index was never reached over this \
         connection."
            .to_string(),
    )
}

fn google_only_page(query: &str, news_block: Option<&str>, refusal: Option<&str>) -> String {
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    let related = related_searches_html(&google_related_searches(query));
    let inner = match news_block {
        Some(block) => format!("{block}{related}"),
        None => related,
    };
    // When credentials are on file Google was asked directly, so its refusal
    // is the most useful sentence on the page; otherwise the reason comes from
    // the shape of the answer Google actually sent.
    let refusal_line = match refusal {
        Some(reason) => format!(
            "<div style=\"padding:10px 16px;font-size:13px;color:#b3261e\">What Google sent instead of web results: {reason}</div>",
            reason = escape_html_text(reason),
        ),
        None => String::new(),
    };
    let found = if news_block.is_some() {
        "Google\u{2019}s news index and "
    } else {
        ""
    };
    format!(
        "<html><head><title>{q} - Google Search</title></head><body>\
         <div style=\"padding:14px 16px;border-bottom:1px solid #dadce0;font-size:14px;color:#5f6368\">\
         Google builds its web results for \u{201c}{q}\u{201d} in JavaScript, which Aether does not run yet, so the page it \
         sent back has no links in it. Below is {found}Google\u{2019}s own suggestions for those words \u{2014} nothing \
         borrowed from another engine. <a href=\"https://www.google.com/search?q={encoded}\">Open Google\u{2019}s results</a>.\
         </div>\
         {refusal_line}<div style=\"max-width:660px;margin:24px auto 0 0;padding:0 16px\">{inner}</div>\
         {hint}\
         </body></html>",
        q = escape_html_text(query),
        encoded = encoded,
        found = found,
        inner = inner,
        refusal_line = refusal_line,
        hint = if google_search_api_config().is_none() { GOOGLE_API_HINT } else { "" },
    )
}

/// CDATA sections and the five XML entities appear inside RSS text fields.
fn xml_text(raw: &str) -> String {
    let body = if raw.starts_with("<![CDATA[") && raw.ends_with("]]>") {
        &raw[9..raw.len() - 3]
    } else {
        raw
    };
    body.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Google's organic results, asked for through Google's own documented API.
/// The `/search` page answers a scriptless client with a bot check, but the
/// Custom Search JSON API answers a plain HTTPS GET with the same results and
/// is the supported way to ask. It needs credentials the user creates at
/// https://console.cloud.google.com (100 queries a day are free); with no
/// environment set, this returns None and the plain-HTML engines take over.
/// What Google said about the credentials on file. A key that is wrong and a
/// key that is right but not enabled for this API look the same from outside,
/// and the user can only fix the one they can name.
pub enum GoogleApiCall {
    Results(String),
    Refused(String),
    NoCredentials,
}

/// Google's own answer to the question, in Google's own words plus the step
/// that usually fixes it. Returns None for a response that carries no error.
pub fn explain_google_api_error(json: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let error = value.get("error")?;
    let message = error
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("Google refused this request.")
        .to_string();
    let reason = error
        .get("details")
        .and_then(|d| d.as_array())
        .and_then(|list| {
            list.iter().find_map(|entry| {
                entry
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .map(|r| r.to_string())
            })
        })
        .unwrap_or_default();
    let status = error.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let fix = if reason == "API_KEY_INVALID" || message.contains("API key not valid") {
        "Check the key in the panel: it starts with AIza and is copied whole."
    } else if message.contains("unregistered callers") {
        // Google's words for a request that arrived with no key at all, which
        // is what a half-filled settings panel sends.
        "No API key reached Google with this request, so the engine ID was not checked either."
    } else if reason.contains("PERMISSION_DENIED")
        || status == "PERMISSION_DENIED"
        || message.contains("don't have permission")
    {
        "Enable the Custom Search JSON API for the project the key belongs to."
    } else if reason == "RESOURCE_EXHAUSTED" || message.to_ascii_lowercase().contains("quota") {
        "The free 100 queries a day are used up; the limit resets at midnight Pacific."
    } else if message.contains("search engine") || message.contains("cx") {
        "The engine ID is wrong or the engine is not published: it looks like a:0123456789:abcd."
    } else {
        "Google answered this request itself; the message above is verbatim from it."
    };
    Some(format!("{message} \u{2014} {fix}"))
}

fn google_custom_search(query: &str) -> GoogleApiCall {
    let Some((key, engine)) = google_search_api_config() else {
        return GoogleApiCall::NoCredentials;
    };
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    let api = format!(
        "https://www.googleapis.com/customsearch/v1?key={}&cx={}&q={}&num=10",
        key, engine, encoded
    );
    let Ok(response) = plain_reader_client().get(&api).send() else {
        return GoogleApiCall::Refused(
            "Could not reach googleapis.com from this network.".to_string(),
        );
    };
    let status = response.status();
    let Ok(text) = response.text() else {
        return GoogleApiCall::Refused("Google returned a body that could not be read.".to_string());
    };
    if !status.is_success() {
        let explained = explain_google_api_error(&text).unwrap_or_else(|| format!(
            "Google answered {status} for the API request."
        ));
        return GoogleApiCall::Refused(explained);
    }
    let value = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(v) => v,
        Err(_) => return GoogleApiCall::Refused("Google answered with something that is not JSON.".to_string()),
    };
    let Some(items) = value.get("items").and_then(|v| v.as_array()) else {
        let explained = explain_google_api_error(&text).unwrap_or_else(|| {
            "Google accepted the request but had no results for these words.".to_string()
        });
        return GoogleApiCall::Refused(explained);
    };
    match google_results_html(query, items) {
        Some(html) => GoogleApiCall::Results(html),
        None => GoogleApiCall::Refused(
            "Google's results carried no links, so nothing was painted from them.".to_string(),
        ),
    }
}

/// The `items` array of a Custom Search response, painted as results.
pub fn google_results_html(query: &str, items: &[serde_json::Value]) -> Option<String> {
    let results = items
        .iter()
        .take(10)
        .filter_map(|item| {
            let link = item.get("link").and_then(|v| v.as_str()).unwrap_or("");
            if link.is_empty() {
                return None;
            }
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(link);
            let snippet = item.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            let host = item.get("displayLink").and_then(|v| v.as_str()).unwrap_or(link);
            Some(format!(
                "<div style=\"margin:0 0 26px 0\"><div style=\"font-size:13px;color:#202124\">{host}</div>\
                 <a href=\"{link}\" style=\"font-size:20px;color:#1a0dab\">{title}</a>\
                 <div style=\"font-size:14px;color:#4d5156\">{snippet}</div></div>",
                host = escape_html_text(host),
                link = escape_html_text(link),
                title = escape_html_text(title),
                snippet = escape_html_text(snippet),
            ))
        })
        .collect::<String>();
    if results.is_empty() {
        return None;
    }
    Some(format!(
        "<html><head><title>{q} - Google Search</title></head><body>\
         <div style=\"padding:14px 16px;border-bottom:1px solid #dadce0;font-size:14px;color:#5f6368\">\
         Google results for \u{201c}{q}\u{201d}, served by Google\u{2019}s Custom Search JSON API.</div>\
         <div style=\"max-width:660px;margin:24px auto 0 0;padding:0 16px\">{results}</div>\
         </body></html>",
        q = escape_html_text(query),
        results = results,
    ))
}

/// Where the user can turn this into Google's own web results. Stated on every
/// page that had to borrow another engine, because the alternative is a guess.
pub const GOOGLE_API_HINT: &str = "<div style=\"padding:8px 16px 12px 16px;font-size:12px;color:#5f6368\">Want Google\u{2019}s own web results here? Open the menu \u{22ee} and choose \u{201c}Google web results\u{2026}\u{201d}, then paste an API key and a search engine id \u{2014} Google\u{2019}s Custom Search JSON API is free for 100 queries a day, and the panel saves them to <code>~/.config/aether/google.json</code> for you.</div>";

fn live_search_body(requested: &str, url_str: &str, body: String) -> (String, String) {
    if organic_result_links(&body) >= MIN_ORGANIC_RESULTS {
        return (url_str.to_string(), body);
    }
    if let Some(google) = google_answers_again(requested) {
        return (requested.to_string(), google);
    }
    // The address Google redirected to is a bot check whose own `q` is a
    // session token, so the words to search come from what was typed.
    let Some(query) = extract_query_param(requested, "q")
        .or_else(|| extract_query_param(url_str, "q"))
    else {
        return (url_str.to_string(), body);
    };
    let encoded = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
    let google_address = format!("https://www.google.com/search?q={encoded}");
    let api_refusal = match google_custom_search(&query) {
        GoogleApiCall::Results(html) => return (google_address, html),
        GoogleApiCall::Refused(reason) => Some(reason),
        GoogleApiCall::NoCredentials => None,
    };
    let reason = api_refusal.or_else(|| js_gate_reason(&body));
    // Google's news index answers a scriptless client even when the web SERP
    // refuses to, so Google's own items are collected before any third engine
    // is asked and are shown on top of whatever that engine returns.
    let news = google_news_results(&query);
    // A Google address is answered by Google or not at all. Another engine's
    // index is a good answer to the words, but it is not Google's answer, and
    // showing it under a google.com address is what the user ruled out.
    if is_google_serp_url(requested) || is_google_serp_url(url_str) {
        return (
            google_address,
            google_only_page(
                &query,
                news.as_ref().map(|(_, block)| block.as_str()),
                reason.as_deref(),
            ),
        );
    }
    let fallbacks = [
        // Brave still serves a full static results page to a scriptless client;
        // DuckDuckGo's html/ and lite/ endpoints are built for the same job but
        // challenge repeated addresses more eagerly.
        ("Brave", format!("https://search.brave.com/search?q={encoded}&source=web")),
        ("DuckDuckGo", format!("https://html.duckduckgo.com/html/?q={encoded}")),
        ("DuckDuckGo Lite", format!("https://lite.duckduckgo.com/lite/?q={encoded}")),
        ("Bing", format!("https://www.bing.com/search?q={encoded}&count=20")),
        ("Mojeek", format!("https://www.mojeek.com/search?q={encoded}")),
        ("Ecosia", format!("https://www.ecosia.org/search?q={encoded}")),
    ];
    // Whichever engine answered last time is tried first now, so an ordinary
    // search costs two requests instead of six. Fewer requests is the difference
    // between being treated as a browser and being throttled as a scraper.
    let start = LAST_ANSWERING_ENGINE
        .load(std::sync::atomic::Ordering::Relaxed)
        .min(fallbacks.len() - 1);
    let reader = plain_reader_client();
    for step in 0..fallbacks.len() {
        let index = (start + step) % fallbacks.len();
        let (engine, fallback_url) = (&fallbacks[index].0, &fallbacks[index].1);
        if engine_is_resting(fallback_url) {
            continue;
        }
        let Ok(response) = reader
            .get(fallback_url)
            .header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
        else {
            continue;
        };
        // A 429 from an engine is that engine's own bot check. Its footer links
        // pass the organic-link count, which is how a blocked page used to end up
        // painted as if it were the results.
        if !response.status().is_success() {
            rest_engine(fallback_url);
            continue;
        }
        let Ok(text) = response.text() else { continue };
        if organic_result_links(&text) >= MIN_ORGANIC_RESULTS {
            clear_rest(fallback_url);
            LAST_ANSWERING_ENGINE.store(index, std::sync::atomic::Ordering::Relaxed);
            let mut notice = search_source_notice(&query, engine, fallback_url);
            if google_search_api_config().is_none() {
                notice.push_str(GOOGLE_API_HINT);
            }
            if let Some((_, block)) = &news {
                notice.push_str(&format!(
                    "<div style=\"padding:12px 16px 0 16px;font-size:13px;color:#5f6368\">Also Google\u{2019}s own answer \u{2014} news results for \u{201c}{}\u{201d}:</div>\
                     <div style=\"max-width:660px;padding:8px 16px 0 16px\">{block}</div>",
                    escape_html_text(&query)
                ));
            }
            notice.push_str(&related_searches_html(&google_related_searches(&query)));
            return (fallback_url.clone(), inject_after_opening_body(&text, &notice));
        }
    }
    if let Some((_, block)) = news {
        let block = format!("{block}{}", related_searches_html(&google_related_searches(&query)));
        let mut page = google_news_page(&query, &block);
        if google_search_api_config().is_none() {
            page = page.replace("</body>", &format!("{GOOGLE_API_HINT}</body>"));
        }
        return (format!("https://news.google.com/search?q={encoded}"), page);
    }
    (url_str.to_string(), search_unanswered_html(&query, url_str))
}

static LAST_ANSWERING_ENGINE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// How long an engine that just refused us gets left alone. A refusal is a
/// promise that the next request will be refused too, and asking anyway is how
/// a short timeout turns into a long one.
const ENGINE_REFUSION_COOLDOWN_MS: i64 = 3 * 60 * 1000;

fn engine_refusals() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, i64>> {
    static REFUSALS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>> =
        std::sync::OnceLock::new();
    REFUSALS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn engine_host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(String::from))
        .unwrap_or_else(|| url.to_string())
}

fn engine_is_resting(url: &str) -> bool {
    let refusals = engine_refusals();
    refusals
        .get(&engine_host(url))
        .is_some_and(|until| *until > now_ms())
}

fn rest_engine(url: &str) {
    let mut refusals = engine_refusals();
    refusals.insert(engine_host(url), now_ms() + ENGINE_REFUSION_COOLDOWN_MS);
}

fn clear_rest(url: &str) {
    let mut refusals = engine_refusals();
    refusals.remove(&engine_host(url));
}

/// No plain-HTML engine answered this time. Say so plainly rather than leaving
/// the user with an empty shell that looks like a broken renderer.
fn search_unanswered_html(query: &str, url_str: &str) -> String {
    format!(
        "<html><head><title>No results for {q}</title></head><body><div style=\"max-width:640px;margin:32px auto;font-family:sans-serif\"><h1>No results for {q}</h1><p style=\"font-size:14px\">Google answered with a page that needs JavaScript, and Brave, Bing, DuckDuckGo, DuckDuckGo Lite, Mojeek and Ecosia returned nothing usable for this query just now. Aether only paints results that a live engine actually sent; it will not fill the page in on your behalf.</p><p style=\"font-size:14px\">Try the search again, or open the original page: <a href=\"{u}\">{u}</a></p></div></body></html>",
        q = escape_html_text(query),
        u = escape_html_text(url_str)
    )
}

/// Banner naming the engine that actually answered, so the page never looks
/// like a locally invented results list.
pub fn search_source_notice(query: &str, engine: &str, engine_url: &str) -> String {
    format!(
        "<div style=\"background:#fef7e0;color:#5f4b00;padding:10px 16px;font-size:13px\">Google answered with a bot check instead of results. These are live results from <a href=\"{engine_url}\">{engine}</a> for \u{201c}{}\u{201d}.</div>",
        escape_html_text(query)
    )
}

fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Drops a fragment in just inside `<body>`, falling back to a prepended block.
pub fn inject_after_opening_body(html: &str, fragment: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if let Some(tag_start) = lower.find("<body") {
        if let Some(rel_end) = lower[tag_start..].find('>') {
            let insert_at = tag_start + rel_end + 1;
            let mut out = String::with_capacity(html.len() + fragment.len());
            out.push_str(&html[..insert_at]);
            out.push_str(fragment);
            out.push_str(&html[insert_at..]);
            return out;
        }
    }
    format!("{fragment}{html}")
}

pub const AI_MODE_HTML: &str = r#"
<!DOCTYPE html>
<html>
<head>
    <title>Aether AI Mode</title>
    <style>
        body {
            font-family: sans-serif;
            margin: 0;
            padding: 24px 32px;
            background-color: #202124;
            color: #bdc1c6;
        }
        .container {
            max-width: 820px;
            margin: 0 auto;
        }
        .header {
            text-align: center;
            padding: 24px 0;
        }
        .sparkle {
            font-size: 32px;
            color: #8ab4f8;
            margin-bottom: 8px;
        }
        h1 {
            color: #ffffff;
            font-size: 34px;
            margin: 0 0 8px 0;
        }
        .subtitle {
            color: #9aa0a6;
            font-size: 15px;
            margin: 0 0 24px 0;
        }
        .card {
            background-color: #303134;
            border: 1px solid #3c4043;
            border-radius: 12px;
            padding: 20px 24px;
            margin-bottom: 20px;
        }
        .card h2 {
            color: #8ab4f8;
            font-size: 20px;
            margin-top: 0;
            margin-bottom: 8px;
        }
        .card p {
            font-size: 14px;
            line-height: 1.6;
            color: #e8eaed;
            margin: 0 0 12px 0;
        }
        .code-box {
            background-color: #202124;
            border: 1px solid #444746;
            border-radius: 6px;
            padding: 12px;
            font-family: monospace;
            font-size: 13px;
            color: #a8c7fa;
            margin-bottom: 14px;
        }
        .pills {
            margin-top: 12px;
        }
        .pill {
            display: inline-block;
            background-color: #3c4043;
            color: #8ab4f8;
            padding: 6px 14px;
            border-radius: 14px;
            text-decoration: none;
            font-size: 12px;
            font-weight: bold;
            margin-right: 8px;
            margin-bottom: 8px;
            border: 1px solid #5f6368;
        }
        .footer-nav {
            text-align: center;
            margin-top: 32px;
            color: #9aa0a6;
            font-size: 13px;
        }
        .footer-nav a {
            color: #8ab4f8;
            text-decoration: none;
            margin: 0 8px;
        }
    </style>
</head>
<body>
    <div class="container">
        <div class="header">
            <div class="sparkle">✦</div>
            <h1>Aether AI Assistant</h1>
            <p class="subtitle">Autonomous Intelligence & Knowledge Engine • Pure Rust Web Architecture</p>
        </div>

        <div class="card">
            <h2>🦀 Pure Rust Engine Architecture</h2>
            <p>Aether is designed from the ground up without Chromium, WebKit, or Blink. Every component from network fetch to visual rendering is compiled with Rust's strict memory safety and fearless concurrency.</p>
            <div class="code-box">HTTP/S (Rustls) ➔ HTML Tokenizer ➔ CSS Specificity Cascade ➔ Box Model (Flow) ➔ Painter</div>
            <div class="pills">
                <a href="about:credits" class="pill">View Architecture Specification</a>
                <a href="about:test" class="pill">Run CSS Layout Test Suite</a>
            </div>
        </div>

        <div class="card">
            <h2>⚡ Instant Encyclopedia & Web Research</h2>
            <p>Search any query or topic from the Omnibox. Results connect directly to open encyclopedia resources and synthesized Wikipedia articles without tracking.</p>
            <div class="pills">
                <a href="https://search.aether.local/?q=Rust+programming+language" class="pill">Research: Rust Programming Language</a>
                <a href="https://search.aether.local/?q=Quantum+computing" class="pill">Research: Quantum Computing</a>
                <a href="https://search.aether.local/?q=Compiler+design" class="pill">Research: Compiler Design</a>
            </div>
        </div>

        <div class="card">
            <h2>🛡️ Zero Tracking & Privacy Focused</h2>
            <p>No telemetry, no background service workers, and no proprietary ad networks. Your browsing session remains strictly between your device and the destination server.</p>
        </div>

        <div class="footer-nav">
            <a href="about:newtab">&larr; Return to New Tab</a> &bull;
            <a href="about:credits">System Diagnostics</a> &bull;
            <a href="about:test">CSS Test Suite</a>
        </div>
    </div>
</body>
</html>
"#;

pub const WELCOME_HTML: &str = r#"
<!DOCTYPE html>
<html>
<head>
    <title>Aether - 100% Pure Rust Web Browser</title>
    <style>
        body {
            font-family: sans-serif;
            margin: 0;
            padding: 32px;
            background-color: #f8fafc;
            color: #1e293b;
        }
        .hero {
            background-color: #ffffff;
            padding: 32px;
            border-radius: 12px;
            border: 1px solid #e2e8f0;
            margin-bottom: 24px;
        }
        h1 {
            color: #0f172a;
            font-size: 32px;
            margin-top: 0;
            margin-bottom: 8px;
        }
        .tagline {
            color: #64748b;
            font-size: 18px;
            margin-bottom: 20px;
        }
        .badge {
            display: inline-block;
            background-color: #e0f2fe;
            color: #0369a1;
            padding: 4px 10px;
            border-radius: 16px;
            font-size: 13px;
            font-weight: bold;
            margin-right: 8px;
        }
        .badge-rust {
            background-color: #ffedd5;
            color: #c2410c;
        }
        .grid {
            margin-top: 24px;
        }
        .card {
            background-color: #ffffff;
            padding: 20px;
            border-radius: 8px;
            border: 1px solid #e2e8f0;
            margin-bottom: 16px;
        }
        h2 {
            color: #334155;
            font-size: 20px;
            margin-top: 0;
            margin-bottom: 10px;
        }
        p {
            color: #475569;
            line-height: 1.6;
        }
        .btn {
            display: inline-block;
            background-color: #2563eb;
            color: #ffffff;
            padding: 8px 18px;
            border-radius: 6px;
            text-decoration: none;
            font-weight: bold;
            margin-top: 8px;
            margin-right: 12px;
        }
        .btn-outline {
            background-color: #ffffff;
            color: #2563eb;
            border: 1px solid #2563eb;
        }
        ul {
            padding-left: 20px;
        }
        li {
            margin-bottom: 6px;
            color: #475569;
        }
        .footer {
            margin-top: 32px;
            text-align: center;
            color: #94a3b8;
            font-size: 14px;
        }
    </style>
</head>
<body>
    <div class="hero">
        <span class="badge badge-rust">Pure Rust Engine</span>
        <span class="badge">Zero Chromium</span>
        <span class="badge">Fast & Memory Safe</span>
        <h1>Welcome to Aether</h1>
        <p class="tagline">An independent, lightweight web browser built 100% in Rust from scratch.</p>
        <p>Aether features a complete standard browser pipeline: from secure HTTP/S network fetching, HTML tokenizer and DOM tree generator, to CSS cascade with specificity calculation, Box Model layout engine, and built-in interactive DevTools.</p>
        <div>
            <a href="about:test" class="btn">Run CSS Test Suite</a>
            <a href="about:credits" class="btn btn-outline">Engine Architecture</a>
            <a href="about:ai" class="btn btn-outline">Aether AI Mode</a>
        </div>
    </div>

    <div class="grid">
        <div class="card">
            <h2>Zero-Chromium Independent Architecture</h2>
            <ul>
                <li><strong>HTML Tokenizer & DOM:</strong> Parses standard HTML tags, attributes, void elements, and constructs the DOM tree.</li>
                <li><strong>CSS Cascade & Specificity:</strong> Evaluates selectors (class, id, tag, combinators) and calculates W3C specificity scores.</li>
                <li><strong>CSS Box Model:</strong> Resolves Margin, Border, Padding, Width, Height, and word-wrapping layout flow.</li>
                <li><strong>DevTools Inspector (F12):</strong> Live inspection of DOM hierarchy, computed styles, and interactive Box Model diagrams.</li>
            </ul>
        </div>

        <div class="card">
            <h2>Explore Navigation</h2>
            <p>You can type any web URL in the Omnibox above (e.g. <code>https://example.com</code> or <code>about:test</code>) and press Enter, or click the links below:</p>
            <ul>
                <li><a href="about:test">CSS Layout & UI Test Suite (about:test)</a></li>
                <li><a href="about:credits">Engine Architecture & Credits (about:credits)</a></li>
                <li><a href="about:ai">Aether AI Mode (about:ai)</a></li>
            </ul>
        </div>
    </div>

    <div class="footer">
        <p>Aether Browser Engine &bull; Pure Rust &bull; Independent from Chromium and Blink</p>
    </div>
</body>
</html>
"#;

pub const TEST_SUITE_HTML: &str = r#"
<!DOCTYPE html>
<html>
<head>
    <title>CSS & Layout Test Suite - Aether</title>
    <style>
        body {
            font-family: sans-serif;
            background-color: #f1f5f9;
            color: #0f172a;
            margin: 0;
            padding: 24px;
        }
        .container {
            background-color: #ffffff;
            padding: 24px;
            border-radius: 8px;
            border: 1px solid #cbd5e1;
            margin-bottom: 20px;
        }
        h1 {
            color: #1e3a8a;
            border-bottom: 2px solid #3b82f6;
            padding-bottom: 8px;
            margin-top: 0;
        }
        h2 {
            color: #1d4ed8;
            margin-top: 16px;
        }
        .box-test {
            margin: 16px 0;
            padding: 16px;
            background-color: #e0e7ff;
            border: 2px solid #6366f1;
            border-radius: 6px;
        }
        .highlight {
            background-color: #fef08a;
            color: #854d0e;
            padding: 2px 6px;
            border-radius: 4px;
            font-weight: bold;
        }
        .card-row {
            margin-top: 16px;
        }
        .card-green {
            background-color: #dcfce7;
            border: 1px solid #86efac;
            padding: 12px;
            border-radius: 6px;
            margin-bottom: 10px;
        }
        .card-red {
            background-color: #fee2e2;
            border: 1px solid #fca5a5;
            padding: 12px;
            border-radius: 6px;
            margin-bottom: 10px;
        }
        .card-blue {
            background-color: #dbeafe;
            border: 1px solid #93c5fd;
            padding: 12px;
            border-radius: 6px;
            margin-bottom: 10px;
        }
        blockquote {
            background-color: #f8fafc;
            border-left: 4px solid #3b82f6;
            padding: 10px 16px;
            margin: 14px 0;
        }
        code {
            background-color: #f1f5f9;
            color: #dc2626;
            padding: 2px 4px;
            border-radius: 3px;
        }
        pre {
            background-color: #1e293b;
            color: #f8fafc;
            padding: 14px;
            border-radius: 6px;
        }
        .nav-links {
            margin-top: 20px;
        }
        .nav-links a {
            margin-right: 14px;
            font-weight: bold;
        }
    </style>
</head>
<body>
    <div class="container">
        <h1>CSS & Layout Verification Suite</h1>
        <p>This page validates the accuracy of the CSS parser, selector matcher, and box model layout engine.</p>

        <div class="box-test">
            <h3>Box Model: Margin, Border, Padding</h3>
            <p>This container tests inner padding, a purple solid border, and outer margin flow. Inside is <span class="highlight">highlighted inline text</span>.</p>
        </div>

        <h2>Color and Block Box Verification</h2>
        <div class="card-row">
            <div class="card-green">
                <strong>Green Card (Success Box):</strong> Validates RGB background fills, corner radius, and bold typography.
            </div>
            <div class="card-blue">
                <strong>Blue Card (Info Box):</strong> Validates text color inheritance and fluid block width.
            </div>
            <div class="card-red">
                <strong>Red Card (Alert Box):</strong> Validates cascading border and background rules.
            </div>
        </div>

        <h2>Blockquote and Code Blocks</h2>
        <blockquote>
            "The mission is to build a modern, high-performance web browser completely from scratch in safe Rust with zero Chromium dependencies."
        </blockquote>

        <p>The code block below is styled with a <code>&lt;pre&gt;</code> element:</p>
        <pre>fn main() {
    println!("Hello from Pure Rust Browser!");
    let dom = HtmlParser::parse("&lt;h1&gt;Aether&lt;/h1&gt;");
    let layout = build_layout_tree(&dom);
}</pre>

        <div class="nav-links">
            <a href="about:welcome">&larr; Return to Welcome</a>
            <a href="about:credits">View Engine Architecture &rarr;</a>
        </div>
    </div>
</body>
</html>
"#;

pub const CREDITS_HTML: &str = r#"
<!DOCTYPE html>
<html>
<head>
    <title>Aether Engine Architecture & Credits</title>
    <style>
        body {
            font-family: sans-serif;
            background-color: #0f172a;
            color: #e2e8f0;
            padding: 32px;
            margin: 0;
        }
        .wrapper {
            background-color: #1e293b;
            padding: 28px;
            border-radius: 10px;
            border: 1px solid #334155;
        }
        h1 {
            color: #38bdf8;
            margin-top: 0;
        }
        h2 {
            color: #7dd3fc;
            margin-top: 24px;
        }
        .pipeline {
            background-color: #0b1120;
            padding: 16px;
            border-radius: 8px;
            border: 1px solid #1e293b;
            margin: 16px 0;
        }
        .step {
            margin-bottom: 12px;
            padding: 8px 12px;
            background-color: #1e293b;
            border-radius: 4px;
            border-left: 3px solid #38bdf8;
        }
        a {
            color: #38bdf8;
        }
    </style>
</head>
<body>
    <div class="wrapper">
        <h1>Aether Browser Engine Architecture</h1>
        <p>Aether proves that a fast, clean, memory-safe web browser can be engineered purely in Rust without relying on heavy engines like Chromium, WebKit, or Blink.</p>

        <h2>Standard Browser Pipeline:</h2>
        <div class="pipeline">
            <div class="step">
                <strong>1. Network Fetcher (network.rs):</strong> Loads HTTP/HTTPS resources over secure TLS (Rustls), and handles internal protocols like about: and file://.
            </div>
            <div class="step">
                <strong>2. HTML Parser & DOM Builder (html_parser.rs):</strong> Tokenizes HTML tags, attributes, void elements, and builds the DOM Node tree.
            </div>
            <div class="step">
                <strong>3. CSS Parser & Cascading (css.rs, style.rs):</strong> Parses stylesheet rules, computes selector specificity, and resolves inherited styles.
            </div>
            <div class="step">
                <strong>4. Box Model Layout Engine (layout.rs):</strong> Computes Margin, Border, Padding, Content dimensions, auto centering, and word-wrapping flow.
            </div>
            <div class="step">
                <strong>5. Display List & Painter (render.rs):</strong> Generates optimized display lists, renders images, and handles interactive link hit-testing.
            </div>
            <div class="step">
                <strong>6. Interactive Shell & DevTools (app.rs):</strong> Multi-tab interface, custom borderless window controls, real-time search autocomplete, and F12 DevTools.
            </div>
        </div>

        <p><a href="about:welcome">&larr; Return to Welcome</a></p>
    </div>
</body>
</html>
"#;

#[cfg(test)]
mod search_source_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn a_refused_google_is_not_asked_again_until_the_cooldown_passes() {
        GOOGLE_REFUSED_UNTIL_MS.store(now_ms() + 60_000, Ordering::Relaxed);
        assert!(
            google_answers_again("https://www.google.com/search?q=linux+kernel").is_none(),
            "inside the cooldown a Google search must not send a request at all"
        );
        GOOGLE_REFUSED_UNTIL_MS.store(0, Ordering::Relaxed);
        assert!(
            google_answers_again("https://example.com").is_none(),
            "only a Google address may re-ask Google"
        );
    }



    #[test]
    fn an_engine_that_refused_is_left_alone_until_it_has_calm() {
        let url = "https://search.brave.com/search?q=quiet";
        clear_rest(url);
        assert!(!engine_is_resting(url), "a fresh address is asked");
        rest_engine(url);
        assert!(engine_is_resting(url), "a refused address must not be re-asked");
        clear_rest(url);
        assert!(!engine_is_resting(url), "an answer lifts the refusal");
    }

}

/// The impersonated identity is only coherent while every string that names a
/// version names the same one, and every string that claims Chromium carries
/// Chromium's own markers.
#[cfg(test)]
mod chromium_identity_tests {
    use super::*;

    #[test]
    fn every_identity_string_names_the_same_chromium_version() {
        assert_eq!(CHROME_VERSION, "151");
        assert!(chrome_ua().contains("Chrome/151."), "the UA must name the same major version");
        assert!(
            chrome_app_version().contains("Chrome/151."),
            "appVersion must match the UA"
        );
        assert!(
            SEC_CH_UA.contains("\"Chromium\";v=\"151\""),
            "sec-ch-ua must claim the same Chromium version"
        );
        assert!(
            CHROME_BRANDS_JS.contains("Chromium\", version: \"151\""),
            "navigator.userAgentData must agree with the header"
        );
    }

    #[test]
    fn the_user_agent_keeps_no_aether_signature() {
        // The old " Aether/1.0" suffix was exactly what "unknown browser"
        // checks keyed on; the brand list is where Aether belongs.
        assert!(!chrome_ua().contains("Aether"));
        assert!(SEC_CH_UA.contains("\"Aether\";v=\"151\""));
    }

    #[test]
    fn the_identity_agrees_with_the_operating_system_it_runs_on() {
        // A UA that names one OS while the hints and navigator name another is
        // exactly the inconsistency a filter reads. Each layer must name the
        // OS the binary was actually built for.
        let (ua_platform, platform_hint, nav_platform): (&str, &str, &str) =
            match std::env::consts::OS {
                "windows" => ("Windows NT 10.0; Win64; x64", "\"Windows\"", "Win32"),
                "macos" => ("Macintosh; Intel Mac OS X 10_15_7", "\"macOS\"", "MacIntel"),
                _ => ("X11; Linux x86_64", "\"Linux\"", "Linux x86_64"),
            };
        assert!(
            chrome_ua().contains(ua_platform),
            "the UA platform fragment must be this machine's OS: {}",
            chrome_ua()
        );
        assert_eq!(sec_ch_ua_platform(), platform_hint);
        assert_eq!(navigator_platform(), nav_platform);
    }

    #[test]
    fn sec_fetch_site_tells_origin_site_and_cross_apart() {
        assert_eq!(
            sec_fetch_site_for("https://example.com/watch", "https://example.com/app.js"),
            "same-origin"
        );
        assert_eq!(
            sec_fetch_site_for("https://example.com/watch", "https://cdn.example.com/app.js"),
            "same-site"
        );
        assert_eq!(
            sec_fetch_site_for("https://example.com/watch", "https://other.org/app.js"),
            "cross-site"
        );
        // An IP address is its own site, never a suffix match.
        assert_eq!(
            sec_fetch_site_for("https://example.com/watch", "https://127.0.0.1/app.js"),
            "cross-site"
        );
    }

    #[test]
    fn an_address_that_is_not_a_url_reads_as_cross_site() {
        // about: pages and internal URLs never pretend to share an origin.
        assert_eq!(
            sec_fetch_site_for("https://example.com/watch", "about:newtab"),
            "cross-site"
        );
    }
}
