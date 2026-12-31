//! Eligo Music: YouTube Music catalogue, radio, audiobooks and lyrics.
//! Ported from Genretube android/gt-music.js (2026-12-31).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::{client, k, now, path as jp, txt, UA};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn cache() -> &'static Mutex<HashMap<String, (f64, Value)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached<F: FnOnce() -> Result<Value, String>>(key: &str, ttl: f64, f: F) -> Result<Value, String> {
    {
        let c = cache().lock().unwrap();
        if let Some((t, v)) = c.get(key) {
            if now() - t < ttl {
                return Ok(v.clone());
            }
        }
    }
    let out = f()?;
    let mut c = cache().lock().unwrap();
    c.insert(key.to_string(), (now(), out.clone()));
    if c.len() > 900 {
        let mut ks: Vec<(f64, String)> = c.iter().map(|(k, v)| (v.0, k.clone())).collect();
        ks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, k) in ks.into_iter().take(100) {
            c.remove(&k);
        }
    }
    Ok(out)
}

fn music_gl() -> &'static str {
    static GL: OnceLock<String> = OnceLock::new();
    GL.get_or_init(|| {
        if let Ok(v) = std::env::var("ELIGO_MUSIC_GL") {
            if v.len() == 2 && v.chars().all(|c| c.is_ascii_alphabetic()) {
                return v.to_uppercase();
            }
        }
        "US".to_string()
    })
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn ytm(ep: &str, body: Value, gl: Option<&str>) -> Result<Value, String> {
    let mut full = if body.is_object() { body } else { json!({}) };
    let g = gl.unwrap_or(music_gl());
    full["context"] = json!({"client": {"clientName": "WEB_REMIX", "clientVersion": "1.20251201.01.00", "hl": "en", "gl": g}});
    let url = format!("https://music.youtube.com/youtubei/v1/{}?prettyPrint=false", ep);
    let send = |b: &Value| {
        client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header("User-Agent", UA)
            .header("Origin", "https://music.youtube.com")
            .header("Referer", "https://music.youtube.com/")
            .timeout(Duration::from_secs(20))
            .body(serde_json::to_vec(b).unwrap_or_default())
            .send()
    };
    let mut r = send(&full).map_err(|e| e.to_string())?;
    let mut st = r.status().as_u16();
    if st == 400 && full["context"]["client"]["gl"] != "US" {
        full["context"]["client"]["gl"] = json!("US");
        if let Ok(r2) = send(&full) {
            if r2.status().as_u16() < 400 {
                r = r2;
                st = r.status().as_u16();
            }
        }
    }
    if (st == 403 || st == 429) && full.get("continuation").is_none() {
        if let Some(p) = page_for(ep, &full) {
            return Ok(p);
        }
    }
    let text = r.text().map_err(|e| e.to_string())?;
    if st >= 400 {
        return Err(format!("YouTube Music said {}", st));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn unjs(s: &str) -> String {
    let re_u = re(r"\\(x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|[\s\S])");
    re_u.replace_all(s, |c: &regex::Captures| {
        let x = &c[1];
        if x.len() > 1 {
            char::from_u32(u32::from_str_radix(&x[1..], 16).unwrap_or(0)).map(|c| c.to_string()).unwrap_or_default()
        } else if x == "n" {
            "\n".to_string()
        } else {
            x.to_string()
        }
    })
    .into_owned()
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn page_for(ep: &str, body: &Value) -> Option<Value> {
    let u = if ep == "search" {
        let q = body.get("query").and_then(|x| x.as_str()).unwrap_or("");
        if q.is_empty() { return None; }
        format!("https://music.youtube.com/search?q={}", enc(q))
    } else if ep == "browse" && body.get("params").is_none() {
        let b = body.get("browseId").and_then(|x| x.as_str()).unwrap_or("");
        if b.is_empty() { return None; }
        if let Some(rest) = b.strip_prefix("VL") {
            format!("https://music.youtube.com/playlist?list={}", enc(rest))
        } else {
            format!("https://music.youtube.com/browse/{}", enc(b))
        }
    } else {
        return None;
    };
    let text = client().get(&u).header("User-Agent", UA).header("Accept-Language", "en").timeout(Duration::from_secs(15)).send().ok()?.text().ok()?;
    let rx = re(r"initialData\.push\(\{path: '\\/(\w+)', params: JSON\.parse\('(?:[^'\\]|\\.)*'\), data: '((?:[^'\\]|\\.)*)'\}\)");
    let want = if ep == "search" { "search" } else { "browse" };
    for c in rx.captures_iter(&text) {
        if &c[1] == want {
            return serde_json::from_str(&unjs(&c[2])).ok();
        }
    }
    None
}

fn ar(v: &Value) -> &[Value] {
    v.as_array().map(|x| x.as_slice()).unwrap_or(&[])
}

fn fk<'a>(o: &'a Value, key: &str) -> Option<&'a Value> {
    match o {
        Value::Object(m) => {
            if let Some(v) = m.get(key) {
                return Some(v);
            }
            for v in m.values() {
                if let Some(f) = fk(v, key) {
                    return Some(f);
                }
            }
            None
        }
        Value::Array(a) => {
            for v in a {
                if let Some(f) = fk(v, key) {
                    return Some(f);
                }
            }
            None
        }
        _ => None,
    }
}

fn all_keys<'a>(o: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match o {
        Value::Object(m) => {
            for (k, v) in m {
                if k == key {
                    out.push(v);
                } else {
                    all_keys(v, key, out);
                }
            }
        }
        Value::Array(a) => {
            for v in a {
                all_keys(v, key, out);
            }
        }
        _ => {}
    }
}

fn big(u: &str) -> String {
    if u.is_empty() {
        return String::new();
    }
    static R1: OnceLock<Regex> = OnceLock::new();
    static R2: OnceLock<Regex> = OnceLock::new();
    let r1 = R1.get_or_init(|| re(r"=w\d+-h\d+[^&?#]*$"));
    let r2 = R2.get_or_init(|| re(r"=s\d+[^&?#]*$"));
    let a = r1.replace(u, "=w544-h544-l90-rj").into_owned();
    r2.replace(&a, "=s544").into_owned()
}

fn thumb(o: &Value) -> String {
    match fk(o, "thumbnails") {
        Some(Value::Array(a)) if !a.is_empty() => big(a.last().and_then(|t| t.get("url")).and_then(|u| u.as_str()).unwrap_or("")),
        _ => String::new(),
    }
}

fn secs(s: &str) -> i64 {
    if s.is_empty() || !re(r"^\d+(:\d+)+$").is_match(s.trim()) {
        return 0;
    }
    s.trim().split(':').fold(0i64, |a, x| a * 60 + x.parse::<i64>().unwrap_or(0))
}

fn ptype(nav: &Value) -> String {
    jp(nav, &["browseEndpoint", "browseEndpointContextSupportedConfigs", "browseEndpointContextMusicConfig", "pageType"])
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn kind_of(pt: &str) -> &'static str {
    match pt {
        "MUSIC_PAGE_TYPE_ALBUM" => "album",
        "MUSIC_PAGE_TYPE_ARTIST" => "artist",
        "MUSIC_PAGE_TYPE_PLAYLIST" => "playlist",
        "MUSIC_PAGE_TYPE_USER_CHANNEL" => "profile",
        "MUSIC_PAGE_TYPE_AUDIOBOOK" => "book",
        "MUSIC_PAGE_TYPE_PODCAST_SHOW_DETAIL_PAGE" => "podcast",
        _ => "page",
    }
}

fn mvt(t: &str) -> &'static str {
    match t {
        "MUSIC_VIDEO_TYPE_ATV" => "song",
        "MUSIC_VIDEO_TYPE_OMV" => "video",
        "MUSIC_VIDEO_TYPE_UGC" => "ugc",
        "MUSIC_VIDEO_TYPE_OFFICIAL_SOURCE_MUSIC" => "video",
        "MUSIC_VIDEO_TYPE_PODCAST_EPISODE" => "episode",
        _ => "song",
    }
}

fn meta(runs: &Value, o: &mut Map<String, Value>) {
    if !o.get("a").map(|v| v.is_array()).unwrap_or(false) {
        o.insert("a".into(), json!([]));
    }
    for r in ar(runs) {
        let t = r.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
        if t.is_empty() || matches!(t, "•" | "," | "&" | "·") {
            continue;
        }
        let bid = jp(r, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string();
        let uc = re(r"^UC[\w-]{22}$").is_match(&bid);
        if uc {
            if let Some(a) = o.get_mut("a").and_then(|v| v.as_array_mut()) {
                a.push(json!({"n": t, "id": bid}));
            }
        } else if bid.starts_with("MPREb_") {
            o.insert("al".into(), json!({"n": t, "id": bid}));
        } else if re(r"^\d+(:\d+)+$").is_match(t) {
            o.insert("d".into(), json!(secs(t)));
        } else if re(r"^(19|20)\d\d$").is_match(t) {
            o.insert("y".into(), json!(t.parse::<i64>().unwrap_or(0)));
        } else if re(r" (plays|views|monthly audience|subscribers|listeners)$").is_match(t) {
            o.insert("plays".into(), json!(t));
        } else if matches!(t, "Song" | "Video" | "Album" | "Single" | "EP" | "Artist" | "Playlist" | "Episode" | "Podcast" | "Profile" | "Station" | "Audiobook") {
            o.insert("type".into(), json!(t));
        } else if re(r" songs?$| minutes?|hours?").is_match(t) {
            o.insert("count".into(), json!(t));
        } else if o.get("a").and_then(|v| v.as_array()).map_or(true, |a| a.is_empty()) && !o.contains_key("al") && bid.is_empty() {
            if let Some(a) = o.get_mut("a").and_then(|v| v.as_array_mut()) {
                a.push(json!({"n": t, "id": ""}));
            }
        }
    }
}

fn from_list(v: &Value) -> Value {
    let cols: Vec<&Value> = ar(k(v, "flexColumns"))
        .iter()
        .map(|c| jp(c, &["musicResponsiveListItemFlexColumnRenderer", "text"]))
        .collect();
    let nav = k(v, "navigationEndpoint");
    let mut o = Map::new();
    o.insert("t".into(), json!(txt(cols.first().copied().unwrap_or(&Value::Null))));
    o.insert("th".into(), json!(thumb(v)));
    let id = jp(v, &["playlistItemData", "videoId"]).as_str().unwrap_or("").to_string();
    let id = if id.is_empty() {
        cols.first()
            .and_then(|c| jp(c, &["runs"]).as_array())
            .and_then(|r| r.first())
            .and_then(|r| jp(r, &["navigationEndpoint", "watchEndpoint", "videoId"]).as_str())
            .unwrap_or("")
            .to_string()
    } else {
        id
    };
    o.insert("id".into(), json!(id));
    if let Some(sv) = jp(v, &["playlistItemData", "playlistSetVideoId"]).as_str() {
        if !sv.is_empty() {
            o.insert("sv".into(), json!(sv));
        }
    }
    let bid = jp(nav, &["browseEndpoint", "browseId"]).as_str().unwrap_or("");
    if !bid.is_empty() {
        o.insert("bid".into(), json!(bid));
        o.insert("kind".into(), json!(kind_of(&ptype(nav))));
    }
    if !id.is_empty() {
        let m = fk(v, "musicVideoType").and_then(|x| x.as_str()).unwrap_or("");
        o.insert("kind".into(), json!(mvt(m)));
    }
    for c in cols.iter().skip(1) {
        meta(k(c, "runs"), &mut o);
    }
    for f in ar(k(v, "fixedColumns")) {
        let t = txt(jp(f, &["musicResponsiveListItemFixedColumnRenderer", "text"]));
        if re(r"^\d+(:\d+)+$").is_match(&t) {
            o.insert("d".into(), json!(secs(&t)));
        }
    }
    let ty = o.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if ty == "EP" || ty == "Single" {
        o.insert("kind".into(), json!("album"));
    }
    Value::Object(o)
}

fn from_two(v: &Value) -> Value {
    let nav = k(v, "navigationEndpoint");
    let mut o = Map::new();
    o.insert("t".into(), json!(txt(k(v, "title"))));
    o.insert("th".into(), json!(thumb(k(v, "thumbnailRenderer"))));
    let w = nav.get("watchEndpoint").cloned().or_else(|| jp(v, &["title", "runs"]).as_array().and_then(|r| r.first()).map(|r| jp(r, &["navigationEndpoint", "watchEndpoint"]).clone())).unwrap_or(Value::Null);
    let wid = w.get("videoId").and_then(|x| x.as_str()).unwrap_or("");
    if !wid.is_empty() {
        o.insert("id".into(), json!(wid));
        let mv = jp(&w, &["watchEndpointMusicSupportedConfigs", "watchEndpointMusicConfig", "musicVideoType"]).as_str().unwrap_or("");
        o.insert("kind".into(), json!(mvt(mv)));
        if let Some(pl) = w.get("playlistId").and_then(|x| x.as_str()) {
            if !pl.is_empty() {
                o.insert("list".into(), json!(pl));
            }
        }
    } else if let Some(wp) = nav.get("watchPlaylistEndpoint") {
        if let Some(pl) = wp.get("playlistId").and_then(|x| x.as_str()) {
            o.insert("list".into(), json!(pl));
            o.insert("kind".into(), json!("mix"));
        }
    }
    let bid = jp(nav, &["browseEndpoint", "browseId"]).as_str().unwrap_or("");
    if !bid.is_empty() {
        o.insert("bid".into(), json!(bid));
        o.insert("kind".into(), json!(kind_of(&ptype(nav))));
    }
    meta(jp(v, &["subtitle", "runs"]), &mut o);
    if k(v, "aspectRatio").as_str().map(|s| s.contains("RECTANGLE_16_9")).unwrap_or(false) {
        o.insert("wide".into(), json!(true));
    }
    Value::Object(o)
}

fn from_panel(v: &Value) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), v.get("videoId").cloned().unwrap_or(json!("")));
    o.insert("t".into(), json!(txt(k(v, "title"))));
    o.insert("th".into(), json!(thumb(v)));
    o.insert("d".into(), json!(secs(&txt(k(v, "lengthText")))));
    let mv = jp(v, &["navigationEndpoint", "watchEndpoint", "watchEndpointMusicSupportedConfigs", "watchEndpointMusicConfig", "musicVideoType"]).as_str().unwrap_or("");
    o.insert("kind".into(), json!(mvt(mv)));
    meta(jp(v, &["longBylineText", "runs"]), &mut o);
    Value::Object(o)
}

