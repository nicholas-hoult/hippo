//! 端到端：走 api::call，覆盖文件系统、资源导入、检索、会话记忆、多租户、打包。
//! 这些行为任何一个坏了，用户在 CLI/GUI 上看到的就是：搜不到、目录摘要空、记忆没生成或越权可见。

use serde_json::{Value, json};
use std::sync::Arc;
use hippo_core::config::Config;
use hippo_core::{Ctx, Engine, Role, api};

fn engine() -> Arc<Engine> {
    Engine::in_memory(Config::offline_default()).unwrap()
}

fn call(e: &Arc<Engine>, c: &Ctx, op: &str, a: Value) -> Value {
    api::call(e, c, op, &a).unwrap_or_else(|err| panic!("{op} 失败: {err}"))
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("hippo-test-{tag}-{}", hippo_core::util::gen_id("")));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn seed(e: &Arc<Engine>, c: &Ctx) {
    let docs = [
        ("deploy.md", "# 部署指南\n\n本文介绍如何用 Docker 部署向量数据库服务。\n\n## 步骤\n先构建镜像，再启动容器并挂载数据卷。\n"),
        ("cooking.md", "# 红烧肉做法\n\n红烧肉需要五花肉、冰糖和酱油，小火慢炖一小时。\n"),
        ("rust.md", "# Rust 所有权\n\nRust 通过所有权和借用检查在编译期保证内存安全。\n"),
    ];
    for (n, t) in docs {
        call(e, c, "resources.add", json!({"text": t, "name": n, "parent": "hippo://resources/kb"}));
    }
}

#[test]
fn ingest_builds_layers_and_dirs() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    let abs = call(&e, &c, "content.abstract", json!({"uri": "hippo://resources/kb/deploy.md"}));
    assert!(abs.as_str().unwrap().contains("部署指南"), "{abs}");
    let dir_abs = call(&e, &c, "content.abstract", json!({"uri": "hippo://resources/kb"}));
    assert!(dir_abs.as_str().unwrap().contains("deploy.md"), "目录 L0 应汇总子项: {dir_abs}");
    let ov = call(&e, &c, "content.overview", json!({"uri": "hippo://resources/kb"}));
    assert!(ov.as_str().unwrap().contains("cooking.md"));
    let ls = call(&e, &c, "fs.ls", json!({"uri": "hippo://resources/kb"}));
    assert_eq!(ls.as_array().unwrap().len(), 3);
    let alias = call(&e, &c, "content.read", json!({"uri": "hippo://resources/kb/.abstract.md"}));
    assert_eq!(alias, dir_abs);
}

#[test]
fn find_hierarchical_returns_relevant_first() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    let r = call(&e, &c, "search.find", json!({"query": "怎么部署向量数据库", "limit": 3}));
    let top = &r["resources"][0];
    assert_eq!(top["uri"], "hippo://resources/kb/deploy.md", "{r}");
    let r2 = call(&e, &c, "search.find", json!({"query": "红烧肉怎么做", "target_uri": "hippo://resources/kb"}));
    assert_eq!(r2["resources"][0]["uri"], "hippo://resources/kb/cooking.md", "{r2}");
    // 范围限制：目标目录之外的不出现
    call(&e, &c, "resources.add", json!({"text": "# 部署清单\n\n另一个部署文档", "name": "other.md", "parent": "hippo://resources/other"}));
    let r3 = call(&e, &c, "search.find", json!({"query": "部署", "target_uri": "hippo://resources/kb"}));
    assert!(r3["resources"].as_array().unwrap().iter().all(|h| h["uri"].as_str().unwrap().starts_with("hippo://resources/kb")));
}

#[test]
fn fs_ops_grep_glob_mv_rm() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    let g = call(&e, &c, "search.grep", json!({"uri": "hippo://resources", "pattern": "Docker"}));
    assert_eq!(g.as_array().unwrap().len(), 1);
    let gl = call(&e, &c, "search.glob", json!({"uri": "hippo://resources", "pattern": "**/*.md"}));
    assert_eq!(gl.as_array().unwrap().len(), 3);
    call(&e, &c, "fs.mv", json!({"from_uri": "hippo://resources/kb", "to_uri": "hippo://resources/docs"}));
    let r = call(&e, &c, "search.find", json!({"query": "Rust 所有权 借用"}));
    assert_eq!(r["resources"][0]["uri"], "hippo://resources/docs/rust.md", "mv 后向量 URI 应同步: {r}");
    assert!(api::call(&e, &c, "fs.rm", &json!({"uri": "hippo://resources/docs"})).is_err(), "非空目录需 recursive");
    call(&e, &c, "fs.rm", json!({"uri": "hippo://resources/docs", "recursive": true}));
    let r = call(&e, &c, "search.find", json!({"query": "Rust 所有权"}));
    assert_eq!(r["total"], 0, "删除后不应再被检索到: {r}");
}

