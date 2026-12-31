//! Genre tree and keyword rules that place channels and videos in it.
//! Ported from Genretube catalog/genres.py and catalog/build.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::genres_data::{CATEGORY_MAP_JSON, GENRES_JSON, YT_CATEGORY_JSON};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn genres_v() -> &'static Value {
    static G: OnceLock<Value> = OnceLock::new();
    G.get_or_init(|| serde_json::from_str(GENRES_JSON).unwrap_or(Value::Null))
}

fn catmap_v() -> &'static Value {
    static C: OnceLock<Value> = OnceLock::new();
    C.get_or_init(|| serde_json::from_str(CATEGORY_MAP_JSON).unwrap_or(Value::Null))
}

fn ytcat_v() -> &'static Value {
    static Y: OnceLock<Value> = OnceLock::new();
    Y.get_or_init(|| serde_json::from_str(YT_CATEGORY_JSON).unwrap_or(Value::Null))
}

pub fn genre_ids() -> Vec<String> {
    genres_v()
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

pub fn genre_name(gid: &str) -> String {
    genres_v()
        .get(gid)
        .and_then(|g| g.get(0))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn genre_color(gid: &str) -> String {
    genres_v()
        .get(gid)
        .and_then(|g| g.get(1))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// (sub id, sub name) in tree order.
pub fn subs(gid: &str) -> Vec<(String, String)> {
    genres_v()
        .get(gid)
        .and_then(|g| g.get(2))
        .and_then(|v| v.as_object())
        .map(|o| {
            o.iter()
                .map(|(s, v)| {
                    (
                        s.clone(),
                        v.get(0).and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// (sub name, words) for one sub-genre.
pub fn sub_words(gid: &str, sid: &str) -> Option<(String, Vec<String>)> {
    let v = genres_v().get(gid)?.get(2)?.get(sid)?;
    let name = v.get(0).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let words = v
        .get(1)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .replace('_', " ")
        .split_whitespace()
        .map(|w| w.to_string())
        .collect();
    Some((name, words))
}

pub fn has_genre(gid: &str) -> bool {
    genres_v().get(gid).is_some()
}

pub fn first_sub(gid: &str) -> String {
    subs(gid).into_iter().next().map(|(s, _)| s).unwrap_or_default()
}

type Kw = Vec<(String, String, Regex)>;

fn kw() -> &'static Kw {
    static K: OnceLock<Kw> = OnceLock::new();
    K.get_or_init(|| {
        let mut out = Vec::new();
        if let Some(gm) = genres_v().as_object() {
            for (gid, g) in gm {
                if let Some(sm) = g.get(2).and_then(|v| v.as_object()) {
                    for (sid, sv) in sm {
                        let words = sv.get(1).and_then(|v| v.as_str()).unwrap_or("");
                        let pats: Vec<String> = words
                            .split_whitespace()
                            .map(|w| regex::escape(&w.replace('_', " ")))
                            .collect();
                        if pats.is_empty() {
                            continue;
                        }
                        let pat = format!("(?i)({})", pats.join("|"));
                        if let Ok(rx) = Regex::new(&pat) {
                            out.push((gid.clone(), sid.clone(), rx));
                        }
                    }
                }
            }
        }
        out
    })
}

fn is_bound(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '+'
}

fn count_kw(rx: &Regex, text: &str) -> usize {
    let mut n = 0;
    for m in rx.find_iter(text) {
        let pre = text[..m.start()].chars().next_back();
        let post = text[m.end()..].chars().next();
        let ok_pre = pre.map(|c| !is_bound(c)).unwrap_or(true);
        let ok_post = post.map(|c| !is_bound(c)).unwrap_or(true);
        if ok_pre && ok_post {
            n += 1;
        }
    }
    n
}

/// (genre, sub) -> matches, in genre tree order.
pub fn score_text(text: &str, only: Option<&str>) -> Vec<((String, String), usize)> {
    let mut sc = Vec::new();
    for (g, s, rx) in kw() {
        if let Some(o) = only {
            if g != o {
                continue;
            }
        }
        let n = count_kw(rx, text);
        if n > 0 {
            sc.push(((g.clone(), s.clone()), n));
        }
    }
    sc
}

fn argmax(entries: &[(String, usize)]) -> Option<(String, usize)> {
    let mut best: Option<&(String, usize)> = None;
    for e in entries {
        if best.map(|b| e.1 > b.1).unwrap_or(true) {
            best = Some(e);
        }
    }
    best.cloned()
}

fn genre_totals(sc: &[((String, String), usize)]) -> Vec<(String, usize)> {
    let mut gs: Vec<(String, usize)> = Vec::new();
    for ((g, _), n) in sc {
        if let Some(e) = gs.iter_mut().find(|e| &e.0 == g) {
            e.1 += n;
        } else {
            gs.push((g.clone(), *n));
        }
    }
    gs
}

pub fn place_channel(ch: &Value, seed_cats: &[String], yt_cat: &[String]) -> (String, String, String) {
    let mut parts = vec![
        ch.get("desc")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    ];
    if let Some(vs) = ch.get("videos").and_then(|v| v.as_array()) {
        for v in vs {
            parts.push(
                v.get("t")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
    let text = parts.join(" ");
    for c in seed_cats {
        if let Some(rest) = c.strip_prefix("mock:") {
            let mut it = rest.splitn(2, '/');
            let g = it.next().unwrap_or("").to_string();
            let s = it.next().unwrap_or("").to_string();
            return (g, s, "placed by you in the mock".to_string());
        }
    }
    let mut fixed: Vec<(String, String)> = Vec::new();
    for c in seed_cats {
        if let Some(m) = catmap_v().get(c).and_then(|v| v.as_array()) {
            if let Some(g) = m.first().and_then(|x| x.as_str()) {
                let s = m.get(1).and_then(|x| x.as_str()).unwrap_or("").to_string();
                fixed.push((g.to_string(), s));
            }
        }
    }
    if let Some((g, s)) = fixed.first() {
        let first = &seed_cats[0];
        if !s.is_empty() {
            return (
                g.clone(),
                s.clone(),
                format!("listed under {}", first),
            );
        }
        let sc = score_text(&text, Some(g));
        if !sc.is_empty() {
            let subs_sc: Vec<(String, usize)> = sc
                .iter()
                .map(|((_, ss), n)| (ss.clone(), *n))
                .collect();
            let s = argmax(&subs_sc).map(|x| x.0).unwrap_or_default();
            return (
                g.clone(),
                s,
                format!("listed under {}; titles point to the sub-genre", first),
            );
        }
        return (
            g.clone(),
            first_sub(g),
            format!("listed under {}", first),
        );
    }
    let sc = score_text(&text, None);
    if !sc.is_empty() {
        let gs = genre_totals(&sc);
        let g = argmax(&gs).map(|x| x.0).unwrap_or_default();
        let subs_sc: Vec<(String, usize)> = sc
            .iter()
            .filter(|((gg, _), _)| gg == &g)
            .map(|((_, ss), n)| (ss.clone(), *n))
            .collect();
        let s = argmax(&subs_sc).map(|x| x.0).unwrap_or_default();
        return (g, s, "placed by words in its titles".to_string());
    }
    let ytc = yt_cat.first().map(|s| s.as_str()).unwrap_or("");
    let g = ytcat_v()
        .get(ytc)
        .and_then(|v| v.as_str())
        .unwrap_or("ideas")
        .to_string();
    let s = first_sub(&g);
    (g, s, "placed by YouTube category".to_string())
}

pub fn placement_sure(titles: &[String], desc: &str, g: &str) -> bool {
    let titles: Vec<&String> = titles.iter().filter(|t| !t.is_empty()).collect();
    if titles.is_empty() || g.is_empty() {
        return false;
    }
    let mut hit = 0usize;
    for t in &titles {
        let sc = score_text(t, None);
        if !sc.is_empty() {
            let gs = genre_totals(&sc);
            if argmax(&gs).map(|x| x.0).unwrap_or_default() == g {
                hit += 1;
            }
        }
    }
    let mut all = vec![desc.to_string()];
    for t in &titles {
        all.push((*t).clone());
    }
    let tot = genre_totals(&score_text(&all.join(" "), None));
    if !tot.iter().any(|(gg, _)| gg == g) {
        return false;
    }
    let second = tot
        .iter()
        .filter(|(gg, _)| gg != g)
        .map(|(_, n)| *n)
        .max()
        .unwrap_or(0);
    let need = (0.3 * titles.len() as f64).round_ties_even() as usize;
    let need = need.max(3);
    let tg = tot.iter().find(|(gg, _)| gg == g).map(|(_, n)| *n).unwrap_or(0);
    hit >= need && tg as f64 >= 1.6 * second as f64
}

pub static WEAK: &str = "reaction element elements tv show scene build building tool tools shop empire century revolution power engine engines run theory class course meaning live cover performance challenge challenges visit trip journey camp boat boats sea ocean body stars space proof scale scales car cars plane clock server shell api arm assembly hardware media news online band song songs album music cities architecture logo font fonts funny sketch iceberg retro console consoles dinner chicken dough bread cake garden seeds soil habits motivation behavior behaviour money markets banks economy writing writer grammar war wars battle army legend legends gods myth universe planet planets";

fn weak_set() -> &'static std::collections::HashSet<&'static str> {
    static W: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    W.get_or_init(|| WEAK.split_whitespace().collect())
}

pub const PERIODS: [&str; 4] = ["ancient", "medieval", "europe", "modern"];

pub fn period_of(title: &str) -> Option<String> {
    static YEAR_RX: OnceLock<Regex> = OnceLock::new();
    static BARE_YEAR: OnceLock<Regex> = OnceLock::new();
    static BARE_TAIL: OnceLock<Regex> = OnceLock::new();
    static CENT_RX: OnceLock<Regex> = OnceLock::new();
    let year_rx = YEAR_RX.get_or_init(|| {
        Regex::new(r"(?i)(?:\((?:c\.\s*)?(\d{1,4})(?:\s*(?:to|-|–)\s*\d{1,4})?\s*(b\.?\s?c\.?(?:e\.?)?|a\.?\s?d\.?|c\.?e\.?)?\)|\b(\d{1,4})\s*(b\.?\s?c\.?(?:e\.?)?|bce|a\.?\s?d\.?)(?:[^a-zA-Z]|$)|\bin\s+(1\d{3}|20[0-4]\d)\b)").unwrap()
    });
    let bare_year = BARE_YEAR.get_or_init(|| Regex::new(r"\b(1\d{3}|20[0-4]\d)\b").unwrap());
    let bare_tail = BARE_TAIL.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:p\b|k\b|days?|years?|hours?|subscribers?|people|miles?|km|%|x\b|calories|feet|meters?|metres?|dollars?|pounds?)").unwrap()
    });
    let cent_rx = CENT_RX.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2})(?:st|nd|rd|th)[- ]century\b(\s*b\.?c)?").unwrap()
    });
    let t = title;
    if let Some(c) = year_rx.captures(t) {
        let (y, era, from_group1): (i64, Option<String>, bool) = if c.get(1).is_some() {
            (
                c[1].parse().unwrap_or(0),
                c.get(2).map(|m| m.as_str().to_string()),
                true,
            )
        } else if c.get(3).is_some() {
            (
                c[3].parse().unwrap_or(0),
                c.get(4).map(|m| m.as_str().to_string()),
                false,
            )
        } else {
            (c[5].parse().unwrap_or(0), None, false)
        };
        if let Some(e) = &era {
            if e.to_lowercase().starts_with('b') {
                return Some("ancient".to_string());
            }
        }
        if era.is_none() && y < 100 && from_group1 {
            return None;
        }
        return Some(
            if y < 500 {
                "ancient"
            } else if y < 1500 {
                "medieval"
            } else if y < 1900 {
                "europe"
            } else {
                "modern"
            }
            .to_string(),
        );
    }
    for c in bare_year.captures_iter(t) {
        let m = c.get(1).unwrap();
        let tail = &t[m.end()..];
        if bare_tail.is_match(tail) {
            continue;
        }
        let y: i64 = m.as_str().parse().unwrap_or(0);
        return Some(
            if y < 1500 {
                "medieval"
            } else if y < 1900 {
                "europe"
            } else {
                "modern"
            }
            .to_string(),
        );
    }
    if let Some(c) = cent_rx.captures(t) {
        let n: i64 = c[1].parse().unwrap_or(0);
        if c.get(2).is_some() {
            return Some("ancient".to_string());
        }
        return Some(
            if n <= 5 {
                "ancient"
            } else if n <= 15 {
                "medieval"
            } else if n <= 19 {
                "europe"
            } else {
                "modern"
            }
            .to_string(),
        );
    }
    None
}

pub fn place_video(title: &str, g: &str, s: &str) -> String {
    static WORD_RX: OnceLock<Regex> = OnceLock::new();
    let rx = WORD_RX.get_or_init(|| Regex::new(r"[\w+%']+").unwrap());
    let low = title.to_lowercase();
    let words: Vec<&str> = rx.find_iter(&low).map(|m| m.as_str()).collect();
    let wk = weak_set();
    let strong: Vec<&str> = words.iter().copied().filter(|w| !wk.contains(*w)).collect();
    let sc = score_text(&strong.join(" "), Some(g));
    if g == "history" && PERIODS.contains(&s) {
        if let Some(p) = period_of(title) {
            return p;
        }
    }
    if sc.is_empty() || sc.iter().any(|((_, ss), _)| ss == s) {
        return s.to_string();
    }
    let subs_sc: Vec<(String, usize)> = sc
        .iter()
        .map(|((_, ss), n)| (ss.clone(), *n))
        .collect();
    argmax(&subs_sc)
        .map(|x| x.0)
        .unwrap_or_else(|| s.to_string())
}
