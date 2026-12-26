//! `ayize fix` — migração automática, PRESERVANDO SPANS, de `type` de registo
//! (deprecado, W0021) para `struct N { campos }` + `impl N { métodos }`.
//!
//! Ao contrário do `ayize fmt`, o `fix` NÃO reimprime a AST: opera sobre os
//! spans de bytes dos tokens e faz *splice* textual (os corpos dos métodos e os
//! campos ficam byte-a-byte iguais, com os comentários e a formatação
//! preservados). Só a andaimaria (`struct`/`impl`/chavetas) é gerada.
//!
//! Migra também as formas que devolvem listas de bytes (W0028, AEP-0041 F3) para `bytes`;
//! quais são, e como se escrevem, decide-o `ayize_driver::list_forms`.
//!
//! E o `finetune m { ... }` (W0030, AEP-0053), que passa a `train m { ... }`: só muda a palavra.
//!
//! Garantia de segurança (Graydon): o resultado é re-tokenizado e re-*parseado*
//! antes de ser escrito. Se não *parsear*, o `fix` ABORTA sem tocar no ficheiro
//! e reporta o problema — nunca produz fonte partida em silêncio.

use ayize_lexer::{tokenize, Token};

/// Uma substituição de intervalo de bytes `[start, end)` por `text`.
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// Reescreve todos os `type` de registo de `src` em `struct` + `impl`.
///
/// Devolve `(nova_fonte, n_reescritos)`. `n_reescritos == 0` significa que não
/// havia nada a migrar (a fonte é devolvida intacta). Erra (sem escrever) se a
/// fonte original não lexa/parseia, ou se o resultado não voltar a parsear.
pub fn rewrite_source(src: &str) -> Result<(String, usize), String> {
    let toks = tokenize(src).map_err(|e| format!("a fonte não lexa: {e:?}"))?;

    let mut edits: Vec<Edit> = Vec::new();
    let mut n = 0usize;
    let mut depth: i32 = 0;
    let mut i = 0usize;

    while i < toks.len() {
        match &toks[i].0 {
            Token::LBrace => depth += 1,
            Token::RBrace => depth -= 1,
            // `type` de topo (fora de qualquer chaveta) — um decl de registo.
            Token::Type if depth == 0 => {
                let (decl_edits, next) = plan_type_decl(src, &toks, i)?;
                edits.extend(decl_edits);
                n += 1;
                i = next;
                continue;
            }
            _ => {}
        }
        i += 1;
    }

    if n == 0 {
        return Ok((src.to_string(), 0));
    }

    Ok((apply(src, edits)?, n))
}

/// Reescreve as formas que devolvem listas de bytes. Devolve a fonte nova, quantas mudou e
/// quantas ficam por fazer à mão. O programa resultante faz o mesmo que o original.
pub fn rewrite_bytes(src: &str) -> Result<(String, usize, usize), String> {
    let forms = ayize_driver::list_forms::list_forms(src)?;
    let manual = forms.iter().filter(|f| f.edits.is_empty()).count();
    let n = forms.len() - manual;
    if n == 0 {
        return Ok((src.to_string(), 0, manual));
    }
    let edits = forms
        .into_iter()
        .flat_map(|f| f.edits)
        .map(|e| Edit { start: e.span.start, end: e.span.end, text: e.text })
        .collect();
    Ok((apply(src, edits)?, n, manual))
}

/// Troca `finetune m { ... }` por `train m { ... }`. Devolve a fonte nova e quantos mudou. Só mexe
/// na palavra: o treino é o mesmo, e já partia dos pesos de `m`. O método `m.finetune(...)` e um
/// campo ou variável com esse nome não são o bloco, e ficam.
pub fn rewrite_finetune(src: &str) -> Result<(String, usize), String> {
    let toks = tokenize(src).map_err(|e| format!("a fonte não lexa: {e:?}"))?;
    let prog = ayize_parser::Parser::new(toks)
        .parse_script()
        .map_err(|e| format!("a fonte não parseia: {}", e.msg))?;
    let edits: Vec<Edit> = ayize_sema::check_train(&prog)
        .into_iter()
        .filter(|d| d.code == "W0030")
        .filter_map(|d| Some((d.span_start?, d.span_end?)))
        .filter(|&(a, b)| src.get(a..b) == Some("finetune"))
        .map(|(start, end)| Edit { start, end, text: "train".into() })
        .collect();
    let n = edits.len();
    if n == 0 {
        return Ok((src.to_string(), 0));
    }
    Ok((apply(src, edits)?, n))
}

