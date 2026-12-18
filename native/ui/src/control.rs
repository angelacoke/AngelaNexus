//! 控制接口：Slint 界面 ↔ 统一内核。
//!
//! 内核以独立进程运行：APK 内 `lib/arm64-v8a/libmeow.so` 是统一内核
//! （meow-app minimal）的 PIE 可执行文件，界面从 nativeLibraryDir
//! 拉起它，配置写进应用私有目录，再经回环 REST 控制接口
//! （external-controller）探活与读状态。配置文本由调用方生成后传入
//! [`KernelHandle::start`]：有导入节点时是本地转换生成的真实配置
//! （可能再经托管脚本变换），无节点时是合成回环节点配置。合成节点
//! 只指向本机回环 SOCKS 端口，不含任何真实订阅/私人信息；节点不通
//! 时流量失败关闭（fail-closed），绝不回落直连——代理组里没有
//! DIRECT。配置含节点凭据，只写应用私有目录，绝不打日志。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const MIXED_PORT: u16 = 17890;
pub const CONTROLLER_PORT: u16 = 19090;
/// 合成回环节点端口：宿主回环实证时由此端口的 SOCKS5 服务承接；
/// 设备上无此服务时连接失败关闭，不直连。
pub const SYNTHETIC_NODE_PORT: u16 = 18081;

/// 生成合成节点配置。纯函数，便于单测锁定 fail-closed 不变量：
/// 代理组只有合成节点、MATCH 指代理组、无 DIRECT 成员。
pub fn synthetic_config(secret: &str) -> String {
    format!(
        "mixed-port: {MIXED_PORT}\n\
         allow-lan: false\n\
         bind-address: \"127.0.0.1\"\n\
         mode: rule\n\
         log-level: warning\n\
         ipv6: true\n\
         external-controller: 127.0.0.1:{CONTROLLER_PORT}\n\
         secret: \"{secret}\"\n\
         dns:\n  enable: false\n\
         proxies:\n  - name: \"synthetic-loopback\"\n    type: socks5\n    server: 127.0.0.1\n    port: {SYNTHETIC_NODE_PORT}\n    udp: false\n\
         proxy-groups:\n  - name: \"Proxy\"\n    type: select\n    proxies:\n      - synthetic-loopback\n\
         rules:\n  - MATCH,Proxy\n"
    )
}

/// 本次启动的控制密钥：仅回环使用，由 pid+时间派生，不落日志。
/// 调用方先取密钥写进生成配置，再把配置与密钥一并传给
/// [`KernelHandle::start`]，保证配置内 secret 与探活密钥一致。
pub fn session_secret() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("nexus-{}-{:x}", std::process::id(), nanos)
}

/// 从 /proc/self/maps 找本 .so 所在目录（即 nativeLibraryDir）。
pub fn native_lib_dir() -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        if let Some(pos) = line.find("libangelanexus_ui.so") {
            let start = line[..pos].rfind(' ').map(|i| i + 1).unwrap_or(0);
            let path = Path::new(&line[start..pos + "libangelanexus_ui.so".len()]);
            return path.parent().map(|p| p.to_path_buf());
        }
    }
    None
}

pub struct KernelHandle {
    child: Option<Child>,
    secret: String,
}

impl KernelHandle {
    pub fn new() -> Self {
        Self { child: None, secret: String::new() }
    }

