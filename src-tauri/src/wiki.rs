//! Wikipedia for the in-app reader: search, and articles rebuilt as clean book-like HTML.
//! Ported from Genretube app/wiki.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::{client, k, now};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const UA: &str = "genretube/0.5 (personal reader; https://localhost) python-urllib";

fn cache() -> &'static Mutex<HashMap<String, (f64, String)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, String)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get(url: &str, ttl: f64) -> Result<String, String> {
    {
        let c = cache().lock().unwrap();
        if let Some((t, b)) = c.get(url) {
            if now() - t < ttl {
                return Ok(b.clone());
            }
        }
    }
    let raw = client()
        .get(url)
        .header("User-Agent", UA)
        .header("Accept", "application/json, text/html")
        .timeout(Duration::from_secs(15))
        .send()
        .map_err(|e| e.to_string())?
        .bytes()
        .map_err(|e| e.to_string())?;
    let body = String::from_utf8_lossy(&raw).to_string();
    let mut c = cache().lock().unwrap();
    c.insert(url.to_string(), (now(), body.clone()));
    if c.len() > 400 {
        let mut ks: Vec<(f64, String)> = c.iter().map(|(k, v)| (v.0, k.clone())).collect();
        ks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, k) in ks.into_iter().take(100) {
            c.remove(&k);
        }
    }
    Ok(body)
}

pub fn unescape_html(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"&(#x[0-9a-fA-F]+|#\d+|[a-zA-Z][a-zA-Z0-9]+);").unwrap());
    re.replace_all(s, |c: &Captures| {
        let e = &c[1];
        match e {
            "amp" => "&".to_string(),
            "lt" => "<".to_string(),
            "gt" => ">".to_string(),
            "quot" => "\"".to_string(),
            "apos" => "'".to_string(),
            "nbsp" => "\u{a0}".to_string(),
            "ndash" => "–".to_string(),
            "mdash" => "—".to_string(),
            "hellip" => "…".to_string(),
            "lsquo" => "‘".to_string(),
            "rsquo" => "’".to_string(),
            "ldquo" => "“".to_string(),
            "rdquo" => "”".to_string(),
            "minus" => "−".to_string(),
            "times" => "×".to_string(),
            "deg" => "°".to_string(),
            _ => {
                if let Some(hex) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                        .unwrap_or_default()
                } else if let Some(dec) = e.strip_prefix('#') {
                    dec.parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                        .unwrap_or_default()
                } else {
                    c[0].to_string()
                }
            }
        }
    })
    .to_string()
}

/// Python html.escape (quote=True).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Python html.escape (quote=False).
fn esc_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn form_enc(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (a, b) in pairs {
        ser.append_pair(a, b);
    }
    ser.finish()
}

fn q_enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

pub fn search(q: &str, lang: &str, limit: i32) -> Result<Vec<Value>, String> {
    let u = format!(
        "https://{}.wikipedia.org/w/rest.php/v1/search/page?{}",
        lang,
        form_enc(&[("q", q), ("limit", &limit.to_string())])
    );
    let d: Value = serde_json::from_str(&get(&u, 3600.0)?).map_err(|e| e.to_string())?;
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let mut out = vec![];
    if let Some(pages) = d.get("pages").and_then(|v| v.as_array()) {
        for p in pages {
            let th = k(k(p, "thumbnail"), "url").as_str().unwrap_or("");
            let thumb = if th.starts_with("//") { format!("https:{}", th) } else { th.to_string() };
            let excerpt = tag.replace_all(&unescape_html(&txt_raw(k(p, "excerpt"))), "").to_string();
            out.push(json!({
                "title": p.get("title").cloned().unwrap_or(Value::Null),
                "key": p.get("key").cloned().unwrap_or(Value::Null),
                "desc": p.get("description").and_then(|x| x.as_str()).unwrap_or(""),
                "excerpt": excerpt,
                "thumb": if thumb.is_empty() { Value::Null } else { json!(thumb) },
            }));
        }
    }
    Ok(out)
}

fn txt_raw(v: &Value) -> String {
    v.as_str().map(|s| s.to_string()).unwrap_or_default()
}

