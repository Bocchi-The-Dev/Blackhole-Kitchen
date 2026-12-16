mod kitchen;

use kitchen::{list_projects, resolve_bin_dir, Kitchen, ProjectSummary, UnpackResult};
use std::path::PathBuf;
use tauri::Manager;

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
fn unpack_image(
    state: tauri::State<AppState>,
    image: String,
    out_dir: String,
) -> Result<UnpackResult, String> {
    state
        .kitchen
        .unpack(PathBuf::from(image.trim()).as_path(), PathBuf::from(out_dir.trim()).as_path())
}

#[tauri::command]
fn repack_image(
    state: tauri::State<AppState>,
    project_dir: String,
    output: String,
) -> Result<String, String> {
    state
        .kitchen
        .repack(PathBuf::from(project_dir.trim()).as_path(), PathBuf::from(output.trim()).as_path())
}

#[tauri::command]
fn scan_projects(out_dir: String) -> Vec<ProjectSummary> {
    list_projects(PathBuf::from(out_dir.trim()).as_path())
}

pub fn run() {
    tauri::Builder::default()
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
            unpack_image,
            repack_image,
            scan_projects
        ])
        .run(tauri::generate_context!())
        .expect("error while running Blackhole Kitchen");
}
