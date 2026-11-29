use crate::config::{
    new_id, sanitize_name, sanitize_plugin_sources, DshHome, DshInstance, DshVersion,
    LauncherSettings, NewInstanceInput, RemoteVersion, SettingsPatch,
};
use crate::{process, AppState};
use std::collections::BTreeMap;
use tauri::{AppHandle, Manager, State};

// ---------------------------------------------------------------------------
// DSH_HOME
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_homes(state: State<'_, AppState>) -> Result<Vec<DshHome>, String> {
    Ok(state.config.lock().unwrap().homes.clone())
}

#[tauri::command]
pub fn create_home(
    state: State<'_, AppState>,
    name: String,
    path: String,
) -> Result<DshHome, String> {
    create_home_record(&state, &name, &path)
}

/// Shared helper: validates + creates a DSH_HOME record. If a HOME with the
/// same (case-insensitively on Windows) path already exists, the existing
/// record is returned instead of creating a duplicate (prevents duplicate
/// same-name HOMEs when a dedicated HOME is requested repeatedly).
pub(crate) fn create_home_record(
    state: &State<'_, AppState>,
    name: &str,
    path: &str,
) -> Result<DshHome, String> {
    create_home_record_inner(state, name, path, None)
}

/// WSL variant of `create_home_record` (issue #49 G5): `path` is a Linux path
/// inside `distro`, so the directory is *not* created through the Windows
/// filesystem (that would make a literal `\home\u\...` directory on the
/// Windows drive). The caller creates it through the `\\wsl$\` share.
pub(crate) fn create_home_record_wsl(
    state: &State<'_, AppState>,
    name: &str,
    path: &str,
    distro: &str,
) -> Result<DshHome, String> {
    create_home_record_inner(state, name, path, Some(distro))
}

fn create_home_record_inner(
    state: &State<'_, AppState>,
    name: &str,
    path: &str,
    wsl: Option<&str>,
) -> Result<DshHome, String> {
    let name = name.trim();
    let path = path.trim();
    if name.is_empty() {
        return Err("名称不能为空".to_string());
    }
    if path.is_empty() {
        return Err("路径不能为空".to_string());
    }
    let path_buf = std::path::PathBuf::from(path);

    // Reuse an existing HOME with the same normalized path.
    {
        let cfg = state.config.lock().unwrap();
        if let Some(existing) = cfg
            .homes
            .iter()
            .find(|h| crate::config::paths_equal(&h.path, &path_buf) && h.wsl.as_deref() == wsl)
        {
            return Ok(existing.clone());
        }
    }

    // A Linux path must never be materialized on the Windows drive; WSL
    // callers create the directory inside the distro themselves.
    if wsl.is_none() {
        std::fs::create_dir_all(&path_buf).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let home = DshHome {
        id: new_id("h"),
        name: name.to_string(),
        path: path_buf,
        wsl: wsl.map(str::to_string),
        links: Default::default(),
    };
    let mut cfg = state.config.lock().unwrap();
    cfg.homes.push(home.clone());
    save_state(state, &cfg)?;
    Ok(home)
}

#[tauri::command]
pub fn default_dedicated_home_path(
    state: State<'_, AppState>,
    name: String,
) -> Result<String, String> {
    Ok(state
        .data_dir
        .join("homes")
        .join(sanitize_name(&name))
        .to_string_lossy()
        .to_string())
}

#[tauri::command]
pub fn remove_home(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let _packforge = crate::modpack::v6::guard_home_id(&state, &id)?;
    let mut cfg = state.config.lock().unwrap();
    if cfg.instances.iter().any(|i| i.home_id == id) {
        return Err("该 DSH_HOME 仍被实例引用，无法删除".to_string());
    }
    cfg.homes.retain(|h| h.id != id);
    save_state(&state, &cfg)
}

// ---------------------------------------------------------------------------
// DSH versions
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_versions(state: State<'_, AppState>) -> Result<Vec<DshVersion>, String> {
    Ok(state.config.lock().unwrap().versions.clone())
}

/// Queries the npm registry for available @deepseek-ai/dsh versions with
/// their publish dates, then merges in GitHub-only `dsh-v*` release tags
/// (alpha builds are tagged on GitHub but not published to npm) marked with
/// `source: "github"`.
#[tauri::command]
pub async fn fetch_available_versions() -> Result<Vec<RemoteVersion>, String> {
    let versions_json = run_npm_view("@deepseek-ai/dsh", "versions").await?;
    let versions: Vec<String> =
        serde_json::from_str(&versions_json).map_err(|e| format!("解析版本列表失败: {e}"))?;

    let time_json = run_npm_view("@deepseek-ai/dsh", "time").await?;
    // npm >= 9 returns `time` as `[{ "created": ..., "<version>": "<date>" }]`
    // (array wrapping one object); older npm returned the object directly.
    let time_map: BTreeMap<String, serde_json::Value> =
        match serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&time_json) {
            Ok(map) => map,
            Err(_) => {
                let arr: Vec<BTreeMap<String, serde_json::Value>> =
                    serde_json::from_str(&time_json)
                        .map_err(|e| format!("解析发布时间失败: {e}"))?;
                arr.into_iter().next().unwrap_or_default()
            }
        };

    let mut out = Vec::with_capacity(versions.len());
    for v in versions {
        let released_at = time_map
            .get(&v)
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        out.push(RemoteVersion {
            version: v,
            released_at,
            source: None,
        });
    }

    // GitHub-only tags (e.g. dsh-v0.1.2-alpha.1). A release listing failure
    // never aborts the npm listing.
    match fetch_github_tag_versions().await {
        Ok(git_versions) => {
            for gv in git_versions {
                if out.iter().any(|r| r.version == gv.version) {
                    continue;
                }
                out.push(gv);
            }
        }
        Err(e) => crate::log_warn!("获取 GitHub dsh-v* 标签失败，忽略: {e}"),
    }
    Ok(out)
}

/// Upstream repo whose `dsh-v<version>` tags carry releases.
pub(crate) const DSH_REPO: &str = "deepseek-ai/deepseek-harness";

/// Versions tagged on GitHub as `dsh-v*` releases (whether or not they were
/// later published to npm — dedup happens at the caller).
async fn fetch_github_tag_versions() -> Result<Vec<RemoteVersion>, String> {
    let url = crate::plugins::github_api_url(&format!("/repos/{DSH_REPO}/releases?per_page=100"));
    let doc = crate::plugins::fetch_json_pub(&url, 8 * 1024 * 1024).await?;
    let mut out = Vec::new();
    let Some(arr) = doc.as_array() else {
        return Ok(out);
    };
    for rel in arr {
        if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(tag) = rel.get("tag_name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(version) = tag.strip_prefix("dsh-v") else {
            continue;
        };
        if version.is_empty() {
            continue;
        }
        out.push(RemoteVersion {
            version: version.to_string(),
            released_at: rel
                .get("published_at")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            source: Some("github".to_string()),
        });
    }
    Ok(out)
}

