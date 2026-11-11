//! 与界面无关的小工具：URI 拆分、体积 / 时间显示、JSON 取值。这些是纯函数，单元测试在文件末尾。

use serde_json::Value;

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
