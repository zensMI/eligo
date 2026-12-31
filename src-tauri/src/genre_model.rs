//! Which genre does a new channel belong to? TF-IDF over the catalog channels, cosine similarity,
//! k nearest neighbours.
//! Ported from Genretube catalog/genre_model.py (2026-12-30).
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use crate::util::catalog_path;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

const K: usize = 7;
const MIN_SIM: f64 = 0.08;
const MIN_SHARE: f64 = 0.6;

const STOP: &str = "the and for with from this that what when your you are was were have has had will about video videos full part episode official how why who into they them just more most best ever every new our out not but all can its it's his her their there here than then also only very much many some any one two three first last top vs feat ft live day days year years time times make made get got watch channel subscribe shorts short clip clips 2018 2019 2020 2021 2022 2023 2024 2025 2026 ep pt";

fn stop() -> &'static std::collections::HashSet<&'static str> {
    static S: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    S.get_or_init(|| STOP.split_whitespace().collect())
}

pub fn tokens(text: &str) -> Vec<String> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let rx = WORD.get_or_init(|| Regex::new(r"[^\W\d_][\w']+").unwrap());
    let low = text.to_lowercase();
    let st = stop();
    let ws: Vec<String> = rx
        .find_iter(&low)
        .map(|m| m.as_str().to_string())
        .filter(|w| w.chars().count() > 2 && !st.contains(w.as_str()))
        .collect();
    let mut out = ws.clone();
    for i in 0..ws.len().saturating_sub(1) {
        out.push(format!("{} {}", ws[i], ws[i + 1]));
    }
    out
}

struct Model {
    ch: Vec<(String, String, String)>, // (g, s, name)
    idf: HashMap<String, f64>,
    vecs: Vec<HashMap<String, f64>>,
    post: HashMap<String, Vec<(usize, f64)>>,
}

