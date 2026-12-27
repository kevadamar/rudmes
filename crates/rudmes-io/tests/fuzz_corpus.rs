//! Deterministic adversarial fuzz corpus tests for CSV/JSON importer (`P7-14`).

use rudmes_io::{detect_delimiter, infer_sql_type, read_import_file};

#[test]
fn csv_importer_never_panics_on_adversarial_corpus() {
    let samples = [
        "",
        "a,b,c\n1,2\n\"unterminated",
        "a\tb\tc\r\n\0\0\0\r\n",
        "a;b;c\n1;2;3\n4;5;6",
        "col\n\"\"\"\"\"\"\"\"\n",
        "id|name\n1|Ayu\n2|Budi|extra",
    ];
    for s in samples {
        let _ = detect_delimiter(s);
    }
    let type_cases: &[&[&str]] = &[
        &[],
        &["", "NULL", "null"],
        &["99999999999999999999999999999", "NaN", "inf"],
        &["true", "FALSE", "1", "0"],
        &["2026-12-27T10:00:00Z", "not-a-date"],
    ];
    for c in type_cases {
        let _ = infer_sql_type(c);
    }

    let tmp = std::env::temp_dir().join("rudmes_fuzz_bad.csv");
    let _ = std::fs::write(&tmp, "a,b\n\"unterminated\n1,2,3,4\n");
    let _ = read_import_file(&tmp, 100);
    let _ = std::fs::remove_file(&tmp);
}
