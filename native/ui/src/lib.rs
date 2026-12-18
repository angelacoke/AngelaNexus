//! AngelaNexus 定版界面入口（Slint）。
//!
//! 四页（首页/代理/订阅/设置）+ 底栏、十二生肖深色主题（默认猴 ·
//! 橄榄）。真实管线已接：
//! - 订阅页粘贴订阅内容/分享链接/节点行（多行），经本地转换解析器
//!   （nexus-import）解析为节点；裸订阅 URL 明示未接抓取，不假装成功。
//! - 节点持久化到应用私有目录 `nodes.json`，设置（托管脚本/本地转换
//!   开关、主题、手动选中节点）持久化到 `settings.json`，重启恢复。
//! - 本地转换关时只接受 Clash YAML；托管脚本开时连接前对生成配置
//!   跑 nexus-script 覆写，失败 fail-closed，不回落未变换配置。
//! - 连接：有导入节点用解析器生成的真实配置拉起内核，无节点保留
//!   合成回环并明示。失败一律置回未连接，不闪退、不回落直连。
//!
//! 隐私：订阅内容与节点凭据只在本机界面、私有目录与内核配置之间
//! 流转，绝不写日志。

pub mod control;

slint::include_modules!();

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use nexus_import::Node;
use serde::{Deserialize, Serialize};

const SETTINGS_FILE: &str = "settings.json";
const NODES_FILE: &str = "nodes.json";
/// 本地转换关时唯一接受的格式 id（与解析器 format 口径一致）。
const CLASH_YAML_FORMAT: &str = "clashyaml";
const THEME_COUNT: i32 = 12;
const DEFAULT_THEME_INDEX: i32 = 8; // 猴 · 橄榄

/// 持久化设置：两个独立开关、主题、手动选中节点。
/// `selected_proxy = None` 表示未手动选，走自动优选。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub managed_script: bool,
    pub local_convert: bool,
    pub theme_index: i32,
    pub selected_proxy: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            managed_script: false,
            local_convert: true,
            theme_index: DEFAULT_THEME_INDEX,
            selected_proxy: None,
        }
    }
}

/// 节点落盘形态（与 nexus_import::Node 同字段；Node 只 Serialize，
/// 这里补 Deserialize 做重启恢复）。含凭据，只存应用私有目录。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredNode {
    name: String,
    protocol: String,
    server: String,
    port: u16,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl From<&Node> for StoredNode {
    fn from(n: &Node) -> Self {
        Self {
            name: n.name.clone(),
            protocol: n.protocol.clone(),
            server: n.server.clone(),
            port: n.port,
            fields: n.fields.clone(),
        }
    }
}

