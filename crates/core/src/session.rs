//! 会话：消息存 `hippo://session/<id>/messages.jsonl`，commit 时归档到 `history/archive_NNN/`
//! 并提取记忆。消息本身不进向量库（no_index），归档摘要进。

use crate::error::{Error, Result};
use crate::memory::Msg;
use crate::space::{Space, WriteOpts};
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
