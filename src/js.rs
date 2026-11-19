//! The JavaScript layer: QuickJS plus a DOM shim.
//!
//! A page's scripts run against a JavaScript copy of the parsed DOM and hand
//! the mutated copy back, so the render pipeline stays the only source of
//! pixels and this module never touches layout.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rquickjs::CatchResultExt;
use rquickjs::prelude::Func;
use rquickjs::{Context, Ctx, Runtime};
use serde_json::{json, Value as Json};

use crate::dom::{ElementData, Node, NodeType};
use crate::html_parser::HtmlParser;
use crate::network;

/// Wall-clock ceiling for one page's scripts, timers included.
const SCRIPT_BUDGET: Duration = Duration::from_millis(4000);
/// QuickJS heap ceiling for a page with no scripts at all.
const MEMORY_BASE: usize = 32 * 1024 * 1024;
/// Hard cap on the heap, however big the page's scripts are.
const MEMORY_MAX: usize = 96 * 1024 * 1024;
/// QuickJS holds the source, the bytecode and the objects a bundle builds, so
/// a 10 MB app needs several times 10 MB just to compile. The ceiling therefore
/// tracks the bytes the page actually brought in instead of charging every page
/// for the worst one.
fn memory_limit(code_bytes: usize) -> usize {
    MEMORY_BASE
        .saturating_add(code_bytes.saturating_mul(8))
        .min(MEMORY_MAX)
}
const MAX_STACK: usize = 1024 * 1024;
/// Copies of the tree larger than this are abandoned rather than rendered.
const MAX_DOM_NODES: usize = 60_000;
/// Timer callbacks run in a bounded burst so `setInterval(0)` cannot spin.
const MAX_TIMER_CALLBACKS: usize = 300;
const MAX_CONSOLE_ENTRIES: usize = 200;
/// One script file, in bytes. A site's whole app can arrive as a single file of
/// ~11 MB, so the ceiling has to sit above that or the page gets nothing.
const MAX_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
/// All script files for one page together.
const MAX_SCRIPT_TOTAL_BYTES: usize = 24 * 1024 * 1024;

pub struct Message {
    pub level: String,
    pub text: String,
}

/// What the engine tells the loader about a page, in the shape the loader can
/// carry alongside the HTML.
#[derive(Default, Clone, Debug)]
pub struct JsReport {
    /// Limits hit, files missing, engine failures — shown in DevTools.
    pub notes: Vec<String>,
    /// `(level, text)` pairs the page wrote to its console.
    pub console: Vec<(String, String)>,
    /// A script asked for this address; the loader may follow it once.
    pub navigated_to: Option<String>,
}

pub struct Outcome {
    /// The page as the scripts left it, ready for the parser.
    pub html: String,
    pub console: Vec<Message>,
    /// A script asked to leave the page; the loader follows it once.
    pub navigated_to: Option<String>,
    pub scripts_run: usize,
    pub timers_run: usize,
    /// Anything the shim could not honour, said out loud.
    pub notes: Vec<String>,
    pub timed_out: bool,
}

impl Outcome {
    fn untouched(html: String) -> Self {
        Outcome {
            html,
            console: Vec::new(),
            navigated_to: None,
            scripts_run: 0,
            timers_run: 0,
            notes: Vec::new(),
            timed_out: false,
        }
    }
}

struct Script {
    code: String,
    src_url: Option<String>,
    runnable: bool,
}

fn collect_scripts(node: &Node, out: &mut Vec<Script>) {
    if let Some(data) = node.element_data() {
        if data.tag_name == "script" {
            let kind = data
                .attributes
                .get("type")
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let module = kind == "module";
            let looks_js = kind.is_empty()
                || kind.contains("javascript")
                || kind.contains("ecmascript")
                || kind.contains("nimscript");
            let src = data
                .attributes
                .get("src")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let code = if src.is_some() {
                String::new()
            } else {
                node.children
                    .iter()
                    .filter_map(|c| match &c.node_type {
                        NodeType::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("")
            };
            out.push(Script {
                code,
                src_url: src,
                runnable: looks_js && !module && !data.attributes.contains_key("defer"),
            });
            return;
        }
    }
    for child in &node.children {
        collect_scripts(child, out);
    }
}

fn node_to_json(node: &Node) -> Json {
    match &node.node_type {
        NodeType::Text(text) => json!({ "t": "t", "v": text }),
        NodeType::Comment(text) => json!({ "t": "c", "v": text }),
        NodeType::Element(data) => {
            let attrs: Vec<Json> = data
                .attributes
                .iter()
                .map(|(k, v)| json!([k, v]))
                .collect();
            let children: Vec<Json> = node.children.iter().map(node_to_json).collect();
            json!({ "t": "e", "tag": data.tag_name, "a": attrs, "c": children })
        }
    }
}

fn json_to_node(value: &Json) -> Option<Node> {
    match value.get("t").and_then(|t| t.as_str())? {
        "t" => Some(Node::new_text(
            value.get("v").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        )),
        "c" => Some(Node::new_comment(
            value.get("v").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        )),
        "e" => {
            let tag = value.get("tag")?.as_str()?.to_string();
            let mut attributes = HashMap::new();
            if let Some(Json::Array(pairs)) = value.get("a") {
                for pair in pairs {
                    if let Json::Array(kv) = pair
                        && kv.len() == 2
                        && let (Some(k), Some(v)) = (kv[0].as_str(), kv[1].as_str())
                    {
                        attributes.insert(k.to_string(), v.to_string());
                    }
                }
            }
            let mut children = Vec::new();
            if let Some(Json::Array(kids)) = value.get("c") {
                for kid in kids {
                    if let Some(child) = json_to_node(kid) {
                        children.push(child);
                    }
                }
            }
            Some(Node::new_element(tag, attributes, children))
        }
        _ => None,
    }
}

const VOID_TAGS: [&str; 15] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr", "keygen",
];

const RAW_TEXT_TAGS: [&str; 4] = ["script", "style", "title", "textarea"];

fn escape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            other => out.push(other),
        }
    }
    out
}

fn write_html(node: &Node, out: &mut String) {
    match &node.node_type {
        NodeType::Text(text) => out.push_str(&escape_text(text)),
        NodeType::Comment(text) => {
            out.push_str("<!--");
            out.push_str(text);
            out.push_str("-->");
        }
        NodeType::Element(data) => {
            let ElementData { tag_name, attributes } = data;
            out.push('<');
            out.push_str(tag_name);
            for (key, value) in attributes {
                out.push(' ');
                out.push_str(key);
                out.push_str("=\"");
                out.push_str(&escape_attr(value));
                out.push('"');
            }
            out.push('>');
            if VOID_TAGS.contains(&tag_name.as_str()) {
                return;
            }
            if RAW_TEXT_TAGS.contains(&tag_name.as_str()) {
                for child in &node.children {
                    if let NodeType::Text(text) = &child.node_type {
                        out.push_str(text);
                    }
                }
            } else {
                for child in &node.children {
                    write_html(child, out);
                }
            }
            out.push_str("</");
            out.push_str(tag_name);
            out.push('>');
        }
    }
}

/// Turn a mutated tree back into the markup the parser expects.
pub fn dom_to_html(node: &Node) -> String {
    let mut out = String::new();
    write_html(node, &mut out);
    out
}

/// `(html) -> JSON` of the parsed children, used by the `innerHTML` setter.
/// Stateless on purpose: a plain function needs no shared data in the runtime.
fn parse_html_native(_ctx: Ctx<'_>, html: String) -> rquickjs::Result<String> {
    let dom = HtmlParser::parse(&html);
    let wrapper_is_synthetic =
        dom.tag_name() == Some("html") && dom.element_data().map(|d| d.attributes.is_empty()) == Some(true);
    let children: Vec<Json> = if wrapper_is_synthetic {
        dom.children.iter().map(node_to_json).collect()
    } else {
        vec![node_to_json(&dom)]
    };
    Ok(Json::Array(children).to_string())
}

