use crate::client::deps::{Libraries, LibraryInstaller};
use crate::executor::Executor;
use crate::model::Video;
use crate::model::format::Format;
use crate::model::playlist::Playlist;
use crate::prelude::*;
use crate::utils;
use crate::utils::validation::sanitize_filename;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use tokio::runtime::Runtime;

const AUDIO_FORMATS: [&str; 5] = ["wav", "mp3", "opus", "ogg", "m4a"];

/// Shared progress, cancellation, and UI notification state for a download job.
#[derive(Clone)]
pub struct DownloadSession {
    pub installing_binaries: Arc<AtomicBool>,
    pub progress_download: Arc<AtomicU64>,
    pub cancel_download: Arc<AtomicBool>,
    pub downloaded_video_name: Arc<RwLock<String>>,
    pub playlist_progress: Arc<RwLock<Option<(usize, usize)>>>,
    pub status_detail: Arc<RwLock<Option<String>>>,
    pub repaint: Arc<dyn Fn() + Send + Sync>,
}

impl DownloadSession {
    fn notify(&self) {
        (self.repaint)();
    }

    fn set_progress_percent(&self, percent: f64) {
        let clamped = if percent.is_finite() {
            percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let value = (clamped * 10.0).round() as u64;
        self.progress_download.store(value, Ordering::SeqCst);
        self.notify();
    }

    fn set_video_name(&self, name: impl Into<String>) {
        if let Ok(mut guard) = self.downloaded_video_name.write() {
            *guard = name.into();
        }
        self.notify();
    }

    fn set_playlist_progress(&self, current: usize, total: usize) {
        if let Ok(mut guard) = self.playlist_progress.write() {
            *guard = Some((current, total));
        }
        self.notify();
    }

    fn clear_playlist_progress(&self) {
        if let Ok(mut guard) = self.playlist_progress.write() {
            *guard = None;
        }
    }

    fn set_detail(&self, detail: Option<String>) {
        if let Ok(mut guard) = self.status_detail.write() {
            *guard = detail;
        }
        self.notify();
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_download.load(Ordering::Acquire)
    }
}

/// Optional start/end trim timestamps in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeRange {
    pub start_secs: Option<f64>,
    pub end_secs: Option<f64>,
}

impl TimeRange {
    /// Human-readable display tag for the download queue (e.g. `00:30-01:45`).
    pub fn format_display(&self) -> String {
        match (self.start_secs, self.end_secs) {
            (Some(s), Some(e)) => format!("{}-{}", format_duration(s), format_duration(e)),
            (Some(s), None) => format!("{}-end", format_duration(s)),
            (None, Some(e)) => format!("00:00-{}", format_duration(e)),
            (None, None) => String::new(),
        }
    }

    /// Filesystem-safe suffix appended to clipped video filenames.
    pub fn format_filename_tag(&self) -> String {
        self.format_display().replace(':', "-")
    }

    /// Converts to `yt-dlp --download-sections` syntax (e.g. `*00:00:30.000-00:01:45.000`).
    pub fn to_ytdlp_section(&self) -> String {
        let start = format_hms_millis(self.start_secs.unwrap_or(0.0));
        match self.end_secs {
            Some(e) => format!("*{start}-{}", format_hms_millis(e)),
            None => format!("*{start}-inf"),
        }
    }
}

/// Formats seconds as `MM:SS` or `H:MM:SS`.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn format_hms_millis(seconds: f64) -> String {
    let clamped = seconds.max(0.0);
    let h = (clamped / 3600.0).floor() as u64;
    let m = ((clamped % 3600.0) / 60.0).floor() as u64;
    let s = clamped % 60.0;
    format!("{h:02}:{m:02}:{s:06.3}")
}

/// Parses a timestamp string (`SS`, `MM:SS`, or `HH:MM:SS`, optional decimals) into seconds.
pub fn parse_timestamp(input: &str) -> core::result::Result<f64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Timestamp vuoto".to_owned());
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    let parse_non_neg = |s: &str| -> core::result::Result<f64, String> {
        let v = s
            .trim()
            .parse::<f64>()
            .map_err(|err| format!("Formato tempo non valido: '{trimmed}' ({err})"))?;
        if !v.is_finite() || v < 0.0 {
            return Err(format!("Valore tempo non valido: '{trimmed}'"));
        }
        Ok(v)
    };

    match parts.as_slice() {
        [sec] => parse_non_neg(sec),
        [min, sec] => {
            let m = parse_non_neg(min)?;
            let s = parse_non_neg(sec)?;
            if s >= 60.0 {
                return Err(format!("Secondi fuori intervallo in '{trimmed}'"));
            }
            Ok(m * 60.0 + s)
        }
        [hour, min, sec] => {
            let h = parse_non_neg(hour)?;
            let m = parse_non_neg(min)?;
            let s = parse_non_neg(sec)?;
            if m >= 60.0 || s >= 60.0 {
                return Err(format!("Minuti o secondi fuori intervallo in '{trimmed}'"));
            }
            Ok(h * 3600.0 + m * 60.0 + s)
        }
        _ => Err(format!(
            "Formato tempo non valido: '{trimmed}' (usa SS, MM:SS o HH:MM:SS)"
        )),
    }
}

/// Parses optional start and end timestamp strings into a validated `Option<TimeRange>`.
pub fn parse_time_range(
    start_str: &str,
    end_str: &str,
) -> core::result::Result<Option<TimeRange>, String> {
    let start_secs = if start_str.trim().is_empty() {
        None
    } else {
        Some(parse_timestamp(start_str)?)
    };
    let end_secs = if end_str.trim().is_empty() {
        None
    } else {
        Some(parse_timestamp(end_str)?)
    };

    if let (Some(s), Some(e)) = (start_secs, end_secs)
        && e <= s
    {
        return Err("Il minutaggio finale deve essere maggiore di quello iniziale".to_owned());
    }

    if start_secs.is_none() && end_secs.is_none() {
        Ok(None)
    } else {
        Ok(Some(TimeRange {
            start_secs,
            end_secs,
        }))
    }
}

/// Parameters for a download invocation.
#[derive(Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub output_format: String,
    pub output_quality: String,
    pub output_path: PathBuf,
    pub time_range: Option<TimeRange>,
    pub download_subtitles: bool,
    pub preferred_lang: String,
}

/// Auto-detected media target returned by probing a URL once with `yt-dlp`.
#[derive(Debug)]
pub enum MediaTarget {
    Video(Box<Video>),
    Playlist(Playlist),
}

/// Target settings for a single video/audio item download.
struct TargetSpec<'a> {
    url: &'a str,
    output_format: &'a str,
    output_quality: &'a str,
    output_dir: &'a Path,
    final_path: &'a Path,
    libs_dir: &'a Path,
    time_range: Option<&'a TimeRange>,
    download_subtitles: bool,
    preferred_lang: &'a str,
}

/// Resolves the directory where managed `yt-dlp` and `ffmpeg` binaries are stored.
pub fn resolve_libs_dir() -> PathBuf {
    let legacy_local = PathBuf::from("libs");
    if legacy_local.join(utils::find_executable("yt-dlp")).exists() {
        return legacy_local;
    }

    #[cfg(target_os = "windows")]
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("yt-downloader").join("libs");
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("yt-downloader")
            .join("libs");
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("yt-downloader").join("libs");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("yt-downloader")
                .join("libs");
        }
    }

    legacy_local
}

