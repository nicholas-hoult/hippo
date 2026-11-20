//! 检索：`find`（目录递归 + 分数传播）与 `search`（会话感知的查询规划）。
//!
//! find 流程：
//! 1. 全局混合检索（向量 + BM25）拿到命中的节点/正文块，作为"高分起点"；
//! 2. 从范围根目录出发，优先队列（按分数）下钻：子项分 = α·子项自身分 + (1-α)·父目录分；
//! 3. 前 limit 名连续 3 轮不变即收敛；候选 = 访问过的所有节点 ∪ 全局命中。

use crate::error::Result;
use crate::index::Entry;
use crate::space::Space;
use crate::text::truncate_chars;
use crate::uri;
use serde::Serialize;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct FindReq {
    pub query: String,
    pub target_uri: Option<String>,
    pub limit: usize,
    pub score_threshold: Option<f32>,
    /// 调用者可见的根（来自租户权限）；空 = 整个空间
    pub roots: Vec<String>,
    /// 只要某类上下文：resource / memory / skill
    pub context_type: Option<String>,
    /// 结果里是否包含目录（默认只返回文件）
    pub include_dirs: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub uri: String,
    pub context_type: String,
    pub is_dir: bool,
    /// 最佳匹配所在层：0 摘要 / 1 概览 / 2 正文
    pub level: u8,
    pub score: f32,
    #[serde(rename = "abstract")]
    pub abstract_: String,
    pub snippet: String,
    pub match_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct FindResult {
    pub memories: Vec<Hit>,
    pub resources: Vec<Hit>,
    pub skills: Vec<Hit>,
    pub total: usize,
    pub query_plan: Vec<Value>,
}

impl FindResult {
    pub fn hits(&self) -> Vec<&Hit> {
        let mut v: Vec<&Hit> = self.memories.iter().chain(&self.resources).chain(&self.skills).collect();
        v.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
        v
    }
    fn from_hits(mut hits: Vec<Hit>, plan: Vec<Value>) -> Self {
        hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
        let mut r = FindResult { total: hits.len(), query_plan: plan, ..Default::default() };
        for h in hits {
            match h.context_type.as_str() {
                "memory" => r.memories.push(h),
                "skill" => r.skills.push(h),
                _ => r.resources.push(h),
            }
        }
        r
    }
}

#[derive(PartialEq)]
struct Pq(f32, String);
impl Eq for Pq {}
impl PartialOrd for Pq {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Pq {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.partial_cmp(&o.0).unwrap_or(Ordering::Equal).then_with(|| o.1.cmp(&self.1))
    }
}

struct Cand {
    score: f32,
    level: u8,
    snippet: String,
    reason: &'static str,
}

impl Space {
    pub fn find(&self, req: &FindReq) -> Result<FindResult> {
        let hits = self.find_hits(req)?;
        Ok(FindResult::from_hits(hits, vec![json!({"query": req.query, "context_type": req.context_type, "priority": 1})]))
    }

    fn find_hits(&self, req: &FindReq) -> Result<Vec<Hit>> {
        let limit = if req.limit == 0 { 10 } else { req.limit };
        let alpha = self.cfg.retrieval.alpha.clamp(0.0, 1.0);
        let thr = req.score_threshold.unwrap_or(self.cfg.retrieval.score_threshold);
        let roots: Vec<String> = match &req.target_uri {
            Some(t) => vec![uri::normalize(t)?],
            None if req.roots.is_empty() => vec!["hippo://".into()],
            None => req.roots.clone(),
        };
        if req.query.trim().is_empty() {
            return Ok(vec![]);
        }
        let qv = self.emb.embed(std::slice::from_ref(&req.query))?.remove(0);
        let in_scope = |e: &Entry| roots.iter().any(|r| uri::is_under(&e.uri, r)) && !uri::is_under(&e.uri, "hippo://session") && !uri::is_under(&e.uri, "hippo://temp");
        let want = |u: &str| req.context_type.as_deref().is_none_or(|t| t == uri::context_type(u));

        let mut cands: HashMap<String, Cand> = HashMap::new();
        let mut start: Vec<(f32, String)> = Vec::new();
        {
            let idx = self.index.read().unwrap();
            let g = idx.search(&qv, &req.query, 60, self.cfg.retrieval.hybrid_weight, &in_scope);
            for (id, s) in g {
                let e = idx.entry(id).clone();
                let snippet = if e.level == 2 { self.chunk_text(&e.uri, e.chunk).unwrap_or_default() } else { String::new() };
                let c = cands.entry(e.uri.clone()).or_insert(Cand { score: f32::MIN, level: e.level, snippet: String::new(), reason: "global" });
                if s > c.score {
                    *c = Cand { score: s, level: e.level, snippet, reason: "global" };
                }
            }
        }
        // 起点：全局命中的目录（文件取其父目录）+ 范围根
        let mut seen = HashSet::new();
        let mut gl: Vec<(&String, &Cand)> = cands.iter().collect();
        gl.sort_by(|a, b| b.1.score.partial_cmp(&a.1.score).unwrap_or(Ordering::Equal));
        for (u, c) in gl.into_iter().take(8) {
            let d = match self.get(u)? {
                Some(n) if n.is_dir => u.clone(),
                _ => uri::parent(u).unwrap_or_default(),
            };
            if !d.is_empty() && seen.insert(d.clone()) {
                start.push((c.score.max(0.0), d));
            }
        }
        for r in &roots {
            if self.exists(r) && seen.insert(r.clone()) {
                start.push((0.0, r.clone()));
            }
        }
        // 递归下钻
        let mut pq: BinaryHeap<Pq> = start.into_iter().map(|(s, d)| Pq(s, d)).collect();
        let mut visited: HashSet<String> = HashSet::new();
        let mut last_top: Vec<String> = Vec::new();
        let mut stable = 0;
        let mut pops = 0;
        let global_snapshot: HashMap<String, f32> = cands.iter().map(|(k, v)| (k.clone(), v.score)).collect();
        while let Some(Pq(pscore, dir)) = pq.pop() {
            if !visited.insert(dir.clone()) {
                continue;
            }
            pops += 1;
            if pops > 2000 {
                break;
            }
            let kids = self.children(&dir)?;
            for k in kids {
                if !in_scope(&Entry { uri: k.uri.clone(), level: 0, chunk: 0, deleted: false }) {
                    continue;
                }
                let own = {
                    let idx = self.index.read().unwrap();
                    let cos = idx.l0_of(&k.uri).map(|id| crate::embed::dot(&qv, idx.vector(id))).unwrap_or(0.0);
                    cos.max(global_snapshot.get(&k.uri).copied().unwrap_or(0.0))
                };
                let fin = alpha * own + (1.0 - alpha) * pscore;
                if fin > 0.0 {
                    let e = cands.entry(k.uri.clone()).or_insert(Cand { score: f32::MIN, level: 0, snippet: String::new(), reason: "hierarchical" });
                    if fin > e.score {
                        let keep_snip = if e.reason == "global" { std::mem::take(&mut e.snippet) } else { String::new() };
                        let keep_lvl = if e.reason == "global" { e.level } else { 0 };
                        *e = Cand { score: fin, level: keep_lvl, snippet: keep_snip, reason: if e.reason == "global" { "global+hierarchical" } else { "hierarchical" } };
                    }
                }
                if k.is_dir && fin >= thr.max(0.0) && !visited.contains(&k.uri) {
                    pq.push(Pq(fin, k.uri.clone()));
                }
            }
            // 收敛检查
            let mut top: Vec<(&String, f32)> = cands.iter().filter(|(u, _)| want(u)).map(|(u, c)| (u, c.score)).collect();
            top.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal).then(a.0.cmp(b.0)));
            let cur: Vec<String> = top.into_iter().take(limit).map(|x| x.0.clone()).collect();
            if cur == last_top && cur.len() >= limit {
                stable += 1;
                if stable >= 3 {
                    break;
                }
            } else {
                stable = 0;
            }
            last_top = cur;
        }
        // 组装
        let mut ranked: Vec<(String, Cand)> = cands.into_iter().filter(|(u, c)| want(u) && c.score > thr && c.score > 0.0 && !roots.iter().any(|r| r == u)).collect();
        ranked.sort_by(|a, b| b.1.score.partial_cmp(&a.1.score).unwrap_or(Ordering::Equal).then(a.0.cmp(&b.0)));
        let mut out = Vec::new();
        for (u, c) in ranked {
            if out.len() >= limit {
                break;
            }
            let Some(info) = self.get(&u)? else { continue };
            if info.is_dir && !req.include_dirs {
                continue;
            }
            out.push(Hit {
                context_type: uri::context_type(&u).to_string(),
                is_dir: info.is_dir,
                level: c.level,
                score: (c.score * 10000.0).round() / 10000.0,
                abstract_: info.abstract_,
                snippet: truncate_chars(&c.snippet, 240),
                match_reason: c.reason.to_string(),
                uri: u,
            });
        }
        Ok(out)
    }

    fn chunk_text(&self, u: &str, chunk: u32) -> Option<String> {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT text FROM vectors WHERE uri=?1 AND level=2 AND chunk=?2", rusqlite::params![u, chunk as i64], |r| r.get(0)).ok()
    }

    /// 会话感知检索：把会话近期上下文与问题拼成多路查询，合并结果。
    /// 配了 VLM 时让它规划查询；否则按标点/连词拆分 + 上下文扩展。
    pub fn search(&self, req: &FindReq, session_context: &[String]) -> Result<FindResult> {
        let plan = self.plan_queries(&req.query, session_context, req.context_type.as_deref());
        let mut merged: HashMap<String, (Hit, u32)> = HashMap::new();
        for p in &plan {
            let q = p["query"].as_str().unwrap_or("").to_string();
            let mut r = req.clone();
            r.query = q;
            if let Some(t) = p["context_type"].as_str()
                && req.context_type.is_none()
                && matches!(t, "memory" | "resource" | "skill")
                && plan.len() > 1
            {
                // 规划里指定了类型的子查询只取该类型，但不丢整体回退：下面主查询仍是全类型
                r.context_type = Some(t.to_string());
            }
            for h in self.find_hits(&r)? {
                merged.entry(h.uri.clone()).and_modify(|(old, n)| {
                    *n += 1;
                    if h.score > old.score {
                        *old = h.clone();
                    }
                }).or_insert((h, 1));
            }
        }
        let limit = if req.limit == 0 { 10 } else { req.limit };
        let mut hits: Vec<Hit> = merged.into_values().map(|(mut h, n)| {
            h.score = ((h.score + 0.02 * (n - 1) as f32) * 10000.0).round() / 10000.0;
            h
        }).collect();
        hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
        hits.truncate(limit);
        Ok(FindResult::from_hits(hits, plan))
    }

    fn plan_queries(&self, query: &str, ctx: &[String], context_type: Option<&str>) -> Vec<Value> {
        if let Some(llm) = &self.llm {
            let sys = "你是检索规划器。根据会话上下文和用户问题，输出 1-4 个检索查询，只输出 JSON 数组：[{\"query\":\"...\",\"context_type\":\"resource|memory|skill\",\"priority\":1}]";
            let user = format!("会话上下文:\n{}\n\n问题: {query}", ctx.join("\n"));
            if let Ok(r) = llm.chat(sys, &user)
                && let Some(Value::Array(a)) = crate::embed::extract_json(&r)
            {
                let v: Vec<Value> = a.into_iter().filter(|x| x["query"].as_str().is_some_and(|s| !s.trim().is_empty())).take(4).collect();
                if !v.is_empty() {
                    return v;
                }
            }
        }
        let mut plan = vec![json!({"query": query, "context_type": context_type, "priority": 1})];
        // 按标点和连词拆子问题
        let splitter = regex::Regex::new(r"[？?；;。\n]|\s+and\s+|以及|并且|还有|同时").unwrap();
        let parts: Vec<&str> = splitter.split(query).map(|s| s.trim()).filter(|s| s.chars().count() >= 4).collect();
        if parts.len() > 1 {
            for p in parts.into_iter().take(3) {
                plan.push(json!({"query": p, "context_type": context_type, "priority": 2}));
            }
        }
        if !ctx.is_empty() {
            let recent: Vec<&String> = ctx.iter().rev().take(3).collect();
            let joined = recent.into_iter().rev().cloned().collect::<Vec<_>>().join(" ");
            plan.push(json!({"query": format!("{query} {}", truncate_chars(&joined, 200)), "context_type": context_type, "priority": 3}));
        }
        plan
    }
}

