//! Deterministic adversarial fuzz corpus tests for WKT geo parser (`P7-14`).

use rudmes_diagram::parse_wkt_to_svg;

#[test]
fn wkt_parser_never_panics_on_adversarial_corpus() {
    let cases = [
        "",
        "POINT EMPTY",
        "POINT(1e999 -1e999)",
        "POINT(NaN Inf)",
        "POLYGON((0 0, 1 0, 1 1)",
        "MULTIPOLYGON((((0 0, 1 1, 1 0, 0 0))))",
        "GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0))",
        "NOT_A_GEOMETRY(1, 2, 3)",
        "\0\0\0",
    ];
    for c in cases {
        let _ = parse_wkt_to_svg(c);
    }
    let nested = format!("GEOMETRYCOLLECTION({})", "POINT(1 2),".repeat(200));
    let _ = parse_wkt_to_svg(&nested);
}