/// Returns a sensible default output directory (user Downloads folder, or `output`).
pub fn default_output_dir() -> PathBuf {
    if let Some(xdg_dl) = std::env::var_os("XDG_DOWNLOAD_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg_dl);
        if p.exists() {
            return p;
        }
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.exists() {
            return downloads;
        }
        let videos = PathBuf::from(home).join("Videos");
        if videos.exists() {
            return videos;
        }
    }

    PathBuf::from("output")
}

/// Resolves and ensures the target output directory exists.
pub fn resolve_output_dir(output_path: &Path) -> std::io::Result<PathBuf> {
    let dir = if output_path.as_os_str().is_empty() {
        default_output_dir()
    } else {
        output_path.to_path_buf()
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Detects an available JavaScript runtime (`deno`, `node`, `bun`, `qjs`) for `yt-dlp` EJS solving.
pub fn detect_js_runtime_args(libs_dir: &Path) -> Vec<String> {
    const RUNTIMES: [&str; 4] = ["deno", "node", "bun", "qjs"];
    for runtime in RUNTIMES {
        let local = libs_dir.join(utils::find_executable(runtime));
        if local.is_file() {
            return vec![
                "--js-runtimes".to_owned(),
                format!("{runtime}:{}", local.display()),
            ];
        }
        if let Some(path) = utils::find_in_path(runtime) {
            return vec![
                "--js-runtimes".to_owned(),
                format!("{runtime}:{}", path.display()),
            ];
        }
    }
    Vec::new()
}

/// Sanitizes a video title into a safe cross-platform filename stem.
pub fn sanitize_output_stem(title: &str, fallback_id: &str) -> String {
    let mut stem = sanitize_filename(title)
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned();

    if stem.is_empty() {
        stem = sanitize_filename(fallback_id);
    }
    if stem.is_empty() {
        stem = "video".to_owned();
    }

    // Limit filename stem length safely on UTF-8 boundaries to avoid OS path limits.
    if stem.chars().count() > 140 {
        stem = stem.chars().take(140).collect();
        stem = stem
            .trim_matches(|c: char| c == '.' || c.is_whitespace())
            .to_owned();
    }

    stem
}

/// Ensures `yt-dlp` and `ffmpeg` are available and configures the `Youtube` client.
async fn init_fetcher(output_dir: &Path, libs_dir: &Path) -> core::result::Result<Youtube, String> {
    let mut fetcher = Youtube::with_new_binaries(libs_dir, output_dir)
        .await
        .map_err(|e| format!("Impossibile inizializzare yt-dlp/ffmpeg: {e}"))?;

    fetcher.with_timeout(Duration::from_secs(300));
    let js_args = detect_js_runtime_args(libs_dir);
    if !js_args.is_empty() {
        fetcher.with_args(js_args);
    }

    Ok(fetcher)
}

/// Updates the managed `yt-dlp` binary on demand (invoked from UI menu).
pub fn update_ytdlp_binary() -> core::result::Result<String, String> {
    let rt = Runtime::new().map_err(|e| format!("Errore runtime async: {e}"))?;
    rt.block_on(async {
        let libs_dir = resolve_libs_dir();
        std::fs::create_dir_all(&libs_dir).map_err(|e| e.to_string())?;
        let youtube_path = libs_dir.join(utils::find_executable("yt-dlp"));

        if youtube_path.exists() {
            let fetcher = Youtube::new(
                Libraries::new(youtube_path, libs_dir.join(utils::find_executable("ffmpeg"))),
                default_output_dir(),
            )
            .await
            .map_err(|e| e.to_string())?;
            fetcher.update_downloader().await.map_err(|e| e.to_string())?;
            Ok("yt-dlp updated".to_owned())
        } else {
            let installer = LibraryInstaller::new(libs_dir);
            installer
                .install_youtube(None)
                .await
                .map_err(|e| e.to_string())?;
            Ok("yt-dlp installed".to_owned())
        }
    })
}

/// Main download entry point executed on a background worker thread.
pub fn run_download(
    request: DownloadRequest,
    session: DownloadSession,
) -> core::result::Result<Option<String>, String> {
    let trimmed_url = request.url.trim().to_owned();
    if trimmed_url.is_empty() {
        return Err("Inserisci un URL valido / Enter a valid URL".to_owned());
    }

    let rt = Runtime::new().map_err(|e| format!("Errore runtime async: {e}"))?;

    rt.block_on(async move {
        session.set_progress_percent(0.0);
        session.clear_playlist_progress();
        session.set_detail(None);
        session.installing_binaries.store(true, Ordering::SeqCst);
        session.notify();

        let output_dir = resolve_output_dir(&request.output_path)
            .map_err(|e| format!("Directory di output non valida: {e}"))?;
        let libs_dir = resolve_libs_dir();

        let fetcher = init_fetcher(&output_dir, &libs_dir).await?;
        session.installing_binaries.store(false, Ordering::SeqCst);
        session.notify();

        if session.is_cancelled() {
            return Err("Download cancelled".to_owned());
        }

        match probe_url_target(&fetcher, &trimmed_url, &session).await? {
            MediaTarget::Playlist(playlist) => {
                download_playlist_entries(
                    &fetcher,
                    playlist,
                    &request,
                    &output_dir,
                    &libs_dir,
                    &session,
                )
                .await
            }
            MediaTarget::Video(video) => {
                download_resolved_video(
                    &fetcher,
                    &video,
                    &trimmed_url,
                    &request,
                    &output_dir,
                    &libs_dir,
                    &session,
                    None,
                )
                .await?;
                Ok(None)
            }
        }
    })
}

/// Returns `true` for watch URLs pointing to an auto-generated Mix (`list=RD...`).
pub fn is_youtube_mix_watch_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let is_yt = host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtu.be"
        || host.ends_with(".youtu.be");
    if !is_yt {
        return false;
    }

    let mut has_v = host.contains("youtu.be");
    let mut is_rd_list = false;
    for (k, v) in parsed.query_pairs() {
        if k == "v" && !v.is_empty() {
            has_v = true;
        } else if k == "list" && v.to_ascii_uppercase().starts_with("RD") {
            is_rd_list = true;
        }
    }
    has_v && is_rd_list
}

/// Parses a `yt-dlp --flat-playlist --dump-single-json` JSON payload into either a `Video` or `Playlist`.
pub fn parse_media_target_from_json(json_str: &str, url: &str) -> core::result::Result<MediaTarget, String> {
    let value: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| format!("Errore parsing JSON yt-dlp: {e}"))?;

    let type_str = value.get("_type").and_then(|v| v.as_str());
    let is_playlist = type_str == Some("playlist")
        || (value.get("entries").is_some() && value.get("formats").is_none());

    if is_playlist {
        let mut playlist: Playlist = serde_json::from_value(value)
            .map_err(|e| format!("Errore parsing metadati playlist: {e}"))?;
        if playlist.url.is_none() {
            playlist.url = Some(url.to_owned());
        }
        Ok(MediaTarget::Playlist(playlist))
    } else {
        let mut video: Video = serde_json::from_value(value)
            .map_err(|e| format!("Errore parsing metadati video: {e}"))?;
        for format in &mut video.formats {
            format.video_id = Some(video.id.clone());
        }
        Ok(MediaTarget::Video(Box::new(video)))
    }
}

