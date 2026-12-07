
# YT-Downloader [Made in Rust]

This is a simple GUI application for downloading YouTube videos (and videos from other supported platforms) on your computer. Built with [egui](https://github.com/emilk/egui) and a customized [yt-dlp](https://github.com/boul2gom/yt-dlp/) Rust integration.

## A screenshot of the GUI (based on eframe template)

![App Screenshot](https://imgur.com/yhMMmS4.png)

## Features & info

- Supports *multiple languages* (Italian and English)
- Video (`mp4`, `webm`, `mkv`, `mov`) and audio (`mp3`, `m4a`, `opus`, `ogg`, `wav`) formats with resolution selection (`360p`–`2160p`)
- Automatic playlist detection and live progress/cancellation
- Automatically downloads `yt-dlp` and `ffmpeg` if not already available (uses `deno`/`node`/`bun`/`qjs` if installed for YouTube JS extraction)

Works on:

**✅ Linux** · **✅ Windows** · **✅ macOS**

## Run Locally with Cargo

```bash
git clone https://github.com/Redin00/YT-Downloader
cd YT-Downloader
cargo build --release
cargo run --release
```

## Binaries download 🛠️

If you do not want to compile the program manually, you can download the latest binaries [here](https://github.com/Redin00/YT-Downloader/releases/tag/latest)
