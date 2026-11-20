//! 会话：消息存 `hippo://session/<id>/messages.jsonl`，commit 时归档到 `history/archive_NNN/`
//! 并提取记忆。消息本身不进向量库（no_index），归档摘要进。

use crate::error::{Error, Result};
use crate::memory::Msg;
use crate::space::{Space, WriteOpts};
use crate::tenancy::{Ctx, Role};
use crate::text::truncate_chars;
use crate::uri;
use crate::util::{gen_id, iso, now};
use serde_json::{Value, json};

fn sdir(id: &str) -> String {
    format!("hippo://session/{id}")
}

pub struct Committed {
    pub archive_uri: String,
    pub messages: Vec<Msg>,
    pub archived: usize,
}

fn parse_lines(s: &str) -> Vec<Value> {
    s.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// 把一条消息的 parts 拍平成纯文本
pub fn msg_text(m: &Value) -> String {
    let mut out = Vec::new();
    if let Some(parts) = m["parts"].as_array() {
        for p in parts {
            match p["type"].as_str().unwrap_or("text") {
                "text" => out.push(p["text"].as_str().unwrap_or("").to_string()),
                "context" => out.push(format!("[引用 {}]", p["uri"].as_str().unwrap_or(""))),
                "tool" => out.push(format!("[工具 {} → {}]", p["tool_name"].as_str().unwrap_or(""), truncate_chars(p["tool_output"].as_str().unwrap_or(""), 200))),
                _ => {}
            }
        }
    }
    out.join("\n")
}

impl Space {
    /// 在 `Ctx` 的路径权限之外再按会话归属收紧：普通用户只能碰自己的 `hippo://session/<id>/…`。
    /// `Ctx` 的可写根里有整个 `hippo://session`，归属在会话元数据里，所以这一步必须带着空间来查。
    /// 会话不存在（没有元数据）也不放行，避免用户往不存在的会话目录里抢占写入。
    pub fn session_allows(&self, ctx: &Ctx, u: &str) -> bool {
        if ctx.role != Role::User {
            return true;
        }
        match uri::segments(u).as_slice() {
            ["session", id, ..] => self.session_owner(id).is_ok_and(|o| o == ctx.user),
            _ => true,
        }
    }

    /// 路径权限 + 会话归属，所有按 URI 访问的入口都应走这个而不是 `ctx.check`
    pub fn check_for(&self, ctx: &Ctx, u: &str) -> Result<()> {
        ctx.check(u)?;
        if self.session_allows(ctx, u) { Ok(()) } else { Err(Error::denied("不是你的会话")) }
    }

    /// 目录列表 / 搜索结果里能不能看到它
    pub fn can_see_for(&self, ctx: &Ctx, u: &str) -> bool {
        ctx.can_see(u) && self.session_allows(ctx, u)
    }

    pub fn session_create(&self, id: Option<&str>, user: &str, agent: &str) -> Result<Value> {
        let id = id.map(uri::slug).unwrap_or_else(|| gen_id("s_"));
        let d = sdir(&id);
        if self.exists(&d) {
            return Err(Error::exists(format!("会话已存在: {id}")));
        }
        self.mkdir(&d)?;
        let noidx = |m: Value| WriteOpts { no_index: true, meta: Some(m) };
        self.write_file(&uri::join(&d, "messages.jsonl"), "", &noidx(json!({})))?;
        let meta = json!({"id": id, "user": user, "agent": agent, "created": now(), "commit_count": 0, "used_contexts": [], "used_skills": []});
        self.write_file(&uri::join(&d, ".meta.json"), &meta.to_string(), &noidx(json!({})))?;
        Ok(json!({"session_id": id, "uri": d, "user": user}))
    }

    fn session_meta(&self, id: &str) -> Result<Value> {
        let n = self.get(&uri::join(&sdir(id), ".meta.json"))?.ok_or_else(|| Error::not_found(format!("会话不存在: {id}")))?;
        Ok(serde_json::from_str(&n.content)?)
    }

    fn save_meta(&self, id: &str, m: &Value) -> Result<()> {
        self.write_file(&uri::join(&sdir(id), ".meta.json"), &m.to_string(), &WriteOpts { no_index: true, meta: Some(json!({})) })
    }

    pub fn session_owner(&self, id: &str) -> Result<String> {
        Ok(self.session_meta(id)?["user"].as_str().unwrap_or("").to_string())
    }

    pub fn session_messages(&self, id: &str) -> Result<Vec<Value>> {
        self.session_meta(id)?;
        let n = self.require(&uri::join(&sdir(id), "messages.jsonl"))?;
        Ok(parse_lines(&n.content))
    }

    pub fn session_get(&self, id: &str) -> Result<Value> {
        let meta = self.session_meta(id)?;
        let msgs = self.session_messages(id)?;
        Ok(json!({"session_id": id, "uri": sdir(id), "created_at": iso(meta["created"].as_i64().unwrap_or(0)),
            "user": meta["user"], "commit_count": meta["commit_count"], "message_count": msgs.len(), "messages": msgs,
            "used_contexts": meta["used_contexts"], "used_skills": meta["used_skills"]}))
    }

    pub fn session_list(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for k in self.children("hippo://session")? {
            if !k.is_dir {
                continue;
            }
            let id = k.name.clone();
            if let Ok(m) = self.session_meta(&id) {
                let msgs = self.session_messages(&id).map(|v| v.len()).unwrap_or(0);
                out.push(json!({"session_id": id, "uri": k.uri, "user": m["user"], "created_at": iso(m["created"].as_i64().unwrap_or(0)),
                    "commit_count": m["commit_count"], "message_count": msgs}));
            }
        }
        Ok(out)
    }

    pub fn session_delete(&self, id: &str) -> Result<()> {
        self.session_meta(id)?;
        self.remove(&sdir(id), true)?;
        Ok(())
    }

    pub fn session_add(&self, id: &str, role: &str, parts: Vec<Value>) -> Result<Value> {
        if !matches!(role, "user" | "assistant" | "system" | "tool") {
            return Err(Error::invalid("role 只能是 user / assistant / system / tool"));
        }
        if parts.is_empty() {
            return Err(Error::invalid("消息内容为空"));
        }
        self.session_meta(id)?;
        let mut msgs = self.session_messages(id)?;
        let mid = format!("msg_{}", msgs.len() + 1);
        let m = json!({"id": mid, "role": role, "parts": parts, "created_at": iso(now())});
        msgs.push(m);
        let body: String = msgs.iter().map(|m| format!("{m}\n")).collect();
        self.write_file(&uri::join(&sdir(id), "messages.jsonl"), &body, &WriteOpts { no_index: true, meta: Some(json!({})) })?;
        Ok(json!({"session_id": id, "message_id": mid, "message_count": msgs.len()}))
    }

    pub fn session_used(&self, id: &str, contexts: &[String], skill: Option<&str>) -> Result<()> {
        let mut m = self.session_meta(id)?;
        let mut push = |key: &str, v: &str| {
            let a = m[key].as_array_mut().unwrap();
            if !a.iter().any(|x| x == v) {
                a.push(json!(v));
            }
        };
        for c in contexts {
            push("used_contexts", c);
        }
        if let Some(s) = skill {
            push("used_skills", s);
        }
        self.save_meta(id, &m)
    }

    /// 近期对话文本（给 search 做上下文）
    pub fn session_context(&self, id: &str, n: usize) -> Vec<String> {
        let Ok(msgs) = self.session_messages(id) else { return vec![] };
        let mut v: Vec<String> = msgs.iter().rev().take(n).map(msg_text).collect();
        v.reverse();
        v
    }

    /// 同步阶段：归档 + 清空当前消息。记忆提取由调用方（后台任务）接着做。
    pub fn session_commit(&self, id: &str) -> Result<Committed> {
        let mut meta = self.session_meta(id)?;
        let raw = self.session_messages(id)?;
        if raw.is_empty() {
            return Err(Error::invalid("会话没有新消息，无需提交"));
        }
        let n = meta["commit_count"].as_i64().unwrap_or(0) + 1;
        let arch = uri::join(&sdir(id), &format!("history/archive_{n:03}"));
        self.mkdir(&arch)?;
        let jsonl: String = raw.iter().map(|m| format!("{m}\n")).collect();
        self.write_file(&uri::join(&arch, "messages.jsonl"), &jsonl, &WriteOpts { no_index: true, meta: Some(json!({})) })?;
        let msgs: Vec<Msg> = raw.iter().map(|m| Msg { role: m["role"].as_str().unwrap_or("user").into(), text: msg_text(m) }).collect();
        // 归档摘要
        let first_user = msgs.iter().find(|m| m.role == "user").map(|m| m.text.replace('\n', " ")).unwrap_or_default();
        let mut s = format!("# 会话归档 {n:03}\n\n主题：{}\n消息数：{}\n\n## 用户提问\n", truncate_chars(&first_user, 100), msgs.len());
        for m in msgs.iter().filter(|m| m.role == "user").take(8) {
            s.push_str(&format!("- {}\n", truncate_chars(&m.text.replace('\n', " "), 120)));
        }
        if let Some(a) = msgs.iter().rev().find(|m| m.role == "assistant") {
            s.push_str(&format!("\n## 最后回复\n{}\n", truncate_chars(&a.text, 400)));
        }
        self.write_file(&uri::join(&arch, "summary.md"), &s, &WriteOpts::default())?;
        self.write_file(&uri::join(&sdir(id), "messages.jsonl"), "", &WriteOpts { no_index: true, meta: Some(json!({})) })?;
        meta["commit_count"] = json!(n);
        self.save_meta(id, &meta)?;
        self.refresh_dirs(std::slice::from_ref(&arch))?;
        Ok(Committed { archive_uri: arch, archived: msgs.len(), messages: msgs })
    }
}

// 为什么单独测：会话是 Bot / 检索上下文 / 记忆提取共用的数据源。错了在界面上表现为：
// 消息丢失或串号、提交后消息没清空导致重复归档、归档编号冲突覆盖历史、他人会话被越权读到。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::embed::HashEmbedder;
    use std::sync::Arc;

    fn space() -> Space {
        let cfg = Config::offline_default();
        let dim = cfg.embedding.dimension;
        Space::open_memory(Arc::new(HashEmbedder::new(dim)), None, Arc::new(cfg)).unwrap()
    }

    fn text(t: &str) -> Vec<Value> {
        vec![json!({"type": "text", "text": t})]
    }

    #[test]
    fn create_rejects_duplicates_and_records_owner() {
        let s = space();
        let r = s.session_create(Some("demo"), "alice", "bot").unwrap();
        assert_eq!(r["session_id"], "demo");
        assert_eq!(s.session_owner("demo").unwrap(), "alice");
        assert!(s.session_create(Some("demo"), "bob", "bot").is_err(), "同名会话不能覆盖");
        assert_eq!(s.session_owner("demo").unwrap(), "alice", "失败的创建不能改动原会话的归属");
        // 不给 id 时自动生成，且两次不同
        let a = s.session_create(None, "alice", "bot").unwrap()["session_id"].as_str().unwrap().to_string();
        let b = s.session_create(None, "alice", "bot").unwrap()["session_id"].as_str().unwrap().to_string();
        assert!(a.starts_with("s_") && a != b);
        assert!(s.session_owner("不存在").is_err());
    }

    #[test]
    fn add_validates_role_and_parts_and_numbers_messages() {
        let s = space();
        s.session_create(Some("s1"), "u", "a").unwrap();
        assert!(s.session_add("s1", "hacker", text("x")).is_err(), "role 必须在白名单内");
        assert!(s.session_add("s1", "user", vec![]).is_err(), "空消息拒绝");
        assert!(s.session_add("没有这个会话", "user", text("x")).is_err());
        assert_eq!(s.session_add("s1", "user", text("你好")).unwrap()["message_id"], "msg_1");
        let r = s.session_add("s1", "assistant", text("你好，有什么可以帮你")).unwrap();
        assert_eq!(r["message_id"], "msg_2");
        assert_eq!(r["message_count"], 2);
        let msgs = s.session_messages("s1").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["role"], "assistant");
    }

    #[test]
    fn commit_archives_clears_messages_and_numbers_archives() {
        let s = space();
        s.session_create(Some("s1"), "u", "a").unwrap();
        assert!(s.session_commit("s1").is_err(), "没有消息时不能提交");
        s.session_add("s1", "user", text("红烧肉怎么做")).unwrap();
        s.session_add("s1", "assistant", text("先焯水再炒糖色")).unwrap();
        let c = s.session_commit("s1").unwrap();
        assert_eq!(c.archive_uri, "hippo://session/s1/history/archive_001");
        assert_eq!(c.archived, 2);
        assert!(s.session_messages("s1").unwrap().is_empty(), "提交后当前消息清空，避免下次重复归档");
        let summary = s.require("hippo://session/s1/history/archive_001/summary.md").unwrap().content;
        assert!(summary.contains("红烧肉怎么做") && summary.contains("先焯水再炒糖色"), "{summary}");
        assert!(s.exists("hippo://session/s1/history/archive_001/messages.jsonl"));
        // 第二次提交：编号递增，不覆盖第一次
        s.session_add("s1", "user", text("再问一个")).unwrap();
        assert_eq!(s.session_commit("s1").unwrap().archive_uri, "hippo://session/s1/history/archive_002");
        assert!(s.exists("hippo://session/s1/history/archive_001/summary.md"));
        assert_eq!(s.session_get("s1").unwrap()["commit_count"], 2);
        // 消息文件本身不进向量库
        let c = s.conn.lock().unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM vectors WHERE uri LIKE '%messages.jsonl'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "原始消息不建索引");
    }

    #[test]
    fn used_contexts_and_skills_are_deduplicated() {
        let s = space();
        s.session_create(Some("s1"), "u", "a").unwrap();
        let ctx = vec!["hippo://resources/a.md".to_string(), "hippo://resources/a.md".to_string()];
        s.session_used("s1", &ctx, Some("hippo://agent/skills/x")).unwrap();
        s.session_used("s1", &ctx[..1], Some("hippo://agent/skills/x")).unwrap();
        let g = s.session_get("s1").unwrap();
        assert_eq!(g["used_contexts"].as_array().unwrap().len(), 1);
        assert_eq!(g["used_skills"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn context_returns_last_n_messages_in_chronological_order() {
        let s = space();
        s.session_create(Some("s1"), "u", "a").unwrap();
        for t in ["一", "二", "三", "四"] {
            s.session_add("s1", "user", text(t)).unwrap();
        }
        assert_eq!(s.session_context("s1", 2), ["三", "四"]);
        assert_eq!(s.session_context("s1", 10), ["一", "二", "三", "四"]);
        assert!(s.session_context("不存在", 3).is_empty(), "会话不存在时返回空而不是报错");
    }

    #[test]
    fn list_and_delete() {
        let s = space();
        s.session_create(Some("a"), "alice", "bot").unwrap();
        s.session_create(Some("b"), "bob", "bot").unwrap();
        s.session_add("a", "user", text("hi")).unwrap();
        let l = s.session_list().unwrap();
        assert_eq!(l.len(), 2);
        let a = l.iter().find(|x| x["session_id"] == "a").unwrap();
        assert_eq!(a["message_count"], 1);
        assert_eq!(a["user"], "alice");
        s.session_delete("a").unwrap();
        assert!(!s.exists("hippo://session/a"));
        assert_eq!(s.session_list().unwrap().len(), 1);
        assert!(s.session_delete("a").is_err(), "重复删除报不存在");
    }

    #[test]
    fn corrupt_message_lines_are_skipped_not_fatal() {
        let s = space();
        s.session_create(Some("s1"), "u", "a").unwrap();
        s.session_add("s1", "user", text("正常消息")).unwrap();
        let good = s.require("hippo://session/s1/messages.jsonl").unwrap().content;
        let broken = format!("{good}这一行不是 JSON\n\n{{\"id\":\"msg_9\",\"role\":\"user\",\"parts\":[]}}\n");
        s.write_file("hippo://session/s1/messages.jsonl", &broken, &WriteOpts { no_index: true, meta: Some(json!({})) }).unwrap();
        assert_eq!(s.session_messages("s1").unwrap().len(), 2, "坏行跳过，空行忽略，其余照常读");
    }

    #[test]
    fn msg_text_flattens_every_part_type() {
        let m = json!({"parts": [
            {"type": "text", "text": "问题"},
            {"type": "context", "uri": "hippo://resources/a.md"},
            {"type": "tool", "tool_name": "grep", "tool_output": "命中 3 处"},
            {"type": "image", "url": "x"}
        ]});
        assert_eq!(msg_text(&m), "问题\n[引用 hippo://resources/a.md]\n[工具 grep → 命中 3 处]", "未知类型忽略");
        assert_eq!(msg_text(&json!({})), "", "没有 parts 不报错");
        let long = "字".repeat(500);
        let m = json!({"parts": [{"type": "tool", "tool_name": "t", "tool_output": long}]});
        assert!(msg_text(&m).chars().count() < 260, "工具输出会被截断，避免撑爆上下文");
    }
}
