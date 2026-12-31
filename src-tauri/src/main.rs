#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
    if let Err(e) = server::start(port, lan) {
        eprintln!("eligo server: {}", e);
    }
    if headless {
        // headless mode: the local server runs without the desktop window
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    tauri::Builder::default()
        .setup(|_app| Ok(()))
        .run(tauri::generate_context!())
        .expect("error while running eligo application");
}
