// Pesquisa em todo o texto da documentação. Não toca no DOM: recebe o HTML das páginas e devolve
// resultados, para o mesmo código correr no browser e em `node --test` (search.test.js).
(root => {
  "use strict";
  const fold = s => s.normalize("NFD").replace(/[\u0300-\u036f]/g, "").toLowerCase();
  const ENT = { lt: "<", gt: ">", quot: '"', "#x27": "'", "#39": "'", nbsp: " ", amp: "&" };
  const text = html => html.replace(/<[^>]+>/g, "").replace(/&(lt|gt|quot|#x27|#39|nbsp|amp);/g, (_, e) => ENT[e]);
  const flat = s => s.replace(/\s+/g, " ").trim();
  // Palavras que uma pergunta traz e que não distinguem páginas.
  const STOP = new Set(("a o as os um uma de do da dos das no na nos nas em para por com que e ou se ao "
    + "como qual quais the of to in is an and for how").split(" "));

  // Uma entrada por página, por secção (h2/h3 com id) e por linha de tabela, que é onde vivem as
  // assinaturas. O texto de uma linha pertence só a ela, para o resultado apontar ao sítio certo.
  function entries(pages) {
    const out = [];
    for (const { id, name, html } of pages) {
      let cur = { id, title: name, page: name, kind: "página", body: "" };
      out.push(cur);
      let row = 0, last = 0;
      const re = /<(h[23])\b([^>]*)>([\s\S]*?)<\/\1>|<tr\b([^>]*)>([\s\S]*?)<\/tr>|<h1\b[^>]*>[\s\S]*?<\/h1>/g;
      for (let m; (m = re.exec(html)); last = re.lastIndex) {
        cur.body += html.slice(last, m.index) + " ";
        if (m[1]) {
          const h = /\bid="([^"]+)"/.exec(m[2]);
          if (h) out.push(cur = { id: h[1], title: flat(text(m[3])), page: name, kind: "secção", body: "" });
          else cur.body += m[3] + " ";
        } else if (m[5] !== undefined) {
          const cells = [...m[5].matchAll(/<td\b[^>]*>([\s\S]*?)<\/td>/g)].map(c => flat(text(c[1])));
          if (!cells.length) continue;
          const own = /\bid="([^"]+)"/.exec(m[4]);
          out.push({ id: own ? own[1] : `${id}-r${row}`, title: cells[0], page: name, kind: "tabela", body: cells.slice(1).join(" · ") });
          row++;
        }
      }
      cur.body += html.slice(last);
    }
    for (const e of out) {
      e.body = flat(text(e.body.replace(/<\/(?:p|li|div|pre|summary)>/g, "\n")).replace(/\^{3,}/g, "")); // sem os sublinhados das mensagens de erro
      e.t = fold(e.title);
      e.b = fold(e.body);
    }
    return out;
  }

  const WORD = /[\p{L}\p{N}_]+/gu;
  const wordsOf = s => s.match(WORD) || [];
  const edge = c => c === undefined || !/[\p{L}\p{N}_]/u.test(c);

  // 3 = palavra inteira, 2 = começo de palavra, 1 = no meio, 0 = não está.
  function hit(s, w) {
    let best = 0;
    for (let i = s.indexOf(w); i >= 0 && best < 3; i = s.indexOf(w, i + 1)) {
      const v = !edge(s[i - 1]) ? 1 : edge(s[i + w.length]) ? 3 : 2;
      if (v > best) best = v;
    }
    return best;
  }

  // Distância de edição com troca de letras vizinhas, abandonada acima de `max`.
  function distance(a, b, max) {
    if (Math.abs(a.length - b.length) > max) return max + 1;
    let p2 = [], p = Array.from({ length: b.length + 1 }, (_, i) => i);
    for (let i = 1; i <= a.length; i++) {
      const c = [i];
      for (let j = 1; j <= b.length; j++) {
        c[j] = Math.min(p[j] + 1, c[j - 1] + 1, p[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
        if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) c[j] = Math.min(c[j], p2[j - 2] + 1);
      }
      if (Math.min(...c) > max) return max + 1;
      p2 = p; p = c;
    }
    return p[b.length];
  }

  function build(pages) {
    const all = entries(pages);
    const vocab = new Map();
    for (const e of all) for (const w of new Set(wordsOf(e.t + " " + e.b))) vocab.set(w, (vocab.get(w) || 0) + 1);

    function nearest(w) {
      if (w.length < 4) return null;
      const max = w.length < 8 ? 1 : 2;
      let best = null, bd = max + 1, bn = 0;
      for (const [v, n] of vocab) {
        if (v[0] !== w[0] && v[1] !== w[1]) continue;
        const d = distance(w, v, max);
        if (d < bd || (d === bd && n > bn)) { best = v; bd = d; bn = n; }
      }
      return bd <= max ? best : null;
    }

    // "entre aspas" procura a frase tal e qual.
    function parse(q) {
      const phrases = [];
      const rest = fold(q).replace(/"([^"]+)"/g, (_, p) => { phrases.push(p.trim()); return " "; });
      let ws = rest.split(/\s+/).map(w => w.replace(/^[^\p{L}\p{N}_@|?$]+|[^\p{L}\p{N}_@|?>]+$/gu, "")).filter(Boolean);
      const useful = ws.filter(w => !STOP.has(w));
      if (useful.length) ws = useful;
      return { phrases, words: [...new Set(ws)].slice(0, 16) };
    }

    function search(q, limit = 30) {
      const { phrases, words } = parse(q);
      if (!phrases.length && !words.length) return { results: [], terms: [], fixed: false };
      let fixed = false;
      const has = w => all.some(e => e.t.includes(w) || e.b.includes(w));
      const terms = words.map(w => {
        if (has(w)) return w;
        // Plural → singular; o contrário já é apanhado por "começo de palavra".
        if (w.length > 4 && w.endsWith("s") && has(w.slice(0, -1))) return w.slice(0, -1);
        const near = nearest(w);
        if (near) fixed = true;
        return near || w;
      });
      const whole = terms.join(" ");
      const scored = all.map(e => ({ e, n: 0, got: 0 }));
      for (const w of terms) {
        const hits = scored.map(({ e }) => [hit(e.t, w), hit(e.b, w)]);
        const df = hits.filter(([t, b]) => t || b).length;
        const idf = Math.log(1 + all.length / (1 + df));
        hits.forEach(([t, b], i) => {
          if (!t && !b) return;
          const s = scored[i];
          s.got++;
          // Um título curto que é quase só a palavra vale mais do que uma linha onde ela aparece.
          s.n += idf * ([0, 3, 8, 12][t] * (0.5 + 0.5 * Math.min(1, (w.length + 2) / s.e.t.length)) + [0, 0.5, 1.5, 3][b]);
        });
      }
      const need = terms.length;
      const kept = scored.filter(s => phrases.every(p => s.e.t.includes(p) || s.e.b.includes(p)) && (s.got || (!need && phrases.length)));
      const every = kept.filter(s => s.got === need);
      // Só se nada tem as palavras todas é que servem as que têm mais: útil ao colar um erro inteiro.
      const pool = every.length ? every : kept.filter(s => s.got >= Math.ceil(need / 2));
      for (const s of pool) {
        s.n *= (s.got / Math.max(1, need)) ** 2;
        if (whole && s.e.t === whole) s.n += 60;
        else if (need > 1 && (s.e.t.includes(whole) || s.e.b.includes(whole))) s.n += 20;
        s.n *= { "página": 1.25, "secção": 1.1, "tabela": 1 }[s.e.kind];
      }
      pool.sort((a, b) => b.n - a.n);
      const marks = [...phrases, ...terms];
      return { results: pool.slice(0, limit).map(({ e }) => ({ id: e.id, title: e.title, page: e.page, kind: e.kind, snippet: snippet(e, marks) })), terms: marks, fixed };
    }
    return { search, size: all.length };
  }

  // O troço do texto à volta da primeira palavra encontrada.
  function snippet(e, marks) {
    // `fold` pode mudar o comprimento; sem posições fiáveis, mostra o princípio.
    const at = e.b.length === e.body.length ? Math.min(...marks.map(m => e.b.indexOf(m)).filter(i => i >= 0)) : 0;
    let from = Number.isFinite(at) ? Math.max(0, at - 60) : 0;
    if (from) from = e.body.indexOf(" ", from) + 1;
    return (from ? "… " : "") + e.body.slice(from, from + 200) + (e.body.length > from + 200 ? " …" : "");
  }

  // Parte `s` em pedaços [texto, realçado?], para quem mostra não ter de escrever HTML.
  function highlight(s, marks) {
    const f = fold(s);
    if (f.length !== s.length) return [[s, false]];
    const on = new Uint8Array(s.length);
    for (const m of marks) if (m) for (let i = f.indexOf(m); i >= 0; i = f.indexOf(m, i + m.length)) on.fill(1, i, i + m.length);
    const out = [];
    for (let i = 0; i < s.length;) {
      let j = i;
      while (j < s.length && on[j] === on[i]) j++;
      out.push([s.slice(i, j), !!on[i]]);
      i = j;
    }
    return out;
  }

  const api = { build, highlight };
  if (typeof module !== "undefined") module.exports = api;
  else root.AyizeSearch = api;
})(globalThis);
