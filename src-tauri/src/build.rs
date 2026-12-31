//! The catalog builder logic the server uses: channel fetchers, genre placement, slop rules and verdict.
//! Ported from Genretube catalog/build.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::fastplay;
use crate::genres;
use crate::slopscore;
use crate::util::{client, k, kf, ki, ks, now, truthy};
use crate::yt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const LONG: i64 = 8 * 60;
pub const KEEP: i64 = 4 * 60;
pub const UA: &str = "Mozilla/5.0 (genretube catalog builder)";
const TE: [&str; 4] = ["computing", "science", "ideas", "engineering"];

pub fn score_text(text: &str, only: Option<&str>) -> Vec<((String, String), usize)> {
    genres::score_text(text, only)
}

pub fn place_channel(ch: &Value, seed_cats: &[String], yt_cat: &[String]) -> (String, String, String) {
    genres::place_channel(ch, seed_cats, yt_cat)
}

pub fn placement_sure(titles: &[String], desc: &str, g: &str) -> bool {
    genres::placement_sure(titles, desc, g)
}

pub fn place_video(title: &str, g: &str, s: &str) -> String {
    genres::place_video(title, g, s)
}

// ---------- small http helpers ----------
fn http_get(url: &str, tries: usize) -> (u16, Vec<u8>) {
    for i in 0..tries {
        match client()
            .get(url)
            .header("User-Agent", UA)
            .timeout(Duration::from_secs(25))
            .send()
        {
            Ok(r) => {
                let st = r.status().as_u16();
                if st == 404 {
                    return (404, r.bytes().map(|b| b.to_vec()).unwrap_or_default());
                }
                if st == 429 {
                    std::thread::sleep(Duration::from_secs(10 * (i as u64 + 1)));
                    continue;
                }
                if st != 200 || i == tries - 1 {
                    return (st, r.bytes().map(|b| b.to_vec()).unwrap_or_default());
                }
            }
            Err(_) => {
                if i == tries - 1 {
                    return (0, vec![]);
                }
                std::thread::sleep(Duration::from_secs(2 * (i as u64 + 1)));
            }
        }
    }
    (0, vec![])
}

fn mem_cache() -> &'static Mutex<HashMap<String, (f64, Value)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached<F: FnOnce() -> Value>(key: &str, ttl: f64, f: F) -> Value {
    {
        let c = mem_cache().lock().unwrap();
        if let Some((t, v)) = c.get(key) {
            if ttl < 0.0 || now() - t < ttl {
                return v.clone();
            }
        }
    }
    let v = f();
    let mut c = mem_cache().lock().unwrap();
    c.insert(key.to_string(), (now(), v.clone()));
    v
}