async fn run_npm_view(pkg: &str, field: &str) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(process::npm());
    cmd.args(["view", pkg, field, "--json"]);
    let output = crate::process::hide_console(&mut cmd)
        .output()
        .await
        .map_err(|e| format!("npm 执行失败: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "npm view 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[tauri::command]
pub async fn remove_version(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let version_number = {
        let cfg = state.config.lock().unwrap();
        cfg.versions
            .iter()
            .find(|v| v.id == id)
            .map(|v| (v.version.clone(), v.wsl.clone()))
    };
    // 删除记录和目录期间，下载及补全任务不能同时使用此版本目录。
    let _install = match version_number {
        Some((version, distro)) => {
            Some(crate::tasks::lock_version_files(&state, &version, distro.as_deref()).await)
        }
        None => None,
    };
    let removed = {
        let mut cfg = state.config.lock().unwrap();
        if cfg.instances.iter().any(|i| i.version_id == id) {
            return Err("该版本仍被实例引用，无法删除".to_string());
        }
        let Some(version) = cfg.versions.iter().find(|v| v.id == id).cloned() else {
            return Err("版本不存在".to_string());
        };
        cfg.versions.retain(|v| v.id != id);
        save_state(&state, &cfg)?;
        version
    };
    remove_version_dir(removed.dir, removed.wsl).await;
    Ok(())
}

/// Deletes the install directory of a removed version.
///
/// The tree holds a full Node.js runtime plus profile `node_modules`, and the
/// WSL branch needs a `wsl.exe` round trip. A synchronous command runs inline on
/// the IPC thread, which on Windows also renders the WebView, so deleting from
/// there freezes the window for the whole removal; the work therefore runs on
/// the runtime instead (blocking pool for the local tree, async process for WSL).
async fn remove_version_dir(dir: std::path::PathBuf, distro: Option<String>) {
    match distro {
        Some(distro) => {
            // The path is a Linux path inside the distro: argv passes it
            // verbatim, so no shell quoting is involved.
            let argv = vec![
                "rm".to_string(),
                "-rf".to_string(),
                dir.to_string_lossy().to_string(),
            ];
            if let Err(e) = crate::wsl::wsl_output(&distro, &argv).await {
                crate::log_warn!("删除 WSL 版本目录失败({}): {e}", dir.display());
            }
        }
        None => {
            let path = dir.clone();
            let job = crate::wsl::run_blocking(move || {
                if let Err(e) = std::fs::remove_dir_all(&path) {
                    crate::log_warn!("删除版本目录失败({}): {e}", path.display());
                }
            })
            .await;
            if let Err(e) = job {
                crate::log_warn!("删除版本目录任务失败({}): {e}", dir.display());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Instances
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_wsl_distros() -> Vec<String> {
    crate::wsl::list_distros()
}

#[tauri::command]
pub fn list_instances(state: State<'_, AppState>) -> Result<Vec<DshInstance>, String> {
    Ok(state.config.lock().unwrap().instances.clone())
}

#[tauri::command]
pub fn create_instance(
    state: State<'_, AppState>,
    input: NewInstanceInput,
) -> Result<DshInstance, String> {
    let _packforge = crate::modpack::v6::guard_home_id(&state, &input.home_id)?;
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("实例名称不能为空".to_string());
    }
    let mut cfg = state.config.lock().unwrap();
    if cfg.instances.iter().any(|i| i.name == name) {
        return Err("同名实例已存在".to_string());
    }
    if !cfg.versions.iter().any(|v| v.id == input.version_id) {
        return Err("DSH 版本不存在".to_string());
    }
    if !cfg.homes.iter().any(|h| h.id == input.home_id) {
        return Err("DSH_HOME 不存在".to_string());
    }
    let inst = DshInstance {
        browser: Default::default(),
        id: new_id("i"),
        name,
        version_id: input.version_id,
        home_id: input.home_id,
        env_overrides: input.env_overrides,
        default_profile: input.default_profile,
        last_profile: None,
        icon: None,

        port: None,
        web_access: Default::default(),
        tui_cwd: None,
    };
    cfg.instances.push(inst.clone());
    save_state(&state, &cfg)?;
    Ok(inst)
}

#[tauri::command]
pub fn update_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    input: DshInstance,
) -> Result<DshInstance, String> {
    let _packforge = crate::modpack::v6::launch_guard(&state, &input.id)?;
    let _destination_packforge = crate::modpack::v6::guard_home_id(&state, &input.home_id)?;
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("实例名称不能为空".to_string());
    }
    let mut cfg = state.config.lock().unwrap();
    if cfg
        .instances
        .iter()
        .any(|i| i.name == name && i.id != input.id)
    {
        return Err("同名实例已存在".to_string());
    }
    if !cfg.versions.iter().any(|v| v.id == input.version_id) {
        return Err("DSH 版本不存在".to_string());
    }
    if !cfg.homes.iter().any(|h| h.id == input.home_id) {
        return Err("DSH_HOME 不存在".to_string());
    }
    let mut updated = input;
    updated.name = name;
    let Some(pos) = cfg.instances.iter().position(|i| i.id == updated.id) else {
        return Err("实例不存在".to_string());
    };
    // The icon is managed by set/clear_instance_icon, the port by
    // set_instance_port and the TUI working directory by
    // set_instance_tui_cwd, not by this form payload; preserve whatever is
    // currently stored (the frontend spreads a possibly stale instance).
    updated.icon = cfg.instances[pos].icon.clone();
    updated.port = cfg.instances[pos].port;
    updated.web_access = cfg.instances[pos].web_access.clone();
    updated.tui_cwd = cfg.instances[pos].tui_cwd.clone();
    cfg.instances[pos] = updated.clone();
    save_state(&state, &cfg)?;
    drop(cfg);
    tauri::async_runtime::spawn(async move {
        crate::tray::sync_tray_icons(&app).await;
    });
    Ok(updated)
}

/// Sets an instance's preferred web port (issue #21). Empty / out-of-range
/// input (0, negative, > 65535, non-integer) means "random" — stored as
/// `None`, so launch passes `--port 0`.
#[tauri::command(rename_all = "snake_case")]
pub fn set_instance_port(
    state: State<'_, AppState>,
    instance_id: String,
    port: Option<i64>,
) -> Result<crate::config::DshInstance, String> {
    let port = match port {
        Some(p) if (1..=65535).contains(&p) => Some(p as u16),
        _ => None,
    };
    let mut cfg = state.config.lock().unwrap();
    let access = cfg
        .instances
        .iter()
        .find(|i| i.id == instance_id)
        .ok_or("实例不存在")?
        .web_access
        .clone();
    save_web_access(&state, &mut cfg, &instance_id, access, port)
}

/// 原子保存实例的监听端口与访问策略，避免运行中的配置被局部覆盖。
#[tauri::command(rename_all = "snake_case")]
pub fn set_instance_web_access(
    state: State<'_, AppState>,
    instance_id: String,
    access: crate::web_access::WebAccess,
    port: Option<u16>,
) -> Result<DshInstance, String> {
    let mut cfg = state.config.lock().unwrap();
    save_web_access(&state, &mut cfg, &instance_id, access, port)
}

fn save_web_access(
    state: &State<'_, AppState>,
    cfg: &mut crate::config::Config,
    id: &str,
    access: crate::web_access::WebAccess,
    port: Option<u16>,
) -> Result<DshInstance, String> {
    let mut next = cfg.clone();
    let inst = next
        .instances
        .iter_mut()
        .find(|i| i.id == id)
        .ok_or("实例不存在")?;
    inst.web_access = access.normalized(port)?;
    inst.port = port;
    let result = inst.clone();
    save_state(state, &next)?;
    *cfg = next;
    Ok(result)
}

async fn running_share_url(
    window: &tauri::WebviewWindow,
    state: &State<'_, AppState>,
    id: &str,
) -> Result<String, String> {
    if window.label() != "main" {
        return Err("只能从启动器主窗口取得访问链接".into());
    }
    let running = state.running.lock().await;
    let links = running
        .get(id)
        .and_then(|r| r.links.as_ref())
        .ok_or("实例未运行或尚未就绪")?;
    Ok(links.share.to_string())
}

/// 仅响应主窗口的主动复制操作，返回当前进程签发的完整登录链接。
#[tauri::command]
pub async fn get_instance_share_url(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> Result<String, String> {
    running_share_url(&window, &state, &id).await
}

/// 本机 TLS 名称不匹配时，允许用户用系统浏览器打开配置的分享入口。
#[tauri::command]
pub async fn open_instance_share_url(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let url = running_share_url(&window, &state, &id).await?;
    open::that(url).map_err(|e| {
        format!(
            "打开分享入口失败: {}",
            crate::web_launch::redact_tokens(&e.to_string())
        )
    })
}

/// Normalizes the TUI working-directory input (issue #97) into the value
/// stored in the instance config.
///
/// Empty / whitespace-only input means "use DSH_HOME" and yields `None`.
/// Anything else must exist and be a directory; the stored value is that
/// path as given, trimmed.
///
/// Deliberately NOT `canonicalize()`d: on Windows that yields a verbatim
/// path carrying the `\\?\` prefix, and this value is handed to dsh-tui as
/// its workspace target (spawn cwd + positional argument). `\\?\C:\Users\yuki`
/// and `C:\Users\yuki` encode different session buckets, so the prefix
/// would defeat the point of the feature (session grouping and
/// project-config discovery keyed by cwd) and would leak into the success
/// toast. A pasted verbatim path is stripped by `tui_cwd::parse_tui_cwd` for
/// the same reason.
///
/// The two instance kinds have different contracts (issue #97 review):
/// local instances store a Windows absolute path validated with `is_dir()`;
/// WSL instances store a Linux path inside their own distro, validated with
/// `wsl_test -d` and used with a plain `cd` at launch. A Windows path picked
/// for a WSL instance is translated with `wslpath` once, here, so the value
/// saved is always in the launch-time form.
fn normalize_tui_cwd(raw: Option<String>, distro: Option<&str>) -> Result<Option<String>, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let target = crate::tui_cwd::parse_tui_cwd(raw.as_deref(), distro, &cwd)?;
    match target {
        crate::tui_cwd::TuiCwdTarget::Default => Ok(None),
        crate::tui_cwd::TuiCwdTarget::Local(path) => {
            if !path.exists() {
                return Err(format!("目录不存在: {}", path.display()));
            }
            if !path.is_dir() {
                return Err(format!("不是目录: {}", path.display()));
            }
            Ok(Some(path.to_string_lossy().to_string()))
        }
        crate::tui_cwd::TuiCwdTarget::Wsl(linux) => Ok(Some(linux)),
        // Only reachable when the caller has a distro; `normalize_tui_cwd_blocking`
        // maps it before validation, so this arm is a defensive error.
        crate::tui_cwd::TuiCwdTarget::WslWindows(_) => {
            Err("WSL 实例的 Windows 路径需要先转换为发行版内路径".to_string())
        }
    }
}

/// Async half of `set_instance_tui_cwd`: parses the input, translates a
/// Windows path for WSL instances (once, at save time) and validates the
/// directory inside the right runtime.
async fn normalize_tui_cwd_blocking(
    raw: Option<String>,
    distro: Option<String>,
) -> Result<Option<String>, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let target = crate::wsl::run_blocking({
        let raw = raw.clone();
        let distro = distro.clone();
        move || crate::tui_cwd::parse_tui_cwd(raw.as_deref(), distro.as_deref(), &cwd)
    })
    .await??;
    match target {
        crate::tui_cwd::TuiCwdTarget::Default => Ok(None),
        crate::tui_cwd::TuiCwdTarget::Local(path) => {
            let shown = path.display().to_string();
            let is_dir = crate::wsl::run_blocking(move || path.exists() && path.is_dir()).await?;
            if !is_dir {
                return Err(format!("目录不存在: {shown}"));
            }
            crate::wsl::run_blocking(move || normalize_tui_cwd(raw, None)).await?
        }
        crate::tui_cwd::TuiCwdTarget::Wsl(linux) => {
            let distro = distro.unwrap_or_default();
            let probe = linux.clone();
            if !crate::wsl::wsl_dir_exists(&distro, &probe).await {
                return Err(format!(
                    "发行版 {distro} 内不存在目录 {linux}，请确认路径正确（WSL 实例需填写发行版内的 Linux 路径）"
                ));
            }
            Ok(Some(linux))
        }
        crate::tui_cwd::TuiCwdTarget::WslWindows(win) => {
            let Some(distro) = distro else {
                return Err("WSL 实例缺少发行版信息".to_string());
            };
            // The picker hands back a Windows path; translate it once so the
            // stored value is the launch-time form (blocker 1 of the review).
            let mapped = crate::wsl::to_wsl_path(&distro, &win).await?;
            if !crate::wsl::wsl_dir_exists(&distro, &mapped).await {
                return Err(format!(
                    "发行版 {distro} 内不存在目录 {mapped}（由 {win} 映射而来），请重新选择"
                ));
            }
            Ok(Some(mapped))
        }
    }
}

/// Sets an instance's TUI working directory (issue #97). Empty / whitespace-only
/// input means "use DSH_HOME" (stored as `None`); see `normalize_tui_cwd`.
#[tauri::command(rename_all = "snake_case")]
pub async fn set_instance_tui_cwd(
    state: State<'_, AppState>,
    instance_id: String,
    path: Option<String>,
) -> Result<crate::config::DshInstance, String> {
    // Resolve the instance's runtime first: a WSL instance validates and
    // stores a Linux path, a local one a Windows path (issue #97 review).
    let distro = {
        let cfg = state.config.lock().unwrap();
        let inst = cfg
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| "实例不存在".to_string())?;
        cfg.homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .and_then(|h| h.wsl.clone())
    };
    if let Some(d) = &distro {
        if let Err(e) = crate::wsl::ensure_distro_running(&state, d).await {
            crate::log_warn!("设置 TUI 工作目录前无法启动发行版 {d}: {e}");
            return Err(format!("无法访问 WSL 发行版 {d}，暂时无法校验目录：{e}"));
        }
    }
    // exists()/is_dir() and the in-distro probe are blocking: keep them off
    // the UI thread, the same discipline wsl::run_blocking enforces elsewhere.
    let path = normalize_tui_cwd_blocking(path, distro).await?;
    let mut cfg = state.config.lock().unwrap();
    let Some(inst) = cfg.instances.iter_mut().find(|i| i.id == instance_id) else {
        return Err("实例不存在".to_string());
    };
    inst.tui_cwd = path;
    let updated = inst.clone();
    save_state(&state, &cfg)?;
    Ok(updated)
}

#[tauri::command]
pub async fn delete_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let _packforge = crate::modpack::v6::launch_guard(&state, &id)?;
    if state.running.lock().await.contains_key(&id) {
        process::stop_instance_process(&app, &state, &id).await?;
    }
    if state.tui_sessions.lock().await.contains_key(&id) {
        crate::tui::stop_tui_session(&app, &state, &id).await?;
    }
    // Drop the instance's WebView2 store: it holds a browser-session cookie
    // signed by this process only, so nothing can reuse it afterwards.
    crate::windows::clear_instance_webview_data(&state, &id);
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.instances.retain(|i| i.id != id);
        if cfg.settings.last_instance_id.as_deref() == Some(id.as_str()) {
            cfg.settings.last_instance_id = None;
        }
        cfg.settings
            .autostart_instances
            .retain(|a| a.instance_id != id);
        save_state(&state, &cfg)?;
    }
    let cleanup_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = crate::browser_settings::remove_instance(&cleanup_app, &id) {
            crate::log_warn!("清理实例 {id} 的浏览数据失败: {error}");
        }
    });
    crate::tray::sync_tray_icons(&app).await;
    Ok(())
}

