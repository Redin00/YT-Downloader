use crate::ytdl::{self, DownloadRequest, DownloadSession};
use gettext::Catalog;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

fn load_catalog(language: &str) -> Catalog {
    let bytes: &[u8] = match language {
        "it" => include_bytes!("../assets/locales/it_IT.mo"),
        _ => include_bytes!("../assets/locales/en_US.mo"),
    };
    Catalog::parse(bytes).unwrap_or_else(|_| Catalog::empty())
}

fn configure_fonts(ctx: &egui::Context) {
    let font_data1 = Arc::new(egui::FontData::from_static(include_bytes!(
        "../assets/fonts/Arial-lgt.ttf"
    )));
    let font_data2 = Arc::new(egui::FontData::from_static(include_bytes!(
        "../assets/fonts/Road_Rage.otf"
    )));

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("first_font".to_owned(), font_data1);
    fonts.font_data.insert("second_font".to_owned(), font_data2);

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        family.insert(0, "first_font".to_owned());
    }
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        family.insert(0, "second_font".to_owned());
    }

    ctx.set_fonts(fonts);
}

#[derive(Clone, Copy)]
struct LayoutMetrics {
    scale: f32,
    compact: bool,
    logo_max_size: egui::Vec2,
    url_height: f32,
    path_btn_size: egui::Vec2,
    path_entry_width: f32,
    trim_input_width: f32,
    primary_btn_size: egui::Vec2,
    cancel_btn_size: egui::Vec2,
    action_font_size: f32,
    progress_height: f32,
    section_gap: f32,
}

impl LayoutMetrics {
    fn from_size(avail_w: f32, avail_h: f32) -> Self {
        let safe_w = avail_w.max(200.0);
        let safe_h = avail_h.max(200.0);
        let scale = (safe_w / 990.0).min(safe_h / 660.0).clamp(0.85, 1.45);
        let compact = safe_w < 680.0;

        Self {
            scale,
            compact,
            logo_max_size: egui::vec2(
                (safe_w * 0.71).clamp(240.0, 820.0),
                (safe_h * 0.24).clamp(72.0, 180.0),
            ),
            url_height: (80.0 * scale).clamp(48.0, 112.0),
            path_btn_size: egui::vec2(
                (125.0 * scale).clamp(115.0, 180.0),
                (35.0 * scale).clamp(30.0, 48.0),
            ),
            path_entry_width: if compact {
                (safe_w - 16.0).max(180.0)
            } else {
                (safe_w * 0.23).clamp(180.0, 460.0)
            },
            trim_input_width: (68.0 * scale).clamp(58.0, 102.0),
            primary_btn_size: egui::vec2(
                (160.0 * scale).clamp(140.0, 232.0),
                (56.0 * scale).clamp(44.0, 78.0),
            ),
            cancel_btn_size: egui::vec2(
                (140.0 * scale).clamp(120.0, 203.0),
                (56.0 * scale).clamp(44.0, 78.0),
            ),
            action_font_size: (20.0 * scale).clamp(16.0, 28.0),
            progress_height: (20.0 * scale).clamp(16.0, 30.0),
            section_gap: (18.0 * scale).clamp(10.0, 28.0),
        }
    }
}

fn apply_responsive_text_styles(ctx: &egui::Context, scale: f32) {
    let text_scale = scale.clamp(0.95, 1.30);
    ctx.style_mut(|style| {
        style.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::proportional(9.0 * text_scale),
        );
        style.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::proportional(12.5 * text_scale),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::proportional(12.5 * text_scale),
        );
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::proportional(18.0 * text_scale),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::monospace(12.0 * text_scale),
        );
    });
}

#[derive(Clone, PartialEq, Eq)]
enum QueueStatus {
    Queued,
    Downloading,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Clone)]
struct QueueItem {
    id: u64,
    request: DownloadRequest,
    title: Option<String>,
    status: QueueStatus,
    detail: Option<String>,
}