/// Run every classic script of a page and return the DOM the scripts left.
///
/// `fetch_src` resolves a `<script src>` through the network layer; returning
/// `None` leaves that script unrun and recorded in `Outcome::notes`.
pub fn run_scripts(
    root: &Node,
    page_url: &str,
    fetch_src: &mut dyn FnMut(&str) -> Option<String>,
) -> Outcome {
    let mut scripts = Vec::new();
    collect_scripts(root, &mut scripts);
    let skipped = scripts.iter().filter(|s| !s.runnable).count();
    scripts.retain(|s| s.runnable);

    let original = dom_to_html(root);
    if scripts.is_empty() {
        let mut outcome = Outcome::untouched(original);
        if skipped > 0 {
            outcome.notes.push(format!(
                "{skipped} script(s) Aether does not run yet (ES modules, deferred or non-JS types) were left alone."
            ));
        }
        return outcome;
    }

    let mut notes = Vec::new();
    if skipped > 0 {
        notes.push(format!(
            "{skipped} script(s) Aether does not run yet (ES modules, deferred or non-JS types) were skipped."
        ));
    }

    let mut bodies: Vec<(String, String)> = Vec::new();
    let mut pulled_bytes = 0usize;
    for script in scripts {
        match script.src_url {
            Some(src) => {
                let absolute = network::resolve_relative_url(page_url, &src);
                match fetch_src(&absolute) {
                    Some(text) => {
                        // A bundle bigger than MAX_SCRIPT_BYTES, or enough
                        // bundles to pass MAX_SCRIPT_TOTAL_BYTES, is left on
                        // the network: it is the part of the page that would
                        // take the most RAM and the least of the render, and
                        // the note says so instead of pretending it ran.
                        if text.len() > MAX_SCRIPT_BYTES || pulled_bytes + text.len() > MAX_SCRIPT_TOTAL_BYTES {
                            notes.push(format!(
                                "External script {absolute} is {} bytes, over Aether's per-file and total script limits, so it did not run.",
                                text.len()
                            ));
                            continue;
                        }
                        pulled_bytes += text.len();
                        bodies.push((absolute, text));
                    }
                    None => notes.push(format!(
                        "External script {absolute} could not be fetched, so it did not run."
                    )),
                }
            }
            None => bodies.push((page_url.to_string(), script.code)),
        }
    }
    if bodies.is_empty() {
        notes.push("Every script on this page lives in a file Aether could not load.".to_string());
        return Outcome {
            notes,
            ..Outcome::untouched(original)
        };
    }

    let dom_json = node_to_json(root).to_string();

    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            return Outcome {
                notes: vec![format!("The JavaScript engine did not start: {error}")],
                ..Outcome::untouched(original)
            };
        }
    };
    let code_bytes: usize = bodies.iter().map(|(_, code)| code.len()).sum();
    runtime.set_memory_limit(memory_limit(code_bytes));
    runtime.set_max_stack_size(MAX_STACK);
    let started = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() > SCRIPT_BUDGET)));

    let context = match Context::full(&runtime) {
        Ok(context) => context,
        Err(error) => {
            return Outcome {
                notes: vec![format!("The JavaScript engine did not start: {error}")],
                ..Outcome::untouched(original)
            };
        }
    };

    let mut html_out = original;
    let mut console = Vec::new();
    let mut navigated_to = None;
    let mut scripts_run = 0usize;
    let mut unparsed_count = 0usize;
    let mut unparsed: Option<String> = None;
    let mut timers_run = 0usize;
    let mut timed_out = false;

    let install = Context::with(&context, |ctx| {
        let globals = ctx.globals();
        let _ = globals.set("__aetherParseHtml", Func::from(parse_html_native));
        let _ = globals.set("__aetherDomJson", dom_json.as_str());
        let _ = globals.set("__aetherPageUrl", page_url);
        let _ = globals.set("__aetherMaxConsole", MAX_CONSOLE_ENTRIES as i64);
        let _ = globals.set("__aetherMaxNodes", MAX_DOM_NODES as i64);
        let _ = globals.set("__aetherMaxTimers", MAX_TIMER_CALLBACKS as i64);
        eval_unit(&ctx, &bootstrap_js())
    });
    if let Err(error) = install {
        notes.push(format!(
            "The DOM shim did not install, so {bodies} script(s) were skipped: {error}",
            bodies = bodies.len()
        ));
    } else {
        for (where_url, code) in &bodies {
            if started.elapsed() > SCRIPT_BUDGET {
                timed_out = true;
                notes.push("Scripts stopped at Aether's time limit; later scripts did not run.".to_string());
                break;
            }
            // Global code, not an IIFE: a page's `var ytcfg = {...}` has to
            // reach the window or every later script that reads it fails.
            // The url rides along so a thrown error says which file threw.
            let wrapped = format!(
                "try {{\n{}\n}} catch (e) {{ __aetherError(e, {}); }}",
                code.as_str(),
                serde_json::to_string(where_url.as_str()).unwrap_or_else(|_| "\"\"".to_string())
            );
            match Context::with(&context, |ctx| eval_unit(&ctx, &wrapped)) {
                Ok(()) => scripts_run += 1,
                Err(text) => {
                    if text.contains("interrupted")
                        || text.contains("out of memory")
                        || text.contains("stack")
                    {
                        timed_out |= text.contains("interrupted");
                        notes.push(format!(
                            "A script from {} stopped Aether's engine: {}",
                            network::host_of(where_url),
                            trim(&text)
                        ));
                        break;
                    }
                    console.push(Message {
                        level: "error".to_string(),
                        text: format!("{}: {}", network::host_of(where_url), trim(&text)),
                    });
                    if unparsed.is_none() {
                        unparsed = Some(format!(
                            "{}: {}",
                            trim(where_url),
                            trim(&text)
                        ));
                    }
                    unparsed_count += 1;
                }
            }
            drain_jobs(&runtime);
        }

        if unparsed_count > 0 {
            notes.push(format!(
                "{unparsed_count} script(s) use JavaScript Aether's engine cannot parse and did not run. First one: {}",
                unparsed.unwrap_or_default()
            ));
        }

        for event in ["DOMContentLoaded", "load"] {
            let source = format!("__aetherFire({event:?})");
            let _ = Context::with(&context, |ctx| eval_unit(&ctx, &source));
            drain_jobs(&runtime);
        }

        for round in 0..4 {
            let fired = Context::with(&context, |ctx| eval_int(&ctx, "__aetherRunTimers()"))
                .unwrap_or(0);
            timers_run += fired as usize;
            drain_jobs(&runtime);
            if fired == 0 && round > 0 {
                break;
            }
        }
        if started.elapsed() > SCRIPT_BUDGET {
            timed_out = true;
        }

        if let Ok(text) = Context::with(&context, |ctx| eval_text(&ctx, "__aetherConsoleText()"))
            && let Ok(Json::Array(entries)) = serde_json::from_str::<Json>(&text)
        {
            for entry in entries {
                console.push(Message {
                    level: entry
                        .get("level")
                        .and_then(|v| v.as_str())
                        .unwrap_or("log")
                        .to_string(),
                    text: entry
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }

        navigated_to = Context::with(&context, |ctx| eval_text(&ctx, "__aetherNavigation()"))
            .ok()
            .filter(|url| !url.trim().is_empty());

        match Context::with(&context, |ctx| eval_text(&ctx, "__aetherSerialize()")) {
            Ok(text) => match serde_json::from_str::<Json>(&text) {
                Ok(value) => match json_to_node(&value) {
                    Some(dom) => html_out = dom_to_html(&dom),
                    None => notes.push(
                        "The engine returned a tree Aether could not read, so the original markup is shown."
                            .to_string(),
                    ),
                },
                Err(error) => notes.push(format!(
                    "The engine returned unreadable markup ({error}), so the original is shown."
                )),
            },
            Err(_) => {
                timed_out = true;
                notes.push(
                    "The scripts ran past Aether's time limit, so the original markup is shown."
                        .to_string(),
                );
            }
        }
    }

    console.truncate(MAX_CONSOLE_ENTRIES);
    Outcome {
        html: html_out,
        console,
        navigated_to,
        scripts_run,
        timers_run,
        notes,
        timed_out,
    }
}

fn eval_unit(ctx: &Ctx<'_>, source: &str) -> Result<(), String> {
    ctx.eval::<(), _>(source)
        .catch(ctx)
        .map_err(|error| format!("{error}"))
}

fn eval_text(ctx: &Ctx<'_>, source: &str) -> Result<String, String> {
    ctx.eval::<String, _>(source)
        .catch(ctx)
        .map_err(|error| format!("{error}"))
}

fn eval_int(ctx: &Ctx<'_>, source: &str) -> Result<i32, String> {
    ctx.eval::<i32, _>(source)
        .catch(ctx)
        .map_err(|error| format!("{error}"))
}

impl JsReport {
    pub fn of(outcome: &Outcome) -> Self {
        JsReport {
            notes: outcome.notes.clone(),
            console: outcome
                .console
                .iter()
                .map(|message| (message.level.clone(), message.text.clone()))
                .collect(),
            navigated_to: outcome.navigated_to.clone(),
        }
    }
}

fn drain_jobs(runtime: &Runtime) {
    for _ in 0..1000 {
        if runtime.execute_pending_job().unwrap_or(true) {
            continue;
        }
        break;
    }
}

fn trim(text: &str) -> String {
    let cut = text.trim();
    if cut.len() <= 300 {
        return cut.to_string();
    }
    let mut end = 300;
    while end > 0 && !cut.is_char_boundary(end) {
        end -= 1;
    }
    cut[..end].to_string()
}

/// The DOM the scripts see: data plus the calls a page needs. No cascade, no
/// layout, no network behind it, and the shim says so when a page asks.
/// The bootstrap is one big literal holding placeholder tokens; the browser
/// identity is spliced in at run time from `network`'s constants, so the HTTP
/// headers a page was fetched with and the `navigator` its scripts read always
/// agree — a mismatch between the two is itself a bot signal.
fn bootstrap_js() -> String {
    BOOTSTRAP
        .replace("__CHROME_UA__", crate::network::chrome_ua())
        .replace("__CHROME_APP_VERSION__", crate::network::chrome_app_version())
        .replace("__CHROME_BRANDS__", crate::network::CHROME_BRANDS_JS)
        .replace("__NAVIGATOR_PLATFORM__", crate::network::navigator_platform())
}

const BOOTSTRAP: &str = r##"(function () {
  "use strict";
  var parseFragment = globalThis.__aetherParseHtml;
  var MAX_CONSOLE = globalThis.__aetherMaxConsole || 200;
  var MAX_NODES = globalThis.__aetherMaxNodes || 60000;
  var MAX_TIMERS = globalThis.__aetherMaxTimers || 300;
  var PAGE_URL = String(globalThis.__aetherPageUrl || "");
  var EPOCH = Date.now();
  var VOID = { area:1, base:1, br:1, col:1, embed:1, hr:1, img:1, input:1, link:1, meta:1, param:1, source:1, track:1, wbr:1, keygen:1 };
  var RAWTEXT = { script:1, style:1, title:1, textarea:1 };

  var nodeCount = 0;
  var consoleLog = [];
  var navigation = null;
  var cookies = "";
  var timers = [];
  var timerSeq = 1;
  var storages = {};
  var reportedErrors = 0;

  function bumpNodes(amount) {
    nodeCount += amount;
    if (nodeCount > MAX_NODES) throw new Error("page grew past " + MAX_NODES + " DOM nodes");
  }

  function log(level, text) {
    if (consoleLog.length >= MAX_CONSOLE) return;
    consoleLog.push({ level: level, text: String(text).slice(0, 4000) });
  }

  function describe(value, depth) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    var kind = typeof value;
    if (kind === "string") return depth === 0 ? value : JSON.stringify(value);
    if (kind === "number" || kind === "boolean" || kind === "bigint") return String(value);
    if (kind === "function") return "[function " + (value.name || "anonymous") + "]";
    if (kind === "symbol") return String(value);
    if (depth > 3) return "[too deep]";
    try {
      if (Array.isArray(value)) return "[" + value.slice(0, 40).map(function (v) { return describe(v, depth + 1); }).join(", ") + "]";
      if (value instanceof Error) return String(value.name || "Error") + ": " + String(value.message || "");
      if (value.nodeType) return String(value.nodeName) + " node";
      var keys = Object.keys(value).slice(0, 20);
      return "{" + keys.map(function (k) { return k + ": " + describe(value[k], depth + 1); }).join(", ") + "}";
    } catch (e) { return "[unprintable]"; }
  }

  function textOf(values) {
    var parts = [];
    for (var i = 0; i < values.length; i++) parts.push(describe(values[i], 0));
    return parts.join(" ");
  }

  function makeEvent(type, target) {
    var stopped = false;
    return {
      type: type, target: target, currentTarget: target, bubbles: true, cancelable: true,
      defaultPrevented: false, timeStamp: Date.now(),
      preventDefault: function () { this.defaultPrevented = true; },
      stopPropagation: function () { stopped = true; },
      __stopped: function () { return stopped; }
    };
  }

  // ---------- nodes ----------
  function ANode() {}
  Object.defineProperty(ANode.prototype, "parentNode", { get: function () { return this.__parent || null; } });
  Object.defineProperty(ANode.prototype, "parentElement", { get: function () { var p = this.__parent; return p && p.nodeType === 1 ? p : null; } });
  Object.defineProperty(ANode.prototype, "firstChild", { get: function () { return this.__children[0] || null; } });
  Object.defineProperty(ANode.prototype, "lastChild", { get: function () { return this.__children.length ? this.__children[this.__children.length - 1] : null; } });
  Object.defineProperty(ANode.prototype, "childNodes", { get: function () { return this.__children.slice(); } });
  Object.defineProperty(ANode.prototype, "previousSibling", { get: function () {
    var p = this.__parent; if (!p) return null;
    var i = p.__children.indexOf(this); return i > 0 ? p.__children[i - 1] : null;
  } });
  Object.defineProperty(ANode.prototype, "nextSibling", { get: function () {
    var p = this.__parent; if (!p) return null;
    var i = p.__children.indexOf(this); return i >= 0 && i < p.__children.length - 1 ? p.__children[i + 1] : null;
  } });
  Object.defineProperty(ANode.prototype, "textContent", {
    get: function () {
      if (this.nodeType === 3 || this.nodeType === 8) return this.__text;
      var out = "";
      for (var i = 0; i < this.__children.length; i++) out += this.__children[i].textContent;
      return out;
    },
    set: function (value) {
      this.__children.length = 0;
      if (value !== "" && value !== null && value !== undefined) this.appendChild(makeText(String(value)));
    }
  });
  ANode.prototype.appendChild = function (child) {
    if (!child) return child;
    if (child.nodeType === 11) {
      var moved = child.__children.slice();
      for (var i = 0; i < moved.length; i++) this.appendChild(moved[i]);
      child.__children.length = 0;
      return child;
    }
    if (child.__parent) child.__parent.__detach(child);
    child.__parent = this;
    this.__children.push(child);
    attach(child);
    return child;
  };
  ANode.prototype.__detach = function (child) {
    var i = this.__children.indexOf(child);
    if (i >= 0) this.__children.splice(i, 1);
  };
  ANode.prototype.removeChild = function (child) {
    if (!child) return null;
    var was = attachedTo(child);
    this.__detach(child);
    child.__parent = null;
    if (was) detach(child);
    return child;
  };
  ANode.prototype.insertBefore = function (child, before) {
    if (!child) return child;
    if (child.nodeType === 11) {
      var moved = child.__children.slice();
      for (var i = 0; i < moved.length; i++) this.insertBefore(moved[i], before);
      child.__children.length = 0;
      return child;
    }
    if (child.__parent) child.__parent.__detach(child);
    var at = before ? this.__children.indexOf(before) : -1;
    if (at < 0) at = this.__children.length;
    child.__parent = this;
    this.__children.splice(at, 0, child);
    attach(child);
    return child;
  };
  ANode.prototype.append = function () {
    for (var i = 0; i < arguments.length; i++) {
      var a = arguments[i];
      this.appendChild(typeof a === "string" ? makeText(a) : a);
    }
  };
  ANode.prototype.prepend = function () {
    for (var i = arguments.length - 1; i >= 0; i--) {
      var a = arguments[i];
      this.insertBefore(typeof a === "string" ? makeText(a) : a, this.__children[0] || null);
    }
  };
  ANode.prototype.remove = function () {
    if (this.__parent) { this.__parent.__detach(this); this.__parent = null; }
  };
  ANode.prototype.replaceWith = function () {
    var p = this.__parent;
    if (!p) return;
    for (var i = 0; i < arguments.length; i++) p.insertBefore(arguments[i], this);
    this.remove();
  };
  ANode.prototype.contains = function (other) {
    var node = other;
    while (node) { if (node === this) return true; node = node.__parent; }
    return false;
  };
  ANode.prototype.hasChildNodes = function () { return this.__children.length > 0; };
  // A shadow tree is flattened into the document here, so the root of any node
  // is the top of the tree it was placed in.
  ANode.prototype.getRootNode = function () { var node = this; while (node.__parent) node = node.__parent; return node; };
  Object.defineProperty(ANode.prototype, "isConnected", {
    get: function () { return attachedTo(this); },
    configurable: true
  });
  ANode.prototype.cloneNode = function (deep) {
    if (this.nodeType === 3) return makeText(this.__text);
    if (this.nodeType === 8) return makeComment(this.__text);
    if (this.nodeType === 11) {
      var frag = new AFragment();
      if (deep !== false) for (var f = 0; f < this.__children.length; f++) frag.appendChild(this.__children[f].cloneNode(true));
      return frag;
    }
    var copy = makeElement(this.__tag);
    for (var key in this.__attrs) copy.__attrs[key] = this.__attrs[key];
    // A template keeps its markup in the content fragment, so a clone has to
    // read through `content` or the stamped copy comes out empty.
    var kids = this.__tag === "template" ? this.content.__children : this.__children;
    if (deep !== false) {
      for (var i = 0; i < kids.length; i++) copy.appendChild(kids[i].cloneNode(true));
    }
    return copy;
  };
  ANode.prototype.addEventListener = function (type, handler) {
    if (typeof type !== "string" || typeof handler !== "function") return;
    var bag = this.__ev || (this.__ev = {});
    (bag[type] || (bag[type] = [])).push(handler);
  };
  ANode.prototype.removeEventListener = function (type, handler) {
    var bag = this.__ev;
    if (!bag || !bag[type]) return;
    var at = bag[type].indexOf(handler);
    if (at >= 0) bag[type].splice(at, 1);
  };
  ANode.prototype.dispatchEvent = function (event) {
    if (!event || !event.type) return true;
    var node = this;
    while (node) {
      event.currentTarget = node;
      fireHandlers(node, event);
      node = node.__parent;
      if (event.__stopped && event.__stopped()) break;
    }
    return !(event.__stopped && event.__stopped());
  };

  function fireHandlers(node, event) {
    var bag = node.__ev;
    if (bag && bag[event.type]) {
      var list = bag[event.type].slice();
      for (var i = 0; i < list.length; i++) { try { list[i].call(node, event); } catch (e) { reportError(e); } }
    }
    var inline = node["on" + event.type];
    if (typeof inline === "function") { try { inline.call(node, event); } catch (e) { reportError(e); } }
  }

  function AText() { this.__children = []; this.__text = ""; this.nodeType = 3; this.nodeName = "#text"; }
  AText.prototype = Object.create(ANode.prototype);
  Object.defineProperty(AText.prototype, "nodeValue", { get: function () { return this.__text; }, set: function (v) { this.__text = String(v); } });
  Object.defineProperty(AText.prototype, "data", { get: function () { return this.__text; }, set: function (v) { this.__text = String(v); } });

  function AComment() { this.__children = []; this.__text = ""; this.nodeType = 8; this.nodeName = "#comment"; }
  AComment.prototype = Object.create(ANode.prototype);

  function AFragment() { this.__children = []; this.nodeType = 11; this.nodeName = "#document-fragment"; }
  AFragment.prototype = Object.create(ANode.prototype);

  function escText(v) { return String(v).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"); }
  function escAttr(v) { return String(v).replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;"); }

  function htmlOf(node) {
    if (node.nodeType === 3) return escText(node.__text);
    if (node.nodeType === 8) return "<!--" + node.__text + "-->";
    var out = "<" + node.__tag;
    for (var key in node.__attrs) out += " " + key + "=\"" + escAttr(node.__attrs[key]) + "\"";
    out += ">";
    if (VOID[node.__tag]) return out;
    for (var i = 0; i < node.__children.length; i++) {
      var kid = node.__children[i];
      if (RAWTEXT[node.__tag]) { if (kid.nodeType === 3) out += kid.__text; }
      else out += htmlOf(kid);
    }
    return out + "</" + node.__tag + ">";
  }

  function makeText(text) { bumpNodes(1); var n = new AText(); n.__text = String(text); return n; }
  function makeComment(text) { bumpNodes(1); var n = new AComment(); n.__text = String(text); return n; }
  function makeElement(tag) { bumpNodes(1); var n = new AElement(); n.__tag = String(tag).toLowerCase(); return n; }

  var STYLE_PROPS = ["display","position","top","left","right","bottom","width","height","minWidth","minHeight",
    "maxWidth","maxHeight","margin","marginTop","marginRight","marginBottom","marginLeft","padding","paddingTop",
    "paddingRight","paddingBottom","paddingLeft","color","background","backgroundImage","backgroundColor","font",
    "fontSize","fontFamily","fontWeight","lineHeight","textAlign","textDecoration","border","borderRadius","flex",
    "flexDirection","flexWrap","justifyContent","alignItems","opacity","visibility","overflow","zIndex","cursor",
    "transform","transition","boxSizing","whiteSpace","float","clear","listStyleType","pointerEvents"];

  function AElement() {
    this.__children = [];
    this.__attrs = {};
    this.nodeType = 1;
    this.__style = null;
    this.__class = null;
    this.__data = null;
  }
  AElement.prototype = Object.create(ANode.prototype);
  Object.defineProperty(AElement.prototype, "tagName", { get: function () { return this.__tag.toUpperCase(); } });
  Object.defineProperty(AElement.prototype, "nodeName", { get: function () { return this.__tag.toUpperCase(); } });
  Object.defineProperty(AElement.prototype, "localName", { get: function () { return this.__tag; } });
  Object.defineProperty(AElement.prototype, "id", { get: function () { return this.__attrs.id || ""; }, set: function (v) { this.__attrs.id = String(v); } });
  Object.defineProperty(AElement.prototype, "className", { get: function () { return this.__attrs.class || ""; }, set: function (v) { this.__attrs.class = String(v); this.__class = null; } });
  Object.defineProperty(AElement.prototype, "children", { get: function () {
    var kids = [];
    for (var i = 0; i < this.__children.length; i++) if (this.__children[i].nodeType === 1) kids.push(this.__children[i]);
    return kids;
  } });
  // <template> holds its markup in a document fragment rather than in its
  // children; that is what keeps a template from painting and what lets a page
  // stamp a copy of it. The first read moves whatever the parser or innerHTML
  // put between the tags into the fragment, so both paths work.
  Object.defineProperty(AElement.prototype, "content", { get: function () {
    if (this.__tag !== "template") return undefined;
    if (!this.__tpl) this.__tpl = new AFragment();
    if (this.__children.length) {
      var moving = this.__children;
      this.__children = [];
      for (var i = 0; i < moving.length; i++) { moving[i].__parent = this.__tpl; this.__tpl.__children.push(moving[i]); }
    }
    return this.__tpl;
  }, configurable: true });
  Object.defineProperty(AElement.prototype, "innerHTML", {
    get: function () {
      var kids = this.__tag === "template" ? this.content.__children : this.__children;
      var out = "";
      for (var i = 0; i < kids.length; i++) out += htmlOf(kids[i]);
      return out;
    },
    set: function (markup) {
      this.__children.length = 0;
      if (this.__tag === "template") this.__tpl = null;
      adoptInto(this, String(markup || ""));
    }
  });
  Object.defineProperty(AElement.prototype, "outerHTML", {
    get: function () { return htmlOf(this); },
    set: function (markup) {
      var holder = makeElement("div");
      adoptInto(holder, String(markup || ""));
      var moving = holder.__children.slice();
      var p = this.__parent;
      if (!p) return;
      for (var i = 0; i < moving.length; i++) p.insertBefore(moving[i], this);
      this.remove();
    }
  });
  Object.defineProperty(AElement.prototype, "innerText", {
    get: function () { return this.textContent; },
    set: function (v) { this.textContent = String(v); }
  });
  Object.defineProperty(AElement.prototype, "attributes", { get: function () {
    var list = [];
    for (var key in this.__attrs) list.push({ name: key, value: this.__attrs[key] });
    return list;
  } });
  Object.defineProperty(AElement.prototype, "classList", { get: function () {
    var el = this;
    if (el.__class) return el.__class;
    function list() {
      var parts = String(el.__attrs.class || "").split(/\s+/), out = [];
      for (var i = 0; i < parts.length; i++) if (parts[i]) out.push(parts[i]);
      return out;
    }
    function save(items) { el.__attrs.class = items.join(" "); }
    var api = {
      add: function () { var items = list(); for (var i = 0; i < arguments.length; i++) { var n = String(arguments[i]); if (n && items.indexOf(n) < 0) items.push(n); } save(items); },
      remove: function () { var items = list(); for (var i = 0; i < arguments.length; i++) { var at = items.indexOf(String(arguments[i])); if (at >= 0) items.splice(at, 1); } save(items); },
      toggle: function (name, force) {
        var items = list(), at = items.indexOf(String(name));
        var on = force === undefined ? at < 0 : !!force;
        if (on && at < 0) items.push(String(name));
        if (!on && at >= 0) items.splice(at, 1);
        save(items);
        return on;
      },
      contains: function (name) { return list().indexOf(String(name)) >= 0; },
      replace: function (before, after) {
        var items = list(), at = items.indexOf(String(before));
        if (at < 0) return false;
        items[at] = String(after); save(items); return true;
      },
      item: function (i) { return list()[i] || null; },
      toString: function () { return el.__attrs.class || ""; }
    };
    Object.defineProperty(api, "length", { get: function () { return list().length; } });
    Object.defineProperty(api, "value", { get: function () { return el.__attrs.class || ""; } });
    el.__class = api;
    return api;
  } });
  Object.defineProperty(AElement.prototype, "style", { get: function () {
    var el = this;
    if (el.__style) return el.__style;
    function read(name) {
      var parts = String(el.__attrs.style || "").split(";");
      for (var i = 0; i < parts.length; i++) {
        var at = parts[i].indexOf(":");
        if (at < 0) continue;
        if (parts[i].slice(0, at).trim() === name) return parts[i].slice(at + 1).trim();
      }
      return "";
    }
    function write(name, value) {
      var parts = String(el.__attrs.style || "").split(";"), found = false;
      for (var i = 0; i < parts.length; i++) {
        var at = parts[i].indexOf(":");
        if (at < 0) continue;
        if (parts[i].slice(0, at).trim() === name) { parts[i] = (value === "" || value == null) ? "" : name + ":" + value; found = true; break; }
      }
      if (!found && value !== "" && value != null) parts.push(name + ":" + value);
      var kept = [];
      for (var j = 0; j < parts.length; j++) if (parts[j].trim()) kept.push(parts[j].trim());
      el.__attrs.style = kept.join(";");
    }
    var cache = {};
    for (var i = 0; i < STYLE_PROPS.length; i++) {
      (function (prop) {
        var dashed = prop.replace(/[A-Z]/g, function (m) { return "-" + m.toLowerCase(); });
        Object.defineProperty(cache, prop, { get: function () { return read(dashed); }, set: function (v) { write(dashed, v); } });
      })(STYLE_PROPS[i]);
    }
    cache.getPropertyValue = function (name) { return read(String(name).trim()); };
    cache.setProperty = function (name, value) { write(String(name).trim(), value); };
    cache.removeProperty = function (name) { write(String(name).trim(), ""); return ""; };
    Object.defineProperty(cache, "cssText", { get: function () { return el.__attrs.style || ""; }, set: function (v) { el.__attrs.style = String(v || ""); } });
    cache.toString = function () { return el.__attrs.style || ""; };
    el.__style = cache;
    return cache;
  } });
  Object.defineProperty(AElement.prototype, "dataset", { get: function () {
    var el = this;
    if (el.__data) return el.__data;
    function camel(name) { return name.replace(/-([a-z])/g, function (m, c) { return c.toUpperCase(); }); }
    function dashed(name) { return name.replace(/[A-Z]/g, function (m) { return "-" + m.toLowerCase(); }); }
    var view = {};
    for (var key in el.__attrs) if (key.indexOf("data-") === 0) view[camel(key.slice(5))] = el.__attrs[key];
    if (typeof Proxy === "function") {
      view = new Proxy(view, {
        set: function (target, prop, value) { if (typeof prop === "string") el.__attrs["data-" + dashed(prop)] = String(value); target[prop] = String(value); return true; },
        deleteProperty: function (target, prop) { if (typeof prop === "string") delete el.__attrs["data-" + dashed(prop)]; delete target[prop]; return true; }
      });
    }
    el.__data = view;
    return view;
  } });

  AElement.prototype.getAttribute = function (name) {
    var key = String(name).toLowerCase();
    return Object.prototype.hasOwnProperty.call(this.__attrs, key) ? this.__attrs[key] : null;
  };
  AElement.prototype.setAttribute = function (name, value) { this.__attrs[String(name).toLowerCase()] = String(value); };
  AElement.prototype.removeAttribute = function (name) { delete this.__attrs[String(name).toLowerCase()]; };
  AElement.prototype.hasAttribute = function (name) { return Object.prototype.hasOwnProperty.call(this.__attrs, String(name).toLowerCase()); };
  AElement.prototype.toggleAttribute = function (name, force) {
    var key = String(name).toLowerCase();
    var on = force === undefined ? !this.hasAttribute(key) : !!force;
    if (on) this.__attrs[key] = ""; else delete this.__attrs[key];
    return on;
  };

  function zeroRect() {
    return { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON: function () { return {}; } };
  }
  AElement.prototype.getBoundingClientRect = zeroRect;
  AElement.prototype.getClientRects = function () { return [zeroRect()]; };
  AElement.prototype.scroll = function () {};
  AElement.prototype.scrollTo = function () {};
  AElement.prototype.scrollBy = function () {};
  AElement.prototype.focus = function () { document.activeElement = this; };
  AElement.prototype.blur = function () {};
  AElement.prototype.click = function () { this.dispatchEvent(makeEvent("click", this)); };
  AElement.prototype.querySelector = function (sel) { return queryOne(this, sel); };
  AElement.prototype.querySelectorAll = function (sel) { return queryAll(this, sel); };
  AElement.prototype.getElementsByTagName = function (tag) { return byTag(this, tag); };
  AElement.prototype.getElementsByClassName = function (name) { return byClass(this, name); };
  AElement.prototype.matches = function (sel) { return matchesAny(this, sel); };
  AElement.prototype.closest = function (sel) {
    var node = this;
    while (node && node.nodeType === 1) { if (matchesAny(node, sel)) return node; node = node.__parent; }
    return null;
  };
  AElement.prototype.insertAdjacentHTML = function (place, markup) {
    var holder = makeElement("div");
    adoptInto(holder, String(markup || ""));
    var moving = holder.__children.slice();
    for (var i = 0; i < moving.length; i++) {
      var node = moving[i];
      if (place === "beforeend") this.appendChild(node);
      else if (place === "afterbegin") this.insertBefore(node, this.__children[0] || null);
      else if (place === "beforebegin" && this.__parent) this.__parent.insertBefore(node, this);
      else if (this.__parent) this.__parent.insertBefore(node, this.nextSibling);
    }
  };
  AElement.prototype.insertAdjacentElement = function (place, node) {
    if (!node) return null;
    if (place === "beforeend") this.appendChild(node);
    else if (place === "afterbegin") this.insertBefore(node, this.__children[0] || null);
    else if (place === "beforebegin" && this.__parent) this.__parent.insertBefore(node, this);
    else if (this.__parent) this.__parent.insertBefore(node, this.nextSibling);
    return node;
  };
  AElement.prototype.replaceChildren = function () {
    this.__children.length = 0;
    for (var i = 0; i < arguments.length; i++) {
      var a = arguments[i];
      this.appendChild(typeof a === "string" ? makeText(a) : a);
    }
  };

  // ---------- selectors: tag, #id, .class, [attr=v], `a b`, `a > b`, lists ----------
  function parseSimple(text) {
    var want = { tag: null, id: null, classes: [], attrs: [] };
    // A bare tag name ("p", "div.card") is the one part the scan below does not
    // match, so read it off the front before looking for the rest.
    var head = /^([A-Za-z][A-Za-z0-9_-]*)/.exec(text);
    var re = /([#.])([A-Za-z0-9_-]+)|(\*)([A-Za-z0-9_-]+)|\[([A-Za-z0-9_-]+)(?:([~^$*|]?=)\s*"?([^\]"]*)"?)?\]/g;
    var m;
    while ((m = re.exec(text))) {
      if (m[5]) {
        var name = m[5].toLowerCase(), expected = m[6] ? m[7] : null;
        want.attrs.push([name, expected]);
      } else if (m[1] === "#") want.id = m[2];
      else if (m[1] === ".") want.classes.push(m[2]);
      else if (m[3] === "*") { if (m[4]) want.tag = m[4].toLowerCase(); }
    }
    if (!want.tag && head) want.tag = head[1].toLowerCase();
    return want;
  }
  function parseChain(sel) {
    var raw = String(sel).replace(/\s+/g, " ").replace(/\s*>\s*/g, " > ").trim();
    if (!raw) return [];
    var toks = raw.split(" "), chain = [], comb = " ";
    for (var i = 0; i < toks.length; i++) {
      if (toks[i] === ">") { comb = ">"; continue; }
      chain.push({ s: parseSimple(toks[i]), c: comb });
      comb = " ";
    }
    return chain;
  }
  function simpleMatches(el, want) {
    if (want.tag && el.__tag !== want.tag) return false;
    if (want.id && el.__attrs.id !== want.id) return false;
    for (var i = 0; i < want.classes.length; i++) {
      var raw = " " + (el.__attrs.class || "") + " ";
      if (raw.indexOf(" " + want.classes[i] + " ") < 0) return false;
    }
    for (var j = 0; j < want.attrs.length; j++) {
      var name = want.attrs[j][0], expected = want.attrs[j][1];
      var actual = Object.prototype.hasOwnProperty.call(el.__attrs, name) ? el.__attrs[name] : undefined;
      if (expected === null) { if (actual === undefined) return false; }
      else if (actual === undefined || String(actual) !== String(expected)) return false;
    }
    return true;
  }
  function matchChain(el, chain, at) {
    if (at < 0) return true;
    var step = chain[at];
    if (step.c === ">") {
      var p = el && el.__parent;
      return !!(p && p.nodeType === 1 && simpleMatches(el, step.s) && matchChain(p, chain, at - 1));
    }
    // The last part of a selector names the element itself; only the parts to
    // its left may be satisfied by one of its ancestors.
    if (at === chain.length - 1) {
      return !!(el && el.nodeType === 1 && simpleMatches(el, step.s) && matchChain(el.__parent, chain, at - 1));
    }
    var node = el;
    while (node && node.nodeType === 1) {
      if (simpleMatches(node, step.s) && matchChain(node.__parent, chain, at - 1)) return true;
      node = node.__parent;
    }
    return false;
  }
  function matchesAny(el, sel) {
    var groups = String(sel).split(",");
    for (var i = 0; i < groups.length; i++) {
      var chain = parseChain(groups[i]);
      if (chain.length && matchChain(el, chain, chain.length - 1)) return true;
    }
    return false;
  }
  function walk(el, visit) {
    for (var i = 0; i < el.__children.length; i++) {
      var kid = el.__children[i];
      if (kid.nodeType === 1) { visit(kid); walk(kid, visit); }
    }
  }
  function queryAll(scope, sel) {
    var found = [];
    function test(el) { if (matchesAny(el, sel) && found.indexOf(el) < 0) found.push(el); }
    if (scope.nodeType === 9) test(scope.documentElement);
    walk(scope.nodeType === 9 ? scope.documentElement : scope, test);
    return found;
  }
  function queryOne(scope, sel) { var found = queryAll(scope, sel); return found.length ? found[0] : null; }
  function byTag(scope, tag) {
    var want = String(tag).toLowerCase(), found = [];
    function test(el) { if (want === "*" || el.__tag === want) found.push(el); }
    if (want === "*" || want === scope.__tag) test(scope);
    walk(scope.nodeType === 9 ? scope.documentElement : scope, test);
    return found;
  }
  function byClass(scope, name) {
    var want = String(name).trim(), found = [];
    walk(scope.nodeType === 9 ? scope.documentElement : scope, function (el) {
      var raw = " " + (el.__attrs.class || "") + " ";
      if (raw.indexOf(" " + want + " ") >= 0) found.push(el);
    });
    return found;
  }

  // ---------- tree in, tree out ----------
  function adopt(json, parent) {
    if (json.t === "t") { var tx = makeText(json.v); tx.__parent = parent; return tx; }
    if (json.t === "c") { var cm = makeComment(json.v); cm.__parent = parent; return cm; }
    var el = makeElement(json.tag);
    var attrs = json.a || [];
    for (var i = 0; i < attrs.length; i++) el.__attrs[String(attrs[i][0])] = attrs[i][1];
    var kids = json.c || [];
    for (var j = 0; j < kids.length; j++) el.__children.push(adopt(kids[j], el));
    el.__parent = parent;
    return el;
  }
  function adoptInto(el, markup) {
    if (!markup) return;
    var parsed = JSON.parse(parseFragment(markup));
    var first = el.__children.length;
    for (var i = 0; i < parsed.length; i++) el.__children.push(adopt(parsed[i], el));
    // Markup a page hands in can contain tags another script registered, so
    // those become their class instances before the tree is painted.
    upgradeSubtree(el);
    if (anyCustom) for (var j = first; j < el.__children.length; j++) attach(el.__children[j]);
  }
  function ser(node) {
    if (node.nodeType === 3) return { t: "t", v: node.__text };
    if (node.nodeType === 8) return { t: "c", v: node.__text };
    var attrs = [];
    for (var key in node.__attrs) attrs.push([key, node.__attrs[key]]);
    var kids = [];
    // Two kinds of children never reach the painter: the markup inside a
    // `<template>` (it is inert until stamped) and nothing else. What an element
    // stamped into a shadow tree does have to, so shadow children flatten in
    // after the host's own children; slot distribution is not attempted and an
    // unassigned `<slot>` simply stays empty.
    var list = node.__children;
    if (node.__tag === "template") list = [];
    else if (node.shadowRoot) list = node.__children.concat(node.shadowRoot.__children);
    for (var i = 0; i < list.length; i++) kids.push(ser(list[i]));
    return { t: "e", tag: node.__tag, a: attrs, c: kids };
  }

  var root = adopt(JSON.parse(String(globalThis.__aetherDomJson || '{"t":"e","tag":"html","a":[],"c":[]}')), null);

  // ---------- document ----------
  var document = { nodeType: 9, nodeName: "#document", __children: [root], __parent: null, __ev: {}, __write: "",
    readyState: "loading", activeElement: null, hidden: false, visibilityState: "visible",
    fullscreenElement: null, characterSet: "UTF-8", compatMode: "CSS1Compat", referrer: "", documentElement: root };
  document.__proto__ = ANode.prototype;
  // The document is the root of the tree, so `documentElement.parentNode` and
  // `getRootNode()` end there the way they do in a browser.
  root.__parent = document;

  function firstOf(tag) {
    if (root.__tag === tag) return root;
    var found = null;
    walk(root, function (el) { if (!found && el.__tag === tag) found = el; });
    return found;
  }
  Object.defineProperty(document, "head", { get: function () {
    var found = firstOf("head");
    if (!found) { found = makeElement("head"); root.insertBefore(found, root.__children[0] || null); }
    return found;
  } });
  Object.defineProperty(document, "body", {
    get: function () {
      var found = firstOf("body");
      if (!found) { found = makeElement("body"); root.appendChild(found); }
      return found;
    },
    set: function (value) { var old = firstOf("body"); if (old) old.remove(); if (value) root.appendChild(value); }
  });
  Object.defineProperty(document, "title", {
    get: function () { var t = firstOf("title"); return t ? t.textContent : ""; },
    set: function (v) {
      var t = firstOf("title");
      if (!t) { t = makeElement("title"); document.head.appendChild(t); }
      t.textContent = String(v);
    }
  });
  Object.defineProperty(document, "cookie", {
    get: function () { return cookies; },
    set: function (v) { var pair = String(v).split(";")[0]; cookies = cookies ? cookies + "; " + pair : pair; }
  });
  document.createElement = function (tag) { return buildElement(tag); };
  document.createElementNS = function (ns, tag) { return buildElement(tag); };
  document.createTextNode = function (text) { return makeText(text); };
  document.createComment = function (text) { return makeComment(text); };
  document.createDocumentFragment = function () { return new AFragment(); };
  document.createAttribute = function (name) { return { name: String(name), value: "" }; };
  document.getElementById = function (id) {
    var want = String(id), found = null;
    function test(el) { if (!found && el.__attrs.id === want) found = el; }
    test(root);
    walk(root, test);
    return found;
  };
  document.getElementsByTagName = function (tag) { return byTag(document, tag); };
  document.getElementsByClassName = function (name) { return byClass(document, name); };
  document.getElementsByName = function (name) {
    var want = String(name), found = [];
    walk(root, function (el) { if (el.__attrs.name === want) found.push(el); });
    return found;
  };
  document.getElementsByTagNameNS = document.getElementsByTagName;
  document.querySelector = function (sel) { return queryOne(document, sel); };
  document.querySelectorAll = function (sel) { return queryAll(document, sel); };
  document.write = function () { for (var i = 0; i < arguments.length; i++) document.__write += String(arguments[i]); };
  document.writeln = function () { for (var i = 0; i < arguments.length; i++) document.__write += String(arguments[i]) + "\n"; };
  document.open = function () { document.__write = ""; };
  document.close = function () {
    if (!document.__write) return;
    adoptInto(document.body, document.__write);
    document.__write = "";
  };
  document.hasFocus = function () { return true; };
  document.elementFromPoint = function () { return null; };
  document.getSelection = function () { return { toString: function () { return ""; }, removeAllRanges: function () {}, addRange: function () {} }; };
  document.execCommand = function () { return false; };
  document.exitFullscreen = function () { return Promise.resolve(); };
  document.fonts = { ready: Promise.resolve(), load: function () { return Promise.resolve([]); }, check: function () { return true; }, add: function () {}, status: "loaded" };

  // ---------- location ----------
  // One parser for every url the page reads. `protocol` keeps the standard
  // "https:" shape pages compare against; `origin` is the scheme + host pair.
  function splitUrl(href) {
    var raw = String(href || ""), rest = raw, hash = "", search = "";
    var cut = rest.indexOf("#");
    if (cut >= 0) { hash = rest.slice(cut); rest = rest.slice(0, cut); }
    cut = rest.indexOf("?");
    if (cut >= 0) { search = rest.slice(cut); rest = rest.slice(0, cut); }
    var scheme = rest.indexOf("://"), protocol = "", body = rest;
    if (scheme >= 0) {
      protocol = rest.slice(0, scheme) + ":";
      body = rest.slice(scheme + 3);
    } else if (/^[A-Za-z][A-Za-z0-9+.-]*:/.test(rest)) {
      var colon = rest.indexOf(":");
      return { href: raw, protocol: rest.slice(0, colon + 1), host: "", hostname: "", port: "",
               pathname: rest.slice(colon + 1), search: search, hash: hash, origin: "null" };
    }
    var slash = body.indexOf("/");
    var authority = slash >= 0 ? body.slice(0, slash) : body;
    var pathname = slash >= 0 ? body.slice(slash) : "";
    var port = "", host = authority;
    if (authority.indexOf("[") < 0) {
      var hostColon = authority.lastIndexOf(":");
      if (hostColon >= 0) { port = authority.slice(hostColon + 1); host = authority.slice(0, hostColon); }
    }
    host = host.toLowerCase();
    var fullHost = port ? host + ":" + port : host;
    return {
      href: raw, protocol: protocol, host: fullHost, hostname: host, port: port, pathname: pathname,
      search: search, hash: hash,
      origin: protocol && fullHost ? protocol + "//" + fullHost : "null"
    };
  }
  var currentUrl = PAGE_URL;
  var location = {};
  function part(name) { return splitUrl(currentUrl)[name]; }
  function definePart(name) {
    Object.defineProperty(location, name, {
      get: function () { return part(name); },
      configurable: true,
      enumerable: true
    });
  }
  Object.defineProperty(location, "href", {
    get: function () { return currentUrl; },
    set: function (v) { navigation = String(v); currentUrl = String(v); },
    configurable: true,
    enumerable: true
  });
  definePart("protocol");
  definePart("host");
  definePart("hostname");
  definePart("port");
  definePart("pathname");
  definePart("search");
  definePart("hash");
  definePart("origin");
  location.toString = function () { return currentUrl; };
  location.assign = function (url) { navigation = String(url); currentUrl = String(url); };
  location.replace = function (url) { navigation = String(url); currentUrl = String(url); };
  location.reload = function () { navigation = currentUrl; };
  try {
    Object.defineProperty(globalThis, "location", {
      get: function () { return location; },
      set: function (v) { navigation = String(v); currentUrl = String(v); },
      configurable: true
    });
  } catch (e) { globalThis.location = location; }

  function SearchParams(search) {
    var pairs = [];
    String(search || "").replace(/^\?/, "").split("&").forEach(function (kv) {
      if (!kv) return;
      var at = kv.indexOf("=");
      if (at < 0) pairs.push([decode(kv), ""]);
      else pairs.push([decode(kv.slice(0, at)), decode(kv.slice(at + 1))]);
    });
    function decode(s) { try { return decodeURIComponent(String(s).replace(/\+/g, " ")); } catch (e) { return String(s); } }
    this.get = function (k) { for (var i = 0; i < pairs.length; i++) if (pairs[i][0] === String(k)) return pairs[i][1]; return null; };
    this.getAll = function (k) { var out = []; for (var i = 0; i < pairs.length; i++) if (pairs[i][0] === String(k)) out.push(pairs[i][1]); return out; };
    this.has = function (k) { return this.get(k) !== null; };
    this.set = function (k, v) { for (var i = 0; i < pairs.length; i++) if (pairs[i][0] === String(k)) { pairs[i][1] = String(v); return; } pairs.push([String(k), String(v)]); };
    this.append = function (k, v) { pairs.push([String(k), String(v)]); };
    this.delete = function (k) { for (var i = pairs.length - 1; i >= 0; i--) if (pairs[i][0] === String(k)) pairs.splice(i, 1); };
    this.keys = function () { return pairs.map(function (p) { return p[0]; }); };
    this.values = function () { return pairs.map(function (p) { return p[1]; }); };
    this.toString = function () { return pairs.map(function (p) { return encodeURIComponent(p[0]) + "=" + encodeURIComponent(p[1]); }).join("&"); };
  }
  function AUrl(href) {
    var p = splitUrl(href);
    this.protocol = p.protocol; this.host = p.host; this.hostname = p.hostname; this.port = p.port;
    this.pathname = p.pathname; this.hash = p.hash; this.origin = p.origin;
    this.searchParams = new SearchParams(p.search);
    var self = this;
    Object.defineProperty(this, "href", { get: function () { return self.protocol + "//" + self.host + self.pathname + (self.searchParams.toString() ? "?" + self.searchParams.toString() : "") + self.hash; } });
    Object.defineProperty(this, "search", { get: function () { var s = self.searchParams.toString(); return s ? "?" + s : ""; } });
    this.toString = function () { return this.href; };
  }

  // ---------- window ----------
  var window = globalThis;
  window.window = window;
  window.self = window;
  window.top = window;
  window.parent = window;
  window.frames = [];
  window.length = 0;
  window.closed = false;
  window.name = "";
  // Sites gate features on `window.chrome` to tell a Chromium build from a
  // clone that copied only the UA string.
  window.chrome = { app: { isInstalled: false }, runtime: {} };
  window.innerWidth = 1440;
  window.innerHeight = 900;
  window.outerWidth = 1440;
  window.outerHeight = 1000;
  window.devicePixelRatio = 1;
  window.scrollX = 0;
  window.scrollY = 0;
  window.pageXOffset = 0;
  window.pageYOffset = 0;
  window.screen = { width: 1440, height: 900, availWidth: 1440, availHeight: 900, colorDepth: 24, pixelDepth: 24 };
  window.navigator = {
    userAgent: "__CHROME_UA__",
    appVersion: "__CHROME_APP_VERSION__",
    platform: "__NAVIGATOR_PLATFORM__", vendor: "Google Inc.", product: "Gecko", appName: "Netscape",
    userAgentData: { brands: __CHROME_BRANDS__, mobile: false, platform: "Linux" },
    language: "en-US", languages: ["en-US", "en"], onLine: true, cookieEnabled: true,
    doNotTrack: null, hardwareConcurrency: 4, maxTouchPoints: 0, deviceMemory: 8,
    javaEnabled: function () { return false; }, sendBeacon: function () { return false; }, vibrate: function () { return false; }
  };
  window.performance = {
    now: function () { return Date.now() - EPOCH; },
    timeOrigin: EPOCH,
    timing: { navigationStart: EPOCH, domContentLoadedEventStart: EPOCH, domContentLoadedEventEnd: EPOCH, loadEventStart: EPOCH, loadEventEnd: EPOCH },
    navigation: { type: 0, redirectCount: 0 },
    mark: function () {},
    measure: function () {},
    clearMarks: function () {},
    clearMeasures: function () {},
    getEntries: function () { return []; },
    getEntriesByName: function () { return []; },
    getEntriesByType: function () { return []; }
  };
  window.document = document;
  window.addEventListener = ANode.prototype.addEventListener;
  window.removeEventListener = ANode.prototype.removeEventListener;
  window.dispatchEvent = ANode.prototype.dispatchEvent;
  window.getComputedStyle = function () { return { getPropertyValue: function () { return ""; }, length: 0 }; };
  window.matchMedia = function (query) {
    return { media: String(query), matches: false, onchange: null, addListener: function () {}, removeListener: function () {}, addEventListener: function () {}, removeEventListener: function () {}, dispatchEvent: function () { return false; } };
  };
  window.alert = function (m) { log("notice", "alert: " + String(m)); };
  window.confirm = function (m) { log("notice", "confirm: " + String(m)); return false; };
  window.prompt = function (m) { log("notice", "prompt: " + String(m)); return null; };
  window.open = function (url) { if (url) navigation = String(url); return null; };
  window.close = function () {};
  window.focus = function () {};
  window.blur = function () {};
  window.print = function () {};
  window.postMessage = function () {};
  window.requestAnimationFrame = function (cb) { return setTimeout(cb, 16); };
  window.cancelAnimationFrame = function (id) { clearTimeout(id); };
  window.requestIdleCallback = function (cb) { return setTimeout(cb, 1); };
  window.URL = AUrl;
  Object.defineProperty(window, "origin", { get: function () { return location.origin; }, configurable: true });
  function store(name) {
    var box = storages[name] || (storages[name] = {});
    var api = {
      getItem: function (k) { k = String(k); return Object.prototype.hasOwnProperty.call(box, k) ? box[k] : null; },
      setItem: function (k, v) { box[String(k)] = String(v); },
      removeItem: function (k) { delete box[String(k)]; },
      clear: function () { storages[name] = {}; },
      key: function (i) { return Object.keys(box)[i] || null; }
    };
    Object.defineProperty(api, "length", { get: function () { return Object.keys(box).length; } });
    return api;
  }
  window.localStorage = store("local");
  window.sessionStorage = store("session");
  window.history = { length: 1, state: null, pushState: function (s) { this.state = s === undefined ? null : s; }, replaceState: function (s) { this.state = s === undefined ? null : s; }, back: function () {}, forward: function () {}, go: function () {}, scrollRestoration: "auto" };
  window.crypto = { getRandomValues: function (a) { for (var i = 0; i < a.length; i++) a[i] = Math.floor(Math.random() * 256); return a; }, randomUUID: function () { return "00000000-0000-4000-8000-000000000000"; } };
  window.fetch = function () {
    log("warn", "fetch: Aether's engine has no network access yet, so this request did not happen.");
    return Promise.reject(new Error("fetch is unavailable in Aether"));
  };
  function XHR() { this.readyState = 0; this.status = 0; this.responseText = ""; this.response = ""; this.__ev = {}; }
  XHR.prototype.open = function () {};
  XHR.prototype.setRequestHeader = function () {};
  XHR.prototype.abort = function () {};
  XHR.prototype.getAllResponseHeaders = function () { return ""; };
  XHR.prototype.getResponseHeader = function () { return null; };
  XHR.prototype.addEventListener = function (type, handler) {
    if (typeof handler !== "function") return;
    var bag = this.__ev || (this.__ev = {});
    (bag[type] || (bag[type] = [])).push(handler);
  };
  XHR.prototype.send = function () {
    this.status = 0;
    this.readyState = 4;
    var self = this;
    setTimeout(function () {
      var event = makeEvent("error", self);
      if (bag(self)) { var list = self.__ev.error || []; for (var i = 0; i < list.length; i++) { try { list[i](event); } catch (e) { reportError(e); } } }
      if (typeof self.onerror === "function") { try { self.onerror(event); } catch (e) { reportError(e); } }
    }, 0);
    log("warn", "XMLHttpRequest: Aether's engine has no network access yet, so this request did not happen.");
  };
  function bag(x) { return !!x.__ev; }
  window.XMLHttpRequest = XHR;

  var console = {
    log: function () { log("log", textOf(arguments)); },
    info: function () { log("info", textOf(arguments)); },
    warn: function () { log("warn", textOf(arguments)); },
    error: function () { log("error", textOf(arguments)); },
    debug: function () { log("debug", textOf(arguments)); },
    trace: function () { log("debug", textOf(arguments)); },
    dir: function () { log("debug", textOf(arguments)); },
    dirxml: function () { log("debug", textOf(arguments)); },
    table: function () { log("debug", textOf(arguments)); },
    group: function () {}, groupEnd: function () {}, groupCollapsed: function () {},
    assert: function (ok) { if (!ok) log("error", textOf(Array.prototype.slice.call(arguments, 1))); },
    time: function () {}, timeEnd: function () {}, count: function () {}, clear: function () {}
  };
  window.console = console;

  // ---------- the classes a page probes for ----------
  function ctor(name, proto) {
    var fn = function () { throw new TypeError(name + " cannot be constructed here"); };
    fn.prototype = proto;
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    window[name] = fn;
    return fn;
  }
  // An element class a page can extend. `class YtdApp extends HTMLElement`
  // calls super(), which has to initialize the object as an element, so the
  // base runs when new.target is a subclass; only a direct `new HTMLElement()`
  // is refused, which is what a browser does too.
  function elementClass(name, proto) {
    var fn = function () {
      if (new.target && new.target !== fn) { AElement.call(this); return; }
      throw new TypeError(name + " cannot be constructed here");
    };
    fn.prototype = proto;
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    window[name] = fn;
    return fn;
  }

  // ---------- custom elements ----------
  var customDefs = {};
  var anyCustom = false;
  function attachedTo(node) {
    var at = node, hops = 0;
    while (at && hops++ < 4096) {
      if (at === root || at.nodeType === 9) return true;
      at = at.__parent;
    }
    return false;
  }
  function lifecycle(node, name) {
    if (!node || node.nodeType !== 1) return;
    var fn = node[name];
    if (typeof fn === "function") { try { fn.call(node); } catch (e) { reportError(e); } }
  }
  function attach(node) {
    if (!anyCustom || !attachedTo(node)) return;
    lifecycle(node, "connectedCallback");
    for (var i = 0; i < node.__children.length; i++) attach(node.__children[i]);
  }
  function detach(node) {
    if (!anyCustom) return;
    lifecycle(node, "disconnectedCallback");
    for (var i = 0; i < node.__children.length; i++) detach(node.__children[i]);
  }
  // Build the object the class would have built, then move the parsed markup
  // into it: the page keeps one tree, and the element now has the methods and
  // fields its own constructor sets.
  function upgradeInPlace(el, parent, at) {
    var def = customDefs[el.__tag];
    if (!def || el.__upgraded) return el;
    var built;
    try { built = new def.ctor(); }
    catch (e) { reportError(e, el.__tag); return el; }
    built.__tag = el.__tag;
    if (!built.__attrs) built.__attrs = {};
    for (var key in el.__attrs) built.__attrs[key] = el.__attrs[key];
    built.__children = el.__children || [];
    for (var i = 0; i < built.__children.length; i++) built.__children[i].__parent = built;
    built.__upgraded = true;
    parent.__children[at] = built;
    built.__parent = parent;
    el.__parent = null;
    el.__children = [];
    return built;
  }
  function upgradeSubtree(node) {
    if (!anyCustom) return;
    for (var i = 0; i < node.__children.length; i++) {
      var kid = node.__children[i];
      if (kid.nodeType !== 1) continue;
      if (customDefs[kid.__tag]) kid = upgradeInPlace(kid, node, i);
      upgradeSubtree(kid);
    }
  }
  function buildElement(tag) {
    var name = String(tag).toLowerCase();
    if (customDefs[name]) {
      try {
        var inst = new customDefs[name].ctor();
        inst.__tag = name;
        if (!inst.__attrs) inst.__attrs = {};
        if (!inst.__children) inst.__children = [];
        inst.__upgraded = true;
        bumpNodes(1);
        return inst;
      } catch (e) {
        reportError(e);
      }
    }
    return makeElement(tag);
  }
  window.customElements = {
    define: function (tag, Ctor, options) {
      var name = String(tag).toLowerCase();
      if (customDefs[name]) throw new Error(name + " is already defined");
      if (typeof Ctor !== "function") throw new TypeError(name + " needs a constructor");
      customDefs[name] = { ctor: Ctor, observed: (options && options.observedAttributes) || [] };
      anyCustom = true;
      upgradeSubtree(root);
      if (attachedTo(root)) {
        var found = [];
        (function gather(node) {
          for (var i = 0; i < node.__children.length; i++) {
            var kid = node.__children[i];
            if (kid.nodeType === 1) { if (kid.__tag === name) found.push(kid); gather(kid); }
          }
        })(root);
        for (var j = 0; j < found.length; j++) attach(found[j]);
      }
    },
    get: function (tag) { var def = customDefs[String(tag).toLowerCase()]; return def ? def.ctor : undefined; },
    getName: function (Ctor) {
      for (var name in customDefs) if (customDefs[name].ctor === Ctor) return name;
      return null;
    },
    whenDefined: function (tag) {
      var def = customDefs[String(tag).toLowerCase()];
      return Promise.resolve(def ? def.ctor : undefined);
    },
    undefine: function (tag) { delete customDefs[String(tag).toLowerCase()]; }
  };

  ctor("Node", ANode.prototype);
  elementClass("Element", AElement.prototype);
  ctor("Text", AText.prototype);
  ctor("Comment", AComment.prototype);
  ctor("DocumentFragment", AFragment.prototype);
  // ShadyDOM walks this whole family by name and throws on a member it cannot
  // find, so the two rarer classes have to exist even though no page can
  // construct them.
  plainClass("CDATASection", Object.create(AText.prototype));
  plainClass("ProcessingInstruction", Object.create(AText.prototype));
  window.Node.TEXT_NODE = 3;
  window.Node.ELEMENT_NODE = 1;
  window.Node.COMMENT_NODE = 8;
  window.Node.DOCUMENT_NODE = 9;
  window.Node.FRAGMENT_NODE = 11;
  function AEvent(type, options) {
    this.type = String(type);
    this.bubbles = !!(options && options.bubbles);
    this.cancelable = !!(options && options.cancelable);
    this.target = null;
    this.currentTarget = null;
    this.defaultPrevented = false;
    this.timeStamp = Date.now();
  }
  AEvent.prototype.preventDefault = function () { this.defaultPrevented = true; };
  AEvent.prototype.stopPropagation = function () { this.__stopped = true; };
  AEvent.prototype.stopImmediatePropagation = function () { this.__stopped = true; };
  function ACustomEvent(type, options) {
    AEvent.call(this, type, options);
    this.detail = options && options.detail;
  }
  ACustomEvent.prototype = Object.create(AEvent.prototype);
  ACustomEvent.prototype.constructor = ACustomEvent;
  // Pages build events to dispatch them, so these have to be constructible;
  // Node and Element above stay unconstructible because browsers throw for
  // those too.
  construct("Event", AEvent.prototype);
  construct("CustomEvent", ACustomEvent.prototype);
  function eventClass(name, parent, extra) {
    function Child(type, options) {
      parent.call(this, type, options);
      var defaults = extra(type, options);
      for (var key in defaults) this[key] = defaults[key];
    }
    Child.prototype = Object.create(parent.prototype);
    Child.prototype.constructor = Child;
    Object.defineProperty(Child, "name", { value: name, configurable: true });
    window[name] = Child;
    return Child;
  }
  var num = function (options, key, fallback) {
    return options && options[key] !== undefined ? Number(options[key]) : fallback;
  };
  eventClass("UIEvent", AEvent, function (type, options) {
    return { detail: num(options, "detail", 0), view: (options && options.view) || window };
  });
  eventClass("MouseEvent", window.UIEvent, function (type, options) {
    return { clientX: num(options, "clientX", 0), clientY: num(options, "clientY", 0),
             screenX: num(options, "screenX", 0), screenY: num(options, "screenY", 0),
             pageX: num(options, "pageX", 0), pageY: num(options, "pageY", 0),
             button: num(options, "button", 0), buttons: num(options, "buttons", 0),
             relatedTarget: (options && options.relatedTarget) || null,
             ctrlKey: !!(options && options.ctrlKey), shiftKey: !!(options && options.shiftKey),
             altKey: !!(options && options.altKey), metaKey: !!(options && options.metaKey) };
  });
  eventClass("PointerEvent", window.MouseEvent, function (type, options) {
    return { pointerId: num(options, "pointerId", 1), pointerType: (options && options.pointerType) || "mouse",
             isPrimary: options ? options.isPrimary !== false : true, width: 1, height: 1, pressure: 0 };
  });
  eventClass("KeyboardEvent", window.UIEvent, function (type, options) {
    return { key: (options && options.key) || "", code: (options && options.code) || "",
             keyCode: num(options, "keyCode", 0), charCode: num(options, "charCode", 0),
             which: num(options, "which", 0), repeat: !!(options && options.repeat),
             ctrlKey: !!(options && options.ctrlKey), shiftKey: !!(options && options.shiftKey),
             altKey: !!(options && options.altKey), metaKey: !!(options && options.metaKey) };
  });
  eventClass("FocusEvent", window.UIEvent, function (type, options) {
    return { relatedTarget: (options && options.relatedTarget) || null };
  });
  eventClass("TouchEvent", window.UIEvent, function (type, options) {
    return { touches: (options && options.touches) || [], targetTouches: (options && options.targetTouches) || [],
             changedTouches: (options && options.changedTouches) || [], altKey: false, ctrlKey: false };
  });
  eventClass("InputEvent", window.UIEvent, function (type, options) {
    return { data: (options && options.data) || null, inputType: (options && options.inputType) || "insertText",
             isComposing: !!(options && options.isComposing), dataTransfer: null };
  });
  eventClass("WheelEvent", window.MouseEvent, function (type, options) {
    return { deltaX: num(options, "deltaX", 0), deltaY: num(options, "deltaY", 0),
             deltaZ: num(options, "deltaZ", 0), deltaMode: num(options, "deltaMode", 0) };
  });
  eventClass("ProgressEvent", AEvent, function () { return { lengthComputable: false, loaded: 0, total: 0 }; });
  eventClass("ErrorEvent", AEvent, function (type, options) {
    return { message: (options && options.message) || "", filename: (options && options.filename) || "",
             lineno: num(options, "lineno", 0), colno: num(options, "colno", 0),
             error: options && options.error !== undefined ? options.error : null };
  });
  eventClass("AnimationEvent", AEvent, function (type, options) {
    return { animationName: (options && options.animationName) || "", elapsedTime: 0,
             pseudoElement: (options && options.pseudoElement) || "" };
  });
  eventClass("TransitionEvent", AEvent, function (type, options) {
    return { propertyName: (options && options.propertyName) || "", elapsedTime: 0 };
  });
  eventClass("StorageEvent", AEvent, function (type, options) {
    return { key: null, oldValue: null, newValue: null, url: "", storageArea: null };
  });
  plainClass("HashChangeEvent", Object.create(AEvent.prototype));
  plainClass("PopStateEvent", Object.create(AEvent.prototype));
  // Constructible, so `new MutationObserver(cb)` stops throwing, but records
  // are never delivered: a page that waits for a mutation never gets one, and
  // that is recorded instead of pretended away.
  function AObserver(callback) {
    if (typeof callback !== "function") throw new TypeError("observer needs a callback");
    this.__callback = callback;
    this.__targets = [];
  }
  AObserver.prototype.observe = function (target) { this.__targets.push(target); };
  AObserver.prototype.unobserve = function () {};
  AObserver.prototype.disconnect = function () { this.__targets.length = 0; };
  AObserver.prototype.takeRecords = function () { return []; };
  function construct(name, proto) {
    var fn = proto.constructor;
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    window[name] = fn;
  }
  construct("MutationObserver", AObserver.prototype);
  construct("IntersectionObserver", AObserver.prototype);
  construct("ResizeObserver", AObserver.prototype);
  construct("PerformanceObserver", AObserver.prototype);
  window.IntersectionObserverEntry = function () {};
  window.MutationObserver.supportedEntryTypes = ["childList", "attributes", "characterData"];
  AElement.prototype.shadowRoot = null;
  // Slots are read but not distributed, so a page can ask where an element went
  // without the answer changing how it is painted.
  AElement.prototype.assignedSlot = null;
  Object.defineProperty(AElement.prototype, "slot", {
    get: function () { return this.__attrs.slot || ""; },
    set: function (value) { this.__attrs.slot = String(value); },
    configurable: true
  });
  AElement.prototype.offsetTop = 0;
  AElement.prototype.offsetLeft = 0;
  AElement.prototype.offsetWidth = 0;
  AElement.prototype.offsetHeight = 0;
  AElement.prototype.clientWidth = 0;
  AElement.prototype.clientHeight = 0;
  AElement.prototype.scrollTop = 0;
  AElement.prototype.scrollLeft = 0;
  window.queueMicrotask = function (cb) { Promise.resolve().then(function () { try { cb(); } catch (e) { reportError(e); } }); };
  window.btoa = function (input) {
    var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    var str = String(input), out = "";
    for (var i = 0; i < str.length; i += 3) {
      var c0 = str.charCodeAt(i), c1 = str.charCodeAt(i + 1), c2 = str.charCodeAt(i + 2);
      out += chars[c0 >> 2];
      out += chars[((c0 & 3) << 4) | (isNaN(c1) ? 0 : c1 >> 4)];
      out += isNaN(c1) ? "=" : chars[((c1 & 15) << 2) | (isNaN(c2) ? 0 : c2 >> 6)];
      out += isNaN(c2) ? "=" : chars[c2 & 63];
    }
    return out;
  };
  window.atob = function (input) {
    var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    var str = String(input).replace(/\s/g, "").replace(/=+$/, ""), out = "";
    for (var i = 0; i < str.length; i += 4) {
      var c0 = chars.indexOf(str[i]), c1 = chars.indexOf(str[i + 1]), c2 = chars.indexOf(str[i + 2]), c3 = chars.indexOf(str[i + 3]);
      out += String.fromCharCode((c0 << 2) | (c1 >> 4));
      if (c2 >= 0) out += String.fromCharCode(((c1 & 15) << 4) | (c2 >> 2));
      if (c3 >= 0) out += String.fromCharCode(((c2 & 3) << 6) | c3);
    }
    return out;
  };

  // ---------- animations ----------
  // A site's Web Animations polyfill installs itself only when these are
  // missing, and its setup throws when it half-installs. Nothing here
  // interpolates a style: an animation reports that it finished rather than
  // pretending to run.
  var timelineStart = Date.now();
  var liveAnimations = [];
  function AAnimation(effect) {
    var self = this;
    this.effect = effect === undefined ? null : effect;
    this.id = "";
    this.playState = "idle";
    this.pending = false;
    this.playbackRate = 1;
    this.currentTime = 0;
    this.startTime = null;
    this.finishTime = null;
    this.onfinish = null;
    this.oncancel = null;
    this.ready = Promise.resolve(this);
    this.finished = new Promise(function (resolve) { self.__finish = resolve; });
  }
  AAnimation.prototype.__settle = function (state, handler) {
    this.playState = state;
    liveAnimations = liveAnimations.filter(function (a) { return a !== this; }, this);
    if (typeof this.__finish === "function") this.__finish(this);
    if (typeof this[handler] === "function") {
      try { this[handler]({ type: state, target: this, currentTarget: this }); } catch (e) { reportError(e); }
    }
  };
  AAnimation.prototype.play = function () {
    if (liveAnimations.indexOf(this) < 0) liveAnimations.push(this);
    var self = this;
    this.playState = "running";
    setTimeout(function () { self.__settle("finished", "onfinish"); }, 0);
    return Promise.resolve();
  };
  AAnimation.prototype.resume = AAnimation.prototype.play;
  AAnimation.prototype.reverse = AAnimation.prototype.play;
  AAnimation.prototype.updatePlaybackRate = function (rate) {
    this.playbackRate = Number(rate) || 1;
    return Promise.resolve();
  };
  AAnimation.prototype.cancel = function () { this.__settle("idle", "oncancel"); };
  AAnimation.prototype.finish = function () { this.__settle("finished", "onfinish"); };
  AAnimation.prototype.commitStyles = function () { return false; };
  AAnimation.prototype.persist = function () {};
  // The internal names a site's Web Animations polyfill drives an animation
  // with. They move the handle's state; they do not interpolate anything.
  AAnimation.prototype._wrapper = null;
  AAnimation.prototype._isGroup = false;
  AAnimation.prototype._pause = function () { this.playState = "paused"; };
  AAnimation.prototype._resume = function () { this.playState = "running"; };
  AAnimation.prototype._cancel = function () { this.__settle("idle", "oncancel"); };
  AAnimation.prototype._finish = function () { this.__settle("finished", "onfinish"); };
  AAnimation.prototype._rebaseEffect = function () {};
  AAnimation.prototype._destructor = function () { this.cancel(); };
  plainClass("Animation", AAnimation.prototype);
  document.timeline = {
    now: function () { return Date.now() - timelineStart; },
    currentTime: 0,
    duration: null,
    source: null,
    play: function (effect) { var a = new AAnimation(effect); a.play(); return a; },
    _play: function (effect) {
      var a = new AAnimation(effect);
      a.source = effect;
      a._wrapper = null;
      a._isGroup = false;
      liveAnimations.push(a);
      a.playState = "running";
      var self = a;
      setTimeout(function () { self.__settle("finished", "onfinish"); }, 0);
      return a;
    },
    _pause: function (a) { if (a && a._pause) a._pause(); },
    _cancel: function (a) { if (a && a._cancel) a._cancel(); },
    _finish: function (a) { if (a && a._finish) a._finish(); },
    _tick: function () {},
    _updateCurrentTime: function (t) { this.currentTime = Number(t) || 0; },
    getAnimations: function () { return liveAnimations.slice(); }
  };
  document.getAnimations = function () { return liveAnimations.slice(); };
  window.AnimationTimeline = function () {};
  window.AnimationTimeline.prototype = Object.create(Object.prototype);
  window.EffectManager = function () {};

  // ---------- class aliases, NodeFilter, and the small helpers ----------
  // A page that writes `el instanceof HTMLElement` or `NodeFilter.FILTER_ACCEPT`
  // is not doing anything unusual, and before this a missing name threw
  // ReferenceError and stopped the whole script. Everything here is a real
  // shape with honest behaviour: no records, no ranges, no network.
  function plainClass(name, proto) {
    var fn = function () { throw new TypeError(name + " cannot be constructed here"); };
    fn.prototype = proto;
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    window[name] = fn;
    return fn;
  }
  // Every node the parser builds is an AElement, so all the HTML classes share
  // that prototype and test true. SVG keeps a prototype of its own so an HTML
  // element does not test true for SVGElement the way it would in a browser.
  var SVG_PROTO = Object.create(AElement.prototype);
  elementClass("SVGElement", SVG_PROTO);
  elementClass("SVGSVGElement", SVG_PROTO);
  elementClass("MathMLElement", Object.create(AElement.prototype));
  ["HTMLElement", "HTMLDivElement", "HTMLSpanElement", "HTMLAnchorElement", "HTMLImageElement",
   "HTMLButtonElement", "HTMLInputElement", "HTMLFormElement", "HTMLLabelElement",
   "HTMLUListElement", "HTMLOListElement", "HTMLLIElement", "HTMLParagraphElement",
   "HTMLHeadingElement", "HTMLIFrameElement", "HTMLScriptElement", "HTMLStyleElement",
   "HTMLLinkElement", "HTMLMetaElement", "HTMLTemplateElement", "HTMLSlotElement",
   "HTMLCanvasElement", "HTMLVideoElement", "HTMLAudioElement", "HTMLSourceElement",
   "HTMLPictureElement", "HTMLTableElement", "HTMLTableCellElement", "HTMLTableRowElement",
   "HTMLTextAreaElement", "HTMLSelectElement", "HTMLOptionElement", "HTMLUnknownElement",
   "EventTarget"]
    .forEach(function (name) { elementClass(name, AElement.prototype); });
  // The remaining names a page tests for. Each one is the shape of what it
  // wraps here, not a claim that the feature works: a ShadowRoot is an element,
  // a DOMException carries a message.
  plainClass("Document", ANode.prototype);
  // `window instanceof Window` has to hold and a polyfill patches
  // Window.prototype, so the global gets its own prototype object: pointing
  // Window at Object.prototype would let that patch write through the whole
  // engine.
  var WINDOW_PROTO = Object.create(Object.prototype);
  plainClass("Window", WINDOW_PROTO);
  Object.setPrototypeOf(globalThis, WINDOW_PROTO);
  plainClass("DOMRect", Object.prototype);
  plainClass("DOMRectReadOnly", Object.prototype);
  plainClass("DOMStringList", Object.prototype);
  plainClass("DOMTokenList", Object.prototype);
  plainClass("CSSStyleDeclaration", Object.prototype);
  plainClass("XMLDocument", ANode.prototype);
  plainClass("DocumentType", Object.prototype);
  plainClass("NamedNodeMap", Object.prototype);
  plainClass("NodeList", Object.prototype);
  plainClass("HTMLCollection", Object.prototype);
  plainClass("CharacterData", Object.prototype);
  plainClass("DOMImplementation", Object.prototype);
  plainClass("XPathEvaluator", Object.prototype);
  plainClass("XPathExpression", Object.prototype);
  plainClass("MediaSource", Object.prototype);
  plainClass("SourceBuffer", Object.prototype);
  plainClass("IDBKeyRange", Object.prototype);
  plainClass("ImageData", Object.prototype);
  plainClass("CanvasRenderingContext2D", Object.prototype);
  plainClass("CSSMediaRule", Object.prototype);
  plainClass("CSSSupportsRule", Object.prototype);
  plainClass("CSSRule", Object.prototype);
  plainClass("CSSStyleRule", Object.prototype);
  plainClass("MediaQueryList", Object.prototype);
  eventClass("DragEvent", window.MouseEvent, function (type, options) {
    return { dataTransfer: (options && options.dataTransfer) || null,
             dragImage: null, data: null, items: [], files: [] };
  });
  eventClass("PromiseRejectionEvent", AEvent, function (type, options) {
    return { reason: options && options.reason, promise: options && options.promise };
  });
  function ADOMException(message, name) {
    this.message = String(message || "");
    this.name = String(name || "Error");
    this.code = 0;
    this.stack = "";
  }
  ["INDEX_SIZE_ERR", "DOMSTRING_SIZE_ERR", "HIERARCHY_REQUEST_ERR", "WRONG_DOCUMENT_ERR"].forEach(function (k) {
    ADOMException[k] = 0;
  });
  plainClass("DOMException", ADOMException.prototype);
  window.trustedTypes = {
    isRichHTML: function () { return false; },
    isScript: function () { return false; },
    isScriptURL: function () { return false; },
    createPolicy: function (name, rules) {
      var policy = rules || {};
      policy.name = String(name);
      policy.createHTML = policy.createHTML || function (s) { return String(s); };
      policy.createScript = policy.createScript || function (s) { return String(s); };
      policy.createScriptURL = policy.createScriptURL || function (s) { return String(s); };
      return policy;
    }
  };
  // A shadow root is a DocumentFragment-like node that pages test with
  // `instanceof ShadowRoot`, so the class and the prototype the attach call
  // uses have to be the same object.
  var SHADOW_PROTO = Object.create(AElement.prototype);
  plainClass("ShadowRoot", SHADOW_PROTO);
  AElement.prototype.attachShadow = function (options) {
    if (this.shadowRoot) return this.shadowRoot;
    var shadow = makeElement("shadowroot");
    shadow.__proto__ = SHADOW_PROTO;
    // The shadow tree hangs off its host: content a page stamps there counts as
    // attached, so those elements get upgraded and run their lifecycle.
    shadow.__parent = this;
    shadow.host = this;
    shadow.mode = (options && options.mode) || "open";
    this.shadowRoot = shadow;
    return shadow;
  };

  function NodeFilter() {}
  NodeFilter.FILTER_ACCEPT = 1;
  NodeFilter.FILTER_REJECT = 2;
  NodeFilter.FILTER_SKIP = 3;
  NodeFilter.ACTION_NONE = 0;
  NodeFilter.SHOW_ALL = -1;
  NodeFilter.SHOW_ELEMENT = 1;
  NodeFilter.SHOW_TEXT = 4;
  NodeFilter.SHOW_COMMENT = 128;
  NodeFilter.SHOW_DOCUMENT = 256;
  window.NodeFilter = NodeFilter;

  function wantNode(node, what) {
    if (!what || what === -1) return true;
    var mask = node.nodeType === 1 ? 1 : node.nodeType === 3 ? 4 : node.nodeType === 8 ? 128 : 256;
    return (what & mask) !== 0;
  }
  function filterNode(filter, node) {
    if (typeof filter === "function") {
      var answer = filter(node);
      return answer !== NodeFilter.FILTER_REJECT && answer !== false;
    }
    if (filter && typeof filter.acceptNode === "function") {
      var r = filter.acceptNode(node);
      return r !== NodeFilter.FILTER_REJECT && r !== false;
    }
    return true;
  }
  function collectWalk(node, what, filter, out) {
    for (var i = 0; i < node.__children.length; i++) {
      var kid = node.__children[i];
      if (wantNode(kid, what) && filterNode(filter, kid)) out.push(kid);
      collectWalk(kid, what, filter, out);
    }
    return out;
  }
  function ATreeWalker(node, what, filter) {
    this.root = node;
    this.whatToShow = what | 0;
    this.filter = filter || null;
    this.currentNode = node;
    this.__list = collectWalk(node, this.whatToShow, this.filter, []);
    this.__at = -1;
  }
  ATreeWalker.prototype.nextNode = function () {
    this.__at += 1;
    if (this.__at >= this.__list.length) { this.currentNode = null; return null; }
    this.currentNode = this.__list[this.__at];
    return this.currentNode;
  };
  ATreeWalker.prototype.previousNode = function () {
    this.__at -= 1;
    if (this.__at < 0) { this.__at = 0; return null; }
    this.currentNode = this.__list[this.__at];
    return this.currentNode;
  };
  ATreeWalker.prototype.parentNode = function () { if (this.currentNode) this.currentNode = this.currentNode.parentNode; return this.currentNode; };
  ATreeWalker.prototype.firstChild = function () { this.__at = -1; return this.nextNode(); };
  ATreeWalker.prototype.lastChild = function () { this.__at = this.__list.length - 2; return this.nextNode(); };
  ATreeWalker.prototype.nextSibling = function () { this.__at = this.__list.length; return null; };
  ATreeWalker.prototype.previousSibling = ATreeWalker.prototype.nextSibling;
  plainClass("TreeWalker", ATreeWalker.prototype);
  document.createTreeWalker = function (node, what, filter) { return new ATreeWalker(node, what, filter); };
  document.createNodeIterator = function (node, what, filter) {
    var walker = new ATreeWalker(node, what, filter);
    return { rootNode: node, referenceNode: node, whatToShow: what | 0, filter: filter || null, nextNode: function () { return walker.nextNode(); } };
  };
  document.evaluate = function () {
    return { resultType: 7, numberValue: 0, stringValue: "", booleanValue: false, snapshotLength: 0,
             iterateNext: function () { return null; }, snapshotItem: function () { return null; } };
  };
  plainClass("NodeIterator", Object.prototype);
  plainClass("XPathResult", Object.prototype);

  function ARange() {
    this.startContainer = null; this.startOffset = 0; this.endContainer = null; this.endOffset = 0;
    this.collapsed = true; this.commonAncestorContainer = root;
  }
  ["setStart", "setEnd", "selectNode", "selectNodeContents", "collapse", "deleteContents",
   "extractContents", "cloneContents", "insertNode", "surroundWith", "detach"].forEach(function (m) {
    ARange.prototype[m] = function () {};
  });
  ARange.prototype.cloneRange = function () { return new ARange(); };
  ARange.prototype.getBoundingClientRect = zeroRect;
  ARange.prototype.getClientRects = function () { return []; };
  ARange.prototype.intersectRange = function () { return null; };
  ARange.prototype.compareBoundaryPoints = function () { return 0; };
  plainClass("Range", ARange.prototype);
  document.createRange = function () { return new ARange(); };
  document.caretPositionFromPoint = function () { return null; };
  document.caretRangeFromPoint = function () { return new ARange(); };
  document.getSelection = function () {
    var sel = { anchorNode: null, focusNode: null, isCollapsed: true, rangeCount: 0,
                toString: function () { return ""; }, removeAllRanges: function () {}, addRange: function () {},
                getRangeAt: function () { return new ARange(); }, collapse: function () {},
                deleteFromDocument: function () {}, containsNode: function () { return false; } };
    sel.__proto__ = Object.prototype;
    return sel;
  };

  // A document that is not the page: what DOMParser and
  // document.implementation.createHTMLDocument hand back. Pages use it to
  // turn markup into nodes, so it has to be a real tree with the few methods
  // those callers actually reach for.
  function detachedDocument() {
    var doc = { nodeType: 9, nodeName: "#document", __parent: null, __ev: {}, __children: [],
                readyState: "complete", compatMode: "CSS1Compat", characterSet: "UTF-8", title: "" };
    doc.__proto__ = ANode.prototype;
    doc.createElement = function (tag) { return makeElement(tag); };
    doc.createTextNode = function (text) { return makeText(text); };
    doc.createComment = function (text) { return makeComment(text); };
    doc.createDocumentFragment = function () { return new AFragment(); };
    doc.createRange = function () { return new ARange(); };
    doc.createTreeWalker = function (node, what, filter) { return new ATreeWalker(node, what, filter); };
    doc.querySelector = function (sel) { var all = queryAll(doc, sel); return all.length ? all[0] : null; };
    doc.querySelectorAll = function (sel) { return queryAll(doc, sel); };
    doc.getElementsByTagName = function (name) {
      var want = String(name).toLowerCase(), out = [];
      if (want === "*") { walk(doc, function (el) { out.push(el); }); return out; }
      walk(doc, function (el) { if (el.__tag === want) out.push(el); });
      return out;
    };
    doc.getElementsByClassName = function (name) { return queryAll(doc, "." + String(name)); };
    doc.getElementById = function (id) {
      var found = null;
      walk(doc, function (el) { if (!found && el.getAttribute("id") === String(id)) found = el; });
      return found;
    };
    doc.addEventListener = function () {};
    doc.removeEventListener = function () {};
    return doc;
  }
  // The root of a detached document's tree, plus the head/body the callers
  // expect to find without asking.
  function seatHtml(doc, html) {
    html.__parent = doc;
    doc.__children.push(html);
    doc.documentElement = html;
    doc.head = null;
    doc.body = null;
    for (var i = 0; i < html.__children.length; i++) {
      var kid = html.__children[i];
      if (kid.nodeType !== 1) continue;
      if (!doc.head && kid.__tag === "head") doc.head = kid;
      if (!doc.body && kid.__tag === "body") doc.body = kid;
    }
    if (!doc.body) { doc.body = makeElement("body"); html.appendChild(doc.body); }
    if (!doc.head) { doc.head = makeElement("head"); html.insertBefore(doc.head, html.firstChild); }
    return doc;
  }
  function emptyHtmlDocument() {
    var html = makeElement("html");
    var head = makeElement("head"), body = makeElement("body");
    html.__children.push(head); head.__parent = html;
    html.__children.push(body); body.__parent = html;
    return seatHtml(detachedDocument(), html);
  }

  window.DOMParser = function () {};
  DOMParser.prototype.parseFromString = function (markup, type) {
    var doc = detachedDocument();
    doc.contentType = String(type || "text/html");
    var parsed = JSON.parse(parseFragment(String(markup || "")));
    var html = null;
    for (var i = 0; i < parsed.length; i++) {
      if (!html && parsed[i].t === "e" && String(parsed[i].tag).toLowerCase() === "html") {
        html = adopt(parsed[i], doc);
      }
    }
    if (html) {
      seatHtml(doc, html);
    } else {
      var wrapper = makeElement("html");
      var body = makeElement("body");
      wrapper.__children.push(body);
      body.__parent = wrapper;
      for (var j = 0; j < parsed.length; j++) body.__children.push(adopt(parsed[j], body));
      seatHtml(doc, wrapper);
    }
    return doc;
  };

  document.implementation = {
    createHTMLDocument: function (title) {
      var doc = emptyHtmlDocument();
      if (title !== undefined) doc.title = String(title);
      return doc;
    },
    createDocument: function () { return emptyHtmlDocument(); },
    createDocumentType: function (name) { return { name: String(name || ""), publicId: "", systemId: "" }; },
    hasFeature: function () { return true; },
    addEventListener: function () {},
    removeEventListener: function () {}
  };

  // Text bytes. QuickJS ships no TextEncoder, and pages use it to size a payload
  // before sending it, so the byte count has to be a real UTF-8 count.
  function ATextEncoder() { this.encoding = "utf-8"; }
  ATextEncoder.prototype.encode = function (input) {
    var str = String(input), out = [];
    for (var i = 0; i < str.length; i++) {
      var cp = str.codePointAt(i);
      if (cp > 0xffff) i++;
      if (cp < 0x80) out.push(cp);
      else if (cp < 0x800) out.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));
      else if (cp < 0x10000) out.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
      else out.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
    }
    return new Uint8Array(out);
  };
  ATextEncoder.prototype.encodeInto = function (input, target) {
    var bytes = this.encode(input), written = 0;
    while (written < bytes.length && written < target.length) { target[written] = bytes[written]; written++; }
    return { read: bytes.length, written: written };
  };
  construct("TextEncoder", ATextEncoder.prototype);
  function ATextDecoder(label) { this.encoding = String(label || "utf-8"); this.fatal = false; }
  ATextDecoder.prototype.decode = function (bytes) {
    if (!bytes) return "";
    var out = "", i = 0;
    var at = function (n) { return n < bytes.length ? bytes[n] : 0x3f; };
    while (i < bytes.length) {
      var b = bytes[i];
      if (b < 0x80) { out += String.fromCharCode(b); i += 1; }
      else if (b >= 0xc0 && b < 0xe0) { var c1 = ((b & 0x1f) << 6) | (at(i + 1) & 0x3f); out += String.fromCharCode(c1); i += 2; }
      else if (b >= 0xe0 && b < 0xf0) { var c2 = ((b & 0x0f) << 12) | ((at(i + 1) & 0x3f) << 6) | (at(i + 2) & 0x3f); out += String.fromCharCode(c2); i += 3; }
      else {
        var c3 = ((b & 0x07) << 18) | ((at(i + 1) & 0x3f) << 12) | ((at(i + 2) & 0x3f) << 6) | (at(i + 3) & 0x3f);
        out += String.fromCharCode(0xd800 + ((c3 - 0x10000) >> 10), 0xdc00 + ((c3 - 0x10000) & 0x3ff));
        i += 4;
      }
    }
    return out;
  };
  construct("TextDecoder", ATextDecoder.prototype);

  function AAbortSignal() { this.aborted = false; this.reason = undefined; this.onabort = null; this.__lst = []; }
  AAbortSignal.prototype.addEventListener = function (type, fn) { if (type === "abort" && typeof fn === "function") this.__lst.push(fn); };
  AAbortSignal.prototype.removeEventListener = function (type, fn) {
    if (type !== "abort") return;
    for (var i = 0; i < this.__lst.length; i++) if (this.__lst[i] === fn) { this.__lst.splice(i, 1); return; }
  };
  AAbortSignal.prototype.throwIfAborted = function () {
    if (this.aborted) throw (this.reason instanceof Error) ? this.reason : new Error("signal is aborted");
  };
  plainClass("AbortSignal", AAbortSignal.prototype);
  AbortSignal.timeout = function (ms) {
    var signal = new AAbortSignal();
    setTimeout(function () { signal.aborted = true; }, ms);
    return signal;
  };
  AbortSignal.abort = function (reason) { var s = new AAbortSignal(); s.aborted = true; s.reason = reason; return s; };
  window.AbortController = function () { this.signal = new AAbortSignal(); };
  AbortController.prototype.abort = function (reason) {
    if (this.signal.aborted) return;
    this.signal.aborted = true;
    this.signal.reason = reason === undefined ? new Error("abort") : reason;
    var listeners = this.signal.__lst.slice();
    for (var i = 0; i < listeners.length; i++) { try { listeners[i]({ type: "abort", target: this.signal }); } catch (e) { reportError(e); } }
    if (typeof this.signal.onabort === "function") { try { this.signal.onabort({ type: "abort", target: this.signal }); } catch (e) { reportError(e); } }
  };

  function AHeaders(init) {
    var self = this;
    this.__map = {};
    function put(k, v) { self.__map[String(k).toLowerCase()] = String(v); }
    if (Array.isArray(init)) init.forEach(function (pair) { put(pair[0], pair[1]); });
    else if (init && typeof init === "object") Object.keys(init).forEach(function (k) { put(k, init[k]); });
  }
  AHeaders.prototype.get = function (k) { var v = this.__map[String(k).toLowerCase()]; return v === undefined ? null : v; };
  AHeaders.prototype.set = function (k, v) { this.__map[String(k).toLowerCase()] = String(v); };
  AHeaders.prototype.append = function (k, v) {
    var key = String(k).toLowerCase(), had = this.__map[key];
    this.__map[key] = had === undefined ? String(v) : had + ", " + v;
  };
  AHeaders.prototype.has = function (k) { return this.__map.hasOwnProperty(String(k).toLowerCase()); };
  AHeaders.prototype.delete = function (k) { delete this.__map[String(k).toLowerCase()]; };
  AHeaders.prototype.forEach = function (fn) { for (var k in this.__map) fn(this.__map[k], k, this); };
  AHeaders.prototype.keys = function () { return Object.keys(this.__map); };
  AHeaders.prototype.values = function () { var self = this, out = []; for (var k in this.__map) out.push(self.__map[k]); return out; };
  AHeaders.prototype.entries = function () { var out = []; for (var k in this.__map) out.push([k, this.__map[k]]); return out; };
  AHeaders.prototype[Symbol.iterator] = function () { return this.entries(); };
  plainClass("Headers", AHeaders.prototype);

  window.FormData = function () { this.__fields = []; };
  FormData.prototype.append = function (k, v) { this.__fields.push([String(k), v]); };
  FormData.prototype.set = function (k, v) {
    this.__fields = this.__fields.filter(function (pair) { return pair[0] !== String(k); });
    this.__fields.push([String(k), v]);
  };
  FormData.prototype.get = function (k) {
    for (var i = 0; i < this.__fields.length; i++) if (this.__fields[i][0] === String(k)) return this.__fields[i][1];
    return null;
  };
  FormData.prototype.getAll = function (k) { var out = []; for (var i = 0; i < this.__fields.length; i++) if (this.__fields[i][0] === String(k)) out.push(this.__fields[i][1]); return out; };
  FormData.prototype.has = function (k) { return this.get(k) !== null; };
  FormData.prototype.delete = function (k) { this.__fields = this.__fields.filter(function (pair) { return pair[0] !== String(k); }); };
  FormData.prototype.keys = function () { return this.__fields.map(function (pair) { return pair[0]; }); };
  FormData.prototype.values = function () { return this.__fields.map(function (pair) { return pair[1]; }); };
  FormData.prototype.entries = function () { return this.__fields.slice(); };
  FormData.prototype[Symbol.iterator] = function () { return this.entries(); };

  window.Blob = function (parts, options) {
    this.__parts = Array.isArray(parts) ? parts.slice() : [];
    this.type = (options && options.type) || "";
    var size = 0;
    for (var i = 0; i < this.__parts.length; i++) {
      var part = this.__parts[i];
      size += typeof part === "string" ? part.length : (part && part.length) || 0;
    }
    this.size = size;
  };
  Blob.prototype.text = function () {
    var out = "";
    for (var i = 0; i < this.__parts.length; i++) out += String(this.__parts[i]);
    return Promise.resolve(out);
  };
  Blob.prototype.arrayBuffer = function () { return Promise.resolve(new Uint8Array(this.size)); };
  Blob.prototype.slice = function (from, to) { return new Blob(this.__parts.slice(), { type: this.type, start: from, end: to }); };
  window.File = function (parts, name, options) {
    Blob.call(this, parts, options);
    this.name = String(name);
    this.lastModified = (options && options.lastModified) || Date.now();
    this.webkitRelativePath = "";
  };
  File.prototype = Object.create(Blob.prototype);
  AUrl.createObjectURL = function () { return "blob:" + PAGE_URL + "/unavailable"; };
  AUrl.revokeObjectURL = function () {};
  AUrl.canParse = function () { return true; };
  AUrl.parse = function (href) { try { return new AUrl(href); } catch (e) { return null; } };

  window.Storage = function () { throw new TypeError("Storage cannot be constructed here"); };
  window.CSS = { escape: function (s) { return String(s); }, supports: function () { return false; },
                 hypot: Math.hypot, rgb: function () { return "rgb(0, 0, 0)"; } };
  window.ResizeObserverEntry = function () {};
  window.MutationRecord = function () {};
  window.wakeLock = undefined;
  window.navigator.wakeLock = undefined;
  window.document.pictureInPictureEnabled = false;
  AElement.prototype.requestFullscreen = function () { return Promise.reject(new Error("fullscreen is not available in Aether")); };
  AElement.prototype.scrollIntoView = function () {};
  AElement.prototype.animate = function (keyframes, options) {
    return document.timeline.play({ target: this, keyframes: keyframes || [], options: options || 0,
                                    getTarget: function () { return this.target; },
                                    getTiming: function () { return { delay: 0, endDelay: 0, fill: "none",
                                                                      duration: 0, iterations: 1, iterationStart: 0 }; } });
  };
  AElement.prototype.getAnimations = function () { return liveAnimations.slice(); };
  AElement.prototype.query = function () { return []; };
  AElement.prototype.setCustomValidity = function () {};
  AElement.prototype.reportValidity = function () { return true; };
  AElement.prototype.checkValidity = function () { return true; };
  AElement.prototype.requestSubmit = function () {};
  AElement.prototype.scroll = function () {};
  AElement.prototype.scrollTo = function () {};
  AElement.prototype.scrollBy = function () {};
  document.adoptNode = function (node) {
    if (node && node.parentNode) node.parentNode.removeChild(node);
    if (node) node.__parent = document;
    return node;
  };
  document.importNode = function (node, deep) { return node && typeof node.cloneNode === "function" ? node.cloneNode(deep !== false) : node; };
  document.prepend = function () { for (var i = 0; i < arguments.length; i++) root.insertBefore(arguments[i], root.firstChild); };
  document.append = function () { for (var i = 0; i < arguments.length; i++) root.appendChild(arguments[i]); };

  // ---------- timers ----------
  function addTimer(cb, ms, repeat) {
    var id = timerSeq++;
    timers.push({ id: id, cb: cb, at: Date.now() + Math.max(0, Number(ms) || 0), repeat: repeat ? Math.max(1, Number(ms) || 1) : 0 });
    timers.sort(function (a, b) { return a.at - b.at; });
    return id;
  }
  function asFunction(cb) {
    if (typeof cb === "function") return cb;
    var src = String(cb);
    return function () { try { (0, eval)(src); } catch (e) { reportError(e); } };
  }
  window.setTimeout = function (cb, ms) { return addTimer(asFunction(cb), ms, false); };
  window.setInterval = function (cb, ms) { return addTimer(asFunction(cb), ms, true); };
  window.clearTimeout = function (id) { for (var i = 0; i < timers.length; i++) if (timers[i].id === id) { timers.splice(i, 1); return; } };
  window.clearInterval = window.clearTimeout;

  // MessageChannel. A scheduler page hands the next slice of its work to a port
  // instead of a timer, so without one it stops after the first yield. Delivery
  // goes through the same task queue so the message lands after the current
  // script, the way a real message task does.
  function AMessagePort() { this.onmessage = null; this.__lst = []; }
  AMessagePort.prototype.postMessage = function (data) {
    var port = this;
    addTimer(function () {
      var ev = { type: "message", data: data, target: port, srcElement: port, currentTarget: port, bubbles: false };
      if (typeof port.onmessage === "function") { try { port.onmessage(ev); } catch (e) { reportError(e); } }
      for (var i = 0; i < port.__lst.length; i++) { try { port.__lst[i](ev); } catch (e) { reportError(e); } }
    }, 0, false);
  };
  AMessagePort.prototype.start = function () {};
  AMessagePort.prototype.close = function () { this.__lst.length = 0; this.onmessage = null; };
  AMessagePort.prototype.addEventListener = function (type, fn) {
    if (type === "message" && typeof fn === "function") this.__lst.push(fn);
  };
  AMessagePort.prototype.removeEventListener = function (type, fn) {
    if (type !== "message") return;
    var i = this.__lst.indexOf(fn);
    if (i >= 0) this.__lst.splice(i, 1);
  };
  construct("MessagePort", AMessagePort.prototype);
  window.MessageChannel = function () {
    this.port1 = new AMessagePort();
    this.port2 = new AMessagePort();
  };

  function reportError(error, source) {
    if (reportedErrors++ >= 20) return;
    var text;
    if (error instanceof Error) text = String(error.name || "Error") + ": " + String(error.message || "");
    else if (error && error.message) text = String(error.message);
    else text = describe(error, 1);
    if (source) text += "  [from " + String(source).slice(0, 160) + "]";
    log("error", text);
    // Where it happened. A page that throws is usually a page whose script
    // stopped halfway through, and the message alone never says which call.
    var stack = error && typeof error.stack === "string" ? error.stack : "";
    var frames = stack.split(String.fromCharCode(10)).slice(1, 10).join(" | ");
    if (frames) log("debug", "at " + frames.slice(0, 300));
  }

  globalThis.__aetherError = reportError;
  globalThis.__aetherSerialize = function () { document.close(); return JSON.stringify(ser(root)); };
  globalThis.__aetherConsoleText = function () { return JSON.stringify(consoleLog); };
  globalThis.__aetherNavigation = function () { return navigation === null ? "" : String(navigation); };
  globalThis.__aetherFire = function (type) {
    document.readyState = type === "DOMContentLoaded" ? "interactive" : "complete";
    if (type === "DOMContentLoaded" || type === "load") document.close();
    var target = type === "load" ? window : document;
    var event = makeEvent(type, target);
    if (type === "load") fireHandlers(window, event);
    fireHandlers(document, event);
    fireHandlers(root, event);
  };
  globalThis.__aetherRunTimers = function () {
    var ran = 0, stopAt = Date.now() + 600;
    while (timers.length && ran < MAX_TIMERS && Date.now() < stopAt) {
      var due = timers.shift();
      ran++;
      try { due.cb(); } catch (e) { reportError(e); }
      if (due.repeat) { due.at = Date.now() + due.repeat; timers.push(due); timers.sort(function (a, b) { return a.at - b.at; }); }
    }
    return ran;
  };
})();
"##;
