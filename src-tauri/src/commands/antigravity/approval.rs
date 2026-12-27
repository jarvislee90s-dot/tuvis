//! 路径仅来自桌面系统选择器，不接受前端指定路径。
use crate::services::antigravity_control::approval_setup as setup;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::Semaphore;

static PROBE: Semaphore = Semaphore::const_new(1);
static WRITE: Semaphore = Semaphore::const_new(1);

#[tauri::command]
pub(crate) async fn read_antigravity_approval() -> Result<setup::State, String> {
    super::run_read_probe(&PROBE, async {
        tauri::async_runtime::spawn_blocking(setup::read)
            .await
            .map_err(|_| "unavailable")?
            .map_err(str::to_owned)
    })
    .await
}

#[tauri::command]
pub(crate) async fn change_antigravity_approval(
    app: tauri::AppHandle,
    action: String,
    device_id: Option<String>,
    revision: Option<String>,
) -> Result<Option<setup::State>, String> {
    let _permit = WRITE.try_acquire().map_err(|_| "probe_busy")?;
    let result = match (action.as_str(), device_id, revision) {
        ("enable", Some(device), None) if !device.trim().is_empty() => {
            let choice = tauri::async_runtime::spawn_blocking(move || {
                app.dialog()
                    .file()
                    .add_filter("Text", &["txt", "md"])
                    .blocking_pick_file()
            })
            .await
            .map_err(|_| "unavailable")?;
            let Some(choice) = choice else {
                return Ok(None);
            };
            setup::enable(device, choice.into_path().map_err(|_| "approval_file")?).await
        }
        ("confirm", None, Some(revision)) => setup::confirm(revision).await,
        ("clear", None, Some(revision)) => {
            tauri::async_runtime::spawn_blocking(move || setup::clear(&revision))
                .await
                .map_err(|_| "unavailable")?
        }
        _ => Err("invalid"),
    };
    result.map(Some).map_err(str::to_owned)
}
