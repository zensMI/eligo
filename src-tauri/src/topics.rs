//! Wikipedia topics a video actually covers, for the Read tab on the Watch page.
//! Ported from Genretube app/topics.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::{cache_dir, par_map};
use crate::wiki;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

const STOP_S: &str = "a an the of and or to in on at for by with is are be it its this that what why how who does do did mean say about \
pick both ultimate strategy your you my our their his her we they them me not no yes just really like gonna going get got \
make made thing things people person very much many some any every all one two three first second also then than there here now \
when where which while because would could should might will can can't don't it's that's i'm you're we're they're there's let's \
okay yeah well right so but if as out up down over again only even still into onto from these those such each other another same \
different new old good bad great big small long short little lot lots kind sort way ways time times year years know think want \
everything nothing something anything changes change part episode intro introduction conclusion outro ending sponsor example examples";

const BROAD_S: &str = "philosophy mathematics probability science physics economics psychology money computer supercomputer game time decision \
prediction choice paradox problem box logic reason theory evidence causality utility strategy dilemma rational history \
world war music food water energy video youtube internet";

const BROAD_PH_S: &str = "thought experiment|decision problem|nuclear weapon|nuclear warfare|game show|united states|world war";

fn stop() -> &'static HashSet<&'static str> {
    static S: OnceLock<HashSet<&'static str>> = OnceLock::new();
    S.get_or_init(|| STOP_S.split_whitespace().collect())
}

fn broad() -> &'static HashSet<&'static str> {
    static B: OnceLock<HashSet<&'static str>> = OnceLock::new();
    B.get_or_init(|| BROAD_S.split_whitespace().collect())
}

fn broad_ph() -> &'static HashSet<&'static str> {
    static B: OnceLock<HashSet<&'static str>> = OnceLock::new();
    B.get_or_init(|| BROAD_PH_S.split('|').collect())
}

const SUF: [&str; 15] = [
    "ically", "ality", "ally", "ities", "ity", "ists", "ism", "ist", "ies", "ied", "ing", "ed", "ly", "es", "s",
];

/// Björn -> Bjorn: titles and transcripts often drop accents, Wikipedia keeps them.
pub fn fold(s: &str) -> String {
    s.nfkd().filter(|c| !is_combining_mark(*c)).collect()
}

fn words_rx() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[a-z0-9']+").unwrap())
}

pub fn words(s: &str) -> Vec<String> {
    let low = fold(s).to_lowercase().replace('’', "'");
    words_rx()
        .find_iter(&low)
        .map(|m| {
            let w = m.as_str();
            if w.ends_with("'s") {
                w[..w.len() - 2].to_string()
            } else {
                w.to_string()
            }
        })
        .collect()
}

pub fn stem(w: &str) -> String {
    for suf in SUF {
        if w.ends_with(suf) && w.len() - suf.len() >= 4 {
            return w[..w.len() - suf.len()].to_string();
        }
    }
    w.to_string()
}

pub fn stems(s: &str, drop_stop: bool) -> Vec<String> {
    let st = stop();
    words(s)
        .into_iter()
        .filter(|w| !(drop_stop && st.contains(w.as_str())))
        .map(|w| stem(&w))
        .collect()
}

pub fn key(title: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let rx = R.get_or_init(|| Regex::new(r"\s*\(.*?\)").unwrap());
    rx.replace_all(title, "").trim().to_string()
}

fn acro_go(l: &[u8], w: &[String], c: usize, j: usize) -> bool {
    if j == w.len() {
        return c == l.len();
    }
    if c >= l.len() || w[j].as_bytes().first() != Some(&l[c]) {
        return false;
    }
    let mut p = 1usize;
    let mut k = c + 1;
    if acro_go(l, w, k, j + 1) {
        return true;
    }
    while k < l.len() {
        let found = w[j][p..].find(l[k] as char);
        let i = match found {
            Some(i) => p + i,
            None => break,
        };
        p = i + 1;
        k += 1;
        if acro_go(l, w, k, j + 1) {
            return true;
        }
    }
    false
}

fn acro(l: &str, w: &[String]) -> bool {
    acro_go(l.as_bytes(), w, 0, 0)
}

