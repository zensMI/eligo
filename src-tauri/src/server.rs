//! Local HTTP server for the app: YouTube work, media proxy, captions, search, slop checks.
//! Ported from Genretube app/server.py (2026-12-30). Uses our InnerTube readers instead of yt-dlp.
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::{build, fastplay, genre_model, genres, slopmodel, topics, util, wiki, yt};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Cursor, Read};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use tiny_http::{Header, Request, Response, Server, StatusCode};

const PLAY_TTL: f64 = 4.0 * 3600.0;

type AssetSource = Box<dyn Fn(String) -> Option<Vec<u8>> + Send + Sync>;
static ASSETS: OnceLock<AssetSource> = OnceLock::new();

/// The desktop app's bundled pages (app/dist), served as a fallback when the app folder is not on disk.
pub fn set_asset_source<F: Fn(String) -> Option<Vec<u8>> + Send + Sync + 'static>(f: F) {
    let _ = ASSETS.set(Box::new(f));
}

struct State {
    play: Mutex<HashMap<String, (f64, Value)>>,
    subs: fastplay::Subs,
    channels: HashMap<String, Value>,
    gmed: HashMap<String, f64>,
    checks: Mutex<Map<String, Value>>,
    search: Mutex<HashMap<String, (f64, Value)>>,
    downloads: Mutex<Map<String, Value>>,
    trc: Mutex<HashMap<String, Vec<Value>>>,
    hg: Mutex<HashMap<String, Option<(String, String)>>>,
    feed: Mutex<HashMap<String, (f64, Vec<Value>)>>,
    coms: Mutex<HashMap<String, Value>>,
}

fn state() -> &'static State {
    static S: OnceLock<State> = OnceLock::new();
    S.get_or_init(|| {
        let (channels, gmed) = load_catalog();
        State {
            play: Mutex::new(HashMap::new()),
            subs: Mutex::new(HashMap::new()),
            channels,
            gmed,
            checks: Mutex::new(Map::new()),
            search: Mutex::new(HashMap::new()),
            downloads: Mutex::new(Map::new()),
            trc: Mutex::new(HashMap::new()),
            hg: Mutex::new(HashMap::new()),
            feed: Mutex::new(HashMap::new()),
            coms: Mutex::new(HashMap::new()),
        }
    })
}

fn load_catalog() -> (HashMap<String, Value>, HashMap<String, f64>) {
    let mut channels: HashMap<String, Value> = HashMap::new();
    let mut gmed: HashMap<String, f64> = HashMap::new();
    let p = match util::catalog_path() {
        Some(p) => p,
        None => return (channels, gmed),
    };
    let cat: Value = match std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(v) => v,
        None => return (channels, gmed),
    };
    static LIKES: OnceLock<Regex> = OnceLock::new();
    let lr = LIKES.get_or_init(|| Regex::new(r"1 like per (\d+) views, ([\d.]+)x").unwrap());
    let mut meds: HashMap<String, Vec<f64>> = HashMap::new();
    if let Some(cs) = cat.get("channels").and_then(|v| v.as_array()) {
        for c in cs {
            let id = c.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let g = c.get("g").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut o = Map::new();
            for key in ["verdict", "score", "g", "s", "name", "rules"] {
                o.insert(key.to_string(), c.get(key).cloned().unwrap_or(Value::Null));
            }
            let text = c
                .get("rules")
                .and_then(|r| r.get("likes"))
                .and_then(|l| l.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            if let Some(m) = lr.captures(text) {
                let a: f64 = m[1].parse().unwrap_or(0.0);
                let b: f64 = m[2].parse().unwrap_or(0.0);
                if a > 0.0 && b > 0.0 {
                    meds.entry(g.clone()).or_default().push(1.0 / a / b);
                }
            }
            channels.insert(id, Value::Object(o));
        }
    }
    for (g, mut v) in meds {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        gmed.insert(g, v[v.len() / 2]);
    }
    (channels, gmed)
}

fn cache_file(name: &str) -> std::path::PathBuf {
    util::cache_dir().join(name)
}

fn load_files() {
    let st = state();
    // checks
    if let Ok(b) = std::fs::read(cache_file("checks.json")) {
        if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&b) {
            let mut c = st.checks.lock().unwrap();
            for (k, v) in m {
                let at = v.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if util::now() - at < 7.0 * 86400.0 {
                    c.insert(k, v);
                }
            }
        }
    }
    // play cache
    if let Ok(b) = std::fs::read(cache_file("play.json")) {
        if let Ok(d) = serde_json::from_slice::<Value>(&b) {
            let mut p = st.play.lock().unwrap();
            if let Some(Value::Object(m)) = d.get("play") {
                for (vid, v) in m {
                    if let Some(arr) = v.as_array() {
                        let t = arr.first().and_then(|x| x.as_f64()).unwrap_or(0.0);
                        if util::now() - t < PLAY_TTL - 1800.0 {
                            p.insert(vid.clone(), (t, arr.get(1).cloned().unwrap_or(Value::Null)));
                        }
                    }
                }
            }
            let mut s = st.subs.lock().unwrap();
            if let Some(arr) = d.get("subs").and_then(|v| v.as_array()) {
                for e in arr {
                    if let (Some(a), Some(b), Some(u)) = (
                        e.get(0).and_then(|x| x.as_str()),
                        e.get(1).and_then(|x| x.as_str()),
                        e.get(2).and_then(|x| x.as_str()),
                    ) {
                        if p.contains_key(a) {
                            s.insert((a.to_string(), b.to_string()), u.to_string());
                        }
                    }
                }
            }
        }
    }
    // home genre cache
    if let Ok(b) = std::fs::read(cache_file("home_genre.json")) {
        if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&b) {
            let mut hg = st.hg.lock().unwrap();
            for (k, v) in m {
                if let Some(a) = v.as_array() {
                    let g = a.first().and_then(|x| x.as_str()).map(|s| s.to_string());
                    let s = a.get(1).and_then(|x| x.as_str()).map(|s| s.to_string());
                    if let (Some(g), Some(s)) = (g, s) {
                        hg.insert(k, Some((g, s)));
                    } else {
                        hg.insert(k, None);
                    }
                } else {
                    hg.insert(k, None);
                }
            }
        }
    }
}

fn save_checks() {
    let st = state();
    let data = {
        let c = st.checks.lock().unwrap();
        let now = util::now();
        let mut o = Map::new();
        for (k, v) in c.iter() {
            let at = v.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
            if now - at < 7.0 * 86400.0 {
                o.insert(k.clone(), v.clone());
            }
        }
        o
    };
    let _ = std::fs::create_dir_all(util::cache_dir());
    let tmp = cache_file("checks.tmp");
    if std::fs::write(&tmp, serde_json::to_string(&Value::Object(data)).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, cache_file("checks.json"));
    }
}

fn save_play() {
    let st = state();
    let now = util::now();
    let mut list: Vec<(String, f64, Value)> = {
        let p = st.play.lock().unwrap();
        p.iter()
            .filter(|(_, v)| now - v.0 < PLAY_TTL)
            .map(|(k, v)| (k.clone(), v.0, v.1.clone()))
            .collect()
    };
    list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    list.truncate(150);
    let mut play = Map::new();
    for (k, t, v) in &list {
        play.insert(k.clone(), json!([t, v]));
    }
    let subs_all = st.subs.lock().unwrap();
    let subs: Vec<Value> = subs_all
        .iter()
        .filter(|((v, _), _)| list.iter().any(|(k, _, _)| k == v))
        .map(|((v, k), u)| json!([v, k, u]))
        .collect();
    let body = json!({"play": play, "subs": subs});
    let _ = std::fs::create_dir_all(util::cache_dir());
    let tmp = cache_file("play.tmp");
    if std::fs::write(&tmp, serde_json::to_string(&body).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, cache_file("play.json"));
    }
}

