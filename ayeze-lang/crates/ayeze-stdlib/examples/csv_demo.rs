//! Ingestão de dataset: faz o parse de um CSV (com campos complicados), agrega uma
//! coluna numérica, e re-serializa com round-trip exacto. É a ponte ficheiro→dados.
//! Corre com: cargo run -p ayeze-stdlib --example csv_demo

use ayeze_stdlib::csv;

fn main() {
    // Um CSV realista: vírgula embutida e aspas escapadas dentro de campos citados.
    let raw = "city,pop,note\n\"São Paulo, BR\",12300000,\"the \"\"big\"\" one\"\nLisboa,545000,capital\n";

    let (header, records) = csv::parse_with_header(raw).unwrap();
    println!("colunas: {header:?}");
    println!("registos: {}", records.len());

    // Agrega a coluna `pop` (parse de string → número) — pipeline de dados típico.
    let total: u64 = records
        .iter()
        .filter_map(|r| r.iter().find(|(k, _)| k == "pop").map(|(_, v)| v))
        .filter_map(|v| v.parse::<u64>().ok())
        .sum();
    println!("população total = {total}");

    // O primeiro registo manteve a vírgula e as aspas embutidas intactas.
    println!("registo 0 = {:?}", records[0]);

    // Round-trip: parse → write → parse dá o mesmo (campos complicados preservados).
    let rows = csv::parse(raw).unwrap();
    let again = csv::parse(&csv::write(&rows)).unwrap();
    println!("round-trip idêntico: {}", rows == again);
}
