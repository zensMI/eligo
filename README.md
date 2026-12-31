<p align="center"><img src="images/hero.webp" width="100%" alt="Eligo. Videos, music, podcasts. Without the slop."></p>

<p align="center">YouTube, YouTube Music, podcasts, radio and audiobooks in one free, open-source app.<br>No ads. No account. No tracking.</p>

Eligo is a desktop and Android app. It is a fork of [Genretube](https://github.com/Genretube/genretube) by the Genretube authors. The desktop app uses Tauri 2, Rust and TypeScript. The Android app is native Java.

## Slop gets stopped at the door

Every creator is checked. Signs of slop add points, good signs take some off, and too many points keep a channel out. Channels that pass are sorted into genres and sub-genres. You pick what you love, and Eligo fills your Home.

## What it does

- **Video:** Home built from your genres, Feed, Following, Shorts, and a Watch page with SponsorBlock, DeArrow, Return YouTube Dislike, captions, translation and Read (Wikipedia).
- **Music:** Listen Now, Search, albums, artists, playlists, radio, podcasts, audiobooks, lyrics (word by word, with an English translation), Replay, Studio and Listen together.
- **Your library:** follows, history, playlists, notes, downloads and settings stay on your device. Export and import work offline. On the desktop app, an optional YouTube sign-in syncs liked songs, playlists and plays with YouTube Music.
- **Phone and laptop:** pair the two apps to share your library and control playback with no account.

## Build from source

You need Node 22, Rust (stable), the Tauri 2 CLI and the Linux packages listed in `.github/workflows/tauri-build.yml`.

```bash
cd app
npm ci
cd ..
cargo tauri build --bundles deb     # or rpm, appimage
```

The API server can run alone:

```bash
src-tauri/target/release/eligo --server --port 8765
```

Android: open `android/` in Android Studio, or run `./gradlew assembleRelease` in that folder.

## Download

Linux packages (`.deb`, `.rpm`, `.AppImage`) are built by GitHub Actions. Check the [Actions](https://github.com/zensMI/eligo/actions) tab for the latest artifacts.

## Privacy and licence

Eligo has no servers and no accounts of its own. See the in-app legal page and [legal.html](app/legal.html).

Eligo is free and open source under the [GNU General Public License v3.0](LICENSE). Copyright (C) Genretube authors. Modifications in 2026. If you share a changed version, you must share its source code under the same licence and use a different name and icon.