// ---------- verdicts ----------
fn verdict_of(cid: &str) -> Option<Value> {
    let st = state();
    let c = st
        .channels
        .get(cid)
        .cloned()
        .or_else(|| st.checks.lock().unwrap().get(cid).cloned())?;
    let o = c.get("out").cloned().unwrap_or(Value::Null);
    let g = c.get("g").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut name = c.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if name.is_empty() {
        name = o.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    }
    let mut rules: Map<String, Value> = c
        .get("rules")
        .and_then(|r| r.as_object())
        .cloned()
        .unwrap_or_default();
    let vids: Vec<Value> = o.get("videos").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !rules.contains_key("trained") && !vids.is_empty() {
        if let Some((hit, _p, msg)) = slopmodel::judge(&o, None) {
            rules.insert(
                "trained".into(),
                json!({"status": if hit { "warn" } else { "ok" }, "text": msg}),
            );
        }
    }
    let titles: Vec<String> = vids.iter().map(|v| v.get("t").and_then(|x| x.as_str()).unwrap_or("").to_string()).collect();
    let (rules2, s) = build::verdict(
        &rules,
        if g.is_empty() { None } else { Some(&g) },
        if name.is_empty() { None } else { Some(&name) },
        if vids.is_empty() { None } else { Some(&titles) },
    );
    let mut verdict = s["verdict"].as_str().unwrap_or("").to_string();
    let doubt = s["doubt"].as_bool().unwrap_or(false);
    let mut why = s["why"].as_str().unwrap_or("").to_string();
    if verdict == "passed" && c.get("verdict").and_then(|v| v.as_str()) == Some("thin") {
        verdict = "thin".to_string();
        why = rules2
            .get("evidence")
            .and_then(|v| v.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
    }
    let sure = if st.channels.contains_key(cid) {
        true
    } else {
        o.get("g_sure").and_then(|v| v.as_bool()).unwrap_or(true)
    };
    let mut out = Map::new();
    out.insert("verdict".into(), json!(verdict));
    out.insert("doubt".into(), json!(doubt));
    out.insert("score".into(), c.get("score").cloned().unwrap_or(Value::Null));
    out.insert("g".into(), c.get("g").cloned().unwrap_or(Value::Null));
    out.insert("s".into(), c.get("s").cloned().unwrap_or(Value::Null));
    out.insert("g_sure".into(), json!(sure));
    out.insert("why".into(), json!(why));
    Some(Value::Object(out))
}

// ---------- play / captions ----------
fn play(vid: &str, fresh: bool) -> Result<Value, String> {
    let st = state();
    {
        let p = st.play.lock().unwrap();
        if let Some((t, v)) = p.get(vid) {
            if !fresh && util::now() - t < PLAY_TTL {
                return Ok(v.clone());
            }
        }
    }
    let pl = fastplay::player(vid, fresh)?;
    let out = fastplay::build(vid, &pl, &st.subs).ok_or_else(|| "YouTube returned no playable stream".to_string())?;
    st.play.lock().unwrap().insert(vid.to_string(), (util::now(), out.clone()));
    save_play();
    Ok(out)
}

fn sub_url(vid: &str, key: &str) -> Option<String> {
    let st = state();
    if let Some(u) = st.subs.lock().unwrap().get(&(vid.to_string(), key.to_string())) {
        return Some(u.clone());
    }
    let _ = play(vid, false);
    if let Some(u) = st.subs.lock().unwrap().get(&(vid.to_string(), key.to_string())) {
        return Some(u.clone());
    }
    let _ = play(vid, true);
    if let Some(u) = st.subs.lock().unwrap().get(&(vid.to_string(), key.to_string())) {
        return Some(u.clone());
    }
    let kp: Vec<&str> = key.split('-').collect();
    let s = st.subs.lock().unwrap();
    for ((v, k), u) in s.iter() {
        let kk: Vec<&str> = k.split('-').collect();
        if v == vid && kk.len() > 1 && kp.len() > 1 && kk[1] == kp[1] && k.chars().next() == key.chars().next() {
            return Some(u.clone());
        }
    }
    None
}

fn subs_bytes(vid: &str, key: &str) -> Result<Vec<u8>, String> {
    let url = sub_url(vid, key).ok_or_else(|| "no such caption track".to_string())?;
    let r = util::client()
        .get(&url)
        .header("User-Agent", build::UA)
        .timeout(Duration::from_secs(20))
        .send()
        .map_err(|e| e.to_string())?;
    r.bytes().map(|b| b.to_vec()).map_err(|e| e.to_string())
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn cues(vid: &str, key: &str) -> Result<Vec<Value>, String> {
    if let Some(tl) = key.strip_prefix("t-") {
        return translated_cues(vid, tl);
    }
    let url = sub_url(vid, key).ok_or_else(|| "no such caption track".to_string())?;
    static FMT: OnceLock<Regex> = OnceLock::new();
    let fmt = FMT.get_or_init(|| Regex::new(r"([?&])fmt=[^&]*").unwrap());
    let mut url = fmt.replace(&url, "${1}fmt=json3").to_string();
    if !url.contains("fmt=json3") {
        url.push_str("&fmt=json3");
    }
    let raw = util::client()
        .get(&url)
        .header("User-Agent", build::UA)
        .timeout(Duration::from_secs(20))
        .send()
        .map_err(|e| e.to_string())?
        .bytes()
        .map_err(|e| e.to_string())?;
    let d: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let events: Vec<&Value> = d
        .get("events")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter(|e| e.get("segs").map(|s| s.is_array()).unwrap_or(false)).collect())
        .unwrap_or_default();
    static WS: OnceLock<Regex> = OnceLock::new();
    let ws = WS.get_or_init(|| Regex::new(r"[ \t]+").unwrap());
    let auto = key.starts_with("a-");
    let mut out: Vec<Value> = vec![];
    if !auto {
        for e in events {
            let segs = e.get("segs").and_then(|s| s.as_array()).cloned().unwrap_or_default();
            let t: String = segs
                .iter()
                .map(|x| x.get("utf8").and_then(|u| u.as_str()).unwrap_or(""))
                .collect::<String>()
                .trim()
                .to_string();
            if t.is_empty() || t == "\n" {
                continue;
            }
            let a = e.get("tStartMs").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0;
            let dms = e.get("dDurationMs").and_then(|x| x.as_f64()).unwrap_or(2000.0) / 1000.0;
            let txt = ws.replace_all(&t, " ").to_string();
            out.push(json!([r2(a), r2(a + dms), txt]));
        }
        return Ok(out);
    }
    let mut words: Vec<(f64, String)> = vec![];
    for e in events {
        if util::truthy(e.get("aAppend").unwrap_or(&Value::Null)) {
            continue;
        }
        let t0 = e.get("tStartMs").and_then(|x| x.as_f64()).unwrap_or(0.0);
        for x in e.get("segs").and_then(|s| s.as_array()).map(|a| a.as_slice()).unwrap_or(&[]) {
            let w = x.get("utf8").and_then(|u| u.as_str()).unwrap_or("").trim().to_string();
            if !w.is_empty() && w != "\n" {
                let off = x.get("tOffsetMs").and_then(|v| v.as_f64()).unwrap_or(0.0);
                words.push(((t0 + off) / 1000.0, w));
            }
        }
    }
    words.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut line: Vec<String> = vec![];
    let mut start: Option<f64> = None;
    let mut out2: Vec<(f64, f64, String)> = vec![];
    static PUNCT: OnceLock<Regex> = OnceLock::new();
    let punct = PUNCT.get_or_init(|| Regex::new(r"[.?!,]$").unwrap());
    let flush = |line: &mut Vec<String>, start: &mut Option<f64>, out2: &mut Vec<(f64, f64, String)>, end: f64| {
        if !line.is_empty() {
            if let Some(s) = *start {
                out2.push((r2(s), r2(end), line.join(" ")));
            }
        }
        line.clear();
        *start = None;
    };
    for i in 0..words.len() {
        let (t, w) = &words[i];
        let nxt = if i + 1 < words.len() { words[i + 1].0 } else { t + 1.5 };
        if start.is_none() {
            start = Some(*t);
        }
        line.push(w.clone());
        let joined = line.join(" ");
        let n = joined.chars().count();
        if n >= 42 || nxt - t > 1.2 || t - start.unwrap_or(*t) > 3.6 || (n > 24 && punct.is_match(w)) {
            let end = if nxt - t > 1.2 { nxt.min(t + 1.6) } else { nxt };
            flush(&mut line, &mut start, &mut out2, end);
        }
    }
    let last_end = words.last().map(|w| w.0 + 1.5).unwrap_or(0.0);
    flush(&mut line, &mut start, &mut out2, last_end);
    for i in 0..out2.len().saturating_sub(1) {
        if out2[i].1 > out2[i + 1].0 {
            out2[i].1 = out2[i + 1].0;
        }
    }
    for (a, b, t) in out2 {
        out.push(json!([a, b, t]));
    }
    Ok(out)
}

fn translate_lines(lines: &[String], tl: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let mut chunk: Vec<String> = vec![];
        let mut n = 0usize;
        while i < lines.len() && n + lines[i].chars().count() < 3800 {
            let t = lines[i].replace('\n', " ");
            let t = t.trim();
            let t = if t.is_empty() { ".".to_string() } else { t.to_string() };
            n += t.chars().count() + 1;
            chunk.push(t);
            i += 1;
        }
        if chunk.is_empty() {
            let t: String = lines[i].chars().take(3800).collect();
            chunk.push(t);
            i += 1;
        }
        let body = format!("q={}", percent_encoding::utf8_percent_encode(&chunk.join("\n"), percent_encoding::NON_ALPHANUMERIC));
        let u = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&dt=t&tl={}",
            percent_encoding::utf8_percent_encode(tl, percent_encoding::NON_ALPHANUMERIC)
        );
        let d: Value = match util::client()
            .post(&u)
            .header("User-Agent", build::UA)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout(Duration::from_secs(20))
            .send()
            .ok()
            .and_then(|r| r.bytes().ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            Some(v) => v,
            None => {
                out.extend(chunk);
                continue;
            }
        };
        let mut got_s = String::new();
        if let Some(arr) = d.get(0).and_then(|v| v.as_array()) {
            for seg in arr {
                got_s.push_str(seg.get(0).and_then(|v| v.as_str()).unwrap_or(""));
            }
        }
        let mut got: Vec<String> = got_s.split('\n').map(|g| g.trim().to_string()).collect();
        if got.len() < chunk.len() {
            got.extend(chunk[got.len()..].iter().cloned());
        }
        out.extend(got.into_iter().take(chunk.len()));
    }
    out
}

fn translated_cues(vid: &str, tl: &str) -> Result<Vec<Value>, String> {
    let st = state();
    let key = format!("{}|{}", vid, tl);
    if let Some(v) = st.trc.lock().unwrap().get(&key) {
        return Ok(v.clone());
    }
    let p = play(vid, false)?;
    let caps: Vec<Value> = p.get("captions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let pick = caps
        .iter()
        .find(|c| !util::truthy(c.get("auto").unwrap_or(&Value::Null)) && util::ks(c, "lang").starts_with("en"))
        .or_else(|| {
            caps.iter().find(|c| {
                util::truthy(c.get("auto").unwrap_or(&Value::Null))
                    && util::ks(c, "key") != "a-en"
                    && !util::ks(c, "name").contains("translated")
            })
        })
        .or_else(|| caps.iter().find(|c| !util::truthy(c.get("auto").unwrap_or(&Value::Null))))
        .or_else(|| caps.first())
        .ok_or_else(|| "no captions to translate".to_string())?;
    let src = cues(vid, util::ks(pick, "key"))?;
    let texts: Vec<String> = src
        .iter()
        .map(|c| c.get(2).and_then(|x| x.as_str()).unwrap_or("").to_string())
        .collect();
    let txt = translate_lines(&texts, tl);
    let out: Vec<Value> = src
        .iter()
        .zip(txt.iter())
        .map(|(c, t)| json!([c.get(0).cloned().unwrap_or(Value::Null), c.get(1).cloned().unwrap_or(Value::Null), t]))
        .collect();
    st.trc.lock().unwrap().insert(key, out.clone());
    Ok(out)
}

fn keep_transcript(vid: &str, key: &str, cs: &[Value]) {
    if cs.is_empty() {
        return;
    }
    let dir = util::cache_dir().join("transcripts");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(format!("{}.json", vid));
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(old) = serde_json::from_slice::<Value>(&b) {
            let ok = old.get("key").and_then(|x| x.as_str()).unwrap_or("");
            if !ok.starts_with("a-") || key.starts_with("a-") {
                return;
            }
        }
    }
    let _ = std::fs::write(&p, serde_json::to_string(&json!({"key": key, "cues": cs})).unwrap_or_default());
}

fn pick_track(vid: &str) -> Option<String> {
    let p = play(vid, false).ok()?;
    let caps: Vec<Value> = p.get("captions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let pick = caps
        .iter()
        .find(|c| !util::truthy(c.get("auto").unwrap_or(&Value::Null)) && util::ks(c, "lang").starts_with("en"))
        .or_else(|| caps.iter().find(|c| util::truthy(c.get("auto").unwrap_or(&Value::Null)) && util::ks(c, "lang").starts_with("en")))
        .or_else(|| caps.first());
    pick.map(|c| util::ks(c, "key").to_string())
}

fn transcript(vid: &str) -> Value {
    let dir = util::cache_dir().join("transcripts");
    let p = dir.join(format!("{}.json", vid));
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(v) = serde_json::from_slice::<Value>(&b) {
            return v;
        }
    }
    let key = match pick_track(vid) {
        Some(k) => k,
        None => return json!({"key": null, "cues": []}),
    };
    match cues(vid, &key) {
        Ok(cs) => {
            keep_transcript(vid, &key, &cs);
            json!({"key": key, "cues": cs})
        }
        Err(_) => json!({"key": null, "cues": []}),
    }
}