struct WorkerShared {
    queue: Arc<RwLock<Vec<QueueItem>>>,
    download_running: Arc<AtomicBool>,
    installing_binaries: Arc<AtomicBool>,
    progress_download: Arc<AtomicU64>,
    cancel_download: Arc<AtomicBool>,
    result_flag: Arc<AtomicU64>,
    downloaded_video_name: Arc<RwLock<String>>,
    playlist_progress: Arc<RwLock<Option<(usize, usize)>>>,
    status_detail: Arc<RwLock<Option<String>>>,
    error_message: Arc<RwLock<Option<String>>>,
    ctx: egui::Context,
}

/// Main application struct persisted via `eframe::Storage`.
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct MyApp {
    #[serde(skip)]
    url_text: String,

    #[serde(skip)]
    trim_start_text: String,

    #[serde(skip)]
    trim_end_text: String,

    download_subtitles: bool,

    #[serde(skip)]
    output_format: String,

    #[serde(skip)]
    output_quality: String,

    #[serde(skip)]
    progress_download: Arc<AtomicU64>, // scaled 0..=1000

    #[serde(skip)]
    download_running: Arc<AtomicBool>,

    #[serde(skip)]
    cancel_download: Arc<AtomicBool>,

    #[serde(skip)]
    installing_binaries: Arc<AtomicBool>,

    #[serde(skip)]
    updating_ytdlp: Arc<AtomicBool>,

    #[serde(skip)]
    queue: Arc<RwLock<Vec<QueueItem>>>,

    #[serde(skip)]
    next_job_id: u64,

    #[serde(skip)]
    result_flag: Arc<AtomicU64>, // 0=Idle, 1=Ok, 2=Err, 3=Cancelled, 4=Updated

    #[serde(skip)]
    display_messagebox: bool,

    #[serde(skip)]
    downloaded_video_name: Arc<RwLock<String>>,

    #[serde(skip)]
    playlist_progress: Arc<RwLock<Option<(usize, usize)>>>,

    #[serde(skip)]
    status_detail: Arc<RwLock<Option<String>>>,

    #[serde(skip)]
    error_message: Arc<RwLock<Option<String>>>,

    #[serde(skip)]
    catalog: Catalog,

    language: String,
    output_path: PathBuf,
    output_path_text: String,
}

impl Default for MyApp {
    fn default() -> Self {
        let default_dir = ytdl::default_output_dir();
        let default_dir_text = default_dir.display().to_string();
        Self {
            url_text: String::new(),
            trim_start_text: String::new(),
            trim_end_text: String::new(),
            download_subtitles: false,
            output_format: "mp4".to_owned(),
            output_quality: "1080p".to_owned(),
            progress_download: Arc::new(AtomicU64::new(0)),
            download_running: Arc::new(AtomicBool::new(false)),
            cancel_download: Arc::new(AtomicBool::new(false)),
            installing_binaries: Arc::new(AtomicBool::new(false)),
            updating_ytdlp: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(RwLock::new(Vec::new())),
            next_job_id: 1,
            result_flag: Arc::new(AtomicU64::new(0)),
            display_messagebox: false,
            downloaded_video_name: Arc::new(RwLock::new(String::new())),
            playlist_progress: Arc::new(RwLock::new(None)),
            status_detail: Arc::new(RwLock::new(None)),
            error_message: Arc::new(RwLock::new(None)),
            catalog: load_catalog("en"),
            language: "en".to_owned(),
            output_path: default_dir,
            output_path_text: default_dir_text,
        }
    }
}

fn take_next_queued_job(queue: &Arc<RwLock<Vec<QueueItem>>>) -> Option<(u64, DownloadRequest)> {
    let mut guard = queue.write().ok()?;
    let item = guard
        .iter_mut()
        .find(|item| item.status == QueueStatus::Queued)?;
    item.status = QueueStatus::Downloading;
    Some((item.id, item.request.clone()))
}