/// Input for duplicating an instance.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct CopyInstanceInput {
    /// The source instance id (the "母本").
    pub source_id: String,
    /// Name for the copied instance.
    pub name: String,
    /// When true, create a fresh dedicated DSH_HOME for the copy instead of
    /// reusing the source instance's DSH_HOME.
    pub new_home: bool,
    /// Custom name for the newly created DSH_HOME (defaults to the instance
    /// name when absent).
    #[serde(default)]
    pub home_name: Option<String>,
}

/// Copies an instance: creates a new instance record with a new id/name. The
/// copy either reuses the source instance's DSH_HOME (sharing sessions and
/// profiles) or gets a brand-new dedicated DSH_HOME. The DSH version is
/// always reused (the same binary can serve many instances).
#[tauri::command(rename_all = "snake_case")]
pub fn copy_instance(
    state: State<'_, AppState>,
    input: CopyInstanceInput,
) -> Result<DshInstance, String> {
    let _packforge = crate::modpack::v6::launch_guard(&state, &input.source_id)?;
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("实例名称不能为空".to_string());
    }

    let mut cfg = state.config.lock().unwrap();
    if cfg.instances.iter().any(|i| i.name == name) {
        return Err("同名实例已存在".to_string());
    }
    let source = cfg
        .instances
        .iter()
        .find(|i| i.id == input.source_id)
        .cloned()
        .ok_or_else(|| "源实例不存在".to_string())?;
    if !cfg.versions.iter().any(|v| v.id == source.version_id) {
        return Err("DSH 版本不存在".to_string());
    }

    // Resolve the DSH_HOME: reuse the source's, or create a dedicated one.
    let home_id = if input.new_home {
        let home_name = input
            .home_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&name)
            .to_string();
        let path = state
            .data_dir
            .join("homes")
            .join(sanitize_name(&name))
            .to_string_lossy()
            .to_string();
        let path_buf = std::path::PathBuf::from(&path);
        // Reuse an existing HOME with the same path (path-based reuse).
        if let Some(existing) = cfg
            .homes
            .iter()
            .find(|h| crate::config::paths_equal(&h.path, &path_buf))
        {
            existing.id.clone()
        } else {
            std::fs::create_dir_all(&path_buf).map_err(|e| format!("创建目录失败: {e}"))?;
            let home = DshHome {
                id: new_id("h"),
                name: home_name,
                path: path_buf,
                wsl: None,
                links: Default::default(),
            };
            cfg.homes.push(home.clone());
            home.id
        }
    } else {
        source.home_id.clone()
    };

    // The stored working directory only fits the runtime of the source HOME,
    // and a copy that creates a new HOME always creates a local one.
    let src_wsl = cfg
        .homes
        .iter()
        .find(|h| h.id == source.home_id)
        .and_then(|h| h.wsl.as_deref());
    let dst_wsl = cfg
        .homes
        .iter()
        .find(|h| h.id == home_id)
        .and_then(|h| h.wsl.as_deref());
    let tui_cwd = crate::tui_cwd::cwd_for_copy(source.tui_cwd.as_deref(), src_wsl, dst_wsl);
    if source.tui_cwd.is_some() && tui_cwd.is_none() {
        crate::log_warn!(
            "实例「{}」的 TUI 工作目录未随复制保留：目标 DSH_HOME 与原实例的运行时不匹配",
            source.name
        );
    }

    let mut inst = DshInstance {
        browser: Default::default(),
        id: new_id("i"),
        name,
        version_id: source.version_id,
        home_id,
        env_overrides: source.env_overrides.clone(),
        default_profile: source.default_profile.clone(),
        last_profile: None,
        icon: source.icon.clone(),
        port: source.port,
        web_access: Default::default(),
        tui_cwd,
    };
    // A local icon is stored per instance id; copy the file for the clone,
    // falling back to the launcher default when it cannot be carried over.
    // WSL source homes map through \\wsl$\ (issue #19 follow-up).
    if source.icon.as_deref() == Some("local") {
        let src_home = cfg
            .homes
            .iter()
            .find(|h| h.id == source.home_id)
            .map(crate::wsl::home_fs_path);
        let dst_home = cfg
            .homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .map(crate::wsl::home_fs_path);
        let copied = match (src_home, dst_home) {
            (Some(src_home), Some(dst_home)) => {
                let src_icon = crate::icons::local_icon_path(&src_home, &source.id);
                let dst_icon = crate::icons::local_icon_path(&dst_home, &inst.id);
                if let Some(parent) = dst_icon.parent() {
                    std::fs::create_dir_all(parent).ok();
                }
                src_icon.exists() && std::fs::copy(&src_icon, &dst_icon).is_ok()
            }
            _ => false,
        };
        if !copied {
            inst.icon = None;
        }
    }
    cfg.instances.push(inst.clone());
    save_state(&state, &cfg)?;
    Ok(inst)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_profiles(
    state: State<'_, AppState>,
    home_id: String,
) -> Result<Vec<String>, String> {
    // WSL (issue #49 S3): boot the distro first — `\\wsl$\` is unreachable
    // while it is stopped and the read below would silently report "no
    // profiles".
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let home_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        // WSL homes map through \\wsl$\ (issue #19 follow-up): the fs APIs
        // below operate on the Windows-visible path.
        crate::wsl::home_fs_path(home)
    };
    let profiles_dir = home_dir.join("profiles");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // Skip the template and non-profile entries.
            if name == "node_modules" || name == "__temp__" {
                continue;
            }
            if entry.path().is_dir() {
                out.push(name);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// A profile plus its detected kind (issue #31): `web` profiles run in a
/// webview window, `tui` profiles run in a PTY terminal window, `other`
/// profiles are managed as plain processes.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ProfileInfo {
    pub name: String,
    /// "web" | "tui" | "other"
    pub kind: String,
}

/// Like `list_profiles` but annotated with the profile kind, so the UI can
/// mark TUI profiles instead of offering a launch path that cannot work.
#[tauri::command(rename_all = "snake_case")]
pub async fn list_profile_infos(
    state: State<'_, AppState>,
    home_id: String,
) -> Result<Vec<ProfileInfo>, String> {
    // WSL (issue #49 S3): the profile-kind probe reads package.json through
    // \\wsl$\, which needs the distro running.
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let home_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        // WSL homes map through \\wsl$\ (issue #19 follow-up): the fs APIs
        // below operate on the Windows-visible path.
        crate::wsl::home_fs_path(home)
    };
    let profiles_dir = home_dir.join("profiles");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // Skip the template and non-profile entries.
            if name == "node_modules" || name == "__temp__" {
                continue;
            }
            if entry.path().is_dir() {
                let kind = match process::profile_kind(&home_dir, &name) {
                    process::InstanceKind::Web => "web",
                    process::InstanceKind::Tui => "tui",
                    process::InstanceKind::Other => "other",
                };
                out.push(ProfileInfo {
                    name,
                    kind: kind.to_string(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Creates a new profile by copying the `__temp__` template inside the
/// given HOME. Returns the created profile name.
#[tauri::command(rename_all = "snake_case")]
pub async fn create_profile(
    state: State<'_, AppState>,
    home_id: String,
    name: String,
) -> Result<String, String> {
    let name = name.trim().to_string();
    validate_profile_name(&name)?;
    // WSL (issue #49 S3): the template copy below walks \\wsl$\.
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let _packforge = crate::modpack::v6::guard_home_id(&state, &home_id)?;

    let profiles_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        crate::wsl::home_fs_path(home).join("profiles")
    };

    let temp_dir = profiles_dir.join("__temp__");
    if !temp_dir.is_dir() {
        return Err("模板 __temp__ 不存在，请先创建实例以生成模板".to_string());
    }
    let target = profiles_dir.join(&name);
    if target.exists() {
        return Err(format!("Profile「{name}」已存在"));
    }

    copy_dir_recursive(&temp_dir, &target).map_err(|e| format!("创建 Profile 失败: {e}"))?;
    Ok(name)
}

/// Copies an existing profile directory to a new name inside the same HOME.
/// The copy is only materialized after the new name is validated, mirroring
/// create_profile's copy-from-template behavior.
#[tauri::command(rename_all = "snake_case")]
pub async fn copy_profile(
    state: State<'_, AppState>,
    home_id: String,
    source: String,
    name: String,
) -> Result<String, String> {
    let name = name.trim().to_string();
    validate_profile_name(&name)?;
    // WSL (issue #49 S3): the recursive copy below walks \\wsl$\.
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let _packforge = crate::modpack::v6::guard_home_id(&state, &home_id)?;

    let profiles_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        crate::wsl::home_fs_path(home).join("profiles")
    };

    let from = profiles_dir.join(&source);
    if !from.is_dir() {
        return Err(format!("Profile「{source}」不存在"));
    }
    let to = profiles_dir.join(&name);
    if to.exists() {
        return Err(format!("Profile「{name}」已存在"));
    }

    copy_dir_recursive(&from, &to).map_err(|e| format!("复制 Profile 失败: {e}"))?;
    Ok(name)
}

/// Validates a profile name (shared by create/rename).
fn validate_profile_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Profile 名称不能为空".to_string());
    }
    if name == "__temp__" || name == "node_modules" {
        return Err(format!("「{name}」为保留名称，不能使用"));
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err("Profile 名称只能包含字母、数字、-、_、.".to_string());
    }
    Ok(())
}

/// Renames a profile directory inside the given HOME.
#[tauri::command(rename_all = "snake_case")]
pub async fn rename_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    home_id: String,
    old_name: String,
    new_name: String,
) -> Result<String, String> {
    validate_profile_name(&new_name)?;
    let new_name = new_name.trim().to_string();
    // WSL (issue #49 S3): the rename below touches \\wsl$\.
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let _packforge = crate::modpack::v6::guard_home_id(&state, &home_id)?;

    let profiles_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        crate::wsl::home_fs_path(home).join("profiles")
    };

    let from = profiles_dir.join(&old_name);
    let to = profiles_dir.join(&new_name);
    // UNC rename + metadata checks on the blocking pool (issue #71).
    {
        let old = old_name.clone();
        let new = new_name.clone();
        crate::wsl::run_blocking(move || -> Result<(), String> {
            if !from.is_dir() {
                return Err(format!("Profile「{old}」不存在"));
            }
            if to.exists() {
                return Err(format!("Profile「{new}」已存在"));
            }
            std::fs::rename(&from, &to).map_err(|e| format!("重命名 Profile 失败: {e}"))
        })
        .await??;
    }

    // Keep the instance's default/last profile references in sync.
    {
        let mut cfg = state.config.lock().unwrap();
        for inst in cfg.instances.iter_mut() {
            if inst.home_id == home_id {
                if inst.default_profile.as_deref() == Some(old_name.as_str()) {
                    inst.default_profile = Some(new_name.clone());
                }
                if inst.last_profile.as_deref() == Some(old_name.as_str()) {
                    inst.last_profile = Some(new_name.clone());
                }
            }
        }
        save_state(&state, &cfg)?;
    }

    crate::tray::sync_tray_icons(&app).await;
    Ok(new_name)
}

