//! ERD Graph engine, Sugiyama auto-layout, graph analytics, and exporters
//! (`Mermaid`, `DOT`, `PlantUML`, `GraphML`, `SVG`) — `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

pub mod analytics;
pub mod chart;
pub mod exporters;
pub mod geo_svg;
pub mod graph;

pub use analytics::{
    auto_cluster, find_cycle_nodes, focus_neighbourhood, measure_centrality, shortest_join_path,
};
pub use chart::{ChartKind, compute_bar_series, render_chart_svg};
pub use exporters::{
    export_graphml, export_graphviz_dot, export_mermaid, export_plantuml, export_svg,
};
pub use geo_svg::{GeoSummary, parse_wkt_to_svg};
pub use graph::{ErdColumn, ErdEdge, ErdGraph, ErdNode, layout_sugiyama};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_analyzes_and_exports_erd_in_all_5_formats() {
        let mut graph = ErdGraph {
            nodes: vec![
                ErdNode {
                    id: "public.users".into(),
                    schema: "public".into(),
                    name: "users".into(),
                    columns: vec![ErdColumn {
                        name: "id".into(),
                        data_type: "bigint".into(),
                        is_pk: true,
                        is_fk: false,
                        nullable: false,
                    }],
                    layer: 0,
                    cluster: 0,
                    x: 0.0,
                    y: 0.0,
                    width: 220.0,
                    height: 60.0,
                    collapsed: false,
                },
                ErdNode {
                    id: "public.orders".into(),
                    schema: "public".into(),
                    name: "orders".into(),
                    columns: vec![ErdColumn {
                        name: "user_id".into(),
                        data_type: "bigint".into(),
                        is_pk: false,
                        is_fk: true,
                        nullable: false,
                    }],
                    layer: 0,
                    cluster: 0,
                    x: 0.0,
                    y: 0.0,
                    width: 220.0,
                    height: 60.0,
                    collapsed: false,
                },
            ],
            edges: vec![ErdEdge {
                from_id: "public.orders".into(),
                from_col: "user_id".into(),
                to_id: "public.users".into(),
                to_col: "id".into(),
                is_virtual: false,
                waypoints: Vec::new(),
            }],
        };

        layout_sugiyama(&mut graph);
        assert!(graph.nodes[1].x > graph.nodes[0].x);
        assert_eq!(
            shortest_join_path(&graph, "public.orders", "public.users")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(auto_cluster(&mut graph), 1);
        assert!(export_mermaid(&graph).contains("erDiagram"));
        assert!(export_graphviz_dot(&graph).contains("digraph ERD"));
        assert!(export_plantuml(&graph).contains("@startuml"));
        assert!(export_graphml(&graph).contains("<graphml>"));
        assert!(export_svg(&graph).contains("<svg"));
    }
}
