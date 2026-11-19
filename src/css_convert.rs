//! Modern-CSS front-end. Aether's own matcher/layout only understands classic
//! flat CSS (one level of `@media`, no nesting), but real stylesheets ship CSS
//! Nesting, `:is()`/`:where()`, `:has()`, multi-argument `:not()`, `@supports`,
//! `@layer` and media range syntax (`(width >= 800px)`). This module parses a
//! stylesheet with `lightningcss` (Parcel's spec-correct parser) and walks its
//! AST to emit the equivalent classic text Aether's `CssParser` already
//! handles: selectors flattened out of nesting, functional pseudo-classes
//! expanded or dropped, nested media queries combined with `and`, `@supports`
//! blocks judged by a "no `not`" heuristic, `@layer` treated as a group.
//!
//! Everything else — selector matching, the cascade, `var()` — stays in the
//! existing engine; only the front-end text changes.

use lightningcss::printer::PrinterOptions;
use lightningcss::rules::{CssRule, CssRuleList, Location};
use lightningcss::stylesheet::{ParserOptions, StyleSheet};

/// Cap on selector-list expansion: `:is()`/nesting explode combinatorially and
/// a pathological sheet could multiply into millions of selectors. Past the
/// cap the selector is dropped, matching how a static engine loses anyway.
const MAX_ALTERNATIVES: usize = 128;

/// Serialization options: readable CSS, no lowering targets, no minification.
/// `minify` stays off because the emitted text is re-parsed by Aether's own
/// parser, which is happiest with normal spacing.
fn printer() -> PrinterOptions<'static> {
    PrinterOptions {
        minify: false,
        ..PrinterOptions::default()
    }
}

/// Parses with lightningcss and returns the equivalent classic CSS text, or
/// `None` when the source should fall back to Aether's own parser (parse
/// error, or nothing recognizable).
pub fn flatten_classic(source: &str) -> Option<String> {
    let sheet = StyleSheet::parse(source, ParserOptions::default()).ok()?;
    let index = SourceIndex::new(source);
    let mut out = String::with_capacity(source.len());
    walk(&sheet.rules, &[], None, source, &index, &mut out);
    Some(out)
}

/// Byte offsets of line starts, so a rule's `loc` (line/column) can be turned
/// back into a slice of the source. Declarations are copied from there rather
/// than re-serialized from the AST: lightningcss normalizes values (`hsl(0,
/// 100%, 50%)` becomes `red`, `rgba(…)` becomes `#rrggbbaa`), and Aether's
/// value layer is not a pure CSS implementation — it resolves named colors
/// through its own palette. The original text keeps every declaration exactly
/// as the author wrote it.
///
/// Minified sheets are one multi-megabyte line, so `column` can be in the
/// hundreds of thousands. Walking characters from the line start for every
/// rule made parsing quadratic (1.3 billion steps on GitHub's stylesheet);
/// lines that are pure ASCII — the overwhelming majority — map column to byte
/// offset arithmetically instead.
struct SourceIndex {
    line_starts: Vec<usize>,
    /// Non-ASCII lines only: line index → `(UTF-16 units, bytes)` consumed
    /// after each non-ASCII character. Everything between two marks is ASCII,
    /// where a UTF-16 unit and a byte coincide, so a column resolves to a byte
    /// offset with one binary search instead of a per-character walk.
    wide_marks: std::collections::HashMap<usize, Vec<(u32, u32)>>,
}

