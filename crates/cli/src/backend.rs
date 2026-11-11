//! 后端：本地直连内核，或通过 HTTP 访问 hippo-server。两者对外同一个 `call`。

use serde_json::{Value, json};
use std::sync::Arc;
use hippo_core::config::{CliConfig, Config};
use hippo_core::{Ctx, Engine, Error, Result, api};

pub enum Backend {
    Local { engine: Arc<Engine>, ctx: Ctx },
    Remote { url: String, key: String, account: String, user: String, agent: String },
}

pub struct Overrides {
    pub url: Option<String>,
    pub api_key: Option<String>,
    pub account: Option<String>,
    pub user: Option<String>,
    pub agent: Option<String>,
}

impl Backend {
    pub fn connect(o: &Overrides) -> Result<Backend> {
        let cli = CliConfig::load();
        let url = o.url.clone().or_else(|| Some(cli.url.clone()).filter(|u| !u.is_empty()));
        let pick = |a: &Option<String>, b: &str| a.clone().unwrap_or_else(|| b.to_string());
        if let Some(url) = url {
            return Ok(Backend::Remote {
                url: url.trim_end_matches('/').to_string(),
                key: pick(&o.api_key, &cli.api_key),
                account: pick(&o.account, &cli.account),
                user: pick(&o.user, &cli.user),
                agent: pick(&o.agent, &cli.agent),
            });
        }
        let engine = Engine::open(Config::load()?)?;
        let mut ctx = Ctx::local();
        if let Some(a) = o.account.clone().or(Some(cli.account).filter(|s| !s.is_empty())) {
            ctx.account = a;
        }
        if let Some(u) = o.user.clone().or(Some(cli.user).filter(|s| !s.is_empty())) {
            ctx.user = u;
        }
        if let Some(a) = o.agent.clone().or(Some(cli.agent).filter(|s| !s.is_empty())) {
            ctx.agent = a;
        }
        Ok(Backend::Local { engine, ctx })
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Backend::Remote { .. })
    }

    pub fn call(&self, op: &str, args: Value) -> Result<Value> {
        match self {
            Backend::Local { engine, ctx } => {
                let r = api::call(engine, ctx, op, &args);
                // 本地模式下异步任务靠后台线程，进程退出前要等它做完
                r
            }
            Backend::Remote { url, key, account, user, agent } => {
                let mut req = ureq::post(&format!("{url}/api/v1/{op}")).set("Content-Type", "application/json");
                if !key.is_empty() {
                    req = req.set("X-API-Key", key);
                }
                for (h, v) in [("X-Hippo-Account", account), ("X-Hippo-User", user), ("X-Hippo-Agent", agent)] {
                    if !v.is_empty() {
                        req = req.set(h, v);
                    }
                }
                let resp = match req.send_json(args) {
                    Ok(r) => r,
                    Err(ureq::Error::Status(_, r)) => r,
                    Err(e) => return Err(Error::internal(format!("连接 {url} 失败: {e}"))),
                };
                let v: Value = resp.into_json().map_err(|e| Error::internal(format!("响应不是 JSON: {e}")))?;
                if v["status"] == "ok" {
                    Ok(v["result"].clone())
                } else {
                    let code = v["error"]["code"].as_str().unwrap_or("INTERNAL");
                    let code: &'static str = ["NOT_FOUND", "INVALID_ARGUMENT", "ALREADY_EXISTS", "PERMISSION_DENIED", "UNAUTHENTICATED"].into_iter().find(|c| *c == code).unwrap_or("INTERNAL");
                    Err(Error::new(code, v["error"]["message"].as_str().unwrap_or("未知错误").to_string()))
                }
            }
        }
    }

    /// 本地模式退出前等后台任务（记忆提取等）完成
    pub fn finish(&self) {
        if let Backend::Local { engine, .. } = self {
            engine.wait_tasks(300);
        }
    }

    pub fn describe(&self) -> Value {
        match self {
            Backend::Local { ctx, .. } => json!({"mode": "local", "account": ctx.account, "user": ctx.user, "agent": ctx.agent}),
            Backend::Remote { url, account, user, agent, .. } => json!({"mode": "remote", "url": url, "account": account, "user": user, "agent": agent}),
        }
    }
}