pub fn abbr(phrase: &str, title: &str) -> bool {
    static AZ: OnceLock<Regex> = OnceLock::new();
    static UP: OnceLock<Regex> = OnceLock::new();
    let az = AZ.get_or_init(|| Regex::new(r"[A-Za-z0-9]+").unwrap());
    let up = UP.get_or_init(|| Regex::new(r"^[A-Z]{2,6}$").unwrap());
    let st = stop();
    let pw: Vec<String> = words(phrase)
        .into_iter()
        .filter(|w| !st.contains(w.as_str()))
        .collect();
    let kt = key(title);
    let tw: Vec<&str> = az.find_iter(&kt).map(|m| m.as_str()).collect();
    let mut used = vec![false; pw.len()];
    if pw.len() < 2 {
        return false;
    }
    let mut short = false;
    for w in tw {
        let l = w.to_lowercase();
        if st.contains(l.as_str()) {
            continue;
        }
        let mut k: Option<usize> = None;
        for (j, x) in pw.iter().enumerate() {
            if !used[j] && stem(x) == stem(&l) {
                k = Some(j);
                break;
            }
        }
        if let Some(k) = k {
            used[k] = true;
            continue;
        }
        if !up.is_match(w) {
            return false;
        }
        let mut hit = false;
        for a in 0..pw.len() {
            for e in (a + 2)..=pw.len() {
                if !hit && !used[a..e].iter().any(|x| *x) && acro(&l, &pw[a..e]) {
                    for u in used.iter_mut().take(e).skip(a) {
                        *u = true;
                    }
                    hit = true;
                }
            }
        }
        if !hit {
            return false;
        }
        short = true;
    }
    short && used.iter().all(|x| *x)
}

pub fn clean_q(t: &str) -> String {
    static SEP: OnceLock<Regex> = OnceLock::new();
    static SEP1: OnceLock<Regex> = OnceLock::new();
    static SEP2: OnceLock<Regex> = OnceLock::new();
    static BR: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();
    static QW: OnceLock<Regex> = OnceLock::new();
    static WORK: OnceLock<Regex> = OnceLock::new();
    static ART: OnceLock<Regex> = OnceLock::new();
    static SP: OnceLock<Regex> = OnceLock::new();
    static END: OnceLock<Regex> = OnceLock::new();
    let sep = SEP.get_or_init(|| Regex::new(r"\s[|•·–—-]\s").unwrap());
    let sep1 = SEP1.get_or_init(|| Regex::new(r"\s*[|•·]\s+|\s+[|•·]\s+").unwrap());
    let sep2 = SEP2.get_or_init(|| Regex::new(r"\s+[-–—]\s+").unwrap());
    let br = BR.get_or_init(|| Regex::new(r"\s*[\(\[][^)\]]*[\)\]]").unwrap());
    let num = NUM.get_or_init(|| Regex::new(r"(?i)^\s*(\d+[.):]\s*|chapter\s+\d+\s*[:.-]?\s*)").unwrap());
    let qw = QW.get_or_init(|| {
        Regex::new(r"(?i)^(what|why|how|who|when|where)\s+(is|are|does|do|did|was|were)\s+(it\s+mean\s+to\s+be\s+)?").unwrap()
    });
    let work = WORK.get_or_init(|| Regex::new(r"(?i)\b(work|works|really|actually|explained|explain)\b").unwrap());
    let art = ART.get_or_init(|| Regex::new(r"(?i)^(a|an|the)\s+").unwrap());
    let sp = SP.get_or_init(|| Regex::new(r"\s+").unwrap());
    let end = END.get_or_init(|| Regex::new(r"[?!.]+$").unwrap());
    let mut out = t.to_string();
    if sep.is_match(&out) {
        let mut cut: Option<usize> = None;
        if let Some(m) = sep1.find(&out) {
            cut = Some(m.start());
        }
        for m in sep2.find_iter(&out) {
            let tail = &out[m.end()..];
            if !tail.contains('-') && !tail.contains('–') && !tail.contains('—') {
                if cut.map(|c| m.start() < c).unwrap_or(true) {
                    cut = Some(m.start());
                }
                break;
            }
        }
        if let Some(c) = cut {
            out = out[..c].to_string();
        }
    }
    out = br.replace_all(&out, "").to_string();
    out = num.replace(&out, "").to_string();
    out = qw.replace(&out, "").to_string();
    out = work.replace_all(&out, "").to_string();
    out = out.trim().to_string();
    out = art.replace(&out, "").to_string();
    out = sp.replace_all(&out, " ").to_string();
    out = end.replace(&out, "").to_string();
    out.trim().to_string()
}

fn wsearch(q: &str) -> Vec<Value> {
    wiki::search(q, "en", 8).unwrap_or_default()
}

fn passing() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(country|countries|head of|government|cabinet|official|position|city|capital|river|company|organization)\b").unwrap()
    })
}