async fn probe_url_target(
    fetcher: &Youtube,
    url: &str,
    session: &DownloadSession,
) -> core::result::Result<MediaTarget, String> {
    let mut args = fetcher.args.clone();
    if is_youtube_mix_watch_url(url) {
        args.push("--no-playlist".to_owned());
    }
    args.extend([
        "--flat-playlist".to_owned(),
        "--dump-single-json".to_owned(),
        "--no-progress".to_owned(),
        url.to_owned(),
    ]);

    let executor = Executor {
        executable_path: fetcher.libraries.youtube.clone(),
        timeout: fetcher.timeout,
        args,
    };

    let output = run_cancellable(executor.execute(), session)
        .await?
        .map_err(|e| format!("Errore nel recupero info URL: {e}"))?;

    parse_media_target_from_json(&output.stdout, url)
}

async fn download_playlist_entries(
    fetcher: &Youtube,
    playlist: Playlist,
    request: &DownloadRequest,
    output_dir: &Path,
    libs_dir: &Path,
    session: &DownloadSession,
) -> core::result::Result<Option<String>, String> {
    if playlist.entries.is_empty() {
        return Err("La playlist è vuota o non accessibile.".to_owned());
    }

    let total = playlist.entries.len();
    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for (idx, entry) in playlist.entries.iter().enumerate() {
        if session.is_cancelled() {
            return Err("Download cancelled".to_owned());
        }

        session.set_playlist_progress(idx + 1, total);

        if !entry.is_available() {
            skipped += 1;
            continue;
        }

        session.set_video_name(&entry.title);
        session.set_progress_percent(0.0);

        let entry_url = entry.resolved_url();
        let prefix = Some(format!("{:02} - ", idx + 1));

        match download_single_video_url(
            fetcher,
            &entry_url,
            request,
            output_dir,
            libs_dir,
            session,
            prefix,
        )
        .await
        {
            Ok(()) => succeeded += 1,
            Err(e) if session.is_cancelled() => return Err(e),
            Err(e) => failures.push(format!("{}: {e}", entry.title)),
        }
    }

    if succeeded == 0 && !failures.is_empty() {
        return Err(failures.join("\n"));
    }

    if failures.is_empty() && skipped == 0 {
        Ok(None)
    } else {
        Ok(Some(format!(
            "{succeeded}/{total} completati ({skipped} saltati, {} errori)",
            failures.len()
        )))
    }
}

async fn download_single_video_url(
    fetcher: &Youtube,
    url: &str,
    request: &DownloadRequest,
    output_dir: &Path,
    libs_dir: &Path,
    session: &DownloadSession,
    filename_prefix: Option<String>,
) -> core::result::Result<(), String> {
    let mut single_fetcher = fetcher.clone();
    single_fetcher.with_arg("--no-playlist");

    let video = run_cancellable(single_fetcher.fetch_video_infos(url.to_owned()), session)
        .await?
        .map_err(|e| format!("Errore nel recupero info video: {e}"))?;

    download_resolved_video(
        &single_fetcher,
        &video,
        url,
        request,
        output_dir,
        libs_dir,
        session,
        filename_prefix,
    )
    .await
}

#[expect(clippy::too_many_arguments)]
async fn download_resolved_video(
    fetcher: &Youtube,
    video: &Video,
    url: &str,
    request: &DownloadRequest,
    output_dir: &Path,
    libs_dir: &Path,
    session: &DownloadSession,
    filename_prefix: Option<String>,
) -> core::result::Result<(), String> {
    session.set_video_name(&video.title);

    let stem = sanitize_output_stem(&video.title, &video.id);
    let mut full_stem = match filename_prefix {
        Some(prefix) => format!("{prefix}{stem}"),
        None => stem,
    };
    if let Some(ref tr) = request.time_range {
        let tag = tr.format_filename_tag();
        if !tag.is_empty() {
            full_stem.push_str(&format!(" [{tag}]"));
        }
    }
    let final_path = output_dir.join(format!("{full_stem}.{}", request.output_format));

    let spec = TargetSpec {
        url,
        output_format: &request.output_format,
        output_quality: &request.output_quality,
        output_dir,
        final_path: &final_path,
        libs_dir,
        time_range: request.time_range.as_ref(),
        download_subtitles: request.download_subtitles,
        preferred_lang: &request.preferred_lang,
    };

    if AUDIO_FORMATS.contains(&spec.output_format) {
        download_audio_pipeline(fetcher, video, &spec, session).await
    } else {
        download_video_pipeline(fetcher, video, &spec, session).await?;
        if spec.download_subtitles && !session.is_cancelled() {
            download_best_subtitle_sidecar(
                fetcher,
                video,
                output_dir,
                &full_stem,
                spec.preferred_lang,
            )
            .await;
        }
        Ok(())
    }
}

/// Best-effort sidecar subtitle download (prefers manual subtitles in UI language or English, then auto-captions).
async fn download_best_subtitle_sidecar(
    fetcher: &Youtube,
    video: &Video,
    output_dir: &Path,
    file_stem: &str,
    preferred_lang: &str,
) {
    let pick_lang_keys = [preferred_lang, "en"];
    for lang in pick_lang_keys {
        if let Some(subs) = video.subtitles.get(lang)
            && let Some(sub) = pick_preferred_subtitle(subs)
        {
            let sub_path = output_dir.join(format!("{file_stem}.{lang}.{}", sub.file_extension()));
            let http = crate::download::Fetcher::new(&sub.url, fetcher.proxy.as_ref());
            if http.fetch_asset(&sub_path).await.is_ok() {
                return;
            }
        }
    }

    if let Some((lang, subs)) = video.subtitles.iter().next()
        && let Some(sub) = pick_preferred_subtitle(subs)
    {
        let sub_path = output_dir.join(format!("{file_stem}.{lang}.{}", sub.file_extension()));
        let http = crate::download::Fetcher::new(&sub.url, fetcher.proxy.as_ref());
        if http.fetch_asset(&sub_path).await.is_ok() {
            return;
        }
    }

    for lang in pick_lang_keys {
        if let Some(caps) = video.automatic_captions.get(lang)
            && let Some(cap) = caps
                .iter()
                .find(|c| c.extension == crate::model::caption::Extension::Srt)
                .or_else(|| {
                    caps.iter()
                        .find(|c| c.extension == crate::model::caption::Extension::Vtt)
                })
                .or_else(|| caps.first())
        {
            let ext = cap.extension.to_string();
            let sub_path = output_dir.join(format!("{file_stem}.{lang}.auto.{ext}"));
            let http = crate::download::Fetcher::new(&cap.url, fetcher.proxy.as_ref());
            if http.fetch_asset(&sub_path).await.is_ok() {
                return;
            }
        }
    }
}

fn pick_preferred_subtitle(
    subs: &[crate::model::caption::Subtitle],
) -> Option<&crate::model::caption::Subtitle> {
    subs.iter()
        .find(|s| s.is_format(&crate::model::caption::Extension::Srt))
        .or_else(|| {
            subs.iter()
                .find(|s| s.is_format(&crate::model::caption::Extension::Vtt))
        })
        .or_else(|| subs.first())
}