fn finalize_queue_job(
    shared: &WorkerShared,
    job_id: u64,
    outcome: core::result::Result<Option<String>, String>,
) {
    let latest_title = shared
        .downloaded_video_name
        .read()
        .ok()
        .map(|g| g.trim().to_owned())
        .filter(|s| !s.is_empty());
    let was_cancelled = shared.cancel_download.load(Ordering::Acquire);

    let (status, detail) = if was_cancelled {
        shared.result_flag.store(3, Ordering::SeqCst);
        (QueueStatus::Cancelled, None)
    } else {
        match outcome {
            Ok(detail) => {
                if let Ok(mut guard) = shared.status_detail.write() {
                    *guard = detail.clone();
                }
                shared.result_flag.store(1, Ordering::SeqCst);
                (QueueStatus::Done, detail)
            }
            Err(err) => {
                log::error!("Download failed: {err}");
                if let Ok(mut guard) = shared.error_message.write() {
                    *guard = Some(err.clone());
                }
                shared.result_flag.store(2, Ordering::SeqCst);
                (QueueStatus::Failed(err), None)
            }
        }
    };

    if let Ok(mut guard) = shared.queue.write()
        && let Some(item) = guard.iter_mut().find(|item| item.id == job_id)
    {
        if item.title.is_none() {
            item.title = latest_title;
        }
        item.status = status;
        item.detail = detail;
    }
}

fn reset_job_progress(shared: &WorkerShared) {
    shared.result_flag.store(0, Ordering::SeqCst);
    shared.progress_download.store(0, Ordering::SeqCst);
    shared.cancel_download.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = shared.error_message.write() {
        *guard = None;
    }
    if let Ok(mut guard) = shared.status_detail.write() {
        *guard = None;
    }
    if let Ok(mut guard) = shared.downloaded_video_name.write() {
        guard.clear();
    }
    if let Ok(mut guard) = shared.playlist_progress.write() {
        *guard = None;
    }
    shared.ctx.request_repaint();
}

fn run_queue_worker(shared: &WorkerShared) {
    while let Some((job_id, request)) = take_next_queued_job(&shared.queue) {
        reset_job_progress(shared);

        let repaint_ctx = shared.ctx.clone();
        let session = DownloadSession {
            installing_binaries: Arc::clone(&shared.installing_binaries),
            progress_download: Arc::clone(&shared.progress_download),
            cancel_download: Arc::clone(&shared.cancel_download),
            downloaded_video_name: Arc::clone(&shared.downloaded_video_name),
            playlist_progress: Arc::clone(&shared.playlist_progress),
            status_detail: Arc::clone(&shared.status_detail),
            repaint: Arc::new(move || repaint_ctx.request_repaint()),
        };

        let outcome = ytdl::run_download(request, session);
        finalize_queue_job(shared, job_id, outcome);
    }

    shared.installing_binaries.store(false, Ordering::SeqCst);
    shared.download_running.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = shared.downloaded_video_name.write() {
        guard.clear();
    }
    if let Ok(mut guard) = shared.playlist_progress.write() {
        *guard = None;
    }
    shared.ctx.request_repaint();
}

impl MyApp {
    /// Called once before the first frame.
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_fonts(&cc.egui_ctx);

        let mut app: Self = if let Some(storage) = cc.storage {
            eframe::get_value(storage, eframe::APP_KEY).unwrap_or_default()
        } else {
            Self::default()
        };