    pub fn is_running(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// 启动内核并等控制接口探活。`config_text` 是调用方生成的完整
    /// 配置（真实节点配置或合成回环配置，可能已过托管脚本变换），
    /// 其 external-controller 端口与 secret 必须与 `secret` 及
    /// [`CONTROLLER_PORT`] 一致。任何失败都返回 Err 且不留进程，
    /// 调用方据此把界面置回未连接（fail-closed，不闪退）。
    pub fn start(
        &mut self,
        data_dir: &Path,
        lib_dir: &Path,
        config_text: &str,
        secret: &str,
    ) -> Result<String, String> {
        self.stop();
        let kernel = lib_dir.join("libmeow.so");
        if !kernel.exists() {
            return Err("内核文件缺失（libmeow.so 未打包）".to_string());
        }
        std::fs::create_dir_all(data_dir).map_err(|e| format!("数据目录不可用: {e}"))?;
        self.secret = secret.to_string();
        let config_path = data_dir.join("config.yaml");
        std::fs::write(&config_path, config_text)
            .map_err(|e| format!("配置写入失败: {e}"))?;
        let log = std::fs::File::create(data_dir.join("kernel.log"))
            .map_err(|e| format!("日志不可用: {e}"))?;
        let log_err = log.try_clone().map_err(|e| format!("日志不可用: {e}"))?;
        let child = Command::new(&kernel)
            // 内核依赖 APK 内打包的 libc++_shared.so（BoringSSL C++）；
            // exec 出的子进程不在应用 linker 命名空间，必须显式指路。
            .env("LD_LIBRARY_PATH", lib_dir)
            .arg("-f").arg(&config_path)
            .arg("-d").arg(data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| format!("内核启动失败: {e}"))?;
        self.child = Some(child);
        // 探活：控制接口 /version，最多约 5 秒。
        for _ in 0..50 {
            if !self.is_running() {
                self.stop();
                return Err("内核进程已退出（见 kernel.log）".to_string());
            }
            if let Ok(body) = self.controller_get("/version") {
                return Ok(body);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.stop();
        Err("控制接口探活超时，内核已停止".to_string())
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// 回环 REST 控制接口 GET（带 Bearer 密钥）。只读探活/状态。
    pub fn controller_get(&self, path: &str) -> Result<String, String> {
        self.controller_request("GET", path, None)
    }

    /// 把手动选中的节点应用到内核的 Proxy 选择组（mihomo 控制接口
    /// `PUT /proxies/Proxy`）。组名与本地转换生成的配置一致；合成
    /// 回环配置同名。失败返回 Err 由调用方明示，不静默假装已选。
    pub fn select_proxy(&self, node_name: &str) -> Result<(), String> {
        let body = serde_json::json!({ "name": node_name }).to_string();
        self.controller_request("PUT", "/proxies/Proxy", Some(&body))
            .map(|_| ())
    }

    fn controller_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<String, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", CONTROLLER_PORT))
            .map_err(|e| format!("控制接口不可达: {e}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
        let body = body.unwrap_or("");
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.secret,
            body.len()
        );
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut resp = String::new();
        stream.read_to_string(&mut resp).map_err(|e| e.to_string())?;
        parse_http_body(&resp)
    }
}

impl Drop for KernelHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 解析 HTTP 响应：状态码非 2xx 即 Err，成功返回 body。
/// （探活 GET 回 200，选节点 PUT 回 204。）
pub fn parse_http_body(resp: &str) -> Result<String, String> {
    let (head, body) = resp.split_once("\r\n\r\n").ok_or("控制接口响应不完整")?;
    let status = head.lines().next().unwrap_or("");
    let code = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&code) {
        return Err(format!("控制接口返回 {status}"));
    }
    Ok(body.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_config_is_fail_closed() {
        let cfg = synthetic_config("test-secret");
        assert!(cfg.contains("MATCH,Proxy"), "MATCH 必须指代理组");
        assert!(!cfg.contains("DIRECT"), "代理组不得含 DIRECT（选中即无直连）");
        assert!(cfg.contains("synthetic-loopback"));
        assert!(cfg.contains("127.0.0.1"), "只绑回环");
        assert!(!cfg.contains("allow-lan: true"));
    }

    #[test]
    fn http_body_parse() {
        assert_eq!(
            parse_http_body("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap(),
            "{}"
        );
        assert!(parse_http_body("HTTP/1.1 401 Unauthorized\r\n\r\n{}").is_err());
        assert!(parse_http_body("garbage").is_err());
        // 选节点 PUT 的 204 也算成功。
        assert_eq!(parse_http_body("HTTP/1.1 204 No Content\r\n\r\n").unwrap(), "");
    }

    #[test]
    fn missing_kernel_fails_closed() {
        let mut k = KernelHandle::new();
        let dir = std::env::temp_dir();
        let secret = session_secret();
        let err = k
            .start(&dir, &dir, &synthetic_config(&secret), &secret)
            .unwrap_err();
        assert!(err.contains("libmeow.so"));
        assert!(!k.is_running());
    }
}
