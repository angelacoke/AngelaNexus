#!/usr/bin/env python3
"""第一里程碑合成节点端到端回环实证（宿主侧，无真实订阅、无外网）。

链路：curl -> 内核 mixed 入口(17890) -> 规则 MATCH,Proxy ->
合成 SOCKS5 节点(18081) -> 本地 HTTP 目标(18082)。
断言：
 1. 经链路取到目标内容，且合成节点确实承接了连接（真链，非直连）；
 2. 控制接口 /version 带密钥可达；
 3. 杀掉合成节点后经链路请求失败（fail-closed），而直连目标仍通，
    证明没有回落直连。
用法：milestone1-loopback.py --meow <meow可执行文件路径>
"""
import argparse, os, signal, socket, subprocess, sys, tempfile, threading, time, urllib.request

MIXED, NODE, TARGET, CTRL = 17890, 18081, 18082, 19090
SECRET = "loopback-test-secret"
node_hits = []

def socks5_server(stop):
    srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", NODE)); srv.listen(8); srv.settimeout(0.5)
    while not stop.is_set():
        try: conn, _ = srv.accept()
        except socket.timeout: continue
        threading.Thread(target=handle_socks, args=(conn,), daemon=True).start()
    srv.close()

def handle_socks(conn):
    try:
        ver, n = conn.recv(2); conn.recv(n)
        conn.sendall(b"\x05\x00")
        head = conn.recv(4)
        atyp = head[3]
        if atyp == 1: host = socket.inet_ntoa(conn.recv(4))
        elif atyp == 3:
            ln = conn.recv(1)[0]; host = conn.recv(ln).decode()
        else: conn.close(); return
        port = int.from_bytes(conn.recv(2), "big")
        node_hits.append((host, port))
        upstream = socket.create_connection((host, port), timeout=5)
        conn.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
        def pump(a, b):
            try:
                while True:
                    data = a.recv(65536)
                    if not data: break
                    b.sendall(data)
            except OSError: pass
            finally:
                try: b.shutdown(socket.SHUT_WR)
                except OSError: pass
        threading.Thread(target=pump, args=(conn, upstream), daemon=True).start()
        pump(upstream, conn)
    except OSError:
        pass
    finally:
        conn.close()

def http_target(stop):
    srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", TARGET)); srv.listen(8); srv.settimeout(0.5)
    while not stop.is_set():
        try: conn, _ = srv.accept()
        except socket.timeout: continue
        def serve(c=conn):
            try:
                c.recv(65536)
                body = b"synthetic-ok"
                c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body))
            except OSError: pass
            finally: c.close()
        threading.Thread(target=serve, daemon=True).start()
    srv.close()

CONFIG = f"""mixed-port: {MIXED}
allow-lan: false
bind-address: "127.0.0.1"
mode: rule
log-level: warning
ipv6: true
external-controller: 127.0.0.1:{CTRL}
secret: "{SECRET}"
dns:
  enable: false
proxies:
  - name: "synthetic-loopback"
    type: socks5
    server: 127.0.0.1
    port: {NODE}
    udp: false
proxy-groups:
  - name: "Proxy"
    type: select
    proxies:
      - synthetic-loopback
rules:
  - MATCH,Proxy
"""

def curl_via_kernel():
    # 清掉宿主代理环境：no_proxy 含 127.0.0.1 时 curl 会绕过 SOCKS 直连，
    # 实证就测不到内核链路（--noproxy 压不过环境变量）。
    env = {k: v for k, v in os.environ.items() if "proxy" not in k.lower()}
    r = subprocess.run(["curl", "-sS", "-m", "8", "--socks5-hostname",
                        f"127.0.0.1:{MIXED}", f"http://127.0.0.1:{TARGET}/"],
                       capture_output=True, text=True, env=env)
    return r.returncode, r.stdout.strip(), r.stderr.strip()

def main():
    ap = argparse.ArgumentParser(); ap.add_argument("--meow", required=True)
    args = ap.parse_args()
    stop_node, stop_target = threading.Event(), threading.Event()
    threading.Thread(target=socks5_server, args=(stop_node,), daemon=True).start()
    threading.Thread(target=http_target, args=(stop_target,), daemon=True).start()
    tmp = tempfile.mkdtemp(prefix="nexus-milestone1-")
    cfg = os.path.join(tmp, "config.yaml")
    open(cfg, "w").write(CONFIG)
    proc = subprocess.Popen([args.meow, "-f", cfg, "-d", tmp],
                            stdout=open(os.path.join(tmp, "kernel.log"), "w"),
                            stderr=subprocess.STDOUT)
    try:
        # 控制接口探活
        version = None
        for _ in range(100):
            if proc.poll() is not None:
                print(open(os.path.join(tmp, "kernel.log")).read()[-2000:]); return 1
            try:
                req = urllib.request.Request(f"http://127.0.0.1:{CTRL}/version",
                                             headers={"Authorization": f"Bearer {SECRET}"})
                version = urllib.request.urlopen(req, timeout=2).read().decode()
                break
            except Exception: time.sleep(0.1)
        assert version, "控制接口 /version 不可达"
        print(f"[ok] 控制接口 /version: {version.strip()[:120]}")

        rc, body, err = curl_via_kernel()
        assert rc == 0 and body == "synthetic-ok", f"链路请求失败 rc={rc} body={body} err={err}"
        assert node_hits and node_hits[-1][1] == TARGET, f"合成节点未承接连接: {node_hits}"
        print(f"[ok] 真链通：curl->mixed({MIXED})->合成节点({NODE})->目标({TARGET})，节点承接 {node_hits}")

        stop_node.set(); time.sleep(0.7)
        rc, body, err = curl_via_kernel()
        assert rc != 0, f"节点已死但请求仍成功（回落直连！）body={body}"
        print(f"[ok] fail-closed：节点死后链路请求失败 rc={rc}（{err[:100]}）")
        env = {k: v for k, v in os.environ.items() if "proxy" not in k.lower()}
        direct = subprocess.run(["curl", "-sS", "-m", "5", f"http://127.0.0.1:{TARGET}/"],
                                capture_output=True, text=True, env=env)
        assert direct.stdout.strip() == "synthetic-ok", "直连目标应仍通（对照组）"
        print("[ok] 对照组：直连目标仍通，证明上一步失败是 fail-closed 而非目标故障")
        print("MILESTONE1 LOOPBACK: PASS")
        return 0
    finally:
        proc.send_signal(signal.SIGTERM)
        try: proc.wait(timeout=5)
        except subprocess.TimeoutExpired: proc.kill()
        stop_target.set()

if __name__ == "__main__":
    sys.exit(main())