fn tsearch(q: &str, ids: &[String]) -> Value {
    static W: OnceLock<Regex> = OnceLock::new();
    let w = W.get_or_init(|| Regex::new(r"[\w']+").unwrap());
    let words: Vec<String> = w
        .find_iter(&q.to_lowercase())
        .map(|m| m.as_str().to_string())
        .filter(|x| x.chars().count() > 1)
        .collect();
    if words.is_empty() {
        return json!({"hits": [], "have": 0});
    }
    let phrase = words.join(" ");
    let dir = util::cache_dir().join("transcripts");
    let mut hits: Vec<Value> = vec![];
    let mut have = 0;
    for vid in ids {
        let p = dir.join(format!("{}.json", vid));
        if !p.exists() {
            continue;
        }
        have += 1;
        let cs: Vec<Value> = match std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get("cues").and_then(|c| c.as_array()).cloned())
        {
            Some(c) => c,
            None => continue,
        };
        let mut found: Vec<Value> = vec![];
        for i in 0..cs.len() {
            let window: String = cs[i..cs.len().min(i + 3)]
                .iter()
                .map(|x| x.get(2).and_then(|t| t.as_str()).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if phrase.contains(&window) || (phrase == window && false) || window.contains(&phrase) || words.iter().all(|w| window.contains(w)) {
                let t = cs[i].get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
                if let Some(last) = found.last() {
                    if t - last.get("t").and_then(|x| x.as_f64()).unwrap_or(0.0) < 20.0 {
                        continue;
                    }
                }
                let lo = i.saturating_sub(1);
                let txt: String = cs[lo..cs.len().min(i + 3)]
                    .iter()
                    .map(|x| x.get(2).and_then(|t| t.as_str()).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ");
                found.push(json!({"t": t, "text": txt}));
            }
        }
        if !found.is_empty() {
            let n = found.len();
            found.truncate(6);
            hits.push(json!({"id": vid, "n": n, "at": found}));
        }
    }
    hits.sort_by(|a, b| b["n"].as_i64().cmp(&a["n"].as_i64()));
    hits.truncate(40);
    json!({"hits": hits, "have": have})
}

// ---------- search ----------
fn guess_place(title: &str) -> (Option<String>, Option<String>) {
    let sc = build::score_text(title, None);
    if sc.is_empty() {
        return (None, None);
    }
    let mut gs: Vec<(String, usize)> = vec![];
    for ((g, _), n) in &sc {
        if let Some(e) = gs.iter_mut().find(|e| &e.0 == g) {
            e.1 += n;
        } else {
            gs.push((g.clone(), *n));
        }
    }
    let mut best = &gs[0];
    for e in &gs[1..] {
        if e.1 > best.1 {
            best = e;
        }
    }
    let g = best.0.clone();
    let mut sb: Option<(String, usize)> = None;
    for ((gg, s), n) in &sc {
        if gg == &g && sb.as_ref().map(|b| *n > b.1).unwrap_or(true) {
            sb = Some((s.clone(), *n));
        }
    }
    (Some(g), sb.map(|x| x.0))
}

fn ai_handle() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"AI(?=[A-Z0-9]|$)|(?<![a-z])ai[-_]").unwrap())
}

fn handle_flag(handle: &str, ch: &str) -> Option<String> {
    let s = format!("{} {}", handle, ch);
    // lookbehind is not supported by the regex crate: check the two patterns by hand
    let bytes = s.as_bytes();
    let ai_before_big = s
        .char_indices()
        .any(|(i, c)| {
            c == 'A'
                && s[i..].starts_with("AI")
                && s[i + 2..].chars().next().map(|n| n.is_ascii_uppercase() || n.is_ascii_digit()).unwrap_or(true)
        });
    let ai_lower = s
        .char_indices()
        .any(|(i, c)| {
            c == 'a'
                && s[i..].starts_with("ai-") || c == 'a' && s[i..].starts_with("ai_") && (i == 0 || !bytes[i - 1].is_ascii_lowercase())
        });
    if ai_before_big || ai_lower {
        Some("AI channel name".to_string())
    } else {
        None
    }
}

fn search(q: &str) -> Value {
    let st = state();
    let key = q.to_lowercase().trim().to_string();
    {
        let c = st.search.lock().unwrap();
        if let Some((t, v)) = c.get(&key) {
            if util::now() - t < 1800.0 {
                return v.clone();
            }
        }
    }
    let page = yt::search_page(q, "", "", "", None);
    let raw_v: Vec<Value> = page
        .get("videos")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|v| util::ki(v, "dur") >= 180)
        .collect();
    let vs: Vec<Value> = raw_v
        .into_iter()
        .map(|v| {
            let t = util::ks(&v, "t").to_string();
            let ch = util::ks(&v, "ch").to_string();
            let cid = util::ks(&v, "cid").to_string();
            let handle = util::ks(&v, "handle").to_string();
            let chk = verdict_of(&cid);
            let (g, s) = match &chk {
                Some(c) => {
                    let cg = util::ks(c, "g").to_string();
                    let cs = util::ks(c, "s").to_string();
                    let s2 = build::place_video(&t, &cg, &cs);
                    (Some(cg), Some(s2))
                }
                None => guess_place(&t),
            };
            let mut flag = build::quick_flag(&t, &ch);
            if flag.is_none() {
                flag = handle_flag(&handle, &ch);
            }
            let bait = (build::title_bait(&t) * 100.0).round() / 100.0;
            let mut o = v.clone();
            if let Some(obj) = o.as_object_mut() {
                obj.insert("bait".into(), json!(bait));
                obj.insert("flag".into(), json!(flag));
                obj.insert("check".into(), chk.unwrap_or(Value::Null));
                obj.insert("g".into(), json!(g));
                obj.insert("s".into(), json!(s));
            }
            o
        })
        .collect();
    let raw_c = yt::channel_results(q);
    let chans: Vec<Value> = raw_c
        .as_array()
        .map(|a| a.iter().take(8).cloned().collect::<Vec<Value>>())
        .unwrap_or_default()
        .into_iter()
        .map(|c| {
            let id = util::ks(&c, "id").to_string();
            let name = util::ks(&c, "name").to_string();
            let handle = util::ks(&c, "handle").to_string();
            let mut flag = build::quick_flag("", &name);
            if flag.is_none() {
                flag = handle_flag(&handle, &name);
            }
            let mut o = c.clone();
            if let Some(obj) = o.as_object_mut() {
                obj.insert("check".into(), verdict_of(&id).unwrap_or(Value::Null));
                obj.insert("flag".into(), json!(flag));
                obj.insert("thumb".into(), c.get("av").cloned().unwrap_or(Value::Null));
            }
            o
        })
        .collect();
    let out = json!({"videos": vs, "channels": chans});
    st.search.lock().unwrap().insert(key, (util::now(), out.clone()));
    out
}

fn similar_channels(cid: &str) -> Value {
    let st = state();
    let sim = yt::similar(cid);
    let me = verdict_of(cid).unwrap_or_else(|| json!({}));
    let mut score: HashMap<String, f64> = HashMap::new();
    let mut name: HashMap<String, String> = HashMap::new();
    let mut why: HashMap<String, String> = HashMap::new();
    if let Some(fs) = sim.get("featured").and_then(|v| v.as_array()) {
        for f in fs {
            let id = util::ks(f, "id").to_string();
            *score.entry(id.clone()).or_insert(0.0) += 6.0;
            name.insert(id.clone(), util::ks(f, "name").to_string());
            why.insert(id, "featured by the channel".to_string());
        }
    }
    if let Some(cw) = sim.get("cowatch").and_then(|v| v.as_array()) {
        for arr in cw {
            let c = arr.get(0).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let n = arr.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let cnt = arr.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let seeds = arr.get(3).and_then(|v| v.as_f64()).unwrap_or(0.0);
            if seeds < 2.0 && cnt < 2.0 {
                continue;
            }
            *score.entry(c.clone()).or_insert(0.0) += seeds * 2.0 + cnt * 0.5;
            name.entry(c.clone()).or_insert(n);
            why.entry(c.clone()).or_insert_with(|| format!("watched next to {} of its videos", seeds as i64));
        }
    }
    let meg = util::ks(&me, "g").to_string();
    if !meg.is_empty() {
        let mut same: Vec<(&String, &Value)> = st
            .channels
            .iter()
            .filter(|(k, c)| {
                k.as_str() != cid
                    && util::ks(c, "g") == meg
                    && util::ks(c, "s") == util::ks(&me, "s")
                    && c.get("verdict").and_then(|v| v.as_str()) == Some("passed")
            })
            .collect();
        same.sort_by(|a, b| util::kf(b.1, "score").partial_cmp(&util::kf(a.1, "score")).unwrap_or(std::cmp::Ordering::Equal));
        for (k, c) in same.into_iter().take(12) {
            *score.entry(k.clone()).or_insert(0.0) += 1.5;
            name.entry(k.clone()).or_insert_with(|| util::ks(c, "name").to_string());
            why.entry(k.clone()).or_insert_with(|| "same sub-genre in Eligo".to_string());
        }
        let keys: Vec<String> = score.keys().cloned().collect();
        for k in keys {
            let o = st.channels.get(&k).cloned().or_else(|| verdict_of(&k)).unwrap_or_else(|| json!({}));
            let og = util::ks(&o, "g").to_string();
            if !og.is_empty() && og != meg && why.get(&k).map(|w| w.as_str()) != Some("featured by the channel") {
                *score.get_mut(&k).unwrap() *= 0.35;
            } else if og == meg && why.get(&k).map(|w| w.as_str()) != Some("same sub-genre in Eligo") {
                *score.get_mut(&k).unwrap() *= 1.3;
            }
        }
    }
    let mut ids: Vec<String> = score.keys().cloned().collect();
    ids.sort_by(|a, b| score[b].partial_cmp(&score[a]).unwrap_or(std::cmp::Ordering::Equal));
    ids.retain(|k| k != cid);
    ids.truncate(36);
    let checks = autocheck(&ids);
    let mut out: Vec<Value> = vec![];
    for k in &ids {
        let v = checks.get(k);
        if v.and_then(|x| x.get("verdict")).and_then(|x| x.as_str()) == Some("rejected") {
            continue;
        }
        let chk = if v.map(|x| x.is_object()).unwrap_or(false) { v.cloned().unwrap() } else { Value::Null };
        let pending = matches!(v, Some(Value::String(s)) if s == "pending");
        out.push(json!({
            "id": k,
            "name": name.get(k).cloned(),
            "why": why.get(k).cloned(),
            "score": (score[k] * 10.0).round() / 10.0,
            "check": chk,
            "pending": pending,
            "in_catalog": st.channels.contains_key(k),
        }));
    }
    let meta_ids: Vec<String> = out
        .iter()
        .filter(|o| !st.channels.contains_key(util::ks(o, "id")))
        .take(30)
        .map(|o| util::ks(o, "id").to_string())
        .collect();
    let meta = yt::channels_meta(&meta_ids);
    for o in out.iter_mut() {
        let id = util::ks(o, "id").to_string();
        let m = meta.get(&id).cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = o.as_object_mut() {
            obj.insert("av".into(), m.get("av").cloned().unwrap_or(Value::Null));
            obj.insert("subs".into(), m.get("subs").cloned().unwrap_or(Value::Null));
            obj.insert("handle".into(), m.get("handle").cloned().unwrap_or(Value::Null));
            obj.insert("verified".into(), m.get("verified").cloned().unwrap_or(Value::Null));
            let mn = m.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
            if let Some(n) = mn {
                obj.insert("name".into(), json!(n));
            }
        }
    }
    out.truncate(30);
    json!({"channels": out, "seeds": sim.get("seeds").cloned().unwrap_or(json!(0))})
}

