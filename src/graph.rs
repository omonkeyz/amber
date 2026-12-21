//! The whole link graph for the graph view: notes as nodes, resolved [[links]] as edges.
//! Links resolve in memory with Obsidian's rule (same folder first, then the shortest path),
//! so the full graph of a 250k-note vault comes out in well under a second.
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

use crate::config::is_read_only;
use crate::query::R;

struct N {
    rel: String,
    folder: String,
}

/// The graph view's data: notes as columns, links as flat pairs of note positions.
pub struct Graph {
    pub rels: Vec<String>,
    pub group: Vec<u32>,
    pub degree: Vec<u32>,
    pub edges: Vec<u32>,
    pub groups: Vec<String>,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub resolved_links: usize,
    pub unresolved_links: usize,
}

impl Graph {
    /// One compact block for the window, far cheaper to send and read than JSON. Little-endian:
    /// header length, JSON header (padded to 4 bytes), group u32s, degree u32s, link u32 pairs,
    /// then the note paths as UTF-8 text joined by line breaks.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut head = json!({"nodes": self.rels.len(), "links": self.edges.len() / 2, "groups": self.groups,
                              "total_nodes": self.total_nodes, "total_edges": self.total_edges}).to_string();
        while !head.len().is_multiple_of(4) {
            head.push(' ');
        }
        let names = self.rels.join("\n");
        let mut b = Vec::with_capacity(4 + head.len() + 4 * (self.rels.len() * 2 + self.edges.len()) + names.len());
        b.extend((head.len() as u32).to_le_bytes());
        b.extend(head.as_bytes());
        for v in self.group.iter().chain(&self.degree).chain(&self.edges) {
            b.extend(v.to_le_bytes());
        }
        b.extend(names.as_bytes());
        b
    }
}

/// The same data as JSON (tests and examples).
pub fn graph(con: &Connection, max_nodes: usize) -> R<Value> {
    let g = build(con, max_nodes)?;
    let nodes: Vec<Value> = (0..g.rels.len())
        .map(|i| {
            let title = g.rels[i].rsplit('/').next().unwrap_or("");
            json!([g.rels[i], title.strip_suffix(".md").unwrap_or(title), g.group[i], g.degree[i]])
        })
        .collect();
    Ok(json!({"nodes": nodes, "edges": g.edges, "groups": g.groups,
              "total_nodes": g.total_nodes, "total_edges": g.total_edges,
              "resolved_links": g.resolved_links, "unresolved_links": g.unresolved_links}))
}

pub fn build(con: &Connection, max_nodes: usize) -> R<Graph> {
    let e = |x: rusqlite::Error| x.to_string();
    let mut nodes: Vec<N> = vec![];
    let mut id_to_idx: HashMap<i64, usize> = HashMap::new();
    let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_suffix: HashMap<String, Vec<usize>> = HashMap::new();
    {
        let mut st = con.prepare("SELECT id, rel, rel_lower, stem_lower, folder FROM notes").map_err(e)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))
            .map_err(e)?;
        for (id, rel, rel_lower, stem, folder) in rows.flatten() {
            let i = nodes.len();
            id_to_idx.insert(id, i);
            by_stem.entry(stem).or_default().push(i);
            let parts: Vec<&str> = rel_lower.split('/').collect();
            for k in 0..parts.len().saturating_sub(1) {
                by_suffix.entry(parts[k..].join("/")).or_default().push(i);
            }
            nodes.push(N { rel, folder });
        }
    }
    let mut by_alias: HashMap<String, Vec<usize>> = HashMap::new();
    {
        let mut st = con.prepare("SELECT note_id, alias_lower FROM aliases").map_err(e)?;
        for (id, a) in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(e)?.flatten() {
            if let Some(&i) = id_to_idx.get(&id) {
                by_alias.entry(a).or_default().push(i);
            }
        }
    }

    // Resolve every link once per (target, source folder).
    let pick = |cands: &[usize], src_folder: &str| -> usize {
        if let Some(&i) = cands.iter().find(|&&i| nodes[i].folder == src_folder) {
            return i;
        }
        *cands
            .iter()
            .min_by_key(|&&i| (is_read_only(&nodes[i].rel), nodes[i].rel.matches('/').count(), nodes[i].rel.len()))
            .unwrap()
    };
    let mut cache: HashMap<(String, String), Option<usize>> = HashMap::new();
    let mut edges: HashSet<(u32, u32)> = HashSet::new();
    let mut unresolved: usize = 0;
    let mut resolved_rows: usize = 0;
    {
        let mut st = con.prepare("SELECT src_id, target_lower FROM links").map_err(e)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(e)?;
        for (src_id, target) in rows.flatten() {
            let Some(&s) = id_to_idx.get(&src_id) else { continue };
            let t = target.strip_suffix(".md").unwrap_or(&target).to_string();
            let key = (t, nodes[s].folder.clone());
            let dst = *cache.entry(key.clone()).or_insert_with(|| {
                let t = &key.0;
                let cands = if t.contains('/') { by_suffix.get(t) } else { by_stem.get(t) }
                    .or_else(|| by_alias.get(t.rsplit('/').next().unwrap_or(t)));
                cands.filter(|c| !c.is_empty()).map(|c| pick(c, &key.1))
            });
            match dst {
                Some(d) => {
                    resolved_rows += 1;
                    if d != s {
                        edges.insert((s as u32, d as u32));
                    }
                }
                None => unresolved += 1,
            }
        }
    }

    // Degree (both directions) decides which notes to keep when the vault is too big to draw.
    let mut degree = vec![0u32; nodes.len()];
    for &(a, b) in &edges {
        degree[a as usize] += 1;
        degree[b as usize] += 1;
    }
    let total_nodes = nodes.len();
    let total_edges = edges.len();
    let mut keep: Vec<usize> = (0..nodes.len()).collect();
    if keep.len() > max_nodes {
        keep.sort_by(|&a, &b| degree[b].cmp(&degree[a]).then(nodes[a].rel.cmp(&nodes[b].rel)));
        keep.truncate(max_nodes);
    }
    let mut new_idx = vec![u32::MAX; nodes.len()];
    for (k, &i) in keep.iter().enumerate() {
        new_idx[i] = k as u32;
    }

    // Colour groups: top-level folders.
    let mut groups: Vec<String> = vec![];
    let mut group_of: HashMap<String, usize> = HashMap::new();
    let mut group: Vec<u32> = Vec::with_capacity(keep.len());
    for &i in &keep {
        let rel = &nodes[i].rel;
        let top = if rel.contains('/') { rel.split('/').next().unwrap().to_string() } else { String::new() };
        let g = *group_of.entry(top.clone()).or_insert_with(|| {
            groups.push(top.clone());
            groups.len() - 1
        });
        group.push(g as u32);
    }
    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(edges.len());
    for &(a, b) in &edges {
        let (x, y) = (new_idx[a as usize], new_idx[b as usize]);
        if x != u32::MAX && y != u32::MAX {
            pairs.push((x, y));
        }
    }
    // Same links in the same order every time, so an unchanged vault gives identical data.
    pairs.sort_unstable();
    Ok(Graph {
        degree: keep.iter().map(|&i| degree[i]).collect(),
        rels: keep.iter().map(|&i| std::mem::take(&mut nodes[i].rel)).collect(),
        edges: pairs.into_iter().flat_map(|(a, b)| [a, b]).collect(),
        group,
        groups,
        total_nodes,
        total_edges,
        resolved_links: resolved_rows,
        unresolved_links: unresolved,
    })
}