fn dur_s(s: &str) -> i64 {
    let mut n = 0i64;
    for (p, m) in [((r"(\d+)\s*hr").to_string(), 3600), (r"(\d+)\s*min".to_string(), 60), (r"(\d+)\s*sec".to_string(), 1)] {
        if let Some(c) = re(&p).captures(s) {
            n += c[1].parse::<i64>().unwrap_or(0) * m;
        }
    }
    n
}

fn from_multi(v: &Value) -> Option<Value> {
    let w = jp(v, &["onTap", "watchEndpoint"]).clone();
    let w = if w.get("videoId").is_some() { w } else { fk(k(v, "overlay"), "watchEndpoint").cloned().unwrap_or(Value::Null) };
    let id = w.get("videoId").and_then(|x| x.as_str())?;
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("t".into(), json!(txt(k(v, "title"))));
    o.insert("th".into(), json!(thumb(v)));
    o.insert("kind".into(), json!("episode"));
    let st = jp(v, &["secondTitle", "runs"]).as_array().and_then(|r| r.first()).cloned().unwrap_or(Value::Null);
    let sid = jp(&st, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string();
    if let Some(t) = st.get("text").and_then(|x| x.as_str()) {
        o.insert("sh".into(), json!({"n": t, "id": sid}));
        o.insert("a".into(), json!([{"n": t, "id": ""}]));
    }
    for r in ar(jp(v, &["subtitle", "runs"])) {
        let t = r.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
        if t.is_empty() || matches!(t, "•" | "," | "&" | "·") {
            continue;
        }
        if re(r" views?$").is_match(t) {
            o.insert("plays".into(), json!(t));
        } else {
            o.insert("ago".into(), json!(t));
        }
    }
    o.insert("d".into(), json!(dur_s(&txt(jp(v, &["playbackProgress", "musicPlaybackProgressRenderer", "durationText"])))));
    let raw = txt(k(v, "description"));
    let bad = re(r"(?i)https?://|www\.|@\w|\b(sponsor|promo|coupon|use code|discount|subscribe|follow (us|me)|download|checkout|check out|link in|affiliate|timestamps?|disclaimer)\b");
    let wordy = re(r"\p{L}{3}");
    let ds: Vec<&str> = raw
        .lines()
        .filter(|l| !bad.is_match(l) && wordy.is_match(l))
        .collect();
    let ds = re(r"[-=_*~]{3,}").replace_all(&ds.join(" "), " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if !ds.is_empty() {
        o.insert("desc".into(), json!(ds.chars().take(400).collect::<String>()));
    }
    Some(Value::Object(o))
}

fn ep_list(v: &Value) -> Option<Value> {
    let w = fk(k(v, "overlay"), "watchEndpoint")?;
    let id = w.get("videoId").and_then(|x| x.as_str())?;
    let cols: Vec<&Value> = ar(k(v, "flexColumns"))
        .iter()
        .map(|c| jp(c, &["musicResponsiveListItemFlexColumnRenderer", "text"]))
        .collect();
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("t".into(), json!(txt(cols.first().copied().unwrap_or(&Value::Null))));
    o.insert("th".into(), json!(thumb(v)));
    o.insert("kind".into(), json!("episode"));
    o.insert("a".into(), json!([]));
    for r in ar(jp(cols.get(1).copied().unwrap_or(&Value::Null), &["runs"])) {
        let t = r.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
        if t.is_empty() || matches!(t, "•" | "," | "&" | "·") {
            continue;
        }
        let b = jp(r, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("");
        if b.starts_with("MPSP") {
            o.insert("sh".into(), json!({"n": t, "id": b}));
            o.insert("a".into(), json!([{"n": t, "id": ""}]));
        } else if !o.contains_key("ago") {
            o.insert("ago".into(), json!(t));
        }
    }
    Some(Value::Object(o))
}

fn wrapped(w: &Value) -> Value {
    let mut o = from_panel(jp(w, &["primaryRenderer", "playlistPanelVideoRenderer"]));
    if let Some(c) = jp(w, &["counterpart"]).as_array().and_then(|a| a.first()).and_then(|x| x.get("counterpartRenderer")).and_then(|x| x.get("playlistPanelVideoRenderer")) {
        if let Some(vv) = c.get("videoId").and_then(|x| x.as_str()) {
            if let Some(obj) = o.as_object_mut() {
                obj.insert("vv".into(), json!(vv));
            }
        }
    }
    o
}

fn items(v: &Value) -> Vec<Value> {
    let mut out = vec![];
    for it in ar(v) {
        let x = if let Some(r) = it.get("musicResponsiveListItemRenderer") {
            if fk(k(r, "overlay"), "musicVideoType").and_then(|x| x.as_str()) == Some("MUSIC_VIDEO_TYPE_PODCAST_EPISODE") {
                ep_list(r)
            } else {
                Some(from_list(r))
            }
        } else if let Some(r) = it.get("musicMultiRowListItemRenderer") {
            from_multi(r)
        } else if let Some(r) = it.get("musicTwoRowItemRenderer") {
            Some(from_two(r))
        } else if let Some(r) = it.get("playlistPanelVideoRenderer") {
            Some(from_panel(r))
        } else if let Some(r) = it.get("playlistPanelVideoWrapperRenderer") {
            Some(wrapped(r))
        } else {
            None
        };
        if let Some(x) = x {
            if x.get("t").and_then(|t| t.as_str()).map(|s| !s.is_empty()).unwrap_or(false) {
                out.push(x);
            }
        }
    }
    out
}

// ---------- clean-music rules ----------
fn fold(s: &str) -> String {
    s.to_lowercase()
}

fn why(x: &Value) -> Option<&'static str> {
    if k(x, "kind").as_str().unwrap_or("song") != "ugc" {
        return None;
    }
    let t = fold(&format!(
        "{} {}",
        k(x, "t").as_str().unwrap_or(""),
        ar(k(x, "a")).iter().map(|a| k(a, "n").as_str().unwrap_or("")).collect::<Vec<_>>().join(" ")
    ));
    static RULES: OnceLock<Vec<(&'static str, Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        vec![
            ("slow", re(r"\b(slowed|reverb|sped[\s-]?up|speed[\s-]?up|nightcore|daycore|pitched|reverbed)\b"), "Slowed or sped-up re-upload"),
            ("eightd", re(r"\b(8d|16d|use headphones|bass[\s-]?boost(ed)?)\b"), "8D or bass-boosted re-upload"),
            ("aicov", re(r"\bai\b[^|]*\b(cover|version|voice|song)\b|\b(cover|version)\b[^|]*\bai\b"), "AI voice cover"),
            ("juke", re(r"\b(jukebox|non[\s-]?stop|mashup|back to back|lo-?fi mix|playlist|\d+\s*(hours?|hrs?)|top \d+|best of)\b"), "Compilation from a channel that does not own the songs"),
            ("covers", re(r"\b(cover|covered by|unplugged cover|acoustic cover)\b"), "Cover by another singer"),
        ]
    });
    for (key, rx, msg) in rules {
        let on = if *key == "covers" { false } else { true };
        if on && rx.is_match(&t) {
            return Some(msg);
        }
    }
    None
}

fn clean(list: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let mut keep = vec![];
    let mut gone = vec![];
    for x in list {
        if let Some(w) = why(&x) {
            let mut o = x.clone();
            if let Some(m) = o.as_object_mut() {
                m.insert("why".into(), json!(w));
            }
            gone.push(o);
        } else {
            keep.push(x);
        }
    }
    (keep, gone)
}