/// Acrescenta `return nil` a cada corpo que devolvia `nil` e passou a devolver o valor da chamada em que
/// acaba (AEP-0056). O programa fica a fazer o que fazia antes. Só a pedido (`--return-nil`): num programa
/// já escrito com a regra nova, tirava o valor a quem o quer.
pub fn return_nil(src: &str) -> Result<(String, usize), String> {
    let toks = tokenize(src).map_err(|e| format!("a fonte não lexa: {e:?}"))?;
    let mut parser = ayize_parser::Parser::new(toks);
    parser.parse_script().map_err(|e| format!("a fonte não parseia: {}", e.msg))?;
    let ends = parser.implied_values();
    let n = ends.len();
    if n == 0 {
        return Ok((src.to_string(), 0));
    }
    let edits = ends.into_iter().map(|s| {
        let line = src[..s.start].rfind('\n').map_or(0, |i| i + 1);
        let indent = &src[line..s.start];
        // Um passo sozinho na linha dá outra linha; um corpo escrito numa só continua numa só.
        let text = if indent.trim().is_empty() { format!("\n{indent}return nil") } else { "  return nil".into() };
        Edit { start: s.end, end: s.end, text }
    });
    Ok((apply(src, edits.collect())?, n))
}

/// Aplica os edits (disjuntos) e exige que o resultado volte a parsear.
fn apply(src: &str, mut edits: Vec<Edit>) -> Result<String, String> {
    // Da direita para a esquerda, para não invalidar offsets.
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut out = src.to_string();
    for e in &edits {
        out.replace_range(e.start..e.end, &e.text);
    }
    let new_toks = tokenize(&out)
        .map_err(|e| format!("resultado não lexa (fix abortado, ficheiro intacto): {e:?}"))?;
    ayize_parser::Parser::new(new_toks)
        .parse_script()
        .map_err(|e| format!("resultado não parseia (fix abortado, ficheiro intacto): {e:?}"))?;
    Ok(out)
}

