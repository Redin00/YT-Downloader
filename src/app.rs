use core::f32;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::thread;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::path::PathBuf;
use gettext::Catalog;

use crate::ytdl;


/// We derive Deserialize/Serialize so we can persist app state on shutdown.

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(default)] // if we add new fields, give them default values when deserializing old state

// Main struct of the app [Contains useful fields for the correct function]
pub struct MyApp {
    
    #[serde(skip)]
    url_text: String,    // Url for the download

    #[serde(skip)]
    output_format: String,   // output format field

    #[serde(skip)]
    output_quality: String,

    #[serde(skip)]
    progress_download: Arc<AtomicU64>,

    #[serde(skip)]
    download_running : Arc<AtomicBool>,     // Variable used acrossing threads

    #[serde(skip)]
    cancel_download: Arc<AtomicBool>,

    #[serde(skip)]
    installing_binaries: Arc<AtomicBool>,

    #[serde(skip)]
    result_flag: Arc<AtomicU64>, // This flag is used to display failure or successful text for a download, we have 3 statuses, so a boolean isn't enough.

    #[serde(skip)]
    display_messagebox: bool,   // Used for displaying messagebox in order to cancel the download

    #[serde(skip)]
    is_playlist: Arc<AtomicBool>,

    #[serde(skip)]
    downloaded_video_name: Arc<RwLock<String>>,

    // Only these two variables are kept in the app's storage.
    language: String,

    output_path: PathBuf,

    output_path_text: String,

    #[serde(skip)] // For opting out serialization/deserialization of a field, and skipping saving of a field.
    value: f32,
    
}


impl Default for MyApp {
    fn default() -> Self {
        Self {
            // Default values of the struct.
            url_text: "".to_string(),
            output_format: "mp4".to_owned(),
            output_quality: "Best".to_owned(),
            progress_download: Arc::new(AtomicU64::new(0)),
            download_running: Arc::new(AtomicBool::new(false)),
            cancel_download: Arc::new(AtomicBool::new(false)),
            installing_binaries: Arc::new(AtomicBool::new(false)),
            result_flag: Arc::new(AtomicU64::new(0)),   // 0 = No download result, 1 = Download successed, 2 = Download failure, 3 = Download cancelled
            display_messagebox: false,
            is_playlist: Arc::new(AtomicBool::new(false)),
            downloaded_video_name: Arc::new(RwLock::new(String::from(""))),
            language: "en".to_owned(),
            output_path: PathBuf::new(),
            output_path_text: "".to_owned(),
            value: 2.7,
        }
    }
}


impl MyApp {


    /// Called once before the first frame.
    pub fn new(cc: &eframe::CreationContext<'_>) -> MyApp {
        // This is also where you can customize the look and feel of egui using
        // `cc.egui_ctx.set_visuals` and `cc.egui_ctx.set_fonts`.

        // Load previous app state (if any).
        // Note that you must enable the `persistence` feature for this to work.
        
        if let Some(storage) = cc.storage {
            eframe::get_value(storage, eframe::APP_KEY).unwrap_or_default()
        } else {
            Default::default()
        }
        
    }
}

