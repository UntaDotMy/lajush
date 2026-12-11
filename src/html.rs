//! HTML read as markdown, for `fetch`: headings, paragraphs, links (made
//! absolute against the page's address), lists, code, quotes, emphasis,
//! images and simple tables. Scripts, styles, the head and other parts
//! no reader sees are left out. A small, forgiving tokenizer of its own,
//! enough for what pages hold; it never fails, at worst it keeps text.

/// Elements whose content is not shown.
const HIDDEN: &[&str] = &["head", "script", "style", "noscript", "template", "svg", "iframe", "object", "canvas", "select"];

/// Elements that start and end a block.
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "header",
    "footer",
    "aside",
    "nav",
    "form",
    "figure",
    "figcaption",
    "details",
    "summary",
    "address",
    "dl",
    "dt",
    "dd",
    "fieldset",
    "center",
];

/// The markdown of `html`, links made absolute against `base`.
pub fn to_markdown(html: &str, base: &str) -> String {
    let mut w = Writer { out: String::new(), base: base.to_owned(), ..Writer::default() };
    let b = html.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            if html[i..].starts_with("<!--") {
                i = html[i + 4..].find("-->").map_or(b.len(), |e| i + 4 + e + 3);
                continue;
            }
            if let Some(end) = tag_end(html, i) {
                let tag = parse_tag(&html[i + 1..end]);
                i = end + 1;
                if let Some(tag) = tag {
                    // The content of a hidden element is skipped whole.
                    if !tag.closing && HIDDEN.contains(&tag.name.as_str()) && !tag.self_closing {
                        let close = format!("</{}", tag.name);
                        let lower = html[i..].to_ascii_lowercase();
                        i = lower.find(&close).map_or(b.len(), |at| {
                            let after = i + at;
                            html[after..].find('>').map_or(b.len(), |gt| after + gt + 1)
                        });
                        continue;
                    }
                    w.tag(&tag);
                }
                continue;
            }
        }
        let next = b[i + 1..].iter().position(|&c| c == b'<').map_or(b.len(), |at| i + 1 + at);
        w.text(&decode_entities(&html[i..next]));
        i = next;
    }
    w.finish()
}

/// Where the tag starting at `start` ends (its `>`), quotes respected.
fn tag_end(html: &str, start: usize) -> Option<usize> {
    let b = html.as_bytes();
    let first = *b.get(start + 1)?;
    if !(first.is_ascii_alphabetic() || first == b'/' || first == b'!' || first == b'?') {
        return None;
    }
    let mut quote = None;
    for (k, &c) in b.iter().enumerate().skip(start + 1) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Some(k),
            None => {}
        }
    }
    None
}

#[derive(Debug, Default, PartialEq)]
struct Tag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(String, String)>,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// The inside of `<…>`; `None` for `<!doctype>` and `<?…?>`.
fn parse_tag(inner: &str) -> Option<Tag> {
    if inner.starts_with('!') || inner.starts_with('?') {
        return None;
    }
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let self_closing = inner.trim_end().ends_with('/');
    let inner = inner.trim_end().trim_end_matches('/');
    let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
    let name = inner[..name_end].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let rest = &inner[name_end..];
    let chars: Vec<char> = rest.chars().collect();
    let mut k = 0;
    while k < chars.len() {
        while k < chars.len() && chars[k].is_whitespace() {
            k += 1;
        }
        let start = k;
        while k < chars.len() && !chars[k].is_whitespace() && chars[k] != '=' {
            k += 1;
        }
        let key: String = chars[start..k].iter().collect::<String>().to_ascii_lowercase();
        while k < chars.len() && chars[k].is_whitespace() {
            k += 1;
        }
        let mut value = String::new();
        if k < chars.len() && chars[k] == '=' {
            k += 1;
            while k < chars.len() && chars[k].is_whitespace() {
                k += 1;
            }
            if k < chars.len() && (chars[k] == '"' || chars[k] == '\'') {
                let q = chars[k];
                k += 1;
                let vs = k;
                while k < chars.len() && chars[k] != q {
                    k += 1;
                }
                value = chars[vs..k].iter().collect();
                k += 1;
            } else {
                let vs = k;
                while k < chars.len() && !chars[k].is_whitespace() {
                    k += 1;
                }
                value = chars[vs..k].iter().collect();
            }
        }
        if !key.is_empty() {
            attrs.push((key, decode_entities(&value)));
        }
    }
    (!name.is_empty()).then_some(Tag { name, closing, self_closing, attrs })
}

/// `&amp;`, `&#39;`, `&#x27;` and the named entities pages use most.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let decoded = end.filter(|&e| rest.as_bytes().get(e) == Some(&b';')).and_then(|e| entity(&rest[1..e]).map(|c| (c, e + 1)));
        match decoded {
            Some((c, len)) => {
                out.push_str(&c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<String> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code).map(String::from);
    }
    let c = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "laquo" => "«",
        "raquo" => "»",
        "middot" => "·",
        "bull" => "•",
        "times" => "×",
        "rarr" => "→",
        "larr" => "←",
        "deg" => "°",
        "euro" => "€",
        "pound" => "£",
        _ => return None,
    };
    Some(c.to_owned())
}

