//! ERD Exporters (`P6-10`): Mermaid (`erDiagram`), Graphviz DOT, PlantUML, GraphML, and SVG.

use crate::graph::ErdGraph;
use std::fmt::Write as _;

/// Exports the ERD graph as a Mermaid `erDiagram`.
#[must_use]
pub fn export_mermaid(graph: &ErdGraph) -> String {
    let mut out = String::from("erDiagram\n");
    for n in &graph.nodes {
        let _ = writeln!(&mut out, "    {} {{", safe_id(&n.name));
        for c in &n.columns {
            let tag = if c.is_pk {
                " PK"
            } else if c.is_fk {
                " FK"
            } else {
                ""
            };
            let _ = writeln!(
                &mut out,
                "        {} {}{tag}",
                safe_id(&c.data_type),
                safe_id(&c.name)
            );
        }
        out.push_str("    }\n");
    }
    for e in &graph.edges {
        let from = e.from_id.rsplit('.').next().unwrap_or(&e.from_id);
        let to = e.to_id.rsplit('.').next().unwrap_or(&e.to_id);
        let rel = if e.is_virtual { "}o..||" } else { "}o--||" };
        let _ = writeln!(
            &mut out,
            "    {} {rel} {} : \"{}\"",
            safe_id(from),
            safe_id(to),
            e.from_col
        );
    }
    out
}

/// Exports the ERD graph as Graphviz DOT.
#[must_use]
pub fn export_graphviz_dot(graph: &ErdGraph) -> String {
    let mut out = String::from("digraph ERD {\n    rankdir=RL;\n    node [shape=record];\n");
    for n in &graph.nodes {
        let cols: Vec<String> = n
            .columns
            .iter()
            .map(|c| format!("{}: {}", c.name, c.data_type))
            .collect();
        let _ = writeln!(
            &mut out,
            "    \"{}\" [label=\"{{{}|{}}}\"];",
            n.id,
            n.name,
            cols.join("\\l")
        );
    }
    for e in &graph.edges {
        let style = if e.is_virtual { " [style=dashed]" } else { "" };
        let _ = writeln!(&mut out, "    \"{}\" -> \"{}\"{style};", e.from_id, e.to_id);
    }
    out.push_str("}\n");
    out
}

/// Exports the ERD graph as PlantUML.
#[must_use]
pub fn export_plantuml(graph: &ErdGraph) -> String {
    let mut out = String::from("@startuml\n");
    for n in &graph.nodes {
        let _ = writeln!(&mut out, "entity \"{}\" {{", n.name);
        for c in &n.columns {
            let prefix = if c.is_pk { "* " } else { "" };
            let _ = writeln!(&mut out, "    {prefix}{} : {}", c.name, c.data_type);
        }
        out.push_str("}\n");
    }
    for e in &graph.edges {
        let from = e.from_id.rsplit('.').next().unwrap_or(&e.from_id);
        let to = e.to_id.rsplit('.').next().unwrap_or(&e.to_id);
        let line = if e.is_virtual { "}o..||" } else { "}o--||" };
        let _ = writeln!(&mut out, "\"{from}\" {line} \"{to}\"");
    }
    out.push_str("@enduml\n");
    out
}

/// Exports the ERD graph as GraphML XML.
#[must_use]
pub fn export_graphml(graph: &ErdGraph) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<graphml>\n  <graph id=\"ERD\" edgedefault=\"directed\">\n",
    );
    for n in &graph.nodes {
        let _ = writeln!(&mut out, "    <node id=\"{}\"/>", xml_esc(&n.id));
    }
    for (i, e) in graph.edges.iter().enumerate() {
        let _ = writeln!(
            &mut out,
            "    <edge id=\"e{i}\" source=\"{}\" target=\"{}\"/>",
            xml_esc(&e.from_id),
            xml_esc(&e.to_id)
        );
    }
    out.push_str("  </graph>\n</graphml>\n");
    out
}

/// Exports the laid-out ERD graph as a clean standalone vector SVG.
#[must_use]
pub fn export_svg(graph: &ErdGraph) -> String {
    let max_x = graph
        .nodes
        .iter()
        .map(|n| n.x + n.width + 40.0)
        .fold(640.0_f32, f32::max);
    let max_y = graph
        .nodes
        .iter()
        .map(|n| n.y + n.height + 40.0)
        .fold(400.0_f32, f32::max);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{max_x:.0}\" height=\"{max_y:.0}\" viewBox=\"0 0 {max_x:.0} {max_y:.0}\">\n"
    );
    out.push_str("  <rect width=\"100%\" height=\"100%\" fill=\"#f8fafc\"/>\n");
    for e in &graph.edges {
        if e.waypoints.len() >= 2 {
            let pts: Vec<String> = e
                .waypoints
                .iter()
                .map(|(x, y)| format!("{x:.1},{y:.1}"))
                .collect();
            let dash = if e.is_virtual {
                " stroke-dasharray=\"5,4\""
            } else {
                ""
            };
            let _ = writeln!(
                &mut out,
                "  <polyline points=\"{}\" fill=\"none\" stroke=\"#64748b\" stroke-width=\"1.5\"{dash}/>",
                pts.join(" ")
            );
        }
    }
    for n in &graph.nodes {
        let _ = writeln!(
            &mut out,
            "  <rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"6\" fill=\"#ffffff\" stroke=\"#cbd5e1\"/>",
            n.x, n.y, n.width, n.height
        );
        let _ = writeln!(
            &mut out,
            "  <text x=\"{:.1}\" y=\"{:.1}\" font-family=\"monospace\" font-size=\"12\" font-weight=\"bold\" fill=\"#0f172a\">{}</text>",
            n.x + 10.0,
            n.y + 20.0,
            xml_esc(&n.name)
        );
        for (i, c) in n.columns.iter().take(20).enumerate() {
            let _ = writeln!(
                &mut out,
                "  <text x=\"{:.1}\" y=\"{:.1}\" font-family=\"monospace\" font-size=\"10\" fill=\"#334155\">{} : {}</text>",
                n.x + 10.0,
                n.y + 40.0 + (i as f32) * 20.0,
                xml_esc(&c.name),
                xml_esc(&c.data_type)
            );
        }
    }
    out.push_str("</svg>\n");
    out
}

fn safe_id(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
