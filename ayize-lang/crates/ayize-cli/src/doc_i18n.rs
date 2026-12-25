//! A documentação noutros idiomas, composta a partir da portuguesa.
//!
//! PORQUÊ compor: uma cópia traduzida de `index.html` duplicava a navegação, os exemplos e as saídas, e
//! cada cópia envelhecia à sua maneira. Aqui um idioma são dois ficheiros em `doc/<idioma>/`:
//! - `ui.tsv`: o texto fora das páginas (menus, botões, `data-nota`), `português<TAB>tradução`,
//!   ou só o texto quando é igual nos dois;
//! - `pages.html`: as páginas já traduzidas. `<pre data-n="2"></pre>` é o 2.º bloco de código da página
//!   original, por isso o código e a saída são sempre os que `doc_examples` corre. Só um esquema
//!   (`data-file="esquema"`) tem texto próprio, em `<pre data-file="diagram" data-n="2">`: é explicação.
//!
//! Uma página por traduzir aparece em português, com um aviso. `data-src` guarda a impressão digital da
//! página original quando foi traduzida: se ela mudar, a tradução passa a dizer que pode estar atrasada.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Um idioma além do português. Acrescentar outro é acrescentar uma entrada e os seus dois ficheiros.
pub struct Lang {
    pub code: &'static str,
    ui: &'static str,
    pages: &'static str,
    missing: &'static str,
    stale: &'static str,
    page: OnceLock<String>,
}

pub static LANGS: [Lang; 1] = [Lang {
    code: "en",
    ui: include_str!("../doc/en/ui.tsv"),
    pages: include_str!("../doc/en/pages.html"),
    missing: "This page has not been translated yet. You are reading the Portuguese original.",
    stale: "The Portuguese original changed after this translation, so details may be out of date.",
    page: OnceLock::new(),
}];

const OPEN: &str = "<section class=\"page\" id=\"";

/// `(id, abertura, corpo)` de cada página, por ordem, com o intervalo que ocupa em `html`.
fn sections(html: &str) -> Vec<(&str, &str, &str, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = html[from..].find(OPEN).map(|i| from + i) {
        let Some(gt) = html[i..].find('>').map(|g| i + g + 1) else { break };
        let Some(end) = html[gt..].find("</section>").map(|e| gt + e) else { break };
        let id = html[i + OPEN.len()..gt].split('"').next().unwrap_or("");
        from = end + "</section>".len();
        out.push((id, &html[i..gt], &html[gt..end], i..from));
    }
    out
}

/// FNV-1a: só serve para notar mudanças, e é igual em todas as plataformas.
fn fingerprint(s: &str) -> String {
    let h = s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

fn blocks(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some((_, r)) = rest.split_once("<pre") {
        let start = body.len() - r.len() - "<pre".len();
        let Some(e) = r.find("</pre>") else { break };
        let end = start + "<pre".len() + e + "</pre>".len();
        out.push(&body[start..end]);
        rest = &body[end..];
    }
    out
}

const ATTRS: [&str; 5] = ["aria-label=\"", "placeholder=\"", "content=\"", "title=\"", "data-nota=\""];

/// Troca os textos entre marcas e os atributos visíveis de `html`. O que não está em `ui` vai a `missing`.
fn translate(html: &str, ui: &HashMap<&str, &str>, missing: &mut Vec<String>) -> String {
    let mut look = |s: &str| -> String {
        let t = s.trim();
        if !t.chars().any(char::is_alphabetic) {
            return s.to_string();
        }
        match ui.get(t) {
            Some(new) => s.replacen(t, new, 1),
            None => {
                missing.push(t.to_string());
                s.to_string()
            }
        }
    };
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&look(&rest[..lt]));
        rest = &rest[lt..];
        // Um script passa inteiro: não é texto.
        let end = if rest.starts_with("<script") { rest.find("</script>").map(|e| e + 9) } else { rest.find('>').map(|e| e + 1) };
        let end = end.unwrap_or(rest.len());
        out.push_str(&attributes(&rest[..end], &mut look));
        rest = &rest[end..];
    }
    out.push_str(&look(rest));
    out
}