/// `href` made absolute against `base`; `None` for links nowhere (`#…`,
/// `javascript:`).
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') || href.starts_with("javascript:") {
        return None;
    }
    if href.contains("://") || href.starts_with("mailto:") || href.starts_with("data:") {
        return Some(href.to_owned());
    }
    let (scheme, after) = base.split_once("://")?;
    if let Some(rest) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    let host_end = after.find('/').unwrap_or(after.len());
    let origin = format!("{scheme}://{}", &after[..host_end]);
    let path = &after[host_end..];
    let path = path.split(['?', '#']).next().unwrap_or("");
    if href.starts_with('/') {
        return Some(format!("{origin}{}", normalize(href)));
    }
    if href.starts_with('?') {
        return Some(format!("{origin}{path}{href}"));
    }
    let dir = path.rsplit_once('/').map_or("/", |(d, _)| d);
    Some(format!("{origin}{}", normalize(&format!("{dir}/{href}"))))
}

/// `a/./b/../c` as `a/c`.
fn normalize(path: &str) -> String {
    let (path, tail) = match path.find(['?', '#']) {
        Some(at) => path.split_at(at),
        None => (path, ""),
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            _ => parts.push(part),
        }
    }
    let mut joined = parts.join("/");
    if (path.ends_with("/.") || path.ends_with("/..")) && !joined.ends_with('/') {
        joined.push('/');
    }
    format!("{joined}{tail}")
}

#[derive(Default)]
struct Writer {
    out: String,
    base: String,
    /// Inside `<pre>`, how deep.
    pre: usize,
    /// Open lists: ordered, and the next number.
    lists: Vec<(bool, usize)>,
    /// Open links: their target and where their text starts.
    links: Vec<(Option<String>, usize)>,
    /// Open quotes: where their text starts.
    quotes: Vec<usize>,
    /// Cells in the current table row, and whether the row is the first.
    row_cells: usize,
    rows: usize,
    first_row_cells: usize,
}