impl From<StoredNode> for Node {
    fn from(n: StoredNode) -> Self {
        Node {
            name: n.name,
            protocol: n.protocol,
            server: n.server,
            port: n.port,
            fields: n.fields,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredNodes {
    version: u32,
    format: String,
    nodes: Vec<StoredNode>,
}

/// 界面运行期状态：设置 + 当前导入节点。回调间共享，锁只护短临界区
/// （解析、脚本变换、内核启停都在锁外）。
struct AppState {
    settings: Settings,
    nodes: Vec<Node>,
    nodes_format: Option<String>,
}

/// 界面运行期上下文：数据目录（应用私有目录）与内核句柄。
pub struct UiContext {
    pub data_dir: PathBuf,
    pub kernel: Arc<Mutex<control::KernelHandle>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 原子写：先写临时文件再改名，避免中途断电留半截 JSON。
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

fn load_settings(data_dir: &Path) -> Settings {
    std::fs::read_to_string(data_dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_settings(data_dir: &Path, settings: &Settings) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic(&data_dir.join(SETTINGS_FILE), &text)
}

fn load_nodes(data_dir: &Path) -> (Vec<Node>, Option<String>) {
    let parsed = std::fs::read_to_string(data_dir.join(NODES_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<StoredNodes>(&text).ok());
    match parsed {
        Some(stored) if !stored.nodes.is_empty() => (
            stored.nodes.into_iter().map(Node::from).collect(),
            Some(stored.format),
        ),
        _ => (Vec::new(), None),
    }
}

fn save_nodes(data_dir: &Path, format: &str, nodes: &[Node]) -> std::io::Result<()> {
    let stored = StoredNodes {
        version: 1,
        format: format.to_string(),
        nodes: nodes.iter().map(StoredNode::from).collect(),
    };
    let text = serde_json::to_string(&stored)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic(&data_dir.join(NODES_FILE), &text)
}

/// 裸订阅 URL 判定：整段输入是单个 http(s) URL、无 userinfo、
/// 无 fragment——这是订阅地址不是节点链接。URL 抓取未接，调用方
/// 明示请粘贴订阅内容，绝不假装导入成功。带 userinfo/fragment 的
/// http(s) 节点链接与多行混排不在此列，交解析器处理。
pub fn is_bare_subscription_url(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
    else {
        return false;
    };
    if t.contains('#') {
        return false;
    }
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@')
}

/// 本地转换开关的导入门：关时只接受 Clash YAML，其它格式明示拒绝
/// （不导入、不覆盖已有节点）。
pub fn import_gate(local_convert: bool, format: &str) -> Result<(), String> {
    if local_convert || format == CLASH_YAML_FORMAT {
        Ok(())
    } else {
        Err(format!(
            "本地转换已关：只接受 Clash YAML，当前格式 {format}，未导入"
        ))
    }
}

/// 托管脚本变换后把控制面钉回本机口径：脚本管分流与覆写，但混合
/// 端口、回环绑定与控制接口（探活/选节点依赖）不许被脚本改走或
/// 丢掉。顶层同名键先剥掉再统一追加。
pub fn ensure_control_plane(yaml: &str, secret: &str) -> String {
    const KEYS: [&str; 5] = [
        "mixed-port",
        "allow-lan",
        "bind-address",
        "external-controller",
        "secret",
    ];
    let mut out = String::with_capacity(yaml.len() + 160);
    for line in yaml.lines() {
        let top_level = !line.starts_with(|c: char| c.is_whitespace());
        if top_level {
            if let Some((key, _)) = line.split_once(':') {
                if KEYS.contains(&key.trim()) {
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&format!(
        "mixed-port: {}\nallow-lan: false\nbind-address: \"127.0.0.1\"\nexternal-controller: 127.0.0.1:{}\nsecret: \"{secret}\"\n",
        control::MIXED_PORT,
        control::CONTROLLER_PORT
    ));
    out
}

/// 托管脚本开关真接管线：开时连接前对生成配置跑覆写脚本；失败
/// 返回 Err，调用方 fail-closed 明示，绝不回落未变换配置。
pub fn apply_managed_script(
    managed_script_on: bool,
    yaml: String,
    secret: &str,
) -> Result<String, String> {
    if !managed_script_on {
        return Ok(yaml);
    }
    let transformed = nexus_script::ScriptEngine::new()
        .run_managed_yaml(&yaml)
        .map_err(|e| e.to_string())?;
    Ok(ensure_control_plane(&transformed, secret))
}

fn clamp_selected(selected: Option<usize>, node_count: usize) -> Option<usize> {
    selected.filter(|&i| i < node_count)
}

/// 把真实节点模型刷进界面。先设选中再设列表，避免列表缩短瞬间
/// 选中下标越界被绑定求值。
fn refresh_proxy_model(window: &MainWindow, nodes: &[Node], selected: Option<usize>) {
    window.set_selected_proxy(selected.map(|i| i as i32).unwrap_or(-1));
    let names: Vec<slint::SharedString> =
        nodes.iter().map(|n| n.name.as_str().into()).collect();
    let subtitles: Vec<slint::SharedString> = nodes
        .iter()
        .map(|n| format!("{} · {}:{}", n.protocol, n.server, n.port).into())
        .collect();
    window.set_proxy_names(slint::VecModel::from_slice(&names));
    window.set_proxy_subtitles(slint::VecModel::from_slice(&subtitles));
}

struct ImportOutcome {
    message: String,
    success: bool,
    /// 成功时带回新模型快照（节点名/副标题），供主线程刷新列表。
    model: Option<(Vec<Node>, Option<usize>)>,
}

/// 导入一整段粘贴内容。内容含凭据：不打日志，错误信息只回界面。
fn run_import(state: &Arc<Mutex<AppState>>, data_dir: &Path, text: &str) -> ImportOutcome {
    let fail = |message: String| ImportOutcome {
        message,
        success: false,
        model: None,
    };
    if text.trim().is_empty() {
        return fail("导入失败：内容为空，请粘贴订阅内容".to_string());
    }
    if is_bare_subscription_url(text) {
        return fail("URL 抓取未接，请粘贴订阅内容".to_string());
    }
    let local_convert = lock(state).settings.local_convert;
    let result = match nexus_import::parse_subscription(text) {
        Ok(r) => r,
        Err(e) => return fail(format!("导入失败：{e}")),
    };
    if let Err(msg) = import_gate(local_convert, &result.format) {
        return fail(msg);
    }
    if result.nodes.is_empty() {
        return fail(format!(
            "导入失败：格式 {} 未解析出节点（diagnostics {} 条），未导入",
            result.format,
            result.diagnostics.len()
        ));
    }
    let node_count = result.nodes.len();
    let diagnostics = result.diagnostics.len();
    let format = result.format.clone();
    let mut save_note = String::new();
    let model = {
        let mut st = lock(state);
        st.nodes = result.nodes;
        st.nodes_format = Some(format.clone());
        // 新订阅的手动选择从自动优选重新开始，旧下标不指向新节点。
        st.settings.selected_proxy = None;
        if save_nodes(data_dir, &format, &st.nodes).is_err()
            || save_settings(data_dir, &st.settings).is_err()
        {
            save_note = "（保存失败，重启不恢复）".to_string();
        }
        (st.nodes.clone(), st.settings.selected_proxy)
    };
    ImportOutcome {
        message: format!(
            "导入成功：格式 {format} · {node_count} 个节点 · diagnostics {diagnostics} 条{save_note}"
        ),
        success: true,
        model: Some(model),
    }
}

/// 构建主窗口并挂接回调。启动时从私有目录恢复设置与节点；
/// 连接/导入在后台线程跑，结果回主线程更新状态。
pub fn create_main_window(ctx: UiContext) -> Result<MainWindow, slint::PlatformError> {
    let data_dir = ctx.data_dir.clone();
    let mut settings = load_settings(&data_dir);
    settings.theme_index = settings.theme_index.clamp(0, THEME_COUNT - 1);
    let (nodes, nodes_format) = load_nodes(&data_dir);
    settings.selected_proxy = clamp_selected(settings.selected_proxy, nodes.len());
    let state = Arc::new(Mutex::new(AppState {
        settings,
        nodes,
        nodes_format,
    }));

    let window = MainWindow::new()?;
    {
        let st = lock(&state);
        window.set_theme_index(st.settings.theme_index);
        window.set_managed_script_on(st.settings.managed_script);
        window.set_local_convert_on(st.settings.local_convert);
        refresh_proxy_model(&window, &st.nodes, st.settings.selected_proxy);
        if st.nodes.is_empty() {
            window.set_status_line("暂无节点，请先导入".into());
        } else {
            window.set_status_line(format!("已恢复 {} 个节点 · 未连接", st.nodes.len()).into());
            if let Some(format) = &st.nodes_format {
                window.set_import_status(
                    format!("已恢复导入：格式 {format} · {} 个节点", st.nodes.len()).into(),
                );
            }
        }
    }

    // ---- 连接：真实节点配置 / 合成回环，托管脚本失败 fail-closed ----
    {
        let weak = window.as_weak();
        let kernel = ctx.kernel.clone();
        let state = state.clone();
        let data_dir = data_dir.clone();
        window.on_connect_clicked(move |want_connected| {
            let weak = weak.clone();
            let kernel = kernel.clone();
            let state = state.clone();
            let data_dir = data_dir.clone();
            std::thread::spawn(move || {
                let (connected, status) = if want_connected {
                    connect_once(&state, &kernel, &data_dir)
                } else {
                    lock(&kernel).stop();
                    let n = lock(&state).nodes.len();
                    let status = if n > 0 {
                        format!("未连接 · {n} 个节点已就绪")
                    } else {
                        "未连接 · 暂无节点，请先导入".to_string()
                    };
                    (false, status)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_connected(connected);
                        w.set_status_line(status.into());
                    }
                });
            });
        });
    }

    // ---- 导入：解析在后台线程，成功后刷新代理列表并清空输入 ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        let data_dir = data_dir.clone();
        window.on_import_subscription(move |text| {
            // 订阅内容含凭据：只进导入管线，不记日志。
            let text = text.to_string();
            let weak = weak.clone();
            let state = state.clone();
            let data_dir = data_dir.clone();
            std::thread::spawn(move || {
                let outcome = run_import(&state, &data_dir, &text);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_import_status(outcome.message.clone().into());
                        w.set_status_line(outcome.message.into());
                        if outcome.success {
                            w.set_import_text("".into());
                        }
                        if let Some((nodes, selected)) = &outcome.model {
                            refresh_proxy_model(&w, nodes, *selected);
                        }
                    }
                });
            });
        });
    }

    // ---- 开关 / 主题 / 选中：当场持久化到 settings.json ----
    {
        let state = state.clone();
        let data_dir = data_dir.clone();
        window.on_managed_script_toggled(move |on| {
            let mut st = lock(&state);
            st.settings.managed_script = on;
            persist_settings(&data_dir, &st.settings);
        });
    }
    {
        let state = state.clone();
        let data_dir = data_dir.clone();
        window.on_local_convert_toggled(move |on| {
            let mut st = lock(&state);
            st.settings.local_convert = on;
            persist_settings(&data_dir, &st.settings);
        });
    }
    {
        let state = state.clone();
        let data_dir = data_dir.clone();
        window.on_theme_changed(move |index| {
            let mut st = lock(&state);
            st.settings.theme_index = index.clamp(0, THEME_COUNT - 1);
            persist_settings(&data_dir, &st.settings);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let kernel = ctx.kernel.clone();
        let data_dir = data_dir.clone();
        window.on_proxy_selected(move |index| {
            let node_name = {
                let mut st = lock(&state);
                st.settings.selected_proxy =
                    clamp_selected(usize::try_from(index).ok(), st.nodes.len());
                persist_settings(&data_dir, &st.settings);
                st.settings
                    .selected_proxy
                    .and_then(|i| st.nodes.get(i))
                    .map(|n| n.name.clone())
            };
            // 已连接时立即把选择应用到内核；未连接时连接那一刻应用。
            if let Some(name) = node_name {
                let weak = weak.clone();
                let kernel = kernel.clone();
                std::thread::spawn(move || {
                    let mut guard = lock(&kernel);
                    if guard.is_running() {
                        let status = match guard.select_proxy(&name) {
                            Ok(()) => format!("已选节点 {name}"),
                            Err(e) => format!("选中节点未生效（{e}），当前仍为此前选择"),
                        };
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak.upgrade() {
                                w.set_status_line(status.into());
                            }
                        });
                    }
                });
            }
        });
    }

    Ok(window)
}

fn persist_settings(data_dir: &Path, settings: &Settings) {
    if save_settings(data_dir, settings).is_err() {
        // 只记事件不记内容；设置本身无凭据，但保持日志最小化。
        eprintln!("[ui] settings save failed");
    }
}

/// 连接一次：生成配置（真实节点或合成回环）→ 托管脚本变换（开时）
/// → 拉起内核探活 → 应用手动选中。任一步失败都返回未连接 + 明示，
/// 不留进程、不回落直连、不回落未变换配置。
fn connect_once(
    state: &Arc<Mutex<AppState>>,
    kernel: &Arc<Mutex<control::KernelHandle>>,
    data_dir: &Path,
) -> (bool, String) {
    let secret = control::session_secret();
    let (base_yaml, node_count, selected_name, managed_script) = {
        let st = lock(state);
        if st.nodes.is_empty() {
            (
                control::synthetic_config(&secret),
                0,
                None,
                st.settings.managed_script,
            )
        } else {
            let yaml = nexus_import::to_mihomo_config(
                &st.nodes,
                control::MIXED_PORT,
                control::CONTROLLER_PORT,
                &secret,
            );
            let selected = st
                .settings
                .selected_proxy
                .and_then(|i| st.nodes.get(i))
                .map(|n| n.name.clone());
            (yaml, st.nodes.len(), selected, st.settings.managed_script)
        }
    };
    let config = match apply_managed_script(managed_script, base_yaml, &secret) {
        Ok(c) => c,
        Err(e) => {
            return (
                false,
                format!("托管脚本失败（已关闭，不回落未变换配置）：{e}"),
            );
        }
    };
    let Some(lib_dir) = control::native_lib_dir() else {
        return (false, "启动失败（已关闭，不直连）：找不到内核目录".to_string());
    };
    let mut guard = lock(kernel);
    match guard.start(data_dir, &lib_dir, &config, &secret) {
        Ok(version) => {
            if let Some(name) = selected_name {
                return match guard.select_proxy(&name) {
                    Ok(()) => (true, format!("内核已启动 · 已选节点 {name} · {version}")),
                    Err(e) => (
                        true,
                        format!("内核已启动 · 选中节点未生效（{e}），当前为自动优选 · {version}"),
                    ),
                };
            }
            let status = if node_count > 0 {
                format!("内核已启动 · {node_count} 个导入节点 · 自动优选 · {version}")
            } else {
                format!("内核已启动 · 合成回环节点（暂无导入节点）· {version}")
            };
            (true, status)
        }
        Err(e) => (false, format!("启动失败（已关闭，不直连）：{e}")),
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    // 数据目录取应用私有目录；取不到时退回临时目录，仍不闪退。
    let data_dir = app
        .internal_data_path()
        .unwrap_or_else(std::env::temp_dir);
    if slint::android::init(app).is_err() {
        return;
    }
    let ctx = UiContext {
        data_dir,
        kernel: Arc::new(Mutex::new(control::KernelHandle::new())),
    };
    if let Ok(window) = create_main_window(ctx) {
        let _ = window.run();
    }
}

// Skia 预编译库（NDK r30 构建）引用 libc++ 的 __hash_memory，
// NDK 28 的 libc++_static 与系统库均无此符号，导致 .so 加载失败闪退。
// 在此自备实现（FNV-1a + 雪崩混合，仅供进程内哈希表使用，一致性足够）。
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn _ZNSt6__ndk113__hash_memoryEPKvm(ptr: *const u8, len: usize) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if !ptr.is_null() {
        for i in 0..len {
            hash ^= unsafe { *ptr.add(i) } as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "angelanexus-ui-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bare_subscription_url_detection() {
        assert!(is_bare_subscription_url("https://example.com/sub?token=abc"));
        assert!(is_bare_subscription_url(" http://example.com:8080/path "));
        // 节点链接：带 userinfo / fragment，不是裸订阅地址。
        assert!(!is_bare_subscription_url("https://user:pass@example.com:443#node"));
        assert!(!is_bare_subscription_url("https://example.com:443#node"));
        // 分享链接与多行混排交解析器。
        assert!(!is_bare_subscription_url("ss://YWVzOnBhc3M@example.com:8388#n"));
        assert!(!is_bare_subscription_url(
            "https://example.com/sub\nss://YWVzOnBhc3M@example.com:8388#n"
        ));
        assert!(!is_bare_subscription_url(""));
        assert!(!is_bare_subscription_url("proxies:\n  - name: a"));
    }

    #[test]
    fn local_convert_gate() {
        assert!(import_gate(true, "ss").is_ok());
        assert!(import_gate(false, "clashyaml").is_ok());
        let err = import_gate(false, "base64").unwrap_err();
        assert!(err.contains("只接受 Clash YAML") && err.contains("base64"));
    }

    #[test]
    fn control_plane_pinned_after_script() {
        let yaml = "mixed-port: 7890\nallow-lan: true\nexternal-controller: 0.0.0.0:9090\nsecret: old\nproxies:\n  - name: a\n    server: example.com\nrules:\n  - MATCH,Proxy\n";
        let out = ensure_control_plane(yaml, "s3cret");
        assert!(out.contains(&format!("mixed-port: {}", control::MIXED_PORT)));
        assert!(out.contains("allow-lan: false"));
        assert!(out.contains(&format!(
            "external-controller: 127.0.0.1:{}",
            control::CONTROLLER_PORT
        )));
        assert!(out.contains("secret: \"s3cret\""));
        assert!(!out.contains("0.0.0.0:9090") && !out.contains("secret: old"));
        // 节点与规则段原样保留。
        assert!(out.contains("server: example.com") && out.contains("MATCH,Proxy"));
    }

    #[test]
    fn managed_script_off_is_passthrough() {
        let yaml = "proxies: []\n".to_string();
        assert_eq!(apply_managed_script(false, yaml.clone(), "s").unwrap(), yaml);
    }

    #[test]
    fn settings_and_nodes_roundtrip() {
        let dir = test_dir("roundtrip");
        let settings = Settings {
            managed_script: true,
            local_convert: false,
            theme_index: 3,
            selected_proxy: Some(1),
        };
        save_settings(&dir, &settings).unwrap();
        let loaded = load_settings(&dir);
        assert!(loaded.managed_script && !loaded.local_convert);
        assert_eq!(loaded.theme_index, 3);
        assert_eq!(loaded.selected_proxy, Some(1));

        let mut fields = serde_json::Map::new();
        fields.insert("name".into(), serde_json::json!("节点甲"));
        fields.insert("type".into(), serde_json::json!("ss"));
        fields.insert("password".into(), serde_json::json!("fixture-pass"));
        let nodes = vec![Node {
            name: "节点甲".into(),
            protocol: "shadowsocks".into(),
            server: "example.com".into(),
            port: 8388,
            fields,
        }];
        save_nodes(&dir, "clashyaml", &nodes).unwrap();
        let (restored, format) = load_nodes(&dir);
        assert_eq!(format.as_deref(), Some("clashyaml"));
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].name, "节点甲");
        assert_eq!(restored[0].port, 8388);
        assert_eq!(
            restored[0].fields.get("password"),
            Some(&serde_json::json!("fixture-pass"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_default() {
        let dir = test_dir("missing");
        let settings = load_settings(&dir);
        assert!(!settings.managed_script && settings.local_convert);
        assert_eq!(settings.theme_index, DEFAULT_THEME_INDEX);
        assert_eq!(settings.selected_proxy, None);
        let (nodes, format) = load_nodes(&dir);
        assert!(nodes.is_empty() && format.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_bare_url_and_gate_do_not_touch_nodes() {
        let dir = test_dir("import");
        let state = Arc::new(Mutex::new(AppState {
            settings: Settings {
                local_convert: false,
                ..Settings::default()
            },
            nodes: Vec::new(),
            nodes_format: None,
        }));
        let out = run_import(&state, &dir, "https://example.com/sub?token=abc");
        assert!(!out.success);
        assert_eq!(out.message, "URL 抓取未接，请粘贴订阅内容");
        assert!(lock(&state).nodes.is_empty());
        // 本地转换关时分享链接被门控拒绝，同样不动已有节点。
        let out = run_import(
            &state,
            &dir,
            "ss://YWVzLTI1Ni1nY206Zml4dHVyZS1wYXNz@example.com:8388#fixture",
        );
        assert!(!out.success);
        assert!(out.message.contains("只接受 Clash YAML"));
        assert!(lock(&state).nodes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_share_link_persists_and_managed_script_transforms() {
        let dir = test_dir("import-ok");
        let state = Arc::new(Mutex::new(AppState {
            settings: Settings::default(),
            nodes: Vec::new(),
            nodes_format: None,
        }));
        let out = run_import(
            &state,
            &dir,
            "ss://YWVzLTI1Ni1nY206Zml4dHVyZS1wYXNz@example.com:8388#fixture",
        );
        assert!(out.success, "{}", out.message);
        assert!(out.message.contains("1 个节点"), "{}", out.message);
        // 节点已落盘，重启恢复路径能读回。
        let (restored, _) = load_nodes(&dir);
        assert_eq!(restored.len(), 1);
        // 生成配置过托管脚本变换后控制面仍钉在本机口径。
        let yaml = nexus_import::to_mihomo_config(
            &restored,
            control::MIXED_PORT,
            control::CONTROLLER_PORT,
            "test-secret",
        );
        let transformed = apply_managed_script(true, yaml, "test-secret")
            .expect("托管脚本应能变换生成配置");
        assert!(transformed.contains(&format!(
            "external-controller: 127.0.0.1:{}",
            control::CONTROLLER_PORT
        )));
        assert!(transformed.contains("secret: \"test-secret\""));
        assert!(transformed.contains("MATCH"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
