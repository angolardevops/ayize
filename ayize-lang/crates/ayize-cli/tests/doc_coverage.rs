//! O que a linguagem tem, comparado com o que a documentação explica.
//!
//! A lista do que existe sai do código (o catálogo dos módulos, a tabela de aridade dos métodos, os
//! códigos de erro), nunca de uma lista escrita à mão. O resultado é `docs/DOC-COVERAGE.md`:
//! `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli --test doc_coverage` reescreve-o.
//!
//! Uma função nova sem documentação faz falhar o teste. As que já faltavam estão em
//! `por-documentar.txt`, que só pode encolher: documentar uma obriga a tirá-la de lá.

use ayize_interp::modules::{load_module, MODULE_NAMES};
use ayize_interp::value::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn raiz() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ler(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.as_ref().display())).replace("\r\n", "\n")
}

fn html() -> String {
    ler(Path::new(env!("CARGO_MANIFEST_DIR")).join("doc/index.html"))
}

fn sem_marcas(s: &str) -> String {
    let mut out = String::new();
    let mut dentro = false;
    for c in s.chars() {
        match c {
            '<' => dentro = true,
            '>' if dentro => dentro = false,
            c if !dentro => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

fn seccao<'a>(html: &'a str, id: &str) -> &'a str {
    let Some(i) = html.find(&format!("<section class=\"page\" id=\"{id}\">")) else { return "" };
    &html[i..i + html[i..].find("</section>").expect("fim da página")]
}

/// `(texto dos <code> soltos, código dos exemplos que `doc_examples` corre)`.
fn codigos(html: &str) -> (Vec<String>, String) {
    let (mut soltos, mut corridos) = (Vec::new(), String::new());
    // Uma célula `linalg.zeros(…) · ones(…)` documenta as duas.
    soltos.extend(html.split("<td>").skip(1).filter_map(|s| s.split("</td>").next()).map(sem_marcas));
    let mut resto = html;
    while let Some(i) = resto.find("<code") {
        let antes = &resto[..i];
        let abre = i + resto[i..].find('>').expect("fim da tag") + 1;
        let fim = abre + resto[abre..].find("</code>").expect("fim do código");
        let texto = sem_marcas(&resto[abre..fim]);
        match antes.rfind("<pre").filter(|p| antes[*p..].find('>') == Some(antes.len() - p - 1)) {
            Some(p) => {
                let (pre, lingua) = (&antes[p..], &resto[i..abre]);
                let az = !lingua.contains("class=") || lingua.contains("class=\"az\"");
                let corre = !pre.contains("data-nota=") || pre.contains("data-doc=") || pre.contains("data-args=");
                if az && corre {
                    corridos.push_str(&texto);
                    corridos.push('\n');
                }
            }
            None => soltos.push(texto),
        }
        resto = &resto[fim..];
    }
    (soltos, corridos)
}

/// `nome` aparece em `s` como palavra inteira?
fn palavra(s: &str, nome: &str) -> bool {
    let de_nome = |c: char| c.is_alphanumeric() || c == '_';
    s.match_indices(nome).any(|(i, _)| {
        !s[..i].chars().next_back().is_some_and(de_nome) && !s[i + nome.len()..].chars().next().is_some_and(de_nome)
    })
}

struct Item {
    nome: String,
    documentado: bool,
    corrido: bool,
}

/// `(módulo, funções)` da stdlib, lido dos módulos que um `import` carrega.
fn catalogo() -> BTreeMap<String, BTreeSet<String>> {
    let funcoes = |nome: &str| match load_module(nome) {
        // As constantes de texto (os tipos `ffi.i32`, …) não são funções.
        Some(Value::Module { items, .. }) => {
            items.iter().filter(|(_, v)| !matches!(v, Value::Str(_))).map(|(k, _)| k.clone()).collect()
        }
        _ => panic!("`{nome}` está em MODULE_NAMES e não carrega"),
    };
    MODULE_NAMES.iter().map(|m| (m.to_string(), funcoes(m))).collect()
}

fn modulos(html: &str) -> BTreeMap<String, Vec<Item>> {
    let (soltos, corridos) = codigos(html);
    let catalogo = catalogo();
    assert!(catalogo.len() > 60, "só {} módulos no catálogo", catalogo.len());
    catalogo
        .into_iter()
        .map(|(m, funcs)| {
            let prefixo = format!("{m}.");
            // `math.sin / cos / tan` documenta as três.
            let do_modulo: Vec<&String> = soltos.iter().filter(|c| palavra(c, &m) && c.contains(&prefixo)).collect();
            let itens = funcs
                .into_iter()
                .map(|f| {
                    let inteiro = format!("{m}.{f}");
                    let corrido = palavra(&corridos, &inteiro);
                    let documentado = do_modulo.iter().any(|c| palavra(c, &f));
                    Item { nome: inteiro, documentado, corrido }
                })
                .collect();
            (m, itens)
        })
        .collect()
}

/// Os métodos de cada tipo nativo, lidos da tabela de aridade do interpretador.
fn metodos(html: &str) -> BTreeMap<String, Vec<Item>> {
    let tabela = include_str!("../../ayize-interp/src/arity.rs");
    let paginas =
        [("list", "m-lista"), ("string", "m-string"), ("map", "m-mapa"), ("set", "m-conjunto"), ("decimal", "m-decimal"), ("iter", "iter"), ("tensor", "linalg")];
    paginas
        .iter()
        .map(|(tipo, pagina)| {
            let corpo = tabela.split_once(&format!("fn {tipo}(")).unwrap_or_else(|| panic!("falta `{tipo}` em arity.rs")).1;
            let corpo = &corpo[..corpo.find("\n}\n").expect("fim da função")];
            let mut nomes: BTreeSet<&str> = corpo.split('"').skip(1).step_by(2).collect();
            if pagina.starts_with("m-") && *tipo != "decimal" {
                nomes.insert("len"); // comum a todos os que têm elementos, e por isso fora da tabela
            }
            let sec = seccao(html, pagina);
            let (soltos, corridos) = codigos(sec);
            let itens = nomes
                .into_iter()
                .map(|m| {
                    let documentado = if pagina.starts_with("m-") {
                        sec.contains(&format!("id=\"{pagina}-{m}\""))
                    } else {
                        soltos.iter().any(|c| palavra(c, m))
                    };
                    Item { nome: format!("{tipo}.{m}()"), documentado, corrido: corridos.contains(&format!(".{m}(")) }
                })
                .collect();
            (tipo.to_string(), itens)
        })
        .collect()
}

/// Os códigos `E0nnn`/`W0nnn` que o código emite, e se `docs/ERRORS.md` os explica.
fn codigos_de_erro() -> Vec<Item> {
    fn varre(dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).expect("pasta").flatten() {
            let p = e.path();
            if p.is_dir() {
                varre(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                // Um código citado só num comentário (os retirados, por exemplo) não é emitido.
                let s: String = ler(&p).lines().filter(|l| !l.trim_start().starts_with("//")).fold(String::new(), |a, l| a + l + "\n");
                for (i, _) in s.match_indices("E0").chain(s.match_indices("W0")) {
                    let cod: String = s[i..].chars().take(5).collect();
                    let depois = s[i..].chars().nth(5);
                    let certo = cod.len() == 5 && cod[1..].bytes().all(|b| b.is_ascii_digit());
                    let antes = s[..i].chars().next_back();
                    let solto = |c: Option<char>| !c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                    if certo && solto(antes) && solto(depois) {
                        out.insert(cod);
                    }
                }
            }
        }
    }
    let mut cods = BTreeSet::new();
    for e in std::fs::read_dir(raiz().join("crates")).expect("crates").flatten() {
        varre(&e.path().join("src"), &mut cods);
    }
    let (erros, html) = (ler(raiz().join("../docs/ERRORS.md")), html());
    let corridos = saidas(&html);
    // `E0590`–`E0599` explica a família toda.
    let familias: Vec<(&str, &str)> =
        erros.match_indices("`–`").filter_map(|(i, m)| Some((erros.get(i - 5..i)?, erros.get(i + m.len()..i + m.len() + 5)?))).collect();
    // "E03xx–E05xx" descreve a numeração e não explica nenhum código.
    let numero = |c: &str| c[1..].bytes().all(|b| b.is_ascii_digit());
    let explicado = |c: &str| erros.contains(c) || familias.iter().any(|(de, ate)| numero(de) && *de <= c && c <= *ate);
    cods.into_iter()
        .map(|c| Item { documentado: explicado(&c), corrido: corridos.contains(&c), nome: c })
        .collect()
}

/// As saídas que a página mostra: `doc_examples` compara cada uma com a que a Ayize dá.
fn saidas(html: &str) -> String {
    let blocos = html.split("<pre class=\"out").skip(1).filter_map(|s| s.split("</pre>").next());
    blocos.collect::<Vec<_>>().join("\n")
}

fn estado(i: &Item) -> &'static str {
    match (i.documentado, i.corrido) {
        (true, true) => "verificado",
        (true, false) => "sem exemplo executado",
        (false, true) => "só em exemplo",
        (false, false) => "por documentar",
    }
}