// ---------- pages ----------
fn shelves_of(sections: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut out = vec![];
    let mut gone_all = vec![];
    for s in ar(sections) {
        let r = s.get("musicCarouselShelfRenderer").or_else(|| s.get("musicShelfRenderer")).or_else(|| s.get("musicImmersiveCarouselShelfRenderer"));
        let r = match r {
            Some(r) => r,
            None => continue,
        };
        let h = jp(r, &["header", "musicCarouselShelfBasicHeaderRenderer"]);
        let h = if h.is_null() { jp(r, &["header", "musicImmersiveCarouselShelfBasicHeaderRenderer"]) } else { h };
        let title = {
            let t = txt(k(h, "title"));
            if t.is_empty() { txt(k(r, "title")) } else { t }
        };
        let more = [
            jp(h, &["moreContentButton", "buttonRenderer", "navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string(),
            jp(r, &["bottomEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string(),
            jp(h, &["title", "runs"]).as_array().and_then(|a| a.first()).map(|x| jp(x, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string()).unwrap_or_default(),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
        let (keep, gone) = clean(items(k(r, "contents")));
        gone_all.extend(gone);
        if !keep.is_empty() {
            out.push(json!({"title": title, "sub": txt(k(h, "strapline")), "more": more, "items": keep}));
        }
    }
    (out, gone_all)
}

fn home(cont: &str) -> Result<Value, String> {
    let d = if !cont.is_empty() {
        ytm("browse", json!({"continuation": cont}), None)?
    } else {
        ytm("browse", json!({"browseId": "FEmusic_home"}), None)?
    };
    let sl = if !cont.is_empty() {
        jp(&d, &["continuationContents", "sectionListContinuation"]).clone()
    } else {
        jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer"]).clone()).unwrap_or(Value::Null)
    };
    let moods: Vec<Value> = if cont.is_empty() {
        ar(jp(&sl, &["header", "chipCloudRenderer", "chips"]))
            .iter()
            .map(|c| {
                let cc = k(c, "chipCloudChipRenderer");
                json!({"n": txt(k(cc, "text")), "p": jp(cc, &["navigationEndpoint", "browseEndpoint", "params"]).as_str().unwrap_or("")})
            })
            .filter(|m| !k(m, "n").as_str().unwrap_or("").is_empty() && !k(m, "p").as_str().unwrap_or("").is_empty())
            .collect()
    } else {
        vec![]
    };
    let (shelves, gone) = shelves_of(k(&sl, "contents"));
    let next = fk(k(&sl, "continuations"), "continuation").and_then(|x| x.as_str()).unwrap_or("");
    Ok(json!({"shelves": shelves, "gone": gone.len(), "moods": moods, "next": next}))
}

fn mood(params: &str) -> Result<Value, String> {
    let d = ytm("browse", json!({"browseId": "FEmusic_home", "params": params}), None)?;
    let sl = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer"]).clone()).unwrap_or(Value::Null);
    let (shelves, gone) = shelves_of(k(&sl, "contents"));
    Ok(json!({"shelves": shelves, "gone": gone.len()}))
}

fn categories() -> Result<Value, String> {
    let d = ytm("browse", json!({"browseId": "FEmusic_moods_and_genres"}), None)?;
    let secs = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer", "contents"]).clone()).unwrap_or(json!([]));
    let mut out = vec![];
    for s in ar(&secs) {
        let r = k(s, "gridRenderer");
        let its: Vec<Value> = ar(k(r, "items"))
            .iter()
            .filter_map(|i| {
                let b = k(i, "musicNavigationButtonRenderer");
                let n = txt(k(b, "buttonText"));
                if n.is_empty() {
                    return None;
                }
                Some(json!({
                    "n": n,
                    "c": jp(b, &["solid", "leftStripeColor"]).clone(),
                    "bid": jp(b, &["clickCommand", "browseEndpoint", "browseId"]).as_str().unwrap_or(""),
                    "p": jp(b, &["clickCommand", "browseEndpoint", "params"]).as_str().unwrap_or("")
                }))
            })
            .collect();
        if !its.is_empty() {
            out.push(json!({"title": txt(jp(r, &["header", "gridHeaderRenderer", "title"])), "items": its}));
        }
    }
    Ok(json!(out))
}

fn category(bid: &str, params: &str) -> Result<Value, String> {
    let d = ytm("browse", json!({"browseId": bid, "params": params}), None)?;
    let sl = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer"]).clone()).unwrap_or(Value::Null);
    let mut out = vec![];
    for s in ar(k(&sl, "contents")) {
        let r = match s.get("musicCarouselShelfRenderer").or_else(|| s.get("gridRenderer")).or_else(|| s.get("musicShelfRenderer")) {
            Some(r) => r,
            None => continue,
        };
        let t1 = txt(jp(r, &["header", "musicCarouselShelfBasicHeaderRenderer", "title"]));
        let t2 = txt(jp(r, &["header", "gridHeaderRenderer", "title"]));
        let title = if !t1.is_empty() { t1 } else if !t2.is_empty() { t2 } else { txt(k(r, "title")) };
        let src = if r.get("contents").is_some() { k(r, "contents") } else { k(r, "items") };
        let (keep, _) = clean(items(src));
        if !keep.is_empty() {
            out.push(json!({"title": title, "items": keep}));
        }
    }
    Ok(json!({"title": txt(jp(&d, &["header", "musicHeaderRenderer", "title"])), "shelves": out}))
}

fn filter_params(f: &str) -> Option<&'static str> {
    Some(match f {
        "songs" => "EgWKAQIIAWoSEAUQCRAOEAMQChAEEBUQEBAR",
        "videos" => "EgWKAQIQAWoSEAUQCRAOEAMQChAEEBUQEBAR",
        "albums" => "EgWKAQIYAWoSEAUQCRAOEAMQChAEEBUQEBAR",
        "artists" => "EgWKAQIgAWoSEAUQCRAOEAMQChAEEBUQEBAR",
        "playlists" => "EgeKAQQoADgBahIQBRAJEA4QAxAKEAQQFRAQEBE=",
        "cplaylists" => "EgeKAQQoAEABahIQBRAJEA4QAxAKEAQQFRAQEBE=",
        _ => return None,
    })
}

fn search(q: &str, f: &str, cont: &str) -> Result<Value, String> {
    let body = if !cont.is_empty() {
        json!({"continuation": cont})
    } else {
        let mut b = json!({"query": q});
        if let Some(p) = filter_params(f) {
            b["params"] = json!(p);
        }
        b
    };
    let d = ytm("search", body, None)?;
    let sl = if !cont.is_empty() {
        jp(&d, &["continuationContents", "musicShelfContinuation"]).clone()
    } else {
        jp(&d, &["contents", "tabbedSearchResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer"]).clone()).unwrap_or(Value::Null)
    };
    let mut top = if cont.is_empty() { Some(Value::Null) } else { None };
    let mut list: Vec<Value> = vec![];
    if !cont.is_empty() {
        list.extend(items(k(&sl, "contents")));
    }
    for s in if cont.is_empty() { ar(k(&sl, "contents")) } else { &[] } {
        if let Some(c) = s.get("musicCardShelfRenderer") {
            let nav = jp(c, &["title", "runs"]).as_array().and_then(|a| a.first()).map(|x| k(x, "navigationEndpoint").clone()).unwrap_or(Value::Null);
            let mut t = Map::new();
            t.insert("t".into(), json!(txt(k(c, "title"))));
            t.insert("th".into(), json!(thumb(c)));
            let bid = jp(&nav, &["browseEndpoint", "browseId"]).as_str().unwrap_or("");
            if !bid.is_empty() {
                t.insert("bid".into(), json!(bid));
                t.insert("kind".into(), json!(kind_of(&ptype(&nav))));
            }
            let w = nav.get("watchEndpoint").cloned().or_else(|| fk(k(c, "buttons"), "watchEndpoint").cloned()).unwrap_or(Value::Null);
            let wk = t.get("kind").and_then(|x| x.as_str()).unwrap_or("");
            if w.get("videoId").and_then(|x| x.as_str()).map(|s| !s.is_empty()).unwrap_or(false) && !matches!(wk, "artist" | "album" | "playlist") {
                t.insert("id".into(), w.get("videoId").cloned().unwrap_or(Value::Null));
                t.insert("kind".into(), json!(mvt(fk(c, "musicVideoType").and_then(|x| x.as_str()).unwrap_or(""))));
                t.remove("bid");
            }
            meta(jp(c, &["subtitle", "runs"]), &mut t);
            let tk = t.get("kind").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let tt = t.get("t").cloned().unwrap_or(Value::Null);
            let tbid = t.get("bid").cloned().unwrap_or(Value::Null);
            for mut x in items(k(c, "contents")) {
                let no_a = x.get("a").and_then(|a| a.as_array()).map_or(true, |a| a.is_empty());
                let kd = x.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                if tk == "artist" && no_a && matches!(kd, "song" | "video") {
                    x["a"] = json!([{"n": txt(&tt), "id": tbid.as_str().unwrap_or("")}]);
                }
                list.push(x);
            }
            top = Some(Value::Object(t));
        }
        if let Some(r) = s.get("musicShelfRenderer").or_else(|| s.get("itemSectionRenderer")) {
            list.extend(items(k(r, "contents")));
        }
    }
    let (keep, mut gone) = clean(list);
    let mut topv = top.unwrap_or(Value::Null);
    if !topv.is_null() {
        if let Some(w) = why(&topv) {
            let mut o = topv.clone();
            if let Some(m) = o.as_object_mut() {
                m.insert("why".into(), json!(w));
            }
            gone.insert(0, o);
            topv = Value::Null;
        }
    }
    let by = |kind: &str, k_alt: &str| -> Vec<Value> {
        keep.iter().filter(|x| {
            let kd = x.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            kd == kind || (kind == k_alt && !k_alt.is_empty() && kd == k_alt)
        }).cloned().collect()
    };
    let next = fk(k(&sl, "continuations"), "continuation").and_then(|x| x.as_str()).unwrap_or("");
    Ok(json!({
        "top": topv,
        "songs": by("song", ""),
        "videos": keep.iter().filter(|x| matches!(x.get("kind").and_then(|v| v.as_str()), Some("video") | Some("ugc"))).cloned().collect::<Vec<_>>(),
        "albums": by("album", ""),
        "artists": by("artist", ""),
        "playlists": by("playlist", ""),
        "gone": gone,
        "next": next
    }))
}

fn pl_search(q: &str, cont: &str) -> Result<Value, String> {
    let (ta, tb) = if cont.is_empty() { ("", "") } else { let p: Vec<&str> = cont.splitn(2, ' ').collect(); (p.first().copied().unwrap_or(""), p.get(1).copied().unwrap_or("")) };
    let a = if cont.is_empty() || !ta.is_empty() { search(q, "playlists", ta).ok() } else { None };
    let b = if cont.is_empty() || !tb.is_empty() { search(q, "cplaylists", tb).ok() } else { None };
    let stop: HashSet<&str> = ["the", "a", "an", "and", "of", "to", "in", "on", "for", "by", "with", "my", "songs", "song", "music", "playlist", "best", "mix"].into_iter().collect();
    let words = |s: &str| -> Vec<String> {
        fold(s).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty() && !stop.contains(w)).map(|w| w.to_string()).collect()
    };
    let qw = words(q);
    let need = ((qw.len() as f64) / 2.0).ceil().max(1.0) as usize;
    let mut seen = HashSet::new();
    let mut out = vec![];
    let mut gone = vec![];
    for (src, yt) in [(&a, true), (&b, false)] {
        if let Some(v) = src {
            if let Some(arr) = v.get("gone").and_then(|x| x.as_array()) {
                gone.extend(arr.iter().cloned());
            }
            for x in ar(&k(v, "playlists")) {
                let bid = k(x, "bid").as_str().unwrap_or("");
                if bid.is_empty() || seen.contains(bid) {
                    continue;
                }
                seen.insert(bid.to_string());
                let t = k(x, "t").as_str().unwrap_or("");
                let by = ar(k(x, "a")).iter().map(|a| k(a, "n").as_str().unwrap_or("")).collect::<Vec<_>>().join(" ");
                let tw: HashSet<String> = words(&format!("{} {}", t, by)).into_iter().collect();
                let hit = qw.iter().filter(|w| tw.contains(*w)).count();
                if !qw.is_empty() && hit < need {
                    continue;
                }
                let mut o = x.clone();
                if let Some(m) = o.as_object_mut() {
                    m.insert("_s".into(), json!(hit * 10 + if yt && hit == qw.len() { 12 } else if yt { 4 } else { 0 }));
                }
                out.push(o);
            }
        }
    }
    out.sort_by(|a, b| {
        let sa = k(a, "_s").as_i64().unwrap_or(0);
        let sb = k(b, "_s").as_i64().unwrap_or(0);
        sb.cmp(&sa)
    });
    for x in out.iter_mut() {
        if let Some(m) = x.as_object_mut() {
            m.remove("_s");
        }
    }
    let nx = [a.as_ref().map(|v| k(v, "next").as_str().unwrap_or("").to_string()).unwrap_or_default(), b.as_ref().map(|v| k(v, "next").as_str().unwrap_or("").to_string()).unwrap_or_default()];
    let next = if nx.iter().any(|s| !s.is_empty()) { nx.join(" ") } else { String::new() };
    Ok(json!({"top": null, "songs": [], "videos": [], "albums": [], "artists": [], "playlists": out, "gone": gone, "next": next}))
}

fn suggest(q: &str) -> Result<Value, String> {
    let d = ytm("music/get_search_suggestions", json!({"input": q}), None)?;
    let mut found = vec![];
    all_keys(&d, "searchSuggestionRenderer", &mut found);
    let out: Vec<String> = found.iter().map(|s| txt(k(s, "suggestion"))).filter(|s| !s.is_empty()).take(8).collect();
    Ok(json!(out))
}

fn pl_cont(list: &Value, conts: &Value) -> String {
    if let Some(c) = ar(list).iter().find(|x| x.get("continuationItemRenderer").is_some()) {
        let t = jp(c, &["continuationItemRenderer", "continuationEndpoint", "continuationCommand", "token"]).as_str().unwrap_or("");
        if !t.is_empty() {
            return t.to_string();
        }
    }
    fk(conts, "continuation").and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn album(bid_in: &str) -> Result<Value, String> {
    let bid = if bid_in.starts_with("PL") || bid_in.starts_with("OLAK") || bid_in.starts_with("RD") { format!("VL{}", bid_in) } else { bid_in.to_string() };
    let d = ytm("browse", json!({"browseId": bid}), None)?;
    let tc = jp(&d, &["contents", "twoColumnBrowseResultsRenderer"]).clone();
    let h = fk(k(&tc, "tabs"), "musicResponsiveHeaderRenderer").or_else(|| fk(&d, "musicDetailHeaderRenderer")).cloned().unwrap_or_else(|| json!({}));
    let mut o = Map::new();
    o.insert("bid".into(), json!(bid));
    o.insert("t".into(), json!(txt(k(&h, "title"))));
    o.insert("th".into(), json!(thumb(&h)));
    o.insert("kind".into(), json!(if bid.starts_with("VL") { "playlist" } else { "album" }));
    meta(jp(&h, &["straplineTextOne", "runs"]), &mut o);
    let sub = txt(k(&h, "subtitle"));
    let sp: Vec<&str> = sub.split('•').map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
    o.insert("type".into(), json!(sp.first().copied().unwrap_or("")));
    let yr = sp.iter().find_map(|x| if re(r"^(19|20)\d\d$").is_match(x) { x.parse::<i64>().ok() } else { None });
    o.insert("y".into(), json!(yr));
    o.insert("count".into(), json!(txt(k(&h, "secondSubtitle"))));
    o.insert("desc".into(), json!(txt(jp(&h, &["description", "musicDescriptionShelfRenderer", "description"]))));
    let secs2 = jp(&tc, &["secondaryContents", "sectionListRenderer", "contents"]).clone();
    let shelf = ar(&secs2).iter().find(|s| s.get("musicShelfRenderer").is_some() || s.get("musicPlaylistShelfRenderer").is_some()).cloned().unwrap_or_else(|| json!({}));
    let r = shelf.get("musicShelfRenderer").or_else(|| shelf.get("musicPlaylistShelfRenderer")).cloned().unwrap_or_else(|| json!({}));
    let mut tracks: Vec<Value> = items(k(&r, "contents")).into_iter().filter(|x| x.get("id").and_then(|i| i.as_str()).map(|s| !s.is_empty()).unwrap_or(false)).collect();
    let oa = o.get("a").cloned().unwrap_or(json!([]));
    let oth = o.get("th").cloned().unwrap_or(json!(""));
    let ot = o.get("t").cloned().unwrap_or(json!(""));
    for (i, x) in tracks.iter_mut().enumerate() {
        x["n"] = json!(i + 1);
        let no_a = x.get("a").and_then(|a| a.as_array()).map_or(true, |a| a.is_empty());
        if no_a {
            x["a"] = oa.clone();
        }
        if x.get("th").and_then(|t| t.as_str()).map(|s| s.is_empty()).unwrap_or(false) {
            x["th"] = oth.clone();
        }
        if x.get("al").is_none() && o.get("kind").and_then(|v| v.as_str()) == Some("album") {
            x["al"] = json!({"n": ot, "id": bid});
        }
    }
    let ty = o.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if ty.eq_ignore_ascii_case("audiobook") {
        o.insert("book".into(), json!(true));
        let cnt = o.get("count").and_then(|v| v.as_str()).unwrap_or("").replace("songs", "chapters").replace("song", "chapter");
        o.insert("count".into(), json!(cnt));
        for x in tracks.iter_mut() {
            x["kind"] = json!("episode");
            let oa2 = if oa.as_array().map_or(false, |a| !a.is_empty()) { oa.clone() } else { json!([{"n": ot, "id": ""}]) };
            x["a"] = oa2;
        }
    }
    let (keep, gone) = clean(tracks);
    o.insert("tracks".into(), json!(keep));
    o.insert("gone".into(), json!(gone));
    let list = {
        let a = fk(&h, "playlistId").and_then(|x| x.as_str()).unwrap_or("");
        if !a.is_empty() { a.to_string() } else { fk(&d, "audioPlaylistId").and_then(|x| x.as_str()).unwrap_or("").to_string() }
    };
    o.insert("list".into(), json!(list));
    let more_secs: Vec<Value> = ar(&secs2).iter().filter(|s| s.get("musicCarouselShelfRenderer").is_some()).cloned().collect();
    o.insert("more".into(), json!(shelves_of(&Value::Array(more_secs)).0));
    o.insert("cont".into(), json!(pl_cont(k(&r, "contents"), k(&r, "continuations"))));
    Ok(Value::Object(o))
}

fn album_more(cont: &str, from: i64) -> Result<Value, String> {
    let d = ytm("browse", json!({"continuation": cont}), None)?;
    let sc = jp(&d, &["continuationContents", "musicPlaylistShelfContinuation"]).clone();
    let list = {
        let l = jp(&d, &["onResponseReceivedActions"]).as_array().and_then(|a| a.first()).map(|x| jp(x, &["appendContinuationItemsAction", "continuationItems"]).clone()).unwrap_or(Value::Null);
        if l.is_array() { l } else if k(&sc, "contents").is_array() { k(&sc, "contents").clone() } else { fk(&d, "continuationItems").cloned().unwrap_or(json!([])) }
    };
    let mut tracks: Vec<Value> = items(&list).into_iter().filter(|x| x.get("id").and_then(|i| i.as_str()).map(|s| !s.is_empty()).unwrap_or(false)).collect();
    for (i, x) in tracks.iter_mut().enumerate() {
        x["n"] = json!(from + i as i64 + 1);
    }
    let got = tracks.len() as i64;
    let (keep, gone) = clean(tracks);
    Ok(json!({"tracks": keep, "gone": gone, "got": got, "cont": pl_cont(&list, k(&sc, "continuations"))}))
}

fn album_all(bid_in: &str) -> Result<Value, String> {
    let mut o = album(bid_in)?;
    let mut n = k(&o, "tracks").as_array().map(|a| a.len()).unwrap_or(0) as i64 + k(&o, "gone").as_array().map(|a| a.len()).unwrap_or(0) as i64;
    let mut pages = 0;
    while let Some(c) = o.get("cont").and_then(|v| v.as_str()).map(|s| s.to_string()) {
        if c.is_empty() || n >= 5000 || pages >= 60 {
            break;
        }
        pages += 1;
        let m = match album_more(&c, n) {
            Ok(m) => m,
            Err(_) => break,
        };
        let got = k(&m, "got").as_i64().unwrap_or(0);
        if got == 0 {
            break;
        }
        if let Some(a) = o.get_mut("tracks").and_then(|v| v.as_array_mut()) {
            a.extend(ar(k(&m, "tracks")).iter().cloned());
        }
        if let Some(a) = o.get_mut("gone").and_then(|v| v.as_array_mut()) {
            a.extend(ar(k(&m, "gone")).iter().cloned());
        }
        n += got;
        let nc = k(&m, "cont").as_str().unwrap_or("").to_string();
        o["cont"] = json!(nc);
    }
    Ok(o)
}

fn artist(cid: &str) -> Result<Value, String> {
    let d = ytm("browse", json!({"browseId": cid}), None)?;
    let h = jp(&d, &["header", "musicImmersiveHeaderRenderer"]).clone();
    let h = if h.is_null() { jp(&d, &["header", "musicVisualHeaderRenderer"]).clone() } else { h };
    let mut o = Map::new();
    o.insert("id".into(), json!(cid));
    o.insert("n".into(), json!(txt(k(&h, "title"))));
    o.insert("hero".into(), json!(thumb(&h).replace("=w544-h544-l90-rj", "=w1440-h810-p-l90-rj")));
    o.insert("about".into(), json!(txt(k(&h, "description"))));
    o.insert("subs".into(), json!(txt(fk(k(&h, "subscriptionButton"), "subscriberCountText").unwrap_or(&Value::Null))));
    o.insert("radio".into(), json!(fk(k(&h, "startRadioButton"), "playlistId").and_then(|x| x.as_str()).unwrap_or("")));
    o.insert("shuffle".into(), json!(fk(k(&h, "playButton"), "playlistId").and_then(|x| x.as_str()).unwrap_or("")));
    let secs3 = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer", "contents"]).clone()).unwrap_or(json!([]));
    if let Some(ab) = ar(&secs3).iter().find_map(|s| s.get("musicDescriptionShelfRenderer")) {
        if o.get("about").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true) {
            o.insert("about".into(), json!(txt(k(ab, "description"))));
        }
    }
    if let Some(top) = ar(&secs3).iter().find_map(|s| s.get("musicShelfRenderer")) {
        let (keep, gone) = clean(items(k(top, "contents")));
        o.insert("top".into(), json!(keep));
        o.insert("gone".into(), json!(gone));
        o.insert("topMore".into(), json!(jp(top, &["title", "runs"]).as_array().and_then(|a| a.first()).map(|x| jp(x, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str().unwrap_or("").to_string()).unwrap_or_default()));
    }
    let sh: Vec<Value> = ar(&secs3).iter().filter(|s| s.get("musicCarouselShelfRenderer").is_some()).cloned().collect();
    o.insert("shelves".into(), json!(shelves_of(&Value::Array(sh)).0));
    Ok(Value::Object(o))
}

fn next(vid: &str, list: &str, audio: bool) -> Result<Value, String> {
    let pl_id = if list.is_empty() { format!("RDAMVM{}", vid) } else { list.to_string() };
    let mut body = json!({"videoId": vid, "playlistId": pl_id});
    if audio {
        body["isAudioOnly"] = json!(true);
    }
    let d = ytm("next", body, None)?;
    let tabs = jp(&d, &["contents", "singleColumnMusicWatchNextResultsRenderer", "tabbedRenderer", "watchNextTabbedResultsRenderer", "tabs"]).clone();
    let first_tab = ar(&tabs).first().cloned().unwrap_or(Value::Null);
    let pl = fk(&first_tab, "playlistPanelRenderer").cloned().unwrap_or_else(|| json!({}));
    let (keep, gone) = clean(items(k(&pl, "contents")));
    let tab_id = |p: &str| -> String {
        for t in ar(&tabs) {
            let b = fk(t, "browseId").and_then(|x| x.as_str()).unwrap_or("");
            if re(p).is_match(b) {
                return b.to_string();
            }
        }
        String::new()
    };
    Ok(json!({
        "tracks": keep,
        "gone": gone,
        "lyrics": tab_id(r"^MPLYt"),
        "related": tab_id(r"^MPTRt"),
        "cont": fk(k(&pl, "continuations"), "continuation").and_then(|x| x.as_str()).unwrap_or("")
    }))
}

fn video_of(t: &str, a: &str, cid: &str) -> Result<Value, String> {
    let core = |s: &str| -> String {
        re(r"official|music|video|lyrical|lyrics?|audio|full|hd|4k").replace_all(&fold(s), " ").to_string()
    };
    let want = core(t);
    let extra = re(r"\b(live|acoustic|teaser|reaction|behind the scenes|making of|unplugged|cover|remix)\b");
    let ok = |x: &Value| -> bool {
        let kd = k(x, "kind").as_str().unwrap_or("");
        let xt = k(x, "t").as_str().unwrap_or("");
        !k(x, "id").as_str().unwrap_or("").is_empty() && kd != "song" && core(xt).contains(&want) && (!extra.is_match(&fold(xt)) || extra.is_match(&fold(t)))
    };
    let best = |l: Vec<Value>| -> Option<Value> {
        l.into_iter().filter(ok).max_by_key(|x| crate::util::num(k(x, "plays").as_str().unwrap_or("")).unwrap_or(0))
    };
    if !cid.is_empty() {
        if let Ok(a2) = artist(cid) {
            if let Some(sh) = ar(k(&a2, "shelves")).iter().find(|s| k(s, "title").as_str().map(|t| t.eq_ignore_ascii_case("videos")).unwrap_or(false)) {
                let mut v = best(ar(k(sh, "items")).to_vec());
                if v.is_none() {
                    let more = k(sh, "more").as_str().unwrap_or("");
                    if !more.is_empty() {
                        if let Ok(all) = album(more) {
                            let list: Vec<Value> = ar(k(&all, "tracks")).iter().map(|x| { let mut y = x.clone(); if k(x, "kind").as_str() == Some("song") { y["kind"] = json!("video"); } y }).collect();
                            v = best(list);
                        }
                    }
                }
                if let Some(v) = v {
                    return Ok(json!({"id": k(&v, "id"), "t": k(&v, "t"), "d": k(&v, "d")}));
                }
            }
        }
    }
    let r = search(&format!("{} {}", t, a), "", "").unwrap_or_else(|_| json!({}));
    let mut cands: Vec<Value> = ar(k(&r, "videos")).to_vec();
    let top = k(&r, "top");
    if top.get("id").is_some() {
        cands.push(top.clone());
    }
    let who = fold(a).split(|c| c == ',' || c == '&').next().unwrap_or("").trim().to_string();
    let same = |x: &Value| -> bool {
        if !cid.is_empty() {
            ar(k(x, "a")).iter().any(|y| k(y, "id").as_str() == Some(cid))
        } else {
            let s = format!("{} {}", k(x, "t").as_str().unwrap_or(""), ar(k(x, "a")).iter().map(|y| k(y, "n").as_str().unwrap_or("")).collect::<Vec<_>>().join(" "));
            fold(&s).contains(&who)
        }
    };
    let list: Vec<Value> = cands.into_iter().filter(|x| k(x, "kind").as_str() == Some("video") && same(x)).collect();
    match best(list) {
        Some(v) => Ok(json!({"id": k(&v, "id"), "t": k(&v, "t"), "d": k(&v, "d")})),
        None => Ok(json!({"id": null})),
    }
}

// ---------- lyrics ----------
const LRC_PAT: &str = r"^\[(\d+):(\d+(?:\.\d+)?)\]\s?(.*)$";

fn http_text(method: &str, u: &str, hd: &[(&str, &str)], body: Option<String>) -> Result<(u16, String), String> {
    let c = client();
    let b = match method {
        "POST" => c.post(u),
        _ => c.get(u),
    };
    let mut b = b.timeout(Duration::from_secs(15)).header("User-Agent", UA);
    for (k, v) in hd {
        b = b.header(*k, *v);
    }
    if let Some(body) = body {
        b = b.body(body);
    }
    let r = b.send().map_err(|e| e.to_string())?;
    let st = r.status().as_u16();
    let t = r.text().map_err(|e| e.to_string())?;
    Ok((st, t))
}

fn lr_get(t: &str, a: &str, al: &str, d: f64) -> Option<Value> {
    let dur = format!("{}", d.round());
    let mut q: Vec<(&str, &str)> = vec![("track_name", t), ("artist_name", a)];
    if !al.is_empty() { q.push(("album_name", al)); }
    if d > 0.0 { q.push(("duration", &dur)); }
    let r = client()
        .get("https://lrclib.net/api/get")
        .header("User-Agent", "eligo (https://github.com/zensMI/eligo)")
        .query(&q)
        .timeout(Duration::from_secs(12))
        .send()
        .ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    serde_json::from_str(&r.text().ok()?).ok()
}

fn lr_find(t: &str, a: &str, d: f64) -> Option<Value> {
    let r = client()
        .get("https://lrclib.net/api/search")
        .header("User-Agent", "eligo (https://github.com/zensMI/eligo)")
        .query(&[("track_name", t), ("artist_name", a)])
        .timeout(Duration::from_secs(12))
        .send()
        .ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    let txt_r = r.text().ok()?;
    let rj: Value = serde_json::from_str(&txt_r).ok()?;
    let mut l: Vec<Value> = rj.as_array()?.iter().filter(|x| x.get("syncedLyrics").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) || x.get("plainLyrics").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false)).cloned().collect();
    if l.is_empty() {
        return None;
    }
    l.sort_by(|x, y| {
        let dx = (k(x, "duration").as_f64().unwrap_or(0.0) - d).abs();
        let dy = (k(y, "duration").as_f64().unwrap_or(0.0) - d).abs();
        dx.partial_cmp(&dy).unwrap_or(std::cmp::Ordering::Equal)
    });
    if d > 0.0 && (k(&l[0], "duration").as_f64().unwrap_or(0.0) - d).abs() > 6.0 {
        return None;
    }
    let sync = l.iter().find(|x| x.get("syncedLyrics").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) && (k(x, "duration").as_f64().unwrap_or(0.0) - d).abs() <= 6.0);
    Some(sync.cloned().unwrap_or_else(|| l[0].clone()))
}

fn yt_lyrics(bid: &str) -> Option<Value> {
    if bid.is_empty() {
        return None;
    }
    let d = ytm("browse", json!({"browseId": bid}), None).ok()?;
    let s = fk(&d, "musicDescriptionShelfRenderer")?;
    let plain = txt(k(s, "description"));
    if plain.is_empty() {
        return None;
    }
    let src = txt(k(s, "footer")).trim_start_matches("Source:").trim().to_string();
    Some(json!({"plain": plain, "src": src}))
}

fn lyrics(vid: &str, t: &str, a: &str, al: &str, d: f64, bid: &str) -> Result<Value, String> {
    cached(&format!("mlyr|{}|{}", vid, if bid.is_empty() { 0 } else { 1 }), 30.0 * 86400.0, || {
        let mut src = String::new();
        let mut lines: Vec<Value> = vec![];
        let mut synced = false;
        let g0 = lr_get(t, a, al, d).or_else(|| lr_find(t, a, d));
        if let Some(l) = g0 {
            if k(&l, "instrumental").as_bool() == Some(true) {
                return Ok(json!({"instrumental": true, "src": "LRCLIB"}));
            }
            if let Some(s) = l.get("syncedLyrics").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                let rx = re(LRC_PAT);
                synced = true;
                src = "LRCLIB".to_string();
                for row in s.lines() {
                    if let Some(c) = rx.captures(row.trim()) {
                        let tm: f64 = c[1].parse().unwrap_or(0.0) * 60.0 + c[2].parse().unwrap_or(0.0);
                        lines.push(json!([tm, c[3].trim(), "", "", null]));
                    }
                }
            } else if let Some(p) = l.get("plainLyrics").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                src = "LRCLIB".to_string();
                for x in p.lines() {
                    lines.push(json!([null, x.trim(), "", "", null]));
                }
            }
        }
        if lines.is_empty() {
            if let Some(y) = yt_lyrics(bid) {
                if let Some(p) = y.get("plain").and_then(|x| x.as_str()) {
                    src = if k(&y, "src").as_str().unwrap_or("").is_empty() { "YouTube Music".to_string() } else { k(&y, "src").as_str().unwrap_or("").to_string() };
                    for x in p.lines() {
                        lines.push(json!([null, x.trim(), "", "", null]));
                    }
                }
            }
        }
        if lines.is_empty() {
            return Ok(json!({"none": true}));
        }
        Ok(json!({"src": src, "synced": synced, "wt": false, "gloss": false, "lines": lines}))
    })
}

