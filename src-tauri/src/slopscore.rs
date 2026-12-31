//! The slop decision: every rule adds points, and the total decides.
//! Ported from Genretube catalog/slopscore.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

pub const HIDE: f64 = 2.2;
pub const DOUBT: f64 = 1.0;
const AUDIENCE_CAP: f64 = 1.0;
const NEED_CONTENT: f64 = 0.8;
const DOUBT_CONTENT: f64 = 0.5;
const GOOD_CAP: f64 = 1.0;
const SHRINK: f64 = 3.0;
const TECHY: [&str; 4] = ["computing", "science", "ideas", "engineering"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Share,
    Status,
    Special,
    Count,
    Value,
    Low,
}

struct Rule {
    name: &'static str,
    family: &'static str,
    kind: Kind,
    anchors: Option<(f64, f64, f64)>,
    weight: f64,
}

fn rules() -> &'static [Rule] {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let mk = |name, family, kind, anchors, weight| Rule {
            name,
            family,
            kind,
            anchors,
            weight,
        };
        vec![
            // made by AI
            mk("ai", "ai", Kind::Share, Some((0.03, 0.06, 0.15)), 1.2),
            mk("ailabel", "ai", Kind::Special, None, 0.3),
            mk("aidesc", "ai", Kind::Status, None, 1.6),
            mk("ainame", "ai", Kind::Status, None, 1.5),
            mk("aivoice", "ai", Kind::Count, Some((1.0, 2.0, 3.0)), 0.7),
            mk("script", "ai", Kind::Special, None, 1.5),
            mk("trained", "ai", Kind::Value, Some((80.0, 92.0, 98.5)), 1.2),
            // content farm
            mk("farm", "farm", Kind::Share, Some((0.04, 0.10, 0.30)), 1.5),
            mk("marathon", "farm", Kind::Status, None, 1.5),
            mk("template", "farm", Kind::Status, None, 1.5),
            mk("listfarm", "farm", Kind::Status, None, 1.3),
            mk("rate", "farm", Kind::Value, Some((10.0, 14.0, 25.0)), 0.7),
            mk("hooks", "farm", Kind::Share, Some((0.15, 0.3, 0.5)), 1.0),
            // bait
            mk("mystery", "bait", Kind::Share, Some((0.05, 0.15, 0.30)), 1.3),
            mk("titles", "bait", Kind::Value, Some((0.2, 0.28, 0.5)), 0.3),
            mk("lists", "bait", Kind::Share, Some((0.2, 0.3, 0.5)), 0.3),
            mk("drama", "bait", Kind::Share, Some((0.06, 0.12, 0.25)), 1.0),
            mk("dearrow", "bait", Kind::Share, Some((0.34, 0.6, 1.0)), 0.5),
            mk("cmqual", "bait", Kind::Status, None, 1.0),
            // hate
            mk("outrage", "hate", Kind::Share, Some((0.05, 0.1, 0.2)), 1.2),
            mk("edgy", "hate", Kind::Share, Some((0.04, 0.08, 0.18)), 1.2),
            // the audience
            mk("likes", "audience", Kind::Low, Some((0.5, 0.35, 0.12)), 0.7),
            mk("dislikes", "audience", Kind::Value, Some((4.0, 6.0, 15.0)), 0.8),
            mk("comments", "audience", Kind::Share, Some((0.03, 0.05, 0.12)), 0.6),
            mk("quiet", "audience", Kind::Status, None, 0.6),
            mk("profile", "audience", Kind::Status, None, 0.3),
        ]
    })
}

fn rule_of(k: &str) -> Option<&'static Rule> {
    rules().iter().find(|r| r.name == k)
}

const NUM: &str = r"(\d+(?:\.\d+)?)";

fn st_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(m)) => m
            .get("status")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        Some(Value::Array(a)) => a
            .first()
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn tx_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(m)) => m
            .get("text")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        Some(Value::Array(a)) => a
            .get(1)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn hook_rx() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(the entire history of|entire history (of|in)|explained in \d+ minutes|every \w+( \w+)? explained|what if you (woke up|were born|lived|went back|travel(l?ed)?)|you wake up (in|as)|your life as (a|an)\b|how did (humans|people|ancient|medieval)|how (\w+ ){1,3}(conquered|took over|ruled) the world|\d+ ?k (documentary|nature documentary)|the (dark|untold|insane|bizarre|disturbing|terrifying|horrifying|twisted) (history|truth|story|side|secrets?) (of|behind)|(life|living) in (ancient|medieval) \w+|what (it was|it's) like to (live|be)|a day in the life of (a|an) (medieval|ancient|roman|viking|samurai|pharaoh|knight|peasant|soldier))").unwrap()
    })
}

