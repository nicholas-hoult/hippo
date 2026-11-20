//! Engine：配置 + embedding/LLM + 每个 account 一个 Space + 后台任务表。

use crate::config::Config;
use crate::embed::{Embedder, Llm, build_embedder, build_llm};
use crate::error::{Error, Result};
use crate::space::Space;
use crate::tenancy::Tenants;
use crate::util::{gen_id, iso, now};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct TaskRec {
    pub id: String,
    pub kind: String,
    pub status: String, // running | done | failed
    pub result: Value,
    pub error: String,
    pub created: i64,
    pub updated: i64,
}

impl TaskRec {
    pub fn to_json(&self) -> Value {
        json!({"task_id": self.id, "kind": self.kind, "status": self.status, "result": self.result, "error": self.error,
            "created_at": iso(self.created), "updated_at": iso(self.updated)})
    }
}

pub struct Engine {
    pub cfg: Arc<Config>,
    pub tenants: Tenants,
    emb: Arc<dyn Embedder>,
    llm: Option<Arc<dyn Llm>>,
    spaces: Mutex<HashMap<String, Arc<Space>>>,
    tasks: Mutex<HashMap<String, TaskRec>>,
    workspace: Option<PathBuf>,
}

impl Engine {
    pub fn open(cfg: Config) -> Result<Arc<Engine>> {
        let ws = cfg.workspace();
        std::fs::create_dir_all(&ws)?;
        Self::build(cfg, Some(ws), None)
    }

    /// 纯内存（测试）
    pub fn in_memory(cfg: Config) -> Result<Arc<Engine>> {
        Self::build(cfg, None, None)
    }

    /// 纯内存 + 指定 LLM（测试用脚本化模型，或嵌入方自带模型客户端）
    pub fn in_memory_with_llm(cfg: Config, llm: Arc<dyn Llm>) -> Result<Arc<Engine>> {
        Self::build(cfg, None, Some(llm))
    }

    fn build(cfg: Config, workspace: Option<PathBuf>, llm_override: Option<Arc<dyn Llm>>) -> Result<Arc<Engine>> {
        let emb: Arc<dyn Embedder> = Arc::from(build_embedder(&cfg)?);
        let llm: Option<Arc<dyn Llm>> = llm_override.or_else(|| build_llm(&cfg).map(Arc::from));
        let tenants = Tenants::open(workspace.as_ref().map(|w| w.join("tenants.json")))?;
        Ok(Arc::new(Engine { cfg: Arc::new(cfg), tenants, emb, llm, spaces: Mutex::new(HashMap::new()), tasks: Mutex::new(HashMap::new()), workspace }))
    }

    pub fn space(&self, account: &str) -> Result<Arc<Space>> {
        let mut m = self.spaces.lock().unwrap();
        if let Some(s) = m.get(account) {
            return Ok(s.clone());
        }
        if account.is_empty() || !account.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            return Err(Error::invalid(format!("非法 account 名: {account:?}")));
        }
        let s = match &self.workspace {
            Some(w) => Space::open(&w.join("accounts").join(account).join("hippo.db"), self.emb.clone(), self.llm.clone(), self.cfg.clone())?,
            None => Space::open_memory(self.emb.clone(), self.llm.clone(), self.cfg.clone())?,
        };
        let s = Arc::new(s);
        m.insert(account.to_string(), s.clone());
        Ok(s)
    }

    pub fn drop_account(&self, account: &str) -> Result<()> {
        self.spaces.lock().unwrap().remove(account);
        if let Some(w) = &self.workspace {
            let d = w.join("accounts").join(account);
            if d.exists() {
                std::fs::remove_dir_all(d)?;
            }
        }
        Ok(())
    }

    pub fn llm(&self) -> Option<Arc<dyn Llm>> {
        self.llm.clone()
    }

    pub fn has_llm(&self) -> bool {
        self.llm.is_some()
    }
    pub fn embedding_signature(&self) -> String {
        self.emb.signature()
    }

    /// 后台预热 embedding 模型（本地模型首次要下载约 100MB）：长驻进程（GUI / 服务端）启动时调用，
    /// 免得到第一次导入才开始等；CLI 短命令不要调。失败不报错，原因在 `system.status` 的
    /// `embedding_state` / `embedding_error` 里，下次真正使用时还会自动重试
    pub fn warm_up(&self) {
        let emb = self.emb.clone();
        std::thread::spawn(move || emb.warm_up());
    }

    /// 起后台任务，立即返回 task_id
    pub fn spawn_task(self: &Arc<Self>, kind: &str, f: impl FnOnce() -> Result<Value> + Send + 'static) -> String {
        let id = gen_id("task_");
        let t = now();
        self.tasks.lock().unwrap().insert(id.clone(), TaskRec { id: id.clone(), kind: kind.into(), status: "running".into(), result: Value::Null, error: String::new(), created: t, updated: t });
        let me = self.clone();
        let tid = id.clone();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::internal("任务 panic")));
            let mut m = me.tasks.lock().unwrap();
            if let Some(rec) = m.get_mut(&tid) {
                rec.updated = now();
                match r {
                    Ok(v) => {
                        rec.status = "done".into();
                        rec.result = v;
                    }
                    Err(e) => {
                        rec.status = "failed".into();
                        rec.error = e.to_string();
                    }
                }
            }
        });
        id
    }

    pub fn task(&self, id: &str) -> Option<TaskRec> {
        self.tasks.lock().unwrap().get(id).cloned()
    }

    pub fn tasks(&self) -> Vec<TaskRec> {
        let mut v: Vec<TaskRec> = self.tasks.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|t| std::cmp::Reverse(t.created));
        v
    }

    /// 等所有后台任务结束；超时返回 false
    pub fn wait_tasks(&self, timeout_secs: u64) -> bool {
        let start = std::time::Instant::now();
        loop {
            if !self.tasks.lock().unwrap().values().any(|t| t.status == "running") {
                return true;
            }
            if start.elapsed().as_secs() >= timeout_secs {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }
}