impl SourceIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        let mut wide_marks: std::collections::HashMap<usize, Vec<(u32, u32)>> =
            std::collections::HashMap::new();
        let mut units = 0u32;
        let mut chars = source.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            // cssparser starts a new line on `\r`, `\n` or a form feed, and
            // counts `\r\n` once — match that exactly or every later rule on
            // the sheet would be sliced from the wrong block.
            if matches!(ch, '\r' | '\n' | '\u{c}') {
                let mut next_start = idx + ch.len_utf8();
                if ch == '\r' {
                    if let Some(&(next_idx, '\n')) = chars.peek() {
                        chars.next();
                        next_start = next_idx + 1;
                    }
                }
                line_starts.push(next_start);
                units = 0;
                continue;
            }
            units += ch.len_utf16() as u32;
            if !ch.is_ascii() {
                let line = line_starts.len() - 1;
                let end_in_line = (idx - line_starts[line] + ch.len_utf8()) as u32;
                wide_marks.entry(line).or_default().push((units, end_in_line));
            }
        }
        Self { line_starts, wide_marks }
    }

    /// Byte offset of a lightningcss `Location`. cssparser counts lines from
    /// zero and columns from one, in UTF-16 code units within the line.
    fn offset(&self, source: &str, loc: &Location) -> Option<usize> {
        let line = usize::try_from(loc.line).ok()?;
        let line_start = *self.line_starts.get(line)?;
        let line_end = self.line_starts.get(line + 1).copied().unwrap_or(source.len());
        let column = usize::try_from(loc.column).ok()?.checked_sub(1)?;
        let (base_units, base_bytes) = match self.wide_marks.get(&line) {
            None => (0, 0),
            Some(marks) => {
                let idx = marks.partition_point(|&(units, _)| units as usize <= column);
                if idx == 0 {
                    (0, 0)
                } else {
                    let (units, bytes) = marks[idx - 1];
                    (units as usize, bytes as usize)
                }
            }
        };
        let offset = line_start.checked_add(base_bytes)?.checked_add(column.saturating_sub(base_units))?;
        (offset <= line_end).then_some(offset)
    }
}

/// Depth-first walk that emits each style rule as one flat chunk. `parents`
/// carries the selector alternatives of the enclosing style rule for `&`
/// substitution; `media` carries the already-combined classic media query the
/// enclosing `@media` stack produced.
fn walk(
    rules: &CssRuleList,
    parents: &[String],
    media: Option<&str>,
    source: &str,
    index: &SourceIndex,
    out: &mut String,
) {
    for rule in &rules.0 {
        match rule {
            CssRule::Style(style) => {
                let alts = selector_alternatives(&style.selectors.0, parents);
                if !alts.is_empty() {
                    let decls = declarations_from_source(source, index, &style.loc)
                        .unwrap_or_else(|| declarations_text(&style.declarations));
                    let decls = lower_modern_colors(&decls);
                    let head = alts.join(", ");
                    if let Some(query) = media {
                        out.push_str("@media ");
                        out.push_str(query);
                        out.push_str(" { ");
                    }
                    out.push_str(&head);
                    out.push_str(" { ");
                    out.push_str(&decls);
                    out.push_str(" }");
                    if media.is_some() {
                        out.push_str(" }");
                    }
                    out.push('\n');
                }
                // CSS Nesting: the rule's own selectors become the `&` context
                // for everything nested inside it.
                walk(&style.rules, &alts, media, source, index, out);
            }
            CssRule::Media(media_rule) => {
                let Some(query) = classic_media_list(&media_rule.query) else {
                    continue;
                };
                let combined = combine_media(media, &query);
                walk(&media_rule.rules, parents, Some(&combined), source, index, out);
            }
            // Unknown feature behind @supports: keeping rules whose condition
            // does not assert `not` mirrors the permissive media evaluator —
            // feature-detection adds enhancements we may not render, but a
            // `not` block is old-browser fallback that would fight modern CSS.
            CssRule::Supports(supports) => {
                if !condition_asserts_not(&supports.condition) {
                    walk(&supports.rules, parents, media, source, index, out);
                }
            }
            // Cascade layers only order rules; Aether's cascade is
            // specificity-based, so a layer block is just a group.
            CssRule::LayerBlock(layer) => {
                walk(&layer.rules, parents, media, source, index, out);
            }
            // @import, @font-face, @keyframes, @container, @scope, … — the
            // engine has no feature for them, same as its own parser skips.
            _ => {}
        }
    }
}

