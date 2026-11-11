//! `hippo://` URI 规整与路径运算。
//!
//! 规则：必须以 `hippo://` 开头（缺省时自动补）；合并重复斜杠；去掉末尾斜杠；拒绝 `..`。
//! 根是 `hippo://`，一级目录有 resources / user / agent / session / temp。

use crate::error::{Error, Result};

pub const SCHEME: &str = "hippo://";

pub fn normalize(input: &str) -> Result<String> {
    let s = input.trim();
    let rest = s.strip_prefix(SCHEME).unwrap_or(s);
    let mut parts = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(Error::invalid(format!("URI 不允许包含 ..: {input}"))),
            s => parts.push(s),
        }
    }
    Ok(format!("{SCHEME}{}", parts.join("/")))
}

pub fn is_root(uri: &str) -> bool {
    uri == SCHEME
}

pub fn segments(uri: &str) -> Vec<&str> {
    uri.strip_prefix(SCHEME).unwrap_or(uri).split('/').filter(|s| !s.is_empty()).collect()
}

pub fn parent(uri: &str) -> Option<String> {
    if is_root(uri) {
        return None;
    }
    let segs = segments(uri);
    Some(format!("{SCHEME}{}", segs[..segs.len() - 1].join("/")))
}

pub fn name(uri: &str) -> String {
    segments(uri).last().map(|s| s.to_string()).unwrap_or_default()
}

pub fn join(base: &str, child: &str) -> String {
    let b = base.trim_end_matches('/');
    format!("{b}/{}", child.trim_start_matches('/'))
}

pub fn depth(uri: &str) -> usize {
    segments(uri).len()
}

/// `uri` 是否等于 `prefix` 或在其之下
pub fn is_under(uri: &str, prefix: &str) -> bool {
    if is_root(prefix) {
        return true;
    }
    uri == prefix || (uri.starts_with(prefix) && uri.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// 从 URI 推断上下文类型：memory / skill / session / resource
pub fn context_type(uri: &str) -> &'static str {
    let segs = segments(uri);
    if segs.contains(&"memories") {
        "memory"
    } else if segs.contains(&"skills") {
        "skill"
    } else if segs.first() == Some(&"session") {
        "session"
    } else {
        "resource"
    }
}

/// 把文件名/标题变成可作 URI 段的名字
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().chars() {
        if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
            out.push(c);
        } else if (c.is_whitespace() || c == '/' || c == '\\' || c == ':')
            && !out.ends_with('_') {
                out.push('_');
            }
    }
    let t = out.trim_matches(|c| c == '_' || c == '.').to_string();
    let t: String = t.chars().take(60).collect();
    if t.is_empty() { "untitled".into() } else { t }
}

/// 文件名规整：保留扩展名与中文，把空格等换成 `_`
pub fn slug_keep_ext(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '@') {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.is_empty() { "untitled".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cases() {
        assert_eq!(normalize("hippo://a//b/").unwrap(), "hippo://a/b");
        assert_eq!(normalize("/resources/x").unwrap(), "hippo://resources/x");
        assert_eq!(normalize("hippo://").unwrap(), "hippo://");
        assert!(normalize("hippo://a/../b").is_err());
    }

    #[test]
    fn path_ops() {
        assert_eq!(parent("hippo://a/b").unwrap(), "hippo://a");
        assert_eq!(parent("hippo://a").unwrap(), "hippo://");
        assert!(parent("hippo://").is_none());
        assert_eq!(name("hippo://a/b.md"), "b.md");
        assert!(is_under("hippo://a/b", "hippo://a"));
        assert!(!is_under("hippo://ab", "hippo://a"));
        assert_eq!(context_type("hippo://user/u/memories/profile.md"), "memory");
    }
}
