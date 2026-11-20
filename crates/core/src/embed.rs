//! Embedding 与 LLM（VLM）的可插拔后端。
//! - `hash`：特征哈希（带符号），离线、确定性，只有词面相似度；
//! - `local`：进程内本地模型（fastembed 的 candle 后端，默认 BAAI/bge-small-zh-v1.5，需 feature `local-embed`）；
//! - `openai`：OpenAI 兼容 `/embeddings`（OpenAI / Ollama / 火山 Ark 等）。

use crate::config::{Config, ModelConf};
use crate::error::{Error, Result};
use crate::text::tokenize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub trait Embedder: Send + Sync {
    fn dim(&self) -> usize;
    /// 签名写入库里，换模型后能发现向量不兼容
    fn signature(&self) -> String;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// 模型状态：`ready` 可用；`pending` 还没加载；`loading` 正在下载 / 加载；
    /// `failed` 上次加载失败（带原因，下次使用会自动重试）。哈希 / 远程后端恒为 ready
    fn status(&self) -> (&'static str, String) {
        ("ready", String::new())
    }
    /// 后台预热：提前下载 / 加载模型，免得到第一次导入才开始等
    fn warm_up(&self) {}
}

pub fn l2_normalize(v: &mut [f32]) {
    let n: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 1e-12 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn fnv(s: &str, seed: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325 ^ seed.wrapping_mul(0x100000001b3);
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // 最终混合，避免低位相关
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^ (h >> 33)
}

pub struct HashEmbedder {
    pub dim: usize,
}

impl HashEmbedder {
    pub fn new(dim: usize) -> Self {
        Self { dim: dim.max(64) }
    }

    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut v = vec![0f32; self.dim];
        let mut counts: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
        for t in tokenize(text) {
            *counts.entry(t).or_insert(0.0) += 1.0;
        }
        for (tok, c) in counts {
            let w = 1.0 + c.ln();
            // CJK 双字词与长英文词信息量更大
            let len = tok.chars().count();
            let w = if len >= 2 && tok.chars().all(|c| !c.is_ascii()) { w * 1.5 } else { w };
            self.add(&mut v, &tok, w);
            // 英文词补充字符三元组，容忍词形变化（deploy / deployment）
            if tok.is_ascii() && len >= 5 {
                let cs: Vec<char> = tok.chars().collect();
                for g in cs.windows(3) {
                    let g: String = g.iter().collect();
                    self.add(&mut v, &format!("#{g}"), w * 0.25);
                }
            }
        }
        l2_normalize(&mut v);
        v
    }

    fn add(&self, v: &mut [f32], tok: &str, w: f32) {
        let h = fnv(tok, 1);
        let idx = (h % self.dim as u64) as usize;
        let sign = if fnv(tok, 2) & 1 == 0 { 1.0 } else { -1.0 };
        v[idx] += sign * w;
    }
}

