//! Fast stream lookup: one InnerTube /player call as the visionOS client.
//! Ported from Genretube app/fastplay.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::{client, k, kf, ki, ks, now, truthy};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

pub type Subs = Mutex<HashMap<(String, String), String>>;

fn vd() -> &'static Mutex<(Option<String>, f64)> {
    static VD: OnceLock<Mutex<(Option<String>, f64)>> = OnceLock::new();
    VD.get_or_init(|| Mutex::new((None, 0.0)))
}

/// A visitor id lets the call through without a sign-in; one lasts for hours.
pub fn visitor(fresh: bool) -> Result<String, String> {
    {
        let d = vd().lock().unwrap();
        if let Some(v) = &d.0 {
            if !fresh && now() - d.1 < 6.0 * 3600.0 {
                return Ok(v.clone());
            }
        }
    }
    let raw = client()
        .get("https://www.youtube.com/sw.js_data")
        .header("User-Agent", "Mozilla/5.0")
        .timeout(Duration::from_secs(8))
        .send()
        .map_err(|e| e.to_string())?
        .text()
        .map_err(|e| e.to_string())?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""(Cg[\w%-]{18,})""#).unwrap());
    let v = re
        .captures(&raw)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| "no visitor id".to_string())?;
    let mut d = vd().lock().unwrap();
    *d = (Some(v.clone()), now());
    Ok(v)
}

