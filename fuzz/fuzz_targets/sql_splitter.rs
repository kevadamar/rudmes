#![no_main]
use libfuzzer_sys::fuzz_target;
use rudmes_core::DialectId;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        for dialect in [DialectId::PostgreSql, DialectId::MySql, DialectId::Sqlite] {
            let _ = rudmes_sql::split_statements(s, dialect);
            let _ = rudmes_sql::extract_parameters(s);
        }
    }
});
