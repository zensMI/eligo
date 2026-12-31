//! YouTube's own web API (InnerTube), no key: comments with replies, channel pages, suggestions,
//! RSS feeds of followed creators, playlist import.
//! Ported from Genretube app/yt.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::{client, hms, https, k, ki, now, num, path as jpath, txt, walk_vec, UA};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn cache() -> &'static Mutex<HashMap<String, (f64, Value)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached<F: FnOnce() -> Value>(key: &str, ttl: f64, f: F) -> Value {
    {
        let c = cache().lock().unwrap();
        if let Some((t, v)) = c.get(key) {
            if now() - t < ttl {
                return v.clone();
            }
        }
    }
    let out = f();
    let mut c = cache().lock().unwrap();
    c.insert(key.to_string(), (now(), out.clone()));
    if c.len() > 800 {
        let mut ks: Vec<(f64, String)> = c.iter().map(|(k, v)| (v.0, k.clone())).collect();
        ks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, k) in ks.into_iter().take(100) {
            c.remove(&k);
        }
    }
    out
}

/// Marks the thread's YouTube calls as the ones a person is waiting for.
/// Kept for parity with the Python server's request handlers; no-op here.
pub struct Foreground;
pub fn foreground() -> Foreground {
    Foreground
}

fn it(ep: &str, body: Value, timeout: u64) -> Result<Value, String> {
    let mut full = serde_json::Map::new();
    full.insert(
        "context".to_string(),
        json!({"client": {"clientName": "WEB", "clientVersion": "2.20251201.01.00", "hl": "en", "gl": "US"}}),
    );
    if let Value::Object(o) = body {
        for (k, v) in o {
            full.insert(k, v);
        }
    }
    let data = serde_json::to_vec(&Value::Object(full)).map_err(|e| e.to_string())?;
    let resp = client()
        .post(format!("https://www.youtube.com/youtubei/v1/{}?prettyPrint=false", ep))
        .header("Content-Type", "application/json")
        .header("User-Agent", UA)
        .header("Accept-Encoding", "gzip")
        .timeout(Duration::from_secs(timeout))
        .body(data)
        .send()
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().map_err(|e| e.to_string())?;
    if status.as_u16() >= 400 {
        return Err(format!("HTTP {} from youtubei/{}", status.as_u16(), ep));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn g<'a>(o: &'a Value, keys: &[&str]) -> &'a Value {
    jpath(o, keys)
}

fn hms_txt(v: &Value) -> Option<i64> {
    hms(&txt(v))
}

// ---------------- comments ----------------
fn thread_tokens(vid: &str) -> Result<Option<String>, String> {
    let d = it("next", json!({"videoId": vid}), 12)?;
    let sec: Vec<&Value> = walk_vec(&d, "itemSectionRenderer")
        .into_iter()
        .filter(|s| k(s, "sectionIdentifier").as_str() == Some("comment-item-section"))
        .collect();
    let out: Vec<&Value> = if sec.is_empty() { vec![] } else { sec.iter().flat_map(|s| walk_vec(s, "continuationCommand")).collect() };
    Ok(out.first().and_then(|c| c.get("token")).and_then(|t| t.as_str()).map(|s| s.to_string()))
}

