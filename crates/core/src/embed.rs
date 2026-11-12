//! Embedding 与 LLM（VLM）的可插拔后端。
//! - `hash`：特征哈希（带符号），离线、确定性，只有词面相似度；
//! - `local`：进程内本地模型（fastembed 的 candle 后端，默认 BAAI/bge-small-zh-v1.5，需 feature `local-embed`）；
//! - `openai`：OpenAI 兼容 `/embeddings`（OpenAI / Ollama / 火山 Ark 等）。

use crate::config::{Config, ModelConf};
use crate::error::{Error, Result};
use crate::text::tokenize;
use serde_json::{Value, json};

pub trait Embedder: Send + Sync {
    fn dim(&self) -> usize;
    /// 签名写入库里，换模型后能发现向量不兼容
    fn signature(&self) -> String;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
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

const LOCAL_DEFAULT_MODEL: &str = "BAAI/bge-small-zh-v1.5";
const LOCAL_DEFAULT_DIM: usize = 512;

/// 本地模型：首次 embed 时才加载（可能要下载权重），构建本身不联网。
pub struct LocalEmbedder {
    model: String,
    dim: usize,
    #[cfg(feature = "local-embed")]
    inner: std::sync::OnceLock<std::result::Result<fastembed::BertTextEmbedding, String>>,
}

impl LocalEmbedder {
    pub fn new(conf: &ModelConf) -> Self {
        Self {
            model: if conf.model.is_empty() { LOCAL_DEFAULT_MODEL.into() } else { conf.model.clone() },
            dim: if conf.dimension == 0 { LOCAL_DEFAULT_DIM } else { conf.dimension },
            #[cfg(feature = "local-embed")]
            inner: std::sync::OnceLock::new(),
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
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let model = self
            .inner
            .get_or_init(|| {
                // fastembed 默认把缓存建在当前目录，换目录运行会重复下载；固定到配置目录下
                if std::env::var_os("FASTEMBED_CACHE_DIR").is_none() {
                    // SAFETY: 仅在模型首次加载时、由 OnceLock 保证只执行一次；此时没有其他线程读写该变量
                    unsafe { std::env::set_var("FASTEMBED_CACHE_DIR", crate::config::home_dir().join("models")) };
                }
                fastembed::BertTextEmbedding::from_hf(&self.model, &candle_core::Device::Cpu, candle_core::DType::F32, 512)
                    .map_err(|e| format!("加载本地模型 {} 失败（首次使用需联网下载，可设 HF_ENDPOINT 使用镜像）: {e}", self.model))
            })
            .as_ref()
            .map_err(|e| Error::internal(e.clone()))?;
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

pub fn build_llm(cfg: &Config) -> Option<Box<dyn Llm>> {
    let c = &cfg.vlm;
    if c.provider.is_empty() || c.api_base.is_empty() || c.model.is_empty() {
        return None;
    }
    Some(Box::new(OpenAiLlm { conf: c.clone() }))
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
}
