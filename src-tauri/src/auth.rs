//! Optional YouTube sign-in for the desktop app.
//! The sign-in runs in a separate app window on Google's own page. Its session cookies stay in this
//! computer's config folder (owner-only), and only requests to YouTube carry them, as the Android app does.
//! Copyright (C) Genretube authors. GPL-3.0-or-later.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static BUSY: Mutex<bool> = Mutex::new(false);

/// Remember the running desktop app, so sign-in can open its window.
pub fn set_app(h: tauri::AppHandle) {
    let _ = APP.set(h);
}

pub fn has_app() -> bool {
    APP.get().is_some()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dir() -> PathBuf {
    if let Ok(p) = std::env::var("ELIGO_CONFIG") {
        return PathBuf::from(p);
    }
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(x).join("eligo");
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".config").join("eligo");
    }
    PathBuf::from("eligo-config")
}

fn session_path() -> PathBuf {
    dir().join("yt-session.json")
}

pub fn load_cookies() -> Vec<(String, String)> {
    let raw = match std::fs::read_to_string(session_path()) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    let v: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return vec![],
    };
    v.get("cookies")
        .and_then(|c| c.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let arr = x.as_array()?;
                    Some((arr.first()?.as_str()?.to_string(), arr.get(1)?.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save_cookies(list: &[(String, String)]) -> Result<(), String> {
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let body = json!({"cookies": list.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()});
    let p = session_path();
    std::fs::write(&p, serde_json::to_vec(&body).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn cookie_val<'a>(list: &'a [(String, String)], name: &str) -> Option<&'a str> {
    list.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// Signed in when Google's session cookie is present.
pub fn signed_in() -> bool {
    let c = load_cookies();
    ["SAPISID", "__Secure-3PAPISID"]
        .iter()
        .any(|n| cookie_val(&c, n).map(|v| !v.is_empty()).unwrap_or(false))
}

pub fn signout() {
    let _ = std::fs::remove_file(session_path());
    let Some(app) = APP.get() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        use tauri::Manager;
        for (_, w) in app.webview_windows() {
            if let Ok(cs) = w.cookies_for_url("https://www.youtube.com".parse().unwrap()) {
                for c in cs {
                    let _ = w.delete_cookie(c);
                }
            }
        }
    });
}

/// Headers YouTube's web page sends with its session (Cookie plus the SAPISIDHASH proof).
/// Returns (name, value) pairs; empty when there is no session.
pub fn yt_headers(url: &str) -> Vec<(&'static str, String)> {
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(|s| s.to_string())).unwrap_or_default();
    if !["www.youtube.com", "m.youtube.com", "music.youtube.com", "s.youtube.com"].contains(&host.as_str()) {
        return vec![];
    }
    let list = load_cookies();
    let all: Vec<String> = list.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
    let ck = all.join("; ");
    if ck.is_empty() {
        return vec![];
    }
    let origin = if host == "www.youtube.com" || host == "m.youtube.com" { "https://www.youtube.com" } else { "https://music.youtube.com" };
    let ts = now_secs();
    let mut auth = String::new();
    for (name, kind) in [("SAPISID", "SAPISIDHASH"), ("__Secure-1PAPISID", "SAPISID1PHASH"), ("__Secure-3PAPISID", "SAPISID3PHASH")] {
        if let Some(v) = cookie_val(&list, name) {
            if v.is_empty() {
                continue;
            }
            if !auth.is_empty() {
                auth.push(' ');
            }
            auth.push_str(&format!("{} {}_{}", kind, ts, sha1_hex(&format!("{} {} {}", ts, v, origin))));
        }
    }
    let mut out: Vec<(&'static str, String)> = vec![("Cookie", ck)];
    if !auth.is_empty() {
        out.push(("Authorization", auth));
    }
    out.push(("X-Origin", origin.to_string()));
    out.push(("Origin", origin.to_string()));
    out.push(("Referer", format!("{}/", origin)));
    out.push(("X-Goog-AuthUser", "0".to_string()));
    out
}

/// SHA-1 hex digest (FIPS 180-4), used only for the SAPISIDHASH header.
pub fn sha1_hex(s: &str) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let data = s.as_bytes();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, b) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|x| format!("{:08x}", x)).collect()
}