/// Which of these names are Wikipedia articles, 50 to a request: name -> {'title', 'desc'}.
pub fn titles(names: &[String], lang: &str) -> Result<Map<String, Value>, String> {
    let mut seen = HashSet::new();
    let uniq: Vec<&String> = names.iter().filter(|n| !n.is_empty()).filter(|n| seen.insert((*n).clone())).collect();
    let mut out = Map::new();
    for part in uniq.chunks(50) {
        let joined = part.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("|");
        let u = format!(
            "https://{}.wikipedia.org/w/api.php?{}",
            lang,
            form_enc(&[
                ("action", "query"),
                ("format", "json"),
                ("formatversion", "2"),
                ("redirects", "1"),
                ("prop", "description|pageprops"),
                ("ppprop", "disambiguation"),
                ("titles", &joined),
            ])
        );
        let d: Value = serde_json::from_str(&get(&u, 86400.0)?).map_err(|e| e.to_string())?;
        let q = k(&d, "query");
        let mut step: HashMap<String, String> = HashMap::new();
        for key in ["normalized", "redirects"] {
            if let Some(a) = q.get(key).and_then(|v| v.as_array()) {
                for x in a {
                    if let (Some(f), Some(t)) = (x.get("from").and_then(|v| v.as_str()), x.get("to").and_then(|v| v.as_str())) {
                        step.insert(f.to_string(), t.to_string());
                    }
                }
            }
        }
        let mut pages: HashMap<String, &Value> = HashMap::new();
        if let Some(a) = q.get("pages").and_then(|v| v.as_array()) {
            for p in a {
                if let Some(t) = p.get("title").and_then(|v| v.as_str()) {
                    pages.insert(t.to_string(), p);
                }
            }
        }
        for n in part {
            let mut t = (*n).clone();
            let mut visited: HashSet<String> = HashSet::new();
            while let Some(to) = step.get(&t) {
                if visited.contains(&t) {
                    break;
                }
                visited.insert(t.clone());
                t = to.clone();
            }
            let p = match pages.get(&t) {
                Some(p) => *p,
                None => continue,
            };
            if crate::util::truthy(k(p, "missing"))
                || crate::util::truthy(k(p, "invalid"))
                || k(p, "pageprops").get("disambiguation").map_or(false, crate::util::truthy)
            {
                continue;
            }
            out.insert(
                (*n).clone(),
                json!({
                    "title": p.get("title").cloned().unwrap_or(Value::Null),
                    "desc": p.get("description").and_then(|x| x.as_str()).unwrap_or(""),
                }),
            );
        }
    }
    Ok(out)
}

pub fn summary(title: &str, lang: &str) -> Result<Value, String> {
    let u = format!(
        "https://{}.wikipedia.org/api/rest_v1/page/summary/{}",
        lang,
        q_enc(&title.replace(' ', "_"))
    );
    let d: Value = serde_json::from_str(&get(&u, 86400.0)?).map_err(|e| e.to_string())?;
    Ok(json!({
        "title": d.get("title").cloned().unwrap_or(Value::Null),
        "desc": d.get("description").cloned().unwrap_or(Value::Null),
        "extract": d.get("extract").cloned().unwrap_or(Value::Null),
        "thumb": path_opt(&d, &["thumbnail", "source"]),
        "url": path_opt(&d, &["content_urls", "desktop", "page"]),
    }))
}

fn path_opt(v: &Value, keys: &[&str]) -> Value {
    let mut o = v;
    for key in keys {
        if o.is_null() {
            return Value::Null;
        }
        o = match o.get(*key) {
            Some(x) => x,
            None => return Value::Null,
        };
    }
    o.clone()
}