fn media() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)(referred to by the same term|disambiguation)|\b(series|episode|film|band|album|song|single|video game|television|tv|novel|character|record label|youtuber|youtube channel)\b").unwrap()
    })
}

fn desc_of(v: &Value) -> String {
    v.get("desc").and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn title_of(v: &Value) -> String {
    v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string()
}

struct Topic {
    t: String,
    at: Option<f64>,
    src: String,
    how: String,
    alias: Option<String>,
    n: i64,
    dup: bool,
}

pub fn build(_vid: &str, play: &Value, cues: &[Value]) -> Value {
    static CAPS: OnceLock<Regex> = OnceLock::new();
    static WORDG: OnceLock<Regex> = OnceLock::new();
    static LINK: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let caps_rx = CAPS.get_or_init(|| {
        Regex::new(r"\b(Dr\.\s[A-Z][a-z]+|[A-Z][a-z]+(?:'s)?(?:\s(?:of\s)?[A-Z][a-z]+(?:'s)?){1,2})\b").unwrap()
    });
    let wordg = WORDG.get_or_init(|| Regex::new(r"[A-Za-z0-9'’]+").unwrap());
    let tag_rx = TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let link_rx = LINK.get_or_init(|| Regex::new(r##"<a data-wiki="([^"]+)" href="#">(.*?)</a>"##).unwrap());

    let chapters: Vec<(f64, String)> = play
        .get("chapters")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|c| {
                    (
                        c.get("start").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        c.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let title = play
        .get("title")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    // stream: (stem, start)
    let mut stream: Vec<(String, f64)> = Vec::new();
    for c in cues {
        let s = c.get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let t = c.get(2).and_then(|x| x.as_str()).unwrap_or("");
        for w in words(t) {
            stream.push((stem(&w), s));
        }
    }
    let find = |phrase: &str| -> (Option<f64>, i64) {
        let seq: Vec<String> = words(phrase).iter().map(|w| stem(w)).collect();
        if seq.is_empty() {
            return (None, 0);
        }
        let mut n = 0i64;
        let mut first: Option<f64> = None;
        if stream.len() >= seq.len() {
            for i in 0..=(stream.len() - seq.len()) {
                if (0..seq.len()).all(|j| stream[i + j].0 == seq[j]) {
                    n += 1;
                    if first.is_none() {
                        first = Some(stream[i].1);
                    }
                }
            }
        }
        (first, n)
    };

    let mut topics: Vec<(String, Topic)> = Vec::new();
    fn add_topic(topics: &mut Vec<(String, Topic)>, t: String, at: Option<f64>, src: &str, how: &str, alias: Option<String>) {
        let kt = key(&t);
        let joined = words(&kt).join(" ");
        if broad_ph().contains(joined.as_str()) {
            return;
        }
        if let Some(tp) = topics.iter_mut().find(|(k, _)| k == &t) {
            if let Some(a) = at {
                if tp.1.at.map(|x| a < x).unwrap_or(true) {
                    tp.1.at = Some(a);
                }
            }
            return;
        }
        topics.push((
            t.clone(),
            Topic {
                t,
                at,
                src: src.to_string(),
                how: how.to_string(),
                alias,
                n: 0,
                dup: false,
            },
        ));
    }

    // 1. chapters (or the title when there are none)
    let is_chapters = chapters.len() >= 2;
    let heads: Vec<(f64, String)> = if is_chapters {
        chapters.clone()
    } else {
        vec![(0.0, title.clone())]
    };
    let stop_alt = {
        let st = stop();
        let mut v: Vec<&str> = st.iter().copied().collect();
        v.sort_by(|a, b| b.len().cmp(&a.len()));
        v.join("|")
    };
    let stop_rx = Regex::new(&format!(r"(?i)\b(?:{})\b", stop_alt)).unwrap();
    let mut qs: Vec<(usize, f64, String, String, Vec<String>)> = Vec::new();
    for (i, (start, name)) in heads.iter().enumerate() {
        let q = clean_q(name);
        let runs: Vec<String> = stop_rx
            .split(&q)
            .map(|r| r.trim().to_string())
            .filter(|r| r.len() >= 6)
            .collect();
        let oth: Vec<String> = runs
            .into_iter()
            .filter(|r| r.to_lowercase() != q.to_lowercase())
            .take(3)
            .collect();
        qs.push((i, *start, name.clone(), q, oth));
    }
    let qs_in = qs.clone();
    let found: Vec<(Vec<Value>, Vec<Vec<Value>>)> = par_map(qs_in, |x| {
        let res = wsearch(&x.3);
        let extra = x
            .4
            .iter()
            .map(|r| {
                let mut v = wsearch(r);
                v.truncate(3);
                v
            })
            .collect();
        (res, extra)
    });
    // and every run of one to four words in a heading, looked up as an exact title
    let mut hgram: HashMap<String, HashSet<usize>> = HashMap::new();
    for (i, _start, _name, q, _runs) in &qs {
        let fq = fold(q);
        let saved: Vec<String> = wordg
            .find_iter(&fq)
            .map(|m| {
                let w = m.as_str();
                if w.to_lowercase().ends_with("'s") || w.to_lowercase().ends_with("’s") {
                    w[..w.len() - 2].to_string()
                } else {
                    w.to_string()
                }
            })
            .collect();
        for n in [4usize, 3, 2, 1] {
            if saved.len() < n {
                continue;
            }
            for j in 0..=(saved.len() - n) {
                let g: Vec<String> = saved[j..j + n].to_vec();
                let lw: Vec<String> = g.iter().map(|w| w.to_lowercase()).collect();
                if stop().contains(lw[0].as_str())
                    || stop().contains(lw[lw.len() - 1].as_str())
                    || lw.iter().any(|w| w.chars().any(|c| c.is_ascii_digit()))
                    || (n == 1 && (lw[0].len() < 4 || broad().contains(lw[0].as_str())))
                {
                    continue;
                }
                let plain = g.join(" ");
                let cap: Vec<String> = g
                    .iter()
                    .map(|w| {
                        let mut cs = w.chars();
                        match cs.next() {
                            Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
                            None => String::new(),
                        }
                    })
                    .collect();
                for v in [plain, cap.join(" ")] {
                    hgram.entry(v).or_default().insert(*i);
                }
            }
        }
    }
    let hkeys: Vec<String> = hgram.keys().cloned().collect();
    let hexact = wiki::titles(&hkeys, "en").unwrap_or_default();

    let mut main: Option<String> = None;
    for ((i, start, name, _q, _runs), (res, extra)) in qs.iter().zip(found.iter()) {
        let mut all: Vec<Value> = res.clone();
        for l in extra {
            all.extend(l.iter().cloned());
        }
        let cst: HashSet<String> = stems(name, true).into_iter().collect();
        let nm = format!(" {} ", stems(name, true).join(" "));
        let mut hits: Vec<(usize, i64, String)> = Vec::new();
        let mut fallback: Option<String> = None;
        for (rank, p) in all.iter().take(11).enumerate() {
            let pt = title_of(p);
            let kp = key(&pt);
            let tst = stems(&kp, true);
            if tst.is_empty() || media().is_match(&desc_of(p)) {
                continue;
            }
            let joined = format!(" {} ", stems(&kp, true).join(" "));
            if nm.contains(&joined) {
                hits.push((tst.len(), -(rank as i64), pt));
            } else if fallback.is_none()
                && rank == 0
                && tst.iter().any(|x| cst.contains(x))
                && *i == 0
            {
                fallback = Some(pt);
            }
        }
        for (g, r) in hexact.iter() {
            if !hgram.get(g).map(|s| s.contains(i)).unwrap_or(false) {
                continue;
            }
            let d = desc_of(r);
            if media().is_match(&d) {
                continue;
            }
            let rt = title_of(r);
            let rk = key(&rt);
            let rset: HashSet<String> = stems(&rk, true).into_iter().collect();
            let gset: HashSet<String> = stems(g, true).into_iter().collect();
            if rset.difference(&gset).next().is_none() {
                hits.push((stems(&rk, true).len(), 1, rt));
            } else if abbr(g, &rt) {
                let n = words(g).iter().filter(|w| !stop().contains(w.as_str())).count();
                hits.push((n, 1, rt));
            }
        }
        hits.sort_by(|a, b| b.cmp(a));
        let (how, how2) = if is_chapters {
            ("chapter", format!("Chapter {}", i + 1))
        } else {
            ("title", "From the title".to_string())
        };
        let pick: Vec<String> = if !hits.is_empty() {
            let mut v = vec![hits[0].2.clone()];
            for h in hits.iter().skip(1) {
                if h.0 >= 2 {
                    v.push(h.2.clone());
                }
            }
            v
        } else if let Some(f) = fallback {
            vec![f]
        } else {
            vec![]
        };
        for t in &pick {
            add_topic(&mut topics, t.clone(), Some(*start), how, &how2, None);
        }
        if main.is_none() && !pick.is_empty() {
            main = Some(pick[0].clone());
        }
    }

    // 2. names said in the video
    let mut caps: Vec<(String, f64)> = Vec::new();
    for c in cues {
        let s = c.get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let t = c.get(2).and_then(|x| x.as_str()).unwrap_or("");
        for m in caps_rx.find_iter(t) {
            let pre = &t[..m.start()];
            if pre.is_empty() || pre.ends_with(". ") || pre.ends_with("? ") || pre.ends_with("! ") {
                continue;
            }
            let ph = m.as_str().to_string();
            let first = ph.split_whitespace().next().unwrap_or("");
            if ["I", "The", "And", "But", "So", "Okay", "Yeah", "Well", "Thanks", "Thank"].contains(&first) {
                continue;
            }
            if !caps.iter().any(|(k, _)| k == &ph) {
                caps.push((ph, s));
            }
        }
    }
    caps.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    caps.truncate(30);

    // 2b. two-word phrases said at least twice
    let mut bi: Vec<(String, i64)> = Vec::new();
    let mut bfirst: Vec<(String, f64)> = Vec::new();
    let mut toks: Vec<(String, f64)> = Vec::new();
    for c in cues {
        let s = c.get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let t = c.get(2).and_then(|x| x.as_str()).unwrap_or("");
        for w in words(t) {
            toks.push((w, s));
        }
    }
    for i in 0..toks.len().saturating_sub(1) {
        let a1 = &toks[i].0;
        let a2 = &toks[i + 1].0;
        if stop().contains(a1.as_str()) || stop().contains(a2.as_str()) || a1.len() < 5 || a2.len() < 5 {
            continue;
        }
        let ph = format!("{} {}", a1, a2);
        if let Some(e) = bi.iter_mut().find(|e| e.0 == ph) {
            e.1 += 1;
        } else {
            bi.push((ph.clone(), 1));
        }
        if !bfirst.iter().any(|e| e.0 == ph) {
            bfirst.push((ph, toks[i].1));
        }
    }
    let cand_names: Vec<String> = caps.iter().map(|(p, _)| p.clone()).collect();
    let cex = wiki::titles(&cand_names, "en").unwrap_or_default();
    for (ph, s) in &caps {
        if let Some(r) = cex.get(ph) {
            let rt = title_of(r);
            let rk = key(&rt);
            let a: HashSet<String> = stems(&rk, true).into_iter().collect();
            let b: HashSet<String> = stems(ph, true).into_iter().collect();
            let sym = a.symmetric_difference(&b).next().is_none();
            let d = desc_of(r);
            if sym
                && !broad().contains(words(&rk).join(" ").as_str())
                && !passing().is_match(&d)
                && !media().is_match(&d)
            {
                add_topic(&mut topics, rt, Some(*s), "said", "Named in the video", Some(ph.clone()));
            }
        }
    }
    let cand: Vec<(String, f64)> = caps
        .iter()
        .filter(|(p, _)| !cex.contains_key(p))
        .take(10)
        .cloned()
        .collect();
    let r1: Vec<Vec<Value>> = par_map(cand.clone(), |x| wsearch(&x.0));
    for ((ph, s), res) in cand.iter().zip(r1.iter()) {
        if res.is_empty() {
            continue;
        }
        let p = &res[0];
        let pt = title_of(p);
        let k = key(&pt);
        let eq = words(&k).iter().map(|w| stem(w)).collect::<Vec<_>>()
            == words(ph).iter().map(|w| stem(w)).collect::<Vec<_>>();
        let sk: HashSet<String> = stems(&k, true).into_iter().collect();
        let sph: HashSet<String> = stems(ph, true).into_iter().collect();
        if eq || (sk.is_superset(&sph) && sph.len() >= 2) {
            let d = desc_of(p);
            if broad().contains(words(&k).join(" ").as_str())
                || passing().is_match(&d)
                || media().is_match(&d)
            {
                continue;
            }
            add_topic(&mut topics, pt, Some(*s), "said", "Named in the video", Some(ph.clone()));
        }
    }

    // 2c. phrases said in the video that are Wikipedia articles
    let mut raw: Vec<(String, f64)> = Vec::new();
    for c in cues {
        let s = c.get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let t = c.get(2).and_then(|x| x.as_str()).unwrap_or("");
        for m in wordg.find_iter(&fold(t)) {
            raw.push((m.as_str().to_string(), s));
        }
    }
    let mut grams: Vec<(String, i64)> = Vec::new();
    let mut gfirst: Vec<(String, f64)> = Vec::new();
    let mut gcap: Vec<(String, String)> = Vec::new();
    for n in [3usize, 2] {
        if raw.len() < n {
            continue;
        }
        for i in 0..=(raw.len() - n) {
            let ws: Vec<String> = raw[i..i + n].iter().map(|x| x.0.clone()).collect();
            let lw: Vec<String> = ws.iter().map(|w| w.to_lowercase().replace('’', "'")).collect();
            if stop().contains(lw[0].as_str())
                || stop().contains(lw[lw.len() - 1].as_str())
                || lw.iter().any(|w| w.len() < 3 || w.chars().all(|c| c.is_ascii_digit()) || w.contains('\''))
            {
                continue;
            }
            if n == 3 && stop().contains(lw[1].as_str()) && !["of", "and", "the", "in", "on", "de"].contains(&lw[1].as_str()) {
                continue;
            }
            let ph = lw.join(" ");
            if let Some(e) = grams.iter_mut().find(|e| e.0 == ph) {
                e.1 += 1;
            } else {
                grams.push((ph.clone(), 1));
            }
            if !gfirst.iter().any(|e| e.0 == ph) {
                gfirst.push((ph.clone(), raw[i].1));
            }
            let all_cap = ws
                .iter()
                .filter(|w| !stop().contains(w.to_lowercase().as_str()))
                .all(|w| w.chars().next().map(|c| c.is_uppercase()).unwrap_or(false));
            if all_cap && !gcap.iter().any(|e| e.0 == ph) {
                gcap.push((ph, ws.join(" ")));
            }
        }
    }
    let have: HashSet<String> = topics
        .iter()
        .map(|(_, t)| stems(&key(&t.t), true).join(" "))
        .collect();
    let mut gsorted = grams.clone();
    gsorted.sort_by(|a, b| b.1.cmp(&a.1));
    let gc: Vec<String> = gsorted
        .iter()
        .filter(|(ph, n)| {
            (ph.split_whitespace().count() == 3 || *n >= 3 || gcap.iter().any(|e| &e.0 == ph))
                && !broad_ph().contains(ph.as_str())
                && !have.contains(&stems(ph, true).join(" "))
        })
        .map(|(ph, _)| ph.clone())
        .take(150)
        .collect();
    let mut ask: Vec<(String, String)> = Vec::new();
    for ph in &gc {
        ask.push((ph.clone(), ph.clone()));
        let titlec: String = ph
            .split(' ')
            .map(|w| {
                let mut cs = w.chars();
                match cs.next() {
                    Some(c) => c.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if titlec != *ph {
            ask.push((titlec, ph.clone()));
        }
        if let Some((_, cap)) = gcap.iter().find(|e| &e.0 == ph) {
            if !ask.iter().any(|e| &e.0 == cap) {
                ask.push((cap.clone(), ph.clone()));
            }
        }
    }
    let ask_keys: Vec<String> = ask.iter().map(|e| e.0.clone()).collect();
    let hit = wiki::titles(&ask_keys, "en").unwrap_or_default();
    let mut got: Vec<(String, String)> = Vec::new();
    for (name, r) in hit.iter() {
        let ph = match ask.iter().find(|e| &e.0 == name) {
            Some(e) => e.1.clone(),
            None => continue,
        };
        let d = desc_of(r);
        if got.iter().any(|e| e.0 == ph)
            || media().is_match(&d)
            || passing().is_match(&d)
            || broad().contains(words(&key(&title_of(r))).join(" ").as_str())
        {
            continue;
        }
        let rt = title_of(r);
        let rk = key(&rt);
        let rset: HashSet<String> = stems(&rk, true).into_iter().collect();
        let pset: HashSet<String> = stems(&ph, true).into_iter().collect();
        if rset.difference(&pset).next().is_some() && !abbr(&ph, &rt) {
            continue;
        }
        got.push((ph, rt));
    }
    let mut got_sorted = got.clone();
    got_sorted.sort_by(|a, b| {
        let na = a.0.split_whitespace().count();
        let nb = b.0.split_whitespace().count();
        nb.cmp(&na).then_with(|| {
            let ga = grams.iter().find(|e| e.0 == a.0).map(|e| e.1).unwrap_or(0);
            let gb = grams.iter().find(|e| e.0 == b.0).map(|e| e.1).unwrap_or(0);
            gb.cmp(&ga)
        })
    });
    for (ph, rt) in got_sorted.into_iter().take(10) {
        let n = grams.iter().find(|e| e.0 == ph).map(|e| e.1).unwrap_or(1);
        let gf = gfirst.iter().find(|e| e.0 == ph).map(|e| e.1).unwrap_or(0.0);
        let how = if n > 1 {
            format!("Said {} times", n)
        } else {
            "Said once".to_string()
        };
        add_topic(&mut topics, rt, Some(gf), "said", &how, Some(ph));
    }

    if let Some(m) = &main {
        if !topics.iter().any(|(k, _)| k == m) {
            main = None;
        }
    }
    let ov = |t: &str| -> usize {
        let tst: HashSet<String> = stems(&title, true).into_iter().collect();
        let ks: HashSet<String> = stems(&key(t), true).into_iter().collect();
        ks.intersection(&tst).count()
    };
    if !topics.is_empty() {
        let mut best: Option<&Topic> = None;
        for (_, tp) in &topics {
            let key_b = (ov(&tp.t), -(tp.at.unwrap_or(9e9)));
            let better = match best {
                None => true,
                Some(b) => {
                    let key_a = (ov(&b.t), -(b.at.unwrap_or(9e9)));
                    key_b > key_a
                }
            };
            if better {
                best = Some(tp);
            }
        }
        if let Some(b) = best {
            if ov(&b.t) >= 2 && (main.is_none() || ov(&b.t) > main.as_ref().map(|m| ov(m)).unwrap_or(0)) {
                main = Some(b.t.clone());
            }
        }
    }
    if main.is_none() && !topics.is_empty() {
        let mut best = &topics[0].1;
        for (_, tp) in &topics {
            if tp.at.unwrap_or(9e9) < best.at.unwrap_or(9e9) {
                best = tp;
            }
        }
        main = Some(best.t.clone());
    }
    let main = match main {
        Some(m) => m,
        None => return json!({"main": null, "topics": []}),
    };

    // 3. the main article's links that are said in the video
    let art = wiki::article(&main, "en").unwrap_or_else(|_| json!({"html": ""}));
    let mut links: Vec<(String, HashSet<String>)> = Vec::new();
    let html = art.get("html").and_then(|x| x.as_str()).unwrap_or("");
    for m in link_rx.captures_iter(html) {
        let t = m[1].replace("&#x27;", "'").replace("&amp;", "&");
        let txt = tag_rx.replace_all(&m[2], "").to_string();
        let entry = if let Some(e) = links.iter_mut().find(|e| e.0 == t) {
            e
        } else {
            links.push((t.clone(), HashSet::new()));
            links.last_mut().unwrap()
        };
        entry.1.insert(key(&t));
        entry.1.insert(txt);
    }
    if !stream.is_empty() {
        for (t, aliases) in links.clone() {
            if t == main || t.contains(':') {
                continue;
            }
            let mut best: Option<(f64, i64, String)> = None;
            for a in &aliases {
                let ws: Vec<String> = words(a).into_iter().filter(|w| !stop().contains(w.as_str())).collect();
                if ws.is_empty() || broad().contains(words(a).join(" ").as_str()) || (ws.len() == 1 && ws[0].len() < 6) {
                    continue;
                }
                let (at, n) = find(a);
                if n > 0 && (ws.len() >= 2 || n >= 2) {
                    let at = at.unwrap_or(0.0);
                    if best.as_ref().map(|b| at < b.0).unwrap_or(true) {
                        best = Some((at, n, a.clone()));
                    }
                }
            }
            if let Some((at, n, a)) = best {
                let how = format!("Said {} time{}", n, if n > 1 { "s" } else { "" });
                add_topic(&mut topics, t, Some(at), "said", &how, Some(a));
            }
        }
    }

    for (_, tp) in topics.iter_mut() {
        let a = tp.alias.clone().unwrap_or_else(|| key(&tp.t));
        let (at, n) = find(&a);
        tp.n = n;
        if let Some(at) = at {
            if tp.at.map(|x| at < x).unwrap_or(true) && tp.src != "chapter" {
                tp.at = Some(at);
            } else if tp.at.is_none() {
                tp.at = Some(at);
            }
        }
    }
    let mut order: Vec<usize> = (0..topics.len()).collect();
    order.sort_by(|&a, &b| {
        let ka = (topics[a].1.src != "chapter", topics[a].1.at.unwrap_or(9e9));
        let kb = (topics[b].1.src != "chapter", topics[b].1.at.unwrap_or(9e9));
        ka.0.cmp(&kb.0).then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut seen: HashSet<String> = HashSet::new();
    for &idx in &order {
        let x = &mut topics[idx].1;
        let al = stems(&x.alias.clone().unwrap_or_else(|| key(&x.t)), true).join(" ");
        if seen.contains(&al) && x.t != main {
            x.dup = true;
        }
        seen.insert(al);
    }
    topics.retain(|(_, v)| !v.dup);
    // which 16: the chapters' and the title's first, then the ones said most; shown in the order they come up
    let mut rest: Vec<&Topic> = topics.iter().map(|(_, v)| v).filter(|x| x.t != main).collect();
    rest.sort_by(|a, b| {
        let ka = (a.src == "said", -a.n, -(a.at.unwrap_or(9e9)) as i128);
        let kb = (b.src == "said", -b.n, -(b.at.unwrap_or(9e9)) as i128);
        ka.0.cmp(&kb.0)
            .then(ka.1.cmp(&kb.1))
            .then(ka.2.cmp(&kb.2))
    });
    rest.truncate(15);
    let mut rest_sorted: Vec<&Topic> = rest;
    rest_sorted.sort_by(|a, b| {
        a.at.unwrap_or(9e9)
            .partial_cmp(&b.at.unwrap_or(9e9))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut order_t: Vec<&Topic> = Vec::new();
    if let Some((_, m)) = topics.iter().find(|(k, _)| k == &main) {
        order_t.push(m);
    }
    order_t.extend(rest_sorted);
    let order_in: Vec<Value> = order_t
        .iter()
        .map(|x| {
            json!({
                "t": x.t, "at": x.at, "src": x.src, "how": x.how, "n": x.n,
                "alias": x.alias.clone().unwrap_or_else(|| key(&x.t))
            })
        })
        .collect();
    let cards: Vec<Value> = par_map(order_in, |x| {
        let t = x.get("t").and_then(|v| v.as_str()).unwrap_or("");
        let s = wiki::summary(t, "en").unwrap_or_else(|_| json!({}));
        let at = x.get("at").and_then(|v| v.as_f64());
        json!({
            "t": s.get("title").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(t),
            "desc": s.get("desc").and_then(|v| v.as_str()).unwrap_or(""),
            "thumb": s.get("thumb").cloned().unwrap_or(Value::Null),
            "extract": s.get("extract").and_then(|v| v.as_str()).unwrap_or(""),
            "at": at.map(|a| a.round_ties_even()),
            "src": x.get("src").cloned().unwrap_or(Value::Null),
            "how": x.get("how").cloned().unwrap_or(Value::Null),
            "n": x.get("n").cloned().unwrap_or(json!(0)),
            "alias": x.get("alias").cloned().unwrap_or(Value::Null),
        })
    });
    let mut out: Vec<Value> = Vec::new();
    let mut have: HashSet<String> = HashSet::new();
    for (i, c) in cards.into_iter().enumerate() {
        let ct = c.get("t").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ext = c.get("extract").and_then(|v| v.as_str()).unwrap_or("");
        if have.contains(&ct) || !(!ext.is_empty() || i == 0) {
            continue;
        }
        have.insert(ct);
        out.push(c);
    }
    let main_out = out
        .first()
        .and_then(|c| c.get("t"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or(main);
    json!({"main": main_out, "topics": out})
}

struct Busy {
    done: Mutex<bool>,
    cv: Condvar,
}

fn busy_map() -> &'static Mutex<HashMap<String, std::sync::Arc<Busy>>> {
    static B: OnceLock<Mutex<HashMap<String, std::sync::Arc<Busy>>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn get<F, G>(vid: &str, play_fn: F, transcript_fn: G) -> Value
where
    F: Fn(&str) -> Value,
    G: Fn(&str) -> Value,
{
    let dir = cache_dir().join("topics");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(format!("{}.v5.json", vid));
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(v) = serde_json::from_slice::<Value>(&b) {
            return v;
        }
    }
    let b = {
        let mut m = busy_map().lock().unwrap();
        if let Some(ev) = m.get(vid) {
            let ev = ev.clone();
            drop(m);
            let g = ev.done.lock().unwrap();
            let _ = ev.cv.wait_timeout_while(g, Duration::from_secs(120), |d| !*d);
            return std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({"main": null, "topics": []}));
        }
        let ev = std::sync::Arc::new(Busy {
            done: Mutex::new(false),
            cv: Condvar::new(),
        });
        m.insert(vid.to_string(), ev.clone());
        ev
    };
    let pl = play_fn(vid);
    let cs: Vec<Value> = transcript_fn(vid)
        .get("cues")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let res = build(vid, &pl, &cs);
    let has = res
        .get("topics")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    if has {
        let _ = std::fs::write(&p, serde_json::to_string(&res).unwrap_or_default());
    }
    {
        let mut m = busy_map().lock().unwrap();
        m.remove(vid);
    }
    {
        let mut d = b.done.lock().unwrap();
        *d = true;
        b.cv.notify_all();
    }
    res
}