fn matriz(grupos: &[(&str, BTreeMap<String, Vec<Item>>)]) -> String {
    let mut out = String::from(
        "# Cobertura da documentação\n\n\
         > Gerado por `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli --test doc_coverage`. Não editar à mão.\n\n\
         A lista do que existe sai do código. **Documentado**: tem a sua entrada na documentação. **Executado**:\n\
         aparece num exemplo que `doc_examples` corre em cada `cargo test`. Verificado é ter as duas coisas; não diz\n\
         que a explicação é boa, nem que todos os casos limite estão cobertos.\n\n\
         | Componente | Implementado | Documentado | Executado | Verificado |\n|---|---:|---:|---:|---:|\n",
    );
    for (titulo, g) in grupos {
        let todos: Vec<&Item> = g.values().flatten().collect();
        let conta = |f: &dyn Fn(&Item) -> bool| todos.iter().filter(|i| f(i)).count();
        let _ = writeln!(
            out,
            "| {titulo} | {} | {} | {} | {} |",
            todos.len(),
            conta(&|i| i.documentado),
            conta(&|i| i.corrido),
            conta(&|i| i.documentado && i.corrido)
        );
    }
    for (titulo, g) in grupos {
        let _ = write!(out, "\n## {titulo}\n\n| Componente | Verificados | O que falta |\n|---|---:|---|\n");
        for (nome, itens) in g {
            let certos = itens.iter().filter(|i| i.documentado && i.corrido).count();
            let mut falta: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for i in itens.iter().filter(|i| !(i.documentado && i.corrido)) {
                falta.entry(estado(i)).or_default().push(format!("`{}`", i.nome));
            }
            let falta: Vec<String> = falta.iter().map(|(e, ns)| format!("**{e}:** {}", ns.join(", "))).collect();
            let _ = writeln!(out, "| `{nome}` | {certos}/{} | {} |", itens.len(), falta.join("<br>"));
        }
    }
    out
}