fn parse_comments(d: &Value) -> (Vec<Value>, Option<String>, Option<Value>) {
    let mut ents: HashMap<String, &Value> = HashMap::new();
    if let Some(muts) = g(d, &["frameworkUpdates", "entityBatchUpdate", "mutations"]).as_array() {
        for m in muts {
            let p = k(m, "payload");
            if let Some(o) = p.as_object() {
                for (_kk, v) in o {
                    let key = k(m, "entityKey")
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .or_else(|| v.get("key").and_then(|x| x.as_str()).map(|s| s.to_string()));
                    if let Some(key) = key {
                        ents.insert(key, v);
                    }
                }
            }
        }
    }
    let mut items: Vec<&Value> = vec![];
    if let Some(ep) = d.get("onResponseReceivedEndpoints").and_then(|v| v.as_array()) {
        for a in ep {
            for key in ["reloadContinuationItemsCommand", "appendContinuationItemsAction"] {
                if let Some(arr) = g(a, &[key, "continuationItems"]).as_array() {
                    items.extend(arr.iter());
                }
            }
        }
    }
    let mut out = vec![];
    let mut nxt: Option<String> = None;
    let mut header: Option<Value> = None;
    for item in items {
        if let Some(h) = item.get("commentsHeaderRenderer") {
            let mut sorts = vec![];
            if let Some(arr) = g(h, &["sortMenu", "sortFilterSubMenuRenderer", "subMenuItems"]).as_array() {
                for s in arr {
                    sorts.push(json!({
                        "name": s.get("title").cloned().unwrap_or(Value::Null),
                        "token": g(s, &["serviceEndpoint", "continuationCommand", "token"]).as_str(),
                        "on": crate::util::truthy(k(s, "selected")),
                    }));
                }
            }
            header = Some(json!({
                "count": txt(k(h, "countText")).replace(" Comments", "").replace(" Comment", ""),
                "sorts": sorts
            }));
            continue;
        }
        if let Some(c) = item.get("continuationItemRenderer") {
            let t = g(c, &["continuationEndpoint", "continuationCommand", "token"])
                .as_str()
                .or_else(|| g(c, &["button", "buttonRenderer", "command", "continuationCommand", "token"]).as_str())
                .map(|s| s.to_string());
            if t.is_some() {
                nxt = t;
            }
            continue;
        }
        let th = item.get("commentThreadRenderer");
        let vm = match th {
            Some(th) => g(th, &["commentViewModel", "commentViewModel"]).as_object().map(|_| g(th, &["commentViewModel", "commentViewModel"])),
            None => None,
        }
        .or_else(|| item.get("commentViewModel"));
        let vm = match vm {
            Some(vm) if vm.is_object() => vm,
            _ => continue,
        };
        let ce = ents.get(k(vm, "commentKey").as_str().unwrap_or("")).copied().unwrap_or(&Value::Null);
        let st = ents.get(k(vm, "toolbarStateKey").as_str().unwrap_or("")).copied().unwrap_or(&Value::Null);
        let empty = Value::Object(Default::default());
        let pr = ce.get("properties").unwrap_or(&empty);
        let au = ce.get("author").unwrap_or(&empty);
        let tb = ce.get("toolbar").unwrap_or(&empty);
        let rt: Option<String> = if let Some(th) = th {
            let replies = g(th, &["replies"]).clone();
            let ccs: Vec<&Value> = walk_vec(&replies, "continuationCommand");
            ccs.first().and_then(|c| c.get("token")).and_then(|t| t.as_str()).map(|s| s.to_string())
        } else {
            None
        };
        let like_txt = k(tb, "likeCountNotliked");
        out.push(json!({
            "id": pr.get("commentId").cloned().or_else(|| vm.get("commentId").cloned()).unwrap_or(Value::Null),
            "u": txt(k(au, "displayName")),
            "cid": au.get("channelId").cloned().unwrap_or(Value::Null),
            "av": au.get("avatarThumbnailUrl").cloned().unwrap_or(Value::Null),
            "verified": crate::util::truthy(k(au, "isVerified")),
            "creator": crate::util::truthy(k(au, "isCreator")),
            "artist": crate::util::truthy(k(au, "isArtist")),
            "x": g(pr, &["content", "content"]).as_str().unwrap_or(""),
            "ago": pr.get("publishedTime").and_then(|x| x.as_str()).unwrap_or(""),
            "likes": num(&txt(like_txt)).unwrap_or(0),
            "likesText": txt(like_txt).trim(),
            "replies": num(&txt(k(tb, "replyCount"))).unwrap_or(0),
            "hearted": k(st, "heartState").as_str() == Some("TOOLBAR_HEART_STATE_HEARTED"),
            "heartBy": k(tb, "heartActiveTooltip").as_str().unwrap_or("").replace("❤ by ", ""),
            "pinned": vm.get("pinnedText").and_then(|x| x.as_str()).unwrap_or(""),
            "rtok": rt,
        }));
    }
    (out, nxt, header)
}

/// One page (20) of comment threads, or of replies when token is a replies token.
pub fn comments(vid: &str, token: Option<&str>) -> Value {
    let key = format!("c|{}|{}", vid, token.unwrap_or(""));
    cached(&key, 900.0, || {
        let t = match token {
            Some(t) if !t.is_empty() => Some(t.to_string()),
            _ => thread_tokens(vid).unwrap_or(None),
        };
        let t = match t {
            Some(t) => t,
            None => return json!({"list": [], "next": null, "off": true}),
        };
        let d = match it("next", json!({"continuation": t}), 12) {
            Ok(d) => d,
            Err(_) => return json!({"list": [], "next": null, "off": true}),
        };
        let (lst, nxt, hd) = parse_comments(&d);
        let mut out = serde_json::Map::new();
        out.insert("list".into(), json!(lst));
        out.insert("next".into(), json!(nxt));
        if let Some(h) = hd {
            out.insert("count".into(), k(&h, "count").clone());
            out.insert("sorts".into(), k(&h, "sorts").clone());
        }
        Value::Object(out)
    })
}