const KEEP: &[&str] = &[
    "p", "h2", "h3", "h4", "ul", "ol", "li", "b", "strong", "i", "em", "blockquote", "figure", "figcaption", "img", "a",
    "sub", "sup", "br", "dl", "dt", "dd", "section", "cite", "q", "abbr", "small", "span",
];
const MATH: &[&str] = &[
    "math", "semantics", "mrow", "mi", "mn", "mo", "ms", "mtext", "mspace", "msub", "msup", "msubsup", "mfrac", "msqrt",
    "mroot", "mstyle", "merror", "mpadded", "mphantom", "menclose", "munder", "mover", "munderover", "mtable", "mtr", "mtd",
    "mlabeledtr", "mmultiscripts", "mprescripts", "none", "mfenced",
];
const MATTR: &[&str] = &[
    "display", "displaystyle", "scriptlevel", "mathvariant", "stretchy", "fence", "separator", "lspace", "rspace", "minsize",
    "maxsize", "largeop", "movablelimits", "symmetric", "accent", "accentunder", "linethickness", "columnalign", "rowalign",
    "columnspacing", "rowspacing", "width", "height", "depth", "voffset", "form", "notation", "open", "close", "separators",
    "columnlines", "rowlines", "frame",
];

fn drop_sections() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)^(references|notes|citations|sources|bibliography|external links|further reading|see also|footnotes|notes and references|works cited|explanatory notes|general and cited sources|primary sources)$").unwrap()
    })
}

fn skip_class() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"\b(mw-ref|reference|mw-editsection|navbox|vertical-navbox|reflist|refbegin|metadata|ambox|hatnote|noprint|mw-empty-elt|sistersitebox|portal|shortdescription|mw-references|toc|sidebar|side-box|gallery|thumbcaption .magnify|mbox-small|plainlinks|mw-kartographer|infobox-image|navigation-not-searchable|mw-cite-backlink|cs1|haudio|IPA|nowrap noprint)\b").unwrap()
    })
}

fn mtag(tag: &str, a: &HashMap<String, String>) -> String {
    let mut out = format!("<{}", tag);
    for (k, v) in a {
        if MATTR.contains(&k.as_str()) {
            out.push_str(&format!(" {}=\"{}\"", k, esc(v)));
        }
    }
    out.push('>');
    out
}

#[derive(Default)]
struct Row {
    th: String,
    td: String,
    in_: Option<bool>, // true = th, false = td
}

impl Row {
    fn push(&mut self, s: &str) {
        match self.in_ {
            Some(true) => self.th.push_str(s),
            Some(false) => self.td.push_str(s),
            None => {}
        }
    }
}

struct Clean {
    out: Vec<String>,
    skip: i32,
    stack: Vec<&'static str>,
    section_skip: i32,
    facts: Vec<[String; 2]>,
    in_info: i32,
    info_depth: i32,
    cur_row: Option<Row>,
    lead_img: Option<String>,
    toc: Vec<Value>,
    cur_h: Option<(String, String, String)>,
    math: i32,
    math_skip: i32,
}

impl Clean {
    fn new() -> Self {
        Clean {
            out: vec![],
            skip: 0,
            stack: vec![],
            section_skip: 0,
            facts: vec![],
            in_info: 0,
            info_depth: 0,
            cur_row: None,
            lead_img: None,
            toc: vec![],
            cur_h: None,
            math: 0,
            math_skip: 0,
        }
    }