/// Planeia os edits para um `type` que começa no token `kw_idx` (`Token::Type`).
/// Devolve os edits e o índice do token a seguir ao `}` de fecho.
fn plan_type_decl(
    src: &str,
    toks: &[(Token, ayize_lexer::Span)],
    kw_idx: usize,
) -> Result<(Vec<Edit>, usize), String> {
    let kw_span = toks[kw_idx].1.clone();

    // Nome do tipo.
    let name_idx = kw_idx + 1;
    let (name, name_span) = match toks.get(name_idx) {
        Some((Token::Ident(s), sp)) => (s.clone(), sp.clone()),
        _ => return Err("`type` sem nome — fonte inválida".into()),
    };

    // Contratos opcionais: `: C1, C2 ...` até ao `{`.
    let mut contracts: Vec<String> = Vec::new();
    let mut j = name_idx + 1;
    let has_colon = matches!(toks.get(j), Some((Token::Colon, _)));
    if has_colon {
        j += 1;
        while let Some((Token::Ident(c), _)) = toks.get(j) {
            contracts.push(c.clone());
            j += 1;
            if matches!(toks.get(j), Some((Token::Comma, _))) {
                j += 1;
                continue;
            }
            break;
        }
    }

    // `{` de abertura do corpo.
    let open_idx = j;
    let open_span = match toks.get(open_idx) {
        Some((Token::LBrace, sp)) => sp.clone(),
        _ => return Err(format!("`type {name}` sem `{{` de corpo — fonte inválida")),
    };

    // Percorre o corpo a contar chavetas; localiza o 1.º `fn` de nível 1 e o `}` final.
    let mut depth: i32 = 1;
    let mut first_fn_idx: Option<usize> = None;
    let mut close_idx: Option<usize> = None;
    let mut k = open_idx + 1;
    while k < toks.len() {
        match &toks[k].0 {
            Token::LBrace => depth += 1,
            Token::RBrace => {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(k);
                    break;
                }
            }
            Token::Fn if depth == 1 && first_fn_idx.is_none() => first_fn_idx = Some(k),
            _ => {}
        }
        k += 1;
    }
    let close_idx = close_idx.ok_or_else(|| format!("`type {name}` sem `}}` de fecho"))?;
    let close_span = toks[close_idx].1.clone();

    let mut edits = Vec::new();

    // 1) `type` → `struct`.
    edits.push(Edit { start: kw_span.start, end: kw_span.end, text: "struct".into() });

    // 2) Colapsa ` : C1, C2 ` (entre o nome e o `{`) num único espaço.
    if has_colon {
        edits.push(Edit { start: name_span.end, end: open_span.start, text: " ".into() });
    }

    // 3) Se houver métodos: fecha o struct e abre o `impl` mesmo antes do 1.º método.
    if let Some(fn_idx) = first_fn_idx {
        // Inclui doc-comments (`///`) imediatamente anteriores ao `fn`.
        let mut first_tok = fn_idx;
        while first_tok > open_idx + 1
            && matches!(toks[first_tok - 1].0, Token::DocComment(_))
        {
            first_tok -= 1;
        }
        // Recua até ao início da linha (coluna 0), por cima da indentação.
        let mut split = toks[first_tok].1.start;
        let bytes = src.as_bytes();
        while split > 0 && (bytes[split - 1] == b' ' || bytes[split - 1] == b'\t') {
            split -= 1;
        }
        // Se não há campos (só métodos), o único conteúdo entre `{` e o 1.º método é
        // whitespace: colapsa-o para que o `struct` fique `struct Name {}` numa só linha,
        // em vez de chavetas vazias em duas linhas. Com campos, insere-se sem os tocar.
        let has_fields = first_tok > open_idx + 1;
        let start = if has_fields { split } else { open_span.end };
        edits.push(Edit {
            start,
            end: split,
            text: format!("}}\n\nimpl {name} {{\n"),
        });
        // O `}` original (close_span) passa a fechar o bloco `impl`.
    }

    // 4) Um `impl C for N {}` vazio por cada contrato declarado.
    if !contracts.is_empty() {
        let mut appended = String::new();
        for c in &contracts {
            appended.push_str(&format!("\n\nimpl {c} for {name} {{}}"));
        }
        edits.push(Edit {
            start: close_span.end,
            end: close_span.end,
            text: appended,
        });
    }

    Ok((edits, close_idx + 1))
}