/// Deletes a profile directory inside the given HOME. The default/last profile
/// references on instances using this HOME are cleared when they point at the
/// removed profile.
#[tauri::command(rename_all = "snake_case")]
pub async fn delete_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    home_id: String,
    name: String,
) -> Result<(), String> {
    // WSL (issue #49 S3): the recursive delete below walks \\wsl$\.
    crate::wsl::ensure_home_running(&state, &home_id).await?;
    let _packforge = crate::modpack::v6::guard_home_id(&state, &home_id)?;
    let profiles_dir = {
        let cfg = state.config.lock().unwrap();
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        crate::wsl::home_fs_path(home).join("profiles")
    };

    let target = profiles_dir.join(&name);
    if name == "__temp__" || name == "node_modules" {
        return Err(format!("「{name}」为保留名称，不能删除"));
    }
    // UNC recursive delete on the blocking pool (issue #71).
    {
        let name = name.clone();
        crate::wsl::run_blocking(move || -> Result<(), String> {
            if !target.is_dir() {
                return Err(format!("Profile「{name}」不存在"));
            }
            std::fs::remove_dir_all(&target).map_err(|e| format!("删除 Profile 失败: {e}"))
        })
        .await??;
    }

    {
        let mut cfg = state.config.lock().unwrap();
        for inst in cfg.instances.iter_mut() {
            if inst.home_id == home_id {
                if inst.default_profile.as_deref() == Some(name.as_str()) {
                    inst.default_profile = None;
                }
                if inst.last_profile.as_deref() == Some(name.as_str()) {
                    inst.last_profile = None;
                }
            }
        }
        save_state(&state, &cfg)?;
    }

    crate::tray::sync_tray_icons(&app).await;
    Ok(())
}

/// Recursively copies a directory tree.
/// Recursive copy that dereferences symlinks/junctions: pnpm profile
/// `node_modules/<pkg>` entries are junctions into `.pnpm`, and skipping
/// them (the old behavior) produced copies with broken plugin installs.
/// The link *target's content* is copied instead, so the result is
/// self-contained even when copying across HOMEs. Missing targets are
/// skipped with a log line; a depth cap guards against link cycles.
pub(crate) fn copy_dir_recursive(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::io::Result<()> {
    copy_dir_recursive_at(src, dst, 0, None, LinkMode::Dereference)
}

/// Copy with a per-file progress callback (used by the copy-instance task).
/// Links are preserved (recreated as links pointing at the same target):
/// a full-HOME copy stays on the same machine, so dereferencing would only
/// multiply gigabytes of pnpm junctions into redundant physical copies.
pub(crate) fn copy_dir_recursive_progress(
    src: &std::path::Path,
    dst: &std::path::Path,
    on_file: &dyn Fn(),
) -> std::io::Result<()> {
    copy_dir_recursive_at(src, dst, 0, Some(on_file), LinkMode::Preserve)
}

/// Counts copyable entries under `src` following the same link-preserving
/// rules as the copy-instance copy (for progress percent): linked directory
/// subtrees count as one entry (the recreated link), not their contents.
/// `on_entry` fires for every visited entry so the caller can heartbeat.
pub(crate) fn count_tree_entries(src: &std::path::Path, on_entry: &dyn Fn()) -> u64 {
    let mut n = 0u64;
    let Ok(entries) = std::fs::read_dir(src) else {
        return 0;
    };
    for entry in entries.flatten() {
        on_entry();
        let from = entry.path();
        if entry_is_dir_link(&from) {
            n += 1;
            continue;
        }
        let Ok(ty) = entry.file_type() else {
            continue;
        };
        if ty.is_symlink() {
            // Dangling / file link: one entry, target untouched.
            n += 1;
        } else if ty.is_dir() {
            n += count_tree_entries(&from, on_entry);
        } else if ty.is_file() {
            n += 1;
        }
    }
    n
}

const COPY_MAX_DEPTH: u32 = 64;

/// How directory links (junctions on Windows, symlinks on Unix) are copied.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkMode {
    /// Copy the link target's content (self-contained result; used for
    /// profile copies and modpack export where links must not escape).
    Dereference,
    /// Recreate the link pointing at the same target (fast + dedup-safe;
    /// only valid for same-machine copies like the copy-instance task).
    Preserve,
}

/// True when the path is a directory link: a reparse point (junction or
/// symlink) on Windows, a symlink on Unix. Detection never follows the link.
pub(crate) fn entry_is_dir_link(path: &std::path::Path) -> bool {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: junctions and symlinks alike.
        md.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Creates a directory link at `link` pointing at `target`: a junction on
/// Windows (`mklink /J`, no privileges needed), a symlink elsewhere.
pub(crate) fn create_dir_link(
    target: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // canonicalize() yields \\?\-prefixed paths that mklink rejects.
        let target_str = target.to_string_lossy().replace(r"\\?\", "");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(&target_str)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "创建目录链接失败（mklink /J 退出码 {status}）: {}",
                link.display()
            )))
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
}

