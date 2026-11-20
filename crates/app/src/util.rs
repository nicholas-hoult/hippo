//! 与界面无关的小工具：URI 拆分、体积 / 时间显示、JSON 取值。这些是纯函数，单元测试在文件末尾。

use serde_json::Value;

/// 状态栏 / 管理页里 embedding 的显示：本地模型首次要下载，要让用户看到它在做什么。
/// 旧服务端没有 `embedding_state` 字段时按就绪显示。
pub fn embedding_label(status: &Value) -> String {
    let sig = status["embedding"].as_str().unwrap_or("?");
    match status["embedding_state"].as_str().unwrap_or("ready") {
        "loading" => format!("{sig} · 正在下载 / 加载模型…"),
        "failed" => format!("{sig} · 加载失败，下次使用会重试"),
        "pending" => format!("{sig} · 尚未加载"),
        _ => sig.to_string(),
    }
}

/// URI 的父级；`hippo://` 没有父级
pub fn parent_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("hippo://")?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return None;
    }
    match rest.rfind('/') {
        Some(i) => Some(format!("hippo://{}", &rest[..i])),
        None => Some("hippo://".to_string()),
    }
}

pub fn join_uri(parent: &str, name: &str) -> String {
    let name = name.trim_matches('/');
    if parent.ends_with('/') { format!("{parent}{name}") } else { format!("{parent}/{name}") }
}

/// 最后一段名字；根显示为 `hippo://`
pub fn base_name(uri: &str) -> String {
    let rest = uri.strip_prefix("hippo://").unwrap_or(uri).trim_end_matches('/');
    if rest.is_empty() { "hippo://".into() } else { rest.rsplit('/').next().unwrap_or(rest).to_string() }
}

pub fn is_under(uri: &str, root: &str) -> bool {
    uri == root || uri.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
}

pub fn fmt_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

/// ISO 时间显示到秒：`2026-11-12T08:01:02+00:00` -> `2026-11-12 08:01:02`
pub fn fmt_time(iso: &str) -> String {
    iso.chars().take(19).collect::<String>().replacen('T', " ", 1)
}

pub fn jstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub fn ju64(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(|x| x.as_u64()).unwrap_or(0)
}

/// 截断到 n 个字符并去掉换行，用于表格单元格
pub fn one_line(s: &str, n: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > n { format!("{}…", flat.chars().take(n).collect::<String>()) } else { flat }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 为什么单独测：本地模型首次要下载约 100MB。状态栏如果一直只显示 "local:bge…" 却不说在下载，
    // 用户会以为导入卡死了；失败时更要明确提示，而不是静默。
    #[core::prelude::v1::test]
    fn embedding_label_tells_users_what_the_model_is_doing() {
        let st = |state: &str, err: &str| serde_json::json!({"embedding": "local:bge-small-zh:512", "embedding_state": state, "embedding_error": err});
        assert_eq!(embedding_label(&st("ready", "")), "local:bge-small-zh:512");
        assert_eq!(embedding_label(&st("loading", "")), "local:bge-small-zh:512 · 正在下载 / 加载模型…");
        assert_eq!(embedding_label(&st("failed", "timeout")), "local:bge-small-zh:512 · 加载失败，下次使用会重试");
        assert_eq!(embedding_label(&st("pending", "")), "local:bge-small-zh:512 · 尚未加载");
        // 旧服务端没有 embedding_state 字段：按就绪显示，不误报
        assert_eq!(embedding_label(&serde_json::json!({"embedding": "hash:512"})), "hash:512");
        assert_eq!(embedding_label(&serde_json::json!({})), "?");
    }

    #[core::prelude::v1::test]
    fn parent_and_join() {
        assert_eq!(parent_uri("hippo://resources/a/b.md").as_deref(), Some("hippo://resources/a"));
        assert_eq!(parent_uri("hippo://resources").as_deref(), Some("hippo://"));
        assert_eq!(parent_uri("hippo://"), None);
        assert_eq!(join_uri("hippo://", "resources"), "hippo://resources");
        assert_eq!(join_uri("hippo://resources/", "/x/"), "hippo://resources/x");
    }

    #[core::prelude::v1::test]
    fn names_and_prefix() {
        assert_eq!(base_name("hippo://resources/a/b.md"), "b.md");
        assert_eq!(base_name("hippo://"), "hippo://");
        assert!(is_under("hippo://a/b", "hippo://a"));
        assert!(!is_under("hippo://ab", "hippo://a"));
    }

    #[core::prelude::v1::test]
    fn size_and_time() {
        assert_eq!(fmt_size(12), "12 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_time("2026-11-12T08:01:02+00:00"), "2026-11-12 08:01:02");
        assert_eq!(one_line("a\n  b   c", 10), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc…");
    }
}