// 为什么单独测：检索是产品核心，find 的范围过滤、类型过滤、阈值、条数限制和 search 的查询规划
// 全靠这里的规则；错了在界面上表现为：搜到不该看的目录（session / temp / 越权根）、
// limit 不生效、全局命中被目录分数压没，或子问题没拆开导致多问题查询只命中一半。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::embed::HashEmbedder;
    use crate::space::WriteOpts;
    use std::sync::Arc;

    fn space() -> Space {
        let cfg = Config::offline_default();
        let dim = cfg.embedding.dimension;
        Space::open_memory(Arc::new(HashEmbedder::new(dim)), None, Arc::new(cfg)).unwrap()
    }

    fn put(s: &Space, u: &str, text: &str) {
        // 与导入的真实路径一致：写完刷新祖先目录的摘要和向量，目录才可能被检索到
        s.write_and_refresh(u, text, &WriteOpts::default()).unwrap();
    }

    fn req(q: &str) -> FindReq {
        FindReq { query: q.into(), limit: 10, ..Default::default() }
    }

    fn uris(r: &FindResult) -> Vec<String> {
        r.hits().into_iter().map(|h| h.uri.clone()).collect()
    }

    fn hit(u: &str, score: f32) -> Hit {
        Hit { uri: u.into(), context_type: uri::context_type(u).into(), is_dir: false, level: 2, score, abstract_: String::new(), snippet: String::new(), match_reason: "global".into() }
    }

    #[test]
    fn from_hits_buckets_by_type_and_sorts_by_score() {
        let r = FindResult::from_hits(
            vec![hit("hippo://resources/a.md", 0.2), hit("hippo://agent/memories/m.md", 0.9), hit("hippo://agent/skills/s", 0.5), hit("hippo://resources/b.md", 0.7)],
            vec![],
        );
        assert_eq!(r.total, 4);
        assert_eq!(r.memories.len(), 1);
        assert_eq!(r.skills.len(), 1);
        assert_eq!(r.resources.iter().map(|h| h.uri.as_str()).collect::<Vec<_>>(), ["hippo://resources/b.md", "hippo://resources/a.md"], "同一类内按分数降序");
        let all: Vec<f32> = r.hits().iter().map(|h| h.score).collect();
        assert_eq!(all, [0.9, 0.7, 0.5, 0.2], "hits() 跨类按分数降序");
    }

    #[test]
    fn priority_queue_pops_higher_score_first_and_breaks_ties_by_smaller_uri() {
        let mut h = BinaryHeap::new();
        h.push(Pq(0.5, "hippo://resources/z".into()));
        h.push(Pq(0.9, "hippo://resources/m".into()));
        h.push(Pq(0.5, "hippo://resources/a".into()));
        let order: Vec<String> = std::iter::from_fn(|| h.pop().map(|p| p.1)).collect();
        assert_eq!(order, ["hippo://resources/m", "hippo://resources/a", "hippo://resources/z"], "同分时按 URI 字典序，保证结果稳定可复现");
    }

    #[test]
    fn plan_without_llm_splits_sub_questions_and_drops_short_pieces() {
        let s = space();
        let plan = s.plan_queries("怎么做红烧肉；如何加速向量检索", &[], None);
        let qs: Vec<(&str, i64)> = plan.iter().map(|p| (p["query"].as_str().unwrap(), p["priority"].as_i64().unwrap())).collect();
        assert_eq!(qs, [("怎么做红烧肉；如何加速向量检索", 1), ("怎么做红烧肉", 2), ("如何加速向量检索", 2)], "整句优先级 1 在前，子问题优先级 2");
        // 拆出来不足 4 个字的碎片不算子问题；只剩一段时不拆
        let plan = s.plan_queries("怎么做红烧肉；好", &[], None);
        assert_eq!(plan.len(), 1, "只有一个够长的片段时不应拆分");
    }

    #[test]
    fn plan_without_llm_appends_recent_session_context_in_order() {
        let s = space();
        let ctx: Vec<String> = ["第一条", "第二条", "第三条", "第四条"].iter().map(|x| x.to_string()).collect();
        let plan = s.plan_queries("红烧肉", &ctx, None);
        let last = plan.last().unwrap();
        assert_eq!(last["priority"], 3);
        let q = last["query"].as_str().unwrap();
        assert!(q.starts_with("红烧肉 "), "{q}");
        assert!(!q.contains("第一条"), "只取最近 3 条：{q}");
        assert!(q.find("第二条").unwrap() < q.find("第四条").unwrap(), "上下文保持原有先后顺序：{q}");
    }

    #[test]
    fn blank_query_returns_nothing() {
        let s = space();
        put(&s, "hippo://resources/a.md", "红烧肉的做法");
        assert!(s.find(&req("   ")).unwrap().hits().is_empty());
        assert!(s.find(&req("")).unwrap().hits().is_empty());
    }

    #[test]
    fn find_ranks_matching_file_first_and_never_returns_dirs_by_default() {
        let s = space();
        put(&s, "hippo://resources/cook/meat.md", "红烧肉的做法：五花肉焯水，加冰糖炒糖色，小火慢炖");
        put(&s, "hippo://resources/tech/index.md", "向量索引使用 HNSW 近似最近邻搜索加速相似度检索");
        let r = s.find(&req("红烧肉怎么做")).unwrap();
        let top = r.hits();
        assert_eq!(top[0].uri, "hippo://resources/cook/meat.md");
        assert!(top.iter().all(|h| !h.is_dir), "默认只返回文件");
        let r = s.find(&FindReq { include_dirs: true, ..req("红烧肉怎么做") }).unwrap();
        assert!(r.hits().iter().any(|h| h.is_dir), "include_dirs 时目录也会出现在结果里");
    }

    #[test]
    fn find_respects_target_uri_scope() {
        let s = space();
        put(&s, "hippo://resources/cook/meat.md", "红烧肉的做法");
        put(&s, "hippo://resources/other/meat2.md", "红烧肉的另一种做法");
        let r = s.find(&FindReq { target_uri: Some("hippo://resources/cook".into()), ..req("红烧肉") }).unwrap();
        assert_eq!(uris(&r), ["hippo://resources/cook/meat.md"]);
    }

    #[test]
    fn find_respects_tenant_roots() {
        let s = space();
        put(&s, "hippo://resources/public/a.md", "红烧肉的做法");
        put(&s, "hippo://resources/secret/b.md", "红烧肉的秘方");
        let r = s.find(&FindReq { roots: vec!["hippo://resources/public".into()], ..req("红烧肉") }).unwrap();
        assert_eq!(uris(&r), ["hippo://resources/public/a.md"], "租户可见根之外的内容不能被检索到");
    }

    #[test]
    fn find_never_searches_session_or_temp() {
        let s = space();
        put(&s, "hippo://resources/a.md", "红烧肉的做法");
        put(&s, "hippo://temp/t.md", "红烧肉的草稿");
        put(&s, "hippo://session/default/s1/note.md", "红烧肉的聊天记录");
        let r = s.find(&req("红烧肉")).unwrap();
        assert_eq!(uris(&r), ["hippo://resources/a.md"], "session / temp 不参与检索");
    }

    #[test]
    fn find_filters_by_context_type() {
        let s = space();
        put(&s, "hippo://resources/a.md", "红烧肉的做法");
        put(&s, "hippo://agent/memories/m.md", "用户喜欢吃红烧肉");
        let m = s.find(&FindReq { context_type: Some("memory".into()), ..req("红烧肉") }).unwrap();
        assert_eq!(uris(&m), ["hippo://agent/memories/m.md"]);
        assert_eq!(m.memories.len(), 1);
        let r = s.find(&FindReq { context_type: Some("resource".into()), ..req("红烧肉") }).unwrap();
        assert_eq!(uris(&r), ["hippo://resources/a.md"]);
    }

    #[test]
    fn find_limit_and_threshold() {
        let s = space();
        for i in 0..6 {
            put(&s, &format!("hippo://resources/d/f{i}.md"), &format!("红烧肉的做法第{i}种"));
        }
        let r = s.find(&FindReq { limit: 3, ..req("红烧肉的做法") }).unwrap();
        assert_eq!(r.hits().len(), 3, "limit 生效");
        let scores: Vec<f32> = r.hits().iter().map(|h| h.score).collect();
        assert!(scores.windows(2).all(|w| w[0] >= w[1]), "按分数降序：{scores:?}");
        let r = s.find(&FindReq { score_threshold: Some(0.999), ..req("完全无关的量子力学") }).unwrap();
        assert!(r.hits().is_empty(), "高阈值下不相关的内容不返回");
    }

    #[test]
    fn search_merges_sub_queries_and_respects_limit() {
        let s = space();
        put(&s, "hippo://resources/cook/meat.md", "红烧肉的做法：五花肉焯水，加冰糖炒糖色");
        put(&s, "hippo://resources/tech/index.md", "向量索引使用 HNSW 近似最近邻搜索加速相似度检索");
        let r = s.search(&req("红烧肉怎么做；向量索引如何加速检索"), &[]).unwrap();
        let u = uris(&r);
        assert!(u.contains(&"hippo://resources/cook/meat.md".to_string()), "{u:?}");
        assert!(u.contains(&"hippo://resources/tech/index.md".to_string()), "两个子问题各命中一个文件：{u:?}");
        assert!(r.query_plan.len() >= 3, "查询规划应留在结果里便于排查：{:?}", r.query_plan);
        let r = s.search(&FindReq { limit: 1, ..req("红烧肉怎么做；向量索引如何加速检索") }, &[]).unwrap();
        assert_eq!(r.hits().len(), 1);
    }
}