fn copy_dir_recursive_at(
    src: &std::path::Path,
    dst: &std::path::Path,
    depth: u32,
    on_file: Option<&dyn Fn()>,
    link_mode: LinkMode,
) -> std::io::Result<()> {
    if depth > COPY_MAX_DEPTH {
        crate::log_warn!(
            "复制目录超过最大深度（{COPY_MAX_DEPTH}），跳过: {}",
            src.display()
        );
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let is_link = entry_is_dir_link(&from);
        if is_link || entry.file_type()?.is_symlink() {
            // Resolve the target; skip gracefully when it is gone.
            let Ok(target) = std::fs::canonicalize(&from) else {
                crate::log_warn!("复制时跳过失效链接: {}", from.display());
                continue;
            };
            if target.is_dir() {
                match link_mode {
                    LinkMode::Dereference => {
                        copy_dir_recursive_at(&target, &to, depth + 1, on_file, link_mode)?;
                    }
                    LinkMode::Preserve => {
                        create_dir_link(&target, &to)?;
                        if let Some(f) = on_file {
                            f();
                        }
                    }
                }
            } else if target.is_file() {
                std::fs::copy(&target, &to)?;
                if let Some(f) = on_file {
                    f();
                }
            }
            continue;
        }
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_recursive_at(&from, &to, depth + 1, on_file, link_mode)?;
        } else if ty.is_file() {
            std::fs::copy(&from, &to)?;
            if let Some(f) = on_file {
                f();
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Instance runtime
// ---------------------------------------------------------------------------

/// Resolves (home path, version dir, version string) for an instance.
fn resolve_instance_paths(
    state: &State<'_, AppState>,
    instance_id: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf, String), String> {
    let cfg = state.config.lock().unwrap();
    let inst = cfg
        .instances
        .iter()
        .find(|i| i.id == instance_id)
        .ok_or_else(|| "实例不存在".to_string())?;
    let home = cfg
        .homes
        .iter()
        .find(|h| h.id == inst.home_id)
        .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
    let version = cfg
        .versions
        .iter()
        .find(|v| v.id == inst.version_id)
        .ok_or_else(|| "版本不存在".to_string())?;
    Ok((
        crate::wsl::home_fs_path(home),
        crate::wsl::version_fs_path(version),
        version.version.clone(),
    ))
}

/// Dependency-tree preflight for an instance + profile. Advisory only: the
/// report never blocks a launch, it is logged and handed to the UI.
#[tauri::command(rename_all = "snake_case")]
pub fn check_instance_health(
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
) -> Result<crate::doctor::DoctorReport, String> {
    let (home_path, version_dir, version) = resolve_instance_paths(&state, &instance_id)?;
    let profile_dir = home_path.join("profiles").join(&profile);
    let report =
        crate::doctor::inspect(&instance_id, &profile, &version_dir, &version, &profile_dir);
    crate::doctor::log_report(&report);
    Ok(report)
}

pub(crate) async fn check_compatibility_internal(
    state: &State<'_, AppState>,
    id: &str,
    profile: &str,
) -> Result<crate::compatibility::Report, String> {
    if profile.is_empty() || profile == "." || profile == ".." || profile.contains(['/', '\\']) {
        return Err("Invalid profile name".into());
    }
    let (home, version_dir, version) = resolve_instance_paths(state, id)?;
    {
        let cfg = state.config.lock().unwrap();
        let inst = cfg
            .instances
            .iter()
            .find(|i| i.id == id)
            .ok_or("Instance not found")?;
        let selected_home = cfg
            .homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .ok_or("HOME not found")?;
        let selected_version = cfg
            .versions
            .iter()
            .find(|v| v.id == inst.version_id)
            .ok_or("Version not found")?;
        if selected_home.wsl != selected_version.wsl {
            return Err("DSH version and HOME runtime do not match".into());
        }
    }
    if let Some(distro) = crate::wsl::home_distro_of(state, id) {
        crate::wsl::ensure_distro_running(state, &distro).await?;
    }
    let runtime = if crate::wsl::home_distro_of(state, id).is_some() {
        "wsl"
    } else {
        "windows"
    };
    let id = id.to_string();
    let profile = profile.to_string();
    let report = crate::wsl::run_blocking(move || {
        crate::compatibility::inspect(
            &id,
            &profile,
            &version_dir,
            &version,
            &home.join("profiles").join(&profile),
            runtime,
        )
    })
    .await?;
    Ok(report)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn check_plugin_compatibility(
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
) -> Result<crate::compatibility::Report, String> {
    check_compatibility_internal(&state, &instance_id, &profile).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn start_compatible_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    profile: String,
) -> Result<crate::compatibility::Report, String> {
    if profile.is_empty() || profile == "." || profile == ".." || profile.contains(['/', '\\']) {
        return Err("Invalid profile name".into());
    }
    // A fresh launch supersedes an earlier cancel from the early-loading
    // window (otherwise the flag would refuse every future window open).
    state.launch_cancels.lock().unwrap().remove(&id);
    let (home, _, _) = resolve_instance_paths(&state, &id)?;
    let dir = home.join("profiles").join(&profile);
    let lock = crate::plugins::profile_lock(&state, &dir).await;
    let _guard = lock.lock().await;
    let mut before = check_compatibility_internal(&state, &id, &profile).await?;
    if state.running.lock().await.contains_key(&id)
        || state.tui_sessions.lock().await.contains_key(&id)
    {
        before.status = "failed".into();
        before.findings.push(crate::compatibility::Finding {
            code: "already-running".into(),
            category: "launch".into(),
            severity: "unknown".into(),
            packages: vec![],
            entries: vec![],
            evidence: "An instance is already using this profile".into(),
            action: "Stop the instance before changing its profile".into(),
            disable_entry: None,
        });
        before.refresh_unresolved();
        return Ok(before);
    }
    // Profiles sharing a HOME can live-reload this patch in another instance.
    let sharing: Vec<String> = {
        let cfg = state.config.lock().unwrap();
        let home_id = cfg
            .instances
            .iter()
            .find(|i| i.id == id)
            .map(|i| &i.home_id);
        cfg.instances
            .iter()
            .filter(|i| i.id != id && Some(&i.home_id) == home_id)
            .map(|i| i.id.clone())
            .collect()
    };
    let active = {
        let running = state.running.lock().await;
        let tui = state.tui_sessions.lock().await;
        sharing
            .iter()
            .any(|other| running.contains_key(other) || tui.contains_key(other))
    };
    if active {
        before.status = "failed".into();
        before.findings.push(crate::compatibility::Finding {
            code: "shared-home-running".into(),
            category: "launch".into(),
            severity: "unknown".into(),
            packages: vec![],
            entries: vec![],
            evidence: "A shared HOME has an active instance".into(),
            action: "Stop the other instance before compatibility launch".into(),
            disable_entry: None,
        });
        before.refresh_unresolved();
        return Ok(before);
    }
    if !before.complete() {
        return Ok(before);
    }
    // Any confirmed fault without a uniquely owned profile-local victim
    // must be resolved manually before a mutating launch.
    if before
        .findings
        .iter()
        .any(|f| f.severity == "confirmed" && f.disable_entry.is_none())
    {
        return Ok(before);
    }
    let actions = crate::compatibility::disable_candidates(&before);
    if !actions.is_empty() {
        let patch = dir.join("cordis.patch.yml");
        let actions_copy = actions.clone();
        if let Err(e) = crate::wsl::run_blocking(move || {
            crate::compatibility::disable_patch(&patch, &actions_copy)
        })
        .await?
        {
            before.actions = actions
                .into_iter()
                .map(|mut action| {
                    action.status = "uncertain".into();
                    action
                })
                .collect();
            before.status = "failed".into();
            before.findings.push(crate::compatibility::Finding {
                code: "disable-failed".into(),
                category: "launch".into(),
                severity: "unknown".into(),
                packages: vec![],
                entries: vec![],
                evidence: e,
                action: "Inspect the patch and recovery backup before retrying; entries may have changed".into(),
                disable_entry: None,
            });
            before.refresh_unresolved();
            return Ok(before);
        }
    }
    let actions: Vec<_> = actions
        .into_iter()
        .map(|mut action| {
            action.status = "applied".into();
            action
        })
        .collect();
    let mut after = match check_compatibility_internal(&state, &id, &profile).await {
        Ok(report) => report,
        Err(e) => {
            before.actions = actions;
            before.status = "failed".into();
            before.findings.push(crate::compatibility::Finding {
                code: "recheck-failed".into(),
                category: "launch".into(),
                severity: "unknown".into(),
                packages: vec![],
                entries: vec![],
                evidence: e,
                action: "Profile edits remain; re-enable entries manually if needed".into(),
                disable_entry: None,
            });
            before.refresh_unresolved();
            return Ok(before);
        }
    };
    after.actions = actions;
    after.initial_findings = before.findings.clone();
    if !after.launchable() {
        return Ok(after);
    }
    // Keep the lock through the final check and Web spawn. TUI repeats this
    // check under the same lock at the delayed PTY handoff.
    if process::profile_kind(&home, &profile) == process::InstanceKind::Tui {
        let patch = dir.join("cordis.patch.yml");
        let fingerprint = match crate::wsl::run_blocking(move || {
            std::fs::read_to_string(patch).map_err(|e| e.to_string())
        })
        .await
        {
            Ok(Ok(value)) => value,
            error => {
                after.status = "failed".into();
                after.findings.push(crate::compatibility::Finding {
                    code: "handoff-failed".into(),
                    category: "launch".into(),
                    severity: "unknown".into(),
                    packages: vec![],
                    entries: vec![],
                    evidence: format!("{error:?}"),
                    action: "Profile edits remain; inspect the patch".into(),
                    disable_entry: None,
                });
                after.refresh_unresolved();
                return Ok(after);
            }
        };
        after.handoff_pending = true;
        state
            .tui_compat
            .lock()
            .await
            .insert(id.clone(), (profile.clone(), fingerprint, after.clone()));
        if let Err(e) = crate::windows::open_tui_window(&app, &id) {
            state.tui_compat.lock().await.remove(&id);
            after.status = "failed".into();
            after.findings.push(crate::compatibility::Finding {
                code: "launch-failed".into(),
                category: "launch".into(),
                severity: "unknown".into(),
                packages: vec![],
                entries: vec![],
                evidence: e,
                action: "Profile edits remain; re-enable entries manually if needed".into(),
                disable_entry: None,
            });
            after.refresh_unresolved();
            return Ok(after);
        }
    } else if let Err(e) = process::start_instance_process(&app, &state, &id, &profile).await {
        after.status = "failed".into();
        after.findings.push(crate::compatibility::Finding {
            code: "launch-failed".into(),
            category: "launch".into(),
            severity: "unknown".into(),
            packages: vec![],
            entries: vec![],
            evidence: e,
            action: "Profile edits remain; re-enable entries manually if needed".into(),
            disable_entry: None,
        });
        after.refresh_unresolved();
        return Ok(after);
    }
    after.started = !after.handoff_pending;
    let mut cfg = state.config.lock().unwrap();
    if let Some(inst) = cfg.instances.iter_mut().find(|i| i.id == id) {
        inst.last_profile = Some(profile);
    }
    if let Err(e) = save_state(&state, &cfg) {
        crate::log_warn!("Could not persist last profile: {e}");
    }
    Ok(after)
}

#[tauri::command]
pub async fn start_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    profile: String,
) -> Result<(), String> {
    if state.tui_compat.lock().await.contains_key(&id) {
        return Err("A compatibility TUI launch is pending for this instance".into());
    }
    // A fresh launch supersedes an earlier cancel from the early-loading
    // window (otherwise the flag would refuse every future window open).
    state.launch_cancels.lock().unwrap().remove(&id);
    // WSL (issue #49 S4): the preflight and the TUI kind check below read the
    // profile through \\wsl$\, so the distro must be running *before* them.
    // Otherwise a cold start classifies the profile as `Other` and pipes a TUI
    // profile into a normal spawn (the CLI then refuses with "requires an
    // interactive terminal"), and the doctor report comes back empty.
    // Best-effort: a failure here is reported by the real launch path.
    if let Ok((_, _, _)) = resolve_instance_paths(&state, &id) {
        if let Some(distro) = crate::wsl::home_distro_of(&state, &id) {
            crate::wsl::ensure_distro_running(&state, &distro).await?;
        }
    }
    // Ordinary launch remains advisory, including incomplete diagnostics.
    match check_compatibility_internal(&state, &id, &profile).await {
        Ok(report) => {
            use tauri::Emitter;
            let _ = app.emit("instance://compatibility", &report);
            if !report.launchable() {
                crate::log_warn!(
                    "Compatibility preflight for {id}/{profile}: {} ({} unresolved)",
                    report.status,
                    report.unresolved.len()
                );
            }
        }
        Err(e) => crate::log_warn!("Compatibility preflight for {id}/{profile} failed: {e}"),
    }

    // TUI profiles cannot run as piped child processes (the CLI's
    // interactive-terminal guard refuses pipes, issue #31): they run in a
    // PTY session instead. Validate the profile kind here and open the
    // terminal window; the window's frontend then starts the PTY session.
    if let Ok((home_path, _, _)) = resolve_instance_paths(&state, &id) {
        if process::profile_kind(&home_path, &profile) == process::InstanceKind::Tui {
            crate::windows::open_tui_window(&app, &id)?;
            // Remember the last used profile.
            let mut cfg = state.config.lock().unwrap();
            if let Some(inst) = cfg.instances.iter_mut().find(|i| i.id == id) {
                inst.last_profile = Some(profile);
            }
            save_state(&state, &cfg)?;
            return Ok(());
        }
    }

    process::start_instance_process(&app, &state, &id, &profile).await?;
    // Remember the last used profile.
    let mut cfg = state.config.lock().unwrap();
    if let Some(inst) = cfg.instances.iter_mut().find(|i| i.id == id) {
        inst.last_profile = Some(profile);
    }
    save_state(&state, &cfg)
}

#[tauri::command]
pub async fn stop_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let _tui_start_guard = state.tui_start_lock.lock().await;
    state.tui_compat.lock().await.remove(&id);
    // A TUI instance lives in its own session map, not `state.running`.
    if state.tui_sessions.lock().await.contains_key(&id) {
        return crate::tui::stop_tui_session(&app, &state, &id).await;
    }
    process::stop_instance_process(&app, &state, &id).await
}

#[tauri::command]
pub async fn list_instance_status(
    state: State<'_, AppState>,
) -> Result<Vec<crate::config::InstanceStatus>, String> {
    Ok(process::list_statuses(&state).await)
}

#[tauri::command]
pub async fn open_instance_window(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    // The user cancelled this launch from the early-loading window: refuse to
    // open the DSH window even if the process survived long enough to print
    // its URL. The flag is consumed here so the next explicit open works.
    if state.launch_cancels.lock().unwrap().remove(&id) {
        crate::log_info!("实例 {id} 的窗口打开被跳过：启动已被用户取消");
        return Err("启动已取消".to_string());
    }
    // TUI instance: reopen its terminal window (issue #31).
    if state.tui_sessions.lock().await.contains_key(&id) {
        return crate::windows::open_tui_window(&app, &id);
    }
    let url = state
        .running
        .lock()
        .await
        .get(&id)
        .and_then(|r| r.desktop_url());
    // A window can outlive the URL record: the registry entry is removed the
    // moment the child process exits. An open window stays authoritative for
    // its own page, so re-navigating it does not need a fresh URL.
    if url.is_none() && app.get_window(&format!("instance-{id}")).is_none() {
        return Err("实例未在运行或尚未就绪".to_string());
    }
    let name = state
        .config
        .lock()
        .unwrap()
        .instances
        .iter()
        .find(|i| i.id == id)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| id.clone());
    crate::windows::open_instance_window(&app, &id, &name, url.as_deref().unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<LauncherSettings, String> {
    Ok(state.config.lock().unwrap().settings.clone())
}

/// The launcher's data directory (`<data_dir>`); the frontend shows it in
/// the settings page next to the "open directory" button.
#[tauri::command]
pub fn get_launcher_directory(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state.data_dir.to_string_lossy().to_string())
}

#[tauri::command]
pub fn update_settings(
    app: AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    settings: SettingsPatch,
) -> Result<LauncherSettings, String> {
    if settings.proxy_password.is_some() && webview.label() != "main" {
        return Err("仅启动器设置可修改代理凭据".into());
    }
    let mut guard = state.config.lock().unwrap();
    let mut cfg = guard.clone();
    if let Some(v) = settings.locale {
        cfg.settings.locale = v;
    }
    if let Some(v) = settings.minimize_to_tray {
        cfg.settings.minimize_to_tray = v;
    }
    if let Some(v) = settings.autostart {
        let prev = cfg.settings.autostart;
        cfg.settings.autostart = v;
        if v != prev {
            use tauri_plugin_autostart::ManagerExt;
            let mgr = app.autolaunch();
            let result = if v { mgr.enable() } else { mgr.disable() };
            if let Err(e) = result {
                // Revert the stored flag so the UI stays truthful.
                cfg.settings.autostart = prev;
                return Err(format!("设置开机自启失败: {e}"));
            }
        }
    }
    if let Some(v) = settings.last_instance_id {
        cfg.settings.last_instance_id = Some(v);
    }
    if let Some(v) = settings.auto_open_on_launch {
        cfg.settings.auto_open_on_launch = v;
    }
    if let Some(v) = settings.hide_launcher_on_window_open {
        cfg.settings.hide_launcher_on_window_open = v;
    }
    if let Some(v) = settings.per_instance_tray {
        cfg.settings.per_instance_tray = v;
    }
    if let Some(v) = settings.notification_system {
        cfg.settings.notification_system = v;
    }
    if let Some(v) = settings.notification_sound {
        cfg.settings.notification_sound = v;
    }
    if let Some(v) = settings.notification_tray {
        cfg.settings.notification_tray = v;
    }
    if let Some(v) = settings.news_enabled {
        cfg.settings.news_enabled = v;
    }
    if let Some(v) = settings.news_source {
        cfg.settings.news_source = v.trim().to_string();
    }
    if let Some(v) = settings.theme {
        match v.as_str() {
            "light" | "dark" | "system" => cfg.settings.theme = v,
            _ => return Err(format!("无效的主题: {v}")),
        }
    }
    if let Some(v) = settings.log_level {
        match crate::applog::parse_level(&v) {
            Some(level) => {
                cfg.settings.log_level = v.trim().to_ascii_lowercase();
                crate::applog::set_level(level);
                crate::log_info!("日志等级已切换为 {}", level.as_str());
            }
            None => return Err(format!("无效的日志等级: {v}")),
        }
    }
    if let Some(v) = settings.skill_repos {
        cfg.settings.skill_repos = v
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
    }
    if let Some(v) = settings.plugin_sources {
        cfg.settings.plugin_sources = sanitize_plugin_sources(v);
    }
    if let Some(v) = settings.plugin_update_channel {
        match crate::plugins::UpdateChannel::parse(&v) {
            Some(channel) => {
                cfg.settings.plugin_update_channel = match channel {
                    crate::plugins::UpdateChannel::Release => "release",
                    crate::plugins::UpdateChannel::Beta => "beta",
                }
                .to_string()
            }
            None => return Err(format!("无效的插件更新渠道: {v}")),
        }
    }
    if let Some(v) = settings.proxy_enabled {
        cfg.settings.proxy_enabled = v;
    }
    if let Some(v) = settings.proxy_url {
        let v = v.trim().trim_end_matches('/').to_string();
        if !v.is_empty() {
            cfg.settings.proxy_url = v;
        }
    }
    if let Some(v) = settings.proxy_port {
        cfg.settings.proxy_port = v;
    }
    if let Some(v) = settings.proxy_username {
        cfg.settings.proxy_username = v;
    }
    if settings.proxy_password.is_some()
        || cfg.settings.proxy_url != guard.settings.proxy_url
        || cfg.settings.proxy_port != guard.settings.proxy_port
    {
        crate::proxy::validate_address(&cfg.settings.proxy_url, cfg.settings.proxy_port)?;
    }
    if let Some(v) = settings.no_proxy {
        cfg.settings.no_proxy = v.trim().to_string();
    }
    if let Some(v) = settings.proxy_apply_dsh {
        cfg.settings.proxy_apply_dsh = v;
    }
    if let Some(v) = settings.update_channel {
        match v.trim().to_ascii_lowercase().as_str() {
            channel @ ("dev" | "release") => cfg.settings.update_channel = channel.to_string(),
            _ => return Err(format!("无效的更新渠道: {v}")),
        }
    }
    if let Some(v) = settings.silent_autostart {
        cfg.settings.silent_autostart = v;
    }
    if let Some(v) = settings.autostart_open_windows {
        cfg.settings.autostart_open_windows = v;
    }
    if let Some(v) = settings.autostart_instances {
        // Only instances that still exist may be launched at startup; a stale
        // id would otherwise turn every boot into a failed launch.
        let known: std::collections::BTreeSet<&str> =
            cfg.instances.iter().map(|i| i.id.as_str()).collect();
        cfg.settings.autostart_instances = v
            .into_iter()
            .filter(|a| known.contains(a.instance_id.as_str()))
            .map(|a| crate::config::AutostartInstance {
                instance_id: a.instance_id,
                profile: a
                    .profile
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty()),
            })
            .collect();
    }
    crate::proxy::with_password(
        "launcher",
        &cfg.settings.proxy_url,
        cfg.settings.proxy_port,
        &cfg.settings.proxy_username,
        settings.proxy_password.as_deref(),
        || save_state(&state, &cfg),
    )?;
    crate::proxy::sync_from_settings(&cfg.settings);
    let out = cfg.settings.clone();
    *guard = cfg;
    drop(guard);
    // Turning per-instance trays off must retract the live icons immediately
    // (and turning them on must create them) rather than at the next restart.
    // Spawning the serialized sync rather than removing trays inline also
    // closes a race with an in-flight sync that already read the old value.
    if settings.per_instance_tray.is_some() || settings.notification_tray.is_some() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::tray::sync_tray_icons(&app).await;
        });
    }
    crate::log_debug!("设置已更新并保存");
    Ok(out)
}

