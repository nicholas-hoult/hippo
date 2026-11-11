//! `.hippopack`：把一棵子树导出成单个 JSON 文件（节点内容 + L0/L1 + 关联），导入时重新生成向量。
//! 向量不入包：换 embedding 模型后导入也能用。

use crate::error::{Error, Result};
use crate::space::{Space, WriteOpts};
use crate::uri;
use serde_json::{Value, json};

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
        let pack = json!({"format": "hippopack", "version": 1, "root_name": uri::name(&root), "nodes": nodes, "relations": rels});
        let p = crate::config::expand(out_path);
        let p = if p.extension().is_none() { p.with_extension("hippopack") } else { p };
        std::fs::write(&p, serde_json::to_string(&pack)?)?;
        Ok(json!({"file": p.to_string_lossy(), "nodes": nodes.len()}))
    }

    pub fn import_pack(&self, file: &str, parent: &str, force: bool) -> Result<Value> {
        let raw = std::fs::read_to_string(crate::config::expand(file))?;
        let pack: Value = serde_json::from_str(&raw)?;
        if pack["format"] != "hippopack" {
            return Err(Error::invalid("不是 hippopack 文件"));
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
        for n in pack["nodes"].as_array().ok_or_else(|| Error::invalid("hippopack 缺 nodes"))? {
            let rel = n["rel"].as_str().unwrap_or("");
            if rel.is_empty() {
                continue;
            }
            let u = uri::normalize(&uri::join(&root, rel))?;
            if !uri::is_under(&u, &root) {
                return Err(Error::invalid("hippopack 含越界路径"));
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
        for r in pack["relations"].as_array().cloned().unwrap_or_default() {
            let (Some(f), Some(t)) = (r["from"].as_str(), r["to"].as_str()) else { continue };
            // 包内关联的 URI 是旧根下的，按名字重映射；包外的原样保留
            let old_root_name = pack["root_name"].as_str().unwrap_or("");
            let remap = |u: &str| -> String {
                match u.find(&format!("/{old_root_name}")) {
                    Some(i) if !old_root_name.is_empty() => format!("{root}{}", &u[i + 1 + old_root_name.len()..]),
                    _ => u.to_string(),
                }
            };
            let _ = self.link(&remap(f), &[remap(t)], r["reason"].as_str().unwrap_or(""));
        }
        self.refresh_dirs(&dirs)?;
        Ok(json!({"root_uri": root, "files": count}))
    }
}