// ---------------- channels ----------------
fn lockup(l: &Value, ch: Option<&str>, cid: Option<&str>) -> Value {
    let md = g(l, &["metadata", "lockupMetadataViewModel"]);
    let mut parts: Vec<String> = vec![];
    if let Some(rows) = g(md, &["metadata", "contentMetadataViewModel", "metadataRows"]).as_array() {
        for r in rows {
            if let Some(ps) = r.get("metadataParts").and_then(|v| v.as_array()) {
                for p in ps {
                    parts.push(txt(k(p, "text")));
                }
            }
        }
    }
    let badge: String = walk_vec(l.get("contentImage").unwrap_or(&Value::Null), "thumbnailBadgeViewModel")
        .into_iter()
        .filter_map(|b| b.get("text").map(txt))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let vid = l.get("contentId").cloned().unwrap_or(Value::Null);
    let mut ch = ch.map(|s| s.to_string());
    let mut cid = cid.map(|s| s.to_string());
    if cid.is_none() {
        static NUM_ONLY: OnceLock<Regex> = OnceLock::new();
        let re = NUM_ONLY.get_or_init(|| Regex::new(r"^[\d:]+$").unwrap());
        let be = walk_vec(md, "browseEndpoint")
            .into_iter()
            .find(|b| k(b, "browseId").as_str().map_or(false, |s| s.starts_with("UC")));
        if let Some(be) = be {
            cid = be.get("browseId").and_then(|v| v.as_str()).map(|s| s.to_string());
            if ch.is_none() {
                ch = parts
                    .iter()
                    .find(|p| !p.is_empty() && !p.contains("view") && !p.contains("ago") && !re.is_match(p))
                    .cloned();
            }
        }
    }
    let badge_for_dur = badge.clone();
    json!({
        "id": vid,
        "t": txt(k(md, "title")),
        "ch": ch,
        "cid": cid,
        "dur": if badge_for_dur.contains(':') { hms(&badge_for_dur) } else { None },
        "views": parts.iter().find(|p| p.to_lowercase().contains("view")).and_then(|p| num(p)),
        "ago": parts.iter().find(|p| p.to_lowercase().contains("ago") || p.to_lowercase().contains("streamed")).cloned().unwrap_or_default(),
    })
}

fn video_renderer(v: &Value, ch: Option<&str>, cid: Option<&str>) -> Value {
    let own = {
        let a = g(v, &["ownerText", "runs"]);
        let from_own = a.as_array().and_then(|r| r.first()).cloned();
        let from_long = g(v, &["longBylineText", "runs"]).as_array().and_then(|r| r.first()).cloned();
        from_own.or(from_long).unwrap_or_else(|| json!({}))
    };
    let be = g(&own, &["navigationEndpoint", "browseEndpoint"]);
    let empty = vec![];
    let th = g(v, &["channelThumbnailSupportedRenderers", "channelThumbnailWithLinkRenderer", "thumbnail", "thumbnails"])
        .as_array()
        .unwrap_or(&empty);
    let snip1: String = v
        .get("detailedMetadataSnippets")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().map(|s| txt(k(s, "snippetText"))).collect::<String>())
        .unwrap_or_default();
    let snip: String = snip1.chars().take(220).collect();
    let snip = if snip.is_empty() {
        txt(v.get("descriptionSnippet").unwrap_or(&Value::Null)).chars().take(220).collect()
    } else {
        snip
    };
    json!({
        "id": v.get("videoId").cloned().unwrap_or(Value::Null),
        "t": txt(v.get("title").unwrap_or(&Value::Null)),
        "ch": own.get("text").and_then(|x| x.as_str()).or(ch),
        "cid": be.get("browseId").and_then(|x| x.as_str()).or(cid),
        "handle": k(be, "canonicalBaseUrl").as_str().unwrap_or("").trim_start_matches('/'),
        "av": th.last().and_then(|t| t.get("url")).and_then(|u| u.as_str()).map(https),
        "dur": hms_txt(v.get("lengthText").unwrap_or(&Value::Null)),
        "views": num(&txt(v.get("viewCountText").unwrap_or(&Value::Null))),
        "ago": txt(v.get("publishedTimeText").unwrap_or(&Value::Null)),
        "snip": snip,
    })
}