impl Writer {
    /// Ends the current line with `n` line breaks in all (`n` = 2 leaves a
    /// blank line).
    fn breaks(&mut self, n: usize) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if self.out.is_empty() {
            return;
        }
        let have = self.out.len() - self.out.trim_end_matches('\n').len();
        for _ in have..n {
            self.out.push('\n');
        }
    }

    fn text(&mut self, text: &str) {
        if self.pre > 0 {
            self.out.push_str(text);
            return;
        }
        let starts_blank = text.starts_with(|c: char| c.is_whitespace());
        let ends_blank = text.ends_with(|c: char| c.is_whitespace());
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            if !text.is_empty() && !self.out.is_empty() && !self.out.ends_with([' ', '\n']) {
                self.out.push(' ');
            }
            return;
        }
        if starts_blank && !self.out.is_empty() && !self.out.ends_with([' ', '\n']) {
            self.out.push(' ');
        }
        self.out.push_str(&words.join(" "));
        if ends_blank {
            self.out.push(' ');
        }
    }

    /// Text at the start of a line inside a list item: its indent.
    fn indent(&self) -> String {
        "  ".repeat(self.lists.len().saturating_sub(1))
    }

    fn tag(&mut self, tag: &Tag) {
        let name = tag.name.as_str();
        match (name, tag.closing) {
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                self.breaks(2);
                let level = usize::from(name.as_bytes()[1] - b'0');
                self.out.push_str(&"#".repeat(level));
                self.out.push(' ');
            }
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => self.breaks(2),
            (_, _) if BLOCKS.contains(&name) => self.breaks(if name == "div" { 1 } else { 2 }),
            ("br", _) => {
                while self.out.ends_with(' ') {
                    self.out.pop();
                }
                self.out.push('\n');
            }
            ("hr", false) => {
                self.breaks(2);
                self.out.push_str("---");
                self.breaks(2);
            }
            ("ul" | "ol", false) => {
                self.breaks(if self.lists.is_empty() { 2 } else { 1 });
                self.lists.push((name == "ol", tag.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1)));
            }
            ("ul" | "ol", true) => {
                self.lists.pop();
                self.breaks(if self.lists.is_empty() { 2 } else { 1 });
            }
            ("li", false) => {
                self.breaks(1);
                let indent = self.indent();
                let marker = match self.lists.last_mut() {
                    Some((true, n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "- ".to_owned(),
                };
                self.out.push_str(&indent);
                self.out.push_str(&marker);
            }
            ("li", true) => self.breaks(1),
            ("pre", false) => {
                self.breaks(2);
                self.out.push_str("```\n");
                self.pre += 1;
            }
            ("pre", true) => {
                self.pre = self.pre.saturating_sub(1);
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.out.push_str("```");
                self.breaks(2);
            }
            ("code" | "kbd" | "samp" | "tt", _) if self.pre == 0 => self.out.push('`'),
            ("strong" | "b", _) => self.out.push_str("**"),
            ("em" | "i", _) => self.out.push('*'),
            ("del" | "s" | "strike", _) => self.out.push_str("~~"),
            ("a", false) => {
                let target = tag.attr("href").and_then(|h| resolve(&self.base, h));
                self.links.push((target, self.out.len()));
            }
            ("a", true) => {
                if let Some((Some(target), start)) = self.links.pop()
                    && let Some(text) = self.out.get(start..).map(|t| t.trim().to_owned())
                    && !text.is_empty()
                {
                    self.out.truncate(start);
                    self.out.push_str(&format!("[{text}]({target})"));
                }
            }
            ("img", _) => {
                if let Some(src) = tag.attr("src").and_then(|s| resolve(&self.base, s)) {
                    let alt = tag.attr("alt").unwrap_or("");
                    self.out.push_str(&format!("![{alt}]({src})"));
                }
            }
            ("blockquote", false) => {
                self.breaks(2);
                self.quotes.push(self.out.len());
            }
            ("blockquote", true) => {
                if let Some(start) = self.quotes.pop()
                    && let Some(inner) = self.out.get(start..).map(|t| t.trim().to_owned())
                {
                    self.out.truncate(start);
                    let quoted: Vec<String> = inner.lines().map(|l| if l.is_empty() { ">".to_owned() } else { format!("> {l}") }).collect();
                    self.out.push_str(&quoted.join("\n"));
                }
                self.breaks(2);
            }
            ("table", false) => {
                self.breaks(2);
                self.rows = 0;
            }
            ("table", true) => self.breaks(2),
            ("tr", false) => {
                self.breaks(1);
                self.out.push('|');
                self.row_cells = 0;
            }
            ("tr", true) => {
                self.rows += 1;
                if self.rows == 1 {
                    self.first_row_cells = self.row_cells;
                    self.out.push('\n');
                    self.out.push('|');
                    self.out.push_str(&" --- |".repeat(self.first_row_cells.max(1)));
                }
                self.breaks(1);
            }
            ("td" | "th", false) => self.out.push(' '),
            ("td" | "th", true) => {
                while self.out.ends_with(' ') {
                    self.out.pop();
                }
                self.out.push_str(" |");
                self.row_cells += 1;
            }
            _ => {}
        }
    }

    fn finish(self) -> String {
        let mut lines: Vec<&str> = self.out.lines().map(str::trim_end).collect();
        // No more than one blank line in a row.
        lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
        let text = lines.join("\n");
        let text = text.trim_matches('\n');
        if text.is_empty() { String::new() } else { format!("{text}\n") }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_entities, resolve, to_markdown};

    #[test]
    fn pages_read_as_markdown() {
        let html = "<html><head><title>T</title></head><body><h2>Title</h2><p>A <em>b</em> <a href=\"x/y\">link</a></p>\
                    <ol><li>one</li><li>two</li></ol><blockquote><p>said</p></blockquote>\
                    <table><tr><th>k</th><th>v</th></tr><tr><td>a</td><td>1</td></tr></table></body></html>";
        assert_eq!(
            to_markdown(html, "https://e.org/dir/page"),
            "## Title\n\nA *b* [link](https://e.org/dir/x/y)\n\n1. one\n2. two\n\n> said\n\n| k | v |\n| --- | --- |\n| a | 1 |\n"
        );
    }

    #[test]
    fn text_outside_ascii_is_kept() {
        let page = "<p>é</p><p>日本 <a href=\"/x\">リンク</a></p>";
        assert_eq!(to_markdown(page, "https://e.org/"), "é\n\n日本 [リンク](https://e.org/x)\n");
        // A link closed after the quote around it was rewritten starts inside
        // a character now: its text is left as it is, never a panic.
        assert_eq!(to_markdown("<blockquote>日<a href=\"/a\">本</blockquote></a>", "https://e.org/"), "> 日本\n");
    }

    #[test]
    fn entities_and_links_resolve() {
        assert_eq!(decode_entities("a &amp; b &#39;c&#x27; &bogus; &"), "a & b 'c' &bogus; &");
        assert_eq!(resolve("https://e.org/a/b", "../c").as_deref(), Some("https://e.org/c"));
        assert_eq!(resolve("https://e.org/a/b", "/d?q=1").as_deref(), Some("https://e.org/d?q=1"));
        assert_eq!(resolve("https://e.org/a/b", "//cdn.org/x").as_deref(), Some("https://cdn.org/x"));
        assert_eq!(resolve("https://e.org/a/b", "#top"), None);
    }
}