#[test]
fn directory_import_and_url_free_path() {
    let (e, c) = (engine(), Ctx::local());
    let d = tmpdir("dir");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::create_dir_all(d.join("node_modules")).unwrap();
    std::fs::write(d.join("a.md"), "# 项目 A\n\n这是项目 A 的说明文档。").unwrap();
    std::fs::write(d.join("sub/b.txt"), "子目录里的备忘录内容在这里。").unwrap();
    std::fs::write(d.join("node_modules/x.js"), "skip me").unwrap();
    std::fs::write(d.join("bin.dat"), [0u8, 1, 2]).unwrap();
    let r = call(&e, &c, "resources.add", json!({"path": d.to_string_lossy(), "name": "proj"}));
    assert_eq!(r["files"], 2, "{r}");
    let tree = call(&e, &c, "fs.tree", json!({"uri": "hippo://resources/proj"}));
    let uris: Vec<&str> = tree.as_array().unwrap().iter().map(|n| n["uri"].as_str().unwrap()).collect();
    assert!(uris.contains(&"hippo://resources/proj/sub/b.txt") && !uris.iter().any(|u| u.contains("node_modules")));
    // 重名自动加后缀
    let r2 = call(&e, &c, "resources.add", json!({"path": d.to_string_lossy(), "name": "proj"}));
    assert_eq!(r2["root_uri"], "hippo://resources/proj_1");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn session_commit_extracts_and_dedupes_memories() {
    let (e, c) = (engine(), Ctx::local());
    let sid = call(&e, &c, "sessions.create", json!({}))["session_id"].as_str().unwrap().to_string();
    call(&e, &c, "sessions.add_message", json!({"session_id": sid, "role": "user", "content": "我叫张三。我喜欢用 Rust 写后端服务。我们的项目叫 Atlas。"}));
    call(&e, &c, "sessions.add_message", json!({"session_id": sid, "role": "assistant", "content": "好的，记住了。"}));
    let r = call(&e, &c, "sessions.commit", json!({"session_id": sid, "wait": true}));
    assert_eq!(r["status"], "committed");
    let m = &r["memories_extracted"];
    assert!(m["profile"]["created"].as_u64().unwrap() >= 1 && m["preferences"]["created"].as_u64().unwrap() >= 1 && m["entities"]["created"].as_u64().unwrap() >= 1, "{m}");
    let prof = call(&e, &c, "content.read", json!({"uri": "hippo://user/default/memories/profile.md"}));
    assert!(prof.as_str().unwrap().contains("张三"));
    // 找得到记忆
    let f = call(&e, &c, "search.find", json!({"query": "用户喜欢什么语言写后端", "context_type": "memory"}));
    assert!(f["memories"].as_array().unwrap().iter().any(|h| h["uri"].as_str().unwrap().contains("preferences")), "{f}");
    // 同样内容再提交 → 合并不新增
    call(&e, &c, "sessions.add_message", json!({"session_id": sid, "role": "user", "content": "我喜欢用 Rust 写后端服务。"}));
    let r2 = call(&e, &c, "sessions.commit", json!({"session_id": sid, "wait": true}));
    assert_eq!(r2["memories_extracted"]["preferences"]["created"], 0, "{r2}");
    let files = call(&e, &c, "fs.ls", json!({"uri": "hippo://user/default/memories/preferences"}));
    assert_eq!(files.as_array().unwrap().len(), 1);
    // 归档存在，当前消息清空
    let g = call(&e, &c, "sessions.get", json!({"session_id": sid}));
    assert_eq!(g["message_count"], 0);
    assert_eq!(g["commit_count"], 2);
    // 异步路径
    call(&e, &c, "sessions.add_message", json!({"session_id": sid, "role": "user", "content": "昨天我们决定发布 2.0 版本。"}));
    let r3 = call(&e, &c, "sessions.commit", json!({"session_id": sid}));
    let tid = r3["task_id"].as_str().unwrap().to_string();
    assert!(e.wait_tasks(10));
    assert_eq!(call(&e, &c, "tasks.get", json!({"task_id": tid}))["status"], "done");
}

#[test]
fn search_uses_session_context() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    let sid = call(&e, &c, "sessions.create", json!({}))["session_id"].as_str().unwrap().to_string();
    call(&e, &c, "sessions.add_message", json!({"session_id": sid, "role": "user", "content": "我在研究 Docker 部署向量数据库"}));
    let r = call(&e, &c, "search.search", json!({"query": "具体步骤是什么", "session_id": sid, "limit": 3}));
    assert_eq!(r["resources"][0]["uri"], "hippo://resources/kb/deploy.md", "{r}");
    assert!(r["query_plan"].as_array().unwrap().len() >= 2);
}