// ---------- home genre / feeds ----------
fn hg_key(o: &Value) -> String {
    format!(
        "{}|{}",
        util::ks(o, "id"),
        o.get("videos").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0)
    )
}

fn home_genre(o: &Value, compute: bool) -> Option<(String, String)> {
    let st = state();
    let key = hg_key(o);
    {
        let hg = st.hg.lock().unwrap();
        if let Some(v) = hg.get(&key) {
            return v.clone();
        }
    }
    if !compute {
        return None;
    }
    let mut res: Option<(String, String)> = None;
    if util::ks(o, "placed_by").starts_with("placed by words") {
        let titles: Vec<String> = o
            .get("videos")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(|v| util::ks(v, "t").to_string()).collect())
            .unwrap_or_default();
        let desc = util::ks(o, "desc");
        let (g, _s, _why) = genre_model::place(&titles, desc, None, None, None);
        if let Some(g) = &g {
            if g == util::ks(o, "g") && g != "essays" {
                let strict = g == "docs";
                let (g2, s2, _why) = genre_model::place(
                    &titles,
                    desc,
                    None,
                    Some(if strict { 0.15 } else { 0.12 }),
                    Some(if strict { 0.75 } else { 0.7 }),
                );
                if g2.as_deref() == Some(g.as_str()) {
                    res = Some((g.clone(), s2.unwrap_or_default()));
                }
            }
        }
    }
    st.hg.lock().unwrap().insert(key, res.clone());
    // persist lazily
    let snapshot: Map<String, Value> = {
        let hg = st.hg.lock().unwrap();
        hg.iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    match v {
                        Some((g, s)) => json!([g, s]),
                        None => Value::Null,
                    },
                )
            })
            .collect::<Map<String, Value>>()
    };
    let _ = std::fs::create_dir_all(util::cache_dir());
    let _ = std::fs::write(cache_file("home_genre.json"), serde_json::to_string(&Value::Object(snapshot)).unwrap_or_default());
    res
}

fn ago_iso(ago: &str) -> Value {
    static R: OnceLock<Regex> = OnceLock::new();
    let rx = R.get_or_init(|| Regex::new(r"(?i)(\d+)\s+(second|minute|hour|day|week|month|year)").unwrap());
    let c = match rx.captures(ago) {
        Some(c) => c,
        None => return Value::Null,
    };
    let n: f64 = c[1].parse().unwrap_or(0.0);
    let unit = c[2].to_lowercase();
    let mult = match unit.as_str() {
        "second" => 1.0,
        "minute" => 60.0,
        "hour" => 3600.0,
        "day" => 86400.0,
        "week" => 7.0 * 86400.0,
        "month" => 30.0 * 86400.0,
        "year" => 365.0 * 86400.0,
        _ => 1.0,
    };
    let t = util::now() - n * mult;
    let dt = chrono::DateTime::from_timestamp(t as i64, 0).unwrap_or_default();
    json!(dt.format("%Y-%m-%dT%H:%M:%S+00:00").to_string())
}

fn genre_feed(g: &str, s: &str) -> Value {
    let st = state();
    let sw = match genres::sub_words(g, s) {
        Some(x) => x,
        None => return json!({"videos": [], "error": "unknown genre"}),
    };
    let key = format!("{}|{}", g, s);
    let cached_hit = {
        let f = st.feed.lock().unwrap();
        f.get(&key).and_then(|(t, v)| if util::now() - t < 3600.0 { Some(v.clone()) } else { None })
    };
    let vids: Vec<Value> = match cached_hit {
        Some(v) => v,
        None => {
            let (name, words) = sw;
            let w0: Vec<&str> = words.iter().take(2).map(|x| x.as_str()).collect();
            let w2: Vec<&str> = words.iter().skip(2).take(3).map(|x| x.as_str()).collect();
            let q1 = name.clone();
            let q2 = format!("{} {}", name, w0.join(" "));
            let q3 = if w2.is_empty() { name.clone() } else { w2.join(" ") };
            let qs = [(q1, "", "month"), (q2, "", "year"), (q3, "", "month")];
            let mut found: Vec<Vec<Value>> = vec![];
            for (q, sort, date) in qs {
                let page = yt::search_page(&q, sort, date, "", None);
                found.push(page.get("videos").and_then(|v| v.as_array()).cloned().unwrap_or_default());
            }
            let mut seen: HashSet<String> = HashSet::new();
            let mut vids: Vec<Value> = vec![];
            for lst in found {
                for v in lst {
                    let id = util::ks(&v, "id").to_string();
                    if id.is_empty() || seen.contains(&id) || util::ki(&v, "dur") < build::LONG || util::ks(&v, "cid").is_empty() {
                        continue;
                    }
                    seen.insert(id);
                    let t = util::ks(&v, "t").to_string();
                    if !build::score_text(&t, None).iter().any(|((gg, _), _)| gg == g) {
                        continue;
                    }
                    vids.push(v);
                }
            }
            st.feed.lock().unwrap().insert(key.clone(), (util::now(), vids.clone()));
            vids
        }
    };
    let mut out: Vec<Value> = vec![];
    let mut unknown: Vec<String> = vec![];
    for v in vids {
        let cid = util::ks(&v, "cid").to_string();
        let t = util::ks(&v, "t").to_string();
        let state_s;
        if st.channels.contains_key(&cid) {
            let c = &st.channels[&cid];
            let chk = verdict_of(&cid);
            let ok = chk.as_ref().and_then(|c| c.get("verdict")).and_then(|v| v.as_str()) == Some("passed");
            if !ok || util::ks(c, "g") != g {
                continue;
            }
            state_s = "ok";
        } else {
            let c = st.checks.lock().unwrap().get(&cid).cloned();
            match c {
                None => {
                    unknown.push(cid.clone());
                    state_s = "checking";
                }
                Some(c) => {
                    let o = c.get("out").cloned().unwrap_or_else(|| json!({}));
                    if verdict_of(&cid).and_then(|v| v.get("verdict").and_then(|x| x.as_str()).map(|s| s.to_string())) != Some("passed".to_string()) {
                        continue;
                    }
                    let hg = home_genre(&o, false);
                    if hg.as_ref().map(|x| x.0.as_str()) != Some(g) {
                        continue;
                    }
                    state_s = "ok";
                }
            }
        }
        if build::quick_flag(&t, util::ks(&v, "ch")).is_some() {
            continue;
        }
        let s2 = build::place_video(&t, g, s);
        let mut o = v.clone();
        if let Some(obj) = o.as_object_mut() {
            obj.insert("pub".into(), ago_iso(util::ks(&v, "ago")));
            obj.insert("g".into(), json!(g));
            obj.insert("s".into(), json!(s2));
            obj.insert("state".into(), json!(state_s));
            let av = v.get("av").cloned().unwrap_or(Value::Null);
            obj.insert("av".into(), av);
        }
        out.push(o);
    }
    if !unknown.is_empty() {
        unknown.truncate(20);
        autocheck(&unknown);
    }
    json!({"videos": out})
}

fn discovered() -> Value {
    let st = state();
    let items: Vec<Value> = {
        let c = st.checks.lock().unwrap();
        c.iter()
            .filter(|(k, v)| !st.channels.contains_key(*k) && v.get("verdict").and_then(|x| x.as_str()) == Some("passed"))
            .map(|(_, v)| v.clone())
            .collect()
    };
    let mut out: Vec<Value> = vec![];
    for c in items {
        let o = c.get("out").cloned().unwrap_or_else(|| json!({}));
        let gs = match home_genre(&o, false) {
            Some(g) => g,
            None => continue,
        };
        let vids: Vec<Value> = o
            .get("videos")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter(|v| util::kf(v, "dur") >= build::LONG as f64).take(30).cloned().collect())
            .unwrap_or_default();
        out.push(json!({
            "id": o.get("id").cloned().unwrap_or(Value::Null),
            "name": o.get("name").cloned().unwrap_or(Value::Null),
            "g": gs.0,
            "s": gs.1,
            "score": o.get("score").cloned().unwrap_or(Value::Null),
            "at": c.get("at").cloned().unwrap_or(Value::Null),
            "videos": vids,
        }));
    }
    Value::Array(out)
}

// ---------- automatic channel checks ----------
struct Queue {
    q: Mutex<VecDeque<String>>,
    cv: Condvar,
}

fn queue() -> &'static Queue {
    static Q: OnceLock<Queue> = OnceLock::new();
    Q.get_or_init(|| Queue {
        q: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
    })
}

fn autocheck(ids: &[String]) -> Map<String, Value> {
    let st = state();
    let mut out = Map::new();
    let mut pending: Vec<String> = vec![];
    for cid in ids {
        if let Some(v) = verdict_of(cid) {
            out.insert(cid.clone(), v);
            continue;
        }
        let known = st
            .checks
            .lock()
            .unwrap()
            .get(cid)
            .and_then(|c| c.get("pending").and_then(|p| p.as_str()).map(|s| s.to_string()));
        if known.is_none() {
            pending.push(cid.clone());
        }
        out.insert(cid.clone(), json!(known.unwrap_or_else(|| "pending".to_string())));
    }
    if !pending.is_empty() {
        let qy = queue();
        let mut q = qy.q.lock().unwrap();
        for c in pending {
            if !q.contains(&c) && q.len() < 400 {
                q.push_back(c);
            }
        }
        qy.cv.notify_all();
    }
    out
}