    fn src(&self, a: &HashMap<String, String>) -> Option<String> {
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"^https://(upload|thumb)\.wikimedia\.org/").unwrap());
        let s = a.get("src").map(|s| s.as_str()).unwrap_or("");
        let s = if s.starts_with("//") { format!("https:{}", s) } else { s.to_string() };
        if re.is_match(&s) {
            Some(s)
        } else {
            None
        }
    }

    fn start(&mut self, tag: &str, a: &HashMap<String, String>) {
        let cls = a.get("class").map(|s| s.as_str()).unwrap_or("");
        if self.in_info > 0 {
            if tag == "table" {
                self.info_depth += 1;
            }
            if tag == "tr" {
                self.cur_row = Some(Row::default());
            } else if (tag == "th" || tag == "td") && self.cur_row.is_some() {
                self.cur_row.as_mut().unwrap().in_ = Some(tag == "th");
            } else if tag == "br" {
                if let Some(r) = &mut self.cur_row {
                    if r.in_.is_some() {
                        r.push("; ");
                    }
                }
            } else if tag == "img" && self.lead_img.is_none() && attr_int(a, "width") >= 120 {
                self.lead_img = self.src(a);
            }
            return;
        }
        if tag == "table" && cls.contains("infobox") {
            self.in_info = 1;
            self.info_depth = 1;
            return;
        }
        if self.skip > 0 {
            if !matches!(tag, "br" | "img" | "wbr" | "meta" | "link" | "hr" | "input") {
                self.skip += 1;
            }
            return;
        }
        if self.math > 0 {
            if self.math_skip > 0 || tag == "annotation" || tag == "annotation-xml" {
                self.math_skip += 1;
            } else if MATH.contains(&tag) {
                self.math += 1;
                self.out.push(mtag(tag, a));
            }
            return;
        }
        if tag == "math" && self.section_skip == 0 {
            self.math = 1;
            self.out.push(mtag("math", a));
            return;
        }
        let typeof_ = a.get("typeof").map(|s| s.as_str()).unwrap_or("");
        if matches!(tag, "style" | "script" | "table" | "math" | "svg" | "link" | "meta")
            || skip_class().is_match(cls)
            || a.get("role").map(|s| s.as_str()) == Some("note")
            || typeof_.starts_with("mw:Extension/references")
            || a.get("id").map(|s| s.as_str()) == Some("coordinates")
        {
            if !matches!(tag, "br" | "img" | "wbr" | "meta" | "link" | "hr") {
                self.skip = 1;
            }
            return;
        }
        if tag == "section" {
            self.stack.push("section");
            return;
        }
        if !KEEP.contains(&tag) {
            return;
        }
        if self.section_skip > 0 && tag != "h2" {
            return;
        }
        if tag == "img" {
            if let Some(src) = self.src(a) {
                if attr_int(a, "width") >= 60 {
                    self.out.push(format!(
                        "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
                        esc(&src),
                        esc(a.get("alt").map(|s| s.as_str()).unwrap_or(""))
                    ));
                }
            }
            return;
        }
        if tag == "a" {
            let href = a.get("href").map(|s| s.as_str()).unwrap_or("");
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"^\./([^#?]+)").unwrap());
            if let Some(c) = re.captures(href) {
                let target = &c[1];
                let first_seg = target.split('/').next().unwrap_or("");
                if !first_seg.contains(':') {
                    let t = percent_decode_str(target).decode_utf8_lossy().replace('_', " ");
                    self.out.push(format!("<a data-wiki=\"{}\" href=\"#\">", esc(&t)));
                    return;
                }
            }
            if href.starts_with("http") {
                self.out.push(format!("<a href=\"{}\" target=\"_blank\" rel=\"noopener\">", esc(href)));
            } else {
                self.out.push("<a>".to_string());
            }
            return;
        }
        if tag == "span" {
            return;
        }
        if matches!(tag, "h2" | "h3" | "h4") {
            let hid = a.get("id").map(|s| s.as_str()).unwrap_or("").to_string();
            self.cur_h = Some((tag.to_string(), hid.clone(), String::new()));
            self.out.push(format!("<{} id=\"w-{}\">", tag, esc(&hid)));
            return;
        }
        if tag == "br" {
            self.out.push("<br>".to_string());
            return;
        }
        self.out.push(format!("<{}>", tag));
    }

    fn end(&mut self, tag: &str) {
        if self.in_info > 0 {
            if tag == "table" {
                self.info_depth -= 1;
                if self.info_depth <= 0 {
                    self.in_info = 0;
                }
            } else if tag == "tr" {
                if let Some(r) = self.cur_row.take() {
                    static WS: OnceLock<Regex> = OnceLock::new();
                    let ws = WS.get_or_init(|| Regex::new(r"\s+").unwrap());
                    static REFM: OnceLock<Regex> = OnceLock::new();
                    let refm = REFM.get_or_init(|| Regex::new(r"\[\d+\]|\[[a-z]\]").unwrap());
                    let th = r.th.trim().to_string();
                    let mut td = ws.replace_all(r.td.trim(), " ").trim_matches(|c| c == ' ' || c == ';').to_string();
                    td = refm.replace_all(&td, "").to_string();
                    if !th.is_empty() && !td.is_empty() && self.facts.len() < 14 && td.chars().count() < 160 {
                        self.facts.push([th, td]);
                    }
                }
            } else if (tag == "th" || tag == "td") && self.cur_row.is_some() {
                self.cur_row.as_mut().unwrap().in_ = None;
            }
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        if self.math > 0 {
            if self.math_skip > 0 {
                self.math_skip -= 1;
            } else if MATH.contains(&tag) {
                self.math -= 1;
                self.out.push(format!("</{}>", tag));
            }
            return;
        }
        if tag == "section" {
            self.stack.pop();
            return;
        }
        if !KEEP.contains(&tag) || matches!(tag, "img" | "br" | "span") {
            return;
        }
        if matches!(tag, "h2" | "h3" | "h4") {
            if let Some((_htag, hid, text)) = self.cur_h.clone() {
                let title = if !text.trim().is_empty() { text.trim().to_string() } else { hid.replace('_', " ") };
                if tag == "h2" {
                    self.section_skip = if drop_sections().is_match(&title) { 1 } else { 0 };
                    if self.section_skip > 0 {
                        if let Some(i) = self.out.iter().rposition(|x| x.starts_with("<h2")) {
                            self.out.truncate(i);
                        }
                        self.cur_h = None;
                        return;
                    }
                }
                if tag == "h2" || tag == "h3" {
                    self.toc.push(json!([tag, hid, title]));
                }
                self.cur_h = None;
            }
        }
        if self.section_skip > 0 {
            return;
        }
        self.out.push(format!("</{}>", tag));
    }

    fn data(&mut self, d: &str) {
        if self.in_info > 0 {
            if let Some(r) = &mut self.cur_row {
                r.push(d);
            }
            return;
        }
        if self.skip > 0 || self.section_skip > 0 {
            return;
        }
        if self.math > 0 {
            if self.math_skip == 0 {
                self.out.push(esc_text(d));
            }
            return;
        }
        if let Some((_, _, t)) = &mut self.cur_h {
            t.push_str(d);
        }
        self.out.push(esc_text(d));
    }

    fn feed(&mut self, body: &str) {
        let b = body.as_bytes();
        let mut i = 0usize;
        let mut text_start = 0usize;
        while i < b.len() {
            if b[i] != b'<' {
                i += 1;
                continue;
            }
            if i > text_start {
                self.data(&unescape_html(&body[text_start..i]));
            }
            if body[i..].starts_with("<!--") {
                i = body[i..].find("-->").map(|p| i + p + 3).unwrap_or(b.len());
                text_start = i;
                continue;
            }
            if body[i..].starts_with("</") {
                let end = body[i..].find('>').map(|p| i + p).unwrap_or(b.len());
                let name = body[i + 2..end]
                    .trim()
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !name.is_empty() {
                    self.end(&name);
                }
                i = (end + 1).min(b.len());
                text_start = i;
                continue;
            }
            if body[i..].starts_with("<!") || body[i..].starts_with("<?") {
                let end = body[i..].find('>').map(|p| i + p).unwrap_or(b.len());
                i = (end + 1).min(b.len());
                text_start = i;
                continue;
            }
            let mut j = i + 1;
            let mut q: Option<u8> = None;
            while j < b.len() {
                let c = b[j];
                if let Some(qq) = q {
                    if c == qq {
                        q = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    q = Some(c);
                } else if c == b'>' {
                    break;
                }
                j += 1;
            }
            let inner = &body[i + 1..j.min(b.len())];
            let (tag, attrs) = parse_attrs(inner);
            if !tag.is_empty() {
                self.start(&tag, &attrs);
            }
            i = (j + 1).min(b.len());
            text_start = i;
        }
        if text_start < body.len() {
            self.data(&unescape_html(&body[text_start..]));
        }
    }
}

fn attr_int(a: &HashMap<String, String>, key: &str) -> i64 {
    a.get(key).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(0)
}

fn parse_attrs(s: &str) -> (String, HashMap<String, String>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let tag = s[..i].to_ascii_lowercase();
    let mut attrs = HashMap::new();
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] == b'>' {
            break;
        }
        if b[i] == b'/' {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let name = s[start..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut val = String::new();
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                j += 1;
                let vs = j;
                while j < b.len() && b[j] != q {
                    j += 1;
                }
                val = unescape_html(&s[vs..j]);
                if j < b.len() {
                    j += 1;
                }
            } else {
                let vs = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                val = unescape_html(&s[vs..j]);
            }
            i = j;
        }
        if !name.is_empty() {
            attrs.insert(name, val);
        }
    }
    (tag, attrs)
}

