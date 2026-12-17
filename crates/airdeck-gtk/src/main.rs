mod external_tv;
mod stage_gl;
mod style;
mod ui;

use airdeck_core::{
    AirDeckCore, CoreCommand, MpvOutputMode, OperatingMode, ScheduleStore,
};
use clap::Parser;
use gtk4::gio;
use gtk4::prelude::*;
use gtk4::Application;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{error, info};

#[derive(Debug, Parser)]
#[command(
    name = "airdeck",
    version,
    about = "Lightweight native Linux GTK4 + libmpv desktop media player and custom TV channel broadcast deck"
)]
struct CliArgs {
    /// Custom configuration directory (defaults to XDG ~/.config/airdeck)
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Starting mode: `channel` (TV Rundown Mode) or `standard` (Media Player Mode)
    #[arg(long, value_parser = ["channel", "standard"])]
    mode: Option<String>,

    /// Index a local media folder on launch
    #[arg(long)]
    folder: Option<PathBuf>,

    /// Local file paths or network stream URLs to open immediately
    inputs: Vec<String>,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "airdeck=info,airdeck_core=info".into()),
        )
        .init();

    let args = CliArgs::parse();
    let store = match args.config_dir {
        Some(dir) => ScheduleStore::with_dir(dir),
        None => ScheduleStore::default_store(),
    };

    let app = Application::builder()
        .application_id("org.airdeck.Player")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let initial_mode = args.mode.clone();
    let initial_folder = args.folder.clone();
    let initial_inputs = args.inputs.clone();

    app.connect_activate(move |app| {
        let core = match AirDeckCore::start_with_mpv(MpvOutputMode::EmbeddedOpenGl, store.clone()) {
            Ok(c) => c,
            Err(err) => {
                error!(error = %err, "failed to initialize libmpv core engine");
                std::process::exit(1);
            }
        };

        if let Some(ref m) = initial_mode {
            let mode = if m == "standard" {
                OperatingMode::Standard
            } else {
                OperatingMode::Channel
            };
            let _ = core.dispatch(CoreCommand::SetMode(mode));
        }

        if let Some(ref folder) = initial_folder {
            let _ = core.dispatch(CoreCommand::AddIndexedFolder(folder.clone()));
        }

        for (i, input) in initial_inputs.iter().enumerate() {
            let play_now = i == 0;
            if input.contains("://") {
                let _ = core.dispatch(CoreCommand::OpenStreamUrl {
                    url: input.clone(),
                    title: None,
                    play_immediately: play_now,
                });
            } else {
                let _ = core.dispatch(CoreCommand::OpenLocalFile {
                    path: PathBuf::from(input),
                    play_immediately: play_now,
                });
            }
        }

        info!("Launching AirDeck GTK4 broadcast player");
        ui::build_ui(app, Arc::clone(&core));
    });

    // Pass empty argv to GTK since clap already parsed CLI arguments
    let empty_args: Vec<String> = Vec::new();
    app.run_with_args(&empty_args);
}