// ---------------------------------------------------------------------------
// External links / directories
// ---------------------------------------------------------------------------

/// Opens an http(s) URL in the system browser. The Tauri webview ignores
/// `target="_blank"` anchors, so external links must go through here.
#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    let url = url.trim().to_string();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("仅允许打开 http(s) 链接: {url}"));
    }
    crate::log_info!("在系统浏览器打开 {url}");
    open::that(&url).map_err(|e| format!("打开链接失败: {e}"))
}

/// Opens the file manager at a log file with the file selected (Windows
/// Explorer, macOS Finder). Falls back to opening the file itself on other
/// platforms. Returns the resolved log path so the UI can show it.
fn reveal_log_file(
    _app: &tauri::AppHandle,
    log_path: std::path::PathBuf,
) -> Result<String, String> {
    let path_str = log_path.to_string_lossy().to_string();
    if log_path.exists() {
        crate::log_info!("在文件管理器中定位日志文件 {path_str}");
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("explorer.exe")
                .arg(format!("/select,{}", log_path.display()))
                .creation_flags(0x0800_0000)
                .spawn()
                .and_then(|mut c| c.wait());
            if status.is_ok() {
                return Ok(path_str);
            }
            crate::log_warn!("explorer /select 失败，改用默认打开方式");
        }
        #[cfg(target_os = "macos")]
        {
            let status = std::process::Command::new("open")
                .arg("-R")
                .arg(&log_path)
                .spawn()
                .and_then(|mut c| c.wait());
            if status.is_ok() {
                return Ok(path_str);
            }
            crate::log_warn!("open -R 失败，改用默认打开方式");
        }
        // Fallback: open the file with its default application. This also
        // covers Linux (no built-in file-selection reveal).
        open::that(&log_path).map_err(|e| format!("打开日志文件失败: {e}"))?;
        Ok(path_str)
    } else {
        // The log file does not exist yet: open the log directory instead.
        let dir = log_path
            .parent()
            .map(|d| d.to_path_buf())
            .unwrap_or_default();
        crate::log_info!("日志文件不存在，打开日志目录 {}", dir.display());
        open::that(&dir).map_err(|e| format!("打开日志目录失败: {e}"))?;
        Ok(dir.to_string_lossy().to_string())
    }
}

