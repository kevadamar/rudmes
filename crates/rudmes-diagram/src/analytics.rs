//! ERD Graph Analytics (`P6-08`): neighborhood focus, shortest join path,
//! cycle detection, degree centrality, and connected-component auto-clustering.

use crate::graph::ErdGraph;
use std::collections::{HashMap, HashSet, VecDeque};

/// Returns node IDs within `hops` steps of `center_id` (`FocusOnNodeNeighbourhood`).
#[must_use]
pub fn focus_neighbourhood(graph: &ErdGraph, center_id: &str, hops: usize) -> HashSet<String> {
    let adj = undirected_adj(graph);
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(center_id.to_string());
    queue.push_back((center_id.to_string(), 0));
    while let Some((cur, d)) = queue.pop_front() {
        if d >= hops {
            continue;
        }
        if let Some(nbrs) = adj.get(&cur) {
            for n in nbrs {
                if visited.insert(n.clone()) {
                    queue.push_back((n.clone(), d + 1));
                }
            }
        }
    }
    visited
}

/// Finds the shortest FK join path between two tables (`FocusOnPathsBetweenTwoNodes`).
#[must_use]
pub fn shortest_join_path(graph: &ErdGraph, start: &str, target: &str) -> Option<Vec<String>> {
    if start == target {
        return Some(vec![start.to_string()]);
    }
    let adj = undirected_adj(graph);
    let mut visited = HashSet::new();
    let mut parent: HashMap<String, String> = HashMap::new();
    let mut q = VecDeque::new();
    visited.insert(start.to_string());
    q.push_back(start.to_string());

    while let Some(cur) = q.pop_front() {
        if cur == target {
            let mut path = vec![cur.clone()];
            let mut p = cur;
            while let Some(prev) = parent.get(&p) {
                path.push(prev.clone());
                p = prev.clone();
            }
            path.reverse();
            return Some(path);
        }
        if let Some(nbrs) = adj.get(&cur) {
            for n in nbrs {
                if visited.insert(n.clone()) {
                    parent.insert(n.clone(), cur.clone());
                    q.push_back(n.clone());
                }
            }
        }
    }
    None
}

/// Detects nodes participating in directed FK cycles (`FocusOnCycles`).
#[must_use]
pub fn find_cycle_nodes(graph: &ErdGraph) -> HashSet<String> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &graph.edges {
        adj.entry(e.from_id.as_str())
            .or_default()
            .push(e.to_id.as_str());
    }
    let mut state: HashMap<&str, u8> = HashMap::new(); // 0=unvisited, 1=visiting, 2=done
    let mut cycle_nodes = HashSet::new();
    let mut stack = Vec::new();
    for n in &graph.nodes {
        if state.get(n.id.as_str()).copied().unwrap_or(0) == 0 {
            dfs_cycles(
                n.id.as_str(),
                &adj,
                &mut state,
                &mut stack,
                &mut cycle_nodes,
            );
        }
    }
    cycle_nodes
}

fn dfs_cycles<'a>(
    cur: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    state: &mut HashMap<&'a str, u8>,
    stack: &mut Vec<&'a str>,
    cycles: &mut HashSet<String>,
) {
    state.insert(cur, 1);
    stack.push(cur);
    if let Some(nbrs) = adj.get(cur) {
        for &n in nbrs {
            match state.get(n).copied().unwrap_or(0) {
                0 => dfs_cycles(n, adj, state, stack, cycles),
                1 => {
                    if let Some(pos) = stack.iter().position(|&s| s == n) {
                        for &item in &stack[pos..] {
                            cycles.insert(item.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    stack.pop();
    state.insert(cur, 2);
}

/// Computes degree centrality (in + out edges) sorted descending (`MeasureCentrality`).
#[must_use]
pub fn measure_centrality(graph: &ErdGraph) -> Vec<(String, usize)> {
    let mut deg: HashMap<String, usize> = graph.nodes.iter().map(|n| (n.id.clone(), 0)).collect();
    for e in &graph.edges {
        *deg.entry(e.from_id.clone()).or_default() += 1;
        *deg.entry(e.to_id.clone()).or_default() += 1;
    }
    let mut items: Vec<_> = deg.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items
}

/// Assigns connected-component cluster IDs to every node (`AutoClustering`).
pub fn auto_cluster(graph: &mut ErdGraph) -> usize {
    let adj = undirected_adj(graph);
    let mut assigned: HashMap<String, usize> = HashMap::new();
    let mut next_cluster = 0usize;
    for i in 0..graph.nodes.len() {
        let id = graph.nodes[i].id.clone();
        if assigned.contains_key(&id) {
            continue;
        }
        let mut q = VecDeque::new();
        q.push_back(id.clone());
        assigned.insert(id, next_cluster);
        while let Some(cur) = q.pop_front() {
            if let Some(nbrs) = adj.get(&cur) {
                for n in nbrs {
                    if !assigned.contains_key(n) {
                        assigned.insert(n.clone(), next_cluster);
                        q.push_back(n.clone());
                    }
                }
            }
        }
        next_cluster += 1;
    }
    for n in &mut graph.nodes {
        n.cluster = assigned.get(&n.id).copied().unwrap_or(0);
    }
    next_cluster
}

fn undirected_adj(graph: &ErdGraph) -> HashMap<String, Vec<String>> {
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for e in &graph.edges {
        adj.entry(e.from_id.clone())
            .or_default()
            .push(e.to_id.clone());
        adj.entry(e.to_id.clone())
            .or_default()
            .push(e.from_id.clone());
    }
    adj
}