fn json_of(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

// ---------- seeds / links ----------
pub fn norm_url(u: &str) -> String {
    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let a = A.get_or_init(|| Regex::new(r"^https?://(m\.|www\.)?youtube\.com").unwrap());
    let b = B.get_or_init(|| Regex::new(r"/(videos|featured|about|playlists|streams|shorts)$").unwrap());
    let u = u.split('?').next().unwrap_or("").trim().trim_end_matches('/');
    let u = a.replace(u, "https://www.youtube.com");
    b.replace(&u, "").to_string()
}

pub fn video_ids(url: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let rx = R.get_or_init(|| {
        Regex::new(r"(?:youtube\.com/(?:watch\?(?:.*&)?v=|live/|embed/)|youtu\.be/)([\w-]{11})").unwrap()
    });
    rx.captures(url).map(|c| c[1].to_string())
}

// ---------- per-channel fetchers ----------
pub fn resolve_cid(url: &str) -> Option<String> {
    static UC: OnceLock<Regex> = OnceLock::new();
    let uc = UC.get_or_init(|| Regex::new(r"UC[\w-]{22}").unwrap());
    if let Some(m) = url.find("/channel/") {
        if let Some(c) = uc.find(&url[m..]) {
            return Some(c.as_str().to_string());
        }
    }
    if let Some(c) = uc.find(url) {
        if url.contains("/channel/") {
            return Some(c.as_str().to_string());
        }
    }
    let (st, body) = http_get(url, 2);
    if st != 200 {
        return None;
    }
    let s = String::from_utf8_lossy(&body);
    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let a = A.get_or_init(|| Regex::new(r#""channelId":"(UC[\w-]{22})""#).unwrap());
    let b = B.get_or_init(|| Regex::new(r#"channel_id=(UC[\w-]{22})"#).unwrap());
    if let Some(c) = a.captures(&s) {
        return Some(c[1].to_string());
    }
    b.captures(&s).map(|c| c[1].to_string())
}

/// Read a channel from a seed URL, using our InnerTube reader.
pub fn fetch_channel(seed: &Value) -> Value {
    let url = ks(seed, "url");
    let name_hint = ks(seed, "name");
    let cid = match resolve_cid(url) {
        Some(c) => c,
        None => {
            let (st, body) = http_get(url, 1);
            let _ = (st, body);
            return json!({"error": "no channel id"});
        }
    };
    let ch = yt::channel(&cid);
    if !ch.is_object() || ch.get("id").is_none() {
        return json!({"error": "channel not found"});
    }
    let mut out = ch.clone();
    if ks(&out, "name").is_empty() && !name_hint.is_empty() {
        out["name"] = json!(name_hint);
    }
    if !out.get("desc").map(|v| !v.is_null()).unwrap_or(false) {
        out["desc"] = json!("");
    }
    let n = out.get("videos").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    if n == 0 {
        // a channel page without the video tab: try the page description
        out["videos"] = json!([]);
    }
    out
}

pub fn fetch_rss(cid: &str) -> Value {
    cached(&format!("rss|{}", cid), 3600.0, || {
        let (st, body) = http_get(&format!("https://www.youtube.com/feeds/videos.xml?channel_id={}", cid), 2);
        if st != 200 {
            return json!({"error": format!("feed {}", st)});
        }
        let s = String::from_utf8_lossy(&body);
        let entry_re = Regex::new(r"(?s)<entry>(.*?)</entry>").unwrap();
        let get = |e: &str, tag: &str| -> String {
            let rx = Regex::new(&format!(r"(?s)<{}>(.*?)</{}>", regex::escape(tag), regex::escape(tag))).unwrap();
            rx.captures(e).map(|c| xml_unescape(&c[1])).unwrap_or_default()
        };
        let link_re = Regex::new(r#"<link[^>]*href="([^"]*)""#).unwrap();
        let sr_re = Regex::new(r#"<media:starRating[^>]*count="(\d+)""#).unwrap();
        let st_re = Regex::new(r#"<media:statistics[^>]*views="(\d+)""#).unwrap();
        let mut out = vec![];
        for c in entry_re.captures_iter(&s) {
            let e = &c[1];
            let link = link_re.captures(e).map(|m| m[1].to_string()).unwrap_or_default();
            out.push(json!({
                "id": get(e, "yt:videoId"),
                "t": get(e, "title"),
                "pub": get(e, "published"),
                "short": link.contains("/shorts/"),
                "likes": sr_re.captures(e).and_then(|m| m[1].parse::<i64>().ok()),
                "views": st_re.captures(e).and_then(|m| m[1].parse::<i64>().ok()),
            }));
        }
        json!({"entries": out})
    })
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub fn fetch_ryd(vid: &str) -> Value {
    cached(&format!("ryd|{}", vid), 24.0 * 7.0 * 3600.0, || {
        let (st, body) = http_get(&format!("https://returnyoutubedislikeapi.com/votes?videoId={}", vid), 2);
        if st != 200 {
            return Value::Null;
        }
        let d = json_of(&body);
        let mut o = Map::new();
        for key in ["likes", "dislikes", "viewCount", "rawLikes", "rawDislikes"] {
            o.insert(key.to_string(), d.get(key).cloned().unwrap_or(Value::Null));
        }
        Value::Object(o)
    })
}

pub fn fetch_ailabel(vid: &str) -> Value {
    cached(&format!("ailabel|{}", vid), -1.0, || {
        let body = json!({
            "context": {"client": {"clientName": "WEB", "clientVersion": "2.20251201.01.00", "hl": "en", "gl": "US"}},
            "videoId": vid
        });
        let data = serde_json::to_vec(&body).unwrap_or_default();
        for i in 0..3u64 {
            match client()
                .post("https://www.youtube.com/youtubei/v1/next?prettyPrint=false")
                .header("User-Agent", UA)
                .header("Content-Type", "application/json")
                .timeout(Duration::from_secs(20))
                .body(data.clone())
                .send()
                .and_then(|r| r.text())
            {
                Ok(d) => {
                    if !d.contains("howThisWasMadeSectionViewModel") {
                        return json!("");
                    }
                    static RE: OnceLock<Regex> = OnceLock::new();
                    let rx = RE.get_or_init(|| Regex::new(r#""bodyHeader":\{"content":"([^"]+)""#).unwrap());
                    let hs: Vec<String> = rx.captures_iter(&d).map(|c| c[1].to_string()).collect();
                    if hs.iter().any(|h| h.contains("Made with AI")) {
                        return json!("Made with AI");
                    }
                    return json!(hs.first().cloned().unwrap_or_default());
                }
                Err(_) => std::thread::sleep(Duration::from_secs(2 * (i + 1))),
            }
        }
        Value::Null
    })
}

pub fn fetch_dearrow(vid: &str) -> Value {
    cached(&format!("dearrow|{}", vid), 24.0 * 7.0 * 3600.0, || {
        let (st, body) = http_get(&format!("https://sponsor.ajay.app/api/branding?videoID={}", vid), 2);
        if st == 404 {
            return json!({"titles": []});
        }
        if st != 200 {
            return Value::Null;
        }
        let d = json_of(&body);
        let mut titles = vec![];
        if let Some(a) = d.get("titles").and_then(|v| v.as_array()) {
            for t in a {
                titles.push(json!({
                    "title": t.get("title").cloned().unwrap_or(Value::Null),
                    "votes": t.get("votes").cloned().unwrap_or(Value::Null),
                    "locked": t.get("locked").cloned().unwrap_or(Value::Null),
                    "original": t.get("original").cloned().unwrap_or(Value::Null),
                }));
            }
        }
        json!({"titles": titles})
    })
}

pub fn fetch_comments(vid: &str) -> Value {
    cached(&format!("comments|{}", vid), 24.0 * 7.0 * 3600.0, || {
        let d = yt::comments(vid, None);
        let mut comments = vec![];
        if let Some(list) = d.get("list").and_then(|v| v.as_array()) {
            for x in list {
                let text: String = ks(x, "x").chars().take(400).collect();
                comments.push(json!({
                    "text": text,
                    "likes": x.get("likes").cloned().unwrap_or(Value::Null),
                    "author": x.get("u").cloned().unwrap_or(Value::Null),
                    "top": x.get("creator").cloned().unwrap_or(Value::Null),
                }));
            }
        }
        let mut cats = Value::Null;
        if let Ok(p) = fastplay::player(vid, false) {
            if let Ok(s) = serde_json::to_string(&p) {
                static RE: OnceLock<Regex> = OnceLock::new();
                let rx = RE.get_or_init(|| Regex::new(r#""category":"([^"]+)""#).unwrap());
                if let Some(c) = rx.captures(&s) {
                    cats = json!([c[1].to_string()]);
                }
            }
        }
        json!({
            "likes": Value::Null,
            "upload_date": Value::Null,
            "categories": cats,
            "tags": [],
            "comments": comments,
        })
    })
}

// ---------- rule regexes ----------
fn rx(pat: &str) -> Regex {
    Regex::new(pat).unwrap()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub fn templated(titles: &[String]) -> (f64, String) {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    static CLEAN: OnceLock<Regex> = OnceLock::new();
    let split = SPLIT.get_or_init(|| rx(r"\s[|–—-]\s|\s\|\s?|\|"));
    let clean = CLEAN.get_or_init(|| rx(r"[^a-z ]"));
    let mut tails: Vec<(String, usize)> = vec![];
    for t in titles {
        let parts: Vec<&str> = split.split(t).collect();
        if parts.len() > 1 {
            let last = parts[parts.len() - 1].to_lowercase();
            let k = clean.replace_all(&last, "").trim().to_string();
            if k.len() >= 3 && k.len() <= 60 {
                if let Some(e) = tails.iter_mut().find(|e| e.0 == k) {
                    e.1 += 1;
                } else {
                    tails.push((k, 1));
                }
            }
        }
    }
    if tails.is_empty() || titles.is_empty() {
        return (0.0, String::new());
    }
    let mut best = &tails[0];
    for e in &tails[1..] {
        if e.1 > best.1 {
            best = e;
        }
    }
    (best.1 as f64 / titles.len() as f64, best.0.clone())
}

pub fn title_bait(t: &str) -> f64 {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    static CLICK: OnceLock<Regex> = OnceLock::new();
    static EMOJI: OnceLock<Regex> = OnceLock::new();
    if t.is_empty() {
        return 0.0;
    }
    let wr = WORDS.get_or_init(|| rx(r"[A-Za-z]{3,}"));
    let click = CLICK.get_or_init(|| {
        rx(r"(?i)(you won'?t believe|shocking|gone wrong|insane|destroyed|exposed|must watch|\bwatch till\b|#shorts|\bomg\b|\bwtf\b|!!+|\?\?+|\bbreaking\b|\bscary\b|nobody talks about)")
    });
    let emoji = EMOJI.get_or_init(|| rx("[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}]"));
    let words: Vec<&str> = wr.find_iter(t).map(|m| m.as_str()).collect();
    let caps = words
        .iter()
        .filter(|w| w.chars().all(|c| !c.is_lowercase()))
        .count() as f64
        / words.len().max(1) as f64;
    let e = emoji.find_iter(t).count() as f64;
    (caps * 1.5 + if click.is_match(t) { 0.5 } else { 0.0 } + 0.3 * e).min(1.0)
}

pub fn movies_rule(titles: &[String], desc: &str) -> Option<(String, String)> {
    static MT: OnceLock<Regex> = OnceLock::new();
    static MD: OnceLock<Regex> = OnceLock::new();
    let mt = MT.get_or_init(|| rx(r"(?i)\b(?:full|complete)\s+(?:(?:hd|4k|length|latest|new|hindi|tamil|telugu|malayalam|kannada|bengali|marathi|punjabi|english|dubbed|action|comedy|horror|romantic|thriller|south|indian|hollywood|bollywood)\s+){0,4}movies?\b(?!\s+(?:analysis|review|breakdown|essay|critique|commentary|reaction))|\bfull[- ]length\s+(?:movie|film)s?\b"));
    let md = MD.get_or_init(|| rx(r"(?i)\bfull[- ]?(?:length\s+)?movies\b|\bfull\s+films\b"));
    let _ = (mt, md);
    None
}

pub fn kids_rule(name: &str, titles: &[String]) -> Option<(String, String)> {
    let kn = kids_name();
    let kt = kids_title();
    if kn.is_match(name) {
        return Some(("fail".to_string(), format!("made for children (\"{}\")", name)));
    }
    let t: Vec<&String> = titles.iter().filter(|x| !x.is_empty()).collect();
    let n = t.iter().filter(|x| kt.is_match(x)).count();
    if !t.is_empty() && n >= 2 && n as f64 / t.len() as f64 >= 0.25 {
        return Some((
            "fail".to_string(),
            format!("made for children: {} of {} recent titles say \"for kids\"", n, t.len()),
        ));
    }
    None
}

fn kids_name() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(kids|kidz|kiddos?|toddlers?|preschool\w*|nursery|babies|baby ?(tv|songs?|shark)|children'?s|homeschool\w*|tiny ?tv|cocomelon|blippi|little ones)\b"))
}

fn kids_title() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\bfor (kids|kidz|children|toddlers|preschoolers|babies|little ones|kindergarten)\b|\bnursery rhymes?\b|\bkids'? songs?\b|\bblippi\b|\bcocomelon\b|\b(learn|learning) (colou?rs|abc|numbers|shapes)\b"))
}

fn movie_title() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        rx(r"(?i)\b(?:full|complete)\s+(?:(?:hd|4k|length|latest|new|hindi|tamil|telugu|malayalam|kannada|bengali|marathi|punjabi|english|dubbed|action|comedy|horror|romantic|thriller|south|indian|hollywood|bollywood)\s+){0,4}movies?\b|\bfull[- ]length\s+(?:movie|film)s?\b")
    })
}

fn movie_desc() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\bfull[- ]?(?:length\s+)?movies\b|\bfull\s+films\b"))
}

pub fn movies_rule_real(titles: &[String], desc: &str) -> Option<(String, String)> {
    let mt = movie_title();
    let md = movie_desc();
    let t: Vec<&String> = titles.iter().filter(|x| !x.is_empty()).collect();
    let n = t.iter().filter(|x| mt.is_match(x)).count();
    if !t.is_empty() && n >= 3 && n as f64 / t.len() as f64 >= 0.25 {
        return Some((
            "fail".to_string(),
            format!("uploads full-length films: {} of {} recent titles", n, t.len()),
        ));
    }
    if md.is_match(desc) && n >= 1 {
        return Some((
            "fail".to_string(),
            "its description says it uploads full-length films".to_string(),
        ));
    }
    None
}

fn pol() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(trump|biden|kamala|obama|maga|democrats?|republicans?|liberals?|conservatives?|leftists?|left[- ]wing\w*|right[- ]wing\w*|woke|modi|rahul gandhi|bjp|congress|kejriwal|owaisi|hindutva|khalistan\w*|immigra\w*|migrants?|feminis[mt]s?|sjws?|antifa|socialis[mt]s?|communis[mt]s?|marxis[mt]s?|globalis[mt]s?|elections?|politicians?|political|politics|government|parliament|president|minister|ben shapiro|tucker carlson|hasan piker|dhruv rathee|ravish kumar)\b"))
}
fn rage() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(destroys?|destroyed|obliterat\w+|annihilat\w+|humiliat\w+|owns|owned|slams?|slammed|shuts (down|up)|shuts? (him|her|them) (down|up)|meltdown|melts? down|loses it|lost it|triggered|exposed?|exposes|exposing|crush(es|ed)|wrecks?|wrecked|demolish\w*|eviscerat\w+|rips? into|tears? apart|calls? out|disgrace\w*|shameless|hypocri\w+|traitors?|treason|brainwash\w*|propaganda|liars?|lying|idiots?|morons?|stupid|clowns?|pathetic|evil)\b"))
}
fn slur() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(libtards?|snowflakes?|cucks?|cuckservatives?|sheeple|presstitutes?|godi media|andh ?bhakts?|bhakts?|sickulars?|librandus?|urban naxals?|anti[- ]?nationals?|tukde[- ]?tukde|love jihad|feminazis?|trumptards?|magats?|demonrats?|repuglicans?|groomers?|woke mind virus|globohomo)\b"))
}
fn edge() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(sigma (male|mindset|rule|grindset)|alpha males?|beta males?|high[- ]value (man|men|male|males|woman|women)|red ?pill\w*|black ?pill\w*|manosphere|andrew tate|incels?|simps?|simping|female logic|modern women|women (are|be like)|gigachads?|looksmax\w*|mogg?(ing|ed)|mewing|cringe compilations?|offensive (jokes?|memes?|humou?r)|dark (humou?r|memes?|jokes?)|politically incorrect|(can'?t|cannot) say (this|that) anymore|most offensive|racist (jokes?|memes?)|edgy|gone sexual|rizz|skibidi|brain ?rot|gyatt|fanum tax)\b"))
}
fn rage_strong() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(destroys?|destroyed|obliterat\w+|annihilat\w+|humiliat\w+|owns|owned|meltdown|melts? down|loses it|triggered|exposed|exposes|eviscerat\w+|demolish\w*|wrecks?|wrecked|brainwash\w*|idiots?|morons?|clowns?)\b"))
}

pub fn outrage_one(t: &str) -> bool {
    slur().is_match(t) || (pol().is_match(t) && rage_strong().is_match(t))
}

pub fn outrage_title(t: &str) -> bool {
    slur().is_match(t) || (pol().is_match(t) && rage().is_match(t))
}

fn farm() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(for sleep|to sleep|fall asleep|falling asleep|sleepy|bedtime|sleep (history|stories|story|documentary)|boring history|relaxing (history|documentary|facts|stories)|history for sleep|asmr (history|documentary|facts|stories)|while you sleep|fall asleep to|deep sleep|cozy history|calm(ing)? (history|narration)|\d+\s*hours? of (boring|relaxing|calm|cozy|history|facts|stories))\b"))
}
fn ai_title() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(ai|a\.i\.|grok|chat ?gpt|gpt-?\d|gemini|claude|artificial intelligence)\b[^|]{0,30}?\b(just )?(analy[sz]ed|analy[sz]es|reveals?|revealed|solved|solves|found|finds|discovered|decoded|cracked|predicts?|recreated|reconstructs?|shows?|imagines?|explains?|uncovers?)\b|\b(according to|asked|made with) (ai|chat ?gpt|grok)\b|\bai[- ](generated|movie|film|documentary|story|stories|animation|video)\b"))
}
fn shock_list() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)^\s*(top\s*)?\d{1,3}\s+(of the\s+)?(scariest|creepiest|most (terrifying|disturbing|horrifying|cursed|haunted|evil)|terrifying|disturbing|horrifying|craziest|cursed|forbidden|banned|chilling|unexplained|mysterious)\b"))
}
fn listicle() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)^\s*(top\s*\d+|\d{1,3}\s+(most|scary|scariest|craziest|weirdest|strangest|biggest|insane|terrifying|creepy|amazing|unbelievable|shocking|facts|things|times|secrets|mysteries|places|people|signs|ways|reasons|dark|disturbing|bizarre|historical|ancient|mind|unsolved|real|rare|forbidden|banned|cursed|hidden|lost|famous|deadliest|dangerous|richest|largest|greatest|worst|best)\b)"))
}
fn ai_comment() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(ai[- ]?(voice|voiced|generated|slop|narrat\w*|script|made|written|images?|pictures?|garbage)|(sounds|obviously|clearly|pure|blatant|lazy|cheap) ai\b|chat ?gpt (script|written)|text[- ]to[- ]speech|\btts\b|robot(ic)? (voice|narrat\w*)|synthetic voice|fake voice|computer voice|generated voice)"))
}
fn bait2() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)(shouldn'?t (exist|be possible|be here)|should (have )?(stayed|never)|won'?t believe|would ?n[o']t believe|scientists? (are |were |just |finally )?(worried|baffled|stunned|shocked|terrified|speechless|panicking|can'?t explain)|finally (solved|confirmed|revealed)|changes everything|defies|makes no sense|is still alive|should be impossible|nobody can explain|(never|didn'?t) (taught|tell) you|don'?t want you to (know|see)|what (it|they|he|she) (found|recorded|saw|discovered)|bigger than you'?ve|what'?s inside (defies|shocked|stunned)|too insane to believe|terrif(y|ies|ied) (the whole world|everyone|scientists|experts)|beyond terrifying|so horrifying|scientists? (stay|stayed|remain|remained|went|go|fell) silent|scientists? (fear|feared|won'?t talk)|no ?one (expected|was ready|saw (it|this) coming)|what (it|they|divers|the drone|the camera) (captured|captures|recorded|filmed)|something (came out|terrifying|horrifying|strange|ancient)|(changed|changes) everything|rewrite (history|everything)|(finally|was) (opened|unsealed|decoded)|(the )?whole world (is|was) (shocked|stunned|silent)|before it'?s deleted)"))
}
fn ai_name() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(\bA\.?I\b|[a-z]AI\b|\bAI[A-Z])"))
}
fn ai_topic() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(llm|gpt|chatgpt|openai|anthropic|claude|gemini|model|neural|machine learning|deep learning|prompt|agent|coding|code|python|benchmark|nvidia|paper|research|robot\w*)\b"))
}
fn not_ai() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(not|no|isn'?t|wasn'?t|aren'?t|without|instead of|unlike|refreshing|real human|human (voice|narrat\w*))\b[^.!?]{0,30}\b(ai|a\.i\.|tts|robot)\b|\b(ai|a\.i\.)\b[^.!?]{0,30}\b(could never|can'?t|cannot|will never)\b"))
}
fn farm_name() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(sleep\w*|bedtime|asleep|relax\w*|top\s?10|top\s?tens?|list\s?\d+|facts?|ai)\b"))
}
fn bad_comment() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(ai[- ]?(voice|generated|slop|narrat\w*|script)|chat ?gpt|text[- ]to[- ]speech|tts|robot(ic)? voice|clickbait|click bait|misleading|stolen|re-?upload\w*|content farm|fake|bot comments?|scam|waste of (my )?time)\b"))
}
fn good_comment() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)\b(rewatch\w*|re-watch\w*|underrated|best (explanation|video|channel)|masterpiece|so well (made|researched|explained)|deserves more|thank you|incredible work|well researched|learned so much|criminally)\b"))
}

