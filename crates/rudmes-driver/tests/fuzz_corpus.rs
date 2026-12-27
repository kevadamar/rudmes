//! Deterministic adversarial fuzz corpus tests for URL/JDBC parser (`P7-14`).

use rudmes_driver::parse_connection_url;

#[test]
fn url_parser_never_panics_on_adversarial_corpus() {
    let cases = [
        "",
        "://",
        "postgres://",
        "postgres://user:p%ZZ@host:999999/db",
        "jdbc:postgresql://[::1]:5432/test?sslmode=verify-full",
        "mysql://root:pass@localhost:notaport/db",
        "sqlite://:memory:",
        "sqlite:///tmp/a%00b.sqlite",
        "redis://@:@:0/",
        "mongodb+srv://user:pass@cluster.example.com/db",
        "http://\u{0000}\u{FFFF}@host/",
    ];
    for input in cases {
        let _ = parse_connection_url(input);
    }
    let long_url = format!("postgres://user:{}@localhost:5432/db", "x".repeat(4_096));
    let _ = parse_connection_url(&long_url);
}