#[test]
fn tenancy_isolation() {
    let e = engine();
    let root = Ctx::local();
    let created = call(&e, &root, "admin.create_account", json!({"account": "acme", "admin_user": "alice"}));
    assert!(created["user_key"].as_str().unwrap().starts_with("hpk_"));
    let bob_key = call(&e, &Ctx { account: "acme".into(), user: "alice".into(), agent: "default".into(), role: Role::Admin }, "admin.register_user", json!({"user": "bob"}))["user_key"].as_str().unwrap().to_string();
    let alice = e.tenants.authenticate(created["user_key"].as_str().unwrap()).unwrap();
    let bob = e.tenants.authenticate(&bob_key).unwrap();
    call(&e, &alice, "content.write", json!({"uri": "hippo://user/alice/memories/preferences/x.md", "content": "alice 的私密偏好"}));
    assert_eq!(api::call(&e, &bob, "content.read", &json!({"uri": "hippo://user/alice/memories/preferences/x.md"})).unwrap_err().code, "PERMISSION_DENIED");
    let f = call(&e, &bob, "search.find", json!({"query": "alice 私密偏好"}));
    assert_eq!(f["total"], 0, "bob 不应检索到 alice 的记忆: {f}");
    assert!(api::call(&e, &bob, "admin.register_user", &json!({"user": "eve"})).is_err());
    // 不同 account 数据隔离
    assert_eq!(call(&e, &root, "fs.ls", json!({"uri": "hippo://user"})).as_array().unwrap().len(), 0);
    // 用户能写共享资源
    call(&e, &bob, "resources.add", json!({"text": "# 共享\n\nbob 共享的文档内容", "name": "s.md"}));
    assert_eq!(call(&e, &alice, "search.find", json!({"query": "bob 共享的文档"}))["resources"][0]["uri"], "hippo://resources/s.md");
}

#[test]
fn pack_roundtrip_and_relations_and_skills() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    call(&e, &c, "relations.link", json!({"from_uri": "hippo://resources/kb/deploy.md", "to_uris": ["hippo://resources/kb/rust.md"], "reason": "相关"}));
    let rel = call(&e, &c, "relations.list", json!({"uri": "hippo://resources/kb/deploy.md"}));
    assert_eq!(rel[0]["uri"], "hippo://resources/kb/rust.md");
    let f = tmpdir("pack").join("kb");
    let out = call(&e, &c, "pack.export", json!({"uri": "hippo://resources/kb", "to": f.to_string_lossy()}));
    let e2 = engine();
    let r = call(&e2, &c, "pack.import", json!({"file_path": out["file"], "parent": "hippo://resources/imported"}));
    assert_eq!(r["files"], 3);
    let hit = call(&e2, &c, "search.find", json!({"query": "红烧肉 冰糖"}));
    assert_eq!(hit["resources"][0]["uri"], "hippo://resources/imported/kb/cooking.md");
    let rel2 = call(&e2, &c, "relations.list", json!({"uri": "hippo://resources/imported/kb/deploy.md"}));
    assert_eq!(rel2.as_array().unwrap().len(), 1, "{rel2}");
    // 技能
    let s = call(&e, &c, "skills.add", json!({"data": "---\nname: pdf-tool\ndescription: 提取和合并 PDF 文件的技能\n---\n# PDF 工具\n用法略"}));
    assert_eq!(s["uri"], "hippo://agent/default/skills/pdf-tool");
    let f = call(&e, &c, "search.find", json!({"query": "合并 PDF", "context_type": "skill"}));
    assert_eq!(f["skills"][0]["uri"], "hippo://agent/default/skills/pdf-tool/SKILL.md", "{f}");
}