fn header_of(d: &Value, cid: &str) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    out.insert("id".into(), json!(cid));
    let md = k(d, "metadata").get("channelMetadataRenderer").unwrap_or(&Value::Null);
    let ph = g(d, &["header", "pageHeaderRenderer", "content", "pageHeaderViewModel"]);
    if ph.is_object() && !ph.is_null() {
        out.insert("name".into(), json!(txt(g(ph, &["title", "dynamicTextViewModel", "text"]))));
        let empty = vec![];
        let srcs = g(ph, &["image", "decoratedAvatarViewModel", "avatar", "avatarViewModel", "image", "sources"])
            .as_array()
            .unwrap_or(&empty);
        out.insert(
            "av".into(),
            srcs.last().and_then(|s| s.get("url")).cloned().unwrap_or(Value::Null),
        );
        let mut parts: Vec<String> = vec![];
        if let Some(rows) = g(ph, &["metadata", "contentMetadataViewModel", "metadataRows"]).as_array() {
            for r in rows {
                if let Some(ps) = r.get("metadataParts").and_then(|v| v.as_array()) {
                    for p in ps {
                        parts.push(txt(k(p, "text")));
                    }
                }
            }
        }
        out.insert(
            "handle".into(),
            parts.iter().find(|p| p.starts_with('@')).cloned().map(Value::String).unwrap_or(Value::Null),
        );
        out.insert(
            "subs".into(),
            parts.iter().find(|p| p.contains("subscriber")).and_then(|p| num(p)).map(|n| json!(n)).unwrap_or(Value::Null),
        );
        {
            static VID: OnceLock<Regex> = OnceLock::new();
            let re = VID.get_or_init(|| Regex::new(r"\bvideos?\b").unwrap());
            out.insert(
                "nv".into(),
                parts.iter().find(|p| re.is_match(p)).and_then(|p| num(p)).map(|n| json!(n)).unwrap_or(Value::Null),
            );
        }
        let bs = g(ph, &["banner", "imageBannerViewModel", "image", "sources"]).as_array().unwrap_or(&empty);
        out.insert(
            "banner".into(),
            bs.last().and_then(|s| s.get("url")).cloned().unwrap_or(Value::Null),
        );
        let title_json = serde_json::to_string(g(ph, &["title"])).unwrap_or_default();
        out.insert("verified".into(), json!(title_json.contains("Verified")));
        out.insert(
            "links".into(),
            json!(txt(g(ph, &["attribution", "attributionViewModel", "text"])).trim()),
        );
    } else {
        let c4 = g(d, &["header", "c4TabbedHeaderRenderer"]);
        out.insert("name".into(), c4.get("title").cloned().unwrap_or(Value::Null));
        let empty = vec![];
        let th = g(c4, &["avatar", "thumbnails"]).as_array().unwrap_or(&empty);
        out.insert("av".into(), th.last().and_then(|t| t.get("url")).cloned().unwrap_or(Value::Null));
        out.insert(
            "subs".into(),
            num(&txt(c4.get("subscriberCountText").unwrap_or(&Value::Null))).map(|n| json!(n)).unwrap_or(Value::Null),
        );
        let bn = g(c4, &["banner", "thumbnails"]).as_array().unwrap_or(&empty);
        out.insert("banner".into(), bn.last().and_then(|t| t.get("url")).cloned().unwrap_or(Value::Null));
    }
    // name fallback
    let name_empty = out.get("name").map_or(true, |v| !crate::util::truthy(v));
    if name_empty {
        out.insert("name".into(), md.get("title").cloned().unwrap_or(Value::Null));
    }
    let av_empty = out.get("av").map_or(true, |v| !crate::util::truthy(v));
    if av_empty {
        let empty = vec![];
        let th = g(md, &["avatar", "thumbnails"]).as_array().unwrap_or(&empty);
        out.insert("av".into(), th.last().and_then(|t| t.get("url")).cloned().unwrap_or(Value::Null));
    }
    out.insert("desc".into(), json!(md.get("description").and_then(|x| x.as_str()).unwrap_or("")));
    out.insert("url".into(), json!(md.get("vanityChannelUrl").and_then(|x| x.as_str()).unwrap_or("")));
    for key in ["av", "banner"] {
        let cur = out.get(key).and_then(|v| v.as_str()).map(https);
        match cur {
            Some(s) if !s.is_empty() => {
                out.insert(key.into(), json!(s));
            }
            _ => {
                out.insert(key.into(), Value::Null);
            }
        }
    }
    out
}

fn grid(d: &Value, ch: Option<&str>, cid: Option<&str>) -> (Vec<Value>, Option<String>) {
    let mut vids: Vec<Value> = walk_vec(d, "lockupViewModel")
        .into_iter()
        .filter(|l| k(l, "contentType").as_str() == Some("LOCKUP_CONTENT_TYPE_VIDEO"))
        .map(|l| lockup(l, ch, cid))
        .collect();
    for v in walk_vec(d, "videoRenderer") {
        vids.push(video_renderer(v, ch, cid));
    }
    let mut nxt = None;
    for c in walk_vec(d, "continuationItemRenderer") {
        if nxt.is_none() {
            nxt = g(c, &["continuationEndpoint", "continuationCommand", "token"]).as_str().map(|s| s.to_string());
        }
    }
    (vids.into_iter().filter(|v| crate::util::truthy(k(v, "id"))).collect(), nxt)
}

