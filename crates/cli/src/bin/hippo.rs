//! hippo：hippo 命令行，Agent 上下文数据库命令行。
//! 默认直连本地数据目录；配置了 hippo-cli.conf 的 url（或 --url）则走 HTTP 服务。

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use hippo_cli::backend::{Backend, Overrides};
use hippo_cli::output;
use hippo_core::config::{CliConfig, Config};

#[derive(Parser)]
#[command(name = "hippo", version, about = "hippo：Agent 上下文数据库命令行")]
struct Cli {
    /// 服务地址（默认读 hippo-cli.conf；都没有则本地直连）
    #[arg(long, global = true)]
    url: Option<String>,
    #[arg(long, global = true)]
    api_key: Option<String>,
    #[arg(long, global = true)]
    account: Option<String>,
    #[arg(long, global = true)]
    user: Option<String>,
    #[arg(long, global = true)]
    agent: Option<String>,
    /// 输出原始 JSON
    #[arg(long, short = 'j', global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 状态概览
    Status,
    /// 查看 / 修改 CLI 配置（hippo-cli.conf）：`hippo config`、`hippo config set url http://...`
    Config { action: Option<String>, key: Option<String>, value: Option<String> },
    /// 导入资源：本地文件/目录、URL，或 --text 直接给文本
    AddResource {
        path: Option<String>,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// 精确目标 URI
        #[arg(long)]
        to: Option<String>,
        /// 放到哪个目录下
        #[arg(long)]
        parent: Option<String>,
        #[arg(long, default_value = "")]
        reason: String,
        /// 不等待，立即返回 task_id
        #[arg(long)]
        no_wait: bool,
    },
    /// 导入技能（SKILL.md 文本 / 路径 / 目录）
    AddSkill { data: String },
    Ls {
        #[arg(default_value = "hippo://")]
        uri: String,
        #[arg(short, long)]
        recursive: bool,
        /// 只输出 URI
        #[arg(short, long)]
        simple: bool,
        #[arg(short = 'n', long, default_value_t = 1000)]
        node_limit: u64,
    },
    Tree {
        #[arg(default_value = "hippo://")]
        uri: String,
        #[arg(short = 'L', long, default_value_t = 3)]
        level: u64,
        #[arg(short = 'n', long, default_value_t = 2000)]
        node_limit: u64,
    },
    Stat { uri: String },
    Mkdir { uri: String },
    Rm {
        uri: String,
        #[arg(short, long)]
        recursive: bool,
    },
    Mv { from: String, to: String },
    /// 读 L2 正文
    #[command(alias = "cat")]
    Read {
        uri: String,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// 读 L0 摘要
    Abstract { uri: String },
    /// 读 L1 概览
    Overview { uri: String },
    /// 写入文件（--content 或 --file；--append 追加）
    Write {
        uri: String,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        append: bool,
    },
    /// 正则搜索正文
    Grep {
        pattern: String,
        #[arg(long, default_value = "hippo://resources")]
        uri: String,
        #[arg(short, long)]
        ignore_case: bool,
        #[arg(short = 'n', long, default_value_t = 200)]
        node_limit: u64,
    },
    /// 路径通配
    Glob {
        pattern: String,
        #[arg(long, default_value = "hippo://")]
        uri: String,
    },
    /// 目录递归检索
    Find {
        query: String,
        #[arg(long)]
        uri: Option<String>,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: u64,
        #[arg(long)]
        threshold: Option<f64>,
        /// resource | memory | skill
        #[arg(long = "type")]
        context_type: Option<String>,
        /// 结果包含目录
        #[arg(long)]
        dirs: bool,
    },
    /// 会话感知检索（拆分子问题 + 带会话上下文）
    Search {
        query: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        uri: Option<String>,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: u64,
        #[arg(long = "type")]
        context_type: Option<String>,
        #[arg(long)]
        dirs: bool,
    },
    /// 建立关联：hippo link FROM TO [TO...] --reason ...
    Link {
        from: String,
        to: Vec<String>,
        #[arg(long, default_value = "")]
        reason: String,
    },
    Unlink { from: String, to: String },
    Relations { uri: String },
    #[command(subcommand)]
    Session(SessionCmd),
    #[command(subcommand)]
    Task(TaskCmd),
    /// 导出子树为 .hippack
    Export { uri: String, file: String },
    /// 导入 .hippack
    Import {
        file: String,
        #[arg(long, default_value = "hippo://resources")]
        parent: String,
        #[arg(long)]
        force: bool,
    },
    /// 重建全部向量
    Reindex,
    /// 重新生成子树里所有文件的 L0 摘要 / L1 概览与向量，并刷新目录摘要（补配 VLM 后用）
    Compile {
        #[arg(default_value = "hippo://resources")]
        uri: String,
    },
    /// 管理：账户 / 用户 / Key
    #[command(subcommand)]
    Admin(AdminCmd),
    /// 基于检索的对话（配了 VLM 才有生成回答，否则只展示检索到的上下文）
    Chat {
        #[arg(long)]
        session: Option<String>,
    },
    /// 内置 Bot：模型自己决定检索 / 读文件 / 列目录，再回答（没配 VLM 时只展示检索到的资料）
    Bot {
        /// 问题
        message: String,
        #[arg(long)]
        session: Option<String>,
        /// 最多调用几次工具（1～8）
        #[arg(long, default_value_t = 4)]
        max_steps: u32,
    },
    /// 等待后台任务结束
    Wait {
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
enum SessionCmd {
    New {
        #[arg(long)]
        id: Option<String>,
    },
    List,
    Get { id: String },
    Delete { id: String },
    /// 追加消息：hippo session add ID --role user "内容"
    Add {
        id: String,
        content: String,
        #[arg(long, default_value = "user")]
        role: String,
    },
    /// 记录本会话用到的上下文 / 技能
    Used {
        id: String,
        #[arg(long)]
        context: Vec<String>,
        #[arg(long)]
        skill: Option<String>,
    },
    /// 提交：归档消息并提取记忆
    Commit {
        id: String,
        #[arg(long)]
        wait: bool,
    },
}

#[derive(Subcommand)]
enum TaskCmd {
    Status { task_id: String },
    List,
}

#[derive(Subcommand)]
enum AdminCmd {
    CreateAccount { account: String, admin_user: String },
    ListAccounts,
    DeleteAccount { account: String },
    RegisterUser {
        user: String,
        #[arg(long, default_value = "user")]
        role: String,
        #[arg(long)]
        target_account: Option<String>,
    },
    ListUsers,
    RemoveUser { user: String },
    SetRole { user: String, role: String },
    RegenerateKey { user: String },
}

fn collect_files(dir: &std::path::Path, rel: &str, out: &mut Vec<Value>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut es: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    es.sort_by_key(|e| e.file_name());
    for e in es {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with('.') || ["node_modules", "target", "__pycache__", "dist", "build"].contains(&n.as_str()) {
            continue;
        }
        let r = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") };
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, &r, out);
        } else if p.metadata().map(|m| m.len() <= 2 * 1024 * 1024).unwrap_or(false)
            && let Ok(c) = std::fs::read_to_string(&p)
        {
            out.push(json!({"rel": r, "content": c}));
        }
    }
}

fn run(cli: Cli, be: &Backend) -> hippo_core::Result<(Value, String)> {
    let c = |op: &str, a: Value| be.call(op, a);
    Ok(match cli.cmd {
        Cmd::Status => {
            let v = c("system.status", json!({}))?;
            let h = output::status(&v);
            (v, h)
        }
        Cmd::Config { .. } => unreachable!(),
        Cmd::AddResource { path, text, name, to, parent, reason, no_wait } => {
            let mut args = json!({"reason": reason, "wait": !no_wait, "to": to, "parent": parent, "name": name});
            if let Some(t) = text {
                args["text"] = json!(t);
            } else if let Some(p) = path {
                let local = hippo_core::config::expand(&p);
                if be.is_remote() && !p.starts_with("http") && local.exists() {
                    // 远程服务读不到本机文件：客户端读出来再传
                    if local.is_dir() {
                        let mut files = Vec::new();
                        collect_files(&local, "", &mut files);
                        args["files"] = json!(files);
                        if args["name"].is_null() {
                            args["name"] = json!(local.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                        }
                    } else {
                        args["text"] = json!(std::fs::read_to_string(&local).map_err(|e| hippo_core::Error::invalid(format!("读取失败: {e}")))?);
                        if args["name"].is_null() {
                            args["name"] = json!(local.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                        }
                    }
                } else {
                    args["path"] = json!(p);
                }
            } else {
                return Err(hippo_core::Error::invalid("需要 path 或 --text"));
            }
            let v = c("resources.add", args)?;
            let h = if v["status"] == "accepted" { format!("已受理，task_id = {}\n", v["task_id"].as_str().unwrap_or("")) } else { format!("已导入 {}（{} 个文件）\n", v["root_uri"].as_str().unwrap_or(""), v["files"]) };
            (v, h)
        }
        Cmd::AddSkill { data } => {
            let v = c("skills.add", json!({"data": data}))?;
            let h = format!("已添加技能 {}\n", v["uri"].as_str().unwrap_or(""));
            (v.clone(), h)
        }
        Cmd::Ls { uri, recursive, simple, node_limit } => {
            let v = c("fs.ls", json!({"uri": uri, "recursive": recursive, "simple": simple, "node_limit": node_limit}))?;
            let h = output::ls(&v);
            (v, h)
        }
        Cmd::Tree { uri, level, node_limit } => {
            let v = c("fs.tree", json!({"uri": uri, "level_limit": level, "node_limit": node_limit}))?;
            let h = output::tree(&v);
            (v, h)
        }
        Cmd::Stat { uri } => {
            let v = c("fs.stat", json!({"uri": uri}))?;
            let h = output::ls(&json!([v.clone()]));
            (v, h)
        }
        Cmd::Mkdir { uri } => {
            let v = c("fs.mkdir", json!({"uri": uri}))?;
            (v, format!("已创建 {uri}\n"))
        }
        Cmd::Rm { uri, recursive } => {
            let v = c("fs.rm", json!({"uri": uri, "recursive": recursive}))?;
            let h = format!("已删除 {uri}（{} 个节点）\n", v["removed"]);
            (v, h)
        }
        Cmd::Mv { from, to } => {
            let v = c("fs.mv", json!({"from_uri": from, "to_uri": to}))?;
            (v, format!("{from} → {to}\n"))
        }
        Cmd::Read { uri, offset, limit } => {
            let v = c("content.read", json!({"uri": uri, "offset": offset, "limit": limit}))?;
            let h = output::pretty(&v);
            (v, h)
        }
        Cmd::Abstract { uri } => {
            let v = c("content.abstract", json!({"uri": uri}))?;
            let h = output::pretty(&v);
            (v, h)
        }
        Cmd::Overview { uri } => {
            let v = c("content.overview", json!({"uri": uri}))?;
            let h = output::pretty(&v);
            (v, h)
        }
        Cmd::Write { uri, content, file, append } => {
            let body = match (content, file) {
                (Some(c), _) => c,
                (None, Some(f)) => std::fs::read_to_string(f)?,
                _ => return Err(hippo_core::Error::invalid("需要 --content 或 --file")),
            };
            let v = c("content.write", json!({"uri": uri, "content": body, "mode": if append { "append" } else { "replace" }}))?;
            (v, format!("已写入 {uri}\n"))
        }
        Cmd::Grep { pattern, uri, ignore_case, node_limit } => {
            let v = c("search.grep", json!({"pattern": pattern, "uri": uri, "case_insensitive": ignore_case, "node_limit": node_limit}))?;
            let h = output::grep(&v);
            (v, h)
        }
        Cmd::Glob { pattern, uri } => {
            let v = c("search.glob", json!({"pattern": pattern, "uri": uri}))?;
            let h = output::ls(&v);
            (v, h)
        }
        Cmd::Find { query, uri, limit, threshold, context_type, dirs } => {
            let v = c("search.find", json!({"query": query, "target_uri": uri, "limit": limit, "score_threshold": threshold, "context_type": context_type, "include_dirs": dirs}))?;
            let h = output::find(&v);
            (v, h)
        }
        Cmd::Search { query, session, uri, limit, context_type, dirs } => {
            let v = c("search.search", json!({"query": query, "session_id": session, "target_uri": uri, "limit": limit, "context_type": context_type, "include_dirs": dirs}))?;
            let h = output::find(&v);
            (v, h)
        }
        Cmd::Link { from, to, reason } => {
            let v = c("relations.link", json!({"from_uri": from, "to_uris": to, "reason": reason}))?;
            (v, format!("已关联 {from} → {}\n", to.join(", ")))
        }
        Cmd::Unlink { from, to } => {
            let v = c("relations.unlink", json!({"from_uri": from, "to_uri": to}))?;
            (v, "已取消关联\n".into())
        }
        Cmd::Relations { uri } => {
            let v = c("relations.list", json!({"uri": uri}))?;
            let h: String = v.as_array().map(|a| a.iter().map(|r| format!("{}  {}\n", r["uri"].as_str().unwrap_or(""), r["reason"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
            (v, h)
        }
        Cmd::Session(s) => match s {
            SessionCmd::New { id } => {
                let v = c("sessions.create", json!({"session_id": id}))?;
                let h = format!("{}\n", v["session_id"].as_str().unwrap_or(""));
                (v, h)
            }
            SessionCmd::List => {
                let v = c("sessions.list", json!({}))?;
                let h: String = v.as_array().map(|a| a.iter().map(|x| format!("{}  提交 {}  消息 {}  {}\n", x["session_id"].as_str().unwrap_or(""), x["commit_count"], x["message_count"], x["created_at"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
                (v, h)
            }
            SessionCmd::Get { id } => {
                let v = c("sessions.get", json!({"session_id": id}))?;
                let h = output::session(&v);
                (v, h)
            }
            SessionCmd::Delete { id } => (c("sessions.delete", json!({"session_id": id}))?, format!("已删除会话 {id}\n")),
            SessionCmd::Add { id, content, role } => {
                let v = c("sessions.add_message", json!({"session_id": id, "role": role, "content": content}))?;
                let h = format!("{}\n", v["message_id"].as_str().unwrap_or(""));
                (v, h)
            }
            SessionCmd::Used { id, context, skill } => (c("sessions.used", json!({"session_id": id, "contexts": context, "skill": skill}))?, "已记录\n".into()),
            SessionCmd::Commit { id, wait } => {
                let v = c("sessions.commit", json!({"session_id": id, "wait": wait}))?;
                let mut h = format!("已归档 {} 条消息 → {}\n", v["archived"], v["archive_uri"].as_str().unwrap_or(""));
                if v["status"] == "accepted" {
                    h.push_str(&format!("记忆提取在后台进行，task_id = {}\n", v["task_id"].as_str().unwrap_or("")));
                } else {
                    h.push_str(&format!("记忆: {}\n", v["memories_extracted"]));
                }
                (v, h)
            }
        },
        Cmd::Task(t) => match t {
            TaskCmd::Status { task_id } => {
                let v = c("tasks.get", json!({"task_id": task_id}))?;
                let h = output::pretty(&v);
                (v, h)
            }
            TaskCmd::List => {
                let v = c("tasks.list", json!({}))?;
                let h: String = v.as_array().map(|a| a.iter().map(|x| format!("{}  {:<8} {}\n", x["task_id"].as_str().unwrap_or(""), x["status"].as_str().unwrap_or(""), x["kind"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
                (v, h)
            }
        },
        Cmd::Export { uri, file } => {
            let v = c("pack.export", json!({"uri": uri, "to": file}))?;
            let h = format!("已导出 {} 个节点 → {}\n", v["nodes"], v["file"].as_str().unwrap_or(""));
            (v, h)
        }
        Cmd::Import { file, parent, force } => {
            let v = c("pack.import", json!({"file_path": file, "parent": parent, "force": force}))?;
            let h = format!("已导入 {}（{} 个文件）\n", v["root_uri"].as_str().unwrap_or(""), v["files"]);
            (v, h)
        }
        Cmd::Reindex => {
            let v = c("system.reindex", json!({"wait": true}))?;
            let h = format!("已重建 {} 个节点\n", v["reindexed"]);
            (v, h)
        }
        Cmd::Bot { message, session, max_steps } => {
            let v = c("bot.chat", json!({"message": message, "session_id": session, "max_steps": max_steps}))?;
            let mut h = String::new();
            for st in v["steps"].as_array().into_iter().flatten() {
                h.push_str(&format!("· {} {}\n", st["action"].as_str().unwrap_or(""), st["input"]));
            }
            match v["answer"].as_str() {
                Some(a) => h.push_str(&format!("\n{a}\n")),
                None => h.push_str("\n(未配置 VLM，只列出检索到的资料)\n"),
            }
            for u in v["sources"].as_array().into_iter().flatten() {
                h.push_str(&format!("  引用 {}\n", u.as_str().unwrap_or("")));
            }
            h.push_str(&format!("\n会话: {}（--session 继续）\n", v["session_id"].as_str().unwrap_or("")));
            (v, h)
        }
        Cmd::Compile { uri } => {
            let v = c("compile", json!({"uri": uri, "wait": true}))?;
            let failed = v["failed"].as_array().map(|a| a.len()).unwrap_or(0);
            let mut h = format!("已重建 {} 个文件、{} 个目录的摘要与向量\n", v["files"], v["dirs"]);
            if failed > 0 {
                h.push_str(&format!("{failed} 个文件失败，可稍后重试: {}\n", v["failed"]));
            }
            (v, h)
        }
        Cmd::Admin(a) => {
            let (op, args) = match a {
                AdminCmd::CreateAccount { account, admin_user } => ("admin.create_account", json!({"account": account, "admin_user": admin_user})),
                AdminCmd::ListAccounts => ("admin.list_accounts", json!({})),
                AdminCmd::DeleteAccount { account } => ("admin.delete_account", json!({"account": account})),
                AdminCmd::RegisterUser { user, role, target_account } => ("admin.register_user", json!({"user": user, "role": role, "account": target_account})),
                AdminCmd::ListUsers => ("admin.list_users", json!({})),
                AdminCmd::RemoveUser { user } => ("admin.remove_user", json!({"user": user})),
                AdminCmd::SetRole { user, role } => ("admin.set_role", json!({"user": user, "role": role})),
                AdminCmd::RegenerateKey { user } => ("admin.regenerate_key", json!({"user": user})),
            };
            let v = c(op, args)?;
            let h = output::pretty(&v);
            (v, h)
        }
        Cmd::Wait { timeout } => {
            let v = c("system.wait", json!({"timeout": timeout}))?;
            let h = format!("{}\n", if v["idle"].as_bool().unwrap_or(false) { "任务已全部结束" } else { "等待超时，仍有任务在运行" });
            (v, h)
        }
        Cmd::Chat { session } => {
            let sid = match session {
                Some(s) => s,
                None => c("sessions.create", json!({}))?["session_id"].as_str().unwrap_or("").to_string(),
            };
            eprintln!("会话 {sid}。输入问题回车发送，/commit 提交会话，/exit 退出。");
            let stdin = std::io::stdin();
            loop {
                eprint!("> ");
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                if stdin.lock().read_line(&mut line)? == 0 {
                    break;
                }
                let q = line.trim();
                match q {
                    "" => continue,
                    "/exit" | "/quit" => break,
                    "/commit" => {
                        let v = c("sessions.commit", json!({"session_id": sid, "wait": true}))?;
                        println!("记忆: {}", v["memories_extracted"]);
                        continue;
                    }
                    _ => {}
                }
                match c("chat.ask", json!({"query": q, "session_id": sid})) {
                    Ok(v) => {
                        match v["answer"].as_str() {
                            Some(a) => println!("{a}\n"),
                            None => println!("(未配置 VLM，仅展示检索到的上下文)\n"),
                        }
                        print!("{}", output::find(&v["contexts"]));
                    }
                    Err(e) => eprintln!("出错: {e}"),
                }
            }
            (json!({"session_id": sid}), String::new())
        }
    })
}

fn config_cmd(action: Option<String>, key: Option<String>, value: Option<String>, as_json: bool) -> hippo_core::Result<()> {
    let mut cfg = CliConfig::load();
    match action.as_deref() {
        None | Some("show") => {
            let server = Config::load()?;
            let v = json!({"cli": cfg, "cli_path": CliConfig::path().to_string_lossy(), "server_conf_path": Config::path().to_string_lossy(), "workspace": server.workspace().to_string_lossy()});
            println!("{}", if as_json { v.to_string() } else { serde_json::to_string_pretty(&v)? });
        }
        Some("set") => {
            let (Some(k), Some(v)) = (key, value) else { return Err(hippo_core::Error::invalid("用法: hippo config set <url|api_key|account|user|agent> <值>")) };
            match k.as_str() {
                "url" => cfg.url = v,
                "api_key" => cfg.api_key = v,
                "account" => cfg.account = v,
                "user" => cfg.user = v,
                "agent" => cfg.agent = v,
                _ => return Err(hippo_core::Error::invalid(format!("未知配置项: {k}"))),
            }
            cfg.save()?;
            println!("已保存 {}", CliConfig::path().display());
        }
        Some(x) => return Err(hippo_core::Error::invalid(format!("未知动作: {x}（show / set）"))),
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let as_json = cli.json;
    if let Cmd::Config { action, key, value } = &cli.cmd {
        if let Err(e) = config_cmd(action.clone(), key.clone(), value.clone(), as_json) {
            eprintln!("错误: {e}");
            std::process::exit(1);
        }
        return;
    }
    let be = match Backend::connect(&Overrides { url: cli.url.clone(), api_key: cli.api_key.clone(), account: cli.account.clone(), user: cli.user.clone(), agent: cli.agent.clone() }) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("错误: {e}");
            std::process::exit(1);
        }
    };
    let res = run(cli, &be);
    be.finish();
    match res {
        Ok((v, h)) => {
            if as_json {
                println!("{}", v);
            } else {
                print!("{h}");
            }
        }
        Err(e) => {
            eprintln!("错误: {e}");
            std::process::exit(1);
        }
    }
}