fn lyr_match(q: &str, t: &str, a: &str, d: f64) -> Result<Value, String> {
    let l = lr_get(t, a, "", d).or_else(|| lr_find(t, a, d));
    let text = l.as_ref().and_then(|l| l.get("plainLyrics").and_then(|x| x.as_str()).map(|s| s.to_string()).or_else(|| l.get("syncedLyrics").and_then(|x| x.as_str()).map(|s| re(r"(?m)^\[[^\]]*\]\s?").replace_all(s, "").into_owned())));
    let text = match text {
        Some(t) if !t.is_empty() => t,
        _ => return Ok(json!({})),
    };
    let lw = |s: &str| -> Vec<String> { fold(s).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_string()).collect() };
    let qw: Vec<String> = lw(q).into_iter().collect::<HashSet<_>>().into_iter().collect();
    if qw.len() < 3 {
        return Ok(json!({}));
    }
    let rows: Vec<&str> = text.lines().map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
    let mut best = (0.0f64, String::new());
    for i in 0..rows.len() {
        for n in 1..=2usize {
            if i + n > rows.len() {
                continue;
            }
            let seg = rows[i..i + n].join(" ");
            let w: HashSet<String> = lw(&seg).into_iter().collect();
            let s = qw.iter().filter(|x| w.contains(*x)).count() as f64 / qw.len() as f64;
            if s > best.0 + 0.001 {
                best = (s, rows[i..i + n].join(" / "));
            }
        }
    }
    if best.0 >= 0.7 {
        Ok(json!({"line": best.1}))
    } else {
        Ok(json!({}))
    }
}

