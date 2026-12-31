#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod build;
mod fastplay;
mod genre_model;
mod genres;
mod genres_data;
mod music;
mod server;
mod slopmodel;
mod slopscore;
mod topics;
mod util;
mod wiki;
mod yt;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let headless = args.iter().any(|a| a == "--server");
    let lan = args.iter().any(|a| a == "--lan");
    let mut port: u16 = 8765;
    if let Some(i) = args.iter().position(|a| a == "--port") {
        if let Some(p) = args.get(i + 1).and_then(|p| p.parse::<u16>().ok()) {
            port = p;
        }
    }
    let started = server::start(port, lan).is_ok();
    if headless {
        // headless mode: the local server runs without the desktop window
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    tauri::Builder::default()
        .setup(move |app| {
            // the window shows the app from the local server: same origin for /api, the pages and the sign-in window
            auth::set_app(app.handle().clone());
            let resolver = app.asset_resolver();
            server::set_asset_source(move |rel: String| resolver.get(rel).map(|a| a.bytes));
            if started {
                use tauri::Manager;
                if let Some(w) = app.get_webview_window("main") {
                    if let Ok(u) = format!("http://127.0.0.1:{}/home.html", port).parse() {
                        let _ = w.navigate(u);
                    }
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running eligo application");
}