        if app.output_path.as_os_str().is_empty() && app.output_path_text.trim().is_empty() {
            let default_dir = ytdl::default_output_dir();
            app.output_path_text = default_dir.display().to_string();
            app.output_path = default_dir;
        }
        app.catalog = load_catalog(&app.language);
        app
    }

    fn quality_label(quality: &str) -> String {
        match quality {
            "2160p" => "2160p (4K)".to_owned(),
            "1440p" => "1440p (2K)".to_owned(),
            _ => quality.to_owned(),
        }
    }

    fn set_error_banner(&self, err: String) {
        if let Ok(mut guard) = self.error_message.write() {
            *guard = Some(err);
        }
        self.result_flag.store(2, Ordering::SeqCst);
    }

    fn enqueue_download(&mut self, ctx: &egui::Context) {
        if self.updating_ytdlp.load(Ordering::Acquire) {
            return;
        }

        let trimmed_url = self.url_text.trim().to_owned();
        if trimmed_url.is_empty() {
            self.set_error_banner("Please enter a valid URL.".to_owned());
            return;
        }

        let time_range = match ytdl::parse_time_range(&self.trim_start_text, &self.trim_end_text) {
            Ok(range) => range,
            Err(err) => {
                self.set_error_banner(err);
                return;
            }
        };

        let request = DownloadRequest {
            url: trimmed_url,
            output_format: self.output_format.clone(),
            output_quality: self.output_quality.clone(),
            output_path: self.output_path.clone(),
            time_range,
            download_subtitles: self.download_subtitles,
            preferred_lang: self.language.clone(),
        };

        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.saturating_add(1);
        if let Ok(mut guard) = self.queue.write() {
            guard.push(QueueItem {
                id: job_id,
                request,
                title: None,
                status: QueueStatus::Queued,
                detail: None,
            });
        }

        self.url_text.clear();
        self.ensure_queue_worker(ctx);
    }

    fn ensure_queue_worker(&self, ctx: &egui::Context) {
        if self
            .download_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let shared = WorkerShared {
            queue: Arc::clone(&self.queue),
            download_running: Arc::clone(&self.download_running),
            installing_binaries: Arc::clone(&self.installing_binaries),
            progress_download: Arc::clone(&self.progress_download),
            cancel_download: Arc::clone(&self.cancel_download),
            result_flag: Arc::clone(&self.result_flag),
            downloaded_video_name: Arc::clone(&self.downloaded_video_name),
            playlist_progress: Arc::clone(&self.playlist_progress),
            status_detail: Arc::clone(&self.status_detail),
            error_message: Arc::clone(&self.error_message),
            ctx: ctx.clone(),
        };

        thread::spawn(move || run_queue_worker(&shared));
    }

    fn start_ytdlp_update(&self, ctx: &egui::Context) {
        if self.updating_ytdlp.load(Ordering::Acquire)
            || self.download_running.load(Ordering::Acquire)
        {
            return;
        }
        self.updating_ytdlp.store(true, Ordering::SeqCst);
        self.result_flag.store(0, Ordering::SeqCst);
        if let Ok(mut guard) = self.error_message.write() {
            *guard = None;
        }

        let updating_clone = Arc::clone(&self.updating_ytdlp);
        let result_clone = Arc::clone(&self.result_flag);
        let error_clone = Arc::clone(&self.error_message);
        let repaint_ctx = ctx.clone();

        thread::spawn(move || {
            match ytdl::update_ytdlp_binary() {
                Ok(_) => result_clone.store(4, Ordering::SeqCst),
                Err(err) => {
                    log::error!("yt-dlp update failed: {err}");
                    if let Ok(mut guard) = error_clone.write() {
                        *guard = Some(err);
                    }
                    result_clone.store(2, Ordering::SeqCst);
                }
            }
            updating_clone.store(false, Ordering::SeqCst);
            repaint_ctx.request_repaint();
        });
    }

    fn render_top_menu(&mut self, ctx: &egui::Context, is_running: bool, is_updating: bool) {
        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                let is_web = cfg!(target_arch = "wasm32");
                if !is_web {
                    let language_label = self.catalog.gettext("language_button").to_owned();
                    let quit_label = self.catalog.gettext("quit_button").to_owned();
                    let mut next_lang: Option<String> = None;
                    let mut should_quit = false;

                    ui.menu_button(language_label, |ui| {
                        let it_lang = self.language == "it";
                        let en_lang = !it_lang;

                        if ui.add(egui::RadioButton::new(it_lang, "Italiano")).clicked() {
                            next_lang = Some("it".to_owned());
                            ui.close();
                        }
                        if ui.add(egui::RadioButton::new(en_lang, "English")).clicked() {
                            next_lang = Some("en".to_owned());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button(quit_label).clicked() {
                            should_quit = true;
                        }
                    });

                    if let Some(lang) = next_lang {
                        self.language = lang;
                        self.catalog = load_catalog(&self.language);
                    }
                    if should_quit {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }

                    ui.add_space(8.0);
                    ui.add_enabled_ui(!is_running && !is_updating, |ui| {
                        if ui.button(self.catalog.gettext("update_ytdlp")).clicked() {
                            self.start_ytdlp_update(ctx);
                        }
                    });
                    ui.add_space(8.0);
                }

                egui::widgets::global_theme_preference_buttons(ui);
            });
        });
    }

    fn cancel_active_and_pending(&self) {
        self.cancel_download.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.queue.write() {
            for item in guard.iter_mut() {
                if item.status == QueueStatus::Queued {
                    item.status = QueueStatus::Cancelled;
                }
            }
        }
    }

    fn render_cancel_dialog(&mut self, ctx: &egui::Context) {
        if !self.display_messagebox {
            return;
        }
        let has_pending = self
            .queue
            .read()
            .is_ok_and(|q| q.iter().any(|item| item.status == QueueStatus::Queued));
        let prompt = if has_pending {
            self.catalog.gettext("cancel_all_text").to_owned()
        } else {
            self.catalog.gettext("cancelling_download_text").to_owned()
        };
        let title = self.catalog.gettext("messagebox_title").to_owned();
        let yes_label = self.catalog.gettext("yes_messagebox").to_owned();
        let no_label = self.catalog.gettext("no_messagebox").to_owned();

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(prompt);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(yes_label).clicked() {
                        self.display_messagebox = false;
                        self.cancel_active_and_pending();
                    } else if ui.button(no_label).clicked() {
                        self.display_messagebox = false;
                    }
                });
            });
    }

    fn render_status_banner(&self, ui: &mut egui::Ui, is_running: bool, is_updating: bool) {
        let flag = self.result_flag.load(Ordering::Acquire);
        if flag == 0 {
            if is_updating {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.heading(self.catalog.gettext("updating_ytdlp"));
                });
            } else if self.installing_binaries.load(Ordering::Acquire) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.heading(self.catalog.gettext("binaries_downloading"));
                });
            } else if is_running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.heading(self.catalog.gettext("download_ongoing"));
                });

                if let Ok(pl_guard) = self.playlist_progress.read()
                    && let Some((cur, total)) = *pl_guard
                {
                    ui.label(format!(
                        "{}: {cur}/{total}",
                        self.catalog.gettext("playlist_item")
                    ));
                }

                if let Ok(name_guard) = self.downloaded_video_name.read()
                    && !name_guard.is_empty()
                {
                    ui.label(format!(
                        "{}: {}",
                        self.catalog.gettext("title_video"),
                        *name_guard
                    ));
                }
            }
            return;
        }

        ui.horizontal(|ui| {
            match flag {
                1 => {
                    ui.colored_label(
                        egui::Color32::from_rgb(76, 175, 80),
                        egui::RichText::new(self.catalog.gettext("download_succeded")).heading(),
                    );
                }
                2 => {
                    ui.colored_label(
                        egui::Color32::from_rgb(239, 83, 80),
                        egui::RichText::new(self.catalog.gettext("download_failed")).heading(),
                    );
                }
                3 => {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 167, 38),
                        egui::RichText::new(self.catalog.gettext("download_cancelled")).heading(),
                    );
                }
                4 => {
                    ui.colored_label(
                        egui::Color32::from_rgb(76, 175, 80),
                        egui::RichText::new(self.catalog.gettext("ytdlp_updated")).heading(),
                    );
                }
                _ => {}
            }
            if ui.small_button("×").clicked() {
                self.result_flag.store(0, Ordering::SeqCst);
            }
        });

        if flag == 1
            && let Ok(detail_guard) = self.status_detail.read()
            && let Some(ref detail) = *detail_guard
        {
            ui.label(detail);
        }

        if flag == 2
            && let Ok(err_guard) = self.error_message.read()
            && let Some(ref err) = *err_guard
        {
            ui.colored_label(egui::Color32::from_rgb(239, 120, 120), err);
        }
    }

    fn render_url_row(&mut self, ui: &mut egui::Ui, metrics: LayoutMetrics) -> bool {
        let mut submit_enter = false;
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.url_text)
                .desired_width(f32::INFINITY)
                .min_size(egui::vec2(180.0, metrics.url_height))
                .vertical_align(egui::Align::Center)
                .font(egui::TextStyle::Heading)
                .text_color(egui::Color32::from_rgb(87, 85, 65))
                .hint_text(self.catalog.gettext("url_entry")),
        );
        if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit_enter = true;
        }
        submit_enter
    }

    fn render_left_options(&mut self, ui: &mut egui::Ui, metrics: LayoutMetrics) {
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("choose_format")
                .selected_text(&self.output_format)
                .show_ui(ui, |ui| {
                    for fmt in [
                        "mp4", "mp3", "webm", "wav", "m4a", "mov", "mkv", "opus", "ogg",
                    ] {
                        ui.selectable_value(&mut self.output_format, fmt.to_owned(), fmt);
                    }
                })
                .response
                .on_hover_text(self.catalog.gettext("choose_format"));

            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                let selected_quality = Self::quality_label(&self.output_quality);
                egui::ComboBox::from_id_salt("choose_quality")
                    .selected_text(selected_quality)
                    .show_ui(ui, |ui| {
                        for val in ["2160p", "1440p", "1080p", "720p", "480p", "360p"] {
                            let label = Self::quality_label(val);
                            ui.selectable_value(&mut self.output_quality, val.to_owned(), label);
                        }
                    })
                    .response
                    .on_hover_text(self.catalog.gettext("choose_quality"));

                ui.add_space(12.0);
                ui.checkbox(
                    &mut self.download_subtitles,
                    self.catalog.gettext("download_subtitles"),
                );

                ui.add_space(16.0);
                ui.label(self.catalog.gettext("trim_from"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.trim_start_text)
                        .desired_width(metrics.trim_input_width)
                        .hint_text("00:00"),
                );
                ui.label(self.catalog.gettext("trim_to"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.trim_end_text)
                        .desired_width(metrics.trim_input_width)
                        .hint_text("01:30"),
                );
            });
        });
    }

    fn render_path_picker_inner(&mut self, ui: &mut egui::Ui, metrics: LayoutMetrics) {
        let base_font = if self.language == "it" { 10.0 } else { 14.0 };
        let path_btn_font_size = (base_font * metrics.scale).clamp(9.0, 20.0);
        ui.allocate_ui_with_layout(
            metrics.path_btn_size,
            egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
            |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(self.catalog.gettext("choose_path"))
                                .family(egui::FontFamily::Monospace)
                                .strong()
                                .size(path_btn_font_size)
                                .color(egui::Color32::BLACK),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .corner_radius(1.0)
                        .min_size(metrics.path_btn_size)
                        .fill(egui::Color32::GRAY),
                    )
                    .clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_folder()
                {
                    self.output_path = path;
                    self.output_path_text = self.output_path.display().to_string();
                }
            },
        );

        ui.add_space(8.0);
        let entry_height = (30.0 * metrics.scale).clamp(26.0, 42.0);
        let path_entry = ui.add(
            egui::TextEdit::singleline(&mut self.output_path_text)
                .desired_width(metrics.path_entry_width)
                .min_size(egui::vec2(140.0, entry_height))
                .vertical_align(egui::Align::Center)
                .font(egui::TextStyle::Heading)
                .text_color(egui::Color32::from_rgb(237, 237, 228))
                .background_color(egui::Color32::from_rgb(71, 71, 70))
                .horizontal_align(egui::Align::LEFT)
                .hint_text("/output/"),
        );
        if path_entry.changed() {
            self.output_path = PathBuf::from(&self.output_path_text);
        }
    }

    fn render_right_path_picker(&mut self, ui: &mut egui::Ui, metrics: LayoutMetrics) {
        if metrics.compact {
            ui.vertical(|ui| {
                self.render_path_picker_inner(ui, metrics);
            });
        } else {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.add_space(15.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                    self.render_path_picker_inner(ui, metrics);
                });
            });
        }
    }

    fn render_controls(
        &mut self,
        ui: &mut egui::Ui,
        metrics: LayoutMetrics,
        is_updating: bool,
    ) -> bool {
        let mut submit_enter = false;
        ui.add_enabled_ui(!is_updating, |ui| {
            submit_enter = self.render_url_row(ui, metrics);
            ui.add_space((14.0 * metrics.scale).clamp(8.0, 22.0));
            if metrics.compact {
                self.render_left_options(ui, metrics);
                ui.add_space(10.0);
                self.render_right_path_picker(ui, metrics);
            } else {
                ui.horizontal(|ui| {
                    self.render_left_options(ui, metrics);
                    self.render_right_path_picker(ui, metrics);
                });
            }
        });
        submit_enter
    }

    fn render_action_buttons(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        metrics: LayoutMetrics,
        is_running: bool,
        is_updating: bool,
        submit_enter: bool,
    ) {
        let primary_label = if is_running {
            self.catalog.gettext("add_to_queue")
        } else {
            self.catalog.gettext("download_button")
        };

        let gap = (12.0 * metrics.scale).clamp(8.0, 18.0);
        let total_w = if is_running {
            metrics.primary_btn_size.x + gap + metrics.cancel_btn_size.x
        } else {
            metrics.primary_btn_size.x
        };
        let left_pad = ((ui.available_width() - total_w) * 0.5).max(0.0);

        let mut trigger_enqueue = false;
        ui.horizontal(|ui| {
            ui.add_space(left_pad);
            let primary_clicked = ui
                .add_enabled(
                    !is_updating,
                    egui::Button::new(
                        egui::RichText::new(primary_label)
                            .family(egui::FontFamily::Monospace)
                            .strong()
                            .size(metrics.action_font_size)
                            .color(egui::Color32::BLACK),
                    )
                    .corner_radius(6.0)
                    .min_size(metrics.primary_btn_size)
                    .fill(egui::Color32::CYAN),
                )
                .clicked();

            if primary_clicked || (submit_enter && !is_updating) {
                trigger_enqueue = true;
            }

            if is_running {
                ui.add_space(gap);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(self.catalog.gettext("cancel_button"))
                                .family(egui::FontFamily::Monospace)
                                .strong()
                                .size(metrics.action_font_size)
                                .color(egui::Color32::BLACK),
                        )
                        .corner_radius(6.0)
                        .min_size(metrics.cancel_btn_size)
                        .fill(egui::Color32::from_rgb(229, 115, 115)),
                    )
                    .clicked()
                {
                    self.display_messagebox = true;
                }
            }
        });

        if trigger_enqueue {
            self.enqueue_download(ctx);
        }
    }

    fn queue_status_badge(&self, status: &QueueStatus, progress: f32) -> (String, egui::Color32) {
        match status {
            QueueStatus::Queued => (
                self.catalog.gettext("status_queued").to_owned(),
                egui::Color32::LIGHT_GRAY,
            ),
            QueueStatus::Downloading => (
                format!(
                    "{} ({:.0}%)",
                    self.catalog.gettext("status_downloading"),
                    progress * 100.0
                ),
                egui::Color32::LIGHT_BLUE,
            ),
            QueueStatus::Done => (
                self.catalog.gettext("status_done").to_owned(),
                egui::Color32::from_rgb(76, 175, 80),
            ),
            QueueStatus::Failed(_) => (
                self.catalog.gettext("status_failed").to_owned(),
                egui::Color32::from_rgb(239, 83, 80),
            ),
            QueueStatus::Cancelled => (
                self.catalog.gettext("status_cancelled").to_owned(),
                egui::Color32::from_rgb(255, 167, 38),
            ),
        }
    }

    fn render_queue_panel(&self, ui: &mut egui::Ui, progress_float: f32) {
        let snapshot = self
            .queue
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        if snapshot.is_empty() {
            return;
        }

        let has_finished = snapshot.iter().any(|item| {
            matches!(
                item.status,
                QueueStatus::Done | QueueStatus::Failed(_) | QueueStatus::Cancelled
            )
        });
        let mut clear_finished = false;
        let mut remove_id: Option<u64> = None;
        let mut cancel_active = false;

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.strong(format!(
                "{} ({})",
                self.catalog.gettext("queue_title"),
                snapshot.len()
            ));
            if has_finished {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button(self.catalog.gettext("clear_finished")).clicked() {
                        clear_finished = true;
                    }
                });
            }
        });

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for item in &snapshot {
                let (badge_text, badge_color) =
                    self.queue_status_badge(&item.status, progress_float);
                let display_name = item
                    .title
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&item.request.url);

                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(badge_color, format!("[{badge_text}]"));
                    ui.label(display_name);

                    let mut tags = format!(
                        "{} · {}",
                        item.request.output_format, item.request.output_quality
                    );
                    if let Some(ref range) = item.request.time_range {
                        tags.push_str(" · ");
                        tags.push_str(&range.format_display());
                    }
                    if item.request.download_subtitles {
                        tags.push_str(" · sub");
                    }
                    ui.small(tags);

                    if ui.small_button("×").clicked() {
                        if item.status == QueueStatus::Downloading {
                            cancel_active = true;
                        } else {
                            remove_id = Some(item.id);
                        }
                    }
                });

                if let QueueStatus::Failed(ref err) = item.status {
                    ui.colored_label(egui::Color32::from_rgb(239, 120, 120), err);
                } else if let Some(ref detail) = item.detail {
                    ui.small(detail);
                }
            }
        });

        if cancel_active {
            self.cancel_download.store(true, Ordering::SeqCst);
        }
        if clear_finished && let Ok(mut guard) = self.queue.write() {
            guard.retain(|item| matches!(item.status, QueueStatus::Queued | QueueStatus::Downloading));
        } else if let Some(id) = remove_id
            && let Ok(mut guard) = self.queue.write()
        {
            guard.retain(|item| item.id != id);
        }
    }
}

