//! Deterministic adversarial fuzz corpus tests mirroring `fuzz/fuzz_targets/` (`P7-14`).

use rudmes_core::DialectId;
use rudmes_sql::split_statements;

#[test]
fn sql_splitter_never_panics_on_adversarial_corpus() {
    let cases = [
        "",
        ";;;;",
        "SELECT 'unterminated",
        "SELECT /* unterminated comment",
        "SELECT $$ dollar quote without end",
        "DELIMITER //\nCREATE PROC x() BEGIN SELECT 1; END//",
        "SELECT '''; DROP TABLE users; --",
        "SELECT $tag$nested $$ fake $tag$; SELECT 2;",
        "\0\0\0SELECT\t\r\n1\u{202E};",
        "\x07\x00777777\u{3b6f}",
        "BEGIN\u{3b6f}SELECT 1;",
        "DELIMITER\u{3b6f};",
        "'escaped\\\u{3b6f}'; SELECT 2;",
        "\"\"\"\"\"\"\"\"\"\"\"\"\"\"",
        "/* /* /* nested */ */",
        "BEGIN; SELECT 1; END;",
    ];
    for dialect in [DialectId::PostgreSql, DialectId::MySql, DialectId::Sqlite] {
        for input in cases {
            let _ = split_statements(input, dialect);
        }
        let huge = "'a''".repeat(2_000);
        let _ = split_statements(&huge, dialect);
        let many_comments = "-- comment\n".repeat(1_500);
        let _ = split_statements(&many_comments, dialect);
    }
}