fn map_video_quality(quality: &str) -> VideoQuality {
    match quality {
        "2160p" => VideoQuality::CustomHeight(2160),
        "1440p" => VideoQuality::CustomHeight(1440),
        "1080p" | "High" => VideoQuality::CustomHeight(1080),
        "720p" | "Medium" => VideoQuality::CustomHeight(720),
        "480p" | "Low" => VideoQuality::CustomHeight(480),
        "360p" => VideoQuality::CustomHeight(360),
        _ => VideoQuality::Best,
    }
}

fn map_audio_quality(quality: &str) -> AudioQuality {
    match quality {
        "1080p" | "High" => AudioQuality::High,
        "720p" | "Medium" => AudioQuality::Medium,
        "480p" | "360p" | "Low" => AudioQuality::Low,
        _ => AudioQuality::Best,
    }
}

fn audio_bitrate_for_quality(quality: &str) -> &'static str {
    match quality {
        "2160p" | "1440p" | "Best" => "320k",
        "720p" | "Medium" => "128k",
        "480p" | "360p" | "Low" => "96k",
        _ => "192k",
    }
}

async fn download_audio_pipeline(
    fetcher: &Youtube,
    video: &Video,
    spec: &TargetSpec<'_>,
    session: &DownloadSession,
) -> core::result::Result<(), String> {
    let quality = map_audio_quality(spec.output_quality);
    let codec_pref = match spec.output_format {
        "m4a" => AudioCodecPreference::AAC,
        "opus" => AudioCodecPreference::Opus,
        _ => AudioCodecPreference::Any,
    };

    let Some(audio_format) = video.select_audio_or_muxed_format(quality, codec_pref) else {
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    };

    let temp_name = format!(
        "temp_audio_{}_{}.{}",
        utils::fs::random_filename(8),
        video.id,
        audio_format.download_info.ext.as_str()
    );
    let temp_path = spec.output_dir.join(&temp_name);

    let direct_result =
        download_format_with_progress(fetcher, video, audio_format, &temp_name, 0.0, 85.0, session)
            .await;

    if let Err(err) = direct_result {
        cleanup_temp_artifact(&temp_path).await;
        if session.is_cancelled() {
            return Err(err);
        }
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    }

    let args = build_audio_ffmpeg_args(
        &temp_path,
        spec.final_path,
        spec.output_format,
        spec.output_quality,
        audio_format,
        spec.time_range,
    )?;

    let ffmpeg_res = run_ffmpeg_cancellable(&fetcher.libraries.ffmpeg, &args, session).await;
    cleanup_temp_artifact(&temp_path).await;
    ffmpeg_res?;

    session.set_progress_percent(100.0);
    Ok(())
}

async fn download_muxed_video(
    fetcher: &Youtube,
    video: &Video,
    video_format: &Format,
    spec: &TargetSpec<'_>,
    session: &DownloadSession,
) -> core::result::Result<(), String> {
    let temp_name = format!(
        "temp_muxed_{}_{}.{}",
        utils::fs::random_filename(8),
        video.id,
        video_format.download_info.ext.as_str()
    );
    let temp_path = spec.output_dir.join(&temp_name);

    let direct_result =
        download_format_with_progress(fetcher, video, video_format, &temp_name, 0.0, 88.0, session)
            .await;

    if let Err(err) = direct_result {
        cleanup_temp_artifact(&temp_path).await;
        if session.is_cancelled() {
            return Err(err);
        }
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    }

    let args = build_single_video_ffmpeg_args(
        &temp_path,
        spec.final_path,
        spec.output_format,
        video_format,
        spec.time_range,
    )?;
    let ffmpeg_res = run_ffmpeg_cancellable(&fetcher.libraries.ffmpeg, &args, session).await;
    cleanup_temp_artifact(&temp_path).await;
    ffmpeg_res?;

    session.set_progress_percent(100.0);
    Ok(())
}

async fn download_video_pipeline(
    fetcher: &Youtube,
    video: &Video,
    spec: &TargetSpec<'_>,
    session: &DownloadSession,
) -> core::result::Result<(), String> {
    let quality = map_video_quality(spec.output_quality);
    let video_codec_pref = match spec.output_format {
        "webm" => VideoCodecPreference::VP9,
        "mov" => VideoCodecPreference::AVC1,
        _ => VideoCodecPreference::Any,
    };

    let Some(video_format) = video.select_video_or_muxed_format(quality, video_codec_pref) else {
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    };

    if video_format.format_type().is_audio_and_video() {
        return download_muxed_video(fetcher, video, video_format, spec, session).await;
    }

    let audio_codec_pref = match spec.output_format {
        "webm" => AudioCodecPreference::Opus,
        "mp4" | "mov" => AudioCodecPreference::AAC,
        _ => AudioCodecPreference::Any,
    };

    let Some(audio_format) =
        video.select_audio_or_muxed_format(AudioQuality::Best, audio_codec_pref)
    else {
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    };

    let temp_video_name = format!(
        "temp_video_{}_{}.{}",
        utils::fs::random_filename(8),
        video.id,
        video_format.download_info.ext.as_str()
    );
    let temp_audio_name = format!(
        "temp_audio_{}_{}.{}",
        utils::fs::random_filename(8),
        video.id,
        audio_format.download_info.ext.as_str()
    );
    let temp_video_path = spec.output_dir.join(&temp_video_name);
    let temp_audio_path = spec.output_dir.join(&temp_audio_name);

    let video_res = download_format_with_progress(
        fetcher,
        video,
        video_format,
        &temp_video_name,
        0.0,
        75.0,
        session,
    )
    .await;

    if let Err(err) = video_res {
        cleanup_temp_artifact(&temp_video_path).await;
        if session.is_cancelled() {
            return Err(err);
        }
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    }

    let audio_res = download_format_with_progress(
        fetcher,
        video,
        audio_format,
        &temp_audio_name,
        75.0,
        92.0,
        session,
    )
    .await;

    if let Err(err) = audio_res {
        cleanup_temp_artifact(&temp_video_path).await;
        cleanup_temp_artifact(&temp_audio_path).await;
        if session.is_cancelled() {
            return Err(err);
        }
        return fallback_ytdlp_cli_download(fetcher, spec, session).await;
    }

    let args = build_combine_ffmpeg_args(
        &temp_video_path,
        &temp_audio_path,
        spec.final_path,
        spec.output_format,
        video_format,
        audio_format,
        spec.time_range,
    )?;

    let ffmpeg_res = run_ffmpeg_cancellable(&fetcher.libraries.ffmpeg, &args, session).await;
    cleanup_temp_artifact(&temp_video_path).await;
    cleanup_temp_artifact(&temp_audio_path).await;
    ffmpeg_res?;

    session.set_progress_percent(100.0);
    Ok(())
}