fn check_worker() {
    let qy = queue();
    loop {
        let cid = {
            let mut q = qy.q.lock().unwrap();
            while q.is_empty() {
                q = qy.cv.wait(q).unwrap();
            }
            q.pop_front().unwrap()
        };
        let _ = check_id(&cid, false);
        std::thread::sleep(Duration::from_millis(600));
    }
}

fn prefetch_worker() {
    static TQ: OnceLock<Queue> = OnceLock::new();
    let qy = TQ.get_or_init(|| Queue {
        q: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
    });
    let _ = qy;
}

fn tprefetch(ids: &[String]) -> Value {
    let dir = util::cache_dir().join("transcripts");
    let have = std::fs::read_dir(&dir).map(|it| it.count()).unwrap_or(0);
    let mut queued = 0;
    for vid in ids {
        let p = dir.join(format!("{}.json", vid));
        if !p.exists() {
            queued += 1;
            continue;
        }
    }
    json!({"queued": queued, "waiting": queued, "have": have})
}

// ---------- live channel check ----------
fn nf(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M")
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3).replace(".0K", "K")
    } else {
        n.to_string()
    }
}

fn check_id(c_in: &str, fresh: bool) -> Result<Value, String> {
    let st = state();
    let c = c_in.trim();
    static UC2: OnceLock<Regex> = OnceLock::new();
    let uc = UC2.get_or_init(|| Regex::new(r"^UC[\w-]{22}$").unwrap());
    let cid: String;
    if uc.is_match(c) {
        cid = c.to_string();
    } else if c.starts_with('@') {
        let u = format!("https://www.youtube.com/{}", c);
        cid = build::resolve_cid(&u).ok_or_else(|| "channel not found".to_string())?;
    } else if c.contains("youtube.com/") || c.contains("youtu.be/") {
        if build::video_ids(c).is_some() {
            let u = format!(
                "https://www.youtube.com/oembed?format=json&url={}",
                percent_encoding::utf8_percent_encode(c, percent_encoding::NON_ALPHANUMERIC)
            );
            let auth = util::client()
                .get(&u)
                .header("User-Agent", build::UA)
                .timeout(Duration::from_secs(15))
                .send()
                .ok()
                .and_then(|r| r.bytes().ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.get("author_url").and_then(|x| x.as_str()).map(|s| s.to_string()))
                .ok_or_else(|| "channel not found".to_string())?;
            cid = build::resolve_cid(&auth).ok_or_else(|| "channel not found".to_string())?;
        } else {
            let raw_url = if c.starts_with("http") { c.to_string() } else { format!("https://{}", c) };
            let url = build::norm_url(&raw_url);
            cid = build::resolve_cid(&url).ok_or_else(|| "channel not found".to_string())?;
        }
    } else {
        let u = format!("https://www.youtube.com/@{}", c.replace(' ', ""));
        cid = build::resolve_cid(&u).ok_or_else(|| "channel not found".to_string())?;
    }
    if !fresh {
        let ck = st.checks.lock().unwrap();
        if let Some(e) = ck.get(&cid) {
            let at = e.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
            if util::now() - at < 6.0 * 3600.0 {
                if let Some(o) = e.get("out") {
                    return Ok(o.clone());
                }
            }
        }
    }
    let ch = yt::channel(&cid);
    if !ch.is_object() || ch.get("id").is_none() {
        return Err("channel not found".to_string());
    }
    let mut c2 = ch.clone();
    c2["seed"] = json!({"name": "", "url": format!("https://www.youtube.com/channel/{}", cid), "cats": [], "srcs": ["you"], "note": ""});
    let rss_entries = build::fetch_rss(&cid);
    c2["rss"] = rss_entries.get("entries").cloned().unwrap_or_else(|| json!([]));
    let vids: Vec<Value> = ch.get("videos").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let longv: Vec<String> = vids
        .iter()
        .filter(|v| util::kf(v, "dur") >= build::LONG as f64)
        .take(3)
        .map(|v| util::ks(v, "id").to_string())
        .collect();
    c2["sample"] = json!(longv);
    let ryd: Vec<Value> = util::par_map(longv.clone(), |v| build::fetch_ryd(&v));
    let dea: Vec<Value> = util::par_map(longv.clone(), |v| build::fetch_dearrow(&v));
    let lab: Vec<Value> = util::par_map(longv.clone(), |v| build::fetch_ailabel(&v));
    c2["ryd"] = json!(ryd);
    c2["dearrow"] = json!(dea);
    c2["ailabel"] = json!(lab);
    let cms: Vec<Value> = util::par_map(longv.iter().take(2).cloned().collect::<Vec<_>>(), |v| build::fetch_comments(&v))
        .into_iter()
        .filter(|x| x.is_object() && !x.get("error").map(util::truthy).unwrap_or(false))
        .collect();
    if cms.is_empty() {
        c2["comments"] = Value::Null;
    } else {
        let mut merged = cms[0].clone();
        let mut all: Vec<Value> = vec![];
        for cm in &cms {
            if let Some(a) = cm.get("comments").and_then(|v| v.as_array()) {
                all.extend(a.iter().cloned());
            }
        }
        merged["comments"] = json!(all);
        c2["comments"] = merged;
    }
    let cats: Vec<String> = c2
        .get("comments")
        .and_then(|c| c.get("categories"))
        .and_then(|c| c.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let (g, s, placed) = build::place_channel(&c2, &[], &cats);
    let titles: Vec<String> = vids.iter().map(|v| util::ks(v, "t").to_string()).collect();
    let sure = placed.starts_with("placed by words") && build::placement_sure(&titles, util::ks(&ch, "desc"), &g);
    let placed_final = if sure { placed } else { "genre unclear".to_string() };
    c2["g"] = json!(g);
    c2["hn"] = Value::Null;
    let (mut verdict, mut rules, score) = build::judge(&mut c2, st.gmed.get(&g).copied());
    let long_n = vids.iter().filter(|v| util::kf(v, "dur") >= build::LONG as f64).count();
    let nv = vids.len();
    let subs = ch.get("subs").and_then(|v| v.as_i64());
    let rules_mut = |rules: &mut Map<String, Value>, key: &str, st: &str, text: String| {
        rules.insert(key.to_string(), json!({"status": st, "text": text}));
    };
    let ev = format!(
        "{}{} recent uploads read, {} of them {}+ min",
        subs.map(|n| format!("{} subscribers · ", nf(n))).unwrap_or_default(),
        nv,
        long_n,
        build::LONG / 60
    );
    rules_mut(&mut rules, "evidence", "info", ev);
    let gname = if genres::has_genre(&g) { genres::genre_name(&g) } else { g.clone() };
    if sure {
        rules_mut(&mut rules, "genre", "ok", format!("{}: several titles point there", gname));
    } else {
        rules_mut(&mut rules, "genre", "info", "not clear: too few titles point to one genre".into());
    }
    let rss_n = c2.get("rss").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    let n_all = nv.max(rss_n) as i64;
    if verdict == "passed" && (n_all < 5 || (n_all < 10 && subs.map(|s| s < 1000).unwrap_or(false))) {
        verdict = "thin".to_string();
        let ev2 = format!(
            "too little to judge yet: {} uploads{}",
            n_all,
            subs.map(|n| format!(", {} subscribers", nf(n))).unwrap_or_default()
        );
        rules_mut(&mut rules, "evidence", "warn", ev2);
    }
    let rss_map: HashMap<String, Value> = c2
        .get("rss")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|e| (util::ks(e, "id").to_string(), e.clone())).collect())
        .unwrap_or_default();
    let out_vids: Vec<Value> = vids
        .iter()
        .filter(|v| util::kf(v, "dur") >= build::KEEP as f64)
        .map(|v| {
            let id = util::ks(v, "id").to_string();
            let r = rss_map.get(&id);
            let t = util::ks(v, "t").to_string();
            let views = r.and_then(|x| x.get("views")).filter(|x| !x.is_null()).cloned().unwrap_or_else(|| v.get("views").cloned().unwrap_or(Value::Null));
            let likes = r.and_then(|x| x.get("likes")).cloned().unwrap_or(Value::Null);
            let pubv = r.and_then(|x| x.get("pub")).and_then(|x| x.as_str()).unwrap_or("");
            let pubb = if pubv.len() >= 10 { &pubv[..10] } else { pubv };
            json!({
                "id": id,
                "t": t,
                "dur": v.get("dur").cloned().unwrap_or(Value::Null),
                "views": views,
                "likes": likes,
                "pub": if pubb.is_empty() { Value::Null } else { json!(pubb) },
                "s": build::place_video(&t, &g, &s),
            })
        })
        .collect();
    let mut out = json!({
        "id": cid,
        "name": ch.get("name").cloned().unwrap_or(Value::Null),
        "handle": ch.get("handle").cloned().unwrap_or(Value::Null),
        "desc": ch.get("desc").cloned().unwrap_or(Value::Null),
        "g": g,
        "s": s,
        "g_sure": sure,
        "placed_by": placed_final,
        "verdict": verdict,
        "score": score,
        "in_catalog": st.channels.contains_key(&cid),
        "rules": Value::Object(rules.clone()),
        "videos": out_vids,
    });
    if let Some((hit, _p, msg)) = slopmodel::judge(&out, None) {
        out["rules"]["trained"] = json!({"status": if hit { "warn" } else { "ok" }, "text": msg});
        let rmap = out["rules"].as_object().cloned().unwrap_or_default();
        let (rr, sc) = build::verdict(&rmap, Some(&g), None, None);
        out["rules"] = Value::Object(rr);
        if verdict != "thin" || sc["verdict"] == "rejected" {
            verdict = sc["verdict"].as_str().unwrap_or("passed").to_string();
            out["verdict"] = json!(verdict);
        }
        out["doubt"] = sc["doubt"].clone();
    }
    let entry = json!({
        "at": util::now(),
        "out": out,
        "verdict": verdict,
        "score": score,
        "g": g,
        "s": s,
        "rules": out.get("rules").cloned().unwrap_or(Value::Null),
    });
    st.checks.lock().unwrap().insert(cid, entry);
    save_checks();
    Ok(out)
}

