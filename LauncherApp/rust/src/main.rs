#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod ui;

use anyhow::{Context, ensure};
use clap::Parser;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const ICON_SIZE: u32 = 256;

#[derive(Debug, Parser)]
#[command(about = "GrandV back-end launcher; game assets remain external")]
struct Args {
    #[arg(long, value_name = "DIR")]
    folder: Option<PathBuf>,

    /// Run the host without a GUI; read its existing launcher-settings.json.
    #[arg(long, conflicts_with_all = ["ui_smoke", "ui_screenshot"])]
    headless: bool,

    #[arg(long, value_name = "PORT")]
    port: Option<u16>,

    /// Do not open the host URL in a browser.
    #[arg(long)]
    no_open: bool,

    /// Open and automatically close a native GUI to check display initialization.
    #[arg(long)]
    ui_smoke: bool,

    /// Save a native UI screenshot to this path, replacing any existing file.
    #[arg(long, value_name = "FILE")]
    ui_screenshot: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    // Attach before Clap parses arguments so headless-mode errors and --help
    // output are visible when launched from a Windows terminal.
    #[cfg(windows)]
    attach_parent_console_for_cli();

    let Args {
        folder: requested_folder,
        headless,
        port,
        no_open,
        ui_smoke,
        ui_screenshot,
    } = Args::parse();

    install_rustls_provider();

    let folder = match requested_folder {
        Some(folder) => folder,
        None => default_folder()?,
    };

    if headless {
        run_headless(folder, port, no_open)
    } else {
        run_gui(folder, port, no_open, ui_smoke, ui_screenshot)
    }
}

fn install_rustls_provider() {
    // A provider may already have been installed by another part of the
    // process. Preserve it rather than treating that as a startup failure.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(windows)]
fn attach_parent_console_for_cli() {
    if std::env::args_os().nth(1).is_none() {
        return;
    }

    use windows_sys::Win32::System::Console::{
        AttachConsole, ATTACH_PARENT_PROCESS,
    };

    // SAFETY: ATTACH_PARENT_PROCESS is the documented sentinel value, and
    // AttachConsole does not take any pointers.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn default_folder() -> anyhow::Result<PathBuf> {
    let executable =
        std::env::current_exe().context("Could not determine the executable path")?;

    Ok(default_folder_from_executable(&executable))
}

fn default_folder_from_executable(executable: &Path) -> PathBuf {
    if let Some(bundle) = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
    {
        // For a macOS .app bundle, use the directory containing the bundle.
        return bundle.parent().unwrap_or(bundle).to_path_buf();
    }

    executable
        .parent()
        .unwrap_or(executable)
        .to_path_buf()
}

fn run_headless(
    folder: PathBuf,
    port_override: Option<u16>,
    no_open: bool,
) -> anyhow::Result<()> {
    let runtime =
        tokio::runtime::Runtime::new().context("Could not create the Tokio runtime")?;

    runtime.block_on(async move {
        let folder = gta_browser_launcher::config::resolve_folder(&folder)
            .with_context(|| format!("Could not resolve folder '{}'", folder.display()))?;

        let mut settings = gta_browser_launcher::config::Settings::load(&folder)
            .with_context(|| {
                format!(
                    "Could not load launcher settings from '{}'",
                    folder.display()
                )
            })?;

        if let Some(port) = port_override {
            settings.port = port;
        }

        let code = gta_browser_launcher::config::load_code(&folder)
            .with_context(|| format!("Could not load code from '{}'", folder.display()))?;

        let host = gta_browser_launcher::server::start(&folder, settings, &code)
            .await
            .with_context(|| format!("Could not start the host for '{}'", folder.display()))?;

        // Own the URL so it does not borrow the host while shutdown is awaited.
        let url = host.url().to_string();
        println!("Running: {url}");

        if !no_open {
            if let Err(error) = webbrowser::open(&url) {
                eprintln!("Could not open {url} automatically: {error}");
            }
        }

        // Always stop the host, even if signal registration or waiting fails.
        let shutdown_result = shutdown_signal().await;
        host.stop().await;
        shutdown_result.context("Failed while waiting for a shutdown signal")?;

        Ok(())
    })
}

fn run_gui(
    folder: PathBuf,
    port: Option<u16>,
    no_open: bool,
    ui_smoke: bool,
    screenshot: Option<PathBuf>,
) -> anyhow::Result<()> {
    let screenshot_to_verify = screenshot.clone();
    let options = native_options()?;

    if let Some(path) = screenshot.as_deref() {
        prepare_screenshot_target(path)?;
    }

    eframe::run_native(
        gta_browser_launcher::APP_NAME,
        options,
        Box::new(move |cc| {
            configure_ui_style(&cc.egui_ctx);

            Ok(Box::new(ui::Launcher::new(
                folder,
                port,
                ui_smoke,
                no_open,
                screenshot,
            )))
        }),
    )
    .map_err(|error| anyhow::anyhow!("Could not run the native UI: {error}"))?;

    if let Some(path) = screenshot_to_verify.as_deref() {
        verify_screenshot(path)?;
    }

    Ok(())
}

fn native_options() -> anyhow::Result<eframe::NativeOptions> {
    let icon = load_app_icon()?;

    Ok(eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(gta_browser_launcher::APP_NAME)
            .with_app_id("com.grandv.backendlauncher")
            .with_icon(Some(Arc::new(icon)))
            .with_inner_size([800.0, 740.0])
            .with_min_inner_size([640.0, 500.0]),
        ..Default::default()
    })
}

