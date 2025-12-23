use crate::prelude::*;
use std::path::PathBuf;
use std::string;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tokio::runtime::Runtime;

// Contains the behaviour of downloading part etc.
pub fn main(
    url: &string::String,
    output_format: &string::String,
    output_quality: &string::String,
    installing_binaries: &Arc<AtomicBool>,
    progress_download: Arc<AtomicU64>,
    cancel_download: &Arc<AtomicBool>,
    output_path: &PathBuf,
    is_playlist: &Arc<AtomicBool>,
    downloaded_video_name: &Arc<RwLock<String>>,
) -> core::result::Result<(), Box<dyn std::error::Error>> {
    let rt = Runtime::new().unwrap();

    rt.block_on(async {
        installing_binaries.store(true, Ordering::SeqCst);

        let mut output_dir = PathBuf::from(output_path);
        // To install from new
        if !output_path.exists() {
            output_dir = PathBuf::from("output");
        }
        let fetcher = Youtube::with_new_binaries(PathBuf::from("libs"), output_dir).await?;

        fetcher.update_downloader().await?;

        installing_binaries.store(false, Ordering::SeqCst);

        // -- Binaries installation finished --
        // Downloading part

        // If the playlist option is selected
        if is_playlist.load(Ordering::Acquire) {
            let playlist = fetcher.fetch_playlist_infos(url.clone()).await?;

            for playlist_entry in playlist.entries {
                let current_video = fetcher.fetch_video_infos(playlist_entry.url).await?;

                quality_choosing(&current_video, &output_format, &output_quality);

                let mut output_name = current_video.title.clone();

                *downloaded_video_name.write().unwrap() = output_name.clone();
                output_name.push_str(".");
                output_name.push_str(&output_format);

                download_progress(
                    &current_video,
                    &output_name,
                    progress_download.clone(),
                    &cancel_download,
                    &fetcher,
                )
                .await?;

                if cancel_download.load(Ordering::Acquire) == true {
                    break;
                }
            }
        } else {
            let video = fetcher.fetch_video_infos(url.clone()).await?;

            quality_choosing(&video, &output_format, &output_quality);

            let mut output_name = video.title.clone();

            print!("debug");

            // Adding specified format
            *downloaded_video_name.write().unwrap() = video.title.clone();
            output_name.push_str(".");
            output_name.push_str(&output_format);

            download_progress(
                &video,
                &output_name,
                progress_download.clone(),
                &cancel_download,
                &fetcher,
            )
            .await?;
        }


        Ok(())
    })
}

pub async fn download_progress(
    video: &crate::model::Video,
    output_name: &string::String,
    progress_download: Arc<AtomicU64>,
    cancel_download: &Arc<AtomicBool>,
    fetcher: &Youtube,
) -> core::result::Result<(), Box<dyn std::error::Error>> {
    let download_id = fetcher
        .download_video_with_progress(&video, output_name, move |downloaded, total| {
            let percentage = (downloaded as f64 / total as f64 * 100.0) as u64;

            progress_download.store(percentage, Ordering::SeqCst);
            println!("Progress: {}/{} bytes ({}%)", downloaded, total, percentage);
        })
        .await?;

    let status = fetcher.get_download_status(download_id).await;
    println!("Download status: {:?}", status);
    while fetcher.get_download_status(download_id).await != Some(DownloadStatus::Completed)
        && fetcher.get_download_status(download_id).await != Some(DownloadStatus::Canceled)
    {
        if cancel_download.load(Ordering::Acquire) == true {
            fetcher.cancel_download(download_id).await;
        }
    }

    Ok(())
}

// Function for choosing quality of the current video to download
pub fn quality_choosing (
    video: &crate::model::Video,
    output_format: &string::String,
    output_quality: &string::String,
) {
    // Defining available audio formats
    let audio_formats = ["wav", "mp3", "opus", "ogg", "m4a"];

    if audio_formats.contains(&output_format.as_str()) {
        match output_quality.as_str() {
            "Best" => video.select_audio_format(AudioQuality::Best, AudioCodecPreference::Any),
            "High" => video.select_audio_format(AudioQuality::High, AudioCodecPreference::Any),
            "Medium" => video.select_audio_format(AudioQuality::Medium, AudioCodecPreference::Any),
            "Low" => video.select_audio_format(AudioQuality::Low, AudioCodecPreference::Any),
            _ => video.select_audio_format(AudioQuality::Best, AudioCodecPreference::Any),
        };
    } else {
        match output_quality.as_str() {
            "Best" => video.select_video_format(VideoQuality::Best, VideoCodecPreference::Any),
            "High" => video.select_video_format(VideoQuality::High, VideoCodecPreference::Any),
            "Medium" => video.select_video_format(VideoQuality::Medium, VideoCodecPreference::Any),
            "Low" => video.select_video_format(VideoQuality::Low, VideoCodecPreference::Any),
            _ => video.select_video_format(VideoQuality::Best, VideoCodecPreference::Any),
        };
    }

}