// ---------- downloads ----------
fn download(vid: &str, h: i64) -> Value {
    let st = state();
    let p = match play(vid, false) {
        Ok(p) => p,
        Err(e) => return json!({"error": e}),
    };
    let qs: Vec<Value> = p.get("qualities").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let pick = qs
        .iter()
        .find(|q| util::ki(q, "h") <= h && h > 0)
        .or_else(|| qs.last())
        .cloned();
    let title = p.get("title").and_then(|v| v.as_str()).unwrap_or(vid).to_string();
    let hgt = pick.as_ref().and_then(|q| q.get("h")).and_then(|x| x.as_i64());
    let entry = json!({"id": vid, "title": title, "h": hgt, "pct": 0, "state": "downloading", "file": null});
    st.downloads.lock().unwrap().insert(vid.to_string(), entry.clone());
    if let Some(url) = pick.and_then(|q| q.get("url").and_then(|u| u.as_str()).map(|s| s.to_string())) {
        let vid2 = vid.to_string();
        let title2 = title.clone();
        let h2 = hgt.unwrap_or(0);
        std::thread::spawn(move || {
            let st = state();
            let dir = dirs_home().join("Downloads").join("eligo");
            let _ = std::fs::create_dir_all(&dir);
            let base: String = title2.chars().take(120).collect::<String>().replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], " ");
            let file = dir.join(format!("{} [{}].mp4", base, vid2));
            let res: Result<u64, String> = (|| {
                let r = util::client()
                    .get(&url)
                    .header("User-Agent", build::UA)
                    .timeout(Duration::from_secs(3600))
                    .send()
                    .map_err(|e| e.to_string())?;
                let total = r.content_length().unwrap_or(0) as f64;
                let mut f = std::fs::File::create(&file).map_err(|e| e.to_string())?;
                let mut rd = r;
                let mut buf = [0u8; 65536];
                let mut done = 0u64;
                loop {
                    let n = rd.read(&mut buf).map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    use std::io::Write;
                    f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    done += n as u64;
                    if total > 0.0 {
                        let pct = (100.0 * done as f64 / total).round() as i64;
                        if let Some(d) = st.downloads.lock().unwrap().get_mut(&vid2) {
                            d["pct"] = json!(pct);
                        }
                    }
                }
                Ok(done)
            })();
            let mut d = st.downloads.lock().unwrap();
            if let Some(e) = d.get_mut(&vid2) {
                match res {
                    Ok(_) => {
                        e["state"] = json!("done");
                        e["pct"] = json!(100);
                        e["file"] = json!(file.to_string_lossy());
                    }
                    Err(err) => {
                        e["state"] = json!("failed");
                        e["error"] = json!(err.chars().rev().take(200).collect::<String>().chars().rev().collect::<String>());
                    }
                }
            }
            let _ = h2;
        });
    }
    entry
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var("HOME").map(std::path::PathBuf::from).unwrap_or_else(|_| std::path::PathBuf::from("."))
}

// ---------- HTTP plumbing ----------
fn hdr(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

fn respond_bytes(req: Request, code: u16, body: Vec<u8>, ctype: &str, extra: Vec<(&str, String)>) {
    let mut r = Response::from_data(body).with_status_code(StatusCode(code));
    r.add_header(hdr("Content-Type", ctype));
    r.add_header(hdr("Access-Control-Allow-Origin", "*"));
    for (k, v) in extra {
        r.add_header(hdr(k, &v));
    }
    let _ = req.respond(r);
}

fn respond_json(req: Request, code: u16, v: &Value) {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec());
    respond_bytes(req, code, body, "application/json; charset=utf-8", vec![]);
}

fn qs_map(q: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
        m.entry(k.to_string()).or_insert_with(|| v.to_string());
    }
    m
}

fn clean_err(e: &str) -> String {
    let msg = e.split("ERROR:").last().unwrap_or(e).trim();
    let s = Regex::new(r"(?s)\s*Use --cookies.*").map(|r| r.replace(msg, "").to_string()).unwrap_or_else(|_| msg.to_string());
    s.chars().take(300).collect()
}

fn mime(p: &str) -> &'static str {
    match p.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "vtt" => "text/vtt; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn media_client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .expect("media client")
    })
}

struct PieceReader {
    url: String,
    pos: u64,
    last: u64,
    size: u64,
    cur: Option<reqwest::blocking::Response>,
    opened: bool,
}

impl Read for PieceReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(r) = self.cur.as_mut() {
                let n = r.read(out)?;
                if n > 0 {
                    self.pos += n as u64;
                    return Ok(n);
                }
                self.cur = None;
                self.opened = false;
            }
            if self.opened || self.pos > self.last {
                return Ok(0);
            }
            let end = (self.pos + self.size - 1).min(self.last);
            let r = media_client()
                .get(&self.url)
                .header("User-Agent", build::UA)
                .header("Range", format!("bytes={}-{}", self.pos, end))
                .timeout(Duration::from_secs(60))
                .send()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
            if !r.status().is_success() {
                return Ok(0);
            }
            self.size = (self.size * 2).min(8 * 1024 * 1024);
            self.opened = true;
            self.cur = Some(r);
        }
    }
}

fn proxy(req: Request, url: &str) {
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(|s| s.to_string())).unwrap_or_default();
    if !host.ends_with(".googlevideo.com") {
        return respond_json(req, 400, &json!({"error": "only YouTube media can be proxied"}));
    }
    let range_h = req.headers().iter().find(|h| h.field.equiv("Range")).map(|h| h.value.as_str().to_string());
    static RANGE: OnceLock<Regex> = OnceLock::new();
    let re = RANGE.get_or_init(|| Regex::new(r"bytes=(\d+)-(\d*)").unwrap());
    let (start, end, has_range) = match range_h.as_deref().and_then(|h| re.captures(h)) {
        Some(c) => (c[1].parse::<u64>().unwrap_or(0), c.get(2).filter(|m| !m.as_str().is_empty()).and_then(|m| m.as_str().parse::<u64>().ok()), true),
        None => (0, None, false),
    };
    let first = 512 * 1024u64;
    let first_end = match end {
        None => start + first - 1,
        Some(e) => e.min(start + first - 1),
    };
    let up = match media_client()
        .get(url)
        .header("User-Agent", build::UA)
        .header("Range", format!("bytes={}-{}", start, first_end))
        .timeout(Duration::from_secs(20))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            return respond_json(req, 502, &json!({"error": clean_err(&e.to_string())}));
        }
    };
    let status = up.status().as_u16();
    if !up.status().is_success() {
        return respond_json(req, if status == 416 { 416 } else { status }, &json!({"error": format!("YouTube said {}", status)}));
    }
    let ctype = up
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let cr = up
        .headers()
        .get("Content-Range")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let total: Option<u64> = cr.rsplit('/').next().and_then(|x| x.parse::<u64>().ok());
    let last = match total {
        Some(t) => match end {
            None => t.saturating_sub(1),
            Some(e) => e.min(t.saturating_sub(1)),
        },
        None => match end {
            None => u64::MAX - 1,
            Some(e) => e,
        },
    };
    let len: Option<usize> = total.map(|_| (last - start + 1) as usize);
    let code = if has_range { 206 } else { 200 };
    let reader = PieceReader {
        url: url.to_string(),
        pos: start,
        last,
        size: 2 * 1024 * 1024,
        cur: Some(up),
        opened: true,
    };
    let mut resp = Response::new(StatusCode(code), vec![], Box::new(reader), len, None);
    resp.add_header(hdr("Content-Type", &ctype));
    resp.add_header(hdr("Accept-Ranges", "bytes"));
    if let Some(t) = total {
        if has_range {
            resp.add_header(hdr("Content-Range", &format!("bytes {}-{}/{}", start, last, t)));
        }
        resp.add_header(hdr("Content-Length", &(last - start + 1).to_string()));
    }
    resp.add_header(hdr("Access-Control-Allow-Origin", "*"));
    resp.add_header(hdr("Cache-Control", "private, max-age=3600"));
    let _ = req.respond(resp);
}

fn hls(req: Request, url_in: &str) {
    let u = match url::Url::parse(url_in) {
        Ok(u) => u,
        Err(_) => return respond_json(req, 400, &json!({"error": "only YouTube playlists"})),
    };
    let host = u.host_str().unwrap_or("").to_string();
    if !host.ends_with(".googlevideo.com") {
        return respond_json(req, 400, &json!({"error": "only YouTube playlists"}));
    }
    let body = match util::client()
        .get(url_in)
        .header("User-Agent", build::UA)
        .timeout(Duration::from_secs(15))
        .send()
        .and_then(|r| r.text())
    {
        Ok(t) => t,
        Err(e) => return respond_json(req, 502, &json!({"error": clean_err(&e.to_string())})),
    };
    static URI: OnceLock<Regex> = OnceLock::new();
    let uri_re = URI.get_or_init(|| Regex::new(r#"URI="([^"]+)""#).unwrap());
    let wrap = |s: &str| -> String {
        let full = u.join(s).map(|x| x.to_string()).unwrap_or_else(|_| s.to_string());
        format!("/api/media?u={}", percent_encoding::utf8_percent_encode(&full, percent_encoding::NON_ALPHANUMERIC))
    };
    let mut lines: Vec<String> = vec![];
    for ln in body.lines() {
        let mut ln = ln.to_string();
        if !ln.is_empty() && !ln.starts_with('#') {
            ln = wrap(ln.trim());
        } else if ln.contains("URI=\"") {
            ln = uri_re
                .replace_all(&ln, |c: &regex::Captures| format!("URI=\"{}\"", wrap(&c[1].to_string())))
                .to_string();
        }
        lines.push(ln);
    }
    respond_bytes(req, 200, lines.join("\n").into_bytes(), "application/vnd.apple.mpegurl", vec![]);
}

fn sparql(req: Request, q: &str) {
    if q.is_empty() || q.chars().count() > 20000 {
        return respond_json(req, 400, &json!({"error": "no query"}));
    }
    let u = format!(
        "https://query.wikidata.org/sparql?format=json&query={}",
        percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)
    );
    match util::client()
        .get(&u)
        .header("User-Agent", "eligo/1.0 (https://github.com/zensMI/eligo)")
        .header("Accept", "application/sparql-results+json")
        .timeout(Duration::from_secs(60))
        .send()
    {
        Ok(r) => {
            let st = r.status().as_u16();
            if st == 200 {
                match r.bytes().ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                    Some(v) => respond_json(req, 200, &v),
                    None => respond_json(req, 502, &json!({"error": "bad json"})),
                }
            } else if st == 429 || st == 503 {
                respond_json(req, st, &json!({"error": format!("Wikidata said {}", st)}))
            } else {
                respond_json(req, 502, &json!({"error": format!("Wikidata said {}", st)}))
            }
        }
        Err(e) => respond_json(req, 502, &json!({"error": e.to_string()})),
    }
}

