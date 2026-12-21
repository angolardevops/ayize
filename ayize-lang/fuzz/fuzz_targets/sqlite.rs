//! Leitor SQLite (páginas, B-trees, overflow) — abre e lê todas as tabelas.
#![no_main]
use ayize_stdlib::sqlite::Db;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(db) = Db::open(data.to_vec()) {
        if let Ok(tables) = db.tables() {
            for t in tables.iter().take(16) {
                let _ = db.columns(t);
                let _ = db.rows(t);
            }
        }
    }
});
