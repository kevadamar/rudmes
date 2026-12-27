//! ERD Graph model & layered Sugiyama auto-layout engine (`P6-07`).

use rudmes_core::{DataSourceId, ObjectKind, Result};
use rudmes_storage::CatalogStore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// One column displayed inside an ERD table card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErdColumn {
    pub name: String,
    pub data_type: String,
    pub is_pk: bool,
    pub is_fk: bool,
    pub nullable: bool,
}

/// One table node with laid-out canvas geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErdNode {
    pub id: String,
    pub schema: String,
    pub name: String,
    pub columns: Vec<ErdColumn>,
    pub layer: usize,
    pub cluster: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub collapsed: bool,
}

/// Directed foreign-key relationship (physical or virtual) with orthogonal waypoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErdEdge {
    pub from_id: String,
    pub from_col: String,
    pub to_id: String,
    pub to_col: String,
    pub is_virtual: bool,
    pub waypoints: Vec<(f32, f32)>,
}

/// Complete ERD diagram graph.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ErdGraph {
    pub nodes: Vec<ErdNode>,
    pub edges: Vec<ErdEdge>,
}

impl ErdGraph {
    /// Builds an ERD graph directly from disk-backed `CatalogStore` (physical + virtual FKs).
    pub fn from_catalog(
        catalog: &CatalogStore,
        ds_id: DataSourceId,
        schema_filter: Option<&str>,
    ) -> Result<Self> {
        let objs = catalog.list_objects(ds_id, schema_filter, None, 500)?;
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let mut known_ids = HashSet::new();

        for obj in objs {
            if !matches!(obj.kind, ObjectKind::Table | ObjectKind::View) {
                continue;
            }
            let Some(det) = catalog.get_table_detail(obj.id)? else {
                continue;
            };
            let id = node_key(&det.object.schema_name, &det.object.name);
            let fk_cols: HashSet<String> = det
                .foreign_keys
                .iter()
                .flat_map(|f| f.from_columns.iter().map(|c| c.to_ascii_lowercase()))
                .collect();
            let columns: Vec<ErdColumn> = det
                .columns
                .iter()
                .map(|c| ErdColumn {
                    name: c.name.clone(),
                    data_type: c.data_type.clone(),
                    is_pk: c.primary_key,
                    is_fk: fk_cols.contains(&c.name.to_ascii_lowercase()),
                    nullable: c.nullable,
                })
                .collect();
            let height = 34.0 + (columns.len().min(20) as f32) * 20.0;
            known_ids.insert(id.clone());
            nodes.push(ErdNode {
                id: id.clone(),
                schema: det.object.schema_name.clone(),
                name: det.object.name.clone(),
                columns,
                layer: 0,
                cluster: 0,
                x: 0.0,
                y: 0.0,
                width: 220.0,
                height,
                collapsed: false,
            });
            for fk in det.foreign_keys {
                if let (Some(fc), Some(tc)) = (fk.from_columns.first(), fk.to_columns.first()) {
                    edges.push(ErdEdge {
                        from_id: id.clone(),
                        from_col: fc.clone(),
                        to_id: node_key(&fk.to_schema, &fk.to_table),
                        to_col: tc.clone(),
                        is_virtual: fk.is_virtual,
                        waypoints: Vec::new(),
                    });
                }
            }
        }

        for vr in catalog.list_virtual_relations(ds_id).unwrap_or_default() {
            let from_id = node_key(&vr.from_schema, &vr.from_table);
            let to_id = node_key(&vr.to_schema, &vr.to_table);
            if known_ids.contains(&from_id) && known_ids.contains(&to_id) {
                edges.push(ErdEdge {
                    from_id,
                    from_col: vr.from_column,
                    to_id,
                    to_col: vr.to_column,
                    is_virtual: true,
                    waypoints: Vec::new(),
                });
            }
        }

        edges.retain(|e| known_ids.contains(&e.from_id) && known_ids.contains(&e.to_id));
        let mut graph = Self { nodes, edges };
        layout_sugiyama(&mut graph);
        Ok(graph)
    }