// ---------- new releases, podcasts, radio, audiobooks ----------
fn newrel(kind: &str) -> Result<Value, String> {
    let bid = if kind == "videos" { "FEmusic_new_releases_videos" } else { "FEmusic_new_releases_albums" };
    let one = |g: Option<&str>| -> Vec<Value> {
        ytm("browse", json!({"browseId": bid}), g).ok().and_then(|d| fk(&d, "gridRenderer").map(|r| clean(items(k(r, "items"))).0)).unwrap_or_default()
    };
    let mut all = one(None);
    if music_gl() != "US" {
        all.extend(one(Some("US")));
    }
    let mut seen = HashSet::new();
    let items: Vec<Value> = all.into_iter().filter(|x| {
        let key = k(x, "bid").as_str().or_else(|| k(x, "id").as_str()).unwrap_or("").to_string();
        !key.is_empty() && seen.insert(key)
    }).collect();
    Ok(json!({"items": items}))
}

fn pods(gl_in: &str) -> Result<Value, String> {
    let g = if gl_in.len() == 2 { Some(gl_in) } else { None };
    let d = ytm("browse", json!({"browseId": "FEmusic_non_music_audio"}), g)?;
    let sl = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer"]).clone()).unwrap_or(Value::Null);
    Ok(json!({"shelves": shelves_of(k(&sl, "contents")).0}))
}

