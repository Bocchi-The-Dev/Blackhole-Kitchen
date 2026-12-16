mod kitchen;

use kitchen::{
    delete_project as remove_project, list_projects, resolve_bin_dir, Kitchen, ProjectSummary,
    RepackOptions, UnpackResult,
};
use std::path::PathBuf;
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;

struct AppState {
    kitchen: Kitchen,
    default_out: PathBuf,
    default_image_dir: PathBuf,
}

#[derive(serde::Serialize)]
struct Defaults {
    bin_dir: String,
    default_out: String,
    default_image_dir: String,
}

#[tauri::command]
fn get_defaults(state: tauri::State<AppState>) -> Defaults {
    Defaults {
        bin_dir: state.kitchen.bin_dir().to_string_lossy().into_owned(),
        default_out: state.default_out.to_string_lossy().into_owned(),
        default_image_dir: state.default_image_dir.to_string_lossy().into_owned(),
    }
}

#[tauri::command]
async fn pick_image(app: tauri::AppHandle, title: Option<String>) -> Option<String> {
    app.dialog()
        .file()
        .add_filter("Android images", &["img", "bin"])
        .set_title(title.unwrap_or_else(|| "Choose an image".to_string()))
        .blocking_pick_file()
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, title: Option<String>) -> Option<String> {
    app.dialog()
        .file()
        .set_title(title.unwrap_or_else(|| "Choose a folder".to_string()))
        .blocking_pick_folder()
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
}

#[tauri::command]
fn unpack_image(
    state: tauri::State<AppState>,
    image: String,
    out_dir: String,
) -> Result<UnpackResult, String> {
    state.kitchen.unpack(
        PathBuf::from(image.trim()).as_path(),
        PathBuf::from(out_dir.trim()).as_path(),
    )
}

#[tauri::command]
fn repack_image(
    state: tauri::State<AppState>,
    project_dir: String,
    output: String,
    options: Option<RepackOptions>,
) -> Result<String, String> {
    state.kitchen.repack(
        PathBuf::from(project_dir.trim()).as_path(),
        PathBuf::from(output.trim()).as_path(),
        &options.unwrap_or_default(),
    )
}

#[tauri::command]
fn scan_projects(out_dir: String) -> Vec<ProjectSummary> {
    list_projects(PathBuf::from(out_dir.trim()).as_path())
}

#[tauri::command]
fn create_project(
    state: tauri::State<AppState>,
    out_dir: String,
    name: String,
) -> Result<ProjectSummary, String> {
    state
        .kitchen
        .create_project(PathBuf::from(out_dir.trim()).as_path(), &name)
}

#[tauri::command]
fn delete_project(project_dir: String) -> Result<(), String> {
    remove_project(PathBuf::from(project_dir.trim()).as_path())
}

#[tauri::command]
fn rename_project(
    state: tauri::State<AppState>,
    project_dir: String,
    new_name: String,
) -> Result<(), String> {
    state
        .kitchen
        .rename_project(PathBuf::from(project_dir.trim()).as_path(), &new_name)
}

#[tauri::command]
fn add_image(
    state: tauri::State<AppState>,
    project_dir: String,
    image: String,
) -> Result<UnpackResult, String> {
    state.kitchen.add_image(
        PathBuf::from(project_dir.trim()).as_path(),
        PathBuf::from(image.trim()).as_path(),
    )
}

#[tauri::command]
fn remove_image(
    state: tauri::State<AppState>,
    project_dir: String,
    image_dir: String,
) -> Result<(), String> {
    state.kitchen.remove_image(
        PathBuf::from(project_dir.trim()).as_path(),
        PathBuf::from(image_dir.trim()).as_path(),
    )
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let path = PathBuf::from(path.trim());
    if !path.is_dir() {
        return Err(format!("Not a folder: {}", path.display()));
    }
    #[cfg(target_os = "windows")]
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(&path);
    cmd.spawn()
        .map_err(|e| format!("Cannot open folder: {e}"))?;
    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let resource_dir = app.path().resource_dir().ok();
            let bin_dir = resolve_bin_dir(resource_dir.as_deref());
            let doc_dir = app
                .path()
                .document_dir()
                .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
            let default_out = doc_dir.join("Blackhole-Kitchen").join("work");
            app.manage(AppState {
                kitchen: Kitchen::new(bin_dir),
                default_out,
                default_image_dir: doc_dir,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_defaults,
            pick_image,
            pick_folder,
            unpack_image,
            repack_image,
            scan_projects,
            create_project,
            delete_project,
            rename_project,
            add_image,
            remove_image,
            open_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running Blackhole Kitchen");
}
