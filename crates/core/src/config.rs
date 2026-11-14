//! 配置：`~/.hippo/hippo.conf`（服务/内核）与 `hippo-cli.conf`（CLI 客户端）。
//! 环境变量 `HIPPO_HOME` 可改配置目录（测试用）。

use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HIPPO_HOME") {
        return PathBuf::from(h);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".hippo")
}

pub fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(p)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConf {
    pub workspace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ModelConf {
    /// embedding: hash | local（进程内 bge 模型）| openai（OpenAI 兼容：OpenAI / Ollama / 火山 Ark ...）；vlm: 空 | openai（OpenAI 兼容）| anthropic（原生 Messages API，api_key 留空则读 ANTHROPIC_API_KEY）
    pub provider: String,
    pub model: String,
    pub api_base: String,
    pub api_key: String,
    pub dimension: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConf {
    pub host: String,
    pub port: u16,
    /// 为空表示不鉴权（仅限本机开发）
    pub root_api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RetrievalConf {
    /// 分数传播系数：score = alpha*子分 + (1-alpha)*父分
    pub alpha: f32,
    /// BM25 混合权重，0 关闭
    pub hybrid_weight: f32,
    pub score_threshold: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub storage: StorageConf,
    pub embedding: ModelConf,
    pub vlm: ModelConf,
    pub server: ServerConf,
    pub retrieval: RetrievalConf,
    /// 导入目录时并行处理文件的线程数；0 = 自动（CPU 核数，最多 4）
    pub ingest_threads: usize,
}

impl Default for StorageConf {
    fn default() -> Self {
        Self { workspace: home_dir().join("data").to_string_lossy().into_owned() }
    }
}
impl Default for ServerConf {
    fn default() -> Self {
        Self { host: "127.0.0.1".into(), port: 1933, root_api_key: String::new() }
    }
}
impl Default for RetrievalConf {
    fn default() -> Self {
        Self { alpha: 0.5, hybrid_weight: 0.25, score_threshold: 0.0 }
    }
}

impl Config {
    /// 离线 hash embedding，无 VLM（测试与无本地模型的构建使用）
    pub fn offline_default() -> Self {
        Config { embedding: ModelConf { provider: "hash".into(), dimension: 512, ..Default::default() }, ..Default::default() }
    }

    /// 运行时默认：带本地模型的构建用 local（bge-small-zh，512 维），否则退回 hash。
    /// 测试请用 `offline_default`，避免联网下载模型。
    pub fn recommended() -> Self {
        if cfg!(feature = "local-embed") {
            Config { embedding: ModelConf { provider: "local".into(), dimension: 512, ..Default::default() }, ..Default::default() }
        } else {
            Self::offline_default()
        }
    }

    pub fn path() -> PathBuf {
        home_dir().join("hippo.conf")
    }

    pub fn load() -> Result<Self> {
        match std::fs::read_to_string(Self::path()) {
            Ok(s) => {
                let mut c: Config = serde_json::from_str(&s)?;
                if c.embedding.provider.is_empty() {
                    c.embedding = Self::recommended().embedding;
                }
                if c.embedding.dimension == 0 && matches!(c.embedding.provider.as_str(), "hash" | "local") {
                    c.embedding.dimension = 512;
                }
                Ok(c)
            }
            Err(_) => Ok(Self::recommended()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn workspace(&self) -> PathBuf {
        expand(&self.storage.workspace)
    }
}

/// CLI 客户端配置
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CliConfig {
    pub url: String,
    pub api_key: String,
    pub account: String,
    pub user: String,
    pub agent: String,
}

impl CliConfig {
    pub fn path() -> PathBuf {
        home_dir().join("hippo-cli.conf")
    }
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 没有配置文件 / provider 留空时，默认应是本地语义模型而不是 hash
    #[test]
    fn recommended_defaults_to_local_model() {
        let c = Config::recommended();
        assert_eq!(c.embedding.provider, if cfg!(feature = "local-embed") { "local" } else { "hash" });
        assert_eq!(c.embedding.dimension, 512);
    }

    #[test]
    fn offline_default_stays_hash() {
        assert_eq!(Config::offline_default().embedding.provider, "hash");
    }
}
