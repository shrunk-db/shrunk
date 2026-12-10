#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() <= shrunk_fuzz::MAX_INPUT {
        let dir = tempfile::tempdir().unwrap();
        shrunk_fuzz::wal_recovery(data, dir.path());
    }
});