/// Open Google's sign-in page in a new app window and wait for the session cookies.
/// Returns at once; the front end polls /api/signedin.
pub fn start_signin() -> Value {
    if APP.get().is_none() {
        return json!({"ok": false, "error": "Sign in needs the Eligo desktop window"});
    }
    if signed_in() {
        return json!({"ok": true});
    }
    let mut busy = BUSY.lock().unwrap();
    if *busy {
        return json!({"ok": true});
    }
    *busy = true;
    drop(busy);
    let app = APP.get().unwrap().clone();
    std::thread::spawn(move || {
        let _ = signin_flow(&app);
        if let Ok(mut b) = BUSY.lock() {
            *b = false;
        }
    });
    json!({"ok": true})
}

fn signin_flow(app: &tauri::AppHandle) -> Result<bool, String> {
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
    const LABEL: &str = "yt-signin";
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.close();
        std::thread::sleep(Duration::from_millis(300));
    }
    let url = "https://accounts.google.com/ServiceLogin?service=youtube&uilel=3&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26hl%3Den%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F&hl=en";
    let target_url: tauri::Url = url.parse().map_err(|e: url::ParseError| e.to_string())?;
    // Linux needs new windows on the main thread; the rest (cookies, saving) stays off it.
    let app2 = app.clone();
    let (btx, brx) = std::sync::mpsc::channel::<Result<(), String>>();
    app.run_on_main_thread(move || {
        let res = WebviewWindowBuilder::new(&app2, LABEL, WebviewUrl::External(target_url))
            .title("Sign in to YouTube")
            .inner_size(480.0, 720.0)
            .center()
            .build()
            .map(|_| ())
            .map_err(|e| e.to_string());
        let _ = btx.send(res);
    })
    .map_err(|e| e.to_string())?;
    brx.recv_timeout(Duration::from_secs(20)).map_err(|_| "sign-in window did not open".to_string())??;
    let target: url::Url = "https://www.youtube.com".parse().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(420);
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let Some(win) = app.get_webview_window(LABEL) else { return Ok(false) };
        let Ok(list) = win.cookies_for_url(target.clone()) else { continue };
        let pairs: Vec<(String, String)> = list.iter().map(|c| (c.name().to_string(), c.value().to_string())).collect();
        let has = ["SAPISID", "__Secure-3PAPISID"].iter().any(|n| cookie_val(&pairs, n).map(|v| !v.is_empty()).unwrap_or(false));
        if has {
            // YouTube is still setting the rest of its cookies when the first one appears
            std::thread::sleep(Duration::from_millis(1500));
            let list2 = win.cookies_for_url(target.clone()).unwrap_or(list);
            let pairs2: Vec<(String, String)> = list2.iter().map(|c| (c.name().to_string(), c.value().to_string())).collect();
            let _ = save_cookies(&pairs2);
            let _ = win.close();
            return Ok(true);
        }
        if std::time::Instant::now() > deadline {
            let _ = win.close();
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_values() {
        assert_eq!(sha1_hex(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
    }

    #[test]
    fn others_get_no_headers() {
        assert!(yt_headers("https://example.com/x").is_empty());
        assert!(yt_headers("https://lrclib.net/api/get").is_empty());
    }

    #[test]
    fn saved_cookies_build_the_hash_headers() {
        let dir = std::env::temp_dir().join(format!("eligo-auth-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("ELIGO_CONFIG", &dir);
        assert!(!signed_in());
        save_cookies(&[("SAPISID".into(), "abc".into()), ("__Secure-3PAPISID".into(), "def".into())]).unwrap();
        assert!(signed_in());
        let hd = yt_headers("https://music.youtube.com/youtubei/v1/browse?prettyPrint=false");
        let get = |n: &str| hd.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str()).unwrap_or("");
        assert_eq!(get("Cookie"), "SAPISID=abc; __Secure-3PAPISID=def");
        let auth = get("Authorization");
        assert!(auth.starts_with("SAPISIDHASH "), "{}", auth);
        assert!(auth.contains(" SAPISID3PHASH "), "{}", auth);
        assert_eq!(get("Origin"), "https://music.youtube.com");
        assert_eq!(get("X-Goog-AuthUser"), "0");
        signout();
        assert!(!signed_in());
        std::env::remove_var("ELIGO_CONFIG");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
