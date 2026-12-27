//! Native Vector Geo/WKT Parser & SVG Renderer (`P6-12`) using `wkt` + `geo`
//! — zero Chromium/JCEF dependency!

use geo::{BoundingRect, Geometry};
use std::fmt::Write as _;
use wkt::TryFromWkt;

/// Summary extracted from a WKT geometry string.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoSummary {
    pub kind: &'static str,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub svg: String,
}

/// Parses a WKT string (`POINT`, `LINESTRING`, `POLYGON`, etc.) into a vector SVG.
pub fn parse_wkt_to_svg(wkt_str: &str) -> Result<GeoSummary, String> {
    let geom = Geometry::<f64>::try_from_wkt_str(wkt_str.trim())
        .map_err(|e| format!("Invalid WKT geometry: {e}"))?;
    let kind = match &geom {
        Geometry::Point(_) => "POINT",
        Geometry::LineString(_) => "LINESTRING",
        Geometry::Polygon(_) => "POLYGON",
        Geometry::MultiPoint(_) => "MULTIPOINT",
        Geometry::MultiLineString(_) => "MULTILINESTRING",
        Geometry::MultiPolygon(_) => "MULTIPOLYGON",
        _ => "GEOMETRY",
    };
    let rect = geom.bounding_rect();
    let bbox = rect.map(|r| (r.min().x, r.min().y, r.max().x, r.max().y));
    let (min_x, min_y, max_x, max_y) = bbox.unwrap_or((0.0, 0.0, 1.0, 1.0));
    let w = 420.0_f64;
    let h = 240.0_f64;
    let pad = 20.0_f64;
    let sx = (w - pad * 2.0) / (max_x - min_x).max(1e-6);
    let sy = (h - pad * 2.0) / (max_y - min_y).max(1e-6);
    let map =
        |x: f64, y: f64| -> (f64, f64) { (pad + (x - min_x) * sx, h - pad - (y - min_y) * sy) };

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\">\n  <rect width=\"100%\" height=\"100%\" fill=\"#0f172a\" rx=\"6\"/>\n"
    );
    match &geom {
        Geometry::Point(p) => {
            let (px, py) = map(p.x(), p.y());
            let _ = writeln!(
                &mut svg,
                "  <circle cx=\"{px:.1}\" cy=\"{py:.1}\" r=\"5\" fill=\"#38bdf8\"/>"
            );
        }
        Geometry::LineString(ls) => {
            let pts: Vec<String> = ls
                .coords()
                .map(|c| {
                    let (px, py) = map(c.x, c.y);
                    format!("{px:.1},{py:.1}")
                })
                .collect();
            let _ = writeln!(
                &mut svg,
                "  <polyline points=\"{}\" fill=\"none\" stroke=\"#34d399\" stroke-width=\"2\"/>",
                pts.join(" ")
            );
        }
        Geometry::Polygon(poly) => {
            let pts: Vec<String> = poly
                .exterior()
                .coords()
                .map(|c| {
                    let (px, py) = map(c.x, c.y);
                    format!("{px:.1},{py:.1}")
                })
                .collect();
            let _ = writeln!(
                &mut svg,
                "  <polygon points=\"{}\" fill=\"#38bdf8\" fill-opacity=\"0.28\" stroke=\"#38bdf8\" stroke-width=\"2\"/>",
                pts.join(" ")
            );
        }
        _ => {
            let _ = writeln!(
                &mut svg,
                "  <text x=\"20\" y=\"36\" fill=\"#cbd5e1\" font-family=\"monospace\" font-size=\"12\">{kind}</text>"
            );
        }
    }
    svg.push_str("</svg>\n");
    Ok(GeoSummary { kind, bbox, svg })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wkt_polygon_and_point_to_vector_svg() {
        let poly = parse_wkt_to_svg("POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))").unwrap();
        assert_eq!(poly.kind, "POLYGON");
        assert!(poly.svg.contains("<polygon"));

        let pt = parse_wkt_to_svg("POINT(106.8456 -6.2088)").unwrap();
        assert_eq!(pt.kind, "POINT");
        assert!(pt.svg.contains("<circle"));
    }
}