fn labels_post(mut req: Request, remote: &str) -> bool {
    if remote != "127.0.0.1" && remote != "::1" {
        respond_json(req, 404, &json!({"error": "not found"}));
        return true;
    }
    let mut body = Vec::new();
    let _ = req.as_reader().take(2_000_000).read_to_end(&mut body);
    let yours: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let m = e.to_string();
            respond_json(req, 400, &json!({"error": m.chars().take(200).collect::<String>()}));
            return true;
        }
    };
    let cat_dir = util::app_dir().parent().map(|p| p.join("catalog")).unwrap_or_else(|| std::path::PathBuf::from("catalog"));
    let f = cat_dir.join("labels").join("labels.json");
    let rows: Vec<Value> = match std::fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()) {
        Some(r) => r,
        None => {
            respond_json(req, 400, &json!({"error": "no labels file"}));
            return true;
        }
    };
    let mut out_rows: Vec<Value> = vec![];
    for r in rows {
        let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let cur = r.get("yours").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let v = yours
            .get(&id)
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| cur.clone());
        let mut r2 = r.clone();
        r2["yours"] = json!(if ["S", "G", "U", ""].contains(&v.as_str()) { v.as_str() } else { cur.as_str() });
        out_rows.push(r2);
    }
    let reviewed = out_rows
        .iter()
        .filter(|r| !r.get("yours").and_then(|v| v.as_str()).unwrap_or("").is_empty())
        .count();
    let tmp = f.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::to_string(&out_rows).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &f);
    }
    respond_json(req, 200, &json!({"ok": true, "reviewed": reviewed}));
    true
}