fn attributes(tag: &str, look: &mut dyn FnMut(&str) -> String) -> String {
    let mut out = tag.to_string();
    if tag.starts_with("<script") || tag.contains("name=\"viewport\"") {
        return out;
    }
    for a in ATTRS {
        if let Some((before, after)) = out.split_once(a) {
            if let Some((value, tail)) = after.split_once('"') {
                out = format!("{before}{a}{}\"{tail}", look(value));
            }
        }
    }
    out
}

/// A página composta, e os textos que faltam em `ui.tsv`.
fn compose(source: &str, lang: &Lang) -> (String, Vec<String>) {
    let ui: HashMap<&str, &str> = lang.ui.lines().map(|l| l.split_once('\t').unwrap_or((l, l))).collect();
    let done: HashMap<&str, (&str, &str)> = sections(lang.pages).into_iter().map(|(id, open, body, _)| (id, (open, body))).collect();
    let (mut html, mut missing, mut from) = (String::with_capacity(source.len()), Vec::new(), 0);
    for (id, open, body, range) in sections(source) {
        html.push_str(&translate(&source[from..range.start], &ui, &mut missing));
        from = range.end;
        match done.get(id) {
            Some((mark, text)) => {
                html.push_str(open);
                if !mark.contains(&fingerprint(body)) {
                    html.push_str(&format!("<p class=\"note warn\">{}</p>", lang.stale));
                }
                let mut text = text.to_string();
                for (n, block) in blocks(body).into_iter().enumerate() {
                    let gt = block.find('>').map_or(block.len(), |g| g + 1);
                    let tag = attributes(&block[..gt], &mut |s| {
                        ui.get(s).map_or_else(
                            || {
                                missing.push(s.to_string());
                                s.to_string()
                            },
                            |t| t.to_string(),
                        )
                    });
                    text = text.replace(&format!("<pre data-n=\"{}\"></pre>", n + 1), &format!("{tag}{}", &block[gt..]));
                }
                html.push_str(&text);
            }
            None => {
                html.push_str(&open.replace('>', " lang=\"pt\">"));
                html.push_str(&format!("<p class=\"note warn\" lang=\"{}\">{}</p>", lang.code, lang.missing));
                html.push_str(body);
            }
        }
        html.push_str("</section>");
    }
    html.push_str(&translate(&source[from..], &ui, &mut missing));
    let html = html
        .replacen("<html lang=\"pt\">", &format!("<html lang=\"{}\">", lang.code), 1)
        .replacen("href=\"doc.css\"", "href=\"../doc.css\"", 1)
        .replacen("src=\"search.js\"", "src=\"../search.js\"", 1)
        .replacen("src=\"doc.js\"", "src=\"../doc.js\"", 1)
        .replacen("hreflang=\"pt\" href=\"./\"", "hreflang=\"pt\" href=\"../\"", 1)
        .replacen(&format!("hreflang=\"{0}\" href=\"{0}/\"", lang.code), &format!("hreflang=\"{}\" href=\"./\"", lang.code), 1);
    (html, missing)
}

