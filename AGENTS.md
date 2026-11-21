# AGENTS.md — Aether (pure-Rust web browser)

## What this is
Single-crate Rust project (edition 2024; built with rustc 1.99). GUI browser on eframe/egui 0.31
with a from-scratch engine pipeline, in the order a page flows through it:

```
network.rs → html_parser.rs / dom.rs
           → css_convert.rs (lightningcss front-end) → css.rs → style.rs
           → layout.rs → render.rs
```

- `network.rs` — fetch (reqwest + rustls), URL normalization, search answering, notice pages.
- `html_parser.rs` / `dom.rs` — tokenizer, DOM tree, serialization back to markup.
- `css_convert.rs` — parses real-world CSS with `lightningcss` and flattens Nesting, `:is()`/`:where()`,
  `:has()`, multi-arg `:not()`, `@supports`, `@layer`, media-range syntax into the classic flat text
  `css.rs` understands. It is the only consumer of the `lightningcss` API.
- `css.rs` — Aether's own classic parser, selectors, specificity, values, colors.
- `style.rs` / `default_style.rs` — cascade, inheritance, UA stylesheet.
- `layout.rs` — box model, flow, flex/grid, absolute positioning, text metrics.
- `render.rs` — display list, painting, image drawing, link/box hit-testing.
- `js.rs` — QuickJS via `rquickjs`; scripts mutate a JS copy of the DOM and hand back markup
  (`run_scripts` / `dom_to_html`), so layout stays the only source of pixels.
- `text_metrics.rs` — thread-local egui font context used by layout and the painter.
- `app.rs` — all browser chrome: tabs, omnibox, suggestions, menus, DevTools, zoom, start page.

## Commands
- Run: `cargo run --release` (debug works but is sluggish for a GUI)
- Verify: `cargo check` first (0-warning bar: a new warning is a regression), then `cargo test`
- Single test file: `cargo test --test js_loader_tests`
- Single test by name substring: `cargo test --test browser_tests test_html_parser_basic`
- Scratch probe: `cargo run --example css2_probe` (dumps lightningcss media-query ASTs) — throwaway,
  delete after use.
- No CI, no clippy/rustfmt config — defaults apply. Integration tests link the lib, so a lib build
  error blocks every suite.

## Tests (all offline by design)
- 23 files in `tests/` (204 tests) plus 7 `#[cfg(test)]` tests inside `src/network.rs` — 211 total.
- They use the library root (`rust_browser::...`). Anything a test needs must be `pub` in a module
  declared in `src/lib.rs`.
- No test opens a window or socket. Network seams are dependency-injected: `network::compose_page`
  takes a `fetch_src: &mut dyn FnMut(&str) -> Option<String>` sub-resource fetcher, and
  `network::guarded_load` wraps a loader closure — keep both seams when refactoring.
- Loader state that cannot be reached from a test process (the Google refusal cooldown
  `GOOGLE_REFUSED_UNTIL_MS`, per-engine rest, the Chromium identity strings) is covered by the
  `#[cfg(test)]` modules at the bottom of `src/network.rs`. Extend those there, not in `tests/`.
- Several suites read `src/app.rs` / `src/main.rs` as **text** and assert exact substrings:
  menu labels and shortcuts (`"Ctrl+T"`, `"Passwords and autofill"`), layout constants
  (`.corner_radius(CornerRadius::same(8))`, the window frame's `rect_stroke(... CornerRadius::same(10) ...)`),
  and signatures such as `fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4]`. Renaming a
  label, function or constant breaks them even though the code still compiles — grep `tests/` before
  renaming UI identifiers.
- Slow suites: `adversarial_url_tests` (~3s fuzzing) and the `js_*` suites (~4s, real QuickJS runs).
  Everything else is instant. Total run ≈ 10s.

## Gotchas
- `src/app.rs` (~3.9k lines) is the whole browser UI, including the egui-drawn start page, chrome and
  page context menus, DevTools and the Google API setup panel. Search it before adding UI elsewhere.
  The HTML bodies of the internal pages live in `network.rs` constants (`WELCOME_HTML` for
  `about:newtab`/`about:welcome`/`about:home`, `AI_MODE_HTML`, `TEST_SUITE_HTML` for
  `about:test`/`about:acid`, `CREDITS_HTML`); `about:settings` is navigated to from the chrome menu
  but has no served page yet.
- `src/js.rs` runs untrusted page scripts under hard budgets — 4s wall clock (`SCRIPT_BUDGET`), heap
  `32 MB + 8× script bytes` capped at 96 MB, 1 MB stack, 60k DOM nodes, 300 timer callbacks, 200 console
  entries, 16 MB per script and 24 MB of scripts per page. New JS shim APIs must fit these limits;
  don't raise them casually.
- Network identity is one coherent impersonation: `CHROME_VERSION`, `chrome_ua()`, `SEC_CH_UA`,
  `navigator_platform()` and friends all feed both the headers and `navigator.*`, and the UA must name
  the OS the binary runs on. `chromium_identity_tests` fails on any drift between them. The plain-HTML
  search endpoints deliberately use `plain_reader_client` instead — Google rejects a claimed Chrome
  arriving with a Rust TLS fingerprint.
- `compose_page` decides what a user actually sees: bot-check/interstitial detection, near-empty
  denials, running page scripts, and synthesizing content from embedded JSON or a "needs JavaScript"
  notice for SPA shells. It returns `(html, composed_by_aether, JsReport)` — a page Aether wrote itself
  must not fetch stylesheets from the blocked origin.
- Google search answering has a refusal cooldown plus per-engine rest periods; search-engine changes
  have dedicated tests (`google_search_source_tests.rs` and the in-file modules).
- Network loading runs on a worker thread; a panic there must become a `LoadError` reply message, never
  kill the loading state (see `tests/panic_reply_tests.rs`).
- Layout text measurement needs the egui font context installed by `main.rs` via
  `text_metrics::set_font_context`. Fonts load from `/usr/share/fonts/truetype/{liberation,noto,dejavu}`
  and are skipped gracefully when missing.
- `css_convert.rs` compiles against a `lightningcss` alpha API (`1.0.0-alpha.*`) that moves between
  releases. It is the only module that touches that API, and a mismatch there fails the entire crate
  build; `css.rs` falls back to its own parser whenever `flatten_classic` returns `None`.

## Repo docs and scratch files
- `PROJECT.md` is the M1 feature/spec inventory (stale relative to current scope); `README.md`'s test
  count and file tree are outdated — trust the code.
- `.agents/teamwork/` is historical multi-agent task state (handoffs, `ORIGINAL_REQUEST.md`) — reference
  only, never import from it.
- `graphify-out/` is a generated code-graph/index cache — don't hand-edit it, and don't ship it.
- `examples/css2_probe.rs` is a throwaway lightningcss probe; delete after use, don't ship it.