fn api_get(req: Request, path: &str, qs: &HashMap<String, String>, remote: &str) {
    let st = state();
    let q = |k: &str| -> String { qs.get(k).cloned().unwrap_or_default() };
    if path == "/api/health" {
        let body = json!({"ok": true, "yt_dlp": null, "channels": st.channels.len(), "engine": "eligo-rust"});
        return respond_json(req, 200, &body);
    }
    static RE_PLAY: OnceLock<Regex> = OnceLock::new();
    let re_play = RE_PLAY.get_or_init(|| Regex::new(r"^/api/(play|comments|download|vmeta)/([\w-]{11})$").unwrap());
    if let Some(c) = re_play.captures(path) {
        let kind = &c[1];
        let vid = c[2].to_string();
        match kind {
            "play" => {
                let fresh = !q("fresh").is_empty() && q("fresh") != "0";
                return match play(&vid, fresh) {
                    Ok(v) => respond_json(req, 200, &v),
                    Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
                };
            }
            "comments" => {
                let tok = qs.get("c").cloned();
                let r = yt::comments(&vid, if tok.as_deref() == Some("") { None } else { tok.as_deref() });
                if r.get("off").and_then(|v| v.as_bool()) == Some(true) {
                    // fall back to the cached shape from build
                    let fb = build::fetch_comments(&vid);
                    let mut o = Map::new();
                    o.insert("count".into(), Value::Null);
                    o.insert("list".into(), fb.get("comments").cloned().unwrap_or(json!([])));
                    return respond_json(req, 200, &Value::Object(o));
                }
                return respond_json(req, 200, &r);
            }
            "download" => {
                let h: i64 = qs.get("h").and_then(|x| x.parse().ok()).unwrap_or(1080);
                let v = download(&vid, h);
                return respond_json(req, 200, &v);
            }
            "vmeta" => {
                let p = st.play.lock().unwrap().get(&vid).map(|x| x.1.clone());
                let out = match p {
                    Some(v) => {
                        let mut o = Map::new();
                        for k in ["likes", "heatmap", "comments", "upload_date", "categories", "chapters", "hls"] {
                            o.insert(k.into(), v.get(k).cloned().unwrap_or(Value::Null));
                        }
                        Value::Object(o)
                    }
                    None => json!({}),
                };
                return respond_json(req, 200, &out);
            }
            _ => {}
        }
    }
    static RE_CUES: OnceLock<Regex> = OnceLock::new();
    let re_cues = RE_CUES.get_or_init(|| Regex::new(r"^/api/cues/([\w-]{11})/([\w.-]+)$").unwrap());
    if let Some(c) = re_cues.captures(path) {
        return match cues(&c[1], &c[2]) {
            Ok(v) => {
                keep_transcript(&c[1], &c[2], &v);
                respond_json(req, 200, &json!(v))
            }
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    static RE_TR: OnceLock<Regex> = OnceLock::new();
    let re_tr = RE_TR.get_or_init(|| Regex::new(r"^/api/transcript/([\w-]{11})$").unwrap());
    if let Some(c) = re_tr.captures(path) {
        return respond_json(req, 200, &transcript(&c[1]));
    }
    static RE_SUB: OnceLock<Regex> = OnceLock::new();
    let re_sub = RE_SUB.get_or_init(|| Regex::new(r"^/api/subs/([\w-]{11})/([\w.-]+)$").unwrap());
    if let Some(c) = re_sub.captures(path) {
        return match subs_bytes(&c[1], &c[2]) {
            Ok(b) => respond_bytes(req, 200, b, "text/vtt; charset=utf-8", vec![]),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    if path == "/api/tsearch" {
        let ids: Vec<String> = q("ids").split(',').filter(|x| x.len() == 11).take(600).map(|s| s.to_string()).collect();
        return respond_json(req, 200, &tsearch(&q("q"), &ids));
    }
    if path == "/api/tprefetch" {
        let ids: Vec<String> = q("ids").split(',').filter(|x| x.len() == 11).take(200).map(|s| s.to_string()).collect();
        return respond_json(req, 200, &tprefetch(&ids));
    }
    if path == "/api/hls" {
        return hls(req, &q("u"));
    }
    if path == "/api/media" || path == "/api/stream" {
        return proxy(req, &q("u"));
    }
    if path == "/api/signedin" {
        return respond_json(req, 200, &json!({"signedIn": crate::auth::signed_in(), "can": crate::auth::has_app()}));
    }
    if path == "/api/signin" {
        return respond_json(req, 200, &crate::auth::start_signin());
    }
    if path == "/api/signout" {
        crate::auth::signout();
        return respond_json(req, 200, &json!({"ok": true}));
    }
    if path.starts_with("/api/m/") {
        return match crate::music::route(path, qs) {
            Ok(v) => respond_json(req, 200, &v),
            Err(e) => {
                let code = if e.contains("unknown") { 404 } else if e.contains("Sign in") { 400 } else { 502 };
                respond_json(req, code, &json!({"error": clean_err(&e)}))
            }
        };
    }
    if path == "/api/downloads" {
        let list: Vec<Value> = st.downloads.lock().unwrap().values().cloned().collect();
        return respond_json(req, 200, &json!(list));
    }
    if path == "/api/search" {
        if q("q").trim().is_empty() {
            return respond_json(req, 400, &json!({"error": "empty search"}));
        }
        return respond_json(req, 200, &search(&q("q")));
    }
    static RE_CH: OnceLock<Regex> = OnceLock::new();
    let re_ch = RE_CH.get_or_init(|| Regex::new(r"^/api/channel/(UC[\w-]{22})$").unwrap());
    if let Some(c) = re_ch.captures(path) {
        let cid = c[1].to_string();
        if !q("q").is_empty() {
            return respond_json(req, 200, &yt::channel_search(&cid, &q("q")));
        }
        if !q("c").is_empty() {
            return respond_json(req, 200, &yt::channel_more(&cid, &q("c")));
        }
        let mut out = yt::channel(&cid);
        if out.is_object() {
            out["check"] = verdict_of(&cid).unwrap_or(Value::Null);
        }
        return respond_json(req, 200, &out);
    }
    if path == "/api/chmeta" {
        let ids: Vec<String> = q("ids").split(',').filter(|i| Regex::new(r"^UC[\w-]{22}$").map(|r| r.is_match(i)).unwrap_or(false)).map(|s| s.to_string()).collect();
        return respond_json(req, 200, &yt::channels_meta(&ids));
    }
    if path == "/api/csearch" {
        let found = yt::channel_results(&q("q"));
        let out: Vec<Value> = found
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        let name = util::ks(c, "name").to_string();
                        let handle = util::ks(c, "handle").to_string();
                        let mut flag = build::quick_flag("", &name);
                        if flag.is_none() {
                            flag = handle_flag(&handle, &name);
                        }
                        let mut o = c.clone();
                        if let Some(obj) = o.as_object_mut() {
                            obj.insert("check".into(), verdict_of(util::ks(c, "id")).unwrap_or(Value::Null));
                            obj.insert("flag".into(), json!(flag));
                        }
                        o
                    })
                    .collect()
            })
            .unwrap_or_default();
        return respond_json(req, 200, &json!(out));
    }
    if path == "/api/suggest" {
        let v = if q("q").trim().is_empty() { json!([]) } else { yt::suggest(&q("q")) };
        return respond_json(req, 200, &v);
    }
    if path == "/api/feed" {
        let ids: Vec<String> = q("ids").split(',').filter(|i| Regex::new(r"^UC[\w-]{22}$").map(|r| r.is_match(i)).unwrap_or(false)).map(|s| s.to_string()).collect();
        return respond_json(req, 200, &json!(yt::feed_safe(&ids)));
    }
    if path == "/api/playlist" {
        return match yt::playlist(&q("u")) {
            Ok(v) => respond_json(req, 200, &v),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    if path == "/api/vsearch" {
        if q("q").trim().is_empty() {
            return respond_json(req, 400, &json!({"error": "empty search"}));
        }
        let tok = qs.get("c").cloned();
        let out = yt::search_page(&q("q"), &q("sort"), &q("date"), &q("len"), if tok.as_deref() == Some("") { None } else { tok.as_deref() });
        let vs: Vec<Value> = out
            .get("videos")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .map(|v| {
                        let t = util::ks(v, "t").to_string();
                        let ch = util::ks(v, "ch").to_string();
                        let cid = util::ks(v, "cid").to_string();
                        let handle = util::ks(v, "handle").to_string();
                        let chk = verdict_of(&cid);
                        let mut flag = build::quick_flag(&t, &ch);
                        if flag.is_none() {
                            flag = handle_flag(&handle, &ch);
                        }
                        let (g, s) = match &chk {
                            Some(c) => {
                                let cg = util::ks(c, "g").to_string();
                                let cs = util::ks(c, "s").to_string();
                                let s2 = build::place_video(&t, &cg, &cs);
                                (Some(cg), Some(s2))
                            }
                            None => guess_place(&t),
                        };
                        let mut o = v.clone();
                        if let Some(obj) = o.as_object_mut() {
                            obj.insert("check".into(), chk.unwrap_or(Value::Null));
                            obj.insert("flag".into(), json!(flag));
                            obj.insert("bait".into(), json!((build::title_bait(&t) * 100.0).round() / 100.0));
                            obj.insert("g".into(), json!(g));
                            obj.insert("s".into(), json!(s));
                        }
                        o
                    })
                    .collect()
            })
            .unwrap_or_default();
        return respond_json(req, 200, &json!({"videos": vs, "next": out.get("next").cloned().unwrap_or(Value::Null)}));
    }
    static RE_SIM: OnceLock<Regex> = OnceLock::new();
    let re_sim = RE_SIM.get_or_init(|| Regex::new(r"^/api/similar/(UC[\w-]{22})$").unwrap());
    if let Some(c) = re_sim.captures(path) {
        return respond_json(req, 200, &similar_channels(&c[1]));
    }
    static RE_REL: OnceLock<Regex> = OnceLock::new();
    let re_rel = RE_REL.get_or_init(|| Regex::new(r"^/api/related/([\w-]{11})$").unwrap());
    if let Some(c) = re_rel.captures(path) {
        let items: Vec<Value> = yt::related(&c[1])
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| util::kf(r, "dur") >= build::LONG as f64)
            .collect();
        let mut seen: HashSet<String> = HashSet::new();
        let cids: Vec<String> = items
            .iter()
            .filter_map(|r| {
                let cid = util::ks(r, "cid").to_string();
                if !cid.is_empty() && seen.insert(cid.clone()) {
                    Some(cid)
                } else {
                    None
                }
            })
            .collect();
        let checks = autocheck(&cids);
        let out: Vec<Value> = items
            .into_iter()
            .map(|r| {
                let cid = util::ks(&r, "cid").to_string();
                let chk = checks.get(&cid).filter(|c| c.is_object()).cloned();
                let t = util::ks(&r, "t").to_string();
                let flag = build::quick_flag(&t, util::ks(&r, "ch"));
                let (g, s) = match &chk {
                    Some(c) => {
                        let cg = util::ks(c, "g").to_string();
                        let cs = util::ks(c, "s").to_string();
                        let s2 = build::place_video(&t, &cg, &cs);
                        (Some(cg), Some(s2))
                    }
                    None => guess_place(&t),
                };
                let mut o = r.clone();
                if let Some(obj) = o.as_object_mut() {
                    obj.insert("check".into(), chk.unwrap_or(Value::Null));
                    obj.insert("flag".into(), json!(flag));
                    obj.insert("g".into(), json!(g));
                    obj.insert("s".into(), json!(s));
                }
                o
            })
            .collect();
        return respond_json(req, 200, &json!(out));
    }
    static RE_TOP: OnceLock<Regex> = OnceLock::new();
    let re_top = RE_TOP.get_or_init(|| Regex::new(r"^/api/topics/([\w-]{11})$").unwrap());
    if let Some(c) = re_top.captures(path) {
        let vid = c[1].to_string();
        let v = topics::get(
            &vid,
            |v: &str| play(v, false).unwrap_or_else(|_| json!({})),
            |v: &str| transcript(v),
        );
        return respond_json(req, 200, &v);
    }
    if path == "/api/sparql" {
        return sparql(req, &q("q"));
    }
    if path == "/api/wiki/search" {
        let lang = if q("lang").is_empty() { "en".to_string() } else { q("lang") };
        return match wiki::search(&q("q"), &lang, 8) {
            Ok(v) => respond_json(req, 200, &json!(v)),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    if path == "/api/wiki/page" {
        let lang = if q("lang").is_empty() { "en".to_string() } else { q("lang") };
        return match wiki::article(&q("t"), &lang) {
            Ok(v) => respond_json(req, 200, &v),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    if path == "/api/wiki/summary" {
        let lang = if q("lang").is_empty() { "en".to_string() } else { q("lang") };
        return match wiki::summary(&q("t"), &lang) {
            Ok(v) => respond_json(req, 200, &v),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    if path == "/api/genrefeed" {
        return respond_json(req, 200, &genre_feed(&q("g"), &q("s")));
    }
    if path == "/api/discovered" {
        return respond_json(req, 200, &discovered());
    }
    if path == "/api/autocheck" {
        let ids: Vec<String> = q("ids")
            .split(',')
            .filter(|x| Regex::new(r"^UC[\w-]{22}$").map(|r| r.is_match(x)).unwrap_or(false))
            .take(60)
            .map(|s| s.to_string())
            .collect();
        let m = autocheck(&ids);
        return respond_json(req, 200, &Value::Object(m));
    }
    if path == "/api/ailabel" {
        let ids: Vec<String> = q("ids").split(',').filter(|x| x.len() == 11).take(40).map(|s| s.to_string()).collect();
        let vals: Vec<Value> = util::par_map(ids.clone(), |v| build::fetch_ailabel(&v));
        let mut m = Map::new();
        for (id, v) in ids.into_iter().zip(vals.into_iter()) {
            m.insert(id, v);
        }
        return respond_json(req, 200, &Value::Object(m));
    }
    if path == "/api/check" {
        let fresh = q("fresh") == "1";
        return match check_id(&q("c"), fresh) {
            Ok(v) => respond_json(req, 200, &v),
            Err(e) => respond_json(req, 502, &json!({"error": clean_err(&e)})),
        };
    }
    let _ = remote;
    if path.starts_with("/api/") {
        return respond_json(req, 404, &json!({"error": "unknown endpoint"}));
    }
    serve_static(req, path);
}

fn serve_static(req: Request, path: &str) {
    let app = util::app_dir();
    let rel = if path == "/" { "index.html" } else { path.trim_start_matches('/') };
    // no path traversal
    if rel.split('/').any(|p| p == "..") || rel.contains('\\') {
        return respond_json(req, 404, &json!({"error": "not found"}));
    }
    // creator log and label pages come from the catalog folder
    let cat_dir = app.parent().map(|p| p.join("catalog")).unwrap_or_else(|| std::path::PathBuf::from("catalog"));
    if path == "/creator-log" || path == "/creator-log/" || Regex::new(r"^/creator-log/thumbs/[\w-]+\.jpg$").map(|r| r.is_match(path)).unwrap_or(false) {
        let f = if path.trim_end_matches('/') == "/creator-log" {
            cat_dir.join("grow").join("log.html")
        } else {
            cat_dir.join("grow").join("thumbs").join(path.rsplit('/').next().unwrap_or(""))
        };
        if !f.exists() {
            return respond_bytes(req, 404, b"No creator log yet: the daily job has not run.".to_vec(), "text/plain; charset=utf-8", vec![]);
        }
        let mut body = std::fs::read(&f).unwrap_or_default();
        if f.extension().and_then(|e| e.to_str()) == Some("html") {
            body = String::from_utf8_lossy(&body).replace("src='thumbs/", "src='/creator-log/thumbs/").into_bytes();
        }
        return respond_bytes(req, 200, body, if f.extension().and_then(|e| e.to_str()) == Some("html") { "text/html; charset=utf-8" } else { "image/jpeg" }, vec![]);
    }
    if path == "/slop-labels" || path == "/slop-labels/" || path == "/slop-labels/labels.json" {
        let f = cat_dir.join("labels").join(if path.ends_with(".json") { "labels.json" } else { "index.html" });
        if !f.exists() {
            return respond_bytes(req, 404, b"No labels yet: run catalog/labels/prelabel.py".to_vec(), "text/plain; charset=utf-8", vec![]);
        }
        let body = std::fs::read(&f).unwrap_or_default();
        return respond_bytes(req, 200, body, mime(rel), vec![]);
    }
    let f = app.join(rel);
    if !f.exists() || f.is_dir() {
        // files under /catalog/ (fixtures the app loads)
        let alt = cat_dir.join(rel.trim_start_matches("catalog/"));
        if alt.exists() && !alt.is_dir() {
            let body = std::fs::read(&alt).unwrap_or_default();
            return respond_bytes(req, 200, body, mime(rel), vec![]);
        }
        let key = if rel.is_empty() { "index.html".to_string() } else { rel.trim_start_matches('/').to_string() };
        if let Some(src) = ASSETS.get() {
            if let Some(body) = src(key) {
                return respond_bytes(req, 200, body, mime(&rel), vec![]);
            }
        }
        return respond_bytes(req, 404, b"not found".to_vec(), "text/plain; charset=utf-8", vec![]);
    }
    let body = std::fs::read(&f).unwrap_or_default();
    let mut extra: Vec<(&str, String)> = vec![];
    if !rel.ends_with(".html") {
        extra.push(("Cache-Control", "no-cache".to_string()));
    }
    respond_bytes(req, 200, body, mime(rel), extra);
}

fn handle(mut req: Request) {
    let url_s = req.url().to_string();
    let (path, query) = match url_s.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (url_s.clone(), String::new()),
    };
    let qs = qs_map(&query);
    let remote = req.remote_addr().map(|a| a.ip().to_string()).unwrap_or_default();
    if req.method() == &tiny_http::Method::Post {
        if path == "/slop-labels/save" {
            labels_post(req, &remote);
        } else {
            respond_json(req, 404, &json!({"error": "not found"}));
        }
        return;
    }
    let t0 = std::time::Instant::now();
    api_get(req, &path, &qs, &remote);
    let dt = t0.elapsed().as_secs_f64();
    if dt > 0.4 && path.starts_with("/api/") {
        eprintln!("SLOW {:.0} ms {}", dt * 1000.0, path);
    }
}

/// Start the API server on `port` and the media server on `port + 1`.
pub fn start(port: u16, lan: bool) -> Result<(), String> {
    load_files();
    let host = if lan { "0.0.0.0" } else { "127.0.0.1" };
    let srv = Server::http(format!("{}:{}", host, port)).map_err(|e| e.to_string())?;
    let msrv = Server::http(format!("{}:{}", host, port + 1)).map_err(|e| e.to_string())?;
    std::thread::spawn(check_worker);
    std::thread::spawn(move || {
        for req in msrv.incoming_requests() {
            std::thread::spawn(move || handle(req));
        }
    });
    std::thread::spawn(move || {
        for req in srv.incoming_requests() {
            std::thread::spawn(move || handle(req));
        }
    });
    eprintln!("eligo server on http://localhost:{} ({} catalog channels)", port, state().channels.len());
    Ok(())
}

pub fn prefetch_unused() {
    let _ = (prefetch_worker, dirs_home());
}
