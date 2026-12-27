//! Native Chart SVG generator (`P6-11`): Bar, Line, Area, Scatter, Pie, and Histogram
//! computed directly from [`ChunkedColumnStore`] without Chromium or webviews.

use rudmes_grid::ChunkedColumnStore;
use std::fmt::Write as _;

/// Supported chart visualizations (`SwitchTo.ChartView`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
    Area,
    Scatter,
    Pie,
    Histogram,
}

impl ChartKind {
    pub const ALL: &'static [Self] = &[
        Self::Bar,
        Self::Line,
        Self::Area,
        Self::Scatter,
        Self::Pie,
        Self::Histogram,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            Self::Line => "Line",
            Self::Area => "Area",
            Self::Scatter => "Scatter",
            Self::Pie => "Pie",
            Self::Histogram => "Histogram",
        }
    }
}

/// Renders a crisp standalone SVG chart directly from columnar data (`P6-11`).
#[must_use]
pub fn render_chart_svg(
    store: &ChunkedColumnStore,
    kind: ChartKind,
    label_col: usize,
    value_col: usize,
    max_points: usize,
) -> String {
    let w = 640.0_f64;
    let h = 280.0_f64;
    let pad = 36.0_f64;
    let mut pts = Vec::new();
    for r in 0..store.row_count().min(max_points) {
        if let Some(v) = store.cell_as_f64(r, value_col) {
            pts.push((store.cell_display(r, label_col), v));
        }
    }
    if pts.is_empty() {
        return format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\"><text x=\"20\" y=\"40\" font-family=\"sans-serif\" font-size=\"13\">No numeric data</text></svg>"
        );
    }

    let max_v = pts
        .iter()
        .map(|(_, v)| *v)
        .fold(f64::NEG_INFINITY, f64::max)
        .max(1.0);
    let min_v = pts
        .iter()
        .map(|(_, v)| *v)
        .fold(f64::INFINITY, f64::min)
        .min(0.0);
    let span = (max_v - min_v).max(1e-6);
    let plot_w = w - pad * 2.0;
    let plot_h = h - pad * 2.0;

    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\">\n"
    );
    out.push_str("  <rect width=\"100%\" height=\"100%\" fill=\"#0f172a\" rx=\"6\"/>\n");
    let _ = writeln!(
        &mut out,
        "  <line x1=\"{pad}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#334155\"/>",
        h - pad,
        w - pad,
        h - pad
    );

    match kind {
        ChartKind::Bar | ChartKind::Histogram => {
            let bw = (plot_w / pts.len() as f64).max(4.0);
            for (i, (_, v)) in pts.iter().enumerate() {
                let bh = ((v - min_v) / span) * plot_h;
                let x = pad + i as f64 * bw + 1.0;
                let y = h - pad - bh;
                let _ = writeln!(
                    &mut out,
                    "  <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{bh:.1}\" fill=\"#38bdf8\" rx=\"2\"/>",
                    (bw - 2.0).max(2.0)
                );
            }
        }
        ChartKind::Line | ChartKind::Area => {
            let mut coords = Vec::with_capacity(pts.len());
            for (i, (_, v)) in pts.iter().enumerate() {
                let x = pad
                    + if pts.len() > 1 {
                        i as f64 / (pts.len() - 1) as f64 * plot_w
                    } else {
                        plot_w * 0.5
                    };
                let y = h - pad - ((v - min_v) / span) * plot_h;
                coords.push(format!("{x:.1},{y:.1}"));
            }
            if kind == ChartKind::Area {
                let mut poly = coords.clone();
                poly.push(format!("{:.1},{:.1}", w - pad, h - pad));
                poly.push(format!("{pad:.1},{:.1}", h - pad));
                let _ = writeln!(
                    &mut out,
                    "  <polygon points=\"{}\" fill=\"#38bdf8\" fill-opacity=\"0.22\"/>",
                    poly.join(" ")
                );
            }
            let _ = writeln!(
                &mut out,
                "  <polyline points=\"{}\" fill=\"none\" stroke=\"#38bdf8\" stroke-width=\"2\"/>",
                coords.join(" ")
            );
        }
        ChartKind::Scatter => {
            for (i, (_, v)) in pts.iter().enumerate() {
                let x = pad
                    + if pts.len() > 1 {
                        i as f64 / (pts.len() - 1) as f64 * plot_w
                    } else {
                        plot_w * 0.5
                    };
                let y = h - pad - ((v - min_v) / span) * plot_h;
                let _ = writeln!(
                    &mut out,
                    "  <circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"3.5\" fill=\"#34d399\"/>"
                );
            }
        }
        ChartKind::Pie => {
            let sum: f64 = pts.iter().map(|(_, v)| v.max(0.0)).sum::<f64>().max(1e-6);
            let cx = w * 0.5;
            let cy = h * 0.5;
            let r = plot_h * 0.45;
            let palette = [
                "#38bdf8", "#34d399", "#fbbf24", "#f87171", "#a78bfa", "#fb7185",
            ];
            let mut angle = 0.0_f64;
            for (i, (_, v)) in pts.iter().take(12).enumerate() {
                let frac = v.max(0.0) / sum;
                let sweep = frac * std::f64::consts::TAU;
                let x1 = cx + r * angle.cos();
                let y1 = cy + r * angle.sin();
                let x2 = cx + r * (angle + sweep).cos();
                let y2 = cy + r * (angle + sweep).sin();
                let large = i32::from(sweep > std::f64::consts::PI);
                let color = palette[i % palette.len()];
                let _ = writeln!(
                    &mut out,
                    "  <path d=\"M {cx:.1} {cy:.1} L {x1:.1} {y1:.1} A {r:.1} {r:.1} 0 {large} 1 {x2:.1} {y2:.1} Z\" fill=\"{color}\"/>"
                );
                angle += sweep;
            }
        }
    }
    out.push_str("</svg>\n");
    out
}

/// Computes normalized bar ratios `[0.0, 1.0]` for native GPUI inline rendering.
#[must_use]
pub fn compute_bar_series(
    store: &ChunkedColumnStore,
    label_col: usize,
    value_col: usize,
    max_points: usize,
) -> Vec<(String, f64, f32)> {
    let mut raw = Vec::new();
    let mut max_v = 0.0_f64;
    for r in 0..store.row_count().min(max_points) {
        if let Some(v) = store.cell_as_f64(r, value_col) {
            max_v = max_v.max(v.abs());
            raw.push((store.cell_display(r, label_col), v));
        }
    }
    let denom = max_v.max(1e-9);
    raw.into_iter()
        .map(|(lbl, v)| (lbl, v, (v.abs() / denom).clamp(0.0, 1.0) as f32))
        .collect()
}
