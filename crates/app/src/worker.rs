//! 后台调用：所有 `api::call` 都在 std::thread 里跑，结果经 mpsc 回到 UI 线程。
//! UI 线程只做排空通道和重绘，绝不直接调用内核（embedding / 导入可能很慢）。

use serde_json::Value;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use hippo_core::config::Config;
use hippo_core::{Ctx, Engine, api};

/// 标记一次调用的用途，回复到达时据此分发。携带的 u64 是查看器标签 id。
#[derive(Clone, Debug)]
pub enum Tag {
    // 目录树
    Ls(String),
    Mkdir(String),
    Rm(String),
    Mv { from: String, to: String },
    // 节点查看器
    Stat(u64),
    Abstract(u64),
    Overview(u64),
    Read(u64),
    Children(u64),
    Relations(u64),
    Write(u64),
    Link(u64),
    Unlink(u64),
    // 检索
    Search,
    // 会话
    SessList,
    SessCreate,
    SessDelete,
    SessGet(String),
    SessAdd(String),
    SessCommit(String),
    TaskPoll(String),
    // 记忆
    MemLs(String),
    MemRead(String),
    MemPreview,
    // 导入
    Import { parent: String },
    // 管理
    Status,
    Tasks,
    Reindex,
    Export,
    PackImport,
    ConfigGet,
}

pub enum Event {
    Engine(Result<Arc<Engine>, String>),
    Reply(Tag, Result<Value, String>),
}

#[derive(Clone)]
pub struct Backend {
    tx: Sender<Event>,
    engine: Option<Arc<Engine>>,
    pub ctx: Ctx,
}

impl Backend {
    pub fn new(tx: Sender<Event>) -> Self {
        Self { tx, engine: None, ctx: Ctx::local() }
    }

    /// 加载配置并打开引擎（可能建库 / 载入向量索引，放后台）
    pub fn open_engine(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = Config::load().and_then(Engine::open).map_err(|e| e.to_string());
            if let Ok(e) = &r {
                e.warm_up(); // 打开应用就开始下载 / 加载本地模型，不等到第一次导入
            }
            let _ = tx.send(Event::Engine(r));
        });
    }

    pub fn set_engine(&mut self, e: Arc<Engine>) {
        self.engine = Some(e);
    }

    pub fn call(&self, tag: Tag, op: &'static str, args: Value) {
        let Some(engine) = self.engine.clone() else {
            let _ = self.tx.send(Event::Reply(tag, Err("引擎尚未就绪".into())));
            return;
        };
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| api::call(&engine, &ctx, op, &args).map_err(|e| e.to_string())))
                .unwrap_or_else(|_| Err("内核调用异常（panic）".into()));
            let _ = tx.send(Event::Reply(tag, r));
        });
    }
}
