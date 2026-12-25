// Comportamento partilhado por index.html e dev.html. Sem dependências; corre offline.
// Sem JavaScript a doc continua legível: as páginas aparecem todas, umas a seguir às outras.
(() => {
  "use strict";
  const $ = (s, el = document) => el.querySelector(s);
  const $$ = (s, el = document) => [...el.querySelectorAll(s)];
  const root = document.documentElement;
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  };
  // localStorage pode não existir (modo privado, file://): a preferência perde-se, a doc não.
  const store = {
    get(k) { try { return localStorage.getItem(k); } catch { return null; } },
    set(k, v) { try { localStorage.setItem(k, v); } catch { /* sem armazenamento */ } },
  };

  // ── Idioma: o texto que este ficheiro escreve; o resto vem traduzido do servidor ──
  const TEXT = { en: {
    "Copiar": "Copy", "Copiado": "Copied", "Não foi possível copiar": "Could not copy",
    "o que a Ayize responde": "what Ayize answers", "saída": "output", "texto": "text",
    "Ligação para esta secção": "Link to this section", "Nesta página": "On this page",
    "Página anterior e seguinte": "Previous and next page", "Anterior": "Previous", "Seguinte": "Next",
    "Lição feita": "Lesson done", "Marcar como feita": "Mark as done",
    "Procura uma função, uma mensagem de erro ou um conceito. Exemplos: http.serve, E0547, canal. Entre aspas, a frase exacta.":
      "Search for a function, an error message or a concept. Examples: http.serve, E0547, channel. Use quotes for an exact phrase.",
    "Nada encontrado para “%”.": "Nothing found for “%”.",
    "Sem resultados para “%”. A mostrar: ": "No results for “%”. Showing: ",
  } }[root.lang] || {};
  const tr = (s, v) => (TEXT[s] || s).replace("%", () => v);

  // ── Realce de sintaxe ─────────────────────────────────────────────────────
  const COM = ["com", /\/\/[^\n]*/y];
  const STR = ["str", /"(?:[^"\\]|\\.)*"/y];
  const NUM = ["num", /\b\d[\d_]*(?:\.\d+)?(?:[eE][+-]?\d+)?\b/y];
  const LANGS = {
    az: [COM, ["com", /\/\*[\s\S]*?\*\//y], STR, NUM,
      ["ai", /\b(?:train|finetune|infer|embed)\b(?=\s+[a-z_])|\bon\b(?=\s+[\w["(])/y],
      ["kw", /\b(?:fn|let|mut|const|if|else|for|in|while|loop|match|return|break|continue|import|type|contract|enum|defer|spawn|select|case|default|chan|go|true|false|nil|self|struct|impl|model|graph|dataset|checkpoint)\b(?!\s*[.(:])|\b(?:chan|fn|self|nil|true|false|default|for|if|match|else)\b|@(?:property|setter|model|distributed)\b/y]],
    rs: [COM, STR, ["num", /'[a-z_]+\b(?!')/y], ["num", /\b\d[\d_]*(?:\.\d+)?(?:[iuf](?:8|16|32|64|size))?\b/y],
      ["ai", /\b\w+!(?!=)/y],
      ["kw", /\b(?:pub|fn|let|mut|use|mod|impl|trait|struct|enum|type|where|for|in|if|else|match|return|loop|while|break|continue|self|Self|super|crate|move|async|await|dyn|ref|const|static|unsafe|extern)\b/y]],
    toml: [["com", /#[^\n]*/y], STR, ["kw", /^\[[^\]\n]+\]/my], NUM],
    json: [STR, NUM, ["kw", /\b(?:true|false|null)\b/y]],
    text: [],
    ebnf: [["com", /\(\*[\s\S]*?\*\)/y], ["str", /"[^"\n]*"|'[^'\n]*'/y], ["kw", /^[^\s=|"'({[]+(?=\s*=)/my]],
  };
  function paint(code, toks) {
    const src = code.textContent;
    const out = document.createDocumentFragment();
    let plain = "", i = 0;
    const flush = () => { if (plain) { out.append(plain); plain = ""; } };
    scan: while (i < src.length) {
      for (const [cls, re] of toks) {
        re.lastIndex = i;
        const m = re.exec(src);
        if (m && m[0]) {
          flush();
          out.append(el("span", "t-" + cls, m[0]));
          i = re.lastIndex;
          continue scan;
        }
      }
      plain += src[i++];
    }
    flush();
    code.replaceChildren(out);
  }
  // Numa sessão com "$ ", o que não tem prompt (nem continua a linha anterior) é saída.
  function paintShell(code) {
    const lines = code.textContent.split("\n");
    const session = lines.some(l => l.startsWith("$ "));
    const cmds = [];
    const out = document.createDocumentFragment();
    let cont = false;
    lines.forEach((l, n) => {
      if (n) out.append("\n");
      const prompt = l.startsWith("$ ");
      if (session && !prompt && !cont) { out.append(el("span", "t-out", l)); return; }
      if (prompt) { out.append(el("span", "t-ps", "$ ")); l = l.slice(2); }
      cmds.push(l);
      const c = l.search(/(?:^|\s)#\s/);
      if (c < 0) out.append(l);
      else out.append(l.slice(0, c), el("span", "t-com", l.slice(c)));
      cont = /\\$/.test(l);
    });
    code.replaceChildren(out);
    return cmds.join("\n");
  }

  function copyBtn(text) {
    const b = el("button", "copy", tr("Copiar"));
    b.type = "button";
    b.addEventListener("click", async () => {
      try { await navigator.clipboard.writeText(text); b.textContent = tr("Copiado"); }
      catch { b.textContent = tr("Não foi possível copiar"); }
      setTimeout(() => { b.textContent = tr("Copiar"); }, 1600);
    });
    return b;
  }

  // Antes de o realce mexer no HTML: é este texto que a pesquisa lê. As linhas das tabelas ganham
  // uma âncora com a mesma conta de search.js, para um resultado poder apontar a uma função.
  const source = $$(".page").map(p => {
    const a = $$(".side a").find(a => a.hash === "#" + p.id);
    const page = { id: p.id, name: a ? a.textContent : $("h1", p).textContent.trim(), html: p.innerHTML };
    $$("tr", p).filter(r => $("td", r)).forEach((r, n) => { if (!r.id) r.id = `${p.id}-r${n}`; });
    return page;
  });

  $$("pre > code").forEach(code => {
    const pre = code.parentElement;
    const lang = code.className || "az";
    let text = code.textContent;
    if (lang === "shell") text = paintShell(code);
    else paint(code, LANGS[lang] || LANGS.az);
    if (pre.closest(".dual")) return;
    // Saída do exemplo anterior: cola-se a ele, sem botão de copiar.
    if (pre.classList.contains("out")) {
      const out = el("div", "code res" + (pre.classList.contains("bad") ? " bad" : ""));
      const title = pre.classList.contains("bad") ? tr("o que a Ayize responde") : tr("saída");
      pre.replaceWith(out);
      out.append(el("div", "code-h", title), pre);
      return;
    }
    const box = el("div", "code" + (lang === "shell" ? " term" : ""));
    const head = el("div", "code-h");
    head.append(el("span", "", pre.dataset.file || { shell: "terminal", az: "ayize", rs: "rust", text: tr("texto") }[lang] || lang));
    if (pre.dataset.nota) head.append(el("em", "", pre.dataset.nota));
    head.append(copyBtn(text));
    pre.replaceWith(box);
    box.append(head, pre);
  });
  $$(".install").forEach(d => d.append(copyBtn($("code", d).textContent)));
  $$(".doc table").forEach(t => {
    const w = el("div", "tbl");
    t.replaceWith(w);
    w.append(t);
  });

  // ── Páginas ───────────────────────────────────────────────────────────────
  const pages = $$(".page");
  const links = $$(".side a");
  const site = document.title;
  const toc = $(".toc");
  const titleOf = p => $("h1", p).firstChild.textContent.trim() || $("h1", p).textContent.trim();
  const navName = p => (links.find(a => a.hash === "#" + p.id) || {}).textContent || titleOf(p);
  let watch;

  $$(".page :is(h2, h3)[id]").forEach(h => {
    const a = el("a", "hash", "#");
    a.href = "#" + h.id;
    a.setAttribute("aria-label", tr("Ligação para esta secção"));
    h.append(a);
  });
  const headText = h => [...h.childNodes].filter(n => !(n.classList && n.classList.contains("hash"))).map(n => n.textContent).join("").trim();

  function buildToc(page) {
    if (!toc) return;
    toc.replaceChildren();
    if (watch) watch.disconnect();
    const heads = $$(":is(h2, h3)[id]", page);
    if (heads.length < 2) return;
    toc.append(el("p", "", tr("Nesta página")));
    const by = new Map(heads.map(h => {
      const a = el("a", h.tagName === "H3" ? "l3" : "", headText(h));
      a.href = "#" + h.id;
      toc.append(a);
      return [h, a];
    }));
    watch = new IntersectionObserver(es => {
      const hit = es.filter(e => e.isIntersecting).sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top)[0];
      if (!hit) return;
      by.forEach(a => a.classList.remove("on"));
      by.get(hit.target).classList.add("on");
    }, { rootMargin: "-70px 0px -65% 0px" });
    heads.forEach(h => watch.observe(h));
  }

  function show(y) {
    const id = decodeURIComponent(location.hash.slice(1));
    const target = id && document.getElementById(id);
    const page = (target && target.closest(".page")) || pages[0];
    pages.forEach(p => p.classList.toggle("on", p === page));
    links.forEach(a => {
      const on = a.hash === "#" + page.id;
      if (on) {
        a.setAttribute("aria-current", "page");
        a.closest("details").open = true;
        const s = $(".side"), r = a.getBoundingClientRect(), b = s.getBoundingClientRect();
        if (r.top < b.top || r.bottom > b.bottom) s.scrollTop += r.top - b.top - b.height / 2;
      } else a.removeAttribute("aria-current");
    });
    document.title = page === pages[0] ? site : `${navName(page)} · ${site.split(" — ")[0]}`;
    buildToc(page);
    menu(false);
    $$("tr.hit").forEach(r => r.classList.remove("hit"));
    if (y != null) scrollTo(0, y);
    else if (target && target !== page) { target.scrollIntoView(); if (target.tagName === "TR") target.classList.add("hit"); }
    else scrollTo(0, 0);
  }

  pages.forEach((p, i) => {
    const nav = el("nav", "pn");
    nav.setAttribute("aria-label", tr("Página anterior e seguinte"));
    [[pages[i - 1], "prev", tr("Anterior")], [pages[i + 1], "next", tr("Seguinte")]].forEach(([q, cls, txt]) => {
      if (!q) return;
      const a = el("a", cls);
      a.href = "#" + q.id;
      a.append(el("small", "", txt), navName(q));
      nav.append(a);
    });
    p.append(nav);
  });

  // "Voltar" regressa ao ponto onde se estava: a posição fica guardada na entrada do histórico.
  history.scrollRestoration = "manual";
  document.addEventListener("click", e => {
    const a = e.target.closest('a[href^="#"]');
    if (!a) return;
    if (a.hash === location.hash) { e.preventDefault(); show(); return; }
    history.replaceState({ y: scrollY }, "");
  });
  addEventListener("popstate", e => show(e.state && e.state.y));

  // ── Progresso do curso: fica só neste browser ─────────────────────────────
  const done = new Set((store.get("ayize-licoes") || "").split(",").filter(Boolean));
  function progress() {
    $$("[data-licao]").forEach(e => {
      const on = done.has(e.dataset.licao);
      e.classList.toggle("ok", on);
      if (e.tagName !== "BUTTON") return;
      e.textContent = on ? tr("Lição feita") : tr("Marcar como feita");
      e.setAttribute("aria-pressed", String(on));
    });
    links.forEach(a => a.classList.toggle("ok", done.has(a.hash.slice(1))));
  }
  $$("button[data-licao]").forEach(b => b.addEventListener("click", () => {
    const id = b.dataset.licao;
    if (!done.delete(id)) done.add(id);
    store.set("ayize-licoes", [...done].join(","));
    progress();
  }));
  progress();

  // ── Menu, tema, painel .az ────────────────────────────────────────────────
  const menuBtn = $("#menu");
  function menu(open) {
    root.classList.toggle("nav-open", open);
    menuBtn.setAttribute("aria-expanded", String(open));
  }
  menuBtn.addEventListener("click", () => menu(!root.classList.contains("nav-open")));
  $("#theme").addEventListener("click", () => {
    const t = root.dataset.theme === "dark" ? "light" : "dark";
    root.dataset.theme = t;
    store.set("ayize-theme", t);
  });
  // As âncoras são iguais em todos os idiomas: trocar mantém o leitor na mesma secção.
  const lang = $("#lang");
  if (lang) {
    lang.value = root.lang;
    lang.addEventListener("change", () => {
      store.set("ayize-lang", lang.value);
      const base = root.lang === "pt" ? "./" : "../";
      location.href = base + (lang.value === "pt" ? "?lang=pt" : lang.value + "/") + location.hash;
    });
  }
  const az = $("#az-toggle");
  if (az) {
    const set = on => {
      root.classList.toggle("show-az", on);
      az.setAttribute("aria-pressed", String(on));
      store.set("ayize-dev-az", on ? "1" : "");
    };
    set(Boolean(store.get("ayize-dev-az") || new URLSearchParams(location.search).get("az")));
    az.addEventListener("click", () => set(!root.classList.contains("show-az")));
  }

  // ── Pesquisa em todo o texto: o índice e a ordem vivem em search.js ───────
  const dlg = $("#search"), box = $("#search input"), hits = $("#hits");
  let index, sel = 0;
  const marked = (e, s, marks) => {
    for (const [t, on] of AyizeSearch.highlight(s, marks)) e.append(on ? el("mark", "", t) : t);
    return e;
  };
  function choose(i) {
    const as = $$("a", hits);
    if (!as.length) return;
    sel = (i + as.length) % as.length;
    as.forEach((a, n) => a.setAttribute("aria-selected", String(n === sel)));
    as[sel].scrollIntoView({ block: "nearest" });
    box.setAttribute("aria-activedescendant", as[sel].id);
  }
  function search() {
    const q = box.value.trim();
    hits.replaceChildren();
    box.removeAttribute("aria-activedescendant");
    if (!q) { hits.append(el("p", "", tr("Procura uma função, uma mensagem de erro ou um conceito. Exemplos: http.serve, E0547, canal. Entre aspas, a frase exacta."))); return; }
    const { results, terms, fixed } = index.search(q);
    if (!results.length) { hits.append(el("p", "", tr("Nada encontrado para “%”.", q))); return; }
    if (fixed) hits.append(el("p", "", tr("Sem resultados para “%”. A mostrar: ", q) + terms.join(" ")));
    results.forEach((r, i) => {
      const a = marked(el("a"), r.title, terms);
      a.id = "hit-" + i;
      a.href = "#" + r.id;
      a.setAttribute("role", "option");
      if (r.title !== r.page) a.prepend(el("i", "", r.page));
      a.append(marked(el("small"), r.snippet, terms));
      a.addEventListener("click", () => dlg.close());
      hits.append(a);
    });
    choose(0);
  }
  function openSearch() {
    if (dlg.open) return;
    if (!index) index = AyizeSearch.build(source);
    box.value = "";
    search();
    dlg.showModal();
  }
  $("#find").addEventListener("click", openSearch);
  if (/Mac|iPhone|iPad/.test(navigator.platform)) $("#find kbd").textContent = "⌘ K";
  box.addEventListener("input", search);
  dlg.addEventListener("click", e => { if (e.target === dlg) dlg.close(); });
  dlg.addEventListener("keydown", e => {
    const as = $$("a", hits);
    if (!as.length) return;
    if (e.key === "Enter") { e.preventDefault(); as[sel].click(); return; }
    const d = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!d) return;
    e.preventDefault();
    choose(sel + d);
  });
  addEventListener("keydown", e => {
    if ((e.key.toLowerCase() === "k" && (e.metaKey || e.ctrlKey)) || (e.key === "/" && !/^(INPUT|TEXTAREA)$/.test(document.activeElement.tagName))) {
      e.preventDefault();
      openSearch();
    } else if (e.key === "Escape") menu(false);
  });

  show();
})();
