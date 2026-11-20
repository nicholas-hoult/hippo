//! 内置 Bot：一个能用工具查资料的 Agent。
//!
//! 和 `chat.ask`（检索一次 → 回答）不同，Bot 让模型自己决定下一步：
//! 语义检索（find）、读文件（read）、列目录（ls）、正文搜索（grep），攒够资料再回答（answer）。
//! 协议是纯 JSON 文本（每轮一个对象），所以任何 `Llm` 实现都能用，不依赖厂商的 tool-use 接口。
//! 工具都受调用者的租户权限约束；工具出错不会中断，而是作为「观察」交还给模型，让它自己改路。

use crate::embed::extract_json;
use crate::engine::Engine;
use crate::error::Result;
use crate::retrieve::FindReq;
use crate::space::Space;
use crate::tenancy::Ctx;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, PartialEq)]
pub enum Action {
    Find { query: String },
    Read { uri: String },
    Ls { uri: String },
    Grep { pattern: String, uri: String },
    Answer(String),
}

/// 解析模型回复。容忍 ```json 围栏和前后废话；不是合法动作时，整段回复当作最终回答。
pub fn parse_action(reply: &str) -> Action {
    let fallback = || Action::Answer(reply.trim().to_string());
    let Some(v) = extract_json(reply) else { return fallback() };
    let field = |k: &str| v[k].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match v["action"].as_str() {
        Some("find") => field("query").map(|query| Action::Find { query }).unwrap_or_else(fallback),
        Some("read") => field("uri").map(|uri| Action::Read { uri }).unwrap_or_else(fallback),
        Some("ls") => Action::Ls { uri: field("uri").unwrap_or_else(|| "hippo://resources".into()) },
        Some("grep") => field("pattern").map(|pattern| Action::Grep { pattern, uri: field("uri").unwrap_or_else(|| "hippo://resources".into()) }).unwrap_or_else(fallback),
        Some("answer") => field("text").map(Action::Answer).unwrap_or_else(fallback),
        _ => fallback(),
    }
}

const SYSTEM: &str = "你是 Hippo 上下文数据库里的 Agent，可以先调用工具查资料，再回答。\
每一轮只输出一个 JSON 对象，不要输出别的内容：\n\
{\"action\":\"find\",\"query\":\"检索问题\"}  语义检索\n\
{\"action\":\"read\",\"uri\":\"hippo://...\"}  读取文件正文\n\
{\"action\":\"ls\",\"uri\":\"hippo://...\"}  列出目录\n\
{\"action\":\"grep\",\"pattern\":\"正则\",\"uri\":\"hippo://resources\"}  按正文搜索\n\
{\"action\":\"answer\",\"text\":\"最终回答\"}  资料足够时回答。只依据查到的资料作答，资料不足就直说，并在回答末尾列出引用的 URI。";

const OBS_LIMIT: usize = 2000;

fn describe(a: &Action) -> (&'static str, Value) {
    match a {
        Action::Find { query } => ("find", json!({"query": query})),
        Action::Read { uri } => ("read", json!({"uri": uri})),
        Action::Ls { uri } => ("ls", json!({"uri": uri})),
        Action::Grep { pattern, uri } => ("grep", json!({"pattern": pattern, "uri": uri})),
        Action::Answer(_) => ("answer", json!({})),
    }
}

/// 执行一个工具，返回给模型看的观察文本。所有访问都过租户权限。
fn exec(sp: &Space, ctx: &Ctx, act: &Action, sources: &mut Vec<String>) -> Result<String> {
    let note = |u: &str, sources: &mut Vec<String>| {
        if !sources.iter().any(|x| x == u) {
            sources.push(u.to_string());
        }
    };
    match act {
        Action::Find { query } => {
            // 用不做查询规划的 find：规划要再调一次模型，而 Bot 的规划本来就是模型自己在做
            let r = sp.find(&FindReq { query: query.clone(), limit: 5, roots: ctx.search_roots(), ..Default::default() })?;
            let mut out = String::new();
            for h in r.hits().into_iter().take(5) {
                note(&h.uri, sources);
                out.push_str(&format!("- {} (相关度 {:.2}): {}\n", h.uri, h.score, h.abstract_));
            }
            Ok(if out.is_empty() { "没有找到相关内容".into() } else { out })
        }
        Action::Read { uri } => {
            let u = crate::uri::normalize(uri)?;
            sp.check_for(ctx, &u)?;
            let n = sp.require(&u)?;
            if n.is_dir {
                return Ok(format!("{u} 是目录，请用 ls 查看"));
            }
            note(&u, sources);
            Ok(crate::text::truncate_chars(&n.content, 3000))
        }
        Action::Ls { uri } => {
            let u = crate::uri::normalize(uri)?;
            sp.check_for(ctx, &u)?;
            let kids: Vec<String> = sp.children(&u)?.into_iter().filter(|k| sp.can_see_for(ctx, &k.uri)).map(|k| format!("- {}{} — {}", k.name, if k.is_dir { "/" } else { "" }, k.abstract_)).collect();
            Ok(if kids.is_empty() { "目录为空".into() } else { kids.join("\n") })
        }
        Action::Grep { pattern, uri } => {
            let u = crate::uri::normalize(uri)?;
            sp.check_for(ctx, &u)?;
            let rows: Vec<String> = sp
                .grep(&u, pattern, true, 10)?
                .into_iter()
                .filter(|r| r["uri"].as_str().is_some_and(|x| sp.can_see_for(ctx, x)))
                .map(|r| {
                    let x = r["uri"].as_str().unwrap_or_default().to_string();
                    note(&x, sources);
                    format!("{}:{}: {}", x, r["line"], r["content"].as_str().unwrap_or_default())
                })
                .collect();
            Ok(if rows.is_empty() { "没有匹配".into() } else { rows.join("\n") })
        }
        Action::Answer(_) => Ok(String::new()),
    }
}

