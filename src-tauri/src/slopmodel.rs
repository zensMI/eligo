//! The trained slop check: a small logistic model over what a channel check already has.
//! Ported from Genretube catalog/slopmodel.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use chrono::NaiveDate;
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const MODEL_JSON: &str = include_str!("../../catalog/slop_model.json");

fn model() -> Option<&'static Value> {
    static M: OnceLock<Option<Value>> = OnceLock::new();
    M.get_or_init(|| serde_json::from_str(MODEL_JSON).ok())
        .as_ref()
}

fn med(xs: &mut [f64], d: f64) -> f64 {
    if xs.is_empty() {
        return d;
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn sd(xs: &[f64]) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let m = xs.iter().sum::<f64>() / xs.len() as f64;
    (xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (xs.len() - 1) as f64).sqrt()
}

fn videos(out: &Value) -> &[Value] {
    out.get("videos")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

fn vs<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// share of titles each word appears in (titles only, lower case, 3+ letters)
pub fn words(out: &Value) -> HashMap<String, f64> {
    static TOK: OnceLock<Regex> = OnceLock::new();
    let tok = TOK.get_or_init(|| Regex::new(r"[a-z]{3,}").unwrap());
    let ts: Vec<String> = videos(out).iter().map(|v| vs(v, "t").to_lowercase()).collect();
    let mut res = HashMap::new();
    if ts.is_empty() {
        return res;
    }
    let mut c: HashMap<String, usize> = HashMap::new();
    for t in &ts {
        let mut seen: HashSet<&str> = HashSet::new();
        for m in tok.find_iter(t) {
            if seen.insert(m.as_str()) {
                *c.entry(m.as_str().to_string()).or_insert(0) += 1;
            }
        }
    }
    for (w, n) in c {
        res.insert(w, n as f64 / ts.len() as f64);
    }
    res
}

fn num_f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn zeros(out: &Value) -> HashMap<String, f64> {
    static TOK: OnceLock<Regex> = OnceLock::new();
    static MAIL: OnceLock<Regex> = OnceLock::new();
    static DIG: OnceLock<Regex> = OnceLock::new();
    let tok = TOK.get_or_init(|| Regex::new(r"[a-z]{3,}").unwrap());
    let _ = tok;
    let mail = MAIL.get_or_init(|| Regex::new(r"[\w.+-]+@[\w-]+\.[\w.]+").unwrap());
    let dig = DIG.get_or_init(|| Regex::new(r"\d").unwrap());
    let vids = videos(out);
    let mut f: HashMap<String, f64> = HashMap::new();
    if let Some(rules) = out.get("rules").and_then(|r| r.as_object()) {
        for (k, r) in rules {
            if k == "trained" {
                continue;
            }
            let st = r
                .as_object()
                .and_then(|m| m.get("status"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if st == "fail" || st == "warn" {
                f.insert(format!("r:{}:{}", k, st), 1.0);
            }
        }
    }
    let views: Vec<f64> = vids.iter().map(|v| num_f(v, "views")).collect();
    let views_med = med(&mut views.clone(), 0.0);
    f.insert("views".to_string(), (1.0 + views_med).log10());
    let lv: Vec<f64> = views.iter().map(|x| (1.0 + x).log10()).collect();
    f.insert("views_spread".to_string(), sd(&lv));
    let mut ds: Vec<NaiveDate> = Vec::new();
    for v in vids {
        let p = vs(v, "pub");
        let p = if p.len() >= 10 { &p[..10] } else { p };
        if let Ok(d) = NaiveDate::parse_from_str(p, "%Y-%m-%d") {
            ds.push(d);
        }
    }
    ds.sort();
    let span = if ds.len() > 1 {
        (ds[ds.len() - 1] - ds[0]).num_days()
    } else {
        0
    };
    let wk = if span != 0 {
        (ds.len() as f64 - 1.0) / span as f64 * 7.0
    } else {
        0.0
    };
    let per_week = (1.0 + wk.min(30.0)).ln();
    f.insert("per_week".to_string(), per_week);
    f.insert("no_dates".to_string(), if span != 0 { 0.0 } else { 1.0 });
    f.insert(
        "busy_unseen".to_string(),
        per_week * (4.0 - f["views"]).max(0.0),
    );
    let mut durs: Vec<f64> = vids
        .iter()
        .filter(|v| num_f(v, "dur") != 0.0)
        .map(|v| num_f(v, "dur"))
        .collect();
    let durs_copy = durs.clone();
    let length = if !durs.is_empty() {
        med(&mut durs, 60.0).max(60.0).log10()
    } else {
        0.0
    };
    f.insert("length".to_string(), length);
    let sum_d: f64 = durs_copy.iter().sum();
    let length_same = if durs_copy.len() > 1 && sum_d != 0.0 {
        1.0 - (sd(&durs_copy) / (sum_d / durs_copy.len() as f64)).min(1.0)
    } else {
        0.0
    };
    f.insert("length_same".to_string(), length_same);
    let lk: Vec<f64> = vids
        .iter()
        .filter(|v| {
            v.get("likes").map(|x| !x.is_null()).unwrap_or(false) && num_f(v, "views") >= 100.0
        })
        .map(|v| num_f(v, "likes") / num_f(v, "views"))
        .collect();
    let mut lk2 = lk.clone();
    let likes = if !lk.is_empty() {
        100.0 * med(&mut lk2, 0.0)
    } else {
        0.0
    };
    f.insert("likes".to_string(), likes);
    f.insert("no_likes".to_string(), if !lk.is_empty() { 0.0 } else { 1.0 });
    f.insert("uploads".to_string(), vids.len() as f64 / 30.0);
    let ts: Vec<String> = vids.iter().map(|v| vs(v, "t").to_string()).collect();
    let letters: usize = ts
        .iter()
        .map(|t| t.chars().filter(|c| c.is_alphabetic()).count())
        .sum();
    let caps: usize = ts
        .iter()
        .map(|t| t.chars().filter(|c| c.is_uppercase()).count())
        .sum();
    f.insert(
        "caps".to_string(),
        if letters > 0 { caps as f64 / letters as f64 } else { 0.0 },
    );
    let digits = if ts.is_empty() {
        0.0
    } else {
        ts.iter().filter(|t| dig.is_match(t)).count() as f64 / ts.len() as f64
    };
    f.insert("digits".to_string(), digits);
    let title_len = if ts.is_empty() {
        0.0
    } else {
        ts.iter().map(|t| t.chars().count()).sum::<usize>() as f64 / ts.len() as f64 / 60.0
    };
    f.insert("title_len".to_string(), title_len);
    let first: Vec<String> = ts
        .iter()
        .filter_map(|t| t.split_whitespace().next().map(|w| w.to_lowercase()))
        .collect();
    let same_start = if first.is_empty() {
        0.0
    } else {
        let n = first
            .iter()
            .filter(|w| first.iter().filter(|x| x == w).count() >= 3)
            .count();
        n as f64 / first.len() as f64
    };
    f.insert("same_start".to_string(), same_start);
    let desc = vs(out, "desc");
    f.insert(
        "desc_len".to_string(),
        (1.0 + desc.chars().count() as f64).log10(),
    );
    f.insert(
        "desc_mail".to_string(),
        if mail.is_match(desc) { 1.0 } else { 0.0 },
    );
    f
}

fn features(out: &Value, vocab: &[String]) -> HashMap<String, f64> {
    let mut f = zeros(out);
    let w = words(out);
    for t in vocab {
        if let Some(x) = w.get(t) {
            f.insert(format!("w:{}", t), *x);
        }
    }
    f
}

fn raw_score(f: &HashMap<String, f64>, m: &Value) -> f64 {
    let mut z = num_f(m, "b");
    let wmap = m.get("w");
    for (k, x) in f {
        if let Some(w) = wmap.and_then(|w| w.get(k)).and_then(|w| w.as_f64()) {
            let (mu, sd_v) = norm_of(m, k);
            z += w * (x - mu) / sd_v;
        }
    }
    z
}

fn norm_of(m: &Value, k: &str) -> (f64, f64) {
    match m.get("norm").and_then(|n| n.get(k)).and_then(|n| n.as_array()) {
        Some(a) if a.len() >= 2 => (
            a[0].as_f64().unwrap_or(0.0),
            a[1].as_f64().unwrap_or(1.0),
        ),
        _ => (0.0, 1.0),
    }
}

fn sig(z: f64) -> f64 {
    1.0 / (1.0 + (-z.clamp(-30.0, 30.0)).exp())
}

pub fn prob(out: &Value, m: &Value) -> (f64, HashMap<String, f64>) {
    let vocab: Vec<String> = m
        .get("vocab")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let f = features(out, &vocab);
    let z = raw_score(&f, m);
    (sig(z), f)
}

fn nice(k: &str) -> Option<(&'static str, &'static str)> {
    Some(match k {
        "views" => ("many views per video", "few views per video"),
        "per_week" => ("many uploads a week", "few uploads a week"),
        "busy_unseen" => ("many uploads that few people watch", ""),
        "views_spread" => ("views that vary a lot", "every video gets about the same views"),
        "length_same" => ("videos all about the same length", "videos of mixed length"),
        "likes" => ("many likes for its views", "few likes for its views"),
        "no_likes" => ("no like counts", ""),
        "caps" => ("shouty titles", "quiet titles"),
        "digits" => ("numbers in most titles", "few numbers in titles"),
        "same_start" => ("titles that all start the same way", ""),
        "desc_mail" => ("a contact address", "no contact address"),
        "desc_len" => ("a long description", "a thin description"),
        "title_len" => ("long titles", "short titles"),
        "length" => ("long videos", "shorter videos"),
        "uploads" => ("many recent uploads", "few recent uploads"),
        "no_dates" => ("no upload dates", ""),
        _ => return None,
    })
}

pub fn reasons(f: &HashMap<String, f64>, m: &Value, n: usize) -> Vec<String> {
    let mut parts: Vec<(f64, String, String)> = Vec::new();
    if let Some(wmap) = m.get("w").and_then(|w| w.as_object()) {
        for (k, wv) in wmap {
            let w = match wv.as_f64() {
                Some(w) => w,
                None => continue,
            };
            let x = f.get(k).copied().unwrap_or(0.0);
            let (mu, sd_v) = norm_of(m, k);
            let c = w * (x - mu) / sd_v;
            if c <= 0.0 || ((k.starts_with("w:") || k.starts_with("r:")) && x == 0.0) {
                continue;
            }
            let t = if let Some(tok) = k.strip_prefix("w:") {
                format!("titles keep using \"{}\"", tok)
            } else if let Some(r) = k.strip_prefix("r:") {
                let name = r.split(':').next().unwrap_or("");
                format!(
                    "the {} rule {}",
                    name,
                    if k.ends_with("fail") { "failed" } else { "warned" }
                )
            } else if let Some((a, b)) = nice(k) {
                if x > mu { a } else { b }.to_string()
            } else {
                k.clone()
            };
            if !t.is_empty() {
                parts.push((c, k.clone(), t));
            }
        }
    }
    parts.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    parts.into_iter().take(n).map(|x| x.2).collect()
}

/// (slop-like, probability, reason text) for a check result; None when there is no model.
pub fn judge(out: &Value, m: Option<&Value>) -> Option<(bool, f64, String)> {
    let owned = model();
    let m = m.or(owned)?;
    if videos(out).is_empty() {
        return None;
    }
    let (p, f) = prob(out, m);
    let thr = num_f(m, "thr");
    let hit = p >= thr;
    let msg = if hit {
        format!(
            "the trained check rates it {:.0}% slop-like: {}",
            p * 100.0,
            reasons(&f, m, 2).join(", ")
        )
    } else {
        format!(
            "the trained check rates it {:.0}% slop-like, under its {:.0}% line",
            p * 100.0,
            thr * 100.0
        )
    };
    Some((hit, p, msg))
}