/// A documentação em `code`, ou `None` se o idioma não existe.
pub fn page(source: &str, code: &str) -> Option<&'static str> {
    let lang = LANGS.iter().find(|l| l.code == code)?;
    Some(lang.page.get_or_init(|| compose(source, lang).0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    const SOURCE: &str = include_str!("../doc/index.html");

    fn ids(s: &str) -> BTreeSet<&str> {
        s.split(" id=\"").skip(1).filter_map(|r| r.split('"').next()).collect()
    }

    #[test]
    fn o_texto_fora_das_paginas_esta_todo_traduzido() {
        for l in &LANGS {
            let missing: BTreeSet<String> = compose(SOURCE, l).1.into_iter().collect();
            assert!(missing.is_empty(), "{}: falta em ui.tsv: {missing:#?}", l.code);
        }
    }

    /// As ligações, a pesquisa e a troca de idioma contam com as mesmas âncoras nos dois lados.
    #[test]
    fn cada_traducao_tem_as_ancoras_e_o_codigo_do_original() {
        for l in &LANGS {
            let originals: HashMap<&str, &str> = sections(SOURCE).into_iter().map(|(id, _, b, _)| (id, b)).collect();
            for (id, _, body, _) in sections(l.pages) {
                let original = originals.get(id).unwrap_or_else(|| panic!("{}: a página #{id} não existe", l.code));
                assert_eq!(ids(body), ids(original), "{}: âncoras de #{id}", l.code);
                for (n, block) in (1..).zip(blocks(original)) {
                    let mark = if block.starts_with("<pre data-file=\"esquema\"") {
                        format!("<pre data-file=\"diagram\" data-n=\"{n}\">")
                    } else {
                        format!("<pre data-n=\"{n}\"></pre>")
                    };
                    let uses = body.matches(&mark).count();
                    assert_eq!(uses, 1, "{}: #{id} usa o bloco {n} {uses} vezes", l.code);
                }
                assert_eq!(body.matches("<pre").count(), blocks(original).len(), "{}: #{id} tem código próprio", l.code);
            }
            let html = compose(SOURCE, l).0;
            assert_eq!(sections(&html).len(), originals.len());
            for a in html.split("href=\"#").skip(1).filter_map(|r| r.split('"').next()) {
                assert!(html.contains(&format!("id=\"{a}\"")), "{}: #{a} não existe", l.code);
            }
        }
    }

    /// `docs/I18N-COVERAGE.md`. Com `AYIZE_DOC_BLESS=1` reescreve-o e preenche os `data-src=""`: esvazia o de
    /// uma página só depois de rever a tradução.
    #[test]
    fn o_relatorio_de_traducoes_esta_em_dia() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bless = std::env::var_os("AYIZE_DOC_BLESS").is_some();
        let mut out = String::from(
            "# Cobertura das traduções\n\n> Gerado por `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli doc_i18n`. Não editar à mão.\n\n\
             A origem é o português. Uma tradução está atrasada quando a página original mudou depois dela.\n",
        );
        for l in &LANGS {
            let source: Vec<(&str, String)> = sections(SOURCE).into_iter().map(|(id, _, b, _)| (id, fingerprint(b))).collect();
            let mut text = l.pages.to_string();
            if bless {
                for (id, print) in &source {
                    text = text.replace(&format!("{OPEN}{id}\" data-src=\"\">"), &format!("{OPEN}{id}\" data-src=\"{print}\">"));
                }
                std::fs::write(root.join("doc").join(l.code).join("pages.html"), &text).expect("gravar as páginas");
            }
            let done: HashMap<&str, &str> = sections(&text).into_iter().map(|(id, open, _, _)| (id, open)).collect();
            let stale: Vec<String> = source
                .iter()
                .filter(|(id, print)| done.get(id).is_some_and(|open| !open.contains(print.as_str())))
                .map(|(id, _)| format!("`{id}`"))
                .collect();
            let todo: Vec<String> = source.iter().filter(|(id, _)| !done.contains_key(id)).map(|(id, _)| format!("`{id}`")).collect();
            out.push_str(&format!(
                "\n## {}\n\n- Traduzidas: {} de {}\n- Atrasadas: {}\n- Por traduzir: {}\n",
                l.code,
                done.len(),
                source.len(),
                if stale.is_empty() { "nenhuma".to_string() } else { stale.join(", ") },
                if todo.is_empty() { "nenhuma".to_string() } else { todo.join(", ") },
            ));
        }
        let path = root.join("../../../docs/I18N-COVERAGE.md");
        if bless {
            std::fs::write(path, out).expect("gravar o relatório");
        } else {
            let now = std::fs::read_to_string(path).unwrap_or_default().replace("\r\n", "\n");
            assert!(now == out, "docs/I18N-COVERAGE.md está desactualizado: corre com AYIZE_DOC_BLESS=1");
        }
    }
}