pub fn article(title: &str, lang: &str) -> Result<Value, String> {
    let t = q_enc(&title.replace(' ', "_"));
    let raw = get(&format!("https://{}.wikipedia.org/api/rest_v1/page/html/{}", lang, t), 86400.0)?;
    static TITLE: OnceLock<Regex> = OnceLock::new();
    let title_re = TITLE.get_or_init(|| Regex::new(r"<title>(.*?)</title>").unwrap());
    let shown = title_re
        .captures(&raw)
        .map(|c| unescape_html(&c[1]))
        .unwrap_or_else(|| title.to_string());
    let body = raw.split("<body").last().unwrap_or("");
    let body = body.split('>').nth(1).unwrap_or("");
    let mut c = Clean::new();
    c.feed(body);
    let mut h: String = c.out.join("");
    static P1: OnceLock<Regex> = OnceLock::new();
    let p1 = P1.get_or_init(|| Regex::new(r"<p>\s*</p>|<li>\s*</li>|<a>\s*</a>|<figure>\s*</figure>").unwrap());
    h = p1.replace_all(&h, "").to_string();
    static P2: OnceLock<Regex> = OnceLock::new();
    let p2 = P2.get_or_init(|| Regex::new(r"(\s*<br>\s*){2,}").unwrap());
    h = p2.replace_all(&h, "<br>").to_string();
    static P3: OnceLock<Regex> = OnceLock::new();
    let p3 = P3.get_or_init(|| Regex::new(r"\s?\(\s*(?:[;,]?\s*)*\)").unwrap());
    h = p3.replace_all(&h, "").to_string();
    static MATHR: OnceLock<Regex> = OnceLock::new();
    let mathr = MATHR.get_or_init(|| Regex::new(r"(?s)<math\b.*?</math>").unwrap());
    static TAGR: OnceLock<Regex> = OnceLock::new();
    let tagr = TAGR.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let words = tagr
        .replace_all(&mathr.replace_all(&h, " "), " ")
        .split_whitespace()
        .count() as i64;
    let lead = c.lead_img.clone();
    static IMG: OnceLock<Regex> = OnceLock::new();
    let img_re = IMG.get_or_init(|| Regex::new(r#"<img src="([^"]+)""#).unwrap());
    let head: String = h.chars().take(4000).collect();
    let first = img_re.captures(&head).map(|m| m[1].to_string());
    static FNAME: OnceLock<Regex> = OnceLock::new();
    let fname_re = FNAME.get_or_init(|| Regex::new(r"^.*/(\d+px-)?").unwrap());
    let fname = |u: &str| -> String { fname_re.replace(u.split('?').next().unwrap_or(""), "").to_string() };
    let lead_img = match (&lead, &first) {
        (Some(l), Some(f)) if fname(f) == fname(l) => None,
        (Some(l), _) => Some(l.clone()),
        _ => None,
    };
    let s = summary(title, lang).unwrap_or_else(|_| json!({}));
    let image = if let Some(l) = &lead_img {
        json!(l)
    } else if first.is_some() {
        Value::Null
    } else {
        path_opt(&s, &["thumb"])
    };
    let facts: Vec<Value> = c.facts.iter().map(|f| json!([f[0], f[1]])).collect();
    let minutes = (((words as f64) / 230.0).round() as i64).max(1);
    Ok(json!({
        "title": shown,
        "desc": path_opt(&s, &["desc"]),
        "html": h,
        "facts": facts,
        "image": image,
        "toc": c.toc,
        "words": words,
        "minutes": minutes,
        "url": format!("https://{}.wikipedia.org/wiki/{}", lang, t),
        "license": "Text from Wikipedia, CC BY-SA 4.0"
    }))
}