impl Embedder for HashEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }
    fn signature(&self) -> String {
        format!("hash:{}", self.dim)
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

pub struct OpenAiEmbedder {
    conf: ModelConf,
}

impl OpenAiEmbedder {
    pub fn new(conf: ModelConf) -> Result<Self> {
        if conf.api_base.is_empty() || conf.model.is_empty() || conf.dimension == 0 {
            return Err(Error::invalid("embedding.provider=openai 需要配置 api_base、model、dimension"));
        }
        Ok(Self { conf })
    }
}

impl Embedder for OpenAiEmbedder {
    fn dim(&self) -> usize {
        self.conf.dimension
    }
    fn signature(&self) -> String {
        format!("openai:{}:{}", self.conf.model, self.conf.dimension)
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let url = format!("{}/embeddings", self.conf.api_base.trim_end_matches('/'));
        let mut out = Vec::with_capacity(texts.len());
        for batch in texts.chunks(32) {
            let inputs: Vec<String> = batch.iter().map(|t| crate::text::truncate_chars(t, 6000)).collect();
            let mut req = ureq::post(&url).set("Content-Type", "application/json");
            if !self.conf.api_key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {}", self.conf.api_key));
            }
            let resp: Value = req
                .send_json(json!({"model": self.conf.model, "input": inputs}))
                .map_err(|e| Error::internal(format!("embedding 请求失败: {e}")))?
                .into_json()?;
            let data = resp["data"].as_array().ok_or_else(|| Error::internal(format!("embedding 响应异常: {resp}")))?;
            let mut items: Vec<(usize, Vec<f32>)> = data
                .iter()
                .map(|d| {
                    let ix = d["index"].as_u64().unwrap_or(0) as usize;
                    let v = d["embedding"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect()).unwrap_or_default();
                    (ix, v)
                })
                .collect();
            items.sort_by_key(|(i, _)| *i);
            for (_, mut v) in items {
                if v.len() != self.conf.dimension {
                    return Err(Error::internal(format!("embedding 维度 {} 与配置 {} 不符", v.len(), self.conf.dimension)));
                }
                l2_normalize(&mut v);
                out.push(v);
            }
        }
        Ok(out)
    }
}

/// 只缓存成功结果的惰性初始化：失败不缓存，下次调用会重试。
/// 持锁执行初始化，所以并发调用只会加载一次。
/// 不用 `OnceLock`：它会把失败也永久缓存，本地模型首次下载失败（没网 / 被墙）后，
/// 网络恢复了每次导入还是旧错误，必须重启应用。
/// 状态（就绪 / 加载中 / 失败）单独用原子量和小锁记录：下载可能持续几十秒，
/// 此时界面轮询状态不能被加载用的锁挡住。
#[cfg_attr(not(feature = "local-embed"), allow(dead_code))]
pub(crate) struct Lazy<T> {
    cell: Mutex<Option<Arc<T>>>,
    ready: std::sync::atomic::AtomicBool,
    busy: std::sync::atomic::AtomicBool,
    error: Mutex<String>,
}

#[cfg_attr(not(feature = "local-embed"), allow(dead_code))]
impl<T> Lazy<T> {
    pub(crate) fn new() -> Self {
        Self { cell: Mutex::new(None), ready: Default::default(), busy: Default::default(), error: Mutex::new(String::new()) }
    }

    pub(crate) fn get_or_try_init(&self, init: impl FnOnce() -> Result<T>) -> Result<Arc<T>> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut g = self.cell.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = g.as_ref() {
            return Ok(v.clone());
        }
        self.busy.store(true, SeqCst);
        let r = init();
        self.busy.store(false, SeqCst);
        match r {
            Ok(v) => {
                let v = Arc::new(v);
                *g = Some(v.clone());
                self.error.lock().unwrap_or_else(|e| e.into_inner()).clear();
                self.ready.store(true, SeqCst);
                Ok(v)
            }
            Err(e) => {
                *self.error.lock().unwrap_or_else(|e| e.into_inner()) = e.to_string();
                Err(e)
            }
        }
    }

    /// 当前状态，不触发加载、不等待加载
    pub(crate) fn status(&self) -> (&'static str, String) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.ready.load(SeqCst) {
            return ("ready", String::new());
        }
        if self.busy.load(SeqCst) {
            return ("loading", String::new());
        }
        let e = self.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if e.is_empty() { ("pending", String::new()) } else { ("failed", e) }
    }
}

const LOCAL_DEFAULT_MODEL: &str = "BAAI/bge-small-zh-v1.5";
const LOCAL_DEFAULT_DIM: usize = 512;

/// 本地模型：首次 embed 时才加载（可能要下载权重），构建本身不联网。
pub struct LocalEmbedder {
    model: String,
    dim: usize,
    #[cfg(feature = "local-embed")]
    inner: Lazy<fastembed::BertTextEmbedding>,
}

