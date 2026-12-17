//! AngelaNexus 定版界面入口（Slint）。
//!
//! 界面骨架：四页（首页/代理/订阅/设置）+ 底栏、十二生肖深色主题
//! （默认猴 · 橄榄）、订阅导入入口、托管脚本与本地转换两个独立开关页。
//! 连接开关已接控制接口（control.rs）：拉起 APK 内的统一内核进程
//! （libmeow.so），经回环 REST 探活；失败置回未连接（fail-closed），
//! 不闪退、不回落直连。订阅导入仍未接管线。订阅链接绝不写日志。

pub mod control;

slint::include_modules!();

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// 界面运行期上下文：数据目录（应用私有目录）与内核句柄。
pub struct UiContext {
    pub data_dir: PathBuf,
    pub kernel: Arc<Mutex<control::KernelHandle>>,
}

/// 构建主窗口并挂接回调。连接开关走控制接口在后台线程启停内核，
/// 结果回主线程更新状态；失败 fail-closed（未连接 + 状态行说明）。
pub fn create_main_window(ctx: UiContext) -> Result<MainWindow, slint::PlatformError> {
    let window = MainWindow::new()?;
    let weak = window.as_weak();
    let kernel = ctx.kernel.clone();
    let data_dir = ctx.data_dir.clone();
    window.on_connect_clicked(move |want_connected| {
        let weak = weak.clone();
        let kernel = kernel.clone();
        let data_dir = data_dir.clone();
        std::thread::spawn(move || {
            let (connected, status) = if want_connected {
                let lib_dir = control::native_lib_dir();
                let mut guard = kernel.lock().unwrap_or_else(|e| e.into_inner());
                match lib_dir {
                    Some(dir) => match guard.start(&data_dir, &dir) {
                        Ok(version) => (true, format!("内核已启动 · 合成回环节点 · {version}")),
                        Err(e) => (false, format!("启动失败（已关闭，不直连）：{e}")),
                    },
                    None => (false, "启动失败（已关闭，不直连）：找不到内核目录".to_string()),
                }
            } else {
                kernel.lock().unwrap_or_else(|e| e.into_inner()).stop();
                (false, "未接真实订阅 · 合成回环节点".to_string())
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_connected(connected);
                    w.set_status_line(status.into());
                }
            });
        });
    });
    window.on_import_subscription(|_url| {
        // 订阅链接是用户私密输入：只记事件，不记内容。导入管线未接。
        eprintln!("[ui] subscription import requested");
    });
    window.on_managed_script_toggled(|on| {
        eprintln!("[ui] managed script: {on}");
    });
    window.on_local_convert_toggled(|on| {
        eprintln!("[ui] local convert: {on}");
    });
    window.on_theme_changed(|index| {
        eprintln!("[ui] theme index: {index}");
    });

    Ok(window)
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
