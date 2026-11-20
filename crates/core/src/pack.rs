//! `.hippack`：把一棵子树导出成单个 JSON 文件（节点内容 + L0/L1 + 关联），导入时重新生成向量。
//! 向量不入包：换 embedding 模型后导入也能用。

use crate::error::{Error, Result};
use crate::space::{Space, WriteOpts};
use crate::uri;
use serde_json::{Value, json};

/// 包导出时的根 URI。新包直接记了 `root_uri`；老包只有 `root_name`，
/// 这时从关联的 `from`（一定在包内）里按「路径段边界」反推，找不到就不改写。
fn pack_root_uri(pack: &Value) -> Option<String> {
    if let Some(r) = pack["root_uri"].as_str().filter(|r| !r.is_empty()) {
        return Some(r.to_string());
    }
    let name = pack["root_name"].as_str().filter(|n| !n.is_empty())?;
    let needle = format!("/{name}");
    pack["relations"].as_array()?.iter().filter_map(|r| r["from"].as_str()).find_map(|f| {
        let mut from = 0;
        while let Some(i) = f[from..].find(&needle) {
            let end = from + i + needle.len();
            if end == f.len() || f.as_bytes()[end] == b'/' {
                return Some(f[..end].to_string());
            }
            from += i + 1;
        }
        None
    })
}

impl Space {
    pub fn export_pack(&self, root: &str, out_path: &str) -> Result<Value> {
        let root = uri::normalize(root)?;
        self.require(&root)?;
        let mut nodes = Vec::new();
        for info in self.subtree(&root)? {
            let n = self.require(&info.uri)?;
            let rel = if info.uri == root { String::new() } else { info.uri[root.len() + 1..].to_string() };
            nodes.push(json!({"rel": rel, "is_dir": n.is_dir, "content": n.content, "abstract": n.abstract_, "overview": n.overview, "meta": n.meta}));
        }
        let rels: Vec<Value> = self.all_relations_in(&root)?.into_iter().map(|(f, t, r)| json!({"from": f, "to": t, "reason": r})).collect();
        let pack = json!({"format": "hippack", "version": 1, "root_name": uri::name(&root), "root_uri": root, "nodes": nodes, "relations": rels});
        let p = crate::config::expand(out_path);
        let p = if p.extension().is_none() { p.with_extension("hippack") } else { p };
        std::fs::write(&p, serde_json::to_string(&pack)?)?;
        Ok(json!({"file": p.to_string_lossy(), "nodes": nodes.len()}))
    }

    pub fn import_pack(&self, file: &str, parent: &str, force: bool) -> Result<Value> {
        let raw = std::fs::read_to_string(crate::config::expand(file))?;
        let pack: Value = serde_json::from_str(&raw)?;
        if pack["format"] != "hippack" {
            return Err(Error::invalid("不是 hippack 文件"));
        }
        let parent = uri::normalize(parent)?;
        let root = uri::join(&parent, pack["root_name"].as_str().unwrap_or("imported"));
        if self.exists(&root) {
            if !force {
                return Err(Error::exists(format!("目标已存在: {root}（加 force 覆盖）")));
            }
            self.remove(&root, true)?;
        }
        self.mkdir(&root)?;
        let mut count = 0;
        let mut dirs = vec![root.clone()];
        for n in pack["nodes"].as_array().ok_or_else(|| Error::invalid("hippack 缺 nodes"))? {
            let rel = n["rel"].as_str().unwrap_or("");
            if rel.is_empty() {
                continue;
            }
            let u = uri::normalize(&uri::join(&root, rel))?;
            if !uri::is_under(&u, &root) {
                return Err(Error::invalid("hippack 含越界路径"));
            }
            if n["is_dir"].as_bool().unwrap_or(false) {
                self.mkdir(&u)?;
                dirs.push(u);
            } else {
                let meta = n["meta"].clone();
                let no_index = meta.get("no_index").and_then(|v| v.as_bool()).unwrap_or(false);
                self.write_file(&u, n["content"].as_str().unwrap_or(""), &WriteOpts { no_index, meta: Some(meta) })?;
                if let Some(a) = n["abstract"].as_str().filter(|a| !a.is_empty() && !no_index) {
                    self.set_abstract(&u, a)?;
                }
                count += 1;
            }
        }
        let old_root = pack_root_uri(&pack);
        for r in pack["relations"].as_array().cloned().unwrap_or_default() {
            let (Some(f), Some(t)) = (r["from"].as_str(), r["to"].as_str()) else { continue };
            // 包内关联的 URI 是旧根下的，改写到新根；包外的原样保留
            let remap = |u: &str| -> String {
                match &old_root {
                    Some(old) if uri::is_under(u, old) => format!("{root}{}", &u[old.len()..]),
                    _ => u.to_string(),
                }
            };
            let _ = self.link(&remap(f), &[remap(t)], r["reason"].as_str().unwrap_or(""));
        }
        self.refresh_dirs(&dirs)?;
        Ok(json!({"root_uri": root, "files": count}))
    }
}