/// (status, text) for the share of titles that use a farm formula, or None with fewer than 6 titles.
pub fn hooks_rule(titles: &[String]) -> Option<(String, String)> {
    let ts: Vec<&String> = titles.iter().filter(|t| !t.is_empty()).collect();
    if ts.len() < 6 {
        return None;
    }
    let hits: Vec<&String> = ts.iter().copied().filter(|t| hook_rx().is_match(t)).collect();
    let sh = hits.len() as f64 / ts.len() as f64;
    let st = if sh >= 0.5 {
        "fail"
    } else if sh >= 0.3 {
        "warn"
    } else {
        "ok"
    };
    let mut msg = format!("{} of {} titles use a farm formula", hits.len(), ts.len());
    if let Some(h) = hits.first() {
        if let Some(m) = hook_rx().find(h) {
            msg.push_str(&format!(" (\"{}\")", m.as_str()));
        }
    }
    Some((st.to_string(), msg))
}

pub fn ramp(mut x: f64, a: (f64, f64, f64)) -> f64 {
    let (mut z, mut w, mut f) = a;
    if f < z {
        x = -x;
        z = -z;
        w = -w;
        f = -f;
    }
    if x <= z {
        return 0.0;
    }
    if x <= w {
        return 0.5 * (x - z) / (w - z);
    }
    (0.5 + 0.5 * (x - w) / (f - w)).min(1.5)
}

fn n_titles(rules: &Map<String, Value>) -> i64 {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"of its last (\d+) uploads").unwrap());
    let t = tx_of(rules.get("length"));
    re.captures(&t)
        .and_then(|c| c[1].parse::<i64>().ok())
        .map(|n| n.min(30))
        .unwrap_or(30)
}

fn share_of(text: &str, n_default: i64) -> Option<(i64, i64)> {
    static RE1: OnceLock<Regex> = OnceLock::new();
    static RE2: OnceLock<Regex> = OnceLock::new();
    let re1 = RE1.get_or_init(|| Regex::new(r"(\d+) of (?:its last |the )?(\d+)").unwrap());
    if let Some(c) = re1.captures(text) {
        return Some((c[1].parse().ok()?, c[2].parse().ok()?));
    }
    let re2 = RE2.get_or_init(|| Regex::new(&format!(r"{}%", NUM)).unwrap());
    if let Some(c) = re2.captures(text) {
        let pct: f64 = c[1].parse().ok()?;
        return Some(((pct / 100.0 * n_default as f64).round_ties_even() as i64, n_default));
    }
    None
}

fn evidence(k: &str, r: Option<&Value>, rules: &Map<String, Value>, g: Option<&str>) -> Option<f64> {
    let e = base_evidence(k, r, rules, g);
    let st = st_of(r);
    match e {
        Some(e) if st == "warn" || st == "fail" => {
            Some(e.max(if st == "fail" { 0.75 } else { 0.35 }))
        }
        other => other,
    }
}

fn status_score(st: &str) -> Option<f64> {
    match st {
        "warn" => Some(0.5),
        "fail" => Some(1.0),
        _ => None,
    }
}

fn base_evidence(
    k: &str,
    r: Option<&Value>,
    rules: &Map<String, Value>,
    g: Option<&str>,
) -> Option<f64> {
    let rule = rule_of(k)?;
    let st = st_of(r);
    let t = tx_of(r);
    if st == "na" || st.is_empty() {
        return None;
    }
    match rule.kind {
        Kind::Status => status_score(&st),
        Kind::Share => {
            let kn = match share_of(&t, n_titles(rules)) {
                Some(kn) => kn,
                None => return status_score(&st),
            };
            let (k_, n) = kn;
            if matches!(k, "outrage" | "edgy" | "drama") && k_ < 2 {
                return Some(0.0);
            }
            if k == "ai" && (st == "info" || g.map(|x| TECHY.contains(&x)).unwrap_or(false)) && st != "fail" {
                return Some(0.0);
            }
            Some(ramp(k_ as f64 / (n as f64 + SHRINK), rule.anchors.unwrap()))
        }
        Kind::Count => {
            if st == "info" {
                return Some(0.0);
            }
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"(\d+) of (\d+)").unwrap());
            re.captures(&t)
                .and_then(|c| c[1].parse::<f64>().ok())
                .map(|x| ramp(x, rule.anchors.unwrap()))
        }
        Kind::Value => {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(NUM).unwrap());
            re.captures(&t)
                .and_then(|c| c[1].parse::<f64>().ok())
                .map(|x| ramp(x, rule.anchors.unwrap()))
        }
        Kind::Low => {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(&format!(r"{}x the", NUM)).unwrap());
            re.captures(&t)
                .and_then(|c| c[1].parse::<f64>().ok())
                .map(|x| ramp(x, rule.anchors.unwrap()))
        }
        Kind::Special => None,
    }
}