/// The classic selector alternatives a style rule contributes: each
/// lightningcss selector serialized to text, `&` substituted with every
/// enclosing alternative (or joined as a descendant when absent).
fn selector_alternatives(selectors: &[lightningcss::selector::Selector], parents: &[String]) -> Vec<String> {
    use lightningcss::traits::ToCss;

    let mut texts: Vec<String> = Vec::new();
    for selector in selectors {
        let Ok(text) = selector.to_css_string(printer()) else {
            continue;
        };
        // `:has()` needs presence-of-subtree matching, which the static
        // cascade cannot do; the selector would be dead weight that also
        // breaks the old parser's balanced-paren recovery.
        if text.to_ascii_lowercase().contains(":has(") {
            continue;
        }
        if parents.is_empty() {
            texts.push(text);
        } else {
            for parent in parents {
                if text.contains('&') {
                    texts.push(text.replace('&', parent));
                } else {
                    texts.push(format!("{parent} {text}"));
                }
            }
        }
        if texts.len() >= MAX_ALTERNATIVES {
            texts.truncate(MAX_ALTERNATIVES);
            break;
        }
    }
    let mut expanded = Vec::new();
    for text in &texts {
        match expand_functional_pseudo(text) {
            Some(list) => {
                if expanded.len() + list.len() > MAX_ALTERNATIVES {
                    return Vec::new();
                }
                expanded.extend(list);
            }
            None => return Vec::new(),
        }
    }
    expanded
}

/// Rewrites functional pseudo-classes the engine can act on:
/// - `:is(A, B)` / `:where(A, B)` expand into one selector per argument
///   (cross product when several appear);
/// - `:not(A, B)` becomes `:not(A):not(B)`, the exact same set.
/// Returns `None` when a selector cannot be lowered (un-combinable `:not`
/// argument) and should be dropped.
fn expand_functional_pseudo(text: &str) -> Option<Vec<String>> {
    let mut found = None;
    'scan: for i in 0..text.len() {
        if !text.is_char_boundary(i) {
            continue;
        }
        for name in [":is(", ":where(", ":not("] {
            if text[i..].starts_with(name) {
                found = Some((i, name));
                break 'scan;
            }
        }
    }
    let Some((start, name)) = found else {
        return Some(vec![text.to_string()]);
    };
    let args_start = start + name.len();
    let mut depth = 1;
    let mut args_end = args_start;
    let bytes = text.as_bytes();
    while args_end < bytes.len() {
        match bytes[args_end] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        args_end += 1;
    }
    if depth != 0 || args_end >= bytes.len() {
        return Some(vec![text.to_string()]);
    }
    let before = &text[..start];
    let after = &text[args_end + 1..];
    let args = split_top_level_commas(&text[args_start..args_end]);
    let mut out = Vec::new();
    match name {
        ":is(" | ":where(" => {
            for arg in args {
                let replaced = format!("{before}{arg}{after}");
                match expand_functional_pseudo(&replaced) {
                    Some(rest) => out.extend(rest),
                    None => return None,
                }
            }
        }
        ":not(" => {
            // An argument with a combinator (`:not(div > span)`) cannot be
            // chained; the old parser would mis-read it, so drop the selector.
            for arg in &args {
                if arg.split_whitespace().count() > 1 || arg.contains('>') || arg.contains('+') || arg.contains('~') {
                    return None;
                }
            }
            // Expand inside the arguments first, then chain one `:not()` per
            // argument. Rescanning the rewritten text would find the chain's
            // own `:not()` again and recurse forever.
            let mut combos: Vec<Vec<String>> = vec![Vec::new()];
            for arg in &args {
                let variants = expand_functional_pseudo(arg)?;
                let mut next = Vec::new();
                for combo in &combos {
                    for variant in &variants {
                        let mut c = combo.clone();
                        c.push(variant.clone());
                        next.push(c);
                    }
                }
                combos = next;
                if combos.len() > MAX_ALTERNATIVES {
                    return None;
                }
            }
            let tails = expand_functional_pseudo(after)?;
            for combo in &combos {
                let mut chain = String::new();
                for arg in combo {
                    chain.push_str(":not(");
                    chain.push_str(arg);
                    chain.push(')');
                }
                for tail in &tails {
                    out.push(format!("{before}{chain}{tail}"));
                }
            }
        }
        _ => unreachable!("name came from the scan list"),
    }
    if out.len() > MAX_ALTERNATIVES {
        return None;
    }
    if out.is_empty() {
        return Some(vec![text.to_string()]);
    }
    Some(out)
}

