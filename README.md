# hippo

给 AI Agent 用的上下文数据库，Rust 实现，附 GPUI 桌面客户端。

把 Agent 需要的知识、记忆、技能统一放进一棵 `hippo://` 文件系统树；每个节点有三层内容：
**L0 摘要**（一句话）、**L1 概览**、**L2 正文**；检索时先在目录层级里递归下钻，再按需读正文。

## 背景

hippo 来自做 UBot（自托管的个人 AI Bot 平台）底层时的一个需要：Bot 要有地方存放知识、记忆和技能，并且能按目录一层层找下去，而不是把所有内容一次塞进提示词。
它做成了独立的项目，命令行、HTTP 服务和桌面客户端都可以单独使用。

## 界面

桌面客户端（GPUI）内嵌内核，直接读写本地数据目录。

![概览：hippo:// 目录树、文件 / 目录 / 向量 / 记忆数量与四个入口](screenshots/overview.jpg)

**检索**：支持递归检索（find）、会话感知（search）、正文匹配（grep）、路径匹配（glob）；每条结果带分数、层级（L0 / L1 / L2）和匹配原因。

![检索：「怎么部署」命中三条资源，标出分数、层级与匹配原因](screenshots/search.jpg)

**记忆**：按用户记忆（profile / preferences / entities / events）和智能体记忆（cases / patterns）分类；提交会话后，长期记忆写到这里。

![记忆：用户记忆与智能体记忆的分类，以及记忆提取预览](screenshots/memory.jpg)

**状态**：索引、后台任务、`.hippack` 导出与导入、配置（api_key 已遮罩）。

![状态：概览数字、导出 / 导入 .hippack、配置](screenshots/status.jpg)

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

默认使用内置的本地 embedding 模型（bge-small-zh-v1.5，fastembed 纯 Rust 后端，离线可用）；也可以改用 OpenAI 兼容的 embedding。要更好的摘要 / 记忆提取请配 `vlm`（OpenAI 兼容接口或 Anthropic Messages API）：

```json
{
  "embedding": {"provider": "openai", "model": "text-embedding-3-small", "api_base": "https://api.openai.com/v1", "api_key": "...", "dimension": 1536},
  "vlm": {"provider": "openai", "model": "gpt-4o-mini", "api_base": "https://api.openai.com/v1", "api_key": "..."}
}
```

Ollama / 火山 Ark 同样走 OpenAI 兼容接口。换 embedding 模型后启动时自动重建向量。

## 其他能力

- `hippo compile`：重建子树的 L0/L1 与向量，并刷新目录摘要
- 导入 PDF 与 Office（docx / pptx / xlsx）时提取正文
- 内置 Bot：`hippo-server --with-bot` 后提供 `POST /api/v1/bot/chat` 与网页 `/bot`
- SDK：`sdk/python`、`sdk/typescript`（HTTP API 的薄封装）

## 已知局限

- 存储是 SQLite + 自写 HNSW，数据量很大时还没做过压测；
- 没有配置 VLM 时，摘要和记忆提取退化为规则，质量明显下降；
- 早期版本（0.1），只在 macOS 上开发和测试。

## 许可

MIT 或 Apache-2.0 双协议，任选其一（见 `LICENSE-MIT`、`LICENSE-APACHE`）。