fn show(bid: &str, cont: &str) -> Result<Value, String> {
    if !cont.is_empty() {
        let d = ytm("browse", json!({"continuation": cont}), None)?;
        let s = jp(&d, &["continuationContents", "musicShelfContinuation"]).clone();
        return Ok(json!({"eps": items(k(&s, "contents")), "next": fk(k(&s, "continuations"), "continuation").and_then(|x| x.as_str()).unwrap_or("")}));
    }
    let d = ytm("browse", json!({"browseId": bid}), None)?;
    let t = jp(&d, &["contents", "twoColumnBrowseResultsRenderer"]).clone();
    let h = fk(k(&t, "tabs"), "musicResponsiveHeaderRenderer").cloned().unwrap_or_else(|| json!({}));
    let s = jp(&t, &["secondaryContents", "sectionListRenderer", "contents"]).as_array().and_then(|a| a.first()).and_then(|x| x.get("musicShelfRenderer")).cloned().unwrap_or_else(|| json!({}));
    let by = jp(&h, &["straplineTextOne", "runs"]).as_array().and_then(|a| a.first()).and_then(|x| x.get("text")).and_then(|x| x.as_str()).unwrap_or("");
    Ok(json!({"bid": bid, "t": txt(k(&h, "title")), "by": by, "th": thumb(&h), "eps": items(k(&s, "contents")), "next": fk(k(&s, "continuations"), "continuation").and_then(|x| x.as_str()).unwrap_or("")}))
}

fn psearch(q: &str, shows_only: bool) -> Result<Value, String> {
    let one = |p: &str| -> Vec<Value> {
        let mut list = vec![];
        if let Ok(d) = ytm("search", json!({"query": q, "params": p}), None) {
            let mut shelves = vec![];
            all_keys(&d, "musicShelfRenderer", &mut shelves);
            for s in shelves {
                list.extend(items(k(s, "contents")));
            }
        }
        list
    };
    let shows = one("EgWKAQJQAWoQEBEQEBADEAQQBRAJEAoQFQ==");
    let eps = if shows_only { vec![] } else { one("EgWKAQJIAWoQEBEQEBADEAQQBRAJEAoQFQ==") };
    let sh: Vec<Value> = shows.into_iter().filter(|x| k(x, "kind").as_str() == Some("podcast") && !k(x, "bid").as_str().unwrap_or("").is_empty()).collect();
    let ep: Vec<Value> = eps.into_iter().filter(|x| k(x, "kind").as_str() == Some("episode")).collect();
    Ok(json!({"shows": sh, "eps": ep}))
}

const RB: [&str; 3] = ["https://de1.api.radio-browser.info", "https://fi1.api.radio-browser.info", "https://de2.api.radio-browser.info"];

fn rb(path: &str) -> Result<Value, String> {
    let mut err = String::new();
    for b in RB {
        match http_text("GET", &format!("{}{}", b, path), &[("User-Agent", "eligo")], None) {
            Ok((200, t)) => return serde_json::from_str(&t).map_err(|e| e.to_string()),
            Ok((s, _)) => err = format!("Radio directory said {}", s),
            Err(e) => err = e,
        }
    }
    Err(err)
}