fn load_app_icon() -> anyhow::Result<eframe::egui::IconData> {
    let icon = image::load_from_memory(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/app-icon.png"
    )))
    .context("Could not decode the embedded application icon")?
    .into_rgba8();

    let icon = image::imageops::resize(
        &icon,
        ICON_SIZE,
        ICON_SIZE,
        image::imageops::FilterType::Lanczos3,
    );

    Ok(eframe::egui::IconData {
        rgba: icon.into_raw(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    })
}

fn configure_ui_style(ctx: &eframe::egui::Context) {
    use eframe::egui::{Color32, FontId, Stroke, TextStyle};

    let mut style = (*ctx.style()).clone();

    style.text_styles.insert(
        TextStyle::Heading,
        FontId::proportional(24.0),
    );

    for text_style in [TextStyle::Body, TextStyle::Button] {
        style
            .text_styles
            .insert(text_style, FontId::proportional(16.0));
    }

    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(13.0));

    style.spacing.item_spacing = eframe::egui::vec2(8.0, 10.0);
    style.spacing.button_padding = eframe::egui::vec2(12.0, 8.0);
    style.visuals.override_text_color = Some(Color32::from_gray(230));

    let rgb = Color32::from_rgb;

    style.visuals.panel_fill = rgb(15, 23, 34);
    style.visuals.window_fill = rgb(22, 32, 46);
    style.visuals.extreme_bg_color = rgb(10, 17, 27);
    style.visuals.faint_bg_color = rgb(27, 40, 55);
    style.visuals.hyperlink_color = rgb(125, 204, 255);

    style.visuals.selection.bg_fill = rgb(27, 105, 129);
    style.visuals.selection.stroke = Stroke::new(1.0, rgb(171, 237, 246));

    style.visuals.widgets.inactive.bg_fill = rgb(36, 53, 73);
    style.visuals.widgets.inactive.weak_bg_fill = rgb(36, 53, 73);
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, rgb(66, 88, 112));

    style.visuals.widgets.hovered.bg_fill = rgb(47, 78, 101);
    style.visuals.widgets.hovered.weak_bg_fill = rgb(47, 78, 101);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, rgb(110, 199, 222));

    style.visuals.widgets.active.bg_fill = rgb(27, 105, 129);
    style.visuals.widgets.active.weak_bg_fill = rgb(27, 105, 129);
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0, rgb(149, 226, 237));

    ctx.set_style(style);
}

fn prepare_screenshot_target(path: &Path) -> anyhow::Result<()> {
    ensure!(
        !path.as_os_str().is_empty(),
        "Screenshot output path cannot be empty"
    );

    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create '{}'", parent.display()))?;
    }

    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            anyhow::bail!("Screenshot output path is a directory: '{}'", path.display());
        }
        Ok(_) => {
            std::fs::remove_file(path)
                .with_context(|| format!("Could not replace '{}'", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Could not inspect '{}'", path.display()));
        }
    }

    Ok(())
}

fn verify_screenshot(path: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("Native screenshot was not saved to '{}'", path.display()))?;

    ensure!(
        metadata.is_file(),
        "Native screenshot is not a file: '{}'",
        path.display()
    );
    ensure!(
        metadata.len() > 0,
        "Native screenshot is empty: '{}'",
        path.display()
    );

    Ok(())
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut ctrl_break = tokio::signal::windows::ctrl_break()?;

        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = ctrl_break.recv() => Ok(()),
        }
    }

    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::default_folder_from_executable;
    use std::path::PathBuf;

    #[test]
    fn app_bundle_defaults_to_the_directory_containing_the_bundle() {
        let executable = PathBuf::from("install")
            .join("GrandV.app")
            .join("Contents")
            .join("MacOS")
            .join("launcher");

        assert_eq!(
            default_folder_from_executable(&executable),
            PathBuf::from("install")
        );
    }

    #[test]
    fn regular_executable_defaults_to_its_parent_directory() {
        let executable = PathBuf::from("install").join("launcher.exe");

        assert_eq!(
            default_folder_from_executable(&executable),
            PathBuf::from("install")
        );
    }
}