fn good_signs(rules: &Map<String, Value>) -> Vec<(String, f64, String)> {
    let mut out = Vec::new();
    static LK: OnceLock<Regex> = OnceLock::new();
    static CM: OnceLock<Regex> = OnceLock::new();
    static HN: OnceLock<Regex> = OnceLock::new();
    static DL: OnceLock<Regex> = OnceLock::new();
    let lk_re = LK.get_or_init(|| Regex::new(&format!(r"{}x the", NUM)).unwrap());
    let cm_re = CM.get_or_init(|| Regex::new(r"; (\d+) praise it").unwrap());
    let hn_re = HN.get_or_init(|| Regex::new(r"(\d+) points").unwrap());
    let dl_re = DL.get_or_init(|| Regex::new(&format!(r"{}% dislikes", NUM)).unwrap());

    let likes_t = tx_of(rules.get("likes"));
    if let Some(c) = lk_re.captures(&likes_t) {
        if st_of(rules.get("likes")) != "na" {
            let x: f64 = c[1].parse().unwrap_or(0.0);
            if x >= 1.5 {
                out.push((
                    "likes".to_string(),
                    if x >= 3.0 { -0.5 } else { -0.3 },
                    likes_t.clone(),
                ));
            }
        }
    }
    let cm_t = tx_of(rules.get("comments"));
    if let Some(c) = cm_re.captures(&cm_t) {
        let n: i64 = c[1].parse().unwrap_or(0);
        if n >= 3 {
            out.push((
                "praise".to_string(),
                if n >= 8 { -0.4 } else { -0.2 },
                cm_t.clone(),
            ));
        }
    }
    let hn_t = tx_of(rules.get("hn"));
    if let Some(c) = hn_re.captures(&hn_t) {
        let n: i64 = c[1].parse().unwrap_or(0);
        if n > 0 {
            out.push((
                "hn".to_string(),
                -(0.6f64).min(0.2 * (n as f64).log10()),
                hn_t.clone(),
            ));
        }
    }
    if st_of(rules.get("script")) == "ok" {
        out.push(("script".to_string(), -0.3, tx_of(rules.get("script"))));
    }
    if st_of(rules.get("cmqual")) == "ok" {
        out.push(("cmqual".to_string(), -0.3, tx_of(rules.get("cmqual"))));
    }
    let dl_t = tx_of(rules.get("dislikes"));
    if let Some(c) = dl_re.captures(&dl_t) {
        let x: f64 = c[1].parse().unwrap_or(0.0);
        if x < 2.0 {
            out.push(("dislikes".to_string(), -0.2, dl_t.clone()));
        }
    }
    out
}

fn hard_facts(rules: &Map<String, Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    static LAB: OnceLock<Regex> = OnceLock::new();
    let lab_re = LAB.get_or_init(|| Regex::new(r"labels (\d+) of (\d+)").unwrap());
    let t = tx_of(rules.get("ailabel"));
    if let Some(c) = lab_re.captures(&t) {
        let a: i64 = c[1].parse().unwrap_or(0);
        let b: i64 = c[2].parse().unwrap_or(0);
        if a >= 2 && a * 2 >= b {
            out.push(("ailabel".to_string(), t.clone()));
        }
    }
    if st_of(rules.get("aidesc")) == "fail" {
        out.push(("aidesc".to_string(), tx_of(rules.get("aidesc"))));
    }
    if st_of(rules.get("kids")) == "fail" {
        out.push(("kids".to_string(), tx_of(rules.get("kids"))));
    }
    if st_of(rules.get("movies")) == "fail" {
        out.push(("movies".to_string(), tx_of(rules.get("movies"))));
    }
    for k in ["web", "deny"] {
        if st_of(rules.get(k)) == "fail" {
            out.push((k.to_string(), tx_of(rules.get(k))));
        }
    }
    out
}