#[test]
fn a_documentacao_acompanha_o_codigo() {
    let html = html();
    let erros = codigos_de_erro();
    assert!(erros.len() > 100, "só {} códigos de erro", erros.len());
    let familia = |i: &Item| if i.nome.starts_with('W') { "W0xxx".to_string() } else { format!("{}xx", &i.nome[..3]) };
    let mut por_familia: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for i in erros {
        por_familia.entry(familia(&i)).or_default().push(i);
    }
    let grupos = [("Biblioteca padrão", modulos(&html)), ("Métodos dos tipos nativos", metodos(&html)), ("Códigos de erro", por_familia)];

    let falta: BTreeSet<String> =
        grupos.iter().flat_map(|(_, g)| g.values().flatten()).filter(|i| !i.documentado).map(|i| i.nome.clone()).collect();
    let lista = ler(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/por-documentar.txt"));
    let conhecidas: BTreeSet<String> =
        lista.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
    let novas: Vec<_> = falta.difference(&conhecidas).collect();
    let feitas: Vec<_> = conhecidas.difference(&falta).collect();
    assert!(novas.is_empty(), "existem no código e a documentação não os explica: {novas:#?}");
    assert!(feitas.is_empty(), "já documentados (ou removidos): tira-os de tests/por-documentar.txt: {feitas:#?}");

    let (caminho, nova) = (raiz().join("../docs/DOC-COVERAGE.md"), matriz(&grupos));
    if std::env::var_os("AYIZE_DOC_BLESS").is_some() {
        std::fs::write(&caminho, nova).expect("gravar a matriz");
    } else {
        assert!(ler(&caminho) == nova, "docs/DOC-COVERAGE.md está desactualizado: corre com AYIZE_DOC_BLESS=1");
    }
}

/// `<code class="shell">` apanhava a regra `.shell` da estrutura da página, e o terminal saía em duas colunas.
#[test]
fn nenhuma_lingua_de_codigo_apanha_estilos_da_pagina() {
    let css = include_str!("../doc/doc.css");
    let css: String = css.split("*/").filter_map(|s| s.split("/*").next()).collect(); // sem comentários
    let paginas = [html(), include_str!("../doc/dev.html").to_string()].concat();
    let linguas: BTreeSet<&str> = paginas.split("<code class=\"").skip(1).filter_map(|s| s.split('"').next()).collect();
    assert!(linguas.contains("shell"));
    // As classes `t-*` são do realce, e servem mesmo para isso.
    for l in linguas.into_iter().filter(|l| !l.starts_with("t-")) {
        assert!(!palavra(&css, &format!(".{l}")), "o doc.css tem uma regra `.{l}`, que apanha os blocos de código `{l}`");
    }
}

/// A página `aeps` lista todos os documentos de `docs/aep/`, com o estado que cada um declara.
#[test]
fn a_lista_de_aeps_acompanha_os_documentos() {
    let html = html();
    let pagina = seccao(&html, "aeps");
    let na_pagina: BTreeMap<u32, String> = pagina
        .split("<tr id=\"aep-")
        .skip(1)
        .map(|linha| {
            let n = linha.split('"').next().and_then(|n| n.parse().ok()).expect("número do AEP");
            let linha = linha.split("</tr>").next().unwrap_or_default();
            let estado = linha.rsplit("<td>").next().and_then(|s| s.split("</td>").next()).expect("coluna do estado");
            (n, estado.to_string())
        })
        .collect();
    let nos_documentos: BTreeMap<u32, String> = std::fs::read_dir(raiz().join("../docs/aep"))
        .expect("docs/aep")
        .flatten()
        .filter_map(|e| {
            let nome = e.file_name().into_string().ok()?;
            let n = nome.strip_prefix("AEP-")?.strip_suffix(".md")?.parse().ok()?;
            let texto = ler(e.path());
            let estado = texto.lines().find_map(|l| l.strip_prefix("Estado:")).unwrap_or_else(|| panic!("{nome} sem `Estado:`"));
            Some((n, estado.trim().to_string()))
        })
        .collect();
    assert!(nos_documentos.len() > 50, "só {} AEPs em docs/aep", nos_documentos.len());
    assert_eq!(na_pagina, nos_documentos, "a página `aeps` (esquerda) difere de docs/aep/ (direita)");
}