pub fn player(vid: &str, fresh: bool) -> Result<Value, String> {
    let vd_ = visitor(fresh)?;
    let mut cl = Map::new();
    for (key, val) in [
        ("clientName", "VISIONOS"),
        ("clientVersion", "1.02"),
        ("deviceMake", "Apple"),
        ("deviceModel", "RealityDevice17,1"),
        ("userAgent", UA),
        ("osName", "visionOS"),
        ("osVersion", "26.5.23O471"),
        ("hl", "en"),
        ("gl", "US"),
        ("visitorData", vd_.as_str()),
    ] {
        cl.insert(key.to_string(), Value::String(val.to_string()));
    }
    let body = json!({
        "context": {"client": cl},
        "videoId": vid,
        "contentCheckOk": true,
        "racyCheckOk": true
    });
    let text = client()
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("User-Agent", UA)
        .header("X-YouTube-Client-Name", "101")
        .header("X-YouTube-Client-Version", "1.02")
        .header("X-Goog-Visitor-Id", &vd_)
        .header("Origin", "https://www.youtube.com")
        .timeout(Duration::from_secs(10))
        .body(serde_json::to_vec(&body).unwrap())
        .send()
        .map_err(|e| e.to_string())?
        .text()
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn codec(mime: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"codecs="([^"]+)""#).unwrap());
    match re.captures(mime) {
        Some(c) => c[1].split(',').next().unwrap_or("").trim().to_string(),
        None => String::new(),
    }
}

fn fid_of(f: &Value) -> String {
    match f.get("itag") {
        Some(Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => "None".to_string(),
    }
}

/// YouTube's rule: timestamps in the description, the first at 0:00, at least three.
pub fn desc_chapters(text: &str, dur: Option<i64>) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?:^|\s|\()((?:\d{1,2}:)?\d{1,2}:\d{2})(?:\)|\s|$)").unwrap());
    let mut out: Vec<(i64, String)> = vec![];
    for line in text.split('\n') {
        let c = match re.captures(line) {
            Some(c) => c,
            None => continue,
        };
        let m = c.get(1).unwrap();
        let parts: Vec<i64> = m.as_str().split(':').filter_map(|x| x.parse().ok()).collect();
        let t = if parts.len() == 3 {
            parts[0] * 3600 + parts[1] * 60 + parts[2]
        } else if parts.len() == 2 {
            parts[0] * 60 + parts[1]
        } else {
            continue;
        };
        let title: String = format!("{}{}", &line[..m.start()], &line[m.end()..])
            .trim_matches(|c: char| " -–—|:•·()[]\t".contains(c))
            .to_string();
        let in_dur = match dur {
            Some(d) if d > 0 => t < d,
            _ => true,
        };
        if !title.is_empty() && out.last().map_or(true, |l| t > l.0) && in_dur {
            out.push((t, title.chars().take(100).collect()));
        }
    }
    if out.len() >= 3 && out[0].0 == 0 {
        out.into_iter().map(|(s, t)| json!({"start": s, "title": t})).collect()
    } else {
        vec![]
    }
}

pub fn storyboard(d: &Value) -> Option<Value> {
    let spec = k(k(k(d, "storyboards"), "playerStoryboardSpecRenderer"), "spec")
        .as_str()
        .filter(|s| !s.is_empty())?;
    let parts: Vec<&str> = spec.split('|').collect();
    if parts.len() < 2 {
        return None;
    }
    let (base, levels) = (parts[0], &parts[1..]);
    let li = levels.len() - 1;
    let f: Vec<&str> = levels[li].split('#').collect();
    let get = |i: usize| -> &str { f.get(i).copied().unwrap_or("") };
    let w: i64 = get(0).parse().ok()?;
    let h: i64 = get(1).parse().ok()?;
    let count: i64 = get(2).parse().ok()?;
    let cols: i64 = get(3).parse().ok()?;
    let rows: i64 = get(4).parse().ok()?;
    let interval: i64 = if get(5).is_empty() { 0 } else { get(5).parse().ok()? };
    let name = get(6);
    let sigh = get(7);
    let per = cols * rows;
    if per <= 0 || count <= 0 {
        return None;
    }
    let sheets = ((count + per - 1) / per).max(1);
    let url = base.replace("$L", &li.to_string());
    let mut frags = vec![];
    for n in 0..sheets {
        let u = url.replace("$N", &name.replace("$M", &n.to_string()));
        let sep = if u.contains('?') { '&' } else { '?' };
        frags.push(json!({
            "url": format!("{}{}sigh={}", u, sep, sigh),
            "d": if interval != 0 { Some(interval as f64 * per as f64 / 1000.0) } else { None }
        }));
    }
    Some(json!({"w": w, "h": h, "rows": rows, "cols": cols, "frags": frags}))
}

fn add_cap(caps: &mut Vec<Value>, subs: &Subs, vid: &str, key: &str, lang: &str, name: &str, auto: bool, url: &str) {
    subs.lock().unwrap().insert((vid.to_string(), key.to_string()), url.to_string());
    caps.push(json!({"key": key, "lang": lang, "name": name, "auto": auto}));
}

fn cap_name(t: &Value) -> String {
    let n = k(t, "name");
    let simple = ks(n, "simpleText");
    if !simple.is_empty() {
        return simple.to_string();
    }
    let runs: String = n
        .get("runs")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().map(|r| ks(r, "text").to_string()).collect())
        .unwrap_or_default();
    if !runs.is_empty() {
        return runs;
    }
    ks(t, "languageCode").to_string()
}

/// The /api/play answer from a /player response, or None when it holds no direct links.
pub fn build(vid: &str, d: &Value, subs: &Subs) -> Option<Value> {
    if k(k(d, "playabilityStatus"), "status").as_str() != Some("OK") {
        return None;
    }
    let sd = k(d, "streamingData");
    let vd_ = k(d, "videoDetails");
    let empty: Vec<Value> = vec![];
    let fs: Vec<&Value> = sd
        .get("adaptiveFormats")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty)
        .iter()
        .filter(|f| !ks(f, "url").is_empty())
        .collect();
    let auds: Vec<&Value> = fs.iter().filter(|f| ks(f, "mimeType").starts_with("audio")).copied().collect();
    let vids: Vec<&Value> = fs
        .iter()
        .filter(|f| ks(f, "mimeType").starts_with("video") && ki(f, "height") > 0)
        .copied()
        .collect();
    if auds.is_empty() || vids.is_empty() {
        return None;
    }
    // audio: one per language, the original first; m4a and higher bitrate win
    let mut by: Vec<(String, (bool, i64), &Value, &Value)> = vec![];
    for f in &auds {
        let tr = k(f, "audioTrack");
        let id = tr.get("id").and_then(|x| x.as_str()).unwrap_or("und");
        let lang = id.split('.').next().unwrap_or("und").to_string();
        let rank = (ks(f, "mimeType").contains("mp4"), ki(f, "bitrate"));
        match by.iter_mut().find(|e| e.0 == lang) {
            Some(e) => {
                if rank > e.1 {
                    e.1 = rank;
                    e.2 = f;
                    e.3 = tr;
                }
            }
            None => by.push((lang, rank, f, tr)),
        }
    }
    static ORI: OnceLock<Regex> = OnceLock::new();
    let ori = ORI.get_or_init(|| Regex::new(r"(?i)\s*\(?original\)?").unwrap());
    let mut audios: Vec<Value> = vec![];
    for (lang, _rank, f, tr) in &by {
        let name = tr
            .get("displayName")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(lang.as_str())
            .to_string();
        let cleaned = ori.replace_all(&name, "").trim().to_string();
        let clean = if cleaned.is_empty() { lang.clone() } else { cleaned };
        let orig = name.to_lowercase().contains("original")
            || truthy(k(tr, "audioIsDefault"))
            || by.len() == 1;
        audios.push(json!({
            "lang": lang,
            "name": clean,
            "original": orig,
            "url": ks(f, "url"),
            "fid": fid_of(f)
        }));
    }
    audios.sort_by_key(|a| !a["original"].as_bool().unwrap_or(false));
    let language: Option<String> = audios
        .iter()
        .find(|a| a["original"].as_bool() == Some(true) && a["lang"].as_str() != Some("und"))
        .and_then(|a| a["lang"].as_str().map(|s| s.to_string()));

    let vrank = |f: &Value| -> (i32, f64, i64) {
        let c = codec(ks(f, "mimeType"));
        let h = ki(f, "height");
        let pref = if c.starts_with("avc1") && h <= 1080 {
            3
        } else if c.starts_with("vp9") || c.starts_with("vp09") {
            2
        } else if c.starts_with("av01") {
            1
        } else {
            0
        };
        (pref, kf(f, "fps"), ki(f, "bitrate"))
    };
    let mut bh: BTreeMap<i64, &Value> = BTreeMap::new();
    for f in &vids {
        let h = ki(f, "height");
        match bh.get(&h) {
            Some(old) if vrank(f) <= vrank(old) => {}
            _ => {
                bh.insert(h, f);
            }
        }
    }
    let qualities: Vec<Value> = bh
        .iter()
        .rev()
        .map(|(h, f)| {
            json!({
                "h": h,
                "fps": f.get("fps").cloned().unwrap_or(Value::Null),
                "codec": codec(ks(f, "mimeType")).split('.').next().unwrap_or("").to_string(),
                "url": ks(f, "url"),
                "fid": fid_of(f)
            })
        })
        .collect();
    let muxed: Vec<&Value> = sd
        .get("formats")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter(|f| !ks(f, "url").is_empty()).collect())
        .unwrap_or_default();
    let bm: Option<String> = muxed
        .iter()
        .max_by_key(|f| ki(f, "height"))
        .map(|f| ks(f, "url").to_string());

    // captions: human tracks, then the original-language auto track, then English auto-translated
    let mut caps: Vec<Value> = vec![];
    let tracks: &Vec<Value> = k(k(k(d, "captions"), "playerCaptionsTracklistRenderer"), "captionTracks")
        .as_array()
        .unwrap_or(&empty);
    static DASH: OnceLock<Regex> = OnceLock::new();
    let dash = DASH.get_or_init(|| Regex::new(r"\s*-\s*.*$").unwrap());
    static AUTO: OnceLock<Regex> = OnceLock::new();
    let auto_re = AUTO.get_or_init(|| Regex::new(r"\s*\(auto-generated\)").unwrap());
    for t in tracks {
        if k(t, "kind").as_str() != Some("asr") {
            let lc = ks(t, "languageCode");
            let nm = dash.replace(&cap_name(t), "").to_string();
            add_cap(&mut caps, subs, vid, &format!("s-{}", lc), lc, &nm, false, &format!("{}&fmt=vtt", ks(t, "baseUrl")));
        }
    }
    let asrs: Vec<&Value> = tracks.iter().filter(|t| k(t, "kind").as_str() == Some("asr")).collect();
    for asr in &asrs {
        let lc = ks(asr, "languageCode");
        if !caps.iter().any(|c| c["lang"].as_str() == Some(lc)) {
            let nm = format!("{} (auto)", auto_re.replace(&cap_name(asr), ""));
            add_cap(&mut caps, subs, vid, &format!("a-{}", lc), lc, &nm, true, &format!("{}&fmt=vtt", ks(asr, "baseUrl")));
        }
    }
    if !asrs.is_empty() && !caps.iter().any(|c| c["lang"].as_str().map_or(false, |l| l.starts_with("en"))) {
        let url = format!("{}&fmt=vtt&tlang=en", ks(asrs[0], "baseUrl"));
        add_cap(&mut caps, subs, vid, "a-en", "en", "English (auto-translated)", true, &url);
    }
    let base = |l: &str| l.split('-').next().unwrap_or("").to_string();
    let lang_base = base(language.as_deref().unwrap_or(""));
    caps.sort_by(|a, b| {
        let al = a["lang"].as_str().unwrap_or("");
        let bl = b["lang"].as_str().unwrap_or("");
        (
            base(al) != lang_base,
            base(al) != "en",
            a["auto"].as_bool().unwrap_or(false),
            a["name"].as_str().unwrap_or("").to_string(),
        )
            .cmp(&(
                base(bl) != lang_base,
                base(bl) != "en",
                b["auto"].as_bool().unwrap_or(false),
                b["name"].as_str().unwrap_or("").to_string(),
            ))
    });

    let dur_raw = match vd_.get("lengthSeconds") {
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(0),
        Some(v) => v.as_i64().unwrap_or(0),
        None => 0,
    };
    let dur = if dur_raw > 0 { Some(dur_raw) } else { None };
    let mf = k(k(d, "microformat"), "playerMicroformatRenderer");
    let upd = {
        let a = ks(mf, "uploadDate");
        let b = ks(mf, "publishDate");
        let s = if !a.is_empty() { a } else { b };
        let s: String = s.chars().take(10).collect();
        s.replace('-', "")
    };
    let views = match vd_.get("viewCount") {
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(0),
        Some(v) => v.as_i64().unwrap_or(0),
        None => 0,
    };
    let desc = ks(vd_, "shortDescription");
    let tags: Vec<Value> = vd_
        .get("keywords")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().take(15).cloned().collect())
        .unwrap_or_default();
    let cat = ks(mf, "category");
    let categories = if cat.is_empty() { Value::Null } else { json!([cat]) };
    Some(json!({
        "mode": "direct",
        "hls": {"video": [], "audio": null},
        "qualities": qualities,
        "audios": audios,
        "muxed": bm,
        "captions": caps,
        "storyboard": storyboard(d),
        "duration": dur,
        "title": vd_.get("title").cloned().unwrap_or(Value::Null),
        "language": language,
        "description": desc.chars().take(5000).collect::<String>(),
        "channel_id": vd_.get("channelId").cloned().unwrap_or(Value::Null),
        "channel": vd_.get("author").cloned().unwrap_or(Value::Null),
        "chapters": desc_chapters(desc, dur),
        "likes": null,
        "views": if views > 0 { Some(views) } else { None },
        "comments": null,
        "tags": tags,
        "heatmap": [],
        "categories": categories,
        "upload_date": if upd.is_empty() { Value::Null } else { json!(upd) },
        "fast": true
    }))
}
