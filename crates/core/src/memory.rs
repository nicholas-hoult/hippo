//! 记忆提取与存储。
//!
//! 六类：用户侧 profile / preferences / entities / events，Agent 侧 cases / patterns。
//! 配了 VLM 用 LLM 提取；否则用规则（正则 + 启发式）。存储时做去重合并：
//! 与同类已有记忆的 L0 余弦 ≥ 0.85 或内容已包含 → 合并，不新建。

use crate::embed::{Llm, dot, extract_json};
use crate::error::Result;
use crate::space::{Space, WriteOpts};
use crate::text::truncate_chars;
use crate::uri;
use crate::util::{date, now};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const CATEGORIES: [&str; 6] = ["profile", "preferences", "entities", "events", "cases", "patterns"];

#[derive(Debug, Clone, PartialEq)]
pub struct MemCand {
    pub category: String,
    pub title: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct Msg {
    pub role: String,
    pub text: String,
}

pub fn is_agent_category(c: &str) -> bool {
    matches!(c, "cases" | "patterns")
}

fn sentences(t: &str) -> Vec<String> {
    t.split(['。', '！', '？', '!', '?', '\n', ';', '；', '，', ','])
        .map(|s| s.trim().to_string())
        .filter(|s| {
            let n = s.chars().count();
            (4..=200).contains(&n)
        })
        .collect()
}

/// 规则提取
pub fn extract_rules(msgs: &[Msg]) -> Vec<MemCand> {
    let re_profile = Regex::new(r"(?i)(我叫|我的名字是|我是(一名|一个|个)?|我在.{1,20}(工作|任职|上班)|我住在|我来自|我的(职业|工作|专业|邮箱|生日|公司)是|my name is|i am an? |i'm an? |i work (at|as|for)|i live in|i come from)").unwrap();
    let re_pref = Regex::new(r"(?i)(我(更)?(喜欢|偏好|习惯|讨厌|不喜欢|希望|倾向)|请(总是|始终|不要|别|务必)|以后(都|请)|默认(使用|用)|不要再|i (prefer|like|love|hate|dislike|want you to)|please (always|never|don't|do not)|^always |^never )").unwrap();
    let re_ent_zh = Regex::new(r"(我们|我|咱们)(的)?(项目|产品|公司|团队|仓库|系统|服务|应用)(叫|名为|是|为)\s*[「\x22“'《]?([A-Za-z0-9_\-\.一-龥]{2,30})").unwrap();
    let re_ent_en = Regex::new(r"(?i)(our|my) (project|product|company|team|repo|service|app)( is)?( called| named)? \x22?([A-Za-z0-9_\-\.]{2,30})").unwrap();
    let re_time = Regex::new(r"(\d{4}[-/年]\d{1,2}([-/月]\d{1,2})?|今天|昨天|明天|上周|下周|本周|上个月|下个月|刚刚|昨晚|(?i:yesterday|today|tomorrow|last week|next week))").unwrap();
    let re_act = Regex::new(r"(?i)(决定|发布|上线|完成|开会|部署|提交|修复|讨论|确定|计划|会议|release|decid|ship|deploy|launch|meeting|finish|fix|merge)").unwrap();
    let re_problem = Regex::new(r"(?i)(报错|错误|失败|异常|bug|error|exception|failed|崩溃|不工作|panic)").unwrap();
    let re_steps = Regex::new(r"(?m)^\s*(\d+[\.\)、]|[-*]|步骤\s*\d+|step\s*\d+)\s*\S").unwrap();

    let mut out: Vec<MemCand> = Vec::new();
    let mut push = |category: &str, title: String, content: String| {
        let c = MemCand { category: category.into(), title, content };
        if !out.contains(&c) {
            out.push(c);
        }
    };
    for m in msgs.iter().filter(|m| m.role == "user") {
        for s in sentences(&m.text) {
            if re_profile.is_match(&s) && !s.contains('吗') && !s.contains('?') {
                push("profile", "profile".into(), s.clone());
            }
            if re_pref.is_match(&s) {
                push("preferences", truncate_chars(&s, 24), s.clone());
            }
            if let Some(c) = re_ent_zh.captures(&s).or_else(|| re_ent_en.captures(&s)) {
                let name = c.get(5).map(|m| m.as_str().to_string()).unwrap_or_default();
                if !name.is_empty() {
                    push("entities", name, s.clone());
                }
            }
            if re_time.is_match(&s) && re_act.is_match(&s) {
                
                push("events", truncate_chars(&s, 20), s.clone());
            }
        }
    }
    for (i, m) in msgs.iter().enumerate() {
        if m.role == "user" && re_problem.is_match(&m.text)
            && let Some(a) = msgs[i + 1..].iter().find(|x| x.role == "assistant" && x.text.chars().count() >= 20) {
                push("cases", truncate_chars(&m.text.replace('\n', " "), 24), format!("## 问题\n{}\n\n## 解决\n{}", truncate_chars(&m.text, 400), truncate_chars(&a.text, 800)));
            }
        if m.role == "assistant" && re_steps.find_iter(&m.text).count() >= 3 {
            let req = msgs[..i].iter().rev().find(|x| x.role == "user").map(|x| x.text.as_str()).unwrap_or("");
            let title = if req.is_empty() { truncate_chars(&m.text.replace('\n', " "), 24) } else { truncate_chars(&req.replace('\n', " "), 24) };
            push("patterns", title, format!("## 场景\n{}\n\n## 步骤\n{}", truncate_chars(req, 200), truncate_chars(&m.text, 1000)));
        }
    }
    out
}

pub fn extract_llm(llm: &dyn Llm, msgs: &[Msg]) -> Option<Vec<MemCand>> {
    let transcript: String = msgs.iter().map(|m| format!("[{}] {}", m.role, m.text)).collect::<Vec<_>>().join("\n");
    let sys = "你从对话中提取长期记忆。类别：profile(用户身份背景)、preferences(偏好习惯)、entities(项目/人/组织等实体)、events(有时间的事件/决定)、cases(Agent 遇到的问题与解决)、patterns(可复用的流程套路)。\
               只输出 JSON 数组：[{\"category\":\"...\",\"title\":\"短标题\",\"content\":\"一两句完整陈述\"}]，没有值得记的就输出 []。";
    let r = llm.chat(sys, &truncate_chars(&transcript, 12000)).ok()?;
    let Value::Array(a) = extract_json(&r)? else { return None };
    let v: Vec<MemCand> = a
        .into_iter()
        .filter_map(|x| {
            let cat = x["category"].as_str()?.to_string();
            let content = x["content"].as_str()?.trim().to_string();
            if !CATEGORIES.contains(&cat.as_str()) || content.is_empty() {
                return None;
            }
            Some(MemCand { title: x["title"].as_str().unwrap_or(&cat).to_string(), category: cat, content })
        })
        .collect();
    Some(v)
}

impl Space {
    pub fn extract_memories(&self, msgs: &[Msg]) -> Vec<MemCand> {
        if let Some(llm) = &self.llm
            && let Some(v) = extract_llm(llm.as_ref(), msgs)
        {
            return v;
        }
        extract_rules(msgs)
    }

