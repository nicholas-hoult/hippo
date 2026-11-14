//! 真正启动 hippo-server 二进制，验证内置 Bot 的开关：
//! 不带 `--with-bot` 时 `bot.chat` 必须不可用；带上后能用，并且 `/bot` 页面可访问。
//! 错了的样子：Bot 在用户没打开时就暴露出来（可能烧模型额度），或者打开了却 404。

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    port: u16,
    home: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn http(port: u16, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    (status, raw.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default())
}

fn start(with_bot: bool) -> Server {
    let port = free_port();
    let home = std::env::temp_dir().join(format!("hippo-srv-{}-{port}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("hippo.conf"), r#"{"embedding":{"provider":"hash","dimension":512}}"#).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hippo-server"));
    cmd.env("HIPPO_HOME", &home).args(["--host", "127.0.0.1", "--port", &port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null());
    if with_bot {
        cmd.arg("--with-bot");
    }
    let child = cmd.spawn().unwrap();
    let srv = Server { child, port, home };
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return srv;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("服务没起来");
}

#[test]
fn bot_is_off_by_default() {
    let s = start(false);
    let (code, body) = http(s.port, "POST", "/api/v1/bot/chat", Some(&json!({"message": "你好"})));
    assert_eq!(code, 404, "{body}");
    assert!(body.contains("--with-bot"), "错误信息应告诉用户怎么打开: {body}");
    let (code, _) = http(s.port, "GET", "/bot", None);
    assert_eq!(code, 404);
    // 其他接口不受影响
    assert_eq!(http(s.port, "GET", "/health", None).0, 200);
}

#[test]
fn bot_works_with_flag() {
    let s = start(true);
    http(s.port, "POST", "/api/v1/resources/add", Some(&json!({"text": "# 红烧肉做法\n\n红烧肉需要五花肉、冰糖和酱油。", "name": "rou.md"})));
    let (code, body) = http(s.port, "POST", "/api/v1/bot/chat", Some(&json!({"message": "红烧肉怎么做"})));
    assert_eq!(code, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["status"], "ok", "{body}");
    assert!(v["result"]["session_id"].is_string());
    assert!(v["result"]["answer"].is_null(), "测试里没配 VLM，只返回资料");
    assert!(v["result"]["sources"].to_string().contains("rou.md"), "{body}");
    let (code, page) = http(s.port, "GET", "/bot", None);
    assert_eq!(code, 200);
    assert!(page.contains("<html") && page.contains("bot/chat"), "{page}");
}
