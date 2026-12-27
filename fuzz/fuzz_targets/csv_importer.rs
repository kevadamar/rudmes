#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(dir) = tempfile::tempdir() {
        let path = dir.path().join("fuzz.csv");
        if std::fs::write(&path, data).is_ok() {
            let _ = rudmes_io::read_import_file(&path, 1_000);
        }
    }
});