async fn download_format_with_progress(
    fetcher: &Youtube,
    video: &Video,
    format: &Format,
    filename: &str,
    range_start: f64,
    range_end: f64,
    session: &DownloadSession,
) -> core::result::Result<PathBuf, String> {
    let url = format
        .download_info
        .url
        .as_ref()
        .ok_or_else(|| format!("Formato {} privo di URL diretto", format.format_id))?;

    let dest = fetcher.output_dir.join(filename);
    let headers = format.download_info.http_headers.to_header_map();
    let expected_size = format
        .file_info
        .filesize
        .or(format.file_info.filesize_approx)
        .and_then(|s| u64::try_from(s).ok())
        .unwrap_or(0);

    let session_cb = session.clone();
    let download_id = fetcher
        .download_manager
        .enqueue_with_headers_and_progress(
            url,
            &dest,
            Some(DownloadPriority::Normal),
            headers,
            move |downloaded, total| {
                let effective_total = if total > 0 { total } else { expected_size };
                if effective_total > 0 {
                    let ratio = (downloaded as f64 / effective_total as f64).clamp(0.0, 1.0);
                    let scaled = range_start + ratio * (range_end - range_start);
                    session_cb.set_progress_percent(scaled);
                }
            },
        )
        .await;

    let mut wait_fut = std::pin::pin!(fetcher.wait_for_download(download_id));

    loop {
        tokio::select! {
            status = &mut wait_fut => {
                return match status {
                    Some(DownloadStatus::Completed) => {
                        session.set_progress_percent(range_end);
                        Ok(dest)
                    }
                    Some(DownloadStatus::Failed { reason }) => {
                        Err(format!("Download fallito ({} / {}): {reason}", video.id, format.format_id))
                    }
                    Some(DownloadStatus::Canceled) => Err("Download cancelled".to_owned()),
                    _ => Err("Stato download inatteso".to_owned()),
                };
            }
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if session.is_cancelled() {
                    fetcher.cancel_download(download_id).await;
                    return Err("Download cancelled".to_owned());
                }
            }
        }
    }
}

/// Runs an arbitrary future while polling the cancellation flag every 100ms.
async fn run_cancellable<F, T>(fut: F, session: &DownloadSession) -> core::result::Result<T, String>
where
    F: std::future::Future<Output = T>,
{
    let mut pinned = std::pin::pin!(fut);
    loop {
        tokio::select! {
            result = &mut pinned => return Ok(result),
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if session.is_cancelled() {
                    return Err("Download cancelled".to_owned());
                }
            }
        }
    }
}

async fn run_ffmpeg_cancellable(
    ffmpeg_path: &Path,
    args: &[String],
    session: &DownloadSession,
) -> core::result::Result<(), String> {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .args(args);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Impossibile avviare FFmpeg: {e}"))?;

    let stderr_handle = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut stderr) = stderr_handle {
            drop(tokio::io::copy(&mut stderr, &mut buf).await);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    loop {
        tokio::select! {
            wait_res = child.wait() => {
                let status = wait_res.map_err(|e| format!("Errore esecuzione FFmpeg: {e}"))?;
                let stderr = stderr_task.await.unwrap_or_default();
                if status.success() {
                    return Ok(());
                }
                let snippet = stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                return Err(format!("FFmpeg fallito ({status}): {snippet}"));
            }
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if session.is_cancelled() {
                    drop(child.kill().await);
                    return Err("Download cancelled".to_owned());
                }
            }
        }
    }
}

/// Builds CLI arguments for `yt-dlp` fallback execution.
fn build_ytdlp_fallback_args(
    ffmpeg_path: &Path,
    spec: &TargetSpec<'_>,
    template: &Path,
) -> Vec<String> {
    let mut args = vec![
        "--no-playlist".to_owned(),
        "--newline".to_owned(),
        "--progress".to_owned(),
        "--force-overwrites".to_owned(),
        "--ffmpeg-location".to_owned(),
        ffmpeg_path.to_string_lossy().into_owned(),
    ];

    args.extend(detect_js_runtime_args(spec.libs_dir));

    if let Some(tr) = spec.time_range {
        args.extend(["--download-sections".to_owned(), tr.to_ytdlp_section()]);
    }

    if spec.download_subtitles && !AUDIO_FORMATS.contains(&spec.output_format) {
        args.extend([
            "--write-subs".to_owned(),
            "--write-auto-subs".to_owned(),
            "--sub-langs".to_owned(),
            format!("{},en", spec.preferred_lang),
            "--convert-subs".to_owned(),
            "srt".to_owned(),
        ]);
    }

    if AUDIO_FORMATS.contains(&spec.output_format) {
        let quality_flag = match spec.output_quality {
            "1080p" | "High" => "2",
            "720p" | "Medium" => "5",
            "480p" | "360p" | "Low" => "8",
            _ => "0",
        };
        args.extend([
            "-f".to_owned(),
            "bestaudio/best".to_owned(),
            "-x".to_owned(),
            "--audio-format".to_owned(),
            spec.output_format.to_owned(),
            "--audio-quality".to_owned(),
            quality_flag.to_owned(),
        ]);
    } else {
        let format_expr = match spec.output_quality {
            "2160p" => "bv*[height<=2160]+ba/b[height<=2160]/bv*+ba/b",
            "1440p" => "bv*[height<=1440]+ba/b[height<=1440]/bv*+ba/b",
            "1080p" | "High" => "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b",
            "720p" | "Medium" => "bv*[height<=720]+ba/b[height<=720]/bv*+ba/b",
            "480p" | "Low" => "bv*[height<=480]+ba/b[height<=480]/bv*+ba/b",
            "360p" => "bv*[height<=360]+ba/b[height<=360]/bv*+ba/b",
            _ => "bv*+ba/b",
        };
        args.extend(["-f".to_owned(), format_expr.to_owned()]);
        match spec.output_format {
            "mp4" | "mkv" => {
                args.extend([
                    "--merge-output-format".to_owned(),
                    spec.output_format.to_owned(),
                    "--remux-video".to_owned(),
                    spec.output_format.to_owned(),
                ]);
            }
            _ => {
                args.extend([
                    "--recode-video".to_owned(),
                    spec.output_format.to_owned(),
                ]);
            }
        }
    }

    args.extend([
        "-o".to_owned(),
        template.to_string_lossy().into_owned(),
        spec.url.to_owned(),
    ]);
    args
}

/// Fallback downloader using `yt-dlp` CLI directly (handles HLS/m3u8, SABR, and tricky sites).
async fn fallback_ytdlp_cli_download(
    fetcher: &Youtube,
    spec: &TargetSpec<'_>,
    session: &DownloadSession,
) -> core::result::Result<(), String> {
    let parent = spec
        .final_path
        .parent()
        .ok_or_else(|| "Percorso di output non valido".to_owned())?;
    let stem = spec
        .final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Nome file non valido".to_owned())?;
    let template = parent.join(format!("{stem}.%(ext)s"));
    let args = build_ytdlp_fallback_args(&fetcher.libraries.ffmpeg, spec, &template);

    let mut cmd = Command::new(&fetcher.libraries.youtube);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .args(&args);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Impossibile avviare yt-dlp: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let session_out = session.clone();
    let stdout_task = tokio::spawn(async move {
        if let Some(out) = stdout {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(pct) = parse_ytdlp_progress_line(&line) {
                    session_out.set_progress_percent(pct);
                }
            }
        }
    });

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr {
            drop(tokio::io::copy(&mut err, &mut buf).await);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    loop {
        tokio::select! {
            wait_res = child.wait() => {
                let status = wait_res.map_err(|e| format!("Errore esecuzione yt-dlp: {e}"))?;
                drop(stdout_task.await);
                let err_text = stderr_task.await.unwrap_or_default();
                if status.success() {
                    session.set_progress_percent(100.0);
                    return Ok(());
                }
                let snippet = err_text.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                return Err(format!("yt-dlp fallito ({status}): {snippet}"));
            }
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if session.is_cancelled() {
                    drop(child.kill().await);
                    return Err("Download cancelled".to_owned());
                }
            }
        }
    }
}