/// Splits on commas that are not inside parens, brackets or strings.
fn split_top_level_commas(args: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_string: Option<char> = None;
    for c in args.chars() {
        if let Some(q) = in_string {
            cur.push(c);
            if c == q {
                in_string = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                in_string = Some(c);
                cur.push(c);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts
}

/// Rewrites color functions Aether's reader cannot evaluate into plain hex.
/// The source text is kept verbatim everywhere else, so author-written `hsl()`
/// and palette names stay untouched; only syntax the engine has no parser for
/// (`oklch()`, `lab()`, `color()`, `color-mix()`, space-separated `rgb()`, …)
/// is resolved through lightningcss's color math and emitted as `#rrggbb` /
/// `#rrggbbaa`, which `parse_color` always reads.
fn lower_modern_colors(text: &str) -> String {
    const FUNCTIONS: [&str; 10] = [
        "oklch(",
        "oklab(",
        "lab(",
        "lch(",
        "color(",
        "color-mix(",
        "light-dark(",
        "hwb(",
        "rgb(",
        "rgba(",
    ];

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let bytes = text.as_bytes();
    while cursor < bytes.len() {
        let mut found = None;
        for name in FUNCTIONS {
            if !text[cursor..].starts_with(name) {
                continue;
            }
            let boundary_before = cursor == 0
                || !matches!(bytes[cursor - 1], b'-' | b'_' | b'.' | b'%' | b'#' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z');
            if boundary_before {
                found = Some(name);
                break;
            }
        }
        let Some(name) = found else {
            let ch = text[cursor..].chars().next().unwrap_or_default();
            out.push(ch);
            cursor += ch.len_utf8();
            continue;
        };
        let end = match matching_paren(text, cursor + name.len() - 1) {
            Some(end) => end,
            None => {
                out.push_str(name);
                cursor += name.len();
                continue;
            }
        };
        let call = &text[cursor..=end];
        // `hsl()`/`rgb()` in comma form already parse; only rewrite when the
        // engine truly cannot read the call.
        if crate::css::parse_color(call).is_none() {
            if let Some(hex) = lower_one_color(call) {
                out.push_str(&hex);
                cursor = end + 1;
                continue;
            }
        }
        out.push_str(call);
        cursor = end + 1;
    }
    out
}

/// Index of the `)` closing the `(` at `open`, ignoring parens inside strings.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut pos = open;
    while pos < bytes.len() {
        match bytes[pos] {
            b'"' | b'\'' => pos = skip_string(bytes, pos),
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(pos);
                }
                pos += 1;
            }
            _ => pos += 1,
        }
    }
    None
}

/// Parses one color expression with lightningcss and returns it as hex text.
/// `None` when the expression cannot be resolved statically (e.g. it uses
/// `var()`), in which case the original text is left alone.
fn lower_one_color(call: &str) -> Option<String> {
    use lightningcss::properties::Property;
    use lightningcss::values::color::CssColor as LoweredColor;

    let source = format!("a{{color:{call}}}");
    let sheet = StyleSheet::parse(&source, ParserOptions::default()).ok()?;
    let CssRule::Style(style) = sheet.rules.0.first()? else {
        return None;
    };
    let property = style.declarations.declarations.first()?;
    let Property::Color(color) = property else {
        return None;
    };
    let LoweredColor::RGBA(rgba) = color.to_rgb().ok()? else {
        return None;
    };
    Some(if rgba.alpha == 255 {
        format!("#{:02x}{:02x}{:02x}", rgba.red, rgba.green, rgba.blue)
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", rgba.red, rgba.green, rgba.blue, rgba.alpha)
    })
}

/// Copies a rule's declaration text straight out of the source: find the
/// rule's block from its location, then keep only the top-level declaration
/// segments, dropping nested rules (CSS Nesting) and comments.
fn declarations_from_source(source: &str, index: &SourceIndex, loc: &Location) -> Option<String> {
    let start = index.offset(source, loc)?;
    let (body_start, body_end) = block_bounds(source, start)?;
    Some(declaration_segments(&source[body_start..body_end]))
}

/// The byte range of the first `{ … }` block at or after `from`, matching
/// nested braces and ignoring braces inside strings and comments.
fn block_bounds(source: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut pos = from;
    // Prelude: scan to the opening brace.
    while pos < bytes.len() {
        match bytes[pos] {
            b'/' if bytes.get(pos + 1) == Some(&b'*') => pos = skip_comment(bytes, pos),
            b'"' | b'\'' => pos = skip_string(bytes, pos),
            b'{' => break,
            _ => pos += 1,
        }
    }
    if pos >= bytes.len() {
        return None;
    }
    let body_start = pos + 1;
    let mut depth = 1usize;
    let mut cursor = body_start;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'/' if bytes.get(cursor + 1) == Some(&b'*') => cursor = skip_comment(bytes, cursor),
            b'"' | b'\'' => cursor = skip_string(bytes, cursor),
            b'{' => {
                depth += 1;
                cursor += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((body_start, cursor));
                }
                cursor += 1;
            }
            _ => cursor += 1,
        }
    }
    None
}

