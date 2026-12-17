//! AngelaNexus 定版界面入口（Slint）。
//!
//! 界面骨架：四页（首页/代理/订阅/设置）+ 底栏、十二生肖深色主题
//! （默认猴 · 橄榄）、订阅导入入口、托管脚本与本地转换两个独立开关页。
//! 回调目前只记录状态变化，尚未接内核 / 控制接口；接线时在此把回调
//! 转发到控制层。订阅链接等用户输入绝不写日志。

slint::include_modules!();

/// 构建主窗口并挂接回调（骨架版：只记状态，不接内核）。
pub fn create_main_window() -> Result<MainWindow, slint::PlatformError> {
    let window = MainWindow::new()?;

    window.on_connect_clicked(|connected| {
        eprintln!("[ui] connect toggled: {connected}");
    });
    window.on_import_subscription(|_url| {
        // 订阅链接是用户私密输入：只记事件，不记内容。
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
    slint::android::init(app).expect("slint android init");
    create_main_window()
        .expect("window")
        .run()
        .expect("run");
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