/// Parses `[download]  42.5% ...` progress lines emitted by `yt-dlp --newline`.
pub fn parse_ytdlp_progress_line(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    if !trimmed.starts_with("[download]") {
        return None;
    }
    for token in trimmed.split_whitespace() {
        if let Some(num) = token.strip_suffix('%')
            && let Ok(pct) = num.parse::<f64>()
        {
            return Some(pct);
        }
    }
    None
}

fn is_video_codec_compatible(codec: Option<&str>, target_container: &str) -> bool {
    let c = codec.unwrap_or_default().to_ascii_lowercase();
    match target_container {
        "mkv" => true,
        "mp4" => {
            c.contains("avc")
                || c.contains("h264")
                || c.contains("hev")
                || c.contains("hvc")
                || c.contains("vp9")
                || c.contains("vp09")
                || c.contains("av01")
                || c.contains("av1")
        }
        "mov" => c.contains("avc") || c.contains("h264") || c.contains("hev") || c.contains("hvc"),
        "webm" => {
            c.contains("vp8")
                || c.contains("vp9")
                || c.contains("vp09")
                || c.contains("av01")
                || c.contains("av1")
        }
        _ => false,
    }
}

fn is_audio_codec_compatible(codec: Option<&str>, target_container: &str) -> bool {
    let c = codec.unwrap_or_default().to_ascii_lowercase();
    match target_container {
        "mkv" => true,
        "mp4" | "mov" => c.contains("mp4a") || c.contains("aac"),
        "webm" => c.contains("opus") || c.contains("vorbis"),
        _ => false,
    }
}

fn append_trim_input_args(args: &mut Vec<String>, time_range: Option<&TimeRange>) {
    let Some(tr) = time_range else {
        return;
    };
    if let Some(start) = tr.start_secs
        && start > 0.0
    {
        args.extend(["-ss".to_owned(), format!("{start:.3}")]);
    }
    if let Some(end) = tr.end_secs {
        let dur = (end - tr.start_secs.unwrap_or(0.0)).max(0.001);
        args.extend(["-t".to_owned(), format!("{dur:.3}")]);
    }
}

/// Builds `FFmpeg` arguments for converting a downloaded stream to an audio output format.
pub fn build_audio_ffmpeg_args(
    input_path: &Path,
    output_path: &Path,
    output_format: &str,
    output_quality: &str,
    source_format: &Format,
    time_range: Option<&TimeRange>,
) -> core::result::Result<Vec<String>, String> {
    let input = input_path
        .to_str()
        .ok_or_else(|| "Percorso temporaneo non UTF-8".to_owned())?;
    let output = output_path
        .to_str()
        .ok_or_else(|| "Percorso output non UTF-8".to_owned())?;
    let bitrate = audio_bitrate_for_quality(output_quality);
    let acodec = source_format
        .codec_info
        .audio_codec
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut args = vec!["-y".to_owned()];
    append_trim_input_args(&mut args, time_range);
    args.extend(["-i".to_owned(), input.to_owned(), "-vn".to_owned()]);

    match output_format {
        "mp3" => args.extend([
            "-c:a".to_owned(),
            "libmp3lame".to_owned(),
            "-b:a".to_owned(),
            bitrate.to_owned(),
        ]),
        "wav" => args.extend(["-c:a".to_owned(), "pcm_s16le".to_owned()]),
        "m4a" => {
            if source_format.format_type().is_audio()
                && (acodec.contains("mp4a") || acodec.contains("aac"))
            {
                args.extend(["-c:a".to_owned(), "copy".to_owned()]);
            } else {
                args.extend([
                    "-c:a".to_owned(),
                    "aac".to_owned(),
                    "-b:a".to_owned(),
                    bitrate.to_owned(),
                ]);
            }
        }
        "opus" => {
            if source_format.format_type().is_audio() && acodec.contains("opus") {
                args.extend(["-c:a".to_owned(), "copy".to_owned()]);
            } else {
                args.extend([
                    "-c:a".to_owned(),
                    "libopus".to_owned(),
                    "-b:a".to_owned(),
                    bitrate.to_owned(),
                ]);
            }
        }
        "ogg" => args.extend([
            "-c:a".to_owned(),
            "libvorbis".to_owned(),
            "-b:a".to_owned(),
            bitrate.to_owned(),
        ]),
        _ => args.extend(["-c:a".to_owned(), "copy".to_owned()]),
    }
    args.push(output.to_owned());

    Ok(args)
}

fn append_video_audio_codec_args(
    args: &mut Vec<String>,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
    output_format: &str,
) {
    if is_video_codec_compatible(video_codec, output_format) {
        args.extend(["-c:v".to_owned(), "copy".to_owned()]);
    } else if output_format == "webm" {
        args.extend([
            "-c:v".to_owned(),
            "libvpx-vp9".to_owned(),
            "-crf".to_owned(),
            "30".to_owned(),
            "-b:v".to_owned(),
            "0".to_owned(),
        ]);
    } else {
        args.extend([
            "-c:v".to_owned(),
            "libx264".to_owned(),
            "-preset".to_owned(),
            "fast".to_owned(),
            "-crf".to_owned(),
            "20".to_owned(),
        ]);
    }

    if is_audio_codec_compatible(audio_codec, output_format) {
        args.extend(["-c:a".to_owned(), "copy".to_owned()]);
    } else if output_format == "webm" {
        args.extend([
            "-c:a".to_owned(),
            "libopus".to_owned(),
            "-b:a".to_owned(),
            "192k".to_owned(),
        ]);
    } else {
        args.extend([
            "-c:a".to_owned(),
            "aac".to_owned(),
            "-b:a".to_owned(),
            "192k".to_owned(),
        ]);
    }

    if matches!(output_format, "mp4" | "mov") {
        args.extend(["-movflags".to_owned(), "+faststart".to_owned()]);
    }
}

/// Builds `FFmpeg` arguments for remuxing/transcoding a single combined `AudioVideo` stream.
pub fn build_single_video_ffmpeg_args(
    input_path: &Path,
    output_path: &Path,
    output_format: &str,
    source_format: &Format,
    time_range: Option<&TimeRange>,
) -> core::result::Result<Vec<String>, String> {
    let input = input_path
        .to_str()
        .ok_or_else(|| "Percorso temporaneo non UTF-8".to_owned())?;
    let output = output_path
        .to_str()
        .ok_or_else(|| "Percorso output non UTF-8".to_owned())?;

    let mut args = vec!["-y".to_owned()];
    append_trim_input_args(&mut args, time_range);
    args.extend(["-i".to_owned(), input.to_owned()]);
    append_video_audio_codec_args(
        &mut args,
        source_format.codec_info.video_codec.as_deref(),
        source_format.codec_info.audio_codec.as_deref(),
        output_format,
    );
    if time_range.is_some() {
        args.extend(["-avoid_negative_ts".to_owned(), "make_zero".to_owned()]);
    }
    args.push(output.to_owned());
    Ok(args)
}