impl LocalEmbedder {
    pub fn new(conf: &ModelConf) -> Self {
        Self {
            model: if conf.model.is_empty() { LOCAL_DEFAULT_MODEL.into() } else { conf.model.clone() },
            dim: if conf.dimension == 0 { LOCAL_DEFAULT_DIM } else { conf.dimension },
            #[cfg(feature = "local-embed")]
            inner: Lazy::new(),
        }
    }
}

impl Embedder for LocalEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }
    fn signature(&self) -> String {
        format!("local:{}:{}", self.model, self.dim)
    }
    #[cfg(feature = "local-embed")]
    fn status(&self) -> (&'static str, String) {
        self.inner.status()
    }
    #[cfg(feature = "local-embed")]
    fn warm_up(&self) {
        // 失败不报：原因记在状态里，界面能看到，下次真正使用时还会自动重试
        let _ = self.embed(&["预热".to_string()]);
    }
    #[cfg(feature = "local-embed")]
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let model = self.inner.get_or_try_init(|| {
            // fastembed 默认把缓存建在当前目录，换目录运行会重复下载；固定到配置目录下
            if std::env::var_os("FASTEMBED_CACHE_DIR").is_none() {
                // SAFETY: 设置发生在持有 Lazy 内部锁时，同一时刻只有一个线程在这里；
                // 此时没有其他线程在读写该变量（模型加载前不会有 fastembed 的调用）
                unsafe { std::env::set_var("FASTEMBED_CACHE_DIR", crate::config::home_dir().join("models")) };
            }
            fastembed::BertTextEmbedding::from_hf(&self.model, &candle_core::Device::Cpu, candle_core::DType::F32, 512)
                .map_err(|e| Error::internal(format!("加载本地模型 {} 失败（首次使用需联网下载，可设 HF_ENDPOINT 使用镜像；网络恢复后重试即可，无需重启）: {e}", self.model)))
        })?;
        let mut out = Vec::with_capacity(texts.len());
        for batch in texts.chunks(16) {
            let inputs: Vec<String> = batch.iter().map(|t| crate::text::truncate_chars(t, 1500)).collect();
            let vecs = model.embed(&inputs).map_err(|e| Error::internal(format!("本地 embedding 失败: {e}")))?;
            for mut v in vecs {
                if v.len() != self.dim {
                    return Err(Error::internal(format!("本地模型维度 {} 与配置 {} 不符，请修正 embedding.dimension", v.len(), self.dim)));
                }
                l2_normalize(&mut v);
                out.push(v);
            }
        }
        Ok(out)
    }
    #[cfg(not(feature = "local-embed"))]
    fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Err(Error::invalid("此构建未包含本地模型（需启用 feature local-embed）"))
    }
}

pub fn build_embedder(cfg: &Config) -> Result<Box<dyn Embedder>> {
    match cfg.embedding.provider.as_str() {
        "" | "hash" => Ok(Box::new(HashEmbedder::new(if cfg.embedding.dimension == 0 { 512 } else { cfg.embedding.dimension }))),
        "local" => Ok(Box::new(LocalEmbedder::new(&cfg.embedding))),
        "openai" | "ollama" | "volcengine" => Ok(Box::new(OpenAiEmbedder::new(cfg.embedding.clone())?)),
        p => Err(Error::invalid(format!("未知 embedding.provider: {p}"))),
    }
}

/// 对话模型（VLM）。用于 L0/L1 摘要、记忆提取、查询规划；失败时调用方回退到规则。
pub trait Llm: Send + Sync {
    fn chat(&self, system: &str, user: &str) -> Result<String>;
}

pub struct OpenAiLlm {
    conf: ModelConf,
}