/// Header (avatar, banner, subscribers, about) + first page of uploads, with Latest/Popular/Oldest tokens.
pub fn channel(cid: &str) -> Value {
    cached(&format!("ch|{}", cid), 1800.0, || {
        let d = match it("browse", json!({"browseId": cid, "params": "EgZ2aWRlb3PyBgQKAjoA"}), 12) {
            Ok(d) => d,
            Err(_) => return json!({}),
        };
        let mut h = header_of(&d, cid);
        let name = h.get("name").and_then(|v| v.as_str()).map(|s| s.to_string());
        let (vids, nxt) = grid(&d, name.as_deref(), Some(cid));
        let mut sorts = serde_json::Map::new();
        for c in walk_vec(&d, "chipViewModel") {
            let t = g(c, &["tapCommand", "innertubeCommand", "continuationCommand", "token"]).as_str();
            if let (Some(text), Some(tok)) = (k(c, "text").as_str(), t) {
                if !text.is_empty() && !tok.is_empty() {
                    sorts.insert(text.to_lowercase(), json!(tok));
                }
            }
        }
        h.insert("videos".into(), json!(vids));
        h.insert("next".into(), json!(nxt));
        h.insert("sorts".into(), Value::Object(sorts));
        Value::Object(h)
    })
}

pub fn channel_more(cid: &str, token: &str) -> Value {
    cached(&format!("chm|{}|{}", cid, token), 1800.0, || {
        let d = match it("browse", json!({"continuation": token}), 12) {
            Ok(d) => d,
            Err(_) => return json!({"videos": [], "next": null}),
        };
        let (vids, nxt) = grid(&d, None, Some(cid));
        json!({"videos": vids, "next": nxt})
    })
}

pub fn channel_search(cid: &str, q: &str) -> Value {
    cached(&format!("chs|{}|{}", cid, q.to_lowercase()), 1800.0, || {
        let d = match it("browse", json!({"browseId": cid, "params": "EgZzZWFyY2jyBgQKAloA", "query": q}), 12) {
            Ok(d) => d,
            Err(_) => return json!({"videos": []}),
        };
        let (vids, _) = grid(&d, None, Some(cid));
        json!({"videos": vids})
    })
}

// ---------------- search filters ----------------
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = vec![];
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        out.push(b | if n != 0 { 0x80 } else { 0 });
        if n == 0 {
            return out;
        }
    }
}

/// YouTube's search filter blob (the sp= value), built from its protobuf fields.
pub fn search_params(sort: &str, date: &str, length: &str, kind: &str) -> String {
    let sort_v = match sort {
        "date" => 2,
        "views" => 3,
        "rating" => 1,
        _ => 0,
    };
    let date_v = match date {
        "hour" => 1,
        "today" => 2,
        "week" => 3,
        "month" => 4,
        "year" => 5,
        _ => 0,
    };
    let len_v = match length {
        "short" => 1,
        "long" => 2,
        "medium" => 3,
        _ => 0,
    };
    let kind_v = match kind {
        "channel" => 2,
        "playlist" => 3,
        _ => 1,
    };
    let mut f: Vec<u8> = vec![];
    if date_v != 0 {
        f.push(0x08);
        f.extend(varint(date_v));
    }
    f.push(0x10);
    f.extend(varint(kind_v));
    if len_v != 0 {
        f.push(0x18);
        f.extend(varint(len_v));
    }
    let mut top: Vec<u8> = vec![];
    if sort_v != 0 {
        top.push(0x08);
        top.extend(varint(sort_v));
    }
    top.push(0x12);
    top.extend(varint(f.len() as u64));
    top.extend(f);
    base64::engine::general_purpose::STANDARD.encode(top)
}

/// Video results with avatars, views, age and snippet; token pages further.
pub fn search_page(q: &str, sort: &str, date: &str, length: &str, token: Option<&str>) -> Value {
    let key = format!("s|{}|{}|{}|{}|{}", q.to_lowercase(), sort, date, length, token.unwrap_or(""));
    cached(&key, 1200.0, || {
        let body = match token {
            Some(t) if !t.is_empty() => json!({"continuation": t}),
            _ => json!({"query": q, "params": search_params(sort, date, length, "")}),
        };
        let d = match it("search", body, 12) {
            Ok(d) => d,
            Err(_) => return json!({"videos": [], "next": null}),
        };
        let vs: Vec<Value> = walk_vec(&d, "videoRenderer").into_iter().map(|v| video_renderer(v, None, None)).collect();
        let nxt = walk_vec(&d, "continuationCommand")
            .first()
            .and_then(|c| c.get("token"))
            .and_then(|t| t.as_str())
            .map(|s| s.to_string());
        json!({"videos": vs.into_iter().filter(|v| crate::util::truthy(k(v, "id"))).collect::<Vec<_>>(), "next": nxt})
    })
}

