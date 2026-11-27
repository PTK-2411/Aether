use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// The `@media` condition this rule was parsed inside, `None` when it sits
    /// at the top level. Evaluated against the viewport at match time, so a
    /// phone-only rule never leaks into the desktop cascade.
    pub media: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    pub parts: Vec<SelectorPart>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectorPart {
    Simple(SimpleSelector),
    DescendantCombinator,        // space
    ChildCombinator,             // >
    AdjacentSiblingCombinator,   // +
    GeneralSiblingCombinator,    // ~
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSelector {
    pub name: String,
    pub op: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SimpleSelector {
    pub tag_name: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attributes: Vec<AttributeSelector>,
    pub pseudo_classes: Vec<String>,
    pub pseudo_element: Option<String>,
    pub not_selectors: Vec<SimpleSelector>,
    pub universal: bool,
}

pub type Specificity = (usize, usize, usize);

impl Selector {
    pub fn specificity(&self) -> Specificity {
        let mut id_count = 0;
        let mut class_count = 0;
        let mut tag_count = 0;

        for part in &self.parts {
            if let SelectorPart::Simple(s) = part {
                if s.id.is_some() {
                    id_count += 1;
                }
                class_count += s.classes.len() + s.attributes.len() + s.pseudo_classes.len();
                if s.pseudo_element.is_some() {
                    tag_count += 1;
                }
                for not_sel in &s.not_selectors {
                    if not_sel.id.is_some() {
                        id_count += 1;
                    }
                    class_count += not_sel.classes.len() + not_sel.attributes.len() + not_sel.pseudo_classes.len();
                    if not_sel.pseudo_element.is_some() {
                        tag_count += 1;
                    }
                    if not_sel.tag_name.is_some() {
                        tag_count += 1;
                    }
                }
                if s.tag_name.is_some() {
                    tag_count += 1;
                }
            }
        }
        (id_count, class_count, tag_count)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: Value,
    pub important: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Keyword(String),
    Length(f32, Unit),
    ColorValue(CssColor),
    Number(f32),
    StringLiteral(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Px,
    Em,
    Rem,
    Percent,
    Pt,
    Vh,
    Vw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CssColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl CssColor {
    pub const TRANSPARENT: CssColor = CssColor { r: 0, g: 0, b: 0, a: 0 };
    #[allow(dead_code)]
    pub const BLACK: CssColor = CssColor { r: 0, g: 0, b: 0, a: 255 };
    #[allow(dead_code)]
    pub const WHITE: CssColor = CssColor { r: 255, g: 255, b: 255, a: 255 };

    pub fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        CssColor { r, g, b, a }
    }
}

impl fmt::Display for CssColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rgba({}, {}, {}, {})", self.r, self.g, self.b, self.a)
    }
}

pub struct CssParser {
    pos: usize,
    input: Vec<char>,
    /// The `@media` condition enclosing the rules being parsed right now, so
    /// every rule nested inside a media block remembers which one it answers to.
    media_context: Option<String>,
}

impl CssParser {
    pub fn parse(source: &str) -> Stylesheet {
        // Modern front-end: lightningcss parses the full CSS grammar and
        // `css_convert` lowers it to the classic text this parser reads. If
        // the library rejects the source entirely, fall back to the lenient
        // hand-rolled parser so odd-but-tolerated input keeps flowing.
        let source = match crate::css_convert::flatten_classic(source) {
            Some(lowered) => lowered,
            None => source.to_string(),
        };
        let mut parser = CssParser {
            pos: 0,
            input: source.chars().collect(),
            media_context: None,
        };
        parser.parse_stylesheet()
    }

    fn parse_stylesheet(&mut self) -> Stylesheet {
        let mut rules = Vec::new();
        while !self.eof() {
            self.consume_whitespace_and_comments();
            if self.eof() {
                break;
            }
            if self.starts_with("@media") {
                self.parse_media_rule(&mut rules);
                continue;
            }
            if self.starts_with("@") {
                // Skip other at-rules like @keyframes, @font-face
                self.skip_at_rule();
                continue;
            }
            if let Some(rule) = self.parse_rule() {
                rules.push(rule);
            }
        }
        Stylesheet { rules }
    }

    fn parse_media_rule(&mut self, rules: &mut Vec<Rule>) {
        self.consume_str("@media");
        self.consume_whitespace();
        let mut query = String::new();
        while !self.eof() && self.curr_char() != '{' {
            query.push(self.consume_char());
        }
        // The text runs up to the brace, so `@media screen {` would keep the
        // separator space; `media_feature_matches` keys off a closing `)`, so
        // an untrimmed query would read as an unknown feature.
        let query = query.trim().to_string();
        if self.curr_char() == '{' {
            self.consume_char();
        }
        let q_lower = query.to_ascii_lowercase();
        // Skip print-only stylesheets
        let is_print_only = q_lower.contains("print") && !q_lower.contains("screen") && !q_lower.contains("all");
        if is_print_only {
            let mut depth = 1;
            while !self.eof() && depth > 0 {
                let c = self.consume_char();
                if c == '{' { depth += 1; }
                else if c == '}' { depth -= 1; }
            }
            return;
        }

        // Parse nested rules until matching closing brace
        while !self.eof() {
            self.consume_whitespace_and_comments();
            if self.eof() || self.curr_char() == '}' {
                if self.curr_char() == '}' {
                    self.consume_char();
                }
                break;
            }
            if self.starts_with("@") {
                self.skip_at_rule();
                continue;
            }
            let previous = self.media_context.take();
            self.media_context = Some(query.clone());
            if let Some(rule) = self.parse_rule() {
                rules.push(rule);
            }
            self.media_context = previous;
        }
    }

    fn skip_at_rule(&mut self) {
        while !self.eof() && self.curr_char() != '{' && self.curr_char() != ';' {
            self.consume_char();
        }
        if !self.eof() && self.curr_char() == '{' {
            self.consume_char();
            let mut depth = 1;
            while !self.eof() && depth > 0 {
                let c = self.consume_char();
                if c == '{' {
                    depth += 1;
                } else if c == '}' {
                    depth -= 1;
                }
            }
        } else if !self.eof() && self.curr_char() == ';' {
            self.consume_char();
        }
    }

    fn parse_rule(&mut self) -> Option<Rule> {
        let selectors = self.parse_selectors();
        if selectors.is_empty() {
            // Error recovery: skip to next closing brace or block
            while !self.eof() && self.curr_char() != '}' && self.curr_char() != '{' {
                self.consume_char();
            }
            if !self.eof() && self.curr_char() == '{' {
                self.consume_char();
                let mut depth = 1;
                while !self.eof() && depth > 0 {
                    let c = self.consume_char();
                    if c == '{' { depth += 1; }
                    else if c == '}' { depth -= 1; }
                }
            } else if !self.eof() && self.curr_char() == '}' {
                self.consume_char();
            }
            return None;
        }

        self.consume_whitespace_and_comments();
        if self.curr_char() != '{' {
            while !self.eof() && self.curr_char() != '{' && self.curr_char() != '}' {
                self.consume_char();
            }
            if self.curr_char() == '{' {
                self.consume_char();
            } else {
                return None;
            }
        } else {
            self.consume_char(); // consume '{'
        }

        let declarations = self.parse_declarations();

        self.consume_whitespace_and_comments();
        if self.curr_char() == '}' {
            self.consume_char();
        }

        Some(Rule {
            selectors,
            declarations,
            media: self.media_context.clone(),
        })
    }

    fn parse_selectors(&mut self) -> Vec<Selector> {
        let mut selectors = Vec::new();
        loop {
            self.consume_whitespace_and_comments();
            if self.eof() || self.curr_char() == '{' {
                break;
            }
            if let Some(sel) = self.parse_selector() {
                selectors.push(sel);
            } else {
                // If this selector is invalid, skip until ',' or '{'
                while !self.eof() && self.curr_char() != ',' && self.curr_char() != '{' {
                    self.consume_char();
                }
            }
            self.consume_whitespace_and_comments();
            if self.curr_char() == ',' {
                self.consume_char();
            } else {
                break;
            }
        }
        selectors
    }

    fn parse_selector(&mut self) -> Option<Selector> {
        let mut parts = Vec::new();
        let mut had_whitespace_before = false;

        loop {
            let space = self.consume_whitespace_count();
            if space > 0 && !parts.is_empty() {
                had_whitespace_before = true;
            }

            if self.eof() || self.curr_char() == '{' || self.curr_char() == ',' {
                break;
            }

            if self.curr_char() == '>' {
                self.consume_char();
                parts.push(SelectorPart::ChildCombinator);
                had_whitespace_before = false;
                continue;
            }

            if self.curr_char() == '+' {
                self.consume_char();
                parts.push(SelectorPart::AdjacentSiblingCombinator);
                had_whitespace_before = false;
                continue;
            }

            if self.curr_char() == '~' {
                self.consume_char();
                parts.push(SelectorPart::GeneralSiblingCombinator);
                had_whitespace_before = false;
                continue;
            }

            if had_whitespace_before {
                if matches!(parts.last(), Some(SelectorPart::Simple(_))) {
                    parts.push(SelectorPart::DescendantCombinator);
                }
                had_whitespace_before = false;
            }

            if let Some(simple) = self.parse_simple_selector() {
                parts.push(SelectorPart::Simple(simple));
            } else {
                break;
            }
        }

        if parts.is_empty() {
            None
        } else {
            Some(Selector { parts })
        }
    }

    fn parse_simple_selector(&mut self) -> Option<SimpleSelector> {
        let mut selector = SimpleSelector::default();
        let mut parsed_any = false;

        if self.curr_char() == '*' {
            self.consume_char();
            selector.universal = true;
            parsed_any = true;
        } else if is_identifier_char(self.curr_char()) {
            selector.tag_name = Some(self.parse_identifier().to_ascii_lowercase());
            parsed_any = true;
        }

        while !self.eof() {
            match self.curr_char() {
                '#' => {
                    self.consume_char();
                    selector.id = Some(self.parse_identifier());
                    parsed_any = true;
                }
                '.' => {
                    self.consume_char();
                    selector.classes.push(self.parse_identifier());
                    parsed_any = true;
                }
                '[' => {
                    self.consume_char(); // consume '['
                    self.consume_whitespace();
                    let attr_name = self.consume_while(|c| is_identifier_char(c) || c == '-').to_ascii_lowercase();
                    self.consume_whitespace();
                    let mut op = None;
                    let mut val = None;
                    if self.curr_char() == '=' {
                        self.consume_char();
                        op = Some("=".to_string());
                    } else if (self.curr_char() == '~' || self.curr_char() == '|' || self.curr_char() == '^' || self.curr_char() == '$' || self.curr_char() == '*')
                        && self.peek_char(1) == '='
                    {
                        let c1 = self.consume_char();
                        let c2 = self.consume_char();
                        op = Some(format!("{}{}", c1, c2));
                    }
                    if op.is_some() {
                        self.consume_whitespace();
                        let quote = self.curr_char();
                        let attr_val = if quote == '"' || quote == '\'' {
                            self.consume_char();
                            let s = self.consume_while(|c| c != quote);
                            if self.curr_char() == quote {
                                self.consume_char();
                            }
                            s
                        } else {
                            self.consume_while(|c| c != ']' && !c.is_whitespace())
                        };
                        val = Some(attr_val);
                    }
                    self.consume_whitespace();
                    if self.curr_char() == ']' {
                        self.consume_char();
                    }
                    if !attr_name.is_empty() {
                        selector.attributes.push(AttributeSelector {
                            name: attr_name,
                            op,
                            value: val,
                        });
                        parsed_any = true;
                    }
                }
                ':' => {
                    self.consume_char();
                    // Optional double-colon for pseudo-elements (::before, ::after)
                    let is_double_colon = if self.curr_char() == ':' {
                        self.consume_char();
                        true
                    } else {
                        false
                    };
                    let pseudo = self.parse_identifier();
                    let pseudo_lower = pseudo.to_ascii_lowercase();
                    if self.curr_char() == '(' {
                        self.consume_char();
                        if pseudo_lower == "not" {
                            if let Some(inner) = self.parse_simple_selector() {
                                selector.not_selectors.push(inner);
                            }
                        }
                        // consume balanced parentheses
                        let mut depth = 1;
                        while !self.eof() && depth > 0 {
                            let c = self.consume_char();
                            if c == '(' {
                                depth += 1;
                            } else if c == ')' {
                                depth -= 1;
                            }
                        }
                    }
                    if is_double_colon
                        || matches!(
                            pseudo_lower.as_str(),
                            "before" | "after" | "placeholder" | "-webkit-scrollbar" | "selection" | "backdrop" | "marker"
                        )
                    {
                        selector.pseudo_element = Some(pseudo_lower);
                        parsed_any = true;
                    } else if pseudo_lower != "not" && !pseudo.is_empty() {
                        selector.pseudo_classes.push(pseudo_lower);
                        parsed_any = true;
                    }
                }
                _ => break,
            }
        }

        if parsed_any {
            Some(selector)
        } else {
            None
        }
    }

    fn parse_declarations(&mut self) -> Vec<Declaration> {
        let mut declarations = Vec::new();
        loop {
            self.consume_whitespace_and_comments();
            if self.eof() || self.curr_char() == '}' {
                break;
            }
            let (name, value_str, important) = self.parse_declaration_pair();
            if !name.is_empty() && !value_str.is_empty() {
                self.expand_and_add(&name, &value_str, important, &mut declarations);
            }
            self.consume_whitespace_and_comments();
            if self.curr_char() == ';' {
                self.consume_char();
            }
        }
        declarations
    }

    fn parse_declaration_pair(&mut self) -> (String, String, bool) {
        let parsed_name = self.parse_identifier();
        // Regular property names are case-insensitive, but custom property
        // (`--*`) names are case-sensitive per spec. github's theme sheets
        // define camelCase `--bgColor-default`, and lowercasing the key made
        // every later `var(--bgColor-default)` lookup miss.
        let name = if parsed_name.starts_with("--") {
            parsed_name
        } else {
            parsed_name.to_ascii_lowercase()
        };
        self.consume_whitespace();
        if self.curr_char() != ':' {
            while !self.eof() && self.curr_char() != ';' && self.curr_char() != '}' {
                self.consume_char();
            }
            return (String::new(), String::new(), false);
        }
        self.consume_char(); // consume ':'
        self.consume_whitespace();

        let mut value = String::new();
        while !self.eof() && self.curr_char() != ';' && self.curr_char() != '}' {
            if self.starts_with("/*") {
                self.consume_str("/*");
                while !self.eof() && !self.starts_with("*/") {
                    self.consume_char();
                }
                if self.starts_with("*/") {
                    self.consume_str("*/");
                }
                continue;
            }
            value.push(self.consume_char());
        }

        let mut trimmed = value.trim();
        let mut important = false;
        if trimmed.to_ascii_lowercase().ends_with("!important") {
            important = true;
            trimmed = trimmed[..trimmed.len() - "!important".len()].trim();
        } else if let Some(stripped) = trimmed.strip_suffix("! important") {
            important = true;
            trimmed = stripped.trim();
        }

        (name, trimmed.to_string(), important)
    }

    fn split_css_tokens(s: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let mut paren_depth: usize = 0;
        for c in s.chars() {
            if c == '(' {
                paren_depth += 1;
                cur.push(c);
            } else if c == ')' {
                paren_depth = paren_depth.saturating_sub(1);
                cur.push(c);
            } else if c.is_whitespace() && paren_depth == 0 {
                if !cur.is_empty() {
                    tokens.push(cur);
                    cur = String::new();
                }
            } else {
                cur.push(c);
            }
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        tokens
    }

    fn expand_and_add(&self, name: &str, raw_value: &str, important: bool, out: &mut Vec<Declaration>) {
        let tokens = Self::split_css_tokens(raw_value);
        if tokens.is_empty() {
            return;
        }

        // Shorthand for margin & padding: 1, 2, 3, or 4 values
        if name == "margin" || name == "padding" {
            let (top, right, bottom, left) = match tokens.len() {
                1 => (&tokens[0], &tokens[0], &tokens[0], &tokens[0]),
                2 => (&tokens[0], &tokens[1], &tokens[0], &tokens[1]),
                3 => (&tokens[0], &tokens[1], &tokens[2], &tokens[1]),
                _ => (&tokens[0], &tokens[1], &tokens[2], &tokens[3]),
            };
            for (side, val) in [("-top", top), ("-right", right), ("-bottom", bottom), ("-left", left)] {
                if let Some(v) = parse_value_str(val) {
                    out.push(Declaration {
                        name: format!("{}{}", name, side),
                        value: v,
                        important,
                    });
                }
            }
            return;
        }

        // Shorthand for border: e.g. "1px solid #ccc"
        if name == "border" {
            for token in &tokens {
                if let Some(v) = parse_value_str(token) {
                    match &v {
                        Value::Length(..) => {
                            for side in ["top", "right", "bottom", "left"] {
                                out.push(Declaration {
                                    name: format!("border-{}-width", side),
                                    value: v.clone(),
                                    important,
                                });
                            }
                        }
                        Value::ColorValue(..) => {
                            for side in ["top", "right", "bottom", "left"] {
                                out.push(Declaration {
                                    name: format!("border-{}-color", side),
                                    value: v.clone(),
                                    important,
                                });
                            }
                        }
                        Value::Keyword(k) if k.starts_with("var(") => {
                            for side in ["top", "right", "bottom", "left"] {
                                out.push(Declaration {
                                    name: format!("border-{}-color", side),
                                    value: v.clone(),
                                    important,
                                });
                            }
                        }
                        Value::Keyword(k) if matches!(k.as_str(), "solid" | "dashed" | "dotted" | "none") => {
                            for side in ["top", "right", "bottom", "left"] {
                                out.push(Declaration {
                                    name: format!("border-{}-style", side),
                                    value: v.clone(),
                                    important,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        // Shorthand for side borders: border-top, border-bottom, etc.
        if matches!(name, "border-top" | "border-bottom" | "border-left" | "border-right") {
            let side = &name["border-".len()..];
            for token in &tokens {
                if let Some(v) = parse_value_str(token) {
                    match &v {
                        Value::Length(..) => {
                            out.push(Declaration {
                                name: format!("border-{}-width", side),
                                value: v.clone(),
                                important,
                            });
                        }
                        Value::ColorValue(..) => {
                            out.push(Declaration {
                                name: format!("border-{}-color", side),
                                value: v.clone(),
                                important,
                            });
                        }
                        Value::Keyword(k) if k.starts_with("var(") => {
                            out.push(Declaration {
                                name: format!("border-{}-color", side),
                                value: v.clone(),
                                important,
                            });
                        }
                        Value::Keyword(k) if matches!(k.as_str(), "solid" | "dashed" | "dotted" | "none") => {
                            out.push(Declaration {
                                name: format!("border-{}-style", side),
                                value: v.clone(),
                                important,
                            });
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        // Shorthand for background: e.g. "#fff", "transparent", or "#fff url(...) no-repeat"
        if name == "background" {
            let mut found_color = false;
            for token in &tokens {
                if let Some(v) = parse_value_str(token) {
                    if matches!(&v, Value::ColorValue(..))
                        || matches!(&v, Value::Keyword(k) if k == "transparent" || k.starts_with("var("))
                    {
                        out.push(Declaration {
                            name: "background-color".to_string(),
                            value: v,
                            important,
                        });
                        found_color = true;
                        break;
                    }
                }
            }
            if !found_color && tokens.len() == 1 {
                if let Some(v) = parse_value_str(raw_value) {
                    out.push(Declaration {
                        name: "background-color".to_string(),
                        value: v,
                        important,
                    });
                }
            }
            return;
        }

        if let Some(v) = parse_value_str(raw_value) {
            out.push(Declaration {
                name: name.to_string(),
                value: v,
                important,
            });
        }
    }

    fn parse_identifier(&mut self) -> String {
        self.consume_while(is_identifier_char)
    }

    fn consume_whitespace(&mut self) {
        self.consume_while(char::is_whitespace);
    }

    fn consume_whitespace_count(&mut self) -> usize {
        let start = self.pos;
        self.consume_whitespace();
        self.pos - start
    }

    fn consume_whitespace_and_comments(&mut self) {
        loop {
            self.consume_whitespace();
            if self.starts_with("/*") {
                self.consume_str("/*");
                while !self.eof() && !self.starts_with("*/") {
                    self.consume_char();
                }
                if self.starts_with("*/") {
                    self.consume_str("*/");
                }
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, prefix: &str) -> bool {
        let prefix_chars: Vec<char> = prefix.chars().collect();
        if self.pos + prefix_chars.len() > self.input.len() {
            return false;
        }
        for (i, &c) in prefix_chars.iter().enumerate() {
            if self.input[self.pos + i] != c {
                return false;
            }
        }
        true
    }

    fn curr_char(&self) -> char {
        if self.pos < self.input.len() {
            self.input[self.pos]
        } else {
            '\0'
        }
    }

    fn peek_char(&self, offset: usize) -> char {
        if self.pos + offset < self.input.len() {
            self.input[self.pos + offset]
        } else {
            '\0'
        }
    }

    fn consume_char(&mut self) -> char {
        let c = self.curr_char();
        if self.pos < self.input.len() {
            self.pos += 1;
        }
        c
    }

    fn consume_str(&mut self, s: &str) {
        for _ in s.chars() {
            self.consume_char();
        }
    }

    fn consume_while<F>(&mut self, test: F) -> String
    where
        F: Fn(char) -> bool,
    {
        let mut result = String::new();
        while !self.eof() && test(self.curr_char()) {
            result.push(self.consume_char());
        }
        result
    }

    fn eof(&self) -> bool {
        self.pos >= self.input.len()
    }
}

fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

pub fn parse_value_str(s: &str) -> Option<Value> {
    let s = s.trim();

    // Preserve CSS variable reference
    if s.starts_with("var(") && s.ends_with(')') {
        return Some(Value::Keyword(s.to_string()));
    }

    // Check color: hex or rgb/rgba or named
    if let Some(c) = parse_color(s) {
        return Some(Value::ColorValue(c));
    }

    // Check length with unit
    if let Some(val) = parse_length(s) {
        return Some(val);
    }

    // Check pure number
    if let Ok(num) = s.parse::<f32>() {
        return Some(Value::Number(num));
    }

    // Check string literal: "..." or '...'
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return Some(Value::StringLiteral(s[1..s.len() - 1].to_string()));
    }

    // Keyword
    Some(Value::Keyword(s.to_ascii_lowercase()))
}

/// The declaration text a value was written as. A custom property is stored
/// parsed, but `var()` pastes it back into another value, so the text has to
/// survive the round trip or `padding: var(--x)` would lose its unit.
pub fn value_to_css_text(v: &Value) -> Option<String> {
    match v {
        Value::Keyword(s) | Value::StringLiteral(s) => Some(s.clone()),
        Value::Number(n) => Some(number_text(*n)),
        Value::Length(n, unit) => Some(format!("{}{}", number_text(*n), unit_text(*unit)?)),
        Value::ColorValue(c) => Some(if c.a == 255 {
            format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
        } else {
            format!(
                "rgba({}, {}, {}, {})",
                c.r,
                c.g,
                c.b,
                number_text(c.a as f32 / 255.0)
            )
        }),
    }
}

fn number_text(n: f32) -> String {
    if n.is_finite() && n == n.trunc() {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn unit_text(unit: Unit) -> Option<&'static str> {
    match unit {
        Unit::Px => Some("px"),
        Unit::Em => Some("em"),
        Unit::Rem => Some("rem"),
        Unit::Percent => Some("%"),
        Unit::Pt => Some("pt"),
        Unit::Vh => Some("vh"),
        Unit::Vw => Some("vw"),
    }
}

/// Evaluates a media query against the viewport. Comma-separated alternatives
/// are ORs, `and` conjuncts are ANDs. Width and height conditions compare
/// against the real viewport; `screen`/`all` match and `print` does not. The
/// user-preference features stand in for a light, motion-enabled system:
/// `prefers-color-scheme: dark` does not match, everything unknown does, so an
/// engine that cannot know stays permissive instead of dropping whole blocks.
pub fn media_query_matches(query: &str, viewport: (f32, f32)) -> bool {
    query
        .split(',')
        .any(|alternative| media_alternative_matches(alternative.trim(), viewport))
}

fn media_alternative_matches(query: &str, viewport: (f32, f32)) -> bool {
    let mut matched = true;
    for conjunct in query.split(" and ") {
        let c = conjunct.trim();
        let c = c.strip_prefix("only ").unwrap_or(c);
        // `@media not print` inverts one conjunct; a leading `not` is rare
        // enough that mirroring it here keeps the meaning instead of dropping it.
        let (invert, c) = match c.strip_prefix("not ") {
            Some(rest) => (true, rest.trim()),
            None => (false, c),
        };
        let feature_matches = match c {
            "" => true,
            "screen" | "all" => true,
            "print" => false,
            feature => media_feature_matches(feature, viewport),
        };
        matched &= feature_matches != invert;
    }
    matched
}

/// One `(feature: value)` conjunct, parentheses and colon included.
fn media_feature_matches(feature: &str, viewport: (f32, f32)) -> bool {
    let inner = feature
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(feature);
    let Some((name, value)) = inner.split_once(':') else {
        // A conjunct without a colon (`(color)`, `(pointer)`) names a feature
        // the engine cannot sense; permissive keeps the block.
        return true;
    };
    let name = name.trim();
    let value = value.trim();
    let (width, height) = viewport;
    match name {
        "min-width" => parse_media_length(value).is_some_and(|v| width >= v),
        "max-width" => parse_media_length(value).is_some_and(|v| width <= v),
        "min-height" => parse_media_length(value).is_some_and(|v| height >= v),
        "max-height" => parse_media_length(value).is_some_and(|v| height <= v),
        "width" => parse_media_length(value).is_some_and(|v| (width - v).abs() < 1.0),
        "height" => parse_media_length(value).is_some_and(|v| (height - v).abs() < 1.0),
        "orientation" => {
            let landscape = width >= height;
            if value == "landscape" { landscape } else { !landscape }
        }
        // The engine paints one fixed light scheme and never animates, so a
        // dark-scheme block must not leak in; everything else is ours to keep.
        "prefers-color-scheme" => value != "dark",
        "prefers-reduced-motion" => true,
        // Unknown feature: permissive.
        _ => true,
    }
}

/// `800px`, `50em`, `31.25rem`, a bare `800`. Unknown units read as pixels so a
/// value is never silently dropped from the comparison.
fn parse_media_length(text: &str) -> Option<f32> {
    let end = text
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.' && *c != '-')
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(end);
    let n: f32 = digits.parse().ok()?;
    Some(match unit.trim() {
        "" | "px" => n,
        "em" | "rem" => n * 16.0,
        "pt" => n * 96.0 / 72.0,
        "vh" => n * viewport_size_of().1,
        "vw" => n * viewport_size_of().0,
        _ => n,
    })
}

fn viewport_size_of() -> (f32, f32) {
    crate::layout::viewport_size()
}

/// `var(--x)` is not a value, it is a pointer at text written somewhere else,
/// and real stylesheets put that pointer *inside* another value:
/// `calc(100% - var(--side))`, `rgb(var(--r) var(--g) var(--b))`. Only a whole
/// value that was exactly one `var()` used to be resolved here, so every token
/// used inside a function silently disappeared. Substitution therefore happens
/// on the text, before the text is parsed.
pub fn substitute_vars(raw: &str, custom: &HashMap<String, Value>, depth: usize) -> String {
    if depth > 8 {
        return raw.to_string();
    }
    let lowered = raw.to_ascii_lowercase();
    let Some(open) = lowered.find("var(") else {
        return raw.to_string();
    };
    let inner_start = open + "var(".len();
    let Some(close) = matching_paren(raw, inner_start) else {
        return raw.to_string();
    };
    let call = &raw[inner_start..close];
    let (name, fallback) = match split_at_top_level_comma(call) {
        Some((name, fb)) => (name.trim(), Some(fb.trim())),
        None => (call.trim(), None),
    };

    let pasted = match custom.get(name) {
        Some(v) => value_to_css_text(v).unwrap_or_default(),
        None => match fallback {
            Some(fb) => fb.to_string(),
            // Nothing to paste. Leaving the reference in place keeps the value
            // unparsable, which is what CSS asks for an undefined variable.
            None => return raw.to_string(),
        },
    };
    let rebuilt = format!("{}{}{}", &raw[..open], pasted, &raw[close + 1..]);
    substitute_vars(&rebuilt, custom, depth + 1)
}

/// Byte index of the `)` that closes the `(` just before `from`.
fn matching_paren(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// `var(--x, )` splits only on a comma outside every parenthesis, so a
/// fallback that is itself a function call survives intact.
fn split_at_top_level_comma(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => return Some((&s[..i], &s[i + 1..])),
            _ => {}
        }
    }
    None
}

fn parse_length(s: &str) -> Option<Value> {
    let s_lower = s.to_ascii_lowercase();
    let (num_str, unit) = if let Some(n) = s_lower.strip_suffix("px") {
        (n, Unit::Px)
    } else if let Some(n) = s_lower.strip_suffix("rem") {
        (n, Unit::Rem)
    } else if let Some(n) = s_lower.strip_suffix("em") {
        (n, Unit::Em)
    } else if let Some(n) = s_lower.strip_suffix('%') {
        (n, Unit::Percent)
    } else if let Some(n) = s_lower.strip_suffix("pt") {
        (n, Unit::Pt)
    } else if let Some(n) = s_lower.strip_suffix("vh") {
        (n, Unit::Vh)
    } else if let Some(n) = s_lower.strip_suffix("vw") {
        (n, Unit::Vw)
    } else {
        return None;
    };

    num_str.trim().parse::<f32>().ok().map(|num| Value::Length(num, unit))
}

/// True when a value is one of the CSS math functions. Real stylesheets size
/// almost everything responsive text and spacing with `clamp()`, `min()` or
/// `max()`, so a value left as a bare keyword silently drops the declaration.
pub fn is_math_function(text: &str) -> bool {
    let t = text.trim_start().to_ascii_lowercase();
    t.starts_with("calc(") || t.starts_with("min(") || t.starts_with("max(") || t.starts_with("clamp(")
}

/// Splits a math function's argument list on top-level commas.
fn split_math_args(s: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    args.push(&s[start..]);
    args
}

/// Evaluates `calc()`, `min()`, `max()` and `clamp()` into a single number.
///
/// `atom` resolves one plain token (`2rem`, `50%`, `12`) to pixels with the
/// caller's unit rules — percentages and `em` mean different things for a font
/// size than for a padding — and is never called for a nested function.
pub fn eval_math_len<F>(text: &str, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    let t = text.trim();
    let open = t.find('(')?;
    if !t.ends_with(')') || open + 1 > t.len() - 1 {
        return None;
    }
    math_function(&t[..open], &t[open + 1..t.len() - 1], atom)
}

fn math_function<F>(name: &str, inner: &str, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    match name.trim().to_ascii_lowercase().as_str() {
        "calc" => math_value(inner, atom),
        "min" | "max" => {
            let mut iter = split_math_args(inner).into_iter();
            let mut best = math_value(iter.next()?, atom)?;
            for arg in iter {
                let v = math_value(arg, atom)?;
                best = if name.eq_ignore_ascii_case("min") { best.min(v) } else { best.max(v) };
            }
            Some(best)
        }
        "clamp" => {
            let args = split_math_args(inner);
            if args.len() != 3 {
                return None;
            }
            let lo = math_value(args[0], atom)?;
            let val = math_value(args[1], atom)?;
            let hi = math_value(args[2], atom)?;
            Some(lo.max(val.min(hi)))
        }
        _ => None,
    }
}

/// One complete argument: a nested function, a compound expression such as
/// `100vh - 72px`, or a single length token.
fn math_value<F>(text: &str, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let v = math_sum(s, &mut i, atom)?;
    math_skip_ws(s, &mut i);
    if i < s.len() {
        return None;
    }
    Some(v)
}

fn math_skip_ws(s: &str, i: &mut usize) {
    let bytes = s.as_bytes();
    while *i < bytes.len() && (bytes[*i] as char).is_ascii_whitespace() {
        *i += 1;
    }
}

fn math_sum<F>(s: &str, i: &mut usize, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    let mut value = math_product(s, i, atom)?;
    loop {
        math_skip_ws(s, i);
        match s.as_bytes().get(*i).copied() {
            Some(b'+') => {
                *i += 1;
                value += math_product(s, i, atom)?;
            }
            Some(b'-') => {
                *i += 1;
                value -= math_product(s, i, atom)?;
            }
            _ => return Some(value),
        }
    }
}

fn math_product<F>(s: &str, i: &mut usize, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    let mut value = math_unary(s, i, atom)?;
    loop {
        math_skip_ws(s, i);
        match s.as_bytes().get(*i).copied() {
            Some(b'*') => {
                *i += 1;
                value *= math_unary(s, i, atom)?;
            }
            Some(b'/') => {
                *i += 1;
                let rhs = math_unary(s, i, atom)?;
                if rhs != 0.0 {
                    value /= rhs;
                }
            }
            _ => return Some(value),
        }
    }
}

fn math_unary<F>(s: &str, i: &mut usize, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    math_skip_ws(s, i);
    if s.as_bytes().get(*i) == Some(&b'-') {
        *i += 1;
        return math_unary(s, i, atom).map(|v| -v);
    }
    if s.as_bytes().get(*i) == Some(&b'+') {
        *i += 1;
        return math_unary(s, i, atom);
    }
    math_primary(s, i, atom)
}

fn math_primary<F>(s: &str, i: &mut usize, atom: F) -> Option<f32>
where
    F: Fn(&str) -> Option<f32> + Copy,
{
    math_skip_ws(s, i);
    if s.as_bytes().get(*i) == Some(&b'(') {
        *i += 1;
        let value = math_sum(s, i, atom)?;
        math_skip_ws(s, i);
        if s.as_bytes().get(*i) != Some(&b')') {
            return None;
        }
        *i += 1;
        return Some(value);
    }

    let start = *i;
    let bytes = s.as_bytes();
    while *i < bytes.len() {
        let c = bytes[*i] as char;
        if c.is_ascii_alphanumeric() || c == '.' || c == '%' {
            *i += 1;
        } else {
            break;
        }
    }
    if *i < bytes.len() && bytes[*i] == b'(' {
        // A nested function keeps its own name and argument list.
        let name = s[start..*i].to_string();
        *i += 1;
        let inner_start = *i;
        let mut depth = 1usize;
        while *i < bytes.len() {
            match bytes[*i] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            *i += 1;
        }
        if *i >= bytes.len() {
            return None;
        }
        let inner = s[inner_start..*i].to_string();
        *i += 1;
        return math_function(&name, &inner, atom);
    }

    if *i == start {
        return None;
    }
    atom(&s[start..*i])
}

pub fn parse_color(s: &str) -> Option<CssColor> {
    let s = s.trim();
    if s.starts_with('#') {
        let hex = &s[1..];
        // Non-hex bytes can still be multi-byte characters, and the fixed
        // offsets below would cut one in half.
        if !hex.is_ascii() {
            return None;
        }
        match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()?;
                Some(CssColor::new(r, g, b, 255))
            }
            4 => {
                let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()?;
                let a = u8::from_str_radix(&hex[3..4].repeat(2), 16).ok()?;
                Some(CssColor::new(r, g, b, a))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(CssColor::new(r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(CssColor::new(r, g, b, a))
            }
            _ => None,
        }
    } else if s.starts_with("rgb(") && s.ends_with(')') {
        let inner = &s[4..s.len() - 1];
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            Some(CssColor::new(r, g, b, 255))
        } else {
            None
        }
    } else if s.starts_with("rgba(") && s.ends_with(')') {
        let inner = &s[5..s.len() - 1];
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 4 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            let a_f = parts[3].parse::<f32>().ok()?;
            let a = (a_f * 255.0).clamp(0.0, 255.0) as u8;
            Some(CssColor::new(r, g, b, a))
        } else {
            None
        }
    } else if (s.starts_with("hsl(") || s.starts_with("hsla(")) && s.ends_with(')') {
        let prefix_len = if s.starts_with("hsla(") { 5 } else { 4 };
        let inner = &s[prefix_len..s.len() - 1];
        let parts: Vec<&str> = if inner.contains(',') {
            inner.split(',').map(|p| p.trim()).collect()
        } else {
            inner.split_whitespace().collect()
        };
        if parts.len() >= 3 {
            let h = parts[0].trim_end_matches("deg").parse::<f32>().ok()?;
            let s_val = parts[1].trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let l_val = parts[2].trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let a = if parts.len() >= 4 {
                let a_str = parts[3].trim_start_matches('/').trim();
                if a_str.ends_with('%') {
                    (a_str.trim_end_matches('%').parse::<f32>().ok()? / 100.0 * 255.0).clamp(0.0, 255.0) as u8
                } else {
                    (a_str.parse::<f32>().ok()? * 255.0).clamp(0.0, 255.0) as u8
                }
            } else {
                255
            };
            let (r, g, b) = hsl_to_rgb(h, s_val, l_val);
            Some(CssColor::new(r, g, b, a))
        } else {
            None
        }
    } else {
        match s.to_ascii_lowercase().as_str() {
            "transparent" => Some(CssColor::TRANSPARENT),
            "black" => Some(CssColor::new(0, 0, 0, 255)),
            "white" => Some(CssColor::new(255, 255, 255, 255)),
            "red" => Some(CssColor::new(230, 50, 50, 255)),
            "green" => Some(CssColor::new(40, 167, 69, 255)),
            "blue" => Some(CssColor::new(26, 115, 232, 255)),
            "yellow" => Some(CssColor::new(241, 196, 15, 255)),
            "purple" => Some(CssColor::new(142, 68, 173, 255)),
            "orange" => Some(CssColor::new(230, 126, 34, 255)),
            "gray" | "grey" => Some(CssColor::new(128, 128, 128, 255)),
            "darkgray" | "darkgrey" => Some(CssColor::new(60, 64, 67, 255)),
            "lightgray" | "lightgrey" => Some(CssColor::new(220, 220, 220, 255)),
            "navy" => Some(CssColor::new(0, 0, 128, 255)),
            "teal" => Some(CssColor::new(0, 128, 128, 255)),
            "silver" => Some(CssColor::new(192, 192, 192, 255)),
            "cyan" | "aqua" => Some(CssColor::new(0, 255, 255, 255)),
            "magenta" | "fuchsia" => Some(CssColor::new(255, 0, 255, 255)),
            _ => None,
        }
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = ((h % 360.0) + 360.0) % 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h / 60.0;
    let x = c * (1.0 - ((h_prime % 2.0) - 1.0).abs());
    let (r1, g1, b1) = if h_prime < 1.0 {
        (c, x, 0.0)
    } else if h_prime < 2.0 {
        (x, c, 0.0)
    } else if h_prime < 3.0 {
        (0.0, c, x)
    } else if h_prime < 4.0 {
        (0.0, x, c)
    } else if h_prime < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c / 2.0;
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}
