// Consultas que um leitor faz de facto, contra a documentação verdadeira.
// Corre com: node --test ayize-lang/crates/ayize-cli/doc/search.test.js
const { test } = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { build, highlight } = require("./search.js");

const html = fs.readFileSync(path.join(__dirname, "index.html"), "utf8");
const pages = [...html.matchAll(/<section class="page" id="([^"]+)">([\s\S]*?)<\/section>/g)].map(([, id, body]) => ({
  id, html: body,
  name: (new RegExp(`<a href="#${id}">([^<]+)</a>`).exec(html) || [, id])[1],
}));
const index = build(pages);
const ids = q => index.search(q).results.map(r => r.id);
const pageOf = id => (pages.find(p => p.id === id || p.html.includes(`id="${id}"`)) || pages.find(p => id.startsWith(p.id + "-r")) || {}).id;

// [consulta, páginas aceitáveis, até que posição]
const CASES = [
  ["http.serve", ["http"], 3],
  ["E0502", ["error-codes", "erros-explicados", "a-listas"], 3],
  ["index 3 out of range: the list has 3 elements", ["a-listas", "erros-explicados"], 3],
  ["[E0553] key `pêra` not found in map", ["a-mapas"], 3],
  ["canais", ["conc", "a-tarefas", "f-tarefas"], 3],
  ["defer", ["palavras", "flow", "fn", "keywords"], 3],
  ["como ler um ficheiro", ["r-ficheiros", "fs"], 5],
  ["overflow", ["ops", "types", "error-codes", "f-dados", "semantica"], 5],
  ["pad_start", ["m-string"], 1],
  ["flat_map", ["m-lista"], 2],
  ["merge", ["m-mapa"], 3],
  ["glossário", ["glossario", "palavras"], 2],
];
for (const [q, want, top] of CASES) {
  test(`«${q}» encontra ${want.join(" ou ")} nos primeiros ${top}`, () => {
    const got = ids(q).slice(0, top).map(pageOf);
    assert.ok(got.some(p => want.includes(p)), `veio ${JSON.stringify(got)}`);
  });
}

test("procura no texto e no código, não só nos títulos", () => {
  // Só existe no corpo de uma página.
  assert.ok(index.search("curl --proto").results.length > 0);
});
test("acentos e maiúsculas não contam", () => assert.deepEqual(ids("FUNÇÕES"), ids("funcoes")));
test("tolera um erro de escrita, e diz que corrigiu", () => {
  const r = index.search("tokenzier");
  assert.ok(r.fixed);
  assert.ok(r.results.slice(0, 3).some(x => pageOf(x.id) === "tokenizer"));
});
test("entre aspas exige a frase exacta", () => {
  for (const r of index.search('"erros como valores"').results) {
    assert.match((r.title + pages.find(p => p.id === pageOf(r.id)).html).toLowerCase(), /erros como valores/);
  }
  assert.equal(index.search('"valores como erros zzz"').results.length, 0);
});
test("o que não existe não dá resultados", () => assert.equal(index.search("xyzzyqwv").results.length, 0));
test("cada resultado aponta para uma âncora da página", () => {
  for (const q of ["list", "erro", "train"]) for (const id of ids(q)) assert.ok(pageOf(id), id);
});
test("o realce não altera o texto", () => {
  const parts = highlight("Função f(x)", ["funcao"]);
  assert.deepEqual(parts, [["Função", true], [" f(x)", false]]);
});