/// Diff unificado simples (baseado em LCS por linhas) — para o `--check`.
pub fn diff_lines(old: &str, new: &str, path: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // LCS por programação dinâmica (ficheiros pequenos).
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = format!("--- {path}\n+++ {path} (fixed)\n");
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push_str(&format!("  {}\n", a[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push_str(&format!("- {}\n", a[i]));
            i += 1;
        } else {
            out.push_str(&format!("+ {}\n", b[j]));
            j += 1;
        }
    }
    while i < n {
        out.push_str(&format!("- {}\n", a[i]));
        i += 1;
    }
    while j < m {
        out.push_str(&format!("+ {}\n", b[j]));
        j += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_nil_guarda_o_que_a_funcao_devolvia() {
        let src = "fn f(g) -> ?int {\n    g()\n}\nfn h(g) -> int { g() }\nfn s(g) { g() }\nfn main() {\n    \
                   let a = fn(x) { h(x) }\n    let b = fn(x) { print(x) }\n    let c = fn(x) => h(x)\n    \
                   let d = fn(x) {\n        if x { h(x) } else { s(x) }  // fim\n    }\n}\n";
        let (out, n) = return_nil(src).unwrap();
        assert_eq!(n, 3);
        assert!(out.contains("    g()\n    return nil\n}"), "{out}");
        assert!(out.contains("fn(x) { h(x)  return nil }"), "{out}");
        assert!(out.contains("else { s(x) }\n        return nil  // fim\n"), "{out}");
        assert_eq!(return_nil(&out).unwrap(), (out.clone(), 0));
    }

    fn runs_and_parses(src: &str) {
        let toks = tokenize(src).expect("lexa");
        ayize_parser::Parser::new(toks).parse_script().expect("parseia");
    }

    #[test]
    fn finetune_passa_a_train_e_mais_nada_muda() {
        let src = "import gpt\n// finetune fica no comentário\nlet m = gpt.new(8, 8, 8, 16, 2, 7)\n\
                   let r = finetune  m { // aqui também: finetune\n    data: [1, 2],   epochs: 3 }\n\
                   let s = m.finetune(data: [1, 2], epochs: 3)\n\
                   print(\"finetune ${(finetune m { data: [1, 2], steps: 1 }).loss}\")\n";
        let (out, n) = rewrite_finetune(src).unwrap();
        assert_eq!(n, 2);
        let esperado = src.replace("finetune  m", "train  m").replace("(finetune m", "(train m");
        assert_eq!(out, esperado);
        assert_eq!(rewrite_finetune(&out).unwrap(), (out.clone(), 0));
    }

    #[test]
    fn record_type_com_metodo() {
        let src = "type Conta {\n    saldo: int\n    fn dep(self, x: int) -> int { self.saldo = self.saldo + x  return self.saldo }\n}\n";
        let (out, n) = rewrite_source(src).unwrap();
        assert_eq!(n, 1);
        assert!(out.contains("struct Conta {"), "veio:\n{out}");
        assert!(out.contains("impl Conta {"), "veio:\n{out}");
        assert!(!out.contains("type Conta"), "veio:\n{out}");
        // o corpo do método fica intacto
        assert!(out.contains("fn dep(self, x: int) -> int { self.saldo = self.saldo + x  return self.saldo }"));
        runs_and_parses(&out);
    }

    #[test]
    fn record_type_so_campos() {
        let src = "type Ponto {\n    x: int\n    y: int\n}\n";
        let (out, n) = rewrite_source(src).unwrap();
        assert_eq!(n, 1);
        assert!(out.contains("struct Ponto {"), "veio:\n{out}");
        assert!(!out.contains("impl"), "sem métodos → sem impl:\n{out}");
        runs_and_parses(&out);
    }

    #[test]
    fn type_com_contratos() {
        let src = "type Conta : Drawable, Serializable {\n    saldo: int\n    fn r(self) -> int { return self.saldo }\n}\n";
        let (out, n) = rewrite_source(src).unwrap();
        assert_eq!(n, 1);
        assert!(out.contains("struct Conta {"), "veio:\n{out}");
        assert!(out.contains("impl Conta {"), "veio:\n{out}");
        assert!(out.contains("impl Drawable for Conta {}"), "veio:\n{out}");
        assert!(out.contains("impl Serializable for Conta {}"), "veio:\n{out}");
        runs_and_parses(&out);
    }

    #[test]
    fn sem_type_e_no_op() {
        let src = "struct Ponto { x: int }\nfn main() { print(1) }\n";
        let (out, n) = rewrite_source(src).unwrap();
        assert_eq!(n, 0);
        assert_eq!(out, src);
    }

    #[test]
    fn preserva_doc_comment_do_metodo() {
        let src = "type C {\n    v: int\n    /// devolve v\n    fn get(self) -> int { return self.v }\n}\n";
        let (out, _) = rewrite_source(src).unwrap();
        assert!(out.contains("/// devolve v"), "doc preservado:\n{out}");
        // o doc fica DENTRO do impl (antes do fn)
        let impl_pos = out.find("impl C {").unwrap();
        let doc_pos = out.find("/// devolve v").unwrap();
        assert!(doc_pos > impl_pos, "doc dentro do impl:\n{out}");
        runs_and_parses(&out);
    }

    #[test]
    fn multiplos_types() {
        let src = "type A {\n    x: int\n    fn f(self) -> int { return self.x }\n}\ntype B {\n    y: int\n}\n";
        let (out, n) = rewrite_source(src).unwrap();
        assert_eq!(n, 2);
        assert!(out.contains("struct A {") && out.contains("impl A {"));
        assert!(out.contains("struct B {"));
        runs_and_parses(&out);
    }
}
