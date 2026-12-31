//! Operações sobre tabelas que davam uma resposta errada em silêncio (`nil`, `false` ou zero linhas)
//! são erros, com o código, a causa e o que fazer. São erros de execução, que a suite
//! `conformance/neg` não vê: essa só corre `ayize check`.

use std::process::Command;

/// Funções com parâmetros `dyn`: o `check` não sabe o que recebem.
const DYN: &str = "fn dia() -> dyn { return data.column([\"2024-01-05\", nil]).cast(\"datetime\") }
fn dyn_and(a: dyn, b: dyn) -> dyn { return a && b }
fn dyn_bits(a: dyn, b: dyn) -> dyn { return a & b }
fn dyn_if(c: dyn) -> dyn { if c { return 1 }  return 0 }
fn dyn_at(t: dyn, i: dyn) -> dyn { return t[i] }
fn dyn_set(t: dyn) -> dyn { t[\"x\"] = 1  return t }
fn dyn_filter(t: dyn, m: dyn) -> dyn { return t.filter(m) }
fn dyn_concat(ts: dyn) -> dyn { return data.concat(ts) }
fn dyn_plot(v: dyn) -> dyn { return plot.heatmap(v) }
fn dyn_save(p: dyn, path: dyn) -> dyn { return p.save(path) }";

/// Corre `expr` sobre uma tabela com texto, inteiros e um nulo, e devolve a saída de erro. O `df` chega
/// por um parâmetro `dyn`: sabendo o tipo, o `check` recusava vários destes casos antes de correr.
fn error_of(name: &str, expr: &str) -> String {
    let path = std::env::temp_dir().join(format!("ayize_frame_{}_{name}.az", std::process::id()));
    let src = format!(
        "import data\nimport plot\n{DYN}\nfn main() {{\n  let df = data.from_csv(\"loja,qtd\\nA,3\\nB,\\n\")\n  print(probe(df))\n}}\nfn probe(df: dyn) -> dyn {{\n  return {expr}\n}}\n"
    );
    std::fs::write(&path, src).expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(&path).output().expect("run");
    let _ = std::fs::remove_file(&path);
    assert!(!out.status.success(), "{expr} devia falhar: {}", String::from_utf8_lossy(&out.stdout));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn operacoes_que_falhavam_em_silencio_sao_erros() {
    let cases = [
        ("df[\"qtdd\"]", "[E0553] no column `qtdd` in frame\n  hint: did you mean `qtd`?"),
        ("df.filter(df[\"qtd\"])", "[E0531] filter needs booleans, but row 0 is int `3`"),
        ("df.filter([1, 0])", "[E0531] filter needs booleans"),
        ("df != df.head(1)", "[E0510] `!=` does not compare tables\n  hint: compare their rows"),
        ("df[\"loja\"] * 2", "[E0531] `*` needs numbers, but row 0 is string `A`"),
        ("df.sum(\"loja\")", "[E0531] sum needs numbers"),
        ("df[\"loja\"].median()", "[E0531] median needs numbers"),
        ("df[\"loja\"].std()", "[E0531] std needs numbers"),
        ("df.group_by(\"qtd\", {\"loja\": \"sum\"})", "[E0531] `sum` needs a numeric column, but `loja` is string"),
        ("df[\"loja\"] == 1", "[E0531] `==`: row 0 compares string `A` with int `1`"),
        ("df[\"qtd\"] == nil", "use .is_null()"),
        ("df[\"qtd\"].upper()", "[E0531] upper needs strings"),
        ("df[\"loja\"].cast(\"int\")", "[E0563] cast(\"int\"): row 0 cannot be cast: `A`\n  hint: use strict: false"),
        ("data.from_cols({\"a\": [[1], 2]})", "[E0531] from_cols: a[0]: expected a scalar cell value"),
        ("data.from_rows([{\"a\": [1]}])", "[E0531] from_rows: row 0, column `a`: expected a scalar"),
        ("df.fill_null(\"?\")", "[E0531] fill_null: column `qtd` is int, and cannot be filled with string `?`"),
        ("df.rename(\"qtd\", \"loja\")", "[E0534] rename: the frame already has a column `loja`"),
        ("df.sort(\"qtd\", desk: true)", "[E0581] `Frame.sort` has no parameter `desk`"),
        ("df.lazy().filter(df.lazy()[\"loja\"] > 1).collect()", "[E0531] `>`: row 0 compares string `A` with int `1`"),
        ("df.lazy().filter(df.lazy()[\"qtdd\"] > 1).collect()", "[E0553] no column `qtdd` in frame\n  hint: did you mean `qtd`?"),
        ("df[\"qtd\"] * 9223372036854775807", "[E0521] integer overflow in row 0"),
        ("df.group_by(\"loja\", {\"qtd\": [\"sum\", \"sum\"]})", "[E0534] group_by: `sum` of `qtd` appears twice"),
        ("plot.bar(df, x: \"loja\", y: \"qtdd\")", "[E0553] no column `qtdd` in frame\n  hint: did you mean `qtd`?"),
        ("plot.bar(df, x: \"qtd\", y: \"loja\")", "[E0531] plot.bar: `y` needs a column of numbers, but `loja` is string\n  hint: convert it"),
        ("plot.line(data.concat([df, df]), x: \"loja\", y: \"qtd\")", "[E0534] plot.line: loja `A` appears more than once\n  hint: say how to join the values, as in `df.group_by(\"loja\", {\"qtd\": \"sum\"})`"),
        ("plot.scatter(df, x: \"loja\", y: \"qtd\")", "[E0531] plot.scatter: `x` needs numbers or dates, but `loja` is string\n  hint: `plot.box`"),
        ("plot.hist(df, x: \"qtd\", bins: 0)", "[E0534] plot.hist: `bins` goes from 1 to 1000, got 0"),
        ("plot.hist(df.filter(df[\"qtd\"] > 9), x: \"qtd\")", "[E0534] plot.hist: there are no values to draw"),
        ("plot.heatmap(df.select([\"qtd\"]))", "[E0534] plot.heatmap needs a column of names"),
        ("dyn_plot(df.lazy())", "[E0531] plot.heatmap needs the data, but this is a Lazy\n  hint: run it first, with `collect()`"),
        ("dyn_save(plot.hist(df, x: \"qtd\"), \"a.png\")", "[E0534] Plot.save writes `.svg` or `.html`, got `.png`"),
        ("dyn_save(plot.hist(df, x: \"qtd\"), \"/nao/existe/a.svg\")", "[E0536] could not write '/nao/existe/a.svg'"),
        // Através de `dyn`, o `check` não vê o erro: diz-o a execução, com a mesma sugestão.
        ("dyn_and(df[\"qtd\"] > 1, df[\"qtd\"] < 9)", "[E0510] invalid operation `&&` between Column and Column\n  hint: use `&`"),
        ("dyn_if(df[\"qtd\"] == 1)", "[E0505] condition must be a boolean, but it is Column\n  hint: a column has one value per row"),
        ("dyn_bits(5, df[\"qtd\"] > 1)", "[E0531] `&` combines columns of booleans, but one side is int `5`\n  hint: put each comparison in parentheses"),
        ("dyn_at(df, 0)", "[E0503] a table is indexed by a column name, but the index is integer\n  hint: use .head(n)"),
        ("dyn_at(df, [\"qtd\"])", "hint: use .select([…])"),
        ("dyn_at(df[\"qtd\"], 0)", "[E0503] a Column cannot be indexed\n  hint: use .to_list()"),
        ("dyn_set(df)", "[E0540] cannot index-assign `Frame[string]`\n  hint: a table does not change"),
        ("dyn_filter(df, df.lazy()[\"qtd\"] > 1)", "[E0531] a LazyColumn (from a Lazy) has no data yet"),
        ("df.sample(1)", "[E0533] sample: missing `seed`\n  hint: a fixed seed"),
        ("df.sample(3, seed: 1)", "[E0534] sample: cannot take 3 different rows from a table with 2"),
        ("df.select([\"loja\"]).corr()", "[E0531] corr needs at least one numeric column"),
        ("df.rename(\"qtd\", \"column\").corr()", "[E0534] corr: the result has its own column `column`"),
        ("data.concat([df, df.drop([\"qtd\"])])", "[E0562] concat: table 2 and table 1 have different columns: it does not have `qtd`\n  hint: give them the same"),
        ("data.concat([df, df.with_column(\"qtd\", df[\"loja\"])])", "[E0531] concat: column `qtd` is int in table 1 and string in table 2"),
        ("data.concat([])", "[E0534] concat needs at least one table"),
        ("dyn_concat([df, df.lazy()])", "[E0531] concat: element 2 is Lazy, expected a Frame"),
        ("df.melt([], names: \"n\", values: \"v\")", "[E0531] melt: `loja` is string and `qtd` is int, and they cannot share the column `v`"),
        ("df.melt([\"loja\"], names: \"loja\", values: \"v\")", "[E0534] melt: the result would have two columns called `loja`"),
        ("df.drop([\"qtdd\"])", "[E0553] no column `qtdd` in frame\n  hint: did you mean `qtd`?"),
        ("df.drop_duplicates([])", "[E0534] drop_duplicates: the list of columns is empty\n  hint: leave it out"),
        ("df[\"loja\"].cast(\"datetime\")", "[E0563] cast(\"datetime\"): row 0 cannot be cast: `A` (expected a 4-digit year at `A`)\n  hint: say how it is written, like format:"),
        ("data.column([\"31/02/2024\"]).cast(\"datetime\", format: \"%d/%m/%Y\")", "`31/02/2024` (day 31 is out of range)\n  hint: use strict: false"),
        // O tipo errado é erro mesmo com `strict: false`: uma coluna toda nula escondia-o.
        ("df[\"qtd\"].cast(\"datetime\", strict: false)", "[E0531] cast(\"datetime\") needs text, but row 0 is int `3`\n  hint: for seconds since 1970"),
        ("df[\"loja\"].cast(\"int\", format: \"%Y\")", "[E0534] cast(\"int\"): `format` is only for \"datetime\""),
        ("df[\"loja\"].cast(\"datetime\", format: \"%Q\")", "[E0534] invalid date format `%Q`: unknown directive `%Q`"),
        ("df[\"loja\"].month()", "[E0531] month needs datetimes, but row 0 is string `A`\n  hint: convert it first with .cast(\"datetime\")"),
        ("dia().cast(\"int\")", "[E0531] cast(\"int\") needs numbers, text or booleans, but row 0 is datetime"),
        ("dia().trunc(\"mes\")", "[E0534] trunc: unknown unit `mes` (use year/quarter/month"),
        ("dia() - dia()", "[E0531] `-` needs numbers, but row 0 is datetime `2024-01-05T00:00:00Z`\n  hint: .unix_nanos()"),
        ("dia() > \"2024-01-01\"", "[E0531] `>`: row 0 compares datetime `2024-01-05T00:00:00Z` with string `2024-01-01`\n  hint: compare with time.parse("),
        ("dia().mean()", "[E0531] mean needs numbers, but row 0 is datetime"),
        ("df.with_column(\"d\", data.column([\"2024-01-05\", nil]).cast(\"datetime\")).group_by(\"loja\", {\"d\": \"mean\"})", "`d` is datetime\n  hint: a datetime column has count, min and max"),
        ("data.concat([df, df.with_column(\"qtd\", data.column([nil, \"2024-01-05\"]).cast(\"datetime\"))])", "[E0531] concat: column `qtd` is int in table 1 and datetime in table 2"),
        ("data.from_csv(\"d\\n05/01/2024\\n\", dtype: {\"d\": \"datetime\"})", "[E0563] row 2: column `d` value `05/01/2024` is not a valid datetime\n  hint: read it as \"string\""),
        ("data.from_csv(\"d\\n1\\n\", dtype: {\"d\": \"date\"})", "unknown dtype `date` for column `d` (use int/float/string/bool/datetime)"),
        ("df[\"qtd\"].capitalize()", "[E0531] capitalize needs strings, but row 0 is int `3`\n  hint: convert it first with .cast(\"string\")"),
        ("df[\"loja\"].slice(2, 1)", "[E0534] slice expects two integers, with 0 <= start <= end"),
        ("df[\"loja\"].pad_start(-1)", "[E0534] pad_start expects a non-negative width"),
        ("df[\"loja\"].pad_end(3, \"ab\")", "[E0534] pad_end: `fill` must be a single character, got `ab`"),
        ("df[\"loja\"].pad_end(2000000000)", "[E0559] pad_end:"),
        ("\"a\".pad_end(2000000000)", "[E0559] padding to 2000000000 characters"),
        ("df[\"loja\"].rolling(2).mean()", "[E0531] rolling(2).mean needs numbers, but row 0 is string `A`"),
        ("dia().rolling(2).max()", "[E0531] rolling(2).max needs numbers, but row 0 is datetime"),
        ("df[\"qtd\"].rolling(0)", "[E0534] rolling: the window needs at least 1 row, got 0"),
        ("df[\"qtd\"].rolling(2, min: 3)", "[E0534] rolling: `min` must be between 1 and the window (2), got 3"),
        ("df[\"qtd\"].rolling(2).first()", "[E0542] a rolling window has no method `first`\n  hint: use sum, mean, min"),
    ];
    for (i, (expr, want)) in cases.iter().enumerate() {
        let err = error_of(&i.to_string(), expr);
        assert!(err.contains(want), "{expr}\nesperado: {want}\nveio: {err}");
    }
}