/// Opens the launcher's own data directory (config, homes, logs, …).
#[tauri::command]
pub fn open_launcher_directory(state: State<'_, AppState>) -> Result<String, String> {
    let dir = state.data_dir.clone();
    if !dir.is_dir() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
    }
    crate::log_info!("在文件管理器中打开启动器数据目录 {}", dir.display());
    open::that(&dir).map_err(|e| format!("打开目录失败: {e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

/// Reveals the launcher runtime log (`<data_dir>/logs/latest.log`) in the
/// file manager with the file selected, creating the directory when needed.
#[tauri::command]
pub fn open_launcher_log(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let log_dir = state.data_dir.join("logs");
    std::fs::create_dir_all(&log_dir).map_err(|e| format!("创建日志目录失败: {e}"))?;
    reveal_log_file(&app, log_dir.join("latest.log"))
}

/// Reveals one instance's runtime log (`<data_dir>/logs/<instance_id>.log`)
/// in the file manager with the file selected.
#[tauri::command]
pub fn open_instance_log(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<String, String> {
    {
        let cfg = state.config.lock().unwrap();
        if !cfg.instances.iter().any(|i| i.id == instance_id) {
            return Err("实例不存在".to_string());
        }
    }
    let log_dir = state.data_dir.join("logs");
    std::fs::create_dir_all(&log_dir).map_err(|e| format!("创建日志目录失败: {e}"))?;
    reveal_log_file(&app, log_dir.join(format!("{instance_id}.log")))
}

/// Reads the tail of one instance's runtime log
/// (`<data_dir>/logs/<instance_id>.log`) so a startup failure can be shown
/// with its error detail instead of hammering `open_instance_log` (issue
/// #30). Missing files yield an empty list, never an error.
#[tauri::command]
pub fn read_instance_log_tail(
    state: State<'_, AppState>,
    instance_id: String,
    max_lines: Option<usize>,
) -> Result<Vec<String>, String> {
    {
        let cfg = state.config.lock().unwrap();
        if !cfg.instances.iter().any(|i| i.id == instance_id) {
            return Err("实例不存在".to_string());
        }
    }
    let log_path = state
        .data_dir
        .join("logs")
        .join(format!("{instance_id}.log"));
    Ok(read_tail(&log_path, max_lines.unwrap_or(30).min(200)))
}

/// Copies one instance's runtime log to a user-chosen path (issue #64 crash
/// dialog: "导出日志文件"). Returns the written path.
#[tauri::command(rename_all = "snake_case")]
pub fn export_instance_log(
    state: State<'_, AppState>,
    instance_id: String,
    target: String,
) -> Result<String, String> {
    {
        let cfg = state.config.lock().unwrap();
        if !cfg.instances.iter().any(|i| i.id == instance_id) {
            return Err("实例不存在".to_string());
        }
    }
    let src = state
        .data_dir
        .join("logs")
        .join(format!("{instance_id}.log"));
    if !src.is_file() {
        return Err("日志文件不存在（实例可能尚未产生日志）".to_string());
    }
    let dest = target.trim();
    if dest.is_empty() {
        return Err("未选择导出路径".to_string());
    }
    export_redacted_log(&src, std::path::Path::new(dest))
        .map_err(|e| format!("导出日志失败: {e}"))?;
    crate::log_info!("已导出实例 {instance_id} 日志到 {dest}");
    Ok(dest.to_string())
}

fn export_redacted_log(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    use std::io::{BufRead, BufReader, BufWriter, Write};
    let source = std::fs::File::open(src)?;
    if dest.exists() && src.canonicalize()? == dest.canonicalize()? {
        return Err(std::io::Error::other("请选择与原日志不同的导出路径"));
    }
    let temp = dest.with_file_name(format!(".dsh-log-{}.tmp", uuid::Uuid::new_v4()));
    let mut writer = BufWriter::new(std::fs::File::create_new(&temp)?);
    let result = (|| {
        let mut reader = BufReader::new(source);
        let mut line = String::new();
        while reader.read_line(&mut line)? > 0 {
            writer.write_all(crate::web_launch::redact_tokens(&line).as_bytes())?;
            line.clear();
        }
        writer.flush()?;
        drop(writer);
        std::fs::rename(&temp, dest)
    })();
    if result.is_err() {
        if let Err(error) = std::fs::remove_file(&temp) {
            crate::log_warn!("清理临时导出日志失败: {error}");
        }
    }
    result
}

/// Heuristic crash-suspect guess (issue #64): scans the tail of the crashed
/// instance's runtime log for mentions of its installed plugins (package name
/// or declared entry id, issue #62 ids included); the plugin named in the
/// LAST matching line is the suspect, because a fatal error usually surfaces
/// at the end of the log. `None` when nothing matches — the dialog then shows
/// no hint at all rather than making a wild accusation.
#[tauri::command(rename_all = "snake_case")]
pub async fn guess_crash_plugin(
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<Option<String>, String> {
    let (home, profile) = {
        let cfg = state.config.lock().unwrap();
        let inst = cfg
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| "实例不存在".to_string())?;
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .map(crate::wsl::home_fs_path)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        let profile = inst
            .last_profile
            .clone()
            .or_else(|| inst.default_profile.clone())
            .unwrap_or_else(|| "web".to_string());
        (home, profile)
    };
    let log_path = state
        .data_dir
        .join("logs")
        .join(format!("{instance_id}.log"));
    // Candidate tokens + the whole log tail read live on the blocking pool:
    // the profile may sit behind \\wsl$\ (issue #49 G3).
    crate::wsl::run_blocking(move || {
        let dir = crate::plugins::profile_dir_pub(&home, &profile);
        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        if let Ok(raw) = std::fs::read_to_string(dir.join("package.json")) {
            if let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(deps) = pkg.get("dependencies").and_then(|d| d.as_object()) {
                    for name in deps.keys() {
                        if name.starts_with("@deepseek-ai/") {
                            continue;
                        }
                        candidates
                            .push((name.clone(), crate::plugins::package_entry_ids(&dir, name)));
                    }
                }
            }
        }
        let tail = read_tail(&log_path, 200);
        Ok(suspect_from_tail(&tail, &candidates))
    })
    .await?
}

/// Pure suspect heuristic: the last log line that mentions a candidate's
/// package name or one of its entry ids wins. Tokens shorter than 6 chars are
/// ignored (e.g. an entry id like `permission` matches too much prose).
fn suspect_from_tail(tail: &[String], candidates: &[(String, Vec<String>)]) -> Option<String> {
    let mut suspect: Option<&str> = None;
    for line in tail {
        for (package, entry_ids) in candidates {
            let mentioned = package.len() >= 6 && line.contains(package.as_str())
                || entry_ids
                    .iter()
                    .any(|id| id.len() >= 6 && line.contains(id.as_str()));
            if mentioned {
                suspect = Some(package.as_str());
            }
        }
    }
    suspect.map(|s| s.to_string())
}

/// Reads the last `n` lines of `path`, bounding the read to the final 64 KiB
/// so a multi-megabyte log does not get slurped in just to show its tail.
fn read_tail(path: &std::path::Path, n: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }
    let chunk = len.min(64 * 1024);
    let mut buf = vec![0u8; chunk as usize];
    if file.seek(SeekFrom::End(-(chunk as i64))).is_err() || file.read_exact(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    // A trailing newline produces an empty final line; drop it so the tail
    // ends at the last real line.
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|line| crate::web_launch::redact_tokens(line).into_owned())
        .collect()
}

/// Opens the DSH_HOME directory of one instance in the file manager.
#[tauri::command]
pub async fn open_instance_directory(
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<String, String> {
    let (home, wsl) = {
        let cfg = state.config.lock().unwrap();
        let inst = cfg
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| "实例不存在".to_string())?;
        let h = cfg
            .homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        (h.path.clone(), h.wsl.clone())
    };
    // WSL home (issue #19): open the distro's \\wsl$\ UNC share instead.
    // Ensure the distro is running first so the share is reachable.
    if let Some(distro) = wsl {
        crate::wsl::ensure_distro_running(&state, &distro).await?;
        let unc = crate::wsl::unc_path(&distro, &home.to_string_lossy());
        crate::log_info!(
            "在文件管理器中打开实例 {instance_id} 的 WSL DSH_HOME {}",
            unc.display()
        );
        open::that(&unc).map_err(|e| format!("打开目录失败: {e}"))?;
        return Ok(unc.to_string_lossy().to_string());
    }
    if !home.is_dir() {
        std::fs::create_dir_all(&home).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    crate::log_info!(
        "在文件管理器中打开实例 {} 的 DSH_HOME {}",
        instance_id,
        home.display()
    );
    open::that(&home).map_err(|e| format!("打开目录失败: {e}"))?;
    Ok(home.to_string_lossy().to_string())
}

// ---------------------------------------------------------------------------
// AGENTS.md editor (issue #57)
// ---------------------------------------------------------------------------

/// Resolves a home id to the filesystem path Windows APIs use (`\\wsl$\…`
/// for WSL homes).
fn home_fs_of(state: &AppState, home_id: &str) -> Result<std::path::PathBuf, String> {
    state
        .config
        .lock()
        .unwrap()
        .homes
        .iter()
        .find(|h| h.id == home_id)
        .map(crate::wsl::home_fs_path)
        .ok_or_else(|| "DSH_HOME 不存在".to_string())
}

/// Reads `<home>/AGENTS.md` for the AGENTS.md editor tab; a missing file
/// reads as an empty document.
#[tauri::command(rename_all = "snake_case")]
pub async fn read_agents_md(state: State<'_, AppState>, home_id: String) -> Result<String, String> {
    let fs = home_fs_of(&state, &home_id)?;
    // UNC round trips for WSL homes go to the blocking pool (issue #49 G3).
    crate::wsl::run_blocking(move || {
        let path = fs.join("AGENTS.md");
        match std::fs::read_to_string(&path) {
            Ok(content) => Ok(content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(format!("读取 AGENTS.md 失败: {e}")),
        }
    })
    .await?
}

/// Writes `<home>/AGENTS.md`, creating the home directory when missing.
#[tauri::command(rename_all = "snake_case")]
pub async fn write_agents_md(
    state: State<'_, AppState>,
    home_id: String,
    content: String,
) -> Result<(), String> {
    let _packforge = crate::modpack::v6::guard_home_id(&state, &home_id)?;
    let fs = home_fs_of(&state, &home_id)?;
    crate::wsl::run_blocking(move || {
        if !fs.is_dir() {
            std::fs::create_dir_all(&fs).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        std::fs::write(fs.join("AGENTS.md"), content)
            .map_err(|e| format!("写入 AGENTS.md 失败: {e}"))
    })
    .await?
}

// ---------------------------------------------------------------------------
// Launch shortcut (issue #9)
// ---------------------------------------------------------------------------

/// Percent-encodes one URI query value (non-ASCII and reserved chars).
fn uri_encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Default shortcut icon when the instance has none (bundled launcher icon).
const DEFAULT_ICON_PNG: &[u8] = include_bytes!("../icons/128x128.png");

/// Refresh existing default icons without changing the paths used by .url files.
#[cfg(windows)]
pub(crate) fn refresh_default_shortcut_icons(
    data_dir: &std::path::Path,
    instances: &[DshInstance],
) {
    use std::{fs, io::Write};

    let directory = data_dir.join("icons");
    if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    let ico = match crate::icons::png_to_ico_bytes(DEFAULT_ICON_PNG) {
        Ok(ico) => ico,
        Err(error) => {
            crate::log_warn!("生成默认快捷方式图标失败: {error}");
            return;
        }
    };

    for instance in instances.iter().filter(|instance| instance.icon.is_none()) {
        let id = &instance.id;
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            continue;
        }
        let path = directory.join(format!("shortcut-{id}.ico"));
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file()
            || (metadata.len() == ico.len() as u64
                && fs::read(&path).is_ok_and(|cached| cached == ico))
        {
            continue;
        }

        let temporary = directory.join(format!(".dsh-shortcut-{}.tmp", uuid::Uuid::new_v4()));
        let result = fs::File::create_new(&temporary).and_then(|mut file| {
            let written = file.write_all(&ico);
            drop(file);
            let replaced = written.and_then(|()| fs::rename(&temporary, &path));
            if replaced.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            replaced
        });
        if let Err(error) = result {
            crate::log_warn!("更新实例 {id} 的快捷方式图标失败: {error}");
        }
    }
}

/// Writes a Windows Internet Shortcut (.url) that launches an instance via
/// `dsh-launcher://launch?instance=<name>&profile=<profile>`. The shortcut
/// icon is the instance icon converted to .ico (Windows shortcuts only accept
/// ICO); with no icon the launcher icon is used instead (issue #14).
#[tauri::command]
pub async fn create_launch_shortcut(
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
    dest_path: String,
) -> Result<(), String> {
    let (name, icon, home) = {
        let cfg = state.config.lock().unwrap();
        let inst = cfg
            .instances
            .iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| "实例不存在".to_string())?;
        let home = cfg
            .homes
            .iter()
            .find(|h| h.id == inst.home_id)
            .map(crate::wsl::home_fs_path)
            .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
        (inst.name.clone(), inst.icon.clone(), home)
    };

    let url = format!(
        "dsh-launcher://launch?instance={}&profile={}",
        uri_encode(&name),
        uri_encode(profile.trim()),
    );

    // Resolve the icon as PNG bytes: local file → remote URL → launcher
    // default. Then convert to ICO — Windows .url shortcuts ignore PNG icons.
    let icon_png: Vec<u8> = match icon.as_deref() {
        Some("local") => std::fs::read(crate::icons::local_icon_path(&home, &instance_id))
            .unwrap_or_else(|_| DEFAULT_ICON_PNG.to_vec()),
        Some(remote) if remote.starts_with("https://") || remote.starts_with("http://") => {
            crate::icons::fetch_square_icon_png(remote)
                .await
                .unwrap_or_else(|_| DEFAULT_ICON_PNG.to_vec())
        }
        _ => DEFAULT_ICON_PNG.to_vec(),
    };
    let icon_file = match crate::icons::png_to_ico_bytes(&icon_png) {
        Ok(ico) => {
            let dir = state.data_dir.join("icons");
            std::fs::create_dir_all(&dir).ok();
            let ico_path = dir.join(format!("shortcut-{instance_id}.ico"));
            std::fs::write(&ico_path, ico)
                .map(|_| ico_path)
                .map_err(|e| format!("写入 ICO 图标失败: {e}"))?
        }
        Err(_) => std::env::current_exe().map_err(|e| format!("获取启动器路径失败: {e}"))?,
    };
    let content = format!(
        "[InternetShortcut]\r\nURL={url}\r\nIconFile={}\r\nIconIndex=0\r\n",
        icon_file.display()
    );
    let dest = std::path::PathBuf::from(dest_path.trim());
    if dest.as_os_str().is_empty() {
        return Err("保存路径不能为空".to_string());
    }
    std::fs::write(&dest, content).map_err(|e| format!("写入快捷方式失败: {e}"))?;
    crate::log_info!("已创建启动快捷方式 {}", dest.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// News feed
// ---------------------------------------------------------------------------

/// Maximum accepted news payload (2 MiB).
const NEWS_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Fetches the raw news content from an http(s) URL or a local .md/.html
/// file path. Rendering and XSS sanitizing happen on the frontend.
#[tauri::command]
pub async fn fetch_news(source: String) -> Result<String, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("新闻来源不能为空".to_string());
    }

    if source.starts_with("http://") || source.starts_with("https://") {
        let client = crate::proxy::apply(reqwest::Client::builder())?
            .timeout(std::time::Duration::from_secs(15))
            .user_agent("dsh-launcher")
            .build()
            .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;
        let resp = client
            .get(source)
            .send()
            .await
            .map_err(|e| format!("请求新闻源失败: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("新闻源返回 HTTP {status}"));
        }
        if let Some(len) = resp.content_length() {
            if len > NEWS_MAX_BYTES {
                return Err("新闻内容超过 2 MiB，已拒绝".to_string());
            }
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("读取新闻内容失败: {e}"))?;
        if bytes.len() as u64 > NEWS_MAX_BYTES {
            return Err("新闻内容超过 2 MiB，已拒绝".to_string());
        }
        Ok(String::from_utf8_lossy(&bytes).to_string())
    } else {
        let path = std::path::PathBuf::from(source);
        let meta = std::fs::metadata(&path).map_err(|e| format!("读取新闻文件失败: {e}"))?;
        if !meta.is_file() {
            return Err("新闻来源不是文件".to_string());
        }
        if meta.len() > NEWS_MAX_BYTES {
            return Err("新闻内容超过 2 MiB，已拒绝".to_string());
        }
        std::fs::read_to_string(&path).map_err(|e| format!("读取新闻文件失败: {e}"))
    }
}

// ---------------------------------------------------------------------------

pub(crate) fn save_state(
    state: &State<'_, AppState>,
    cfg: &crate::config::Config,
) -> Result<(), String> {
    crate::config::save_config(&state.config_path, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspect_from_tail_last_mention_wins() {
        let candidates = vec![
            ("dsh-cost-meter".to_string(), vec!["cost-meter".to_string()]),
            (
                "@dsh-plugin/dsh-thought-buddy".to_string(),
                vec!["thought-buddy".to_string()],
            ),
        ];
        let tail = vec![
            "[info] loaded dsh-cost-meter".to_string(),
            "[error] plugin thought-buddy panicked: boom".to_string(),
        ];
        // The culprit surfaces at the end of the log: thought-buddy's entry
        // id is mentioned last, so its PACKAGE name is reported.
        assert_eq!(
            suspect_from_tail(&tail, &candidates).as_deref(),
            Some("@dsh-plugin/dsh-thought-buddy")
        );
    }

    #[test]
    fn suspect_from_tail_ignores_short_tokens_and_no_match() {
        let candidates = vec![
            ("a".to_string(), vec!["soul".to_string()]),
            ("dsh-soul-md".to_string(), vec!["soul".to_string()]),
        ];
        // Short tokens (< 6 chars) never match, even when present verbatim.
        let tail = vec!["error in soul module".to_string()];
        assert_eq!(suspect_from_tail(&tail, &candidates), None);
        assert_eq!(suspect_from_tail(&[], &candidates), None);
        let tail = vec!["totally unrelated output".to_string()];
        let candidates = vec![("dsh-cost-meter".to_string(), vec!["cost-meter".to_string()])];
        assert_eq!(suspect_from_tail(&tail, &candidates), None);
    }

    /// Creates a directory link without requiring privileges: a junction on
    /// Windows (via `mklink /J`), a symlink elsewhere. Returns false when the
    /// platform refuses, so tests can skip gracefully.
    fn make_dir_link(target: &std::path::Path, link: &std::path::Path) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .creation_flags(0x0800_0000)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    fn unique_temp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dsh-copy-test-{tag}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn copy_dir_recursive_dereferences_links() {
        let root = unique_temp("deref");
        let store_pkg = root.join("store").join("pkg");
        std::fs::create_dir_all(&store_pkg).unwrap();
        std::fs::write(store_pkg.join("index.js"), "hello").unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        if !make_dir_link(&store_pkg, &src.join("pkg")) {
            eprintln!("skipping: cannot create directory links on this platform");
            return;
        }

        let dst = root.join("dst");
        copy_dir_recursive(&src, &dst).unwrap();
        let copied = dst.join("pkg").join("index.js");
        assert!(copied.is_file(), "link target content must be copied");
        assert_eq!(std::fs::read_to_string(copied).unwrap(), "hello");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_dir_recursive_skips_missing_link_targets() {
        let root = unique_temp("dangling");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("real.txt"), "x").unwrap();
        if !make_dir_link(&root.join("does-not-exist"), &src.join("broken")) {
            eprintln!("skipping: cannot create directory links on this platform");
            return;
        }

        let dst = root.join("dst");
        copy_dir_recursive(&src, &dst).unwrap();
        assert!(dst.join("real.txt").is_file());
        assert!(!dst.join("broken").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_progress_preserves_dir_links() {
        let root = unique_temp("preserve");
        let store_pkg = root.join("store").join("pkg");
        std::fs::create_dir_all(&store_pkg).unwrap();
        std::fs::write(store_pkg.join("index.js"), "hello").unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/real.txt"), "x").unwrap();
        if !make_dir_link(&store_pkg, &src.join("pkg")) {
            eprintln!("skipping: cannot create directory links on this platform");
            return;
        }

        let dst = root.join("dst");
        let copied = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = copied.clone();
        copy_dir_recursive_progress(&src, &dst, &move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
        .unwrap();

        // The link must be recreated as a link, not expanded into content.
        let link = dst.join("pkg");
        assert!(
            entry_is_dir_link(&link),
            "preserved copy must recreate the dir link"
        );
        // The recreated link still resolves to the shared target.
        assert_eq!(
            std::fs::read_to_string(link.join("index.js")).unwrap(),
            "hello"
        );
        // Counted: 1 real file + 1 link. The count matches the tick total.
        assert_eq!(copied.load(std::sync::atomic::Ordering::Relaxed), 2);
        let total = count_tree_entries(&src, &|| {});
        assert_eq!(total, 2);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_tail_returns_empty_for_missing_or_empty_files() {
        let root = unique_temp("tail");
        std::fs::create_dir_all(&root).unwrap();
        assert!(read_tail(&root.join("missing.log"), 10).is_empty());
        let empty = root.join("empty.log");
        std::fs::write(&empty, "").unwrap();
        assert!(read_tail(&empty, 10).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_tail_keeps_last_n_lines_and_drops_trailing_newline() {
        let root = unique_temp("tail");
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("a.log");
        std::fs::write(&log, "l1\nl2\nl3\nl4\n").unwrap();
        assert_eq!(read_tail(&log, 2), vec!["l3".to_string(), "l4".to_string()]);
        // Fewer lines than requested returns everything.
        assert_eq!(
            read_tail(&log, 10),
            vec![
                "l1".to_string(),
                "l2".to_string(),
                "l3".to_string(),
                "l4".to_string()
            ]
        );
        // No trailing newline still works.
        std::fs::write(&log, "x\ny").unwrap();
        assert_eq!(read_tail(&log, 5), vec!["x".to_string(), "y".to_string()]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_tail_bounds_large_files_to_the_last_64kib() {
        let root = unique_temp("tail");
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("big.log");
        // 3000 lines × ~40 bytes ≈ 120 KiB — beyond the 64 KiB window.
        let body: String = (0..3000)
            .map(|i| format!("line-{i:04}-padding-padding-pad\n"))
            .collect();
        std::fs::write(&log, body).unwrap();
        let tail = read_tail(&log, 3);
        assert_eq!(tail.len(), 3);
        assert!(
            tail.last().unwrap().starts_with("line-2999"),
            "tail: {tail:?}"
        );
        assert!(
            tail.first().unwrap().starts_with("line-2997"),
            "tail: {tail:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // --- issue #97: TUI working directory normalization ---------------------

    #[test]
    fn normalize_tui_cwd_empty_means_dsh_home() {
        for raw in [
            None,
            Some(String::new()),
            Some("   ".to_string()),
            Some("\t\n ".to_string()),
        ] {
            assert_eq!(normalize_tui_cwd(raw.clone(), None).unwrap(), None);
            assert_eq!(normalize_tui_cwd(raw, Some("Debian")).unwrap(), None);
        }
    }

    #[test]
    fn normalize_tui_cwd_rejects_missing_and_non_directory() {
        let root = unique_temp("tui-cwd");
        std::fs::create_dir_all(&root).unwrap();

        let missing = root.join("nope");
        let err = normalize_tui_cwd(Some(missing.to_string_lossy().to_string()), None).unwrap_err();
        assert!(err.contains("目录不存在"), "unexpected error: {err}");

        let file = root.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        let err = normalize_tui_cwd(Some(file.to_string_lossy().to_string()), None).unwrap_err();
        assert!(err.contains("不是目录"), "unexpected error: {err}");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn normalize_tui_cwd_stores_absolute_path_without_verbatim_prefix() {
        let root = unique_temp("tui-cwd-abs");
        std::fs::create_dir_all(&root).unwrap();

        let stored = normalize_tui_cwd(Some(format!("  {}  ", root.display())), None)
            .unwrap()
            .expect("a real directory must be stored");
        assert!(
            std::path::Path::new(&stored).is_absolute(),
            "stored path must be absolute: {stored}"
        );
        assert_eq!(stored, root.to_string_lossy());
        // Issue #97 review: the Windows verbatim prefix must never be stored.
        // It would put the TUI session in a different workspace bucket than
        // the plain path, and would show up in the success toast.
        assert!(
            !stored.contains(r#"\\?\"#),
            "stored path must not carry a verbatim prefix: {stored}"
        );
        // The same verbatim prefix pasted by hand is stripped at save time.
        let verbatim = format!(r"\\?\{}", root.display());
        let stored = normalize_tui_cwd(Some(verbatim), None).unwrap().unwrap();
        assert_eq!(stored, root.to_string_lossy());

        // A relative path hand-typed by the user is made absolute. The
        // directory has to live under the *current* directory for the
        // relative form to resolve: %TEMP% is on another drive in CI/Windows,
        // and a strip_prefix() there never matches (issue #97 review).
        let cwd = std::env::current_dir().expect("cargo test always has a cwd");
        let rel_name = format!("dsh-tui-cwd-rel-{}", uuid::Uuid::new_v4());
        let rel_dir = cwd.join(&rel_name);
        std::fs::create_dir_all(&rel_dir).unwrap();
        let stored_rel = normalize_tui_cwd(Some(rel_name.clone()), None)
            .unwrap()
            .expect("the relative temp dir exists");
        assert_eq!(
            std::path::Path::new(&stored_rel),
            rel_dir.as_path(),
            "a relative path must be stored as an absolute one under the cwd"
        );
        std::fs::remove_dir_all(&rel_dir).ok();

        std::fs::remove_dir_all(&root).ok();
    }

    /// Issue #97 review (blocker 2): a WSL instance stores the *Linux* path
    /// inside its own distro — a Windows `exists()` probe can never validate
    /// that, so the value must pass through untouched.
    #[test]
    fn normalize_tui_cwd_keeps_wsl_linux_paths() {
        assert_eq!(
            normalize_tui_cwd(Some("/home/u/proj".to_string()), Some("Debian")).unwrap(),
            Some("/home/u/proj".to_string())
        );
        assert_eq!(
            normalize_tui_cwd(
                Some(r"\\wsl$\Debian\home\u\proj".to_string()),
                Some("Debian")
            )
            .unwrap(),
            Some("/home/u/proj".to_string())
        );
        // A Linux path on a *local* instance is a mistake, not a relative
        // path: report it instead of silently resolving it under the cwd.
        // POSIX hosts are excluded: there "/home/u/proj" is an ordinary
        // absolute path (that is the CI Linux runner's own layout).
        #[cfg(windows)]
        {
            let err = normalize_tui_cwd(Some("/home/u/proj".to_string()), None).unwrap_err();
            assert!(err.contains("Windows 路径"), "unexpected error: {err}");
        }
    }
}