fn skip_comment(bytes: &[u8], from: usize) -> usize {
    let mut pos = from + 2;
    while pos + 1 < bytes.len() {
        if bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
            return pos + 2;
        }
        pos += 1;
    }
    bytes.len()
}

/// End of the string token starting at `from`. A raw newline ends the token
/// (CSS `bad-string`), so a stray quote cannot swallow the rest of the sheet.
fn skip_string(bytes: &[u8], from: usize) -> usize {
    let quote = bytes[from];
    let mut pos = from + 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => pos += 2,
            b'\n' => return pos,
            b if b == quote => return pos + 1,
            _ => pos += 1,
        }
    }
    bytes.len()
}

/// Keeps only declarations from a rule body: segments ending in `;` (or the
/// body end) that have a top-level `:`. A `{` at top level starts a nested
/// rule — its prelude is not a declaration and its body is skipped whole.
fn declaration_segments(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut segment: Vec<u8> = Vec::new();
    let mut has_colon = false;
    let mut depth = 0i32;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos = skip_comment(bytes, pos);
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = skip_string(bytes, pos).min(bytes.len());
            segment.extend_from_slice(&bytes[pos..end]);
            pos = end;
            continue;
        }
        match b {
            b'(' | b'[' => {
                depth += 1;
                segment.push(b);
                pos += 1;
            }
            b')' | b']' => {
                depth -= 1;
                segment.push(b);
                pos += 1;
            }
            b'{' if depth == 0 => {
                // Nested rule: drop its prelude and skip its balanced body.
                let mut inner = 1usize;
                let mut cursor = pos + 1;
                while cursor < bytes.len() {
                    match bytes[cursor] {
                        b'/' if bytes.get(cursor + 1) == Some(&b'*') => cursor = skip_comment(bytes, cursor),
                        b'"' | b'\'' => cursor = skip_string(bytes, cursor),
                        b'{' => {
                            inner += 1;
                            cursor += 1;
                        }
                        b'}' => {
                            inner -= 1;
                            cursor += 1;
                            if inner == 0 {
                                break;
                            }
                        }
                        _ => cursor += 1,
                    }
                }
                pos = cursor;
                segment.clear();
                has_colon = false;
            }
            b'{' => {
                depth += 1;
                segment.push(b);
                pos += 1;
            }
            b'}' => {
                depth -= 1;
                segment.push(b);
                pos += 1;
            }
            b';' if depth == 0 => {
                push_segment(&mut out, &segment, has_colon);
                segment.clear();
                has_colon = false;
                pos += 1;
            }
            b':' if depth == 0 => {
                has_colon = true;
                segment.push(b);
                pos += 1;
            }
            _ => {
                segment.push(b);
                pos += 1;
            }
        }
    }
    push_segment(&mut out, &segment, has_colon);
    String::from_utf8(out).unwrap_or_default()
}