impl eframe::App for MyApp {
    /// Called by the framework to save state before shutdown.
     
    
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, self);
    }



    /// Called each time the UI needs repainting, which may be many times per second.
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Put your widgets into a `SidePanel`, `TopBottomPanel`, `CentralPanel`, `Window` or `Area`.
        // For inspiration and more examples, go to https://emilk.github.io/egui




        let mut handles: Vec<thread::JoinHandle<()>> = Vec::new();

        
        let font_data1: std::sync::Arc<egui::FontData> = std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Arial-lgt.ttf")));
        let font_data2: std::sync::Arc<egui::FontData> = std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/Road_Rage.otf")));

        // Create font definitions
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("first_font".to_owned(), font_data1);
        fonts.font_data.insert("second_font".to_owned(), font_data2);

        // Assign fonts to font families
        fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "first_font".to_owned());
        fonts.families.get_mut(&egui::FontFamily::Monospace).unwrap().insert(0, "second_font".to_owned());

        // Set the font definitions in the context
        ctx.set_fonts(fonts);

        let mut catalog: Catalog;
        
        match self.language.as_str() {
            "it" => catalog = Catalog::parse(&include_bytes!("../assets/locales/it_IT.mo")[..]).unwrap(),
            "en" => catalog = Catalog::parse(&include_bytes!("../assets/locales/en_US.mo")[..]).unwrap(),
            _ => catalog = Catalog::parse(&include_bytes!("../assets/locales/en_US.mo")[..]).unwrap(),
        }
        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            // The top panel is often a good place for a menu bar:

            egui::MenuBar::new().ui(ui, |ui| {
                // NOTE: no File->Quit on web pages!
                let is_web = cfg!(target_arch = "wasm32");
                if !is_web {
                    ui.menu_button(catalog.gettext("language_button").to_owned(), |ui| {

                        let mut it_lang = false;

                        let mut en_lang = false;

                        match self.language.as_str() {
                            "it" => it_lang = true,
                            "en" => en_lang = true,
                            _ => en_lang = true,
                        }

                        

                        if ui.add(egui::RadioButton::new(it_lang, "Italiano")).clicked(){
                            self.language = "it".to_string();
                            catalog = Catalog::parse(&include_bytes!("../assets/locales/it_IT.mo")[..]).unwrap();
                            self.url_text = "".to_string();
                        }
                        if ui.add(egui::RadioButton::new(en_lang, "English")).clicked(){
                            self.language = "en".to_string();
                            catalog = Catalog::parse(&include_bytes!("../assets/locales/en_US.mo")[..]).unwrap();
                            self.url_text = "".to_string();
                        }
                        if ui.button(catalog.gettext("quit_button")).clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    ui.add_space(16.0);
                }

                egui::widgets::global_theme_preference_buttons(ui);
            });

        });


        if self.display_messagebox{
            egui::Window::new(catalog.gettext("messagebox_title")).collapsible(false).resizable(false).show(ctx, |ui|{
                ui.label(catalog.gettext("cancelling_download_text"));

                ui.horizontal(|ui| {

                    if ui.button(catalog.gettext("yes_messagebox")).clicked() {
                        self.display_messagebox = false;
                        self.cancel_download.store(true, Ordering::SeqCst);
                    }
                    else if ui.button(catalog.gettext("no_messagebox")).clicked() {
                        self.display_messagebox = false;
                    }
                    
                });


            });
        }


        // Show a side panel
        egui::SidePanel::right("side_panel").show(ctx, |ui| {
            
            ui.add(egui::Image::new(egui::include_image!("../assets/images/icon.ico")));
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            // The central panel the region left after adding TopPanel's and SidePanel's

            //ui.heading("Welcome to the YT Downloader! You can download video from Youtube or other social medias (Reels work too)");

            if self.result_flag.load(Ordering::Acquire) == 0 {
                if self.installing_binaries.load(Ordering::Acquire){
                    ui.heading(catalog.gettext("binaries_downloading"));
                }
                else if self.download_running.load(Ordering::Acquire){
                    ui.heading(catalog.gettext("download_ongoing"));

                    ui.label(catalog.gettext("title_video").to_owned() + &String::from(": ") + &self.downloaded_video_name.read().unwrap().to_string());
                }
                else if self.progress_download.load(Ordering::Acquire) > 0{
                    self.progress_download.store(0, Ordering::SeqCst);
                }
            }
            else{
                match self.result_flag.load(Ordering::Acquire) {
                    1 => ui.heading(catalog.gettext("download_succeded")),
                    2 => ui.heading(catalog.gettext("download_failed")),
                    3 => ui.heading(catalog.gettext("download_cancelled")),
                    _ => ui.heading(""),

                };
            }

            ui.add_space(25.0);

            ui.separator();

            ui.add(
                egui::Image::new(egui::include_image!("../assets/images/YT.png"))
                    .max_width(700.0)
            );

            ui.add_space(25.0);

            // URL entry
            ui.horizontal(|ui| {

                ui.add(egui::TextEdit::singleline(&mut self.url_text).desired_width(f32::INFINITY).min_size(egui::vec2(750.0, 100.0)).vertical_align(egui::Align::Center).font(egui::TextStyle::Heading).text_color(egui::Color32::from_rgb(87, 85, 65)).hint_text(catalog.gettext("url_entry")));
                
            });


            // Choosing of output format and output path
            ui.horizontal(|ui| {

                egui::ComboBox::from_label(catalog.gettext("choose_format")).selected_text(format!("{:?}", self.output_format)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.output_format, "mp4".to_string(), "mp4");
                    ui.selectable_value(&mut self.output_format, "mp3".to_string(), "mp3");
                    ui.selectable_value(&mut self.output_format, "webm".to_string(), "webm");
                    ui.selectable_value(&mut self.output_format, "wav".to_string(), "wav");
                    ui.selectable_value(&mut self.output_format, "m4a".to_string(), "m4a");
                    ui.selectable_value(&mut self.output_format, "mov".to_string(), "mov");
                    ui.selectable_value(&mut self.output_format, "mkv".to_string(), "mkv");
                    ui.selectable_value(&mut self.output_format, "opus".to_string(), "opus");
                    ui.selectable_value(&mut self.output_format, "ogg".to_string(), "ogg");
                });
                
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(15.0);
                    if ui.add(
                        egui::Button::new(
                            egui::RichText::new(catalog.gettext("choose_path"))
                                .family(egui::FontFamily::Monospace)
                                .strong()
                                .size(10.)
                                .color(egui::Color32::BLACK),
                        )
                        .corner_radius(1.)
                        .min_size(egui::Vec2 { x: 125., y: 35. })
                        .fill(egui::Color32::GRAY),
                    )
                    .clicked()
                    {

                        if let Some(path) = rfd::FileDialog::new().pick_folder() {
                            self.output_path = path;
                            self.output_path_text = self.output_path.display().to_string();
                            
                        
                        }
                    }
            
                    ui.add_space(10.0);
                    let path_entry = ui.add(egui::TextEdit::singleline(&mut self.output_path_text).desired_width(120.0).min_size(egui::vec2(120.0, 30.0)).vertical_align(egui::Align::Center).font(egui::TextStyle::Heading).text_color(egui::Color32::from_rgb(237, 237, 228)).background_color(egui::Color32::from_rgb(71, 71, 70)).horizontal_align(egui::Align::LEFT).hint_text("/output/"));
                    
                    if path_entry.changed() {
                        self.output_path = PathBuf::from(&self.output_path_text);
                    }
                });
            

            });        
            
            ui.with_layout(egui::Layout::left_to_right(egui::Align::LEFT), |ui| {
                egui::ComboBox::from_label(catalog.gettext("choose_quality")).width(20.0).selected_text(format!("{:?}", self.output_quality)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.output_quality, "Best".to_string(), catalog.gettext("best_quality"));
                    ui.selectable_value(&mut self.output_quality, "High".to_string(), catalog.gettext("high_quality"));
                    ui.selectable_value(&mut self.output_quality, "Medium".to_string(), catalog.gettext("medium_quality"));
                    ui.selectable_value(&mut self.output_quality, "Low".to_string(), catalog.gettext("low_quality"));
                });


            });

            ui.add_space(10.0);

            ui.horizontal(|ui| {

                if ui.add_sized(egui::vec2(50.0, 50.0), egui::Checkbox::new(&mut self.is_playlist.load(Ordering::Acquire), catalog.gettext("is_playlist"))).clicked() {
                
                    if self.is_playlist.load(Ordering::Acquire) { self.is_playlist.store(false, Ordering::SeqCst) }
                    else { self.is_playlist.store(true, Ordering::SeqCst) }
                }
                
            });
    

            ui.add_space(20.0);


            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                
                if ui.add(
                        egui::Button::new(
                            egui::RichText::new(catalog.gettext("download_button"))
                                .family(egui::FontFamily::Monospace)
                                .strong()
                                .size(20.)
                                .color(egui::Color32::BLACK),
                        )
                        .corner_radius(5.)
                        .min_size(egui::Vec2 { x: 150., y: 70. })
                        .fill(egui::Color32::CYAN),
                    )
                    .clicked()
                {
                    if !self.download_running.load(Ordering::Relaxed){


                        // Spawn the download task

                        let url_clone = self.url_text.clone();  // Cloning variables
                        let output_format_clone = self.output_format.clone(); 
                        let progress_download_clone = Arc::clone(&self.progress_download);

                        self.download_running.store(true, Ordering::Relaxed);
                        self.cancel_download.store(false, Ordering::SeqCst);

                        let running_clone = Arc::clone(&self.download_running);
                        let cancel_download_clone = Arc::clone(&self.cancel_download);
                        let installing_binaries_clone = Arc::clone(&self.installing_binaries);
                        let output_quality_clone = self.output_quality.clone();

                        let output_path_clone = self.output_path.clone();
                        let result_clone = Arc::clone(&self.result_flag);

                        let is_playlist_clone = Arc::clone(&self.is_playlist);
                        let downloaded_video_name_clone = Arc::clone(&self.downloaded_video_name);
                        handles.push(thread::spawn(move || {            
                            
                            running_clone.store(true, Ordering::SeqCst);
                            let error = ytdl::main(&url_clone, &output_format_clone, &output_quality_clone, &installing_binaries_clone, progress_download_clone, &cancel_download_clone, &output_path_clone, &is_playlist_clone, &downloaded_video_name_clone);
                            println!("Error: {:?}", error);    

                            if cancel_download_clone.load(Ordering::Acquire) == false{
                                match error {
                                    Ok(_) => result_clone.store(1, Ordering::SeqCst),
                                    Err(_) =>  result_clone.store(2, Ordering::SeqCst),
                                }
                            }
                            else{
                                result_clone.store(3, Ordering::SeqCst);
                            }

                            

                            installing_binaries_clone.store(false, Ordering::SeqCst);
                            running_clone.store(false, Ordering::SeqCst);
                            *downloaded_video_name_clone.write().unwrap() = String::from("");
                            
                            std::thread::sleep(std::time::Duration::from_secs(5));   // Waiting some seconds to avoid spamming

                            result_clone.store(0, Ordering::SeqCst);
                            
                        }));

                    }
                    else{
                        // MessageBox control to decide wether cancelling the download or not

                        self.display_messagebox = true;

                    }
                }
            });

            ui.add_space(25.0);

            let  mut progress_float = self.progress_download.load(Ordering::Acquire) as f32;
            progress_float = progress_float / 100.0;    // Converting percentage into 0.0 - 1.0 Notation for progress bar
            //println!("progress in UI {}", progress_float);
            ui.add(egui::ProgressBar::new(progress_float).show_percentage());

            

            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                credits(ui);
                egui::warn_if_debug_build(ui);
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