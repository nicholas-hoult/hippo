//! 人类可读输出。`--json` 时调用方直接打印原始 JSON，不经过这里。

use serde_json::Value;

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

pub fn human_size(n: i64) -> String {
    if n < 1024 {
        format!("{n}B")
    } else if n < 1024 * 1024 {
        format!("{:.1}K", n as f64 / 1024.0)
    } else {
        format!("{:.1}M", n as f64 / 1048576.0)
    }
}

pub fn ls(v: &Value) -> String {
    let Some(arr) = v.as_array() else { return pretty(v) };
    let mut out = String::new();
    for n in arr {
        if let Some(u) = n.as_str() {
            out.push_str(&format!("{u}\n"));
            continue;
        }
        let kind = if n["is_dir"].as_bool().unwrap_or(false) { 'd' } else { '-' };
        let size = if kind == 'd' { String::from("-") } else { human_size(n["size"].as_i64().unwrap_or(0)) };
        out.push_str(&format!("{kind} {size:>7}  {}  {}\n", s(n, "mod_time"), s(n, "uri")));
        let a = s(n, "abstract");
        if !a.is_empty() {
            out.push_str(&format!("      └ {a}\n"));
        }
    }
    if out.is_empty() {
        out.push_str("(空)\n");
    }
    out
}

pub fn tree(v: &Value) -> String {
    let Some(arr) = v.as_array() else { return pretty(v) };
    let mut out = String::new();
    for n in arr {
        let depth = n["depth"].as_u64().unwrap_or(1) as usize;
        let name = s(n, "name");
        let mark = if n["is_dir"].as_bool().unwrap_or(false) { "/" } else { "" };
        let a = s(n, "abstract");
        let tail = if a.is_empty() { String::new() } else { format!("  — {}", hippo_core::text::truncate_chars(&a, 60)) };
        out.push_str(&format!("{}{name}{mark}{tail}\n", "  ".repeat(depth - 1)));
    }
    out
}

pub fn find(v: &Value) -> String {
    let mut out = String::new();
    for group in ["resources", "memories", "skills"] {
        let Some(arr) = v[group].as_array() else { continue };
        if arr.is_empty() {
            continue;
        }
        out.push_str(&format!("── {group} ──\n"));
        for h in arr {
            let kind = if h["is_dir"].as_bool().unwrap_or(false) { "dir" } else { "file" };
            out.push_str(&format!("{:.3}  L{}  {kind:<4} {}\n", h["score"].as_f64().unwrap_or(0.0), h["level"], s(h, "uri")));
            let a = s(h, "abstract");
            if !a.is_empty() {
                out.push_str(&format!("       {a}\n"));
            }
            let sn = s(h, "snippet");
            if !sn.is_empty() {
                out.push_str(&format!("       > {}\n", sn.replace('\n', " ")));
            }
        }
    }
    if out.is_empty() {
        out.push_str("(无结果)\n");
    }
    if let Some(plan) = v["query_plan"].as_array()
        && plan.len() > 1
    {
        out.push_str("\n查询规划:\n");
        for p in plan {
            out.push_str(&format!("  - {}\n", s(p, "query")));
        }
    }
    out
}

pub fn grep(v: &Value) -> String {
    let Some(arr) = v.as_array() else { return pretty(v) };
    arr.iter().map(|m| format!("{}:{}: {}\n", s(m, "uri"), m["line"], s(m, "content"))).collect::<String>()
}

pub fn status(v: &Value) -> String {
    format!(
        "账户 {}  用户 {}  角色 {}\n文件 {}  目录 {}  向量 {}  记忆 {}  关联 {}\n字节 {}\nembedding {}  VLM {}\n运行中任务 {}  版本 {}\n",
        s(v, "account"), s(v, "user"), s(v, "role"), v["files"], v["dirs"], v["vectors"], v["memories"], v["relations"],
        human_size(v["bytes"].as_i64().unwrap_or(0)), s(v, "embedding"), if v["vlm"].as_bool().unwrap_or(false) { "已配置" } else { "未配置（规则回退）" },
        v["running_tasks"], s(v, "version")
    )
}

pub fn session(v: &Value) -> String {
    let mut out = format!("会话 {}  提交 {} 次  当前消息 {}\n", s(v, "session_id"), v["commit_count"], v["message_count"]);
    if let Some(ms) = v["messages"].as_array() {
        for m in ms {
            let text: Vec<String> = m["parts"].as_array().map(|p| p.iter().map(|x| x["text"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
            out.push_str(&format!("[{}] {}\n", s(m, "role"), text.join(" ")));
        }
    }
    out
}

pub fn pretty(v: &Value) -> String {
    match v {
        Value::String(x) => format!("{x}\n"),
        _ => format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default()),
    }
}