fn cap_words(t: &str) -> String {
    let mut out = String::new();
    let mut cap_next = true;
    for ch in t.chars() {
        if ch.is_whitespace() || ch == '-' {
            cap_next = true;
            out.push(ch);
        } else if cap_next {
            out.extend(ch.to_uppercase());
            cap_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn stations(qs: &HashMap<String, String>) -> Result<Value, String> {
    let mut params: Vec<(&str, String)> = vec![
        ("hidebroken", "true".into()),
        ("is_https", "true".into()),
        ("order", "clickcount".into()),
        ("reverse", "true".into()),
        ("limit", "60".into()),
        ("offset", qs.get("o").cloned().unwrap_or_else(|| "0".into())),
    ];
    for (from, to) in [("cc", "countrycode"), ("tag", "tag"), ("q", "name")] {
        if let Some(v) = qs.get(from) {
            if !v.is_empty() {
                params.push((to, v.clone()));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut st = vec![];
    let mut raw = vec![];
    for b in RB {
        let r = client().get(format!("{}/json/stations/search", b)).header("User-Agent", "eligo").query(&params).timeout(Duration::from_secs(15)).send();
        if let Ok(r) = r {
            if r.status().as_u16() == 200 {
                if let Ok(v) = r.text().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).ok_or(()) {
                    raw = ar(&v).to_vec();
                    break;
                }
            }
        }
    }
    for s in &raw {
        let name = k(s, "name").as_str().unwrap_or("").trim().to_string();
        let n = fold(&name);
        let url = k(s, "url_resolved").as_str().unwrap_or("");
        if n.is_empty() || k(s, "hls").as_bool() == Some(true) || !url.starts_with("https://") || seen.contains(&n) {
            continue;
        }
        seen.insert(n);
        let tags: Vec<String> = k(s, "tags").as_str().unwrap_or("").split(',').map(|x| x.trim()).filter(|x| !x.is_empty() && x.len() < 22 && !x.chars().all(|c| c.is_ascii_digit())).take(2).map(cap_words).collect();
        let codec = match (k(s, "codec").as_str().unwrap_or(""), k(s, "bitrate").as_i64().unwrap_or(0)) {
            (c, b) if !c.is_empty() && b > 0 => format!("{} {}", c, b),
            _ => String::new(),
        };
        let mut ln = tags;
        if !codec.is_empty() {
            ln.push(codec);
        }
        let cc = k(s, "countrycode").as_str().unwrap_or("");
        let place = vec![k(s, "state").as_str().unwrap_or("").to_string(), if cc.len() == 2 { k(s, "country").as_str().unwrap_or("").to_string() } else { k(s, "country").as_str().unwrap_or("").to_string() }]
            .into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(", ");
        let fav = k(s, "favicon").as_str().unwrap_or("");
        let home = k(s, "homepage").as_str().unwrap_or("");
        st.push(json!({
            "id": format!("r:{}", k(s, "stationuuid").as_str().unwrap_or("")),
            "kind": "radio",
            "t": name.split_whitespace().collect::<Vec<_>>().join(" "),
            "url": url,
            "th": if fav.starts_with("https://") { fav } else { "" },
            "a": [{"n": if place.is_empty() { "Radio".to_string() } else { place }, "id": ""}],
            "cc": cc,
            "home": if home.starts_with("https://") { home } else { "" },
            "ln": ln.join(" · ")
        }));
    }
    Ok(json!({"st": st, "more": raw.len() == 60}))
}

fn rcountries() -> Result<Value, String> {
    let l = rb("/json/countries?hidebroken=true")?;
    let out: Vec<Value> = ar(&l)
        .iter()
        .filter(|c| re(r"^[A-Z]{2}$").is_match(k(c, "iso_3166_1").as_str().unwrap_or("")) && k(c, "stationcount").as_i64().unwrap_or(0) >= 3)
        .map(|c| json!([k(c, "iso_3166_1"), k(c, "name"), k(c, "stationcount")]))
        .collect();
    Ok(json!(out))
}

fn unhtml(s: &str) -> String {
    let x = re(r"(?i)<br\s*/?>").replace_all(s, "\n").into_owned();
    let x = re(r"(?i)</p>").replace_all(&x, "\n").into_owned();
    let x = re(r"<[^>]+>").replace_all(&x, "").into_owned();
    x.replace("&amp;", "&").replace("&quot;", "\"").replace("&#0?39;", "'").replace("&apos;", "'").replace("&nbsp;", " ").trim().to_string()
}

fn book_genre(g: &str) -> Option<&'static str> {
    Some(match g {
        "mystery" => "mystery",
        "scifi" => "science fiction",
        "horror" => "horror",
        "romance" => "romance",
        "adventure" => "adventure",
        "poetry" => "poetry",
        "stories" => "short stories",
        "philosophy" => "philosophy",
        "history" => "history",
        "lives" => "biography",
        "humour" => "humor",
        "children" => "children",
        "fairy" => "fairy tales",
        "war" => "war",
        "religion" => "religion",
        "money" => "economics",
        "selfhelp" => "self-help",
        _ => return None,
    })
}

fn book_lang(l: &str) -> Option<&'static str> {
    Some(match l {
        "india" => "hin OR ben OR tam OR tel OR urd OR mar OR san OR guj OR kan OR mal OR pan",
        "deu" => "deu OR ger",
        "spa" => "spa",
        "fre" => "fre OR fra",
        "nld" => "nld OR dut",
        "por" => "por",
        "ita" => "ita",
        "rus" => "rus",
        "jpn" => "jpn",
        _ => return None,
    })
}

fn books(q: &str, gq: &str, lq: &str, page: i64) -> Result<Value, String> {
    let q: String = q.chars().map(|c| if c.is_alphanumeric() || c.is_whitespace() || c == '\'' || c == '-' { c } else { ' ' }).collect();
    let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut qq = "collection:librivoxaudio AND mediatype:audio".to_string();
    if !q.is_empty() {
        qq.push_str(&format!(" AND (title:({}) OR creator:({}))", q, q));
    }
    if let Some(g) = book_genre(gq) {
        qq.push_str(&format!(" AND subject:(\"{}\")", g));
    } else if !gq.is_empty() {
        return Err("No such genre".into());
    }
    if let Some(l) = book_lang(lq) {
        qq.push_str(&format!(" AND language:({})", l));
    } else if !lq.is_empty() {
        return Err("No such language".into());
    }
    let rows = if q.is_empty() { 36 } else { 40 };
    let url = format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=creator&sort[]=downloads+desc&rows={}&page={}&output=json",
        enc(&qq),
        rows,
        page.max(1)
    );
    let (st, text) = http_text("GET", &url, &[], None)?;
    if st != 200 {
        return Err(format!("archive.org said {}", st));
    }
    let d: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    let mut out = vec![];
    for b in ar(jp(&d, &["response", "docs"])) {
        let title = match k(b, "title") {
            Value::Array(a) => a.first().and_then(|x| x.as_str()).unwrap_or("").to_string(),
            Value::String(s) => s.clone(),
            _ => String::new(),
        };
        let t = re(r"(?i)\s*\((version|dramatic reading|abridged)[^)]*\)").replace_all(&title, "").trim().to_string();
        let by = match k(b, "creator") {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
            Value::String(s) => s.clone(),
            _ => String::new(),
        };
        let key = format!("{}|{}", t, by).to_lowercase();
        if t.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(json!({"ia": k(b, "identifier"), "t": t, "by": by}));
    }
    Ok(json!(out))
}

fn book(ia: &str) -> Result<Value, String> {
    if ia.is_empty() || ia.len() < 3 || ia.len() > 100 || !ia.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-') {
        return Err("No such book".into());
    }
    let (st, text) = http_text("GET", &format!("https://archive.org/metadata/{}", enc(ia)), &[], None)?;
    if st != 200 {
        return Err(format!("archive.org said {}", st));
    }
    let d: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let m = k(&d, "metadata");
    let files = ar(k(&d, "files"));
    if files.is_empty() {
        return Err("No such book".into());
    }
    let mut fs: Vec<&Value> = files.iter().filter(|f| k(f, "format").as_str() == Some("64Kbps MP3")).collect();
    if fs.is_empty() {
        fs = files.iter().filter(|f| k(f, "format").as_str().map(|s| s.contains("MP3")).unwrap_or(false)).collect();
    }
    fs.sort_by(|a, b| k(a, "name").as_str().unwrap_or("").cmp(k(b, "name").as_str().unwrap_or("")));
    let full: HashMap<String, &Value> = files.iter().filter(|f| k(f, "format").as_str() == Some("VBR MP3")).map(|f| (k(f, "name").as_str().unwrap_or("").trim_end_matches(".mp3").to_string(), f)).collect();
    let lang = match k(m, "language") { Value::Array(a) => a.first().and_then(|x| x.as_str()).unwrap_or("").to_string(), Value::String(s) => s.clone(), _ => String::new() };
    let mut secs_v = vec![];
    let mut total = 0i64;
    for (i, f) in fs.iter().enumerate() {
        let name = k(f, "name").as_str().unwrap_or("");
        let base = name.trim_end_matches("_64kb.mp3").to_string();
        let v = full.get(&base).copied();
        let title = {
            let a = unhtml(k(f, "title").as_str().unwrap_or(""));
            if !a.is_empty() { a } else { unhtml(k(v.unwrap_or(&Value::Null), "title").as_str().unwrap_or("")).to_string() }
        };
        let t = if title.is_empty() { unhtml(&re(r"\.mp3$").replace_all(&name.replace('_', " "), "")) } else { title };
        let t = re(r"^\d+\s*[-–.:]\s*(?=\S)").replace(&t, "").trim().to_string();
        let len_s = {
            let a = k(f, "length").as_str().unwrap_or("");
            if a.is_empty() { k(v.unwrap_or(&Value::Null), "length").as_str().unwrap_or("") } else { a }
        };
        let dur = if len_s.contains(':') { secs(len_s) } else { len_s.parse::<f64>().map(|x| x.round() as i64).unwrap_or(0) };
        total += dur;
        let path_enc = name.split('/').map(enc).collect::<Vec<_>>().join("/");
        secs_v.push(json!({"id": format!("lv:{}:{}", ia, i + 1), "kind": "chapter", "t": if t.is_empty() { base.replace('_', " ") } else { t }, "url": format!("https://archive.org/download/{}/{}", enc(ia), path_enc), "d": dur, "n": i + 1}));
    }
    let title = match k(m, "title") { Value::Array(a) => a.first().and_then(|x| x.as_str()).unwrap_or(ia).to_string(), Value::String(s) => s.clone(), _ => ia.to_string() };
    let title = re(r"(?i)\s*\((version|dramatic reading)[^)]*\)").replace_all(&unhtml(&title), "").trim().to_string();
    let by = match k(m, "creator") { Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "), Value::String(s) => s.clone(), _ => String::new() };
    let desc = {
        let x = unhtml(k(m, "description").is_string().then(|| k(m, "description").as_str().unwrap_or("")).or_else(|| k(m, "description").as_array().and_then(|a| a.first()).and_then(|x| x.as_str())).unwrap_or(""));
        re(r"(?i)^[^\n]*LibriVox recording of[^\n]*\n*").replace(&x, "").trim().to_string()
    };
    let lang_name = match lang.to_lowercase().as_str() {
        "eng" => "English".to_string(),
        "hin" => "Hindi".to_string(),
        "ger" | "deu" => "German".to_string(),
        "fre" | "fra" => "French".to_string(),
        "spa" => "Spanish".to_string(),
        "ita" => "Italian".to_string(),
        "por" => "Portuguese".to_string(),
        "rus" => "Russian".to_string(),
        "jpn" => "Japanese".to_string(),
        "chi" | "zho" => "Chinese".to_string(),
        "dut" | "nld" => "Dutch".to_string(),
        "ben" => "Bengali".to_string(),
        "tam" => "Tamil".to_string(),
        "urd" => "Urdu".to_string(),
        "san" => "Sanskrit".to_string(),
        _ => lang,
    };
    Ok(json!({"ia": ia, "t": title, "by": by, "d": total, "lang": lang_name, "desc": desc, "secs": secs_v}))
}

// ---------- song info, charts, spotify, listenbrainz, ntfy ----------
fn info(id: &str) -> Result<Value, String> {
    let hd = [("Content-Type", "application/json"), ("Origin", "https://www.youtube.com"), ("Referer", "https://www.youtube.com/")];
    let body = json!({"context": {"client": {"clientName": "WEB", "clientVersion": "2.20251201.01.00", "hl": "en", "gl": music_gl()}}, "videoId": id});
    let w: Option<Value> = http_text("POST", "https://www.youtube.com/youtubei/v1/next?prettyPrint=false", &hd, Some(body.to_string())).ok().and_then(|(st, t)| if st < 400 { serde_json::from_str(&t).ok() } else { None });
    let c = ytm("browse", json!({"browseId": format!("MPTC{}", id)}), None).ok();
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("views".into(), json!(0));
    out.insert("likes".into(), json!(""));
    out.insert("likesN".into(), json!(0));
    out.insert("date".into(), json!(""));
    out.insert("credits".into(), json!([]));
    out.insert("heat".into(), json!([]));
    out.insert("best".into(), Value::Null);
    if let Some(w) = w {
        let pri = fk(&w, "videoPrimaryInfoRenderer").cloned().unwrap_or_else(|| json!({}));
        let vc = jp(&pri, &["viewCount", "videoViewCountRenderer"]).clone();
        let views = k(&vc, "originalViewCount").as_i64().or_else(|| crate::util::num(&txt(k(&vc, "viewCount")))).unwrap_or(0);
        out.insert("views".into(), json!(views));
        let date = re(r"(?i)^(Premiered|Streamed live on|Published on|Released on)\s+").replace(&txt(k(&pri, "dateText")), "").to_string();
        out.insert("date".into(), json!(date));
        let lb = fk(fk(&w, "likeButtonViewModel").unwrap_or(&Value::Null), "buttonViewModel").cloned().unwrap_or_else(|| json!({}));
        let lt = k(&lb, "title").as_str().unwrap_or("");
        if lt.chars().any(|c| c.is_ascii_digit()) {
            out.insert("likes".into(), json!(lt));
        }
    }
    if let Some(c) = c {
        let mut credits = vec![];
        for sec in ar(fk(&c, "sections").unwrap_or(&Value::Null)) {
            let d = k(sec, "dismissableDialogContentSectionRenderer");
            if d.is_object() {
                let role = txt(k(d, "title"));
                let names: Vec<String> = ar(jp(d, &["subtitle", "runs"])).iter().map(|r| r.get("text").and_then(|x| x.as_str()).unwrap_or("").trim().to_string()).filter(|s| !s.is_empty()).collect();
                if !role.is_empty() && !names.is_empty() {
                    credits.push(json!({"role": role, "names": names}));
                }
            }
        }
        out.insert("credits".into(), json!(credits));
    }
    Ok(Value::Object(out))
}

fn charts(cc_in: &str) -> Result<Value, String> {
    let cc = if re(r"^[A-Z]{2}$").is_match(cc_in) { cc_in } else { "ZZ" };
    let g = if cc == "ZZ" { "US" } else { cc };
    let d = ytm("browse", json!({"browseId": "FEmusic_charts", "formData": {"selectedValues": [cc]}}), Some(g))?;
    let sl = jp(&d, &["contents", "singleColumnBrowseResultsRenderer", "tabs"]).as_array().and_then(|t| t.first()).map(|t| jp(t, &["tabRenderer", "content", "sectionListRenderer", "contents"]).clone()).unwrap_or(json!([]));
    let mut lists = vec![];
    let mut artists = vec![];
    for s in ar(&sl) {
        let r = match s.get("musicCarouselShelfRenderer") { Some(r) => r, None => continue };
        let title = txt(jp(r, &["header", "musicCarouselShelfBasicHeaderRenderer", "title"]));
        for it in ar(k(r, "contents")) {
            if let Some(x) = it.get("musicTwoRowItemRenderer") {
                let o = from_two(x);
                if !k(&o, "bid").as_str().unwrap_or("").is_empty() {
                    lists.push(json!({"t": k(&o, "t"), "bid": k(&o, "bid"), "th": k(&o, "th"), "shelf": title}));
                }
            } else if let Some(v) = it.get("musicResponsiveListItemRenderer") {
                let o = from_list(v);
                let bid = k(&o, "bid").as_str().unwrap_or("");
                let ci = k(v, "customIndexColumn").get("musicCustomIndexColumnRenderer").cloned().unwrap_or_else(|| json!({}));
                let sub_v = jp(v, &["flexColumns"]).as_array().and_then(|a| a.get(1)).map(|c| jp(c, &["musicResponsiveListItemFlexColumnRenderer", "text"]).clone()).unwrap_or(Value::Null);
                let sub = txt(&sub_v);
                if bid.starts_with("UC") {
                    let mv = match jp(&ci, &["icon", "iconType"]).as_str().unwrap_or("") {
                        "ARROW_DROP_UP" | "ARROW_CHART_UP" => json!("up"),
                        "ARROW_DROP_DOWN" | "ARROW_CHART_DOWN" => json!("down"),
                        "ARROW_CHART_NEUTRAL" => json!("same"),
                        "ARROW_CHART_NEW" => json!("new"),
                        _ => Value::Null,
                    };
                    artists.push(json!({"bid": bid, "t": k(&o, "t"), "th": k(&o, "th"), "plays": if sub.is_empty() { k(&o, "plays").as_str().unwrap_or("").to_string() } else { sub }, "rank": txt(k(&ci, "text")).parse::<i64>().unwrap_or((artists.len() + 1) as i64), "move": mv, "kind": "artist"}));
                }
            }
        }
    }
    let top = lists.iter().find(|l| k(l, "t").as_str().map(|t| t.to_lowercase().starts_with("top 100 music videos")).unwrap_or(false)).or_else(|| lists.iter().find(|l| k(l, "t").as_str().map(|t| t.contains("Top")).unwrap_or(false))).or_else(|| lists.first()).cloned();
    let mut songs = vec![];
    if let Some(t) = &top {
        if let Ok(a) = album(k(t, "bid").as_str().unwrap_or("")) {
            for (i, x) in ar(k(&a, "tracks")).iter().take(100).enumerate() {
                let mut y = x.clone();
                y["rank"] = json!(i + 1);
                y["move"] = Value::Null;
                songs.push(y);
            }
        }
    }
    let mut countries = vec![];
    let mut seen = HashSet::new();
    let mut menus = vec![];
    all_keys(&d, "musicMultiSelectMenuItemRenderer", &mut menus);
    for it in menus {
        let key = k(it, "formItemEntityKey").as_str().unwrap_or("");
        if let Ok(dec) = percent_encoding::percent_decode_str(key).decode_utf8() {
            if let Ok(b) = base64::engine::general_purpose::STANDARD.decode(dec.as_bytes()) {
                if let Ok(s) = String::from_utf8(b) {
                    if let Some(c) = re(r"country_menu_\d*([A-Z]{2})").captures(&s) {
                        let code = c[1].to_string();
                        if seen.insert(code.clone()) {
                            countries.push(json!([code, txt(k(it, "title"))]));
                        }
                    }
                }
            }
        }
    }
    Ok(json!({
        "country": cc,
        "list": top.as_ref().map(|t| k(t, "t").clone()).unwrap_or(Value::Null),
        "listId": top.as_ref().map(|t| k(t, "bid").clone()).unwrap_or(Value::Null),
        "songs": songs, "artists": artists, "lists": lists, "countries": countries
    }))
}

fn spotify(u: &str) -> Result<Value, String> {
    let id_rx = re(r"(?i)(playlist|album)(?:[/:]|%2F|%3A)([A-Za-z0-9]{22})");
    let mut kind = String::new();
    let mut id = String::new();
    if let Some(c) = id_rx.captures(u) {
        kind = c[1].to_lowercase();
        id = c[2].to_string();
    } else if let Some(c) = re(r#"(?i)https?://[\w.-]*(?:spotify\.link|spotify\.app\.link|spoti\.fi)/[^\s\"'<>]+"#).captures(u) {
        let (_, text) = http_text("GET", &c[0], &[("Accept-Language", "en")], None)?;
        if let Some(m) = id_rx.captures(&text) {
            kind = m[1].to_lowercase();
            id = m[2].to_string();
        } else {
            return Err("That Spotify link does not lead to a playlist or album".into());
        }
    } else {
        return Err("That is not a Spotify playlist or album link".into());
    }
    let (st, text) = http_text("GET", &format!("https://open.spotify.com/embed/{}/{}", kind, id), &[("Accept-Language", "en")], None)?;
    if st == 404 {
        return Err(format!("Spotify has no public {} at that link", kind));
    }
    if st >= 400 {
        return Err(format!("Spotify said {}", st));
    }
    let j = re(r#"(?s)<script id="__NEXT_DATA__" type="application/json">(.*?)</script>"#).captures(&text).map(|c| c[1].to_string()).ok_or("Spotify changed its page; this could not be read")?;
    let d: Value = serde_json::from_str(&j).map_err(|e| e.to_string())?;
    let e = jp(&d, &["props", "pageProps", "state", "data", "entity"]).clone();
    let mut srcs = ar(jp(&e, &["coverArt", "sources"])).to_vec();
    srcs.sort_by_key(|x| -(k(x, "width").as_i64().unwrap_or(0)));
    let cover = srcs.first().map(|x| k(x, "url").as_str().unwrap_or("").to_string()).unwrap_or_default();
    let name = {
        let n = k(&e, "name").as_str().unwrap_or("");
        if !n.is_empty() { n.to_string() } else if !k(&e, "title").as_str().unwrap_or("").is_empty() { k(&e, "title").as_str().unwrap_or("").to_string() } else { format!("Spotify {}", kind) }
    };
    let by = {
        let s = k(&e, "subtitle").as_str().unwrap_or("");
        if !s.is_empty() { s.to_string() } else { ar(k(&e, "authors")).iter().map(|a| k(a, "name").as_str().unwrap_or("")).collect::<Vec<_>>().join(", ") }
    };
    let tracks: Vec<Value> = ar(k(&e, "trackList")).iter().filter_map(|t| {
        let title = k(t, "title").as_str().unwrap_or("");
        if title.is_empty() { return None; }
        Some(json!({"t": title, "a": k(t, "subtitle").as_str().unwrap_or(""), "d": (k(t, "duration").as_f64().unwrap_or(0.0) / 1000.0).round()}))
    }).collect();
    Ok(json!({"kind": kind, "id": id, "name": name, "by": by, "cover": cover, "tracks": tracks}))
}

fn listen(token: &str, kind: &str, tr: &Value) -> Result<Value, String> {
    let mut p = json!({"track_metadata": {"artist_name": ar(k(tr, "a")).iter().map(|x| k(x, "n").as_str().unwrap_or("")).collect::<Vec<_>>().join(", "), "track_name": k(tr, "t"), "additional_info": {"media_player": "eligo", "submission_client": "eligo", "origin_url": format!("https://music.youtube.com/watch?v={}", k(tr, "id").as_str().unwrap_or("")), "duration_ms": k(tr, "d").as_i64().unwrap_or(0) * 1000}}});
    if let Some(al) = tr.get("al").and_then(|a| a.get("n")).and_then(|x| x.as_str()) {
        p["track_metadata"]["release_name"] = json!(al);
    }
    if kind == "single" {
        p["listened_at"] = json!(k(tr, "at").as_f64().map(|x| (x / 1000.0).floor() as i64).unwrap_or(now().floor() as i64));
    }
    let body = json!({"listen_type": kind, "payload": [p]});
    let (st, _) = http_text("POST", "https://api.listenbrainz.org/1/submit-listens", &[("Content-Type", "application/json"), ("Authorization", &format!("Token {}", token))], Some(body.to_string()))?;
    Ok(json!({"ok": st == 200, "status": st}))
}

fn lb_check(token: &str) -> Result<Value, String> {
    let (st, text) = http_text("GET", "https://api.listenbrainz.org/1/validate-token", &[("Authorization", &format!("Token {}", token))], None)?;
    if st != 200 {
        return Ok(json!({"ok": false}));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(d) => Ok(json!({"ok": k(&d, "valid").as_bool().unwrap_or(false), "user": k(&d, "user_name").as_str().unwrap_or("")})),
        Err(_) => Ok(json!({"ok": false})),
    }
}

// ---------- route table ----------
pub fn route(path: &str, qs: &HashMap<String, String>) -> Result<Value, String> {
    let q = |name: &str| -> String { qs.get(name).cloned().unwrap_or_default() };
    let tag = format!("|{}", q("c"));
    // exact routes
    match path {
        "/api/m/home" => return cached(&format!("mhome|{}{}", q("c"), tag), 1800.0, || home(&q("c"))),
        "/api/m/mood" => return cached(&format!("mmood|{}", q("p")), 6.0 * 3600.0, || mood(&q("p"))),
        "/api/m/categories" => return cached("mcats", 24.0 * 3600.0, categories),
        "/api/m/category" => return cached(&format!("mcat|{}|{}", q("b"), q("p")), 6.0 * 3600.0, || category(&q("b"), &q("p"))),
        "/api/m/search" => {
            let query = q("q").trim().to_string();
            let f = q("f");
            if query.is_empty() && q("c").is_empty() {
                return Ok(json!({"songs": [], "videos": [], "albums": [], "artists": [], "playlists": [], "gone": []}));
            }
            return cached(&format!("msearch|{}|{}|{}", query, f, q("c")), 3600.0, || if f == "playlists" { pl_search(&query, &q("c")) } else { search(&query, &f, &q("c")) });
        }
        "/api/m/lyrmatch" => return cached(&format!("mlym|{}|{}|{}", q("q"), q("t"), q("a")), 24.0 * 3600.0, || lyr_match(&q("q"), &q("t"), &q("a"), q("d").parse::<f64>().unwrap_or(0.0))),
        "/api/m/pods" => {
            let glv = q("gl");
            let g = if re(r"^[A-Z]{2}$").is_match(&glv) { glv } else { music_gl().to_string() };
            return cached(&format!("mpods|{}", g), 6.0 * 3600.0, || pods(&g));
        }
        "/api/m/psearch" => {
            let shows_only = q("s") == "1";
            return cached(&format!("mpsearch|{}|{}", q("q"), shows_only), if shows_only { 6.0 * 3600.0 } else { 3600.0 }, || psearch(q("q").trim(), shows_only));
        }
        "/api/m/stations" => return cached(&format!("mrad|{}|{}|{}|{}", q("cc"), q("tag"), q("q"), q("o")), 6.0 * 3600.0, || stations(qs)),
        "/api/m/rcountries" => return cached("mrcc", 7.0 * 24.0 * 3600.0, rcountries),
        "/api/m/rclick" => {
            let u = q("u");
            if re(r"^[\w-]{36}$").is_match(&u) {
                let _ = rb(&format!("/json/url/{}", u));
            }
            return Ok(json!({"ok": true}));
        }
        "/api/m/book" => {
            let ia = q("id");
            if !re(r"^[\w.-]{3,100}$").is_match(&ia) {
                return Err("No such book".into());
            }
            return cached(&format!("mbook|{}", ia), 7.0 * 24.0 * 3600.0, || book(&ia));
        }
        "/api/m/books" => {
            let gq = q("g").to_lowercase();
            let lq = q("l").to_lowercase();
            let pg = q("page").parse::<i64>().unwrap_or(1).clamp(1, 50);
            return cached(&format!("mbooks|{}|{}|{}|{}", q("q"), gq, lq, pg), 24.0 * 3600.0, || books(&q("q"), &gq, &lq, pg));
        }
        "/api/m/newrel" => {
            let kind = if q("k") == "videos" { "videos" } else { "albums" };
            return cached(&format!("mnewrel|{}|{}", kind, music_gl()), 6.0 * 3600.0, || newrel(kind));
        }
        "/api/m/suggest" => {
            let s = q("q").trim().to_string();
            if s.is_empty() {
                return Ok(json!([]));
            }
            return suggest(&s);
        }
        "/api/m/albmore" => {
            let c = q("c");
            if c.is_empty() {
                return Ok(json!({"tracks": [], "gone": [], "got": 0, "cont": ""}));
            }
            return cached(&format!("malbmore|{}|{}", c, tag), 6.0 * 3600.0, || album_more(&c, q("n").parse::<i64>().unwrap_or(0)));
        }
        "/api/m/video" => {
            let c = q("c");
            let cid = if re(r"^UC[\w-]{22}$").is_match(&c) { c } else { String::new() };
            return cached(&format!("mvid|{}|{}|{}", q("t"), q("a"), cid), 24.0 * 3600.0, || video_of(&q("t"), &q("a"), &cid));
        }
        "/api/m/charts" => {
            let cc = if re(r"^[A-Z]{2}$").is_match(&q("c")) { q("c") } else { "ZZ".into() };
            return cached(&format!("mcharts|{}", cc), 6.0 * 3600.0, || charts(&cc));
        }
        "/api/m/spotify" => return spotify(&q("u")),
        "/api/m/ntfy" => {
            let t = q("t");
            let b = q("b");
            if !re(r"^gtm-[a-z0-9]{24,48}$").is_match(&t) || b.is_empty() || b.len() > 3800 {
                return Err("bad room message".into());
            }
            let (st, _) = http_text("POST", &format!("https://ntfy.sh/{}", t), &[("Content-Type", "text/plain"), ("Cache", "no")], Some(b))?;
            return Ok(json!({"ok": st == 200, "status": st}));
        }
        "/api/m/ylikes" => return Ok(json!({"tracks": []})),
        "/api/m/yplaylists" => return Err("Sign in works in the Android app".into()),
        "/api/m/yplaylist" => return Err("Sign in works in the Android app".into()),
        "/api/m/yplcreate" | "/api/m/yplrm" | "/api/m/ypladd" => return Err("Sign in works in the Android app".into()),
        "/api/m/lb" => {
            let b: Value = serde_json::from_str(&q("b")).unwrap_or_else(|_| json!({}));
            return if k(&b, "check").as_bool() == Some(true) { lb_check(k(&b, "token").as_str().unwrap_or("")) } else { listen(k(&b, "token").as_str().unwrap_or(""), k(&b, "kind").as_str().unwrap_or("single"), k(&b, "tr")) };
        }
        _ => {}
    }
    // regex routes
    if let Some(c) = re(r"^/api/m/show/(MPSP[\w-]+)$").captures(path) {
        return cached(&format!("mshow|{}|{}", &c[1], q("c")), 3600.0, || show(&c[1], &q("c")));
    }
    if let Some(c) = re(r"^/api/m/album/((MPREb_|VL|OLAK|PL|RD)[\w-]+)$").captures(path) {
        return cached(&format!("malbum|{}|{}", &c[1], tag), 6.0 * 3600.0, || album(&c[1]));
    }
    if let Some(c) = re(r"^/api/m/artist/(UC[\w-]{22})$").captures(path) {
        return cached(&format!("martist|{}|{}", &c[1], tag), 6.0 * 3600.0, || artist(&c[1]));
    }
    if let Some(c) = re(r"^/api/m/info/([\w-]{11})$").captures(path) {
        return cached(&format!("minfo|{}", &c[1]), 24.0 * 3600.0, || info(&c[1]));
    }
    if let Some(c) = re(r"^/api/m/next/([\w-]{11})$").captures(path) {
        return cached(&format!("mnext|{}|{}|{}", &c[1], q("list"), q("audio")), 3600.0, || next(&c[1], &q("list"), q("audio") == "1"));
    }
    if let Some(c) = re(r"^/api/m/lyrics/([\w-]{11})$").captures(path) {
        return lyrics(&c[1], &q("t"), &q("a"), &q("al"), q("d").parse::<f64>().unwrap_or(0.0), &q("b"));
    }
    if let Some(c) = re(r"^/api/m/history/([\w-]{11})$").captures(path) {
        let _ = c;
        return Ok(json!({"ok": false}));
    }
    if let Some(c) = re(r"^/api/m/ylike/([\w-]{11})$").captures(path) {
        let _ = c;
        return Err("Sign in works in the Android app".into());
    }
    Err("unknown music endpoint".to_string())
}
