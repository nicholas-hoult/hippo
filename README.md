# hippo

给 AI Agent 用的上下文数据库（hippo:// 文件系统范式），Rust 实现，附 GPUI 桌面客户端。

把 Agent 需要的知识、记忆、技能统一放进一棵 `hippo://` 文件系统树；每个节点有三层内容：
**L0 摘要**（一句话）、**L1 概览**、**L2 正文**；检索时先在目录层级里递归下钻，再按需读正文。

## 组成

| crate | 说明 |
|---|---|
| `crates/core` | 内核：文件系统、HNSW + BM25 混合索引、`find`/`search`、会话与记忆、多租户 |
| `crates/cli` | `hippo` 命令行 + `hippo-server` HTTP 服务 |
| `crates/app` | GPUI 桌面客户端（内嵌内核） |

## 快速开始

```bash
cargo build --release
target/release/hippo add-resource ./docs --name kb      # 导入目录，自动生成 L0/L1 与向量
target/release/hippo tree hippo://resources
target/release/hippo find "怎么部署"                      # 目录递归检索
target/release/hippo abstract hippo://resources/kb      # 读 L0
S=$(target/release/hippo session new)
target/release/hippo session add $S "我叫张三，我喜欢用 Rust"
target/release/hippo session commit $S --wait            # 归档 + 提取记忆
target/release/hippo find "用户偏好" --type memory
```

服务模式：

```bash
hippo-server init                 # 生成 ~/.hippo/hippo.conf（含 root_api_key）
hippo-server --port 1933
hippo config set url http://127.0.0.1:1933 && hippo config set api_key <key>
```

HTTP：`POST /api/v1/<op>`（如 `search.find`），头 `X-API-Key`，响应 `{status, result|error}`。

## 配置 `~/.hippo/hippo.conf`

默认离线可用（`hash` embedding，只有词面相似度）。要语义检索请配 OpenAI 兼容的 embedding，要更好的摘要/记忆提取请配 `vlm`：

```json
{
  "embedding": {"provider": "openai", "model": "text-embedding-3-small", "api_base": "https://api.openai.com/v1", "api_key": "...", "dimension": 1536},
  "vlm": {"provider": "openai", "model": "gpt-4o-mini", "api_base": "https://api.openai.com/v1", "api_key": "..."}
}
```

Ollama / 火山 Ark 同样走 OpenAI 兼容接口。换 embedding 模型后启动时自动重建向量。

## 与同类产品的差异

- 存储是 SQLite + 自写 HNSW，不兼容其数据格式；
- 无 VLM 时摘要和记忆提取退化为规则，质量低于官方；
- 未实现：HippoBot（`--with-bot`）、`hippo compile`、PDF/Office 解析、Python/Go/TS SDK。