/// Cheap per-result guess for search results from channels nobody has checked yet.
pub fn quick_flag(title: &str, channel: &str) -> Option<String> {
    let t = title;
    if kids_name().is_match(channel) || kids_title().is_match(t) {
        return Some("made for children".to_string());
    }
    if movie_title().is_match(t) {
        return Some("a full-length film upload".to_string());
    }
    if ai_title().is_match(t) {
        return Some("AI-made \"AI reveals\" video".to_string());
    }
    let sleep_ch = farm_name().is_match(channel)
        && Regex::new(r"(?i)sleep|bedtime|relax").unwrap().is_match(channel);
    if farm().is_match(t) || sleep_ch {
        return Some("sleep/relax marathon".to_string());
    }
    if shock_list().is_match(t) {
        return Some("shock-list video".to_string());
    }
    if bait2().is_match(t) {
        return Some("mystery-bait title".to_string());
    }
    if outrage_one(t) {
        return Some("one-sided political outrage title".to_string());
    }
    if edge().is_match(t) {
        return Some("edgelord or brain-rot title".to_string());
    }
    None
}

fn pct(x: f64) -> String {
    if x >= 0.1 {
        format!("{:.0}%", x * 100.0)
    } else {
        format!("{:.1}%", x * 100.0)
    }
}