#[test]
fn persistence_survives_reopen() {
    let dir = tmpdir("persist");
    let mut cfg = Config::offline_default();
    cfg.storage.workspace = dir.to_string_lossy().into_owned();
    let c = Ctx::local();
    {
        let e = Engine::open(cfg.clone()).unwrap();
        seed(&e, &c);
    }
    let e = Engine::open(cfg.clone()).unwrap();
    let r = call(&e, &c, "search.find", json!({"query": "Docker 部署"}));
    assert_eq!(r["resources"][0]["uri"], "hippo://resources/kb/deploy.md");
    // 换 embedding 维度 → 自动重建索引，仍可检索
    drop(e);
    cfg.embedding.dimension = 256;
    let e = Engine::open(cfg).unwrap();
    let r = call(&e, &c, "search.find", json!({"query": "Docker 部署"}));
    assert_eq!(r["resources"][0]["uri"], "hippo://resources/kb/deploy.md", "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// 为什么要测：用户把 Word / PDF 拖进导入框，期望正文能被检索；
/// 错了的样子：docx 被当二进制丢掉（导入 0 个文件），或损坏的 PDF 让整批导入失败。
#[test]
fn office_and_pdf_files_are_imported_as_text() {
    use std::io::Write;
    let (e, c) = (engine(), Ctx::local());
    let d = tmpdir("office");
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    w.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
    w.write_all("<w:document><w:p><w:r><w:t>季度财报：营收增长百分之二十</w:t></w:r></w:p></w:document>".as_bytes()).unwrap();
    std::fs::write(d.join("财报.docx"), w.finish().unwrap().into_inner()).unwrap();
    std::fs::write(d.join("broken.pdf"), b"this is not a pdf").unwrap();
    std::fs::write(d.join("note.md"), "# 备忘\n\n普通文本文件。").unwrap();

    // 整个目录：损坏的 PDF 被跳过，不影响其他文件
    let r = call(&e, &c, "resources.add", json!({"path": d.to_string_lossy(), "name": "docs"}));
    assert_eq!(r["files"], 2, "{r}");
    let tree = call(&e, &c, "fs.tree", json!({"uri": "hippo://resources/docs"})).to_string();
    assert!(tree.contains("note.md") && tree.contains(".docx") && !tree.contains("broken"), "损坏的 PDF 不应被当文本导入: {tree}");
    let hits = call(&e, &c, "search.grep", json!({"uri": "hippo://resources/docs", "pattern": "营收增长"}));
    assert!(hits.to_string().contains(".docx"), "docx 正文应能被 grep 到: {hits}");
    let found = call(&e, &c, "search.find", json!({"query": "营收增长", "target_uri": "hippo://resources/docs"}));
    assert!(found.to_string().contains(".docx"), "docx 应能被检索: {found}");

    // 单个文件
    let one = call(&e, &c, "resources.add", json!({"path": d.join("财报.docx").to_string_lossy(), "name": "single"}));
    assert_eq!(one["files"], 1, "{one}");
    // 单个损坏文件：明确报错，而不是静默成功
    assert!(api::call(&e, &c, "resources.add", &json!({"path": d.join("broken.pdf").to_string_lossy()})).is_err());
    std::fs::remove_dir_all(d).unwrap();
}

/// compile：补配 VLM 或摘要损坏后，一条命令重建子树的 L0/L1 与向量。
/// 错了的样子：`hippo compile` 报未知操作，或跑完后检索结果不变。
#[test]
fn compile_op_rebuilds_subtree() {
    let (e, c) = (engine(), Ctx::local());
    seed(&e, &c);
    let r = call(&e, &c, "compile", json!({"uri": "hippo://resources/kb"}));
    assert_eq!(r["files"], 3, "{r}");
    assert_eq!(r["failed"], json!([]), "{r}");
    let found = call(&e, &c, "search.find", json!({"query": "红烧肉怎么做"}));
    assert!(found.to_string().contains("cooking.md"), "{found}");
    // 异步形式
    let t = call(&e, &c, "compile", json!({"uri": "hippo://resources/kb", "wait": false}));
    assert!(t["task_id"].is_string(), "{t}");
    assert!(e.wait_tasks(30));
    // 不存在的目录
    assert!(api::call(&e, &c, "compile", &json!({"uri": "hippo://resources/none"})).is_err());
}

/// bot.chat：走 api::call，验证多步工具调用、续接会话、不能用别人的会话。
/// 错了的样子：Bot 每轮都像第一次见面（没带上会话），或能往别人的会话里写消息。
#[test]
fn bot_chat_op_continues_session_and_guards_owner() {
    use hippo_core::embed::Llm;
    use std::sync::Mutex;
    struct Script(Mutex<Vec<String>>);
    impl Llm for Script {
        fn chat(&self, _s: &str, _u: &str) -> hippo_core::Result<String> {
            Ok(self.0.lock().unwrap().remove(0))
        }
    }
    let replies = [r#"{"action":"find","query":"红烧肉"}"#, r#"{"action":"answer","text":"五花肉加冰糖"}"#, r#"{"action":"answer","text":"小火慢炖一小时"}"#];
    let llm = Script(Mutex::new(replies.iter().map(|s| s.to_string()).collect()));
    let e = Engine::in_memory_with_llm(Config::offline_default(), Arc::new(llm)).unwrap();
    let c = Ctx::local();
    seed(&e, &c);
    let r1 = call(&e, &c, "bot.chat", json!({"message": "红烧肉怎么做"}));
    assert_eq!(r1["answer"], "五花肉加冰糖", "{r1}");
    let sid = r1["session_id"].as_str().unwrap().to_string();
    let r2 = call(&e, &c, "bot.chat", json!({"message": "炖多久", "session_id": sid}));
    assert_eq!(r2["session_id"], sid.as_str());
    let got = call(&e, &c, "sessions.get", json!({"session_id": sid}));
    assert!(got.to_string().contains("炖多久") && got.to_string().contains("红烧肉怎么做"), "{got}");
    // 普通用户不能碰别人的会话
    let eve = Ctx { account: "default".into(), user: "eve".into(), agent: "a".into(), role: Role::User };
    assert!(api::call(&e, &eve, "bot.chat", &json!({"message": "x", "session_id": sid})).is_err());
    // 缺参数
    assert!(api::call(&e, &c, "bot.chat", &json!({})).is_err());
}

/// agent / user 名会被拼进 URI（hippo://agent/<名>/skills/…）。请求头由客户端自己声明，
/// 名字里带 `/` 或是 `.` 会让技能写到非预期的目录（比如 hippo://agent/skills/ 本身），
/// 所以入口处就要拒绝，而不是指望后面的路径规范化兜底。
#[test]
fn unsafe_agent_or_user_names_are_rejected_at_the_door() {
    let e = engine();
    let skill = "---\nname: demo\ndescription: 演示技能\n---\n正文";
    for bad in ["a/b", ".", "..", "x/../y", "a\\b", "tab\there", "line\nbreak", "/"] {
        let c = Ctx { agent: bad.into(), ..Ctx::local() };
        let r = api::call(&e, &c, "skills.add", &json!({"data": skill}));
        assert!(r.is_err(), "agent 名 {bad:?} 应被拒绝");
        let c = Ctx { user: bad.into(), ..Ctx::local() };
        assert!(api::call(&e, &c, "fs.ls", &json!({"uri": "hippo://"})).is_err(), "user 名 {bad:?} 应被拒绝");
    }
    // 正常名字不受影响（含中文、点、横线）
    for ok in ["default", "claude-code", "bot.v2", "助手_1"] {
        let c = Ctx { agent: ok.into(), ..Ctx::local() };
        call(&e, &c, "skills.add", json!({"data": skill}));
        assert!(call(&e, &c, "fs.ls", json!({"uri": format!("hippo://agent/{ok}/skills")})).as_array().is_some(), "agent {ok:?} 应能正常使用");
    }
    // 被拒绝的请求没有在 hippo://agent 下留下垃圾目录
    let c = Ctx::local();
    let names: Vec<String> = call(&e, &c, "fs.ls", json!({"uri": "hippo://agent"})).as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect();
    assert!(!names.iter().any(|n| n == "skills" || n == "a" || n == "x"), "{names:?}");
}

/// 普通用户的可写根里有整个 hippo://session，而会话归属只在 sessions.* 里检查。
/// 错了的后果：同账号的另一个用户用 content.read / fs.ls / search.grep 就能直接读到别人的聊天记录，
/// 用 fs.rm / content.write 还能删掉或篡改别人的会话。
#[test]
fn users_cannot_touch_each_others_sessions_through_the_filesystem_ops() {
    let e = engine();
    let root = Ctx::local();
    let created = call(&e, &root, "admin.create_account", json!({"account": "acme", "admin_user": "alice"}));
    let admin = Ctx { account: "acme".into(), user: "alice".into(), agent: "default".into(), role: Role::Admin };
    let bob_key = call(&e, &admin, "admin.register_user", json!({"user": "bob"}))["user_key"].as_str().unwrap().to_string();
    let carol_key = call(&e, &admin, "admin.register_user", json!({"user": "carol"}))["user_key"].as_str().unwrap().to_string();
    let _ = created;
    let bob = e.tenants.authenticate(&bob_key).unwrap();
    let carol = e.tenants.authenticate(&carol_key).unwrap();

    let sid = call(&e, &bob, "sessions.create", json!({"session_id": "bobs-chat"}))["session_id"].as_str().unwrap().to_string();
    call(&e, &bob, "sessions.add_message", json!({"session_id": sid, "role": "user", "content": "这是 bob 的私密对话：银行卡尾号 8888"}));
    let msg_uri = format!("hippo://session/{sid}/messages.jsonl");

    // 本人完全正常
    assert!(call(&e, &bob, "content.read", json!({"uri": msg_uri})).as_str().unwrap().contains("8888"));
    assert!(call(&e, &bob, "fs.ls", json!({"uri": "hippo://session"})).as_array().unwrap().iter().any(|x| x["name"] == "bobs-chat"));
    assert!(!call(&e, &bob, "search.grep", json!({"uri": "hippo://session", "pattern": "8888"})).as_array().unwrap().is_empty());

    // 同账号的另一个用户：读、列、搜、改、删、移动都不行
    let denied = |op: &str, a: Value| {
        let r = api::call(&e, &carol, op, &a);
        assert!(r.is_err(), "{op} 不应允许 carol 碰 bob 的会话，实际返回 {r:?}");
    };
    denied("content.read", json!({"uri": msg_uri}));
    denied("content.abstract", json!({"uri": format!("hippo://session/{sid}")}));
    denied("content.write", json!({"uri": msg_uri, "content": "篡改"}));
    denied("fs.rm", json!({"uri": format!("hippo://session/{sid}"), "recursive": true}));
    denied("fs.mv", json!({"from_uri": format!("hippo://session/{sid}"), "to_uri": "hippo://temp/stolen"}));
    denied("fs.ls", json!({"uri": format!("hippo://session/{sid}")}));
    denied("fs.stat", json!({"uri": msg_uri}));
    let ls = call(&e, &carol, "fs.ls", json!({"uri": "hippo://session"}));
    assert!(ls.as_array().unwrap().is_empty(), "carol 列会话目录不应看到别人的会话：{ls}");
    let tree = call(&e, &carol, "fs.tree", json!({"uri": "hippo://", "level_limit": 5}));
    assert!(!tree.to_string().contains("bobs-chat"), "目录树里不能出现别人的会话：{tree}");
    let g = call(&e, &carol, "search.grep", json!({"uri": "hippo://session", "pattern": "8888"}));
    assert!(g.as_array().unwrap().is_empty(), "grep 不能搜到别人的会话内容：{g}");
    let glob = call(&e, &carol, "search.glob", json!({"uri": "hippo://", "pattern": "**/messages.jsonl"}));
    assert!(glob.as_array().unwrap().is_empty(), "glob 不能列出别人的会话文件：{glob}");
    // 不存在的会话目录也不能让用户抢占写入（之后真正创建时会被"已存在"挡住）
    assert!(api::call(&e, &carol, "content.write", &json!({"uri": "hippo://session/squat/x.md", "content": "占位"})).is_err());
    // admin 仍能看到（管理需要）
    assert!(call(&e, &admin, "content.read", json!({"uri": msg_uri})).as_str().unwrap().contains("8888"));
    // 被攻击的会话完好无损
    assert!(call(&e, &bob, "content.read", json!({"uri": msg_uri})).as_str().unwrap().contains("8888"));
}