impl eframe::App for MyApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, self);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let viewport_size = ctx.screen_rect().size();
        let viewport_scale = (viewport_size.x / 1200.0)
            .min(viewport_size.y / 720.0)
            .clamp(0.85, 1.45);
        apply_responsive_text_styles(ctx, viewport_scale);

        let is_running = self.download_running.load(Ordering::Acquire);
        let is_updating = self.updating_ytdlp.load(Ordering::Acquire);

        self.render_top_menu(ctx, is_running, is_updating);
        self.render_cancel_dialog(ctx);

        if viewport_size.x >= 760.0 {
            let side_icon_width = (viewport_size.x * 0.15).clamp(130.0, 260.0);
            egui::SidePanel::right("side_panel")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(
                        egui::Image::new(egui::include_image!("../assets/images/icon.ico"))
                            .max_width(side_icon_width),
                    );
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let avail = ui.available_size();
                    let metrics = LayoutMetrics::from_size(avail.x, avail.y);

                    self.render_status_banner(ui, is_running, is_updating);
                    ui.add_space(metrics.section_gap);
                    ui.separator();

                    ui.add(
                        egui::Image::new(egui::include_image!("../assets/images/YT.png"))
                            .max_size(metrics.logo_max_size),
                    );

                    ui.add_space(metrics.section_gap);

                    let submit_enter = self.render_controls(ui, metrics, is_updating);

                    ui.add_space(metrics.section_gap);
                    self.render_action_buttons(
                        ui,
                        ctx,
                        metrics,
                        is_running,
                        is_updating,
                        submit_enter,
                    );

                    ui.add_space((16.0 * metrics.scale).clamp(10.0, 24.0));
                    let progress_float =
                        (self.progress_download.load(Ordering::Acquire) as f32 / 1000.0)
                            .clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(progress_float)
                            .desired_width(ui.available_width())
                            .desired_height(metrics.progress_height)
                            .show_percentage(),
                    );

                    self.render_queue_panel(ui, progress_float);

                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                        credits(ui);
                        egui::warn_if_debug_build(ui);
                    });
                });
        });
    }
}

fn credits(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label("Made by Redinn");
    });
}

#[cfg(test)]
mod tests {
    use super::LayoutMetrics;

    #[test]
    fn layout_metrics_adapt_from_compact_to_large_windows() {
        let compact = LayoutMetrics::from_size(600.0, 500.0);
        let baseline = LayoutMetrics::from_size(990.0, 660.0);
        let large = LayoutMetrics::from_size(1620.0, 1020.0);

        assert!(compact.compact);
        assert!(!baseline.compact);
        assert!(!large.compact);

        assert!((baseline.scale - 1.0).abs() < 1e-4);
        assert!(large.scale > baseline.scale);

        assert!(large.logo_max_size.x > baseline.logo_max_size.x);
        assert!(large.logo_max_size.y > baseline.logo_max_size.y);
        assert!(large.logo_max_size.x <= 820.0);
        assert!(large.logo_max_size.y <= 180.0);
        assert!(large.url_height > baseline.url_height);
        assert!(large.path_entry_width > baseline.path_entry_width);
        assert!(large.primary_btn_size.x > baseline.primary_btn_size.x);
        assert!(large.primary_btn_size.y > baseline.primary_btn_size.y);
    }
}