fn push_segment(out: &mut Vec<u8>, segment: &[u8], has_colon: bool) {
    if !has_colon {
        return;
    }
    let trimmed = trim_ascii(segment);
    if trimmed.is_empty() {
        return;
    }
    out.extend_from_slice(trimmed);
    out.extend_from_slice(b"; ");
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = bytes {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// One declaration per line: `prop: value` or `prop: value !important`, with
/// custom properties preserving their case-sensitive names. Important
/// declarations come after the normal ones, which is the cascade order that
/// makes them win at equal specificity. Only used when the source slice could
/// not be recovered.
fn declarations_text(block: &lightningcss::declaration::DeclarationBlock) -> String {
    let mut text = String::new();
    let push = |decl: &lightningcss::properties::Property, important: bool, text: &mut String| {
        if let Ok(line) = decl.to_css_string(important, printer()) {
            text.push_str(&line);
            text.push_str("; ");
        }
    };
    for decl in &block.declarations {
        push(decl, false, &mut text);
    }
    for decl in &block.important_declarations {
        push(decl, true, &mut text);
    }
    text
}

/// True when the `@supports` condition asserts a missing feature anywhere
/// (`not`); such blocks are old-browser fallbacks that would fight the modern
/// rules already applied.
fn condition_asserts_not(condition: &lightningcss::rules::supports::SupportsCondition) -> bool {
    use lightningcss::rules::supports::SupportsCondition;

    match condition {
        SupportsCondition::Not(_) => true,
        SupportsCondition::And(conditions) | SupportsCondition::Or(conditions) => {
            conditions.iter().any(condition_asserts_not)
        }
        _ => false,
    }
}

/// Combines the enclosing media query with the nested one: both must hold, so
/// each alternative pair becomes one `and` conjunct (`(A1, A2) × (B1, B2)` →
/// `A1 and B1, A1 and B2, A2 and B1, A2 and B2`). Comma-separated alternatives
/// are ORs, so the cross product preserves the exact meaning.
fn combine_media(enclosing: Option<&str>, nested: &str) -> String {
    let Some(enclosing) = enclosing else {
        return nested.to_string();
    };
    let mut combined: Vec<String> = Vec::new();
    for outer in enclosing.split(',') {
        for inner in nested.split(',') {
            let (o, i) = (outer.trim(), inner.trim());
            let piece = match (o.is_empty(), i.is_empty()) {
                (true, false) => i.to_string(),
                (false, true) => o.to_string(),
                (true, true) => continue,
                (false, false) => format!("{o} and {i}"),
            };
            if !combined.contains(&piece) {
                combined.push(piece);
            }
            if combined.len() >= MAX_ALTERNATIVES {
                return combined.join(", ");
            }
        }
    }
    combined.join(", ")
}

/// A media list serialized the classic way: `screen and (min-width: 800px)`,
/// because lightningcss's own serialization uses range syntax
/// (`(width >= 800px)`) that Aether's evaluator does not read. Returns `None`
/// for a query that must be dropped entirely.
fn classic_media_list(list: &lightningcss::media_query::MediaList) -> Option<String> {
    let mut alts = Vec::new();
    for query in &list.media_queries {
        if let Some(alt) = classic_media_query(query) {
            if !alts.contains(&alt) {
                alts.push(alt);
            }
        }
    }
    if alts.is_empty() {
        return None;
    }
    Some(alts.join(", "))
}

fn classic_media_query(query: &lightningcss::media_query::MediaQuery) -> Option<String> {
    use lightningcss::media_query::{MediaType, Qualifier};

    // `not print` means "any non-print medium"; the old parser's print-only
    // filter scans the raw text for `print` without the `not`, so translate
    // the intent instead of letting that filter eat the block.
    let type_text = match (&query.qualifier, &query.media_type) {
        (Some(Qualifier::Not), MediaType::Print) => return Some("screen".to_string()),
        (Some(Qualifier::Not), MediaType::Screen) => return Some("print".to_string()),
        (Some(Qualifier::Not), MediaType::All) => return None,
        (_, MediaType::All) => "all".to_string(),
        (_, MediaType::Print) => "print".to_string(),
        (_, MediaType::Screen) => "screen".to_string(),
        (_, MediaType::Custom(name)) => name.as_ref().to_string(),
    };
    let prefix = match query.qualifier {
        Some(Qualifier::Only) => format!("only {type_text}"),
        _ => type_text,
    };
    let Some(condition) = &query.condition else {
        return Some(prefix);
    };
    let condition_text = classic_condition(condition)?;
    if prefix.is_empty() || prefix == "all" {
        Some(condition_text)
    } else {
        Some(format!("{prefix} and {condition_text}"))
    }
}

fn classic_condition(condition: &lightningcss::media_query::MediaCondition) -> Option<String> {
    use lightningcss::media_query::{MediaCondition, Operator};

    match condition {
        MediaCondition::Feature(feature) => classic_feature(feature),
        MediaCondition::Operation { operator, conditions } => {
            let mut parts = Vec::new();
            for cond in conditions {
                parts.push(classic_condition(cond)?);
            }
            let joiner = match operator {
                Operator::And => " and ",
                Operator::Or => " or ",
            };
            Some(parts.join(joiner))
        }
        MediaCondition::Not(inner) => {
            // `not (…)`: keep it as text — the evaluator understands a leading
            // `not` on one conjunct — unless the inner condition uses `or`,
            // which the flat evaluator cannot honor; drop instead of guessing.
            let inner_text = classic_condition(inner)?;
            if inner_text.contains(" or ") {
                return None;
            }
            Some(format!("not {inner_text}"))
        }
        // Unknown tokens: no static answer, drop the block.
        MediaCondition::Unknown(_) => None,
    }
}

/// Range features become the `min-`/`max-` spelling the evaluator reads;
/// everything else serializes as-is and rides on the evaluator's permissive
/// treatment of unknown features.
fn classic_feature(feature: &lightningcss::media_query::MediaFeature) -> Option<String> {
    use lightningcss::media_query::{
        MediaFeature, MediaFeatureComparison, MediaFeatureId, MediaFeatureName, MediaFeatureValue,
    };
    use lightningcss::traits::ToCss;

    // lightningcss pads some serializations with a trailing space; the
    // evaluator keys off a closing `)`, so an untrimmed `(hover: hover) `
    // would read as an unknown feature (and `prefers-color-scheme: dark`
    // would then leak into a light UI).
    let feature_text = || feature.to_css_string(printer()).ok().map(|t| t.trim().to_string());
    let value_text = |value: &MediaFeatureValue| value.to_css_string(printer()).ok();
    match feature {
        MediaFeature::Range { name, operator, value } => {
            let MediaFeatureName::Standard(id) = name else {
                return feature_text();
            };
            let dimension = match id {
                MediaFeatureId::Width => "width",
                MediaFeatureId::Height => "height",
                _ => return feature_text(),
            };
            let value_text = value_text(value)?;
            Some(match operator {
                MediaFeatureComparison::GreaterThanEqual | MediaFeatureComparison::GreaterThan => {
                    format!("(min-{dimension}: {value_text})")
                }
                MediaFeatureComparison::LessThanEqual | MediaFeatureComparison::LessThan => {
                    format!("(max-{dimension}: {value_text})")
                }
                MediaFeatureComparison::Equal => format!("({dimension}: {value_text})"),
            })
        }
        // `120px < width < 240px` is two conjuncts the evaluator can read.
        MediaFeature::Interval { name, start, start_operator, end, end_operator } => {
            let MediaFeatureName::Standard(MediaFeatureId::Width | MediaFeatureId::Height) = name else {
                return feature_text();
            };
            let dimension = match name {
                MediaFeatureName::Standard(MediaFeatureId::Width) => "width",
                _ => "height",
            };
            let (start_text, end_text) = (value_text(start)?, value_text(end)?);
            let lower = match start_operator {
                MediaFeatureComparison::GreaterThanEqual | MediaFeatureComparison::GreaterThan => {
                    format!("(min-{dimension}: {start_text})")
                }
                _ => format!("(max-{dimension}: {start_text})"),
            };
            let upper = match end_operator {
                MediaFeatureComparison::LessThanEqual | MediaFeatureComparison::LessThan => {
                    format!("(max-{dimension}: {end_text})")
                }
                _ => format!("(min-{dimension}: {end_text})"),
            };
            Some(format!("{lower} and {upper}"))
        }
        // Plain/Boolean features (`orientation`, `hover`, `prefers-*`, …)
        // serialize in the classic `(name: value)` form the evaluator reads.
        _ => feature_text(),
    }
}
