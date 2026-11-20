//! 向量索引：自写 HNSW（余弦/点积，向量已归一化）+ BM25 倒排，同一套 id。
//!
//! - 条目少于 `brute_threshold` 或过滤条件很窄时用精确暴力扫描（保证召回 = 1）。
//! - 删除是打墓碑：节点仍留在图里保持可导航，只是不出现在结果里。库重新加载时只载入存活条目，自然压实。
//! - `search` 把 ANN 候选与 BM25 候选合并后统一用 `(1-w)*cos + w*bm25_norm` 打分。

use crate::text::tokenize;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct Entry {
    pub uri: String,
    /// 0 = L0 摘要, 1 = L1 概览, 2 = L2 正文块
    pub level: u8,
    pub chunk: u32,
    pub deleted: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Sim(f32, u32);
impl Eq for Sim {}
impl PartialOrd for Sim {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Sim {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.partial_cmp(&o.0).unwrap_or(Ordering::Equal).then(self.1.cmp(&o.1))
    }
}

const M: usize = 16;
const M0: usize = 32;
const EF_CONSTRUCTION: usize = 100;

pub struct VecIndex {
    dim: usize,
    pub brute_threshold: usize,
    /// 图搜索的候选宽度下限：越大 recall 越高、越慢。实际取 `max(4k, ef_search)`
    pub ef_search: usize,
    vecs: Vec<Vec<f32>>,
    entries: Vec<Entry>,
    links: Vec<Vec<Vec<u32>>>,
    entry_point: Option<u32>,
    max_level: usize,
    rng: u64,
    live: usize,
    l0: HashMap<String, u32>,
    postings: HashMap<String, Vec<(u32, u16)>>,
    doc_len: Vec<u32>,
    total_len: u64,
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl VecIndex {
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            brute_threshold: 3000,
            ef_search: 200,
            vecs: vec![],
            entries: vec![],
            links: vec![],
            entry_point: None,
            max_level: 0,
            rng: 0x9E3779B97F4A7C15,
            live: 0,
            l0: HashMap::new(),
            postings: HashMap::new(),
            doc_len: vec![],
            total_len: 0,
        }
    }

    pub fn dim(&self) -> usize {
        self.dim
    }
    pub fn len(&self) -> usize {
        self.live
    }
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
    pub fn entry(&self, id: u32) -> &Entry {
        &self.entries[id as usize]
    }
    pub fn vector(&self, id: u32) -> &[f32] {
        &self.vecs[id as usize]
    }
    /// uri 的 L0 向量 id
    pub fn l0_of(&self, uri: &str) -> Option<u32> {
        self.l0.get(uri).copied()
    }

    fn next_rand(&mut self) -> f64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let v = self.rng.wrapping_mul(0x2545F4914F6CDD1D);
        ((v >> 11) as f64) / ((1u64 << 53) as f64)
    }

    pub fn add(&mut self, vec: Vec<f32>, uri: &str, level: u8, chunk: u32, text: &str) -> u32 {
        assert_eq!(vec.len(), self.dim, "向量维度不符");
        let id = self.vecs.len() as u32;
        let lvl = {
            let r = self.next_rand().max(1e-12);
            (-r.ln() * (1.0 / (M as f64).ln())).floor() as usize
        };
        self.vecs.push(vec);
        self.entries.push(Entry { uri: uri.to_string(), level, chunk, deleted: false });
        self.links.push(vec![Vec::new(); lvl + 1]);
        self.live += 1;
        if level == 0 {
            self.l0.insert(uri.to_string(), id);
        }
        // BM25
        let toks = tokenize(text);
        self.doc_len.push(toks.len() as u32);
        self.total_len += toks.len() as u64;
        let mut tf: HashMap<String, u16> = HashMap::new();
        for t in toks {
            *tf.entry(t).or_insert(0) += 1;
        }
        for (t, c) in tf {
            self.postings.entry(t).or_default().push((id, c));
        }
        self.link_new(id, lvl);
        id
    }

    fn link_new(&mut self, id: u32, lvl: usize) {
        let Some(mut ep) = self.entry_point else {
            self.entry_point = Some(id);
            self.max_level = lvl;
            return;
        };
        let q = self.vecs[id as usize].clone();
        let mut l = self.max_level;
        while l > lvl {
            ep = self.greedy(&q, ep, l);
            l -= 1;
        }
        let mut eps = vec![ep];
        for layer in (0..=lvl.min(self.max_level)).rev() {
            let found = self.search_layer(&q, &eps, EF_CONSTRUCTION, layer);
            let maxn = if layer == 0 { M0 } else { M };
            let chosen: Vec<u32> = found.iter().take(M).map(|s| s.1).collect();
            self.links[id as usize][layer] = chosen.clone();
            for &n in &chosen {
                let nl = &mut self.links[n as usize][layer];
                nl.push(id);
                if nl.len() > maxn {
                    let base = self.vecs[n as usize].clone();
                    let mut scored: Vec<(f32, u32)> = self.links[n as usize][layer].iter().map(|&x| (dot(&base, &self.vecs[x as usize]), x)).collect();
                    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
                    scored.truncate(maxn);
                    self.links[n as usize][layer] = scored.into_iter().map(|x| x.1).collect();
                }
            }
            eps = found.iter().map(|s| s.1).collect();
        }
        if lvl > self.max_level {
            self.max_level = lvl;
            self.entry_point = Some(id);
        }
    }

    fn greedy(&self, q: &[f32], mut cur: u32, layer: usize) -> u32 {
        let mut best = dot(q, &self.vecs[cur as usize]);
        loop {
            let mut changed = false;
            if let Some(ns) = self.links[cur as usize].get(layer) {
                for &n in ns {
                    let s = dot(q, &self.vecs[n as usize]);
                    if s > best {
                        best = s;
                        cur = n;
                        changed = true;
                    }
                }
            }
            if !changed {
                return cur;
            }
        }
    }

    /// 返回按相似度降序的 (sim, id)
    fn search_layer(&self, q: &[f32], eps: &[u32], ef: usize, layer: usize) -> Vec<Sim> {
        let mut visited: HashSet<u32> = eps.iter().copied().collect();
        let mut cand: BinaryHeap<Sim> = BinaryHeap::new();
        let mut res: BinaryHeap<std::cmp::Reverse<Sim>> = BinaryHeap::new();
        for &e in eps {
            let s = Sim(dot(q, &self.vecs[e as usize]), e);
            cand.push(s);
            res.push(std::cmp::Reverse(s));
        }
        while let Some(c) = cand.pop() {
            let worst = res.peek().map(|r| r.0.0).unwrap_or(f32::MIN);
            if c.0 < worst && res.len() >= ef {
                break;
            }
            let Some(ns) = self.links[c.1 as usize].get(layer) else { continue };
            for &n in ns {
                if !visited.insert(n) {
                    continue;
                }
                let s = Sim(dot(q, &self.vecs[n as usize]), n);
                let worst = res.peek().map(|r| r.0.0).unwrap_or(f32::MIN);
                if res.len() < ef || s.0 > worst {
                    cand.push(s);
                    res.push(std::cmp::Reverse(s));
                    if res.len() > ef {
                        res.pop();
                    }
                }
            }
        }
        let mut v: Vec<Sim> = res.into_iter().map(|r| r.0).collect();
        v.sort_by(|a, b| b.cmp(a));
        v
    }

    /// 精确/近似向量检索，不含 BM25。返回 (id, cos)，降序。
    pub fn ann(&self, q: &[f32], k: usize, filter: &dyn Fn(&Entry) -> bool) -> Vec<(u32, f32)> {
        let ok = |id: u32| {
            let e = &self.entries[id as usize];
            !e.deleted && filter(e)
        };
        let brute = |this: &Self| {
            let mut v: Vec<(u32, f32)> = (0..this.vecs.len() as u32).filter(|&i| ok(i)).map(|i| (i, dot(q, &this.vecs[i as usize]))).collect();
            v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
            v.truncate(k);
            v
        };
        if self.live <= self.brute_threshold || self.entry_point.is_none() {
            return brute(self);
        }
        let mut ep = self.entry_point.unwrap();
        for l in (1..=self.max_level).rev() {
            ep = self.greedy(q, ep, l);
        }
        let ef = (k * 4).max(self.ef_search);
        let found = self.search_layer(q, &[ep], ef, 0);
        let mut out: Vec<(u32, f32)> = found.into_iter().filter(|s| ok(s.1)).map(|s| (s.1, s.0)).collect();
        if out.len() < k.min(self.live) {
            // 过滤太窄，图里捞不够：回退精确扫描
            return brute(self);
        }
        out.truncate(k);
        out
    }

    fn bm25(&self, qtext: &str, filter: &dyn Fn(&Entry) -> bool) -> HashMap<u32, f32> {
        let mut scores: HashMap<u32, f32> = HashMap::new();
        if self.live == 0 {
            return scores;
        }
        let n = self.live as f32;
        let avg = (self.total_len as f32 / self.vecs.len().max(1) as f32).max(1.0);
        let mut seen = HashSet::new();
        for t in tokenize(qtext) {
            if !seen.insert(t.clone()) {
                continue;
            }
            let Some(post) = self.postings.get(&t) else { continue };
            let df = post.len() as f32;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            for &(id, tf) in post {
                let e = &self.entries[id as usize];
                if e.deleted || !filter(e) {
                    continue;
                }
                let tf = tf as f32;
                let dl = self.doc_len[id as usize] as f32;
                let s = idf * (tf * 2.2) / (tf + 1.2 * (0.25 + 0.75 * dl / avg));
                *scores.entry(id).or_insert(0.0) += s;
            }
        }
        scores
    }

    /// 混合检索。`w` = BM25 权重（0 则纯向量）。结果 (id, 综合分)，降序。
    pub fn search(&self, q: &[f32], qtext: &str, k: usize, w: f32, filter: &dyn Fn(&Entry) -> bool) -> Vec<(u32, f32)> {
        let ann = self.ann(q, k.max(1) * 3, filter);
        if w <= 0.0 {
            let mut v = ann;
            v.truncate(k);
            return v;
        }
        let bm = self.bm25(qtext, filter);
        let max_bm = bm.values().cloned().fold(0.0f32, f32::max);
        let mut cand: HashMap<u32, f32> = ann.into_iter().collect();
        let mut bm_sorted: Vec<(&u32, &f32)> = bm.iter().collect();
        bm_sorted.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap_or(Ordering::Equal));
        for (id, _) in bm_sorted.into_iter().take(k.max(1) * 3) {
            cand.entry(*id).or_insert_with(|| dot(q, &self.vecs[*id as usize]));
        }
        let mut out: Vec<(u32, f32)> = cand
            .into_iter()
            .map(|(id, cos)| {
                let b = if max_bm > 0.0 { bm.get(&id).copied().unwrap_or(0.0) / max_bm } else { 0.0 };
                (id, (1.0 - w) * cos + w * b)
            })
            .collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
        out.truncate(k);
        out
    }

    /// 打墓碑：满足条件的条目不再出现在结果里
    pub fn remove_where(&mut self, pred: &dyn Fn(&Entry) -> bool) -> usize {
        let mut n = 0;
        for i in 0..self.entries.len() {
            if !self.entries[i].deleted && pred(&self.entries[i]) {
                self.entries[i].deleted = true;
                self.live -= 1;
                n += 1;
                if self.entries[i].level == 0 {
                    let u = self.entries[i].uri.clone();
                    if self.l0.get(&u) == Some(&(i as u32)) {
                        self.l0.remove(&u);
                    }
                }
            }
        }
        n
    }

    pub fn remove_uri_tree(&mut self, uri: &str) -> usize {
        self.remove_where(&|e| crate::uri::is_under(&e.uri, uri))
    }

    /// 改名：把 `old` 前缀的条目改到 `new`
    pub fn retarget(&mut self, old: &str, new: &str) {
        for i in 0..self.entries.len() {
            if self.entries[i].deleted || !crate::uri::is_under(&self.entries[i].uri, old) {
                continue;
            }
            let nu = format!("{new}{}", &self.entries[i].uri[old.len()..]);
            if self.entries[i].level == 0 {
                self.l0.remove(&self.entries[i].uri);
                self.l0.insert(nu.clone(), i as u32);
            }
            self.entries[i].uri = nu;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rand_vec(state: &mut u64, dim: usize) -> Vec<f32> {
        let mut v: Vec<f32> = (0..dim)
            .map(|_| {
                *state ^= *state << 13;
                *state ^= *state >> 7;
                *state ^= *state << 17;
                ((*state >> 11) as f64 / (1u64 << 53) as f64) as f32 - 0.5
            })
            .collect();
        crate::embed::l2_normalize(&mut v);
        v
    }

    #[test]
    fn hnsw_recall_vs_brute_force() {
        let mut idx = VecIndex::new(32);
        idx.brute_threshold = 100; // 强制走 HNSW
        let mut st = 88172645463325252u64;
        for i in 0..2000 {
            let v = rand_vec(&mut st, 32);
            idx.add(v, &format!("hippo://r/{i}"), 2, 0, "x");
        }
        let all = |_: &Entry| true;
        let mut hit = 0;
        let mut total = 0;
        for _ in 0..40 {
            let q = rand_vec(&mut st, 32);
            let got: HashSet<u32> = idx.ann(&q, 10, &all).into_iter().map(|x| x.0).collect();
            let mut bf: Vec<(u32, f32)> = (0..2000u32).map(|i| (i, dot(&q, idx.vector(i)))).collect();
            bf.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            for (i, _) in bf.iter().take(10) {
                total += 1;
                if got.contains(i) {
                    hit += 1;
                }
            }
        }
        let recall = hit as f32 / total as f32;
        assert!(recall >= 0.9, "recall@10 = {recall}");
    }

    #[test]
    fn filter_delete_and_retarget() {
        let mut idx = VecIndex::new(8);
        let mut st = 12345u64;
        for i in 0..20 {
            let v = rand_vec(&mut st, 8);
            idx.add(v, &format!("hippo://a/{i}"), 0, 0, &format!("doc {i}"));
        }
        let q = idx.vector(3).to_vec();
        let only_a3 = |e: &Entry| e.uri == "hippo://a/3";
        assert_eq!(idx.ann(&q, 5, &only_a3).len(), 1);
        assert_eq!(idx.remove_uri_tree("hippo://a/3"), 1);
        assert!(idx.ann(&q, 5, &only_a3).is_empty());
        idx.retarget("hippo://a", "hippo://b");
        assert!(idx.l0_of("hippo://b/4").is_some());
        assert!(idx.l0_of("hippo://a/4").is_none());
    }

    #[test]
    fn bm25_boosts_exact_terms() {
        let mut idx = VecIndex::new(4);
        idx.add(vec![1.0, 0.0, 0.0, 0.0], "hippo://a", 2, 0, "alpha beta");
        idx.add(vec![0.9, 0.1, 0.0, 0.0], "hippo://b", 2, 0, "gamma unique_token");
        let q = vec![1.0, 0.0, 0.0, 0.0];
        let r = idx.search(&q, "unique_token", 2, 0.9, &|_| true);
        assert_eq!(idx.entry(r[0].0).uri, "hippo://b");
    }

    fn small_index() -> VecIndex {
        let mut idx = VecIndex::new(4);
        idx.add(vec![1.0, 0.0, 0.0, 0.0], "hippo://a", 2, 0, "alpha beta");
        idx.add(vec![0.0, 1.0, 0.0, 0.0], "hippo://b", 2, 0, "gamma delta");
        idx.add(vec![0.0, 0.0, 1.0, 0.0], "hippo://c", 2, 0, "epsilon zeta");
        idx
    }

    // 为什么补这些：索引是检索的底座，空库、k 过大、墓碑、窄过滤回退这些边界错了，
    // 界面上表现为搜索崩溃、已删除的文件还能搜到、或带过滤的检索漏结果。

    #[test]
    fn empty_index_and_oversized_k_are_safe() {
        let idx = VecIndex::new(4);
        assert!(idx.is_empty());
        assert!(idx.search(&[1.0, 0.0, 0.0, 0.0], "anything", 10, 0.5, &|_| true).is_empty());
        let idx = small_index();
        assert_eq!(idx.len(), 3);
        let r = idx.search(&[1.0, 0.0, 0.0, 0.0], "alpha", 100, 0.5, &|_| true);
        assert_eq!(r.len(), 3, "k 大于条目数时返回全部存活条目，不重复");
    }

    #[test]
    fn zero_bm25_weight_is_pure_vector_order() {
        let idx = small_index();
        // 向量指向 a，但文本词只出现在 c：w=0 时必须只看向量
        let r = idx.search(&[1.0, 0.0, 0.0, 0.0], "epsilon", 3, 0.0, &|_| true);
        assert_eq!(idx.entry(r[0].0).uri, "hippo://a");
        // w=1 时只看词：c 排第一
        let r = idx.search(&[1.0, 0.0, 0.0, 0.0], "epsilon", 3, 1.0, &|_| true);
        assert_eq!(idx.entry(r[0].0).uri, "hippo://c");
    }

    #[test]
    fn tombstoned_entries_never_surface_in_vector_or_text_search() {
        let mut idx = small_index();
        assert_eq!(idx.remove_uri_tree("hippo://a"), 1);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.remove_uri_tree("hippo://a"), 0, "重复删除不应再计数");
        let by_vec = idx.search(&[1.0, 0.0, 0.0, 0.0], "", 10, 0.0, &|_| true);
        assert!(by_vec.iter().all(|(id, _)| idx.entry(*id).uri != "hippo://a"));
        let by_text = idx.search(&[0.0, 0.0, 0.0, 1.0], "alpha beta", 10, 1.0, &|_| true);
        assert!(by_text.iter().all(|(id, _)| idx.entry(*id).uri != "hippo://a"), "BM25 也不能返回墓碑");
    }

    #[test]
    fn removing_l0_clears_its_lookup_and_readding_gets_a_fresh_id() {
        let mut idx = VecIndex::new(4);
        let old = idx.add(vec![1.0, 0.0, 0.0, 0.0], "hippo://a", 0, 0, "v1");
        assert_eq!(idx.l0_of("hippo://a"), Some(old));
        idx.remove_uri_tree("hippo://a");
        assert_eq!(idx.l0_of("hippo://a"), None);
        let new = idx.add(vec![0.0, 1.0, 0.0, 0.0], "hippo://a", 0, 0, "v2");
        assert_ne!(old, new);
        assert_eq!(idx.l0_of("hippo://a"), Some(new), "重写文件后 L0 指向新向量");
    }

    #[test]
    fn retarget_only_moves_the_named_subtree() {
        let mut idx = VecIndex::new(4);
        idx.add(vec![1.0, 0.0, 0.0, 0.0], "hippo://a/x", 0, 0, "x");
        idx.add(vec![0.0, 1.0, 0.0, 0.0], "hippo://a2/y", 0, 0, "y");
        idx.retarget("hippo://a", "hippo://b");
        assert!(idx.l0_of("hippo://b/x").is_some());
        assert!(idx.l0_of("hippo://a2/y").is_some(), "前缀相同但不是子路径的兄弟目录不能被误改");
        assert!(idx.l0_of("hippo://b2/y").is_none());
    }

    #[test]
    fn repeated_query_terms_do_not_inflate_bm25() {
        let idx = small_index();
        let one = idx.search(&[0.0, 0.0, 0.0, 1.0], "alpha", 3, 1.0, &|_| true);
        let many = idx.search(&[0.0, 0.0, 0.0, 1.0], "alpha alpha alpha", 3, 1.0, &|_| true);
        assert_eq!(one[0].0, many[0].0);
        assert!((one[0].1 - many[0].1).abs() < 1e-6, "重复词只算一次：{} vs {}", one[0].1, many[0].1);
    }

    #[test]
    fn narrow_filter_on_hnsw_path_falls_back_to_exact_scan() {
        let mut idx = VecIndex::new(16);
        idx.brute_threshold = 50; // 条目远多于阈值，走 HNSW
        let mut st = 7u64;
        for i in 0..1500 {
            let v = rand_vec(&mut st, 16);
            idx.add(v, &format!("hippo://r/{i}"), 2, 0, "x");
        }
        let q = rand_vec(&mut st, 16);
        // 只有 3 条满足过滤：图搜索捞不够，必须回退到精确扫描并全部找回
        let narrow = |e: &Entry| matches!(e.uri.as_str(), "hippo://r/10" | "hippo://r/777" | "hippo://r/1499");
        let r = idx.ann(&q, 10, &narrow);
        assert_eq!(r.len(), 3, "窄过滤下不能漏结果：{r:?}");
    }

    #[test]
    #[should_panic(expected = "向量维度不符")]
    fn adding_a_wrong_dimension_vector_panics_loudly() {
        let mut idx = VecIndex::new(4);
        idx.add(vec![1.0, 0.0], "hippo://a", 2, 0, "x");
    }

    /// 性能测量，不在常规测试里跑：
    /// `cargo test --release -p hippo_core --lib index::tests::perf_report -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn perf_report() {
        use std::time::Instant;
        let dim = 512;
        let mut idx = VecIndex::new(dim);
        let mut st = 0x1234_5678_9abc_def0u64;
        for n in [2_000usize, 10_000, 30_000] {
            let t = Instant::now();
            while idx.vecs.len() < n {
                let v = rand_vec(&mut st, dim);
                let i = idx.vecs.len();
                idx.add(v, &format!("hippo://r/{i}"), 2, 0, &format!("文档 {i} token{}", i % 97));
            }
            let build = t.elapsed();
            let queries: Vec<Vec<f32>> = (0..50).map(|_| rand_vec(&mut st, dim)).collect();
            let all = |_: &Entry| true;
            let t = Instant::now();
            for q in &queries {
                std::hint::black_box(idx.ann(q, 10, &all));
            }
            let ann = t.elapsed() / queries.len() as u32;
            let t = Instant::now();
            for q in &queries {
                std::hint::black_box(idx.search(q, "token7 文档", 10, 0.25, &all));
            }
            let hybrid = t.elapsed() / queries.len() as u32;
            let mut hit = 0;
            for q in &queries {
                let got: HashSet<u32> = idx.ann(q, 10, &all).into_iter().map(|x| x.0).collect();
                let mut bf: Vec<(u32, f32)> = (0..n as u32).map(|i| (i, dot(q, idx.vector(i)))).collect();
                bf.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                hit += bf.iter().take(10).filter(|(i, _)| got.contains(i)).count();
            }
            eprintln!("PERF n={n} dim={dim}: 累计建索引 {build:?}；ann 单次 {ann:?}；混合检索单次 {hybrid:?}；recall@10 = {:.3}", hit as f32 / (queries.len() * 10) as f32);
            // 对比：暴力扫描耗时，以及不同 ef 下的 recall / 耗时
            let truth: Vec<HashSet<u32>> = queries
                .iter()
                .map(|q| {
                    let mut bf: Vec<(u32, f32)> = (0..n as u32).map(|i| (i, dot(q, idx.vector(i)))).collect();
                    bf.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                    bf.iter().take(10).map(|x| x.0).collect()
                })
                .collect();
            let saved = (idx.brute_threshold, idx.ef_search);
            idx.brute_threshold = usize::MAX;
            let t = Instant::now();
            for q in &queries {
                std::hint::black_box(idx.ann(q, 10, &all));
            }
            eprintln!("PERF n={n}: 暴力扫描单次 {:?}", t.elapsed() / queries.len() as u32);
            idx.brute_threshold = saved.0;
            for ef in [100usize, 200, 400, 800] {
                idx.ef_search = ef;
                let t = Instant::now();
                let mut hit = 0;
                for (q, tr) in queries.iter().zip(&truth) {
                    hit += idx.ann(q, 10, &all).iter().filter(|(i, _)| tr.contains(i)).count();
                }
                eprintln!("PERF n={n}: ef={ef} ann 单次 {:?}，recall@10 = {:.3}", t.elapsed() / queries.len() as u32, hit as f32 / (queries.len() * 10) as f32);
            }
            idx.ef_search = saved.1;
        }
    }

    /// 更接近真实 embedding 的测量：数据围绕若干簇中心分布，查询是数据点加一点扰动（真实查询总是靠近某些文档）。
    /// `cargo test --release -p hippo_core --lib index::tests::perf_report_clustered -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn perf_report_clustered() {
        use std::time::Instant;
        let (dim, n, clusters) = (512usize, 10_000usize, 60usize);
        let mut st = 0xfeed_beef_1234_5678u64;
        let centers: Vec<Vec<f32>> = (0..clusters).map(|_| rand_vec(&mut st, dim)).collect();
        let mix = |a: &[f32], noise: &[f32], w: f32| -> Vec<f32> {
            let mut v: Vec<f32> = a.iter().zip(noise).map(|(x, y)| x + w * y).collect();
            crate::embed::l2_normalize(&mut v);
            v
        };
        let mut idx = VecIndex::new(dim);
        let mut points: Vec<Vec<f32>> = Vec::new();
        for i in 0..n {
            let noise = rand_vec(&mut st, dim);
            let v = mix(&centers[i % clusters], &noise, 1.2);
            points.push(v.clone());
            idx.add(v, &format!("hippo://r/{i}"), 2, 0, "x");
        }
        let queries: Vec<Vec<f32>> = (0..50)
            .map(|k| {
                let noise = rand_vec(&mut st, dim);
                mix(&points[(k * 197) % n], &noise, 0.4)
            })
            .collect();
        let all = |_: &Entry| true;
        let truth: Vec<HashSet<u32>> = queries
            .iter()
            .map(|q| {
                let mut bf: Vec<(u32, f32)> = (0..n as u32).map(|i| (i, dot(q, idx.vector(i)))).collect();
                bf.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                bf.iter().take(10).map(|x| x.0).collect()
            })
            .collect();
        idx.brute_threshold = usize::MAX;
        let t = Instant::now();
        for q in &queries {
            std::hint::black_box(idx.ann(q, 10, &all));
        }
        eprintln!("PERFC n={n} 聚类数据：暴力扫描单次 {:?}", t.elapsed() / queries.len() as u32);
        idx.brute_threshold = 100;
        for ef in [50usize, 100, 200, 400] {
            idx.ef_search = ef;
            let t = Instant::now();
            let mut hit = 0;
            for (q, tr) in queries.iter().zip(&truth) {
                hit += idx.ann(q, 10, &all).iter().filter(|(i, _)| tr.contains(i)).count();
            }
            eprintln!("PERFC n={n}: ef={ef} ann 单次 {:?}，recall@10 = {:.3}", t.elapsed() / queries.len() as u32, hit as f32 / (queries.len() * 10) as f32);
        }
    }
}
