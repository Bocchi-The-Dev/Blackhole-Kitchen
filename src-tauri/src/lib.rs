mod kitchen;

use kitchen::{
    delete_project as remove_project, list_projects, resolve_bin_dir, Kitchen, Progress,
    ProjectSummary, RepackOptions, UnpackResult,
};
use std::path::PathBuf;
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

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
    blocking(move || {
        Ok(app
            .dialog()
            .file()
            .add_filter("Android images", &["img", "bin"])
            .set_title(title.unwrap_or_else(|| "Choose an image".to_string()))
            .blocking_pick_file()
            .and_then(|path| path.into_path().ok())
            .map(|path| path.to_string_lossy().into_owned()))
    })
    .await
    .unwrap_or(None)
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, title: Option<String>) -> Option<String> {
    blocking(move || {
        Ok(app
            .dialog()
            .file()
            .set_title(title.unwrap_or_else(|| "Choose a folder".to_string()))
            .blocking_pick_folder()
            .and_then(|path| path.into_path().ok())
            .map(|path| path.to_string_lossy().into_owned()))
    })
    .await
    .unwrap_or(None)
}

#[tauri::command]
async fn unpack_image(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    image: String,
    out_dir: String,
) -> Result<UnpackResult, String> {
    let kitchen = state.kitchen.clone();
    let image = PathBuf::from(image.trim());
    let out_dir = PathBuf::from(out_dir.trim());
    blocking(move || {
        let emit = |p: Progress| {
            let _ = app.emit("kitchen-progress", &p);
        };
        let cb: &(dyn Fn(Progress) + Send + Sync) = &emit;
        kitchen.unpack_with_progress(&image, &out_dir, Some(cb))
    })
    .await
}

#[tauri::command]
async fn repack_image(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    project_dir: String,
    output: String,
    options: Option<RepackOptions>,
) -> Result<String, String> {
    let kitchen = state.kitchen.clone();
    let project_dir = PathBuf::from(project_dir.trim());
    let output = PathBuf::from(output.trim());
    let options = options.unwrap_or_default();
    blocking(move || {
        let emit = |p: Progress| {
            let _ = app.emit("kitchen-progress", &p);
        };
        let cb: &(dyn Fn(Progress) + Send + Sync) = &emit;
        kitchen.repack_with_progress(&project_dir, &output, &options, Some(cb))
    })
    .await
}

#[tauri::command]
async fn scan_projects(out_dir: String) -> Vec<ProjectSummary> {
    let out_dir = PathBuf::from(out_dir.trim());
    blocking(move || Ok(list_projects(&out_dir)))
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn get_project_size(project_dir: String) -> u64 {
    let project_dir = PathBuf::from(project_dir.trim());
    blocking(move || Ok(kitchen::project_size(&project_dir)))
        .await
        .unwrap_or(0)
}

#[tauri::command]
async fn create_project(
    state: tauri::State<'_, AppState>,
    out_dir: String,
    name: String,
) -> Result<ProjectSummary, String> {
    let kitchen = state.kitchen.clone();
    let out_dir = PathBuf::from(out_dir.trim());
    blocking(move || kitchen.create_project(&out_dir, &name)).await
}

#[tauri::command]
async fn delete_project(project_dir: String) -> Result<(), String> {
    let project_dir = PathBuf::from(project_dir.trim());
    blocking(move || remove_project(&project_dir)).await
}

#[tauri::command]
async fn rename_project(
    state: tauri::State<'_, AppState>,
    project_dir: String,
    new_name: String,
) -> Result<(), String> {
    let kitchen = state.kitchen.clone();
    let project_dir = PathBuf::from(project_dir.trim());
    blocking(move || kitchen.rename_project(&project_dir, &new_name)).await
}

#[tauri::command]
async fn add_image(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    project_dir: String,
    image: String,
) -> Result<UnpackResult, String> {
    let kitchen = state.kitchen.clone();
    let project_dir = PathBuf::from(project_dir.trim());
    let image = PathBuf::from(image.trim());
    blocking(move || {
        let emit = |p: Progress| {
            let _ = app.emit("kitchen-progress", &p);
        };
        let cb: &(dyn Fn(Progress) + Send + Sync) = &emit;
        kitchen.add_image_with_progress(&project_dir, &image, Some(cb))
    })
    .await
}

#[tauri::command]
async fn remove_image(
    state: tauri::State<'_, AppState>,
    project_dir: String,
    image_dir: String,
) -> Result<(), String> {
    let kitchen = state.kitchen.clone();
    let project_dir = PathBuf::from(project_dir.trim());
    let image_dir = PathBuf::from(image_dir.trim());
    blocking(move || kitchen.remove_image(&project_dir, &image_dir)).await
}

#[tauri::command]
async fn open_folder(path: String) -> Result<(), String> {
    let path = PathBuf::from(path.trim());
    blocking(move || {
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
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Cannot open folder: {e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    })
    .await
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
            get_project_size,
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