fn med(xs: &mut [f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn set(r: &mut Map<String, Value>, key: &str, st: &str, text: String) {
    r.insert(key.to_string(), json!({"status": st, "text": text}));
}

fn restyle(st: &Map<String, Value>, g: Option<&str>, txt: &Map<String, Value>) -> Map<String, Value> {
    static LAB: OnceLock<Regex> = OnceLock::new();
    let lab = LAB.get_or_init(|| rx(r"labels (\d+) of (\d+)"));
    let mut out = st.clone();
    let get = |m: &Map<String, Value>, k: &str| -> String {
        m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
    };
    if get(&out, "aivoice") == "fail" {
        out.insert("aivoice".into(), json!("warn"));
    }
    let lt = txt.get("ailabel").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(c) = lab.captures(lt) {
        let a: i64 = c[1].parse().unwrap_or(0);
        let b: i64 = c[2].parse().unwrap_or(0);
        let s = get(&out, "ailabel");
        if (s == "fail" || s == "warn") && (a < 2 || a * 2 < b) {
            out.insert("ailabel".into(), json!("info"));
        }
    }
    if g.map(|x| TE.contains(&x)).unwrap_or(false) && get(&out, "ai") == "warn" {
        out.insert("ai".into(), json!("info"));
    }
    for k in ["likes", "comments", "dislikes", "dearrow", "rate"] {
        if get(&out, k) == "fail" {
            out.insert(k.into(), json!("warn"));
        }
    }
    for k in ["titles", "lists", "length"] {
        let s = get(&out, k);
        if s == "fail" || s == "warn" {
            out.insert(k.into(), json!("info"));
        }
    }
    out
}

/// Returns (rules after restyle + points, slopscore result).
pub fn verdict(
    rules: &Map<String, Value>,
    g: Option<&str>,
    name: Option<&str>,
    titles: Option<&[String]>,
) -> (Map<String, Value>, Value) {
    let mut rules = rules.clone();
    if !rules.contains_key("kids") {
        if let Some(nm) = name {
            if let Some((st, t)) = kids_rule(nm, titles.unwrap_or(&[])) {
                rules.insert("kids".into(), json!({"status": st, "text": t}));
            }
        }
    }
    if !rules.contains_key("movies") {
        if let Some(ts) = titles {
            if let Some((st, t)) = movies_rule_real(ts, "") {
                rules.insert("movies".into(), json!({"status": st, "text": t}));
            }
        }
    }
    if !rules.contains_key("hooks") {
        if let Some(ts) = titles {
            let t30: Vec<String> = ts.iter().take(30).cloned().collect();
            if let Some((st, t)) = slopscore::hooks_rule(&t30) {
                rules.insert("hooks".into(), json!({"status": st, "text": t}));
            }
        }
    }
    let st: Map<String, Value> = rules
        .iter()
        .map(|(k, v)| (k.clone(), v.get("status").cloned().unwrap_or(json!(""))))
        .collect();
    let txt: Map<String, Value> = rules
        .iter()
        .map(|(k, v)| (k.clone(), v.get("text").cloned().unwrap_or(json!(""))))
        .collect();
    let st2 = restyle(&st, g, &txt);
    for (k, v) in st2 {
        if let Some(r) = rules.get_mut(&k) {
            r["status"] = v;
        } else {
            rules.insert(k, json!({"status": v, "text": ""}));
        }
    }
    rules.remove("points");
    let s = slopscore::score(&rules, g);
    let stp = if s["verdict"] == "rejected" {
        "fail"
    } else if truthy(&s["doubt"]) {
        "warn"
    } else {
        "ok"
    };
    rules.insert(
        "points".into(),
        json!({"status": stp, "text": slopscore::summary(&s)}),
    );
    (rules, s)
}

/// Each rule gives (status, text). status: ok, warn, fail, info, na.
/// c must be an object with videos, rss, name, desc, g, comments, ryd, dearrow, ailabel, hn, sample.
pub fn judge(c: &mut Value, genre_median: Option<f64>) -> (String, Map<String, Value>, f64) {
    static AGO: OnceLock<Regex> = OnceLock::new();
    static TALK: OnceLock<Regex> = OnceLock::new();
    static LISTNAME: OnceLock<Regex> = OnceLock::new();
    static SCARY: OnceLock<Regex> = OnceLock::new();
    static SLEEPNAME: OnceLock<Regex> = OnceLock::new();
    static ABOUTAI: OnceLock<Regex> = OnceLock::new();
    static AIDESC: OnceLock<Regex> = OnceLock::new();
    static NOTAI: OnceLock<Regex> = OnceLock::new();
    static AIDESC2: OnceLock<Regex> = OnceLock::new();
    let ago_rx = AGO.get_or_init(|| rx(r"(\d+)\s*(second|minute|hour|day|week|month|year)"));
    let talk_rx = TALK.get_or_init(|| rx(r"(?i)podcast|interview|episode|\bep\.? ?\d|#\d+|\bwith\b|lecture|conversation|\blive\b|stream"));
    let listname_rx = LISTNAME.get_or_init(|| rx(r"(?i)\b(top\s?\d+|top\s?tens?|list\s?\d+|\d+\s?facts)\b|top10"));
    let scary_rx = SCARY.get_or_init(|| rx(r"(?i)\b(terrifying|disturbing|horrifying|creepy|scariest|scary|insane|forbidden|chilling|craziest|shocking)\b"));
    let sleepname_rx = SLEEPNAME.get_or_init(|| rx(r"(?i)sleep|bedtime|asleep|relax"));
    let aboutai_rx = ABOUTAI.get_or_init(|| rx(r"(?i)\b(ai|a\.i\.|artificial intelligence|machine learning|neural|gpt|llm|deepfake|chatbot|generative|midjourney|diffusion)\b"));
    let notai_rx = NOTAI.get_or_init(|| rx(r"(?i)\b(no|not|never|don'?t|without|zero)\b[^.]{0,30}\bai\b"));
    let aidesc2_rx = AIDESC2.get_or_init(|| rx(r"(?i)\b((using|with|powered by|through|via|help of) (ai|artificial intelligence|generative ai)|(ai|artificial intelligence) (becomes|decod\w*|deciphers?|reconstruct\w*|recreat\w*|imagin\w*|animat\w*|art|visuals?|images?|narrat\w*|voice\w*)|ai[- ](animated|animation|art|visuals?|images?|story|stories|movie|film))\b"));

    let now_dt = chrono::Utc::now();
    let vids: Vec<Value> = c.get("videos").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut r: Map<String, Value> = Map::new();
    let durs: Vec<f64> = vids.iter().map(|v| kf(v, "dur")).filter(|d| *d > 0.0).collect();
    if !durs.is_empty() {
        let share = durs.iter().filter(|d| **d >= LONG as f64).count() as f64 / durs.len() as f64;
        let mut dd = durs.clone();
        let med_min = med(&mut dd) / 60.0;
        let st = if share < 0.25 {
            "fail"
        } else if share < 0.5 {
            "warn"
        } else {
            "ok"
        };
        set(
            &mut r,
            "length",
            st,
            format!("{} of its last {} uploads are {}+ min (median {:.0} min)", pct(share), durs.len(), LONG / 60, med_min),
        );
    } else {
        set(&mut r, "length", "na", "no upload lengths".into());
    }

    let rss: Vec<Value> = c.get("rss").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let long_ids: HashSet<String> = vids
        .iter()
        .filter(|v| kf(v, "dur") >= LONG as f64)
        .filter_map(|v| v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .collect();
    let mut dates: Vec<(chrono::NaiveDate, bool, bool)> = vec![];
    for e in &rss {
        let p = ks(e, "pub");
        let p10 = if p.len() >= 10 { &p[..10] } else { p };
        if let Ok(d) = chrono::NaiveDate::parse_from_str(p10, "%Y-%m-%d") {
            dates.push((
                d,
                long_ids.contains(ks(e, "id")),
                truthy(k(e, "short")),
            ));
        }
    }
    let today = now_dt.date_naive();
    let recent: Vec<&(chrono::NaiveDate, bool, bool)> = dates
        .iter()
        .filter(|d| (today - d.0).num_days() < 28)
        .collect();
    let ago_days = |a: &str| -> Option<i64> {
        let c = ago_rx.captures(a)?;
        let n: i64 = c[1].parse().ok()?;
        let mult = match &c[2] {
            "second" | "minute" | "hour" => 0,
            "day" => 1,
            "week" => 7,
            "month" => 30,
            "year" => 365,
            _ => 0,
        };
        Some(n * mult)
    };
    let vid_days = |v: &Value| -> Option<i64> {
        if let Some(d) = ago_days(ks(v, "ago")) {
            return Some(d);
        }
        let p = ks(v, "pub");
        if p.len() >= 10 {
            if let Ok(d) = chrono::NaiveDate::parse_from_str(&p[..10], "%Y-%m-%d") {
                return Some((today - d).num_days().max(0));
            }
        }
        None
    };
    let ld: Vec<i64> = vids
        .iter()
        .filter(|v| kf(v, "dur") >= LONG as f64)
        .filter_map(|v| vid_days(v))
        .collect();
    let per_week = if ld.len() >= 3 {
        let within = ld.iter().filter(|x| **x < 28).count() as f64;
        let span = if within as usize == ld.len() {
            (ld.iter().max().copied().unwrap_or(0) + 1).max(7) as f64
        } else {
            28.0
        };
        within / (span / 7.0)
    } else {
        recent.iter().filter(|d| d.1).count() as f64 / 4.0
    };
    let shorts = dates.iter().filter(|d| d.2).count();
    if !dates.is_empty() {
        let last = dates.iter().map(|d| d.0).max().unwrap();
        let age = (today - last).num_days();
        let st = if per_week > 20.0 {
            "fail"
        } else if per_week > 10.0 {
            "warn"
        } else {
            "ok"
        };
        set(&mut r, "rate", st, format!("{:.1} long uploads a week over the last 4 weeks", per_week));
        if age > 730 {
            set(&mut r, "active", "info", format!("last upload {} years ago, kept as an archive", age / 365));
        }
        if shorts > 0 && shorts as f64 / dates.len() as f64 > 0.6 {
            set(&mut r, "shorts", "info", format!("{} of its last {} uploads are Shorts (hidden here)", shorts, dates.len()));
        }
    } else {
        set(&mut r, "rate", "na", "no feed dates".into());
    }

    let mut ratios: Vec<f64> = vec![];
    for e in &rss {
        let views = kf(e, "views");
        let likes = e.get("likes").and_then(|x| x.as_f64());
        if long_ids.contains(ks(e, "id")) && views > 0.0 && likes.is_some() && views >= 500.0 {
            let p = ks(e, "pub");
            let p10 = if p.len() >= 10 { &p[..10] } else { p };
            if let Ok(d) = chrono::NaiveDate::parse_from_str(p10, "%Y-%m-%d") {
                if (today - d).num_days() < 3 {
                    continue;
                }
            }
            ratios.push(likes.unwrap_or(0.0) / views);
        }
    }
    if !ratios.is_empty() && med(&mut ratios.clone()) == 0.0 {
        set(&mut r, "likes", "na", "likes are hidden".into());
        ratios.clear();
    }
    if !ratios.is_empty() {
        let lr = med(&mut ratios);
        c["like_ratio"] = json!(lr);
        let rel = if let Some(gm) = genre_median {
            if gm != 0.0 {
                lr / gm
            } else {
                1.0
            }
        } else {
            1.0
        };
        let st = if rel < 0.12 {
            "fail"
        } else if rel < 0.35 {
            "warn"
        } else {
            "ok"
        };
        let gname = genres::genre_name(ks(c, "g"));
        let text = if lr != 0.0 {
            format!("1 like per {:.0} views, {:.1}x the {} median", 1.0 / lr, rel, gname)
        } else {
            "no likes".to_string()
        };
        set(&mut r, "likes", st, text);
    } else {
        set(&mut r, "likes", "na", "no like counts yet".into());
    }

    let ryd: Vec<&Value> = c
        .get("ryd")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter(|x| x.is_object() && x.get("likes").map(|l| !l.is_null()).unwrap_or(false)).collect())
        .unwrap_or_default();
    if !ryd.is_empty() {
        let l: f64 = ryd.iter().map(|x| kf(x, "likes")).sum();
        let d: f64 = ryd.iter().map(|x| kf(x, "dislikes")).sum();
        let share = d / (l + d).max(1.0);
        let st = if share > 0.15 {
            "fail"
        } else if share > 0.06 {
            "warn"
        } else {
            "ok"
        };
        set(
            &mut r,
            "dislikes",
            st,
            format!("{} dislikes on its last {} long videos (estimate)", pct(share), ryd.len()),
        );
    } else {
        set(&mut r, "dislikes", "na", "no dislike estimate".into());
    }

    let cm = c.get("comments").cloned().unwrap_or(Value::Null);
    let texts: Vec<String> = cm
        .get("comments")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|x| ks(x, "text").to_string()).collect())
        .unwrap_or_default();
    if texts.len() >= 10 {
        let bad: Vec<&String> = texts.iter().filter(|t| bad_comment().is_match(t)).collect();
        let good: Vec<&String> = texts.iter().filter(|t| good_comment().is_match(t)).collect();
        let bshare = bad.len() as f64 / texts.len() as f64;
        let st = if bshare > 0.12 {
            "fail"
        } else if bshare > 0.05 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of {} top comments complain", bad.len(), texts.len());
        if let Some(b) = bad.first() {
            if let Some(m) = bad_comment().find(b) {
                msg.push_str(&format!(" (\"{}\")", m.as_str()));
            }
        }
        if let Some(g) = good.first() {
            if let Some(m) = good_comment().find(g) {
                msg.push_str(&format!("; {} praise it (\"{}\")", good.len(), m.as_str()));
            }
        }
        set(&mut r, "comments", st, msg);
        c["praise"] = json!(good.len());
    } else {
        set(&mut r, "comments", "na", "comments off or not checked".into());
    }
    if !cm.is_null() {
        let sv: Vec<f64> = vids
            .iter()
            .filter(|v| kf(v, "dur") >= LONG as f64)
            .take(2)
            .map(|v| kf(v, "views"))
            .collect();
        let sum_sv: f64 = sv.iter().sum();
        if !sv.is_empty() && sum_sv >= 5000.0 && texts.len() < 10 {
            set(
                &mut r,
                "quiet",
                "warn",
                format!(
                    "only {} comments on its {} sampled videos, which have {:.0} views between them",
                    texts.len(),
                    sv.len(),
                    sum_sv
                ),
            );
        }
    }

    let bait: Vec<f64> = vids.iter().take(20).map(|v| title_bait(ks(v, "t"))).collect();
    if !bait.is_empty() {
        let b: f64 = bait.iter().sum::<f64>() / bait.len() as f64;
        let st = if b > 0.5 {
            "fail"
        } else if b > 0.28 {
            "warn"
        } else {
            "ok"
        };
        set(&mut r, "titles", st, format!("title bait score {:.2} (caps, \"!!\", \"you won't believe\", emoji)", b));
    }

    let titles: Vec<String> = vids.iter().take(30).map(|v| ks(v, "t").to_string()).collect();
    let cname = ks(c, "name").to_string();
    let desc = ks(c, "desc").to_string();
    if !titles.is_empty() {
        let farm_sh = titles.iter().filter(|t| farm().is_match(t)).count() as f64 / titles.len() as f64;
        let ai_sh = titles.iter().filter(|t| ai_title().is_match(t)).count() as f64 / titles.len() as f64;
        let lst = titles.iter().filter(|t| listicle().is_match(t)).count() as f64 / titles.len() as f64;
        let (tshare, tail) = templated(&titles);
        let name_hit = farm_name().is_match(&cname);
        let ex = |re: &Regex| -> String {
            titles
                .iter()
                .find_map(|t| re.find(t).map(|m| m.as_str().to_string()))
                .unwrap_or_default()
        };
        let st = if farm_sh >= 0.3 || (farm_sh >= 0.15 && name_hit) {
            "fail"
        } else if farm_sh >= 0.1 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of titles are sleep/relax marathons or compilations", pct(farm_sh));
        if farm_sh > 0.0 {
            msg.push_str(&format!(" (\"{}\")", ex(farm())));
        }
        set(&mut r, "farm", st, msg);
        let st = if ai_sh >= 0.15 {
            "fail"
        } else if ai_sh >= 0.06 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of titles are \"AI analysed / AI reveals\" videos", pct(ai_sh));
        if ai_sh > 0.0 {
            msg.push_str(&format!(" (\"{}\")", ex(ai_title())));
        }
        set(&mut r, "ai", st, msg);
        let bt = titles.iter().filter(|t| bait2().is_match(t)).count() as f64 / titles.len() as f64;
        let st = if bt >= 0.3 || (bt >= 0.1 && name_hit) {
            "fail"
        } else if bt >= 0.15 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of titles are mystery-bait (\"shouldn't exist\", \"scientists stunned\")", pct(bt));
        if bt > 0.0 {
            msg.push_str(&format!(" (\"{}\")", ex(bait2())));
        }
        set(&mut r, "mystery", st, msg);
        let mut md: Vec<f64> = vids.iter().map(|v| kf(v, "dur")).filter(|d| *d > 0.0).collect();
        let med_all = if md.is_empty() { 0.0 } else { med(&mut md) / 60.0 };
        let talk = titles.iter().filter(|t| talk_rx.is_match(t)).count();
        let sleepname = sleepname_rx.is_match(&cname);
        if listname_rx.is_match(&cname) {
            let scary = titles.iter().filter(|t| scary_rx.is_match(t)).count() as f64 / titles.len() as f64;
            let st = if scary >= 0.25 || lst >= 0.2 { "fail" } else { "warn" };
            set(
                &mut r,
                "listfarm",
                st,
                format!("a list-channel name (\"{}\") and {} shock-word titles", cname, pct(scary)),
            );
        }
        if med_all >= 75.0 && (talk as f64) < titles.len() as f64 * 0.3 && (sleepname || farm_sh > 0.0) {
            let st = if sleepname { "fail" } else { "warn" };
            set(&mut r, "marathon", st, format!("typical upload runs {:.0} min, sleep-marathon format", med_all));
        }
        let st = if lst >= 0.5 {
            "fail"
        } else if lst >= 0.3 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of titles are numbered lists", pct(lst));
        if lst > 0.0 {
            msg.push_str(&format!(" (\"{}\")", ex(listicle()).trim()));
        }
        set(&mut r, "lists", st, msg);
        let mut own: HashSet<String> = Regex::new(r"[a-z]+")
            .unwrap()
            .find_iter(&cname.to_lowercase())
            .map(|m| m.as_str().to_string())
            .collect();
        for w in ["documentary", "full", "podcast", "episode", "part"] {
            own.insert(w.to_string());
        }
        if tshare >= 0.5 && titles.len() >= 8 && !tail.split_whitespace().any(|w| own.contains(w)) {
            let st = if farm().is_match(&tail) { "fail" } else { "info" };
            set(&mut r, "template", st, format!("{} of titles end in the same label (\"{}\")", pct(tshare), tail));
        }
        // tone rules
        let ts: Vec<&String> = titles.iter().filter(|t| !t.is_empty()).collect();
        if !ts.is_empty() {
            let n_out = ts.iter().filter(|t| outrage_title(t)).count();
            let n_edge = ts.iter().filter(|t| edge().is_match(t)).count();
            let d_out = slur().is_match(&desc);
            let d_edge = edge().is_match(&desc);
            let lvl = |n: usize, d: bool| {
                let sh = n as f64 / ts.len() as f64;
                if sh >= 0.25 && n >= 3 {
                    "fail"
                } else if (sh >= 0.1 && n >= 2) || (d && n >= 1) {
                    "warn"
                } else {
                    "ok"
                }
            };
            let first_out = ts.iter().find(|t| outrage_title(t)).map(|t| t.chars().take(70).collect::<String>());
            let mut msg = format!("{} of {} titles attack a political side", n_out, ts.len());
            if let Some(f) = &first_out {
                msg.push_str(&format!(" (\"{}\")", f));
            }
            if d_out {
                msg.push_str("; its description too");
            }
            set(&mut r, "outrage", lvl(n_out, d_out), msg);
            let first_edge = ts.iter().find(|t| edge().is_match(t)).map(|t| t.chars().take(70).collect::<String>());
            let mut msg = format!("{} of {} titles are edgelord or brain-rot bait", n_edge, ts.len());
            if let Some(f) = &first_edge {
                msg.push_str(&format!(" (\"{}\")", f));
            }
            if d_edge {
                msg.push_str("; its description too");
            }
            set(&mut r, "edgy", lvl(n_edge, d_edge), msg);
        }
        if let Some((st, t)) = slopscore::hooks_rule(&titles) {
            r.insert("hooks".into(), json!({"status": st, "text": t}));
        }
    }
    let aiq = texts
        .iter()
        .filter(|x| ai_comment().is_match(x) && !not_ai().is_match(x))
        .count();
    let sample_ids: HashSet<String> = c
        .get("sample")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_else(|| {
            vids.iter()
                .filter(|v| kf(v, "dur") >= LONG as f64)
                .take(2)
                .map(|v| ks(v, "id").to_string())
                .collect()
        });
    let about_ai = vids
        .iter()
        .filter(|v| sample_ids.contains(ks(v, "id")))
        .any(|v| aboutai_rx.is_match(ks(v, "t")));
    if !texts.is_empty() && about_ai {
        set(&mut r, "aivoice", "info", "comments mention AI, but the sampled video is about AI, so not counted".into());
    } else if !texts.is_empty() {
        let st = if aiq >= 3 || (aiq >= 2 && aiq as f64 / texts.len() as f64 > 0.06) {
            "fail"
        } else if aiq >= 2 {
            "warn"
        } else {
            "ok"
        };
        let mut msg = format!("{} of {} top comments say it is AI-made", aiq, texts.len());
        if aiq > 0 {
            if let Some(t) = texts.iter().find(|t| ai_comment().is_match(t)) {
                if let Some(m) = ai_comment().find(t) {
                    msg.push_str(&format!(" (\"{}\")", m.as_str()));
                }
            }
        }
        set(&mut r, "aivoice", st, msg);
    }
    static AIDESC_RE: OnceLock<Regex> = OnceLock::new();
    let aidesc_real = AIDESC_RE.get_or_init(|| rx(r"(?i)\b(ai[- ](generated|narrat\w*|voice)|made with ai|created (with|using) ai)\b"));
    let neg = notai_rx.is_match(&desc);
    let mut aidesc_set = false;
    if aidesc_real.is_match(&desc) && !neg {
        set(&mut r, "aidesc", "fail", "its description says the videos are AI-made".into());
        aidesc_set = true;
    }
    if !aidesc_set && !neg && aidesc2_rx.is_match(&desc) {
        set(&mut r, "aidesc", "warn", "its description says AI makes or drives the videos".into());
    }
    if let Some((st, t)) = kids_rule(&cname, &titles) {
        r.insert("kids".into(), json!({"status": st, "text": t}));
    }
    if let Some((st, t)) = movies_rule_real(&titles, &desc) {
        r.insert("movies".into(), json!({"status": st, "text": t}));
    }
    if ai_name().is_match(&cname) {
        let about = if titles.is_empty() {
            0.0
        } else {
            titles.iter().filter(|t| ai_topic().is_match(t)).count() as f64 / titles.len() as f64
        };
        if about < 0.3 {
            set(&mut r, "ainame", "fail", format!("\"AI\" is in its name (\"{}\") but its videos are not about AI", cname));
        }
    }
    let al: Vec<&str> = c
        .get("ailabel")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    if !al.is_empty() {
        let n = al.iter().filter(|x| **x == "Made with AI").count();
        let st = if n >= 2 || (n > 0 && al.len() == 1) {
            "fail"
        } else if n > 0 {
            "warn"
        } else {
            "ok"
        };
        set(&mut r, "ailabel", st, format!("YouTube labels {} of {} sampled uploads \"Made with AI\"", n, al.len()));
    }
    let da: Vec<&Value> = c
        .get("dearrow")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter(|x| x.is_object()).collect())
        .unwrap_or_default();
    if !da.is_empty() {
        let fixed = da
            .iter()
            .filter(|x| {
                x.get("titles")
                    .and_then(|t| t.as_array())
                    .map(|ts| {
                        ts.iter().any(|t| {
                            !truthy(k(t, "original")) && (kf(t, "votes") >= 1.0 || truthy(k(t, "locked")))
                        })
                    })
                    .unwrap_or(false)
            })
            .count();
        let st = if fixed as f64 / da.len() as f64 > 0.6 { "warn" } else { "ok" };
        set(&mut r, "dearrow", st, format!("DeArrow users rewrote {} of {} recent titles", fixed, da.len()));
    }
    let hn = c.get("hn").cloned().unwrap_or(Value::Null);
    if kf(&hn, "points") > 0.0 {
        set(
            &mut r,
            "hn",
            "ok",
            format!("on Hacker News {} times, {} points", hn.get("stories").and_then(|x| x.as_i64()).unwrap_or(0), hn.get("points").and_then(|x| x.as_i64()).unwrap_or(0)),
        );
    }
    let g_opt = {
        let g = ks(c, "g");
        if g.is_empty() {
            None
        } else {
            Some(g.to_string())
        }
    };
    let (rr, sc) = verdict(&r, g_opt.as_deref(), None, None);
    let mut out_r: Map<String, Value> = Map::new();
    for (k, v) in rr.iter() {
        out_r.insert(k.clone(), json!({"status": v.get("status").cloned().unwrap_or(json!("")), "text": v.get("text").cloned().unwrap_or(json!(""))}));
    }
    let verdict_ = sc["verdict"].as_str().unwrap_or("").to_string();
    let warns = out_r
        .iter()
        .filter(|(k, v)| v.get("status").and_then(|s| s.as_str()) == Some("warn") && k.as_str() != "points")
        .count();
    let mut s = 0.0;
    if let Some(lr) = c.get("like_ratio").and_then(|v| v.as_f64()) {
        if let Some(gm) = genre_median {
            if gm != 0.0 {
                s += (lr / gm).min(3.0);
            }
        }
    }
    let praise = c.get("praise").and_then(|v| v.as_f64()).unwrap_or(0.0);
    s += (praise / 5.0).min(2.0);
    let pts = kf(&hn, "points");
    s += (1.0 + pts).log10().min(3.0);
    s -= warns as f64 * 0.5;
    let score = (s * 100.0).round() / 100.0;
    (verdict_, out_r, score)
}

fn _unused() {
    let _ = (is_word('a'), k, ki, Value::Null, HashMap::<String, String>::new());
}