impl Model {
    fn load() -> Model {
        let cat: Value = catalog_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let mut titles: HashMap<String, Vec<String>> = HashMap::new();
        if let Some(vs) = cat.get("videos").and_then(|v| v.as_array()) {
            for v in vs {
                let cid = ["cid", "channel_id", "ch"]
                    .iter()
                    .find_map(|k| v.get(*k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()))
                    .unwrap_or("")
                    .to_string();
                let t = ["t", "title"]
                    .iter()
                    .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
                    .unwrap_or("")
                    .to_string();
                titles.entry(cid).or_default().push(t);
            }
        }
        let mut chs: Vec<(String, String, String)> = Vec::new();
        if let Some(cs) = cat.get("channels").and_then(|v| v.as_array()) {
            for c in cs {
                let ok = c.get("verdict").and_then(|v| v.as_str()) == Some("passed");
                let g = c.get("g").and_then(|v| v.as_str()).unwrap_or("");
                if !ok || g.is_empty() {
                    continue;
                }
                let id = c.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let s = c.get("s").and_then(|v| v.as_str()).unwrap_or("");
                chs.push((g.to_string(), s.to_string(), name.to_string()));
                // keep the id list aligned with chs via a parallel vec below
                let _ = id;
            }
        }
        // rebuild with ids for titles lookup
        let mut ids: Vec<String> = Vec::new();
        if let Some(cs) = cat.get("channels").and_then(|v| v.as_array()) {
            for c in cs {
                let ok = c.get("verdict").and_then(|v| v.as_str()) == Some("passed");
                let g = c.get("g").and_then(|v| v.as_str()).unwrap_or("");
                if ok && !g.is_empty() {
                    ids.push(c.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string());
                }
            }
        }
        let mut docs: Vec<HashMap<String, usize>> = Vec::new();
        // per channel description: recompute by reading desc alongside
        let mut descs: Vec<String> = Vec::new();
        if let Some(cs) = cat.get("channels").and_then(|v| v.as_array()) {
            for c in cs {
                let ok = c.get("verdict").and_then(|v| v.as_str()) == Some("passed");
                let g = c.get("g").and_then(|v| v.as_str()).unwrap_or("");
                if ok && !g.is_empty() {
                    descs.push(c.get("desc").and_then(|v| v.as_str()).unwrap_or("").to_string());
                }
            }
        }
        for (i, id) in ids.iter().enumerate() {
            let mut s = descs.get(i).cloned().unwrap_or_default();
            if let Some(ts) = titles.get(id) {
                s.push(' ');
                s.push_str(&ts.join(" "));
            }
            let mut c: HashMap<String, usize> = HashMap::new();
            for t in tokens(&s) {
                *c.entry(t).or_insert(0) += 1;
            }
            docs.push(c);
        }
        let mut df: HashMap<String, usize> = HashMap::new();
        for d in &docs {
            for t in d.keys() {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        let n = docs.len() as f64;
        let mut idf: HashMap<String, f64> = HashMap::new();
        for (t, f) in df {
            if f >= 2 {
                idf.insert(t, ((n + 1.0) / (f as f64 + 1.0)).ln() + 1.0);
            }
        }
        let mut vecs: Vec<HashMap<String, f64>> = Vec::new();
        for d in &docs {
            let mut v: HashMap<String, f64> = HashMap::new();
            for (t, c) in d {
                if let Some(w) = idf.get(t) {
                    v.insert(t.clone(), (1.0 + (*c as f64).ln()) * w);
                }
            }
            let norm = v.values().map(|x| x * x).sum::<f64>().sqrt();
            let norm = if norm == 0.0 { 1.0 } else { norm };
            for x in v.values_mut() {
                *x /= norm;
            }
            vecs.push(v);
        }
        let mut post: HashMap<String, Vec<(usize, f64)>> = HashMap::new();
        for (i, v) in vecs.iter().enumerate() {
            for (t, w) in v {
                post.entry(t.clone()).or_default().push((i, *w));
            }
        }
        Model {
            ch: chs,
            idf,
            vecs,
            post,
        }
    }

    fn vec(&self, counts: &HashMap<String, usize>) -> HashMap<String, f64> {
        let mut v: HashMap<String, f64> = HashMap::new();
        for (t, c) in counts {
            if let Some(w) = self.idf.get(t) {
                v.insert(t.clone(), (1.0 + (*c as f64).ln()) * w);
            }
        }
        let norm = v.values().map(|x| x * x).sum::<f64>().sqrt();
        let norm = if norm == 0.0 { 1.0 } else { norm };
        for x in v.values_mut() {
            *x /= norm;
        }
        v
    }

    fn neighbours(&self, v: &HashMap<String, f64>, skip: Option<usize>) -> Vec<(usize, f64)> {
        let mut sim: HashMap<usize, f64> = HashMap::new();
        for (t, w) in v {
            if let Some(ps) = self.post.get(t) {
                for (i, w2) in ps {
                    *sim.entry(*i).or_insert(0.0) += w * w2;
                }
            }
        }
        if let Some(s) = skip {
            sim.remove(&s);
        }
        let mut out: Vec<(usize, f64)> = sim.into_iter().collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        out.truncate(K);
        out
    }

    /// (genre, sub-genre, why); genre and sub are None when unsure.
    fn place(
        &self,
        titles: &[String],
        desc: &str,
        skip: Option<usize>,
        min_sim: Option<f64>,
        min_share: Option<f64>,
    ) -> (Option<String>, Option<String>, String) {
        let mut all = vec![desc.to_string()];
        for t in titles {
            all.push(t.clone());
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for t in tokens(&all.join(" ")) {
            *counts.entry(t).or_insert(0) += 1;
        }
        let v = self.vec(&counts);
        let nb = self.neighbours(&v, skip);
        let min_sim = min_sim.unwrap_or(MIN_SIM);
        let min_share = min_share.unwrap_or(MIN_SHARE);
        if nb.is_empty() {
            return (None, None, "no words to go on".to_string());
        }
        if nb[0].1 < min_sim {
            return (
                None,
                None,
                format!("not like any catalog channel (best match {:.2})", nb[0].1),
            );
        }
        let mut gw: Vec<(String, f64)> = Vec::new();
        let mut sw: Vec<((String, String), f64)> = Vec::new();
        for (i, s) in &nb {
            let (g, sub, _) = &self.ch[*i];
            if let Some(e) = gw.iter_mut().find(|e| &e.0 == g) {
                e.1 += s;
            } else {
                gw.push((g.clone(), *s));
            }
            let key = (g.clone(), sub.clone());
            if let Some(e) = sw.iter_mut().find(|e| e.0 == key) {
                e.1 += s;
            } else {
                sw.push((key, *s));
            }
        }
        let mut g = gw[0].clone();
        for e in &gw[1..] {
            if e.1 > g.1 {
                g = e.clone();
            }
        }
        let total: f64 = gw.iter().map(|e| e.1).sum();
        let share = if total != 0.0 { g.1 / total } else { 0.0 };
        if share < min_share {
            return (
                None,
                None,
                format!("between genres ({:.0}% {})", share * 100.0, g.0),
            );
        }
        let mut best: Option<(&String, f64)> = None;
        for (k, w) in &sw {
            if k.0 == g.0 && best.map(|b| *w > b.1).unwrap_or(true) {
                best = Some((&k.1, *w));
            }
        }
        let sub = best.map(|b| b.0.clone()).unwrap_or_default();
        let name = &self.ch[nb[0].0].2;
        (
            Some(g.0.clone()),
            Some(sub),
            format!(
                "like {} and other {} channels ({:.0}%)",
                name,
                g.0,
                share * 100.0
            ),
        )
    }
}

fn model_cell() -> &'static RwLock<Option<Model>> {
    static M: OnceLock<RwLock<Option<Model>>> = OnceLock::new();
    M.get_or_init(|| RwLock::new(None))
}

fn with_model<R, F: FnOnce(&Model) -> R>(f: F) -> R {
    {
        let m = model_cell().read().unwrap();
        if let Some(m) = m.as_ref() {
            return f(m);
        }
    }
    let built = Model::load();
    let mut m = model_cell().write().unwrap();
    if m.is_none() {
        *m = Some(built);
    }
    f(m.as_ref().unwrap())
}

pub fn place(
    titles: &[String],
    desc: &str,
    skip: Option<usize>,
    min_sim: Option<f64>,
    min_share: Option<f64>,
) -> (Option<String>, Option<String>, String) {
    with_model(|m| m.place(titles, desc, skip, min_sim, min_share))
}