// 为什么单独测：.hippack 是用户在机器间搬数据的唯一手段。错了在界面上表现为：
// 导入后内容 / 摘要丢失、重复导入悄悄覆盖、恶意包写到别的目录，或关联指向错路径被静默丢掉。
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

    fn put(s: &Space, u: &str, text: &str) {
        s.write_and_refresh(u, text, &WriteOpts::default()).unwrap();
    }

    fn tmp(name: &str) -> String {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("hippo-pack-test-{}-{n}-{name}", std::process::id())).to_string_lossy().into_owned()
    }

    fn rel_targets(s: &Space, from: &str) -> Vec<String> {
        s.relations(from).unwrap().iter().map(|r| r["uri"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn export_then_import_round_trips_content_abstract_and_relations() {
        let s = space();
        put(&s, "hippo://resources/kb/a.md", "红烧肉的做法");
        put(&s, "hippo://resources/kb/sub/b.md", "向量检索");
        s.set_abstract("hippo://resources/kb/a.md", "一道菜").unwrap();
        s.link("hippo://resources/kb/a.md", &["hippo://resources/kb/sub/b.md".to_string()], "相关").unwrap();
        let file = tmp("rt");
        let out = s.export_pack("hippo://resources/kb", &file).unwrap();
        assert_eq!(out["nodes"], 4, "根目录 + sub + 两个文件");
        let file = out["file"].as_str().unwrap().to_string();
        assert!(file.ends_with(".hippack"), "没写扩展名时自动补 .hippack：{file}");

        let r = s.import_pack(&file, "hippo://resources/copy", false).unwrap();
        assert_eq!(r["root_uri"], "hippo://resources/copy/kb");
        assert_eq!(r["files"], 2);
        let a = s.require("hippo://resources/copy/kb/a.md").unwrap();
        assert_eq!(a.content, "红烧肉的做法");
        assert_eq!(a.abstract_, "一道菜", "导出时的摘要原样带回，不用重新生成");
        assert_eq!(s.require("hippo://resources/copy/kb/sub/b.md").unwrap().content, "向量检索");
        assert_eq!(rel_targets(&s, "hippo://resources/copy/kb/a.md"), ["hippo://resources/copy/kb/sub/b.md"], "包内关联重映射到新根");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn import_refuses_existing_target_unless_forced() {
        let s = space();
        put(&s, "hippo://resources/kb/a.md", "旧内容");
        let file = s.export_pack("hippo://resources/kb", &tmp("force")).unwrap()["file"].as_str().unwrap().to_string();
        put(&s, "hippo://resources/kb/a.md", "改过的内容");
        put(&s, "hippo://resources/kb/extra.md", "多出来的文件");
        let err = s.import_pack(&file, "hippo://resources", false).unwrap_err();
        assert!(err.to_string().contains("已存在"), "{err}");
        assert_eq!(s.require("hippo://resources/kb/a.md").unwrap().content, "改过的内容", "拒绝时不能动现有数据");
        s.import_pack(&file, "hippo://resources", true).unwrap();
        assert_eq!(s.require("hippo://resources/kb/a.md").unwrap().content, "旧内容");
        assert!(!s.exists("hippo://resources/kb/extra.md"), "force 是整棵替换，包里没有的文件要消失");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn import_rejects_non_pack_and_path_escape() {
        let s = space();
        let f = tmp("bad.hippack");
        std::fs::write(&f, r#"{"format":"zip","nodes":[]}"#).unwrap();
        assert!(s.import_pack(&f, "hippo://resources", false).is_err(), "format 不对要拒绝");
        std::fs::write(&f, "不是 json").unwrap();
        assert!(s.import_pack(&f, "hippo://resources", false).is_err());
        // 恶意包：用 .. 跳出导入根，写到别的目录
        std::fs::write(&f, r#"{"format":"hippack","root_name":"evil","nodes":[{"rel":"../../user/pwn.md","is_dir":false,"content":"x","abstract":"","overview":"","meta":{}}],"relations":[]}"#).unwrap();
        assert!(s.import_pack(&f, "hippo://resources", false).is_err(), "越界路径必须拒绝");
        assert!(!s.exists("hippo://user/pwn.md"));
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn export_of_missing_root_fails() {
        let s = space();
        assert!(s.export_pack("hippo://resources/nope", &tmp("missing")).is_err());
    }

    #[test]
    fn external_relation_targets_with_a_similar_prefix_are_kept_as_is() {
        let s = space();
        put(&s, "hippo://resources/kb/a.md", "包内文件");
        put(&s, "hippo://resources/kbase/x.md", "包外、名字只是前缀相同的文件");
        s.link("hippo://resources/kb/a.md", &["hippo://resources/kbase/x.md".to_string()], "外部参考").unwrap();
        let file = s.export_pack("hippo://resources/kb", &tmp("ext")).unwrap()["file"].as_str().unwrap().to_string();
        s.import_pack(&file, "hippo://resources/copy", false).unwrap();
        assert_eq!(
            rel_targets(&s, "hippo://resources/copy/kb/a.md"),
            ["hippo://resources/kbase/x.md"],
            "包外的关联目标要原样保留；/kb 只是 /kbase 的前缀，不能被当成包内路径改写（否则关联被静默丢掉）"
        );
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn legacy_pack_without_root_uri_still_remaps_on_segment_boundaries() {
        // 没有 root_uri 的老包：只能靠 root_name 反推，且必须在路径段边界上，/kbase 不能被当成 /kb
        let s = space();
        put(&s, "hippo://resources/copy/kb/a.md", "a");
        put(&s, "hippo://resources/copy/kb/sub/b.md", "b");
        put(&s, "hippo://resources/kbase/x.md", "x");
        let f = tmp("legacy.hippack");
        let node = |rel: &str, dir: bool, c: &str| json!({"rel": rel, "is_dir": dir, "content": c, "abstract": "", "overview": "", "meta": {}});
        let pack = json!({"format": "hippack", "version": 1, "root_name": "kb",
            "nodes": [node("", true, ""), node("a.md", false, "a"), node("sub", true, ""), node("sub/b.md", false, "b")],
            "relations": [
                {"from": "hippo://resources/kbase/x.md", "to": "hippo://resources/kb/a.md", "reason": "先出现的相似前缀"},
                {"from": "hippo://resources/kb/a.md", "to": "hippo://resources/kb/sub/b.md", "reason": "包内"},
                {"from": "hippo://resources/kb/a.md", "to": "hippo://resources/kbase/x.md", "reason": "包外"}]});
        std::fs::write(&f, pack.to_string()).unwrap();
        s.import_pack(&f, "hippo://resources/new", false).unwrap();
        let t = rel_targets(&s, "hippo://resources/new/kb/a.md");
        assert!(t.contains(&"hippo://resources/new/kb/sub/b.md".to_string()), "{t:?}");
        assert!(t.contains(&"hippo://resources/kbase/x.md".to_string()), "{t:?}");
        let _ = std::fs::remove_file(f);
    }
}