impl Llm for OpenAiLlm {
    fn chat(&self, system: &str, user: &str) -> Result<String> {
        let url = format!("{}/chat/completions", self.conf.api_base.trim_end_matches('/'));
        let mut req = ureq::post(&url).set("Content-Type", "application/json");
        if !self.conf.api_key.is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", self.conf.api_key));
        }
        let resp: Value = req
            .send_json(json!({"model": self.conf.model, "temperature": 0.1, "messages": [
                {"role": "system", "content": system}, {"role": "user", "content": user}]}))
            .map_err(|e| Error::internal(format!("LLM 请求失败: {e}")))?
            .into_json()?;
        resp["choices"][0]["message"]["content"].as_str().map(|s| s.to_string()).ok_or_else(|| Error::internal(format!("LLM 响应异常: {resp}")))
    }
}

/// Anthropic 原生 Messages API（`POST {base}/v1/messages`，头 `x-api-key` + `anthropic-version`）。
/// 也兼容把 Anthropic 协议转发出来的代理。key 为空时读环境变量，避免把密钥写进配置文件。
pub struct AnthropicLlm {
    conf: ModelConf,
}

pub(crate) fn anthropic_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/v1/messages") {
        b.to_string()
    } else if b.ends_with("/v1") {
        format!("{b}/messages")
    } else {
        format!("{b}/v1/messages")
    }
}

pub(crate) fn resolve_anthropic_key(conf_key: &str, env_key: Option<&str>) -> String {
    if conf_key.is_empty() { env_key.unwrap_or_default().to_string() } else { conf_key.to_string() }
}