/// Builds `FFmpeg` arguments for combining separate video and audio DASH streams.
pub fn build_combine_ffmpeg_args(
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    output_format: &str,
    video_format: &Format,
    audio_format: &Format,
    time_range: Option<&TimeRange>,
) -> core::result::Result<Vec<String>, String> {
    let video = video_path
        .to_str()
        .ok_or_else(|| "Percorso video temporaneo non UTF-8".to_owned())?;
    let audio = audio_path
        .to_str()
        .ok_or_else(|| "Percorso audio temporaneo non UTF-8".to_owned())?;
    let output = output_path
        .to_str()
        .ok_or_else(|| "Percorso output non UTF-8".to_owned())?;

    let mut args = vec!["-y".to_owned()];
    append_trim_input_args(&mut args, time_range);
    args.extend(["-i".to_owned(), video.to_owned()]);
    append_trim_input_args(&mut args, time_range);
    args.extend([
        "-i".to_owned(),
        audio.to_owned(),
        "-map".to_owned(),
        "0:v:0".to_owned(),
        "-map".to_owned(),
        "1:a:0".to_owned(),
    ]);

    append_video_audio_codec_args(
        &mut args,
        video_format.codec_info.video_codec.as_deref(),
        audio_format.codec_info.audio_codec.as_deref(),
        output_format,
    );
    if time_range.is_some() {
        args.extend(["-avoid_negative_ts".to_owned(), "make_zero".to_owned()]);
    }
    args.push(output.to_owned());
    Ok(args)
}

