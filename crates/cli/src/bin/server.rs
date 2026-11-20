//! hippo-server：HTTP 服务。`POST /api/v1/<op>` 调用内核 RPC，响应 {status, result|error}。
//!
//!   hippo-server init          写出默认 ~/.hippo/hippo.conf
//!   hippo-server [--host H] [--port P] [--with-bot]
//!
//! `--with-bot` 打开内置 Bot：`POST /api/v1/bot/chat` 与网页 `GET /bot`。

use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;
use hippo_core::config::Config;
use hippo_core::{Ctx, Engine, Error, Role, api};

fn header(req: &tiny_http::Request, name: &str) -> Option<String> {
    req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
}

fn authenticate(engine: &Engine, req: &tiny_http::Request) -> Result<Ctx, Error> {
    let key = header(req, "X-API-Key").or_else(|| header(req, "Authorization").and_then(|a| a.strip_prefix("Bearer ").map(|s| s.to_string())));
    let root_key = &engine.cfg.server.root_api_key;
    let hdr = |n: &str| header(req, n).filter(|s| !s.is_empty());
    let agent = hdr("X-Hippo-Agent").unwrap_or_else(|| "default".into());
    match key {
        Some(k) if !root_key.is_empty() && &k == root_key => Ok(Ctx {
            account: hdr("X-Hippo-Account").unwrap_or_else(|| "default".into()),
            user: hdr("X-Hippo-User").unwrap_or_else(|| "default".into()),
            agent,
            role: Role::Root,
        }),
        Some(k) => {
            let mut c = engine.tenants.authenticate(&k).ok_or_else(|| Error::unauth("API Key 无效"))?;
            c.agent = agent;
            Ok(c)
        }
        None if root_key.is_empty() => {
            // 未配置 root key：开发模式，不鉴权
            let mut c = Ctx::local();
            if let Some(a) = hdr("X-Hippo-Account") {
                c.account = a;
            }
            if let Some(u) = hdr("X-Hippo-User") {
                c.user = u;
            }
            c.agent = agent;
            Ok(c)
        }
        None => Err(Error::unauth("缺少 X-API-Key")),
    }
}

fn parse_query(q: &str) -> Value {
    let mut m = serde_json::Map::new();
    for kv in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let v = percent_decode(v);
        let val = match v.as_str() {
            "true" => json!(true),
            "false" => json!(false),
            x if x.parse::<i64>().is_ok() && !k.contains("uri") && k != "query" => json!(x.parse::<i64>().unwrap()),
            x => json!(x),
        };
        m.insert(percent_decode(k), val);
    }
    Value::Object(m)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(x);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(req: tiny_http::Request, status: u16, body: Value) {
    let data = body.to_string();
    let mut r = tiny_http::Response::from_string(data).with_status_code(status);
    r.add_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap());
    let _ = req.respond(r);
}

const BOT_PAGE: &str = include_str!("bot.html");

fn handle(engine: Arc<Engine>, with_bot: bool, mut req: tiny_http::Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    if path == "/health" || path == "/ready" {
        return respond(req, 200, json!({"status": "ok"}));
    }
    if path == "/bot" || path == "/bot/" {
        if !with_bot {
            return respond(req, 404, json!({"status": "error", "error": {"code": "NOT_FOUND", "message": "Bot 未启用，请用 --with-bot 启动服务"}}));
        }
        let mut r = tiny_http::Response::from_string(BOT_PAGE);
        r.add_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap());
        let _ = req.respond(r);
        return;
    }
    let Some(op) = path.strip_prefix("/api/v1/") else {
        return respond(req, 404, json!({"status": "error", "error": {"code": "NOT_FOUND", "message": "未知路径"}}));
    };
    let op = op.trim_matches('/').replace('/', ".");
    if op == "bot.chat" && !with_bot {
        return respond(req, 404, json!({"status": "error", "error": {"code": "NOT_FOUND", "message": "Bot 未启用，请用 --with-bot 启动服务"}}));
    }
    let ctx = match authenticate(&engine, &req) {
        Ok(c) => c,
        Err(e) => return respond(req, e.http_status(), json!({"status": "error", "error": {"code": e.code, "message": e.msg}})),
    };
    let args = if req.method() == &tiny_http::Method::Get {
        parse_query(query)
    } else {
        let mut body = String::new();
        let _ = req.as_reader().take(64 * 1024 * 1024).read_to_string(&mut body);
        if body.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(e) => return respond(req, 400, json!({"status": "error", "error": {"code": "INVALID_ARGUMENT", "message": format!("请求体不是合法 JSON: {e}")}})),
            }
        }
    };
    match api::call(&engine, &ctx, &op, &args) {
        Ok(v) => respond(req, 200, json!({"status": "ok", "result": v})),
        Err(e) => respond(req, e.http_status(), json!({"status": "error", "error": {"code": e.code, "message": e.msg}})),
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|s| s.as_str()) == Some("init") {
        let p = Config::path();
        if p.exists() {
            println!("配置已存在: {}", p.display());
            return;
        }
        let mut c = Config::recommended();
        c.server.root_api_key = hippo_core::util::random_hex(16);
        c.save().expect("写配置失败");
        println!("已生成 {}\nroot_api_key = {}\n默认使用内置本地模型 bge-small-zh（首次使用联网下载约 100MB 到配置目录 models/）；也可在 embedding 段改成 hash（离线）或 openai 兼容服务。", p.display(), c.server.root_api_key);
        return;
    }
    let mut cfg = Config::load().expect("读取配置失败");
    let mut with_bot = false;
    while !args.is_empty() {
        match args.remove(0).as_str() {
            "--host" if !args.is_empty() => cfg.server.host = args.remove(0),
            "--port" if !args.is_empty() => cfg.server.port = args.remove(0).parse().expect("端口不合法"),
            "--help" | "-h" => {
                println!("用法: hippo-server [init] [--host H] [--port P] [--with-bot]");
                return;
            }
            "--with-bot" => with_bot = true,
            other => {
                eprintln!("未知参数: {other}");
                std::process::exit(2);
            }
        }
    }
    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    let open_mode = cfg.server.root_api_key.is_empty();
    let engine = Engine::open(cfg).expect("引擎启动失败");
    engine.warm_up();
    let server = tiny_http::Server::http(&addr).unwrap_or_else(|e| {
        eprintln!("监听 {addr} 失败: {e}");
        std::process::exit(1);
    });
    println!("hippo-server 监听 http://{addr}（embedding: {}，VLM: {}）", engine.embedding_signature(), if engine.has_llm() { "是" } else { "否" });
    if with_bot {
        println!("内置 Bot 已启用: http://{addr}/bot{}", if engine.has_llm() { "" } else { "（未配置 VLM，只会返回检索到的资料）" });
    }
    if open_mode {
        println!("警告: 未配置 root_api_key，当前无鉴权，仅限本机使用。运行 `hippo-server init` 生成配置。");
    }
    for req in server.incoming_requests() {
        let e = engine.clone();
        std::thread::spawn(move || handle(e, with_bot, req));
    }
}