/// Returns the slopscore result object.
pub fn score(rules: &Map<String, Value>, g: Option<&str>) -> Value {
    static LAB: OnceLock<Regex> = OnceLock::new();
    let lab_re = LAB.get_or_init(|| Regex::new(r"labels (\d+) of (\d+)").unwrap());
    let mut parts: Vec<(String, String, f64, String)> = Vec::new();
    for (k, r) in rules {
        if r.is_null() || rule_of(k).is_none() {
            continue;
        }
        let rule = rule_of(k).unwrap();
        let mut fam = rule.family.to_string();
        let st = st_of(Some(r));
        let t = tx_of(Some(r));
        let e = if k == "ailabel" {
            match lab_re.captures(&t).and_then(|c| c[1].parse::<i64>().ok()) {
                Some(n) if n >= 1 => Some(1.0),
                _ => Some(0.0),
            }
        } else if k == "script" {
            if st != "warn" && st != "fail" {
                continue;
            }
            if t.contains("outrage") || t.contains("slur") {
                fam = "hate".to_string();
            }
            Some(if st == "fail" { 1.0 } else { 0.5 })
        } else {
            evidence(k, Some(r), rules, g)
        };
        if let Some(e) = e {
            if e != 0.0 {
                parts.push((fam, k.clone(), e * rule.weight, t));
            }
        }
    }
    let mut fams: Vec<(String, Vec<f64>)> = Vec::new();
    for (fam, _, p, _) in &parts {
        if let Some(f) = fams.iter_mut().find(|f| &f.0 == fam) {
            f.1.push(*p);
        } else {
            fams.push((fam.clone(), vec![*p]));
        }
    }
    let mut total_f: Vec<(String, f64)> = Vec::new();
    for (fam, mut ps) in fams {
        ps.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut tot = ps[0];
        if ps.len() > 1 {
            tot += 0.5 * ps[1..ps.len().min(2)].iter().sum::<f64>();
        }
        if ps.len() > 2 {
            tot += 0.25 * ps[2..].iter().sum::<f64>();
        }
        if fam == "audience" {
            tot = tot.min(AUDIENCE_CAP);
        }
        total_f.push((fam, tot));
    }
    let content: f64 = total_f
        .iter()
        .filter(|(f, _)| f != "audience")
        .map(|(_, v)| *v)
        .sum();
    let good = good_signs(rules);
    let minus = (-GOOD_CAP).max(good.iter().map(|(_, p, _)| *p).sum::<f64>());
    let total: f64 = total_f.iter().map(|(_, v)| *v).sum::<f64>() + minus;
    let hard = hard_facts(rules);
    let (verdict, doubt) = if !hard.is_empty() {
        ("rejected", false)
    } else if total >= HIDE && content >= NEED_CONTENT {
        ("rejected", false)
    } else {
        ("passed", total >= DOUBT && content >= DOUBT_CONTENT)
    };
    parts.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    let why = if !hard.is_empty() {
        hard[0].1.clone()
    } else if !parts.is_empty() && (verdict == "rejected" || doubt) {
        parts[0].3.clone()
    } else {
        String::new()
    };
    let parts_out: Vec<Value> = parts
        .iter()
        .map(|(_, k, p, t)| json!([k, p, t]))
        .collect();
    let good_out: Vec<Value> = good
        .iter()
        .map(|(k, p, t)| json!([k, p, t]))
        .collect();
    let hard_out: Vec<Value> = hard.iter().map(|(k, _)| json!(k)).collect();
    let mut out = Map::new();
    out.insert("verdict".to_string(), json!(verdict));
    out.insert("doubt".to_string(), json!(doubt));
    out.insert("points".to_string(), json!(total));
    out.insert("content".to_string(), json!(content));
    out.insert("hard".to_string(), Value::Array(hard_out));
    out.insert("parts".to_string(), Value::Array(parts_out));
    out.insert("good".to_string(), Value::Array(good_out));
    out.insert("why".to_string(), json!(why));
    Value::Object(out)
}

fn one(x: f64) -> String {
    format!("{:.1}", (x * 10.0 + 0.5).floor() / 10.0)
}

pub fn summary(s: &Value) -> String {
    let hard = s.get("hard").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !hard.is_empty() {
        return format!("hidden: {}", s.get("why").and_then(|v| v.as_str()).unwrap_or(""));
    }
    let parts = s.get("parts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let bits: Vec<String> = parts
        .iter()
        .take(4)
        .map(|p| {
            let k = p.get(0).and_then(|v| v.as_str()).unwrap_or("");
            let pt = p.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0);
            format!("{} {}", k, one(pt))
        })
        .collect();
    let bits = bits.join(", ");
    let good: Vec<String> = s
        .get("good")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|g| g.get(0).and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let good_s = good.join(", ");
    let mut extra: Vec<String> = Vec::new();
    if !bits.is_empty() {
        extra.push(bits);
    }
    if !good_s.is_empty() {
        extra.push(format!("less for {}", good_s));
    }
    let extra = extra.join("; ");
    let pts = s.get("points").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let mut out = format!("slop points {}", one(pts));
    if !extra.is_empty() {
        out.push_str(&format!(" ({})", extra));
    }
    out.push_str(&format!(" against a line of {}", one(HIDE)));
    let _ = HashMap::<String, String>::new();
    out
}