async fn cleanup_temp_artifact(path: &Path) {
    drop(tokio::fs::remove_file(path).await);
    let parts_path = PathBuf::from(format!("{}.parts", path.display()));
    drop(tokio::fs::remove_file(parts_path).await);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Video;
    use crate::model::playlist::Playlist;

    #[test]
    fn sanitize_stem_handles_unsafe_and_empty_titles() {
        assert_eq!(
            sanitize_output_stem("Song: Remix (10/10) | Official?*", "abc123"),
            "Song Remix (1010)  Official"
        );
        assert_eq!(sanitize_output_stem("???///...", "vid_12345"), "vid_12345");
        assert_eq!(sanitize_output_stem("", ""), "video");
    }

    #[test]
    fn parse_progress_extracts_percentage() {
        assert_eq!(
            parse_ytdlp_progress_line("[download]  42.5% of   12.34MiB at  2.00MiB/s ETA 00:03"),
            Some(42.5)
        );
        assert_eq!(
            parse_ytdlp_progress_line("[info] Downloading 1 format"),
            None
        );
    }

    #[test]
    fn codec_compatibility_checks_containers() {
        assert!(is_video_codec_compatible(Some("vp09.00.10.08"), "mp4"));
        assert!(!is_video_codec_compatible(Some("vp09.00.10.08"), "mov"));
        assert!(is_video_codec_compatible(Some("avc1.640028"), "mov"));
        assert!(!is_video_codec_compatible(Some("avc1.640028"), "webm"));
        assert!(is_audio_codec_compatible(Some("opus"), "webm"));
        assert!(!is_audio_codec_compatible(Some("opus"), "mp4"));
        assert!(is_audio_codec_compatible(Some("mp4a.40.2"), "mp4"));
        assert!(is_video_codec_compatible(Some("anything"), "mkv"));
    }

    #[test]
    fn video_deserialization_handles_missing_and_null_fields() {
        let minimal_non_yt_json = r#"{
            "id": "reel_123",
            "title": "Instagram Reel",
            "thumbnail": null,
            "description": null,
            "timestamp": null,
            "view_count": null,
            "uploader": "creator_name",
            "formats": [
                {
                    "format_id": "dash_v",
                    "ext": "mp4",
                    "vcodec": "avc1.4D401E",
                    "acodec": "none",
                    "protocol": "https",
                    "url": "https://cdn.example.com/v.mp4",
                    "height": 1080,
                    "http_headers": {
                        "User-Agent": "CustomUA/1.0",
                        "Referer": "https://www.instagram.com/"
                    }
                },
                {
                    "format_id": "dash_a",
                    "ext": "m4a",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "protocol": "https",
                    "url": "https://cdn.example.com/a.m4a",
                    "abr": 128.0
                }
            ]
        }"#;

        let video: Video = serde_json::from_str(minimal_non_yt_json)
            .expect("should deserialize minimal non-YouTube JSON");
        assert_eq!(video.id, "reel_123");
        assert!(video.select_video_or_muxed_format(VideoQuality::Best, VideoCodecPreference::Any).is_some());
        assert!(video.select_audio_or_muxed_format(AudioQuality::Best, AudioCodecPreference::AAC).is_some());

        let hdrs = video.formats[0].download_info.http_headers.to_header_map();
        assert_eq!(hdrs.get("user-agent").and_then(|v| v.to_str().ok()), Some("CustomUA/1.0"));
        assert_eq!(hdrs.get("referer").and_then(|v| v.to_str().ok()), Some("https://www.instagram.com/"));
    }

    #[test]
    fn playlist_deserialization_handles_null_and_private_entries() {
        let json = r#"{
            "id": "PL123",
            "title": "Test Playlist",
            "entries": [
                null,
                {"id": "priv1", "title": "[Private video]", "url": null},
                {"id": "ok1", "title": "Good Video", "url": "ok1", "availability": null}
            ]
        }"#;

        let pl: Playlist = serde_json::from_str(json).expect("should deserialize playlist");
        assert_eq!(pl.entries.len(), 2);
        assert!(!pl.entries[0].is_available());
        assert!(pl.entries[1].is_available());
        assert_eq!(
            pl.entries[1].resolved_url(),
            "https://www.youtube.com/watch?v=ok1"
        );
    }

    #[test]
    fn auto_detects_playlist_vs_single_video_and_mix_urls() {
        assert!(is_youtube_mix_watch_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=RDdQw4w9WgXcQ"
        ));
        assert!(!is_youtube_mix_watch_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL12345"
        ));
        assert!(!is_youtube_mix_watch_url(
            "https://www.youtube.com/playlist?list=PL12345"
        ));

        let pl_target = parse_media_target_from_json(
            r#"{"_type": "playlist", "id": "PL1", "title": "My List", "entries": [{"id": "a", "title": "A", "url": "https://www.youtube.com/watch?v=a"}]}"#,
            "https://www.youtube.com/playlist?list=PL1",
        )
        .expect("playlist parse");
        assert!(matches!(pl_target, MediaTarget::Playlist(_)));

        let vid_target = parse_media_target_from_json(
            r#"{"_type": "video", "id": "abc", "title": "Single Video", "formats": []}"#,
            "https://www.youtube.com/watch?v=abc",
        )
        .expect("video parse");
        assert!(matches!(vid_target, MediaTarget::Video(_)));
    }

    #[test]
    fn quality_mapping_supports_resolutions() {
        assert_eq!(map_video_quality("2160p"), VideoQuality::CustomHeight(2160));
        assert_eq!(map_video_quality("1440p"), VideoQuality::CustomHeight(1440));
        assert_eq!(map_video_quality("1080p"), VideoQuality::CustomHeight(1080));
        assert_eq!(map_video_quality("720p"), VideoQuality::CustomHeight(720));
        assert_eq!(map_video_quality("480p"), VideoQuality::CustomHeight(480));
        assert_eq!(map_video_quality("360p"), VideoQuality::CustomHeight(360));
    }

    #[test]
    fn parse_timestamp_and_time_range_validate_inputs() {
        assert_eq!(parse_timestamp("90"), Ok(90.0));
        assert_eq!(parse_timestamp("1:30"), Ok(90.0));
        assert_eq!(parse_timestamp("01:02:03.5"), Ok(3723.5));
        assert!(parse_timestamp("1:75").is_err());
        assert!(parse_timestamp("-5").is_err());

        assert_eq!(parse_time_range("", " "), Ok(None));
        let range = parse_time_range("0:30", "1:45")
            .expect("valid range")
            .expect("some range");
        assert_eq!(range.start_secs, Some(30.0));
        assert_eq!(range.end_secs, Some(105.0));
        assert_eq!(range.format_display(), "00:30-01:45");
        assert_eq!(range.format_filename_tag(), "00-30-01-45");
        assert_eq!(range.to_ytdlp_section(), "*00:00:30.000-00:01:45.000");

        assert!(parse_time_range("2:00", "1:00").is_err());
    }

    #[test]
    fn trim_ffmpeg_args_include_seek_and_duration() {
        let fmt_json = r#"{"format_id":"140","ext":"m4a","acodec":"mp4a.40.2","vcodec":"none"}"#;
        let fmt: Format = serde_json::from_str(fmt_json).expect("parse format");
        let tr = TimeRange {
            start_secs: Some(30.0),
            end_secs: Some(75.0),
        };

        let audio_args = build_audio_ffmpeg_args(
            Path::new("/tmp/in.m4a"),
            Path::new("/tmp/out.mp3"),
            "mp3",
            "1080p",
            &fmt,
            Some(&tr),
        )
        .expect("audio args");
        assert_eq!(audio_args[0..5], ["-y", "-ss", "30.000", "-t", "45.000"]);

        let combine_args = build_combine_ffmpeg_args(
            Path::new("/tmp/v.mp4"),
            Path::new("/tmp/a.m4a"),
            Path::new("/tmp/out.mp4"),
            "mp4",
            &fmt,
            &fmt,
            Some(&tr),
        )
        .expect("combine args");
        assert!(combine_args.windows(2).any(|w| w == ["-ss", "30.000"]));
        assert!(combine_args.windows(2).any(|w| w == ["-t", "45.000"]));
        assert!(
            combine_args
                .windows(2)
                .any(|w| w == ["-avoid_negative_ts", "make_zero"])
        );
    }

    fn e2e_session() -> DownloadSession {
        DownloadSession {
            installing_binaries: Arc::new(AtomicBool::new(false)),
            progress_download: Arc::new(AtomicU64::new(0)),
            cancel_download: Arc::new(AtomicBool::new(false)),
            downloaded_video_name: Arc::new(RwLock::new(String::new())),
            playlist_progress: Arc::new(RwLock::new(None)),
            status_detail: Arc::new(RwLock::new(None)),
            repaint: Arc::new(|| {}),
        }
    }

    fn e2e_request(url: &str, fmt: &str, quality: &str, test_dir: &Path) -> DownloadRequest {
        DownloadRequest {
            url: url.to_owned(),
            output_format: fmt.to_owned(),
            output_quality: quality.to_owned(),
            output_path: test_dir.to_path_buf(),
            time_range: None,
            download_subtitles: false,
            preferred_lang: "en".to_owned(),
        }
    }

    #[test]
    #[ignore = "requires live network access to YouTube and GitHub"]
    fn live_download_all_formats_and_cancel_work_end_to_end() {
        let test_dir = std::env::temp_dir().join(format!(
            "yt_dl_e2e_{}",
            crate::utils::fs::random_filename(8)
        ));
        std::fs::create_dir_all(&test_dir).expect("create temp test dir");

        for (fmt, quality) in [
            ("mp4", "High"),
            ("mp3", "Medium"),
            ("webm", "Low"),
            ("mkv", "Low"),
            ("mov", "Low"),
            ("m4a", "Medium"),
            ("opus", "Low"),
            ("ogg", "Low"),
            ("wav", "Low"),
        ] {
            let session = e2e_session();
            let req = e2e_request(
                "https://www.youtube.com/watch?v=jNQXAC9IVRw",
                fmt,
                quality,
                &test_dir,
            );
            let res = run_download(req, session.clone());
            assert!(res.is_ok(), "Download for {fmt} failed: {res:?}");
            let expected = test_dir.join(format!("Me at the zoo.{fmt}"));
            assert!(expected.exists(), "Missing output file: {expected:?}");
            let size = std::fs::metadata(&expected).expect("stat output").len();
            assert!(
                size > 10_000,
                "Output file {expected:?} unexpectedly small: {size} bytes"
            );
            assert_eq!(session.progress_download.load(Ordering::Acquire), 1000);
        }

        // Test trimmed clip download (00:02 - 00:08)
        let mut trim_req = e2e_request(
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "mp4",
            "360p",
            &test_dir,
        );
        trim_req.time_range = Some(TimeRange {
            start_secs: Some(2.0),
            end_secs: Some(8.0),
        });
        trim_req.download_subtitles = true;
        let res_trim = run_download(trim_req, e2e_session());
        assert!(res_trim.is_ok(), "Trimmed download failed: {res_trim:?}");
        let trimmed_path = test_dir.join("Me at the zoo [00-02-00-08].mp4");
        assert!(trimmed_path.exists(), "Missing trimmed file: {trimmed_path:?}");

        // Test TVHTML5 / EJS JS-runtime video (dQw4w9WgXcQ) which rejects mismatched User-Agent with 403
        let session_rick = e2e_session();
        let res_rick = run_download(
            e2e_request(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "mp4",
                "Low",
                &test_dir,
            ),
            session_rick.clone(),
        );
        assert!(res_rick.is_ok(), "TVHTML5/EJS download failed: {res_rick:?}");
        assert_eq!(session_rick.progress_download.load(Ordering::Acquire), 1000);

        // Test cancellation cleanly aborts and returns Err("Download cancelled")
        let session_cancel = e2e_session();
        session_cancel.cancel_download.store(true, Ordering::SeqCst);
        let res_cancel = run_download(
            e2e_request(
                "https://www.youtube.com/watch?v=jNQXAC9IVRw",
                "mp4",
                "Low",
                &test_dir,
            ),
            session_cancel,
        );
        assert_eq!(res_cancel, Err("Download cancelled".to_owned()));

        // Verify no leftover temp files remain
        let leftover_temps: Vec<_> = std::fs::read_dir(&test_dir)
            .expect("read test dir")
            .filter_map(core::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("temp_"))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "Leftover temp files: {leftover_temps:?}"
        );

        drop(std::fs::remove_dir_all(&test_dir));
    }
}
