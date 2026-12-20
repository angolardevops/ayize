//! CSV — parser e serializador conforme o RFC 4180 (sem dependências). A porta de
//! entrada para datasets tabulares: lê/escreve campos com aspas, vírgulas e quebras
//! de linha embutidas, e aspas escapadas (`""`). É a peça entre "ficheiros em disco"
//! e os tensores do track de IA.
use crate::codes::{err, Code};

/// Faz o parse de um documento CSV em linhas de campos (`Vec<Vec<String>>`).
/// Conforme o RFC 4180: campos entre aspas podem conter `,`, `\n` e `""` (aspas
/// literais). `Err` (em EN) se umas aspas ficarem por fechar, ou se houver texto
/// depois das aspas de fecho (`"x"y` — o `ErrQuote` do `encoding/csv` do Go; antes
/// virava `xy` em silêncio). Um `\r` isolado é dado (só o `\r` de um `\r\n` é
/// terminador), dentro ou fora de aspas.
pub fn parse(input: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started_quoted = false;
    let mut after_quote = false; // acabou de fechar um campo com aspas
    let mut line = 1usize;
    let mut any = false; // viu-se algum carácter/campo nesta linha?

    let bytes: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_quotes {
            if c == '"' {
                if i + 1 < bytes.len() && bytes[i + 1] == '"' {
                    field.push('"'); // aspas escapadas ("")
                    i += 2;
                    continue;
                }
                in_quotes = false; // fecha o campo com aspas
                after_quote = true;
            } else {
                if c == '\n' {
                    line += 1;
                }
                field.push(c);
            }
            i += 1;
        } else {
            let crlf = c == '\r' && bytes.get(i + 1) == Some(&'\n');
            if after_quote && !matches!(c, ',' | '\n') && !crlf {
                return Err(format!(
                    "{}: text after a closing quote in CSV field at line {line} (quote the whole field, or escape inner quotes as \"\")",
                    Code::E0563.as_str()
                ));
            }
            after_quote = false;
            match c {
                '"' if field.is_empty() && !field_started_quoted => {
                    in_quotes = true;
                    field_started_quoted = true;
                    any = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    field_started_quoted = false;
                    any = true;
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started_quoted = false;
                    any = false;
                    line += 1;
                }
                '\r' if crlf => {} // o CR de um CRLF
                _ => {
                    field.push(c);
                    any = true;
                }
            }
            i += 1;
        }
    }
    if in_quotes {
        return Err(err(Code::E0563, "unterminated quoted field in CSV"));
    }
    // emite a última linha se houver conteúdo pendente (sem newline final)
    if any || !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// Serializa linhas de campos para CSV (RFC 4180). Cita um campo se contiver