/// 取出响应里所有 text 块拼起来（跳过 thinking 等块）；服务端返回的错误信息原样带出
pub(crate) fn parse_anthropic_response(resp: &Value) -> Result<String> {
    if resp["type"] == "error" {
        return Err(Error::internal(format!("LLM 返回错误: {}", resp["error"]["message"].as_str().unwrap_or("未知"))));
    }
    let text: String = resp["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect()).unwrap_or_default();
    if text.is_empty() {
        return Err(Error::internal(format!("LLM 响应异常: {resp}")));
    }
    Ok(text)
}

impl Llm for AnthropicLlm {
    fn chat(&self, system: &str, user: &str) -> Result<String> {
        let env = std::env::var("ANTHROPIC_API_KEY").ok().or_else(|| std::env::var("ANTHROPIC_AUTH_TOKEN").ok());
        let key = resolve_anthropic_key(&self.conf.api_key, env.as_deref());
        let mut req = ureq::post(&anthropic_url(&self.conf.api_base)).set("Content-Type", "application/json").set("anthropic-version", "2023-06-01");
        if !key.is_empty() {
            req = req.set("x-api-key", &key);
        }
        let resp: Value = match req.send_json(json!({"model": self.conf.model, "max_tokens": 4096, "temperature": 0.1, "system": system,
            "messages": [{"role": "user", "content": user}]}))
        {
            Ok(r) => r.into_json()?,
            // 4xx/5xx 时服务端通常带 JSON 错误体，读出来比「status code 401」有用
            Err(ureq::Error::Status(_, r)) => r.into_json().unwrap_or(Value::Null),
            Err(e) => return Err(Error::internal(format!("LLM 请求失败: {e}"))),
        };
        parse_anthropic_response(&resp)
    }
}

pub fn build_llm(cfg: &Config) -> Option<Box<dyn Llm>> {
    let c = &cfg.vlm;
    if c.provider.is_empty() || c.api_base.is_empty() || c.model.is_empty() {
        return None;
    }
    match c.provider.as_str() {
        "anthropic" => Some(Box::new(AnthropicLlm { conf: c.clone() })),
        _ => Some(Box::new(OpenAiLlm { conf: c.clone() })),
    }
}

/// 从 LLM 回复里抠出 JSON（容忍 ```json 围栏与前后废话）
pub fn extract_json(s: &str) -> Option<Value> {
    let start = s.find(['[', '{'])?;
    let end = s.rfind([']', '}'])?;
    if end < start {
        return None;
    }
    serde_json::from_str(&s[start..=end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 为什么单独测：本地模型首次使用要联网下载。若失败被永久缓存，网络恢复后每次导入都还是旧错误，
    // 必须重启应用才能恢复；并发导入时若各自下载，会重复下载上百 MB。
    #[test]
    fn lazy_retries_after_failure_and_caches_only_success() {
        let calls = AtomicUsize::new(0);
        let lazy: Lazy<String> = Lazy::new();
        let r = lazy.get_or_try_init(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(Error::internal("没网"))
        });
        assert!(r.err().unwrap().to_string().contains("没网"));
        let r = lazy.get_or_try_init(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok("模型".to_string())
        });
        assert_eq!(*r.unwrap(), "模型", "上一次失败不能被缓存，网络恢复后应当重试成功");
        let r = lazy.get_or_try_init(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok("不该再加载".to_string())
        });
        assert_eq!(*r.unwrap(), "模型", "成功后不再重新加载");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn lazy_status_goes_pending_loading_failed_ready_without_blocking() {
        let lazy: Arc<Lazy<u8>> = Arc::new(Lazy::new());
        assert_eq!(lazy.status().0, "pending");
        // 加载进行中：另一个线程读状态必须立刻返回 loading，不能被加载锁挡住
        let l2 = lazy.clone();
        let h = std::thread::spawn(move || l2.get_or_try_init(|| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            Err(Error::internal("下载失败：timeout"))
        }));
        std::thread::sleep(std::time::Duration::from_millis(60));
        let t = std::time::Instant::now();
        assert_eq!(lazy.status().0, "loading");
        assert!(t.elapsed() < std::time::Duration::from_millis(100), "读状态不能等加载结束");
        assert!(h.join().unwrap().is_err());
        let (st, err) = lazy.status();
        assert_eq!(st, "failed");
        assert!(err.contains("timeout"), "失败原因要带出来给界面显示：{err}");
        lazy.get_or_try_init(|| Ok(1)).unwrap();
        assert_eq!(lazy.status(), ("ready", String::new()), "重试成功后状态回到 ready，旧错误清掉");
    }

    #[test]
    fn lazy_loads_once_under_concurrency() {
        let calls = Arc::new(AtomicUsize::new(0));
        let lazy: Arc<Lazy<usize>> = Arc::new(Lazy::new());
        let handles: Vec<_> = (0..6)
            .map(|_| {
                let (calls, lazy) = (calls.clone(), lazy.clone());
                std::thread::spawn(move || {
                    *lazy
                        .get_or_try_init(|| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(80));
                            Ok(7)
                        })
                        .unwrap()
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), 7);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "并发调用只能下载 / 加载一次");
    }

    #[test]
    fn hash_similarity_orders_correctly() {
        let e = HashEmbedder::new(512);
        let q = e.embed_one("如何部署向量数据库");
        let a = e.embed_one("向量数据库的部署步骤");
        let b = e.embed_one("今天天气很好适合出去玩");
        assert!(dot(&q, &a) > dot(&q, &b) + 0.2, "{} vs {}", dot(&q, &a), dot(&q, &b));
        let n: f32 = q.iter().map(|x| x * x).sum();
        assert!((n - 1.0).abs() < 1e-4);
    }

    #[test]
    fn english_stem_tolerance() {
        let e = HashEmbedder::new(512);
        let s1 = dot(&e.embed_one("deploy server"), &e.embed_one("deployment of servers"));
        let s2 = dot(&e.embed_one("deploy server"), &e.embed_one("banana smoothie recipe"));
        assert!(s1 > s2);
    }

    /// provider=local 必须被识别（不能报"未知 provider"），并带默认模型与维度；
    /// 构建时不加载模型（懒加载），所以这里不需要联网。
    #[test]
    fn local_provider_is_recognized() {
        let mut cfg = Config::default();
        cfg.embedding.provider = "local".into();
        match build_embedder(&cfg) {
            Ok(e) => {
                assert_eq!(e.dim(), 512);
                assert_eq!(e.signature(), "local:BAAI/bge-small-zh-v1.5:512");
            }
            Err(err) => assert!(!err.to_string().contains("未知"), "{err}"),
        }
    }

    /// 真实模型：需联网下载 ~100MB，手动跑 `cargo test -p hippo_core -- --ignored`
    #[cfg(feature = "local-embed")]
    #[test]
    #[ignore]
    fn local_model_semantic_order() {
        let mut cfg = Config::default();
        cfg.embedding.provider = "local".into();
        let e = build_embedder(&cfg).unwrap();
        let v = e.embed(&["如何给向量数据库建索引".into(), "HNSW 近似最近邻索引的构建方法".into(), "今天晚饭吃什么".into()]).unwrap();
        assert_eq!(v[0].len(), 512);
        assert!(dot(&v[0], &v[1]) > dot(&v[0], &v[2]) + 0.2);
    }

    #[test]
    fn json_extraction() {
        assert!(extract_json("好的:\n```json\n[{\"a\":1}]\n```").is_some());
        assert!(extract_json("没有 json").is_none());
    }

    // ───── Anthropic 原生接口（#4）─────
    // 为什么单独测：这条路径只有真实服务能最终验证，所以把 URL / 请求体 / 响应解析拆成纯函数，
    // 再用本地假服务确认真的发出了 `POST /v1/messages` + `x-api-key` + `anthropic-version`。
    // 错了在 UI 上的样子：配置了 anthropic 的 VLM 却一直静默回退到规则摘要。

    #[test]
    fn anthropic_url_handles_base_variants() {
        assert_eq!(anthropic_url("https://api.anthropic.com"), "https://api.anthropic.com/v1/messages");
        assert_eq!(anthropic_url("https://api.anthropic.com/"), "https://api.anthropic.com/v1/messages");
        assert_eq!(anthropic_url("https://proxy.example/v1"), "https://proxy.example/v1/messages");
        assert_eq!(anthropic_url("https://proxy.example/v1/messages"), "https://proxy.example/v1/messages");
    }

    #[test]
    fn anthropic_response_joins_text_blocks_and_reports_errors() {
        let ok = json!({"content": [{"type": "thinking", "thinking": "..."}, {"type": "text", "text": "你好，"}, {"type": "text", "text": "世界"}]});
        assert_eq!(parse_anthropic_response(&ok).unwrap(), "你好，世界");
        let err = json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}});
        assert!(parse_anthropic_response(&err).unwrap_err().to_string().contains("invalid x-api-key"));
        assert!(parse_anthropic_response(&json!({"content": []})).is_err());
    }

    #[test]
    fn anthropic_key_falls_back_to_environment() {
        assert_eq!(resolve_anthropic_key("conf-key", Some("env-key")), "conf-key");
        assert_eq!(resolve_anthropic_key("", Some("env-key")), "env-key");
        assert_eq!(resolve_anthropic_key("", None), "");
    }

    #[test]
    fn anthropic_llm_sends_native_request_to_local_server() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(pos) = text.find("\r\n\r\n") {
                    let len: usize = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let body = r#"{"content":[{"type":"text","text":"{\"abstract\":\"好\"}"}]}"#;
            write!(sock, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            String::from_utf8_lossy(&buf).to_string()
        });
        let llm = AnthropicLlm {
            conf: ModelConf { provider: "anthropic".into(), model: "claude-sonnet-5-5".into(), api_base: format!("http://127.0.0.1:{port}"), api_key: "test-key".into(), dimension: 0 },
        };
        let out = llm.chat("系统提示", "用户问题").unwrap();
        assert_eq!(out, "{\"abstract\":\"好\"}");
        let req = server.join().unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /v1/messages "), "{req}");
        assert!(lower.contains("x-api-key: test-key"), "{req}");
        assert!(lower.contains("anthropic-version: 2023-06-01"), "{req}");
        let body: Value = serde_json::from_str(&req[req.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert_eq!(body["system"], "系统提示");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "用户问题");
        assert!(body["max_tokens"].as_u64().unwrap() > 0);
    }
}