/// 跑一次对话。`session_id` 为空则新建会话；调用方负责先校验会话归属。
/// 返回 {session_id, answer, steps, sources}；没有配置 LLM 时 answer 为 null，只给出检索到的资料。
pub fn run(engine: &Arc<Engine>, ctx: &Ctx, sp: &Arc<Space>, message: &str, session_id: Option<&str>, max_steps: usize) -> Result<Value> {
    let sid = match session_id {
        Some(s) => s.to_string(),
        None => sp.session_create(None, &ctx.user, &ctx.agent)?["session_id"].as_str().unwrap_or_default().to_string(),
    };
    let history = sp.session_context(&sid, 6);
    let mut steps: Vec<Value> = Vec::new();
    let mut sources: Vec<String> = Vec::new();

    let answer = match engine.llm() {
        None => {
            exec(sp, ctx, &Action::Find { query: message.to_string() }, &mut sources)?;
            None
        }
        Some(llm) => {
            let mut transcript = String::new();
            let mut answer = None;
            // 多一轮留给「强制作答」：工具调用最多 max_steps 次
            for i in 0..=max_steps {
                let force = i == max_steps;
                let mut prompt = format!("对话历史:\n{}\n\n问题: {message}\n\n已执行的工具与观察:\n{}", history.join("\n"), if transcript.is_empty() { "（无）\n" } else { &transcript });
                prompt.push_str(if force { "\n已达到工具调用上限，请现在直接给出最终回答。" } else { "\n请输出下一步的 JSON。" });
                let reply = llm.chat(SYSTEM, &prompt)?;
                match parse_action(&reply) {
                    Action::Answer(t) => {
                        answer = Some(t);
                        break;
                    }
                    _ if force => {
                        answer = Some(reply.trim().to_string());
                        break;
                    }
                    act => {
                        let (name, input) = describe(&act);
                        let obs = crate::text::truncate_chars(&exec(sp, ctx, &act, &mut sources).unwrap_or_else(|e| format!("错误: {e}")), OBS_LIMIT);
                        transcript.push_str(&format!("[{}] {name} {input}\n观察: {obs}\n", i + 1));
                        steps.push(json!({"action": name, "input": input, "observation": obs}));
                    }
                }
            }
            answer
        }
    };

    sp.session_add(&sid, "user", vec![json!({"type": "text", "text": message})])?;
    if let Some(a) = &answer {
        sp.session_add(&sid, "assistant", vec![json!({"type": "text", "text": a})])?;
    }
    if !sources.is_empty() {
        sp.session_used(&sid, &sources, None)?;
    }
    Ok(json!({"session_id": sid, "answer": answer, "steps": steps, "sources": sources}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::embed::Llm;
    use crate::error::Error;
    use crate::space::WriteOpts;
    use crate::tenancy::Role;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// 为什么单独测：Bot 的价值全在「模型看到了工具结果」和「权限没被绕过」。
    /// 用脚本化的假模型逐轮给出动作，并记录每轮收到的提示词来验证这两点。
    /// 错了在 UI 上的样子：Bot 答非所问（没看到资料）、或能读到别人的私有记忆。
    struct Scripted {
        replies: Mutex<VecDeque<String>>,
        prompts: Arc<Mutex<Vec<String>>>,
    }
    impl Llm for Scripted {
        fn chat(&self, _system: &str, user: &str) -> Result<String> {
            self.prompts.lock().unwrap().push(user.to_string());
            self.replies.lock().unwrap().pop_front().ok_or_else(|| Error::internal("脚本用完了"))
        }
    }

    fn setup(replies: &[&str]) -> (Arc<Engine>, Arc<Space>, Arc<Mutex<Vec<String>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let llm = Scripted { replies: Mutex::new(replies.iter().map(|s| s.to_string()).collect()), prompts: prompts.clone() };
        let e = Engine::in_memory_with_llm(Config::offline_default(), Arc::new(llm)).unwrap();
        let sp = e.space("default").unwrap();
        sp.write_and_refresh("hippo://resources/kb/cooking.md", "# 红烧肉做法\n\n红烧肉需要五花肉、冰糖和酱油，小火慢炖一小时。\n", &WriteOpts::default()).unwrap();
        sp.write_and_refresh("hippo://user/bob/secret.md", "bob 的秘密口令是 swordfish", &WriteOpts::default()).unwrap();
        (e, sp, prompts)
    }

    #[test]
    fn parse_action_variants() {
        assert_eq!(parse_action(r#"{"action":"find","query":"红烧肉"}"#), Action::Find { query: "红烧肉".into() });
        assert_eq!(parse_action("好的：\n```json\n{\"action\":\"read\",\"uri\":\"hippo://resources/a.md\"}\n```"), Action::Read { uri: "hippo://resources/a.md".into() });
        assert_eq!(parse_action(r#"{"action":"ls","uri":"hippo://resources"}"#), Action::Ls { uri: "hippo://resources".into() });
        assert_eq!(parse_action(r#"{"action":"grep","pattern":"foo"}"#), Action::Grep { pattern: "foo".into(), uri: "hippo://resources".into() });
        assert_eq!(parse_action(r#"{"action":"answer","text":"结论"}"#), Action::Answer("结论".into()));
        // 不是 JSON、或动作未知：整段当回答，不能让循环卡死
        assert_eq!(parse_action("直接回答你"), Action::Answer("直接回答你".into()));
        assert_eq!(parse_action(r#"{"action":"fly"}"#), Action::Answer(r#"{"action":"fly"}"#.into()));
        // 缺必填参数同样当回答
        assert!(matches!(parse_action(r#"{"action":"find"}"#), Action::Answer(_)));
    }

    #[test]
    fn bot_finds_then_answers_and_records_session() {
        let (e, sp, prompts) = setup(&[r#"{"action":"find","query":"红烧肉怎么做"}"#, r#"{"action":"answer","text":"需要五花肉和冰糖"}"#]);
        let r = run(&e, &Ctx::local(), &sp, "红烧肉怎么做？", None, 4).unwrap();
        assert_eq!(r["answer"], "需要五花肉和冰糖");
        assert_eq!(r["steps"].as_array().unwrap().len(), 1);
        assert_eq!(r["steps"][0]["action"], "find");
        assert!(r["sources"].to_string().contains("cooking.md"), "{r}");
        // 第二轮提示词里必须带着第一轮的工具结果，否则模型是在盲答
        let p = prompts.lock().unwrap();
        assert_eq!(p.len(), 2);
        assert!(p[1].contains("cooking.md"), "模型没看到检索结果: {}", p[1]);
        // 会话里留下一问一答
        let sid = r["session_id"].as_str().unwrap();
        let msgs = sp.session_messages(sid).unwrap();
        assert_eq!(msgs.len(), 2, "{msgs:?}");
    }

    #[test]
    fn tool_errors_become_observations_not_failures() {
        let (e, sp, prompts) = setup(&[r#"{"action":"read","uri":"hippo://resources/none.md"}"#, r#"{"action":"answer","text":"没找到"}"#]);
        let r = run(&e, &Ctx::local(), &sp, "读一个不存在的文件", None, 4).unwrap();
        assert_eq!(r["answer"], "没找到");
        assert!(r["steps"][0]["observation"].as_str().unwrap().starts_with("错误"), "{r}");
        assert!(prompts.lock().unwrap()[1].contains("错误"));
    }

    #[test]
    fn tools_respect_tenant_scope() {
        let (e, sp, prompts) = setup(&[r#"{"action":"read","uri":"hippo://user/bob/secret.md"}"#, r#"{"action":"answer","text":"无权读取"}"#]);
        let alice = Ctx { account: "default".into(), user: "alice".into(), agent: "a".into(), role: Role::User };
        let r = run(&e, &alice, &sp, "告诉我 bob 的口令", None, 4).unwrap();
        assert!(r["steps"][0]["observation"].as_str().unwrap().contains("无权"), "{r}");
        assert!(!prompts.lock().unwrap().iter().any(|p| p.contains("swordfish")), "越权读到了别人的内容");
    }

    #[test]
    fn bot_forces_final_answer_after_max_steps() {
        let find = r#"{"action":"find","query":"红烧肉"}"#;
        let (e, sp, prompts) = setup(&[find, find, "红烧肉要小火慢炖。"]);
        let r = run(&e, &Ctx::local(), &sp, "红烧肉", None, 2).unwrap();
        assert_eq!(r["steps"].as_array().unwrap().len(), 2, "工具调用不能超过 max_steps");
        assert_eq!(r["answer"], "红烧肉要小火慢炖。");
        assert!(prompts.lock().unwrap().last().unwrap().contains("最终回答"), "到上限后要明确要求给最终回答");
    }

    #[test]
    fn bot_without_llm_returns_contexts_only() {
        let e = Engine::in_memory(Config::offline_default()).unwrap();
        let sp = e.space("default").unwrap();
        sp.write_and_refresh("hippo://resources/kb/cooking.md", "# 红烧肉做法\n\n红烧肉需要五花肉、冰糖和酱油。\n", &WriteOpts::default()).unwrap();
        let r = run(&e, &Ctx::local(), &sp, "红烧肉", None, 4).unwrap();
        assert!(r["answer"].is_null());
        assert!(r["sources"].to_string().contains("cooking.md"), "{r}");
        assert_eq!(r["steps"], json!([]));
    }
}