    #[must_use]
    pub fn node_index(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }
}

/// Computes a layered Sugiyama-style layout with cycle-safe longest-path ranking,
/// barycenter ordering, and orthogonal edge routing waypoints.
pub fn layout_sugiyama(graph: &mut ErdGraph) {
    if graph.nodes.is_empty() {
        return;
    }
    let idx_map: HashMap<String, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.clone(), i))
        .collect();

    // Step 1: Cycle-safe iterative layer assignment (parents left → children right).
    let mut layers = vec![0usize; graph.nodes.len()];
    let max_iter = graph.nodes.len().min(32);
    for _ in 0..max_iter {
        let mut changed = false;
        for edge in &graph.edges {
            if let (Some(&child), Some(&parent)) =
                (idx_map.get(&edge.from_id), idx_map.get(&edge.to_id))
                && child != parent
            {
                let wanted = (layers[parent] + 1).min(max_iter);
                if wanted > layers[child] {
                    layers[child] = wanted;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let max_layer = layers.iter().copied().max().unwrap_or(0);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for (i, &l) in layers.iter().enumerate() {
        graph.nodes[i].layer = l;
        buckets[l].push(i);
    }

    // Step 2: Barycenter ordering inside each layer to reduce edge crossings.
    let mut pos_in_layer: HashMap<usize, f32> = HashMap::new();
    for (l, bucket) in buckets.iter_mut().enumerate() {
        if l > 0 {
            let mut scores: Vec<(usize, f32)> = bucket
                .iter()
                .map(|&ni| {
                    let nid = &graph.nodes[ni].id;
                    let refs: Vec<f32> = graph
                        .edges
                        .iter()
                        .filter(|e| &e.from_id == nid)
                        .filter_map(|e| idx_map.get(&e.to_id).and_then(|pi| pos_in_layer.get(pi)))
                        .copied()
                        .collect();
                    let avg = if refs.is_empty() {
                        ni as f32
                    } else {
                        refs.iter().sum::<f32>() / refs.len() as f32
                    };
                    (ni, avg)
                })
                .collect();
            scores.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            *bucket = scores.into_iter().map(|(ni, _)| ni).collect();
        }
        for (ord, &ni) in bucket.iter().enumerate() {
            pos_in_layer.insert(ni, ord as f32);
        }
    }

    // Step 3: Concrete `(x, y)` coordinates with generous gutters.
    let col_gap = 110.0_f32;
    let row_gap = 40.0_f32;
    let mut x = 32.0_f32;
    for bucket in &buckets {
        let mut y = 32.0_f32;
        let mut max_w = 220.0_f32;
        for &ni in bucket {
            let node = &mut graph.nodes[ni];
            node.x = x;
            node.y = y;
            max_w = max_w.max(node.width);
            y += node.height + row_gap;
        }
        x += max_w + col_gap;
    }

    // Step 4: Orthogonal edge routing waypoints.
    let coords: HashMap<String, (f32, f32, f32, f32)> = graph
        .nodes
        .iter()
        .map(|n| (n.id.clone(), (n.x, n.y, n.width, n.height)))
        .collect();
    for edge in &mut graph.edges {
        if let (Some(&(fx, fy, _fw, fh)), Some(&(tx, ty, tw, th))) =
            (coords.get(&edge.from_id), coords.get(&edge.to_id))
        {
            let start = (fx, fy + fh * 0.5);
            let end = (tx + tw, ty + th * 0.5);
            let mid_x = (start.0 + end.0) * 0.5;
            edge.waypoints = vec![start, (mid_x, start.1), (mid_x, end.1), end];
        }
    }
}

fn node_key(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        name.to_ascii_lowercase()
    } else {
        format!(
            "{}.{}",
            schema.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        )
    }
}