/// `,`, `"`, `\n` ou `\r`, escapando aspas internas como `""`.
pub fn write(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for row in rows {
        let mut first = true;
        for field in row {
            if !first {
                out.push(',');
            }
            first = false;
            if field.contains([',', '"', '\n', '\r']) {
                out.push('"');
                out.push_str(&field.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(field);
            }
        }
        out.push('\n');
    }
    out
}

/// Faz o parse de um CSV **com cabeçalho**: a primeira linha são os nomes das
/// colunas; devolve `(cabeçalho, linhas mapeadas nome→valor)`. Conveniência para
/// datasets. `Err` se o ficheiro estiver vazio ou se uma linha tiver um nº de campos
/// diferente do cabeçalho (o `ErrFieldCount` do Go) — antes os campos a mais eram
/// descartados e os em falta omitidos em silêncio. `parse_with_header_lenient` é o
/// opt-out explícito.
#[allow(clippy::type_complexity)]
pub fn parse_with_header(input: &str) -> Result<(Vec<String>, Vec<Vec<(String, String)>>), String> {
    parse_with_header_mode(input, false)
}

/// Como `parse_with_header`, mas tolera linhas esfarrapadas: campos a mais são
/// descartados, campos em falta ficam ausentes do registo.
#[allow(clippy::type_complexity)]
pub fn parse_with_header_lenient(input: &str) -> Result<(Vec<String>, Vec<Vec<(String, String)>>), String> {
    parse_with_header_mode(input, true)
}

#[allow(clippy::type_complexity)]
fn parse_with_header_mode(input: &str, lenient: bool) -> Result<(Vec<String>, Vec<Vec<(String, String)>>), String> {
    let rows = parse(input)?;
    let mut it = rows.into_iter();
    let header = it.next().ok_or_else(|| err(Code::E0563, "empty CSV (no header)"))?;
    let mut records = Vec::new();
    for (i, row) in it.enumerate() {
        if !lenient && row.len() != header.len() {
            return Err(format!(
                "{}: record {} has {} fields, header has {} (use \"lenient\" mode to tolerate ragged rows)",
                Code::E0563.as_str(),
                i + 2,
                row.len(),
                header.len()
            ));
        }
        records.push(header.iter().cloned().zip(row).collect::<Vec<_>>());
    }
    Ok((header, records))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simples() {
        let got = parse("a,b,c\n1,2,3\n").unwrap();
        assert_eq!(got, vec![vec!["a", "b", "c"], vec!["1", "2", "3"]]);
    }

    #[test]
    fn campos_com_aspas_virgulas_e_quebras() {
        let input = "name,note\n\"Doe, John\",\"line1\nline2\"\n\"with \"\"quotes\"\"\",x\n";
        let got = parse(input).unwrap();
        assert_eq!(got[0], vec!["name", "note"]);
        assert_eq!(got[1], vec!["Doe, John", "line1\nline2"]); // vírgula e \n embutidos
        assert_eq!(got[2], vec!["with \"quotes\"", "x"]); // "" → "
    }

    #[test]
    fn sem_newline_final() {
        let got = parse("x,y\n1,2").unwrap();
        assert_eq!(got, vec![vec!["x", "y"], vec!["1", "2"]]);
    }

    #[test]
    fn campos_vazios() {
        let got = parse("a,,c\n").unwrap();
        assert_eq!(got, vec![vec!["a", "", "c"]]);
    }

    #[test]
    fn aspas_por_fechar_e_erro() {
        assert!(parse("\"unterminated").is_err());
    }

    #[test]
    fn round_trip_preserva_campos_complicados() {
        let rows = vec![
            vec!["id".to_string(), "text".to_string()],
            vec!["1".to_string(), "a,b\"c\nd".to_string()],
            vec!["2".to_string(), "plain".to_string()],
        ];
        let back = parse(&write(&rows)).unwrap();
        assert_eq!(back, rows);
    }

    #[test]
    fn write_cita_apenas_o_necessario() {
        let rows = vec![vec!["plain".to_string(), "a,b".to_string(), "q\"q".to_string()]];
        assert_eq!(write(&rows), "plain,\"a,b\",\"q\"\"q\"\n");
    }

    #[test]
    fn header_mapeia_nome_para_valor() {
        let (header, recs) = parse_with_header("name,age\nAna,30\nBeto,25\n").unwrap();
        assert_eq!(header, vec!["name", "age"]);
        assert_eq!(recs[0], vec![("name".to_string(), "Ana".to_string()), ("age".to_string(), "30".to_string())]);
        assert_eq!(recs[1][1], ("age".to_string(), "25".to_string()));
    }

    #[test]
    fn audit_texto_apos_aspas_e_cr_isolado() {
        // antes: "x"y → xy; foo\rbar (sem aspas) → foobar.
        assert!(parse("a,b\n\"x\"y,2\n").unwrap_err().contains("after a closing quote"));
        assert!(parse("\"x\" ,1\n").is_err());
        assert_eq!(parse("\"foo\rbar\",2\r\n").unwrap(), vec![vec!["foo\rbar", "2"]]);
        assert_eq!(parse("foo\rbar,2\r\n").unwrap(), vec![vec!["foo\rbar", "2"]]);
        assert_eq!(parse("\"x\",\"y\"\r\n\"z\"").unwrap(), vec![vec!["x", "y"], vec!["z"]]);
    }

    #[test]
    fn audit_header_conta_campos() {
        // antes: campos a mais descartados / em falta omitidos em silêncio.
        assert!(parse_with_header("id,name\n1,ana,EXTRA\n").unwrap_err().contains("record 2 has 3 fields"));
        assert!(parse_with_header("id,name\n1\n").is_err());
        let (_h, r) = parse_with_header_lenient("id,name\n1\n2,bob,x\n").unwrap();
        assert_eq!(r[0].len(), 1);
        assert_eq!(r[1].len(), 2);
    }

    #[test]
    fn header_vazio_e_erro() {
        assert!(parse_with_header("").is_err());
    }
}