pub fn suggest(q: &str) -> Value {
    cached(&format!("sg|{}", q.to_lowercase()), 3600.0, || {
        let u = format!(
            "https://suggestqueries-clients6.youtube.com/complete/search?client=youtube&ds=yt&hl=en&gl=us&q={}",
            percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)
        );
        let text = match client()
            .get(&u)
            .header("User-Agent", UA)
            .timeout(Duration::from_secs(6))
            .send()
            .and_then(|r| r.text())
        {
            Ok(t) => t,
            Err(_) => return json!([]),
        };
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"(?s)\((.*)\)\s*$").unwrap());
        let arr: Value = re
            .captures(&text)
            .and_then(|c| serde_json::from_str(&c[1]).ok())
            .unwrap_or_else(|| json!([]));
        let items = arr.get(1).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let out: Vec<String> = items
            .iter()
            .filter_map(|x| x.get(0).and_then(|v| v.as_str()).map(|s| s.to_string()))
            .take(10)
            .collect();
        json!(out)
    })
}

// ---------------- follow feed (RSS) ----------------
fn xml_text(s: &str) -> String {
    let mut out = s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#39;", "'");
    out = out.replace("&amp;", "&");
    out
}

fn rss(cid: &str) -> Value {
    cached(&format!("rss|{}", cid), 900.0, || {
        let u = format!("https://www.youtube.com/feeds/videos.xml?channel_id={}", cid);
        let body = match client().get(&u).header("User-Agent", UA).timeout(Duration::from_secs(10)).send().and_then(|r| r.text()) {
            Ok(t) => t,
            Err(_) => return json!([]),
        };
        let ch_title = Regex::new(r"<title>(.*?)</title>")
            .ok()
            .and_then(|re| re.captures(&body))
            .map(|c| xml_text(&c[1]))
            .unwrap_or_default();
        let entry_re = Regex::new(r"(?s)<entry>(.*?)</entry>").unwrap();
        let tag_re = |name: &str| Regex::new(&format!(r"(?s)<{}>(.*?)</{}>", regex::escape(name), regex::escape(name))).unwrap();
        let vid_re = tag_re("yt:videoId");
        let t_re = tag_re("title");
        let pub_re = tag_re("published");
        let link_re = Regex::new(r#"<link[^>]*href="([^"]*)""#).unwrap();
        let views_re = Regex::new(r#"<media:statistics[^>]*views="(\d+)""#).unwrap();
        let mut out = vec![];
        for c in entry_re.captures_iter(&body) {
            let e = &c[1];
            let link = link_re.captures(e).map(|m| m[1].to_string()).unwrap_or_default();
            if link.contains("/shorts/") {
                continue;
            }
            let get = |re: &Regex| re.captures(e).map(|m| xml_text(&m[1])).unwrap_or_default();
            out.push(json!({
                "id": get(&vid_re),
                "t": get(&t_re),
                "ch": ch_title,
                "cid": cid,
                "pub": get(&pub_re),
                "views": views_re.captures(e).and_then(|m| m[1].parse::<i64>().ok()),
            }));
        }
        json!(out)
    })
}

pub fn feed_safe(cids: &[String]) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    for c in cids.iter().take(150) {
        if let Value::Array(a) = rss(c) {
            out.extend(a);
        }
    }
    out.sort_by(|a, b| k(b, "pub").as_str().unwrap_or("").cmp(k(a, "pub").as_str().unwrap_or("")));
    out
}

// ---------------- playlist import ----------------
pub fn playlist(url_in: &str) -> Result<Value, String> {
    static RE1: OnceLock<Regex> = OnceLock::new();
    static RE2: OnceLock<Regex> = OnceLock::new();
    let re1 = RE1.get_or_init(|| Regex::new(r"[?&]list=([\w-]+)").unwrap());
    let re2 = RE2.get_or_init(|| Regex::new(r"^(PL[\w-]+|UU[\w-]+|OL[\w-]+|FL[\w-]+)$").unwrap());
    let pid = re1
        .captures(url_in)
        .map(|c| c[1].to_string())
        .or_else(|| re2.captures(url_in.trim()).map(|c| c[1].to_string()))
        .ok_or_else(|| "That is not a YouTube playlist link".to_string())?;
    let pid2 = pid.clone();
    Ok(cached(&format!("pl|{}", pid), 600.0, move || {
        let d = match it("browse", json!({"browseId": format!("VL{}", pid2)}), 12) {
            Ok(d) => d,
            Err(_) => return json!({"title": "Imported playlist", "id": pid2, "videos": []}),
        };
        let title = {
            let a = g(&d, &["header", "pageHeaderRenderer", "pageTitle"]);
            let t = txt(a);
            if !t.is_empty() {
                t
            } else {
                let b = g(&d, &["metadata", "playlistMetadataRenderer", "title"]).as_str().unwrap_or("");
                if b.is_empty() { "Imported playlist".to_string() } else { b.to_string() }
            }
        };
        let mut vids: Vec<Value> = walk_vec(&d, "lockupViewModel")
            .into_iter()
            .filter(|l| k(l, "contentType").as_str() == Some("LOCKUP_CONTENT_TYPE_VIDEO"))
            .map(|l| lockup(l, None, None))
            .collect();
        let collect_playlist_videos = |vids: &mut Vec<Value>, src: &Value| {
            for v in walk_vec(src, "playlistVideoRenderer") {
                let own = g(v, &["shortBylineText", "runs"]).as_array().and_then(|r| r.first()).cloned().unwrap_or_else(|| json!({}));
                let dur = {
                    let n = ki(v, "lengthSeconds");
                    if n > 0 { Some(n) } else { hms_txt(v.get("lengthText").unwrap_or(&Value::Null)) }
                };
                vids.push(json!({
                    "id": v.get("videoId").cloned().unwrap_or(Value::Null),
                    "t": txt(v.get("title").unwrap_or(&Value::Null)),
                    "ch": own.get("text").cloned().unwrap_or(Value::Null),
                    "cid": g(&own, &["navigationEndpoint", "browseEndpoint", "browseId"]).as_str(),
                    "dur": dur,
                }));
            }
        };
        collect_playlist_videos(&mut vids, &d);
        let mut tok = walk_vec(&d, "continuationCommand").first().and_then(|c| c.get("token")).and_then(|t| t.as_str()).map(|s| s.to_string());
        let mut pages = 0;
        while let Some(t) = tok.clone() {
            if pages >= 15 {
                break;
            }
            pages += 1;
            let c = match it("browse", json!({"continuation": t}), 12) {
                Ok(c) => c,
                Err(_) => break,
            };
            for l in walk_vec(&c, "lockupViewModel") {
                if k(l, "contentType").as_str() == Some("LOCKUP_CONTENT_TYPE_VIDEO") {
                    vids.push(lockup(l, None, None));
                }
            }
            collect_playlist_videos(&mut vids, &c);
            tok = walk_vec(&c, "continuationCommand").first().and_then(|c| c.get("token")).and_then(|t| t.as_str()).map(|s| s.to_string());
        }
        json!({"title": title, "id": pid2, "videos": vids.into_iter().filter(|v| crate::util::truthy(k(v, "id"))).collect::<Vec<_>>()})
    }))
}

pub fn channels_meta(cids: &[String]) -> Value {
    let ids: Vec<String> = cids.iter().take(40).cloned().collect();
    let res = crate::util::par_map(ids, |c| {
        let h = channel(&c);
        if h.as_object().map_or(true, |o| o.is_empty()) {
            return (c, None);
        }
        let mut m = serde_json::Map::new();
        for key in ["av", "subs", "handle", "name", "verified"] {
            m.insert(key.into(), h.get(key).cloned().unwrap_or(Value::Null));
        }
        (c, Some(Value::Object(m)))
    });
    let mut out = serde_json::Map::new();
    for (c, m) in res {
        if let Some(m) = m {
            out.insert(c, m);
        }
    }
    Value::Object(out)
}

/// Channels for a search, with avatar, subscribers, handle, video count and description.
pub fn channel_results(q: &str) -> Value {
    cached(&format!("cr|{}", q.to_lowercase()), 1800.0, || {
        let d = match it("search", json!({"query": q, "params": "EgIQAg=="}), 12) {
            Ok(d) => d,
            Err(_) => return json!([]),
        };
        let empty = vec![];
        let mut out = vec![];
        for c in walk_vec(&d, "channelRenderer").into_iter().take(20) {
            let th = g(c, &["thumbnail", "thumbnails"]).as_array().unwrap_or(&empty);
            let th_url = th.last().and_then(|t| t.get("url")).and_then(|u| u.as_str()).unwrap_or("");
            let a = txt(c.get("videoCountText").unwrap_or(&Value::Null));
            let b = txt(c.get("subscriberCountText").unwrap_or(&Value::Null));
            let subs = if a.contains("subscriber") { a.clone() } else if b.contains("subscriber") { b.clone() } else { String::new() };
            let handle = if b.starts_with('@') { b.clone() } else if a.starts_with('@') { a.clone() } else { String::new() };
            let badges = serde_json::to_string(c.get("ownerBadges").unwrap_or(&Value::Null)).unwrap_or_default();
            out.push(json!({
                "id": c.get("channelId").cloned().unwrap_or(Value::Null),
                "name": txt(c.get("title").unwrap_or(&Value::Null)),
                "handle": handle,
                "subs": if subs.is_empty() { None } else { num(&subs) },
                "desc": txt(c.get("descriptionSnippet").unwrap_or(&Value::Null)).chars().take(220).collect::<String>(),
                "av": if th_url.is_empty() { Value::Null } else { json!(https(th_url)) },
                "verified": badges.contains("BADGE_STYLE_TYPE_VERIFIED"),
            }));
        }
        json!(out)
    })
}

fn rel_next(v: &str) -> (String, Vec<Value>) {
    match it("next", json!({"videoId": v}), 12) {
        Ok(d) => (v.to_string(), walk_vec(&d, "lockupViewModel").into_iter().map(|l| lockup(l, None, None)).collect()),
        Err(_) => (v.to_string(), vec![]),
    }
}

/// Channels like this one.
pub fn similar(cid: &str) -> Value {
    cached(&format!("sim|{}", cid), 86400.0, || {
        let home = it("browse", json!({"browseId": cid}), 12).unwrap_or_else(|_| json!({}));
        let mut featured = vec![];
        for c in walk_vec(&home, "gridChannelRenderer") {
            if let Some(id) = c.get("channelId").and_then(|v| v.as_str()) {
                if id != cid {
                    featured.push(json!({"id": id, "name": txt(c.get("title").unwrap_or(&Value::Null))}));
                }
            }
        }
        let ch = channel(cid);
        let mut seeds: Vec<String> = vec![];
        if let Some(tok) = g(&ch, &["sorts", "popular"]).as_str() {
            let more = channel_more(cid, tok);
            if let Some(a) = more.get("videos").and_then(|v| v.as_array()) {
                for v in a.iter().take(5) {
                    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                        seeds.push(id.to_string());
                    }
                }
            }
        }
        if let Some(a) = ch.get("videos").and_then(|v| v.as_array()) {
            for v in a.iter().take(4) {
                if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                    seeds.push(id.to_string());
                }
            }
        }
        let mut uniq = vec![];
        for s in seeds {
            if !uniq.contains(&s) {
                uniq.push(s);
            }
        }
        uniq.truncate(8);
        let seeds = uniq;
        let mut count: HashMap<String, i64> = HashMap::new();
        let mut hits: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
        let mut names: HashMap<String, String> = HashMap::new();
        let res = crate::util::par_map(seeds.clone(), |v: String| rel_next(&v));
        for (v, items) in res {
            for x in items {
                let c = match x.get("cid").and_then(|x| x.as_str()) {
                    Some(c) if !c.is_empty() && c != cid => c.to_string(),
                    _ => continue,
                };
                if !crate::util::truthy(k(&x, "id")) {
                    continue;
                }
                *count.entry(c.clone()).or_insert(0) += 1;
                hits.entry(c.clone()).or_default().insert(v.clone());
                if let Some(ch) = x.get("ch").and_then(|x| x.as_str()) {
                    if !ch.is_empty() {
                        names.insert(c.clone(), ch.to_string());
                    }
                }
            }
        }
        let mut cowatch: Vec<(String, String, i64, usize)> = count
            .iter()
            .map(|(c, n)| (c.clone(), names.get(c).cloned().unwrap_or_default(), *n, hits.get(c).map(|h| h.len()).unwrap_or(0)))
            .collect();
        cowatch.sort_by(|a, b| (-(a.3 as i64), -a.2).cmp(&(-(b.3 as i64), -b.2)));
        let cw: Vec<Value> = cowatch
            .into_iter()
            .take(60)
            .map(|(c, n, cnt, seeds_n)| json!([c, n, cnt, seeds_n]))
            .collect();
        json!({"featured": featured, "cowatch": cw, "seeds": seeds.len()})
    })
}

/// YouTube's 'up next' for a video (the anonymous, not personalised list).
pub fn related(vid: &str) -> Value {
    cached(&format!("rel|{}", vid), 6.0 * 3600.0, || {
        let d = match it("next", json!({"videoId": vid}), 12) {
            Ok(d) => d,
            Err(_) => return json!([]),
        };
        let out: Vec<Value> = walk_vec(&d, "lockupViewModel")
            .into_iter()
            .map(|l| lockup(l, None, None))
            .filter(|x| {
                let id = k(x, "id").as_str().unwrap_or("");
                !id.is_empty() && id != vid
            })
            .collect();
        json!(out)
    })
}
