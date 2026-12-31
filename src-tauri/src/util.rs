//! Shared helpers for the Eligo backend.
//! Ported from Genretube app/yt.py, app/server.py and app/topics.py (2026-12-30).
use regex::Regex;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn make_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("http client")
}

/// One shared blocking HTTP client (connection pool, rustls).
pub fn client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(make_client)
}

pub static UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// Key of an object; null when missing.
pub fn k<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&Value::Null)
}

pub fn ks<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

pub fn ki(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

pub fn kf(v: &Value, key: &str) -> f64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Nested lookup over object keys.
pub fn path<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    let mut o = v;
    for key in keys {
        if o.is_null() {
            return &Value::Null;
        }
        o = o.get(*key).unwrap_or(&Value::Null);
    }
    o
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Text of an InnerTube text object (str, simpleText, content or runs).
pub fn txt(x: &Value) -> String {
    if x.is_null() {
        return String::new();
    }
    if let Some(s) = x.as_str() {
        return s.to_string();
    }
    let c = ks(x, "content");
    if !c.is_empty() {
        return c.to_string();
    }
    let s = ks(x, "simpleText");
    if !s.is_empty() {
        return s.to_string();
    }
    x.get("runs")
        .and_then(|r| r.as_array())
        .map(|a| {
            a.iter()
                .map(|r| ks(r, "text").to_string())
                .collect::<String>()
        })
        .unwrap_or_default()
}

pub fn num(s: &str) -> Option<i64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([\d.,]+)\s*([KMB]?)").unwrap());
    let c = re.captures(s)?;
    let n: f64 = c[1].replace(',', "").parse().ok()?;
    let mult = match &c[2] {
        "K" => 1e3,
        "M" => 1e6,
        "B" => 1e9,
        _ => 1.0,
    };
    Some((n * mult) as i64)
}

pub fn hms(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let mut parts = vec![];
    for x in s.split(':') {
        parts.push(x.trim().parse::<i64>().ok()?);
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = 0i64;
    let mut mult = 1i64;
    for v in parts.iter().rev() {
        out += v * mult;
        mult *= 60;
    }
    Some(out)
}

pub fn https(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{}", u)
    } else {
        u.to_string()
    }
}

/// Every value under `key`, in document order.
pub fn walk<'a>(o: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match o {
        Value::Object(map) => {
            for (k, v) in map {
                if k == key {
                    out.push(v);
                } else {
                    walk(v, key, out);
                }
            }
        }
        Value::Array(a) => {
            for v in a {
                walk(v, key, out);
            }
        }
        _ => {}
    }
}

pub fn walk_vec<'a>(o: &'a Value, key: &str) -> Vec<&'a Value> {
    let mut out = vec![];
    walk(o, key, &mut out);
    out
}

/// Run `f` over the items on a few threads; results keep the input order.
pub fn par_map<T: Send, R: Send, F: Fn(T) -> R + Sync>(items: Vec<T>, f: F) -> Vec<R> {
    let n = items.len();
    if n == 0 {
        return vec![];
    }
    let threads = n.min(8).max(1);
    let mut chunks: Vec<Vec<(usize, T)>> = (0..threads).map(|_| vec![]).collect();
    for (i, item) in items.into_iter().enumerate() {
        chunks[i % threads].push((i, item));
    }
    let mut results: Vec<Option<R>> = (0..n).map(|_| None).collect();
    let fref = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|ch| s.spawn(move || ch.into_iter().map(|(i, it)| (i, fref(it))).collect::<Vec<_>>()))
            .collect();
        for h in handles {
            if let Ok(rs) = h.join() {
                for (i, r) in rs {
                    results[i] = Some(r);
                }
            }
        }
    });
    results.into_iter().map(|r| r.unwrap()).collect()
}

/// Where the catalog JSON lives at runtime.
pub fn catalog_path() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("ELIGO_CATALOG") {
        cands.push(PathBuf::from(p));
    }
    cands.push(PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../catalog/out/catalog.json"
    )));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("catalog/out/catalog.json"));
            cands.push(d.join("resources/catalog.json"));
            cands.push(d.join("../../catalog/out/catalog.json"));
            // installed bundles: /usr/bin/eligo -> /usr/lib/<product>/...
            for rel in [
                "../lib/eligo/catalog.json",
                "../lib/eligo/resources/catalog.json",
                "../lib/eligo/catalog/out/catalog.json",
                "../lib/eligo/_up_/catalog/out/catalog.json",
                "../lib/Eligo/catalog.json",
                "../lib/Eligo/resources/catalog.json",
                "../lib/Eligo/_up_/catalog/out/catalog.json",
                "../share/eligo/catalog.json",
                "../share/eligo/catalog/out/catalog.json",
            ] {
                cands.push(d.join(rel));
            }
        }
    }
    for c in [
        "catalog/out/catalog.json",
        "../catalog/out/catalog.json",
        "../../catalog/out/catalog.json",
    ] {
        cands.push(PathBuf::from(c));
    }
    cands.into_iter().find(|p| p.exists())
}

/// The app folder (frontend + cache), resolved the same way.
pub fn app_dir() -> PathBuf {
    if let Ok(p) = std::env::var("ELIGO_APP") {
        return PathBuf::from(p);
    }
    let dev = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../app"));
    if dev.exists() {
        return dev;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            for c in [d.join("../app"), d.join("../../app"), d.join("app")] {
                if c.exists() {
                    return c;
                }
            }
        }
    }
    PathBuf::from("app")
}

pub fn cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("ELIGO_CACHE") {
        return PathBuf::from(p);
    }
    let app = app_dir();
    let has_web = app.join("index.html").exists();
    if has_web {
        return app.join("cache");
    }
    // installed bundle: keep caches in the user's cache folder
    if let Ok(x) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(x).join("eligo");
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".cache").join("eligo");
    }
    app.join("cache")
}

/// Insertion-ordered string map used by the caches.
pub fn cache_get(c: &RwLock<std::collections::HashMap<String, (f64, Value)>>, key: &str, ttl: f64) -> Option<Value> {
    let g = c.read().unwrap();
    if let Some((t, v)) = g.get(key) {
        if now() - t < ttl {
            return Some(v.clone());
        }
    }
    None
}