    fn mem_dir(&self, category: &str, user: &str, agent: &str) -> String {
        if is_agent_category(category) {
            format!("hippo://agent/{agent}/memories/{category}")
        } else {
            format!("hippo://user/{user}/memories/{category}")
        }
    }

    /// 写入记忆（去重合并）。返回各类别 {created, merged} 计数。
    pub fn store_memories(&self, user: &str, agent: &str, cands: &[MemCand], source: &str) -> Result<Value> {
        let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        let mut touched = Vec::new();
        let today = date(now());
        for c in cands {
            let dir = self.mem_dir(&c.category, user, agent);
            self.mkdir(&dir)?;
            touched.push(dir.clone());
            let e = counts.entry(c.category.clone()).or_insert((0, 0));
            if c.category == "profile" {
                // profile 是单文件，按行去重追加
                let u = format!("hippo://user/{user}/memories/profile.md");
                let old = self.get(&u)?.map(|n| n.content).unwrap_or_else(|| "# 用户画像\n\n".into());
                let line = format!("- {}", c.content);
                if old.lines().any(|l| l.trim() == line) {
                    continue;
                }
                self.write_file(&u, &format!("{}{line}\n", if old.ends_with('\n') { old } else { format!("{old}\n") }), &WriteOpts::default())?;
                e.0 += 1;
                touched.push(format!("hippo://user/{user}/memories"));
                continue;
            }
            // 去重：找同类目录里最相近的
            let qv = self.emb.embed(std::slice::from_ref(&c.content))?.remove(0);
            let mut best: Option<(String, f32)> = None;
            {
                let idx = self.index.read().unwrap();
                for k in self.children(&dir)? {
                    if k.is_dir {
                        continue;
                    }
                    if let Some(id) = idx.l0_of(&k.uri) {
                        let s = dot(&qv, idx.vector(id));
                        if best.as_ref().is_none_or(|b| s > b.1) {
                            best = Some((k.uri.clone(), s));
                        }
                    }
                }
            }
            if let Some((u, s)) = best
                && (s >= 0.85 || self.get(&u)?.is_some_and(|n| n.content.contains(&c.content)))
            {
                let n = self.require(&u)?;
                if !n.content.contains(&c.content) {
                    self.write_file(&u, &format!("{}\n\n## 更新 {today}\n{}\n", n.content.trim_end(), c.content), &WriteOpts::default())?;
                }
                e.1 += 1;
                continue;
            }
            let mut u = uri::join(&dir, &format!("{}.md", uri::slug(&c.title)));
            let mut i = 1;
            while self.exists(&u) {
                u = uri::join(&dir, &format!("{}_{i}.md", uri::slug(&c.title)));
                i += 1;
            }
            let body = format!("# {}\n\n{}\n\n_来源: {source} · {today}_\n", c.title, c.content);
            self.write_file(&u, &body, &WriteOpts { meta: Some(json!({"category": c.category, "source": source})), no_index: false })?;
            e.0 += 1;
        }
        self.refresh_dirs(&touched)?;
        Ok(json!(counts.into_iter().map(|(k, (c, m))| (k, json!({"created": c, "merged": m}))).collect::<serde_json::Map<_, _>>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(role: &str, t: &str) -> Msg {
        Msg { role: role.into(), text: t.into() }
    }

    #[test]
    fn rules_cover_user_categories() {
        let c = extract_rules(&[m("user", "我叫张三，我在字节跳动工作。我喜欢用 Rust 写后端。我们的项目叫 Atlas。昨天我们决定发布 2.0 版本。")]);
        let cats: Vec<&str> = c.iter().map(|x| x.category.as_str()).collect();
        for want in ["profile", "preferences", "entities", "events"] {
            assert!(cats.contains(&want), "缺 {want}: {c:?}");
        }
        assert!(c.iter().any(|x| x.category == "entities" && x.title == "Atlas"));
    }

    #[test]
    fn rules_cover_agent_categories() {
        let c = extract_rules(&[
            m("user", "编译时报错 linker not found 怎么办"),
            m("assistant", "1. 安装 Xcode 命令行工具\n2. 运行 xcode-select --install\n3. 重新编译即可解决这个链接错误"),
        ]);
        let cats: Vec<&str> = c.iter().map(|x| x.category.as_str()).collect();
        assert!(cats.contains(&"cases") && cats.contains(&"patterns"), "{c:?}");
    }

    #[test]
    fn question_is_not_profile() {
        assert!(extract_rules(&[m("user", "我是不是该换个数据库吗？")]).iter().all(|x| x.category != "profile"));
    }
}
