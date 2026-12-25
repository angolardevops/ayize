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
    const b = el("button", "copy", "Copiar");
    b.type = "button";
    b.addEventListener("click", async () => {
      try { await navigator.clipboard.writeText(text); b.textContent = "Copiado"; }
      catch { b.textContent = "Não foi possível copiar"; }
      setTimeout(() => { b.textContent = "Copiar"; }, 1600);
    });
    return b;
  }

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
      const title = pre.classList.contains("bad") ? "o que a Ayize responde" : "saída";
      pre.replaceWith(out);
      out.append(el("div", "code-h", title), pre);
      return;
    }
    const box = el("div", "code" + (lang === "shell" ? " term" : ""));
    const head = el("div", "code-h");
    head.append(el("span", "", pre.dataset.file || { shell: "terminal", az: "ayize", rs: "rust", text: "texto" }[lang] || lang));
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
    a.setAttribute("aria-label", "Ligação para esta secção");
    h.append(a);
  });
  const headText = h => [...h.childNodes].filter(n => !(n.classList && n.classList.contains("hash"))).map(n => n.textContent).join("").trim();

  function buildToc(page) {
    if (!toc) return;
    toc.replaceChildren();
    if (watch) watch.disconnect();
    const heads = $$(":is(h2, h3)[id]", page);
    if (heads.length < 2) return;
    toc.append(el("p", "", "Nesta página"));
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
    nav.setAttribute("aria-label", "Página anterior e seguinte");
    [[pages[i - 1], "prev", "Anterior"], [pages[i + 1], "next", "Seguinte"]].forEach(([q, cls, txt]) => {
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
      e.textContent = on ? "Lição feita" : "Marcar como feita";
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

  // ── Pesquisa: páginas, secções e a primeira coluna das tabelas ────────────
  const dlg = $("#search"), box = $("#search input"), hits = $("#hits");
  const fold = s => s.normalize("NFD").replace(/[\u0300-\u036f]/g, "").toLowerCase();
  let index, sel = 0;
  function buildIndex() {
    index = [];
    const add = (rank, id, title, sub) => index.push({ rank, id, title, sub, t: fold(title), s: fold(sub) });
    pages.forEach(p => {
      const name = navName(p);
      add(0, p.id, name, ($(".lead", p) || p).textContent.trim().slice(0, 160));
      $$(":is(h2, h3)[id]", p).forEach(h => add(1, h.id, headText(h), name));
      $$("td:first-child", p).forEach((td, n) => {
        const row = td.parentElement;
        if (!row.id) row.id = `${p.id}-r${n}`;
        add(2, row.id, td.textContent.trim().replace(/\s+/g, " "),
          `${name} · ${[...row.cells].slice(1).map(c => c.textContent.trim()).join(" · ").replace(/\s+/g, " ").slice(0, 160)}`);
      });
    });
  }
  function search() {
    const q = fold(box.value.trim());
    hits.replaceChildren();
    sel = 0;
    if (!q) { hits.append(el("p", "", "Procura um módulo, uma função ou um código de erro. Exemplos: http.serve, E0547, canal.")); return; }
    const words = q.split(/\s+/);
    const found = index
      .filter(e => words.every(w => e.t.includes(w) || e.s.includes(w)))
      .map(e => ({ e, n: (e.t === q ? 0 : e.t.startsWith(q) ? 10 : e.t.includes(q) ? 20 : 40) + e.rank }))
      .sort((a, b) => a.n - b.n).slice(0, 30);
    if (!found.length) { hits.append(el("p", "", `Nada encontrado para “${box.value.trim()}”.`)); return; }
    found.forEach(({ e }, i) => {
      const a = el("a", "", e.title);
      a.href = "#" + e.id;
      a.setAttribute("role", "option");
      a.setAttribute("aria-selected", String(i === 0));
      a.append(el("small", "", e.sub));
      a.addEventListener("click", () => dlg.close());
      hits.append(a);
    });
  }
  function openSearch() {
    if (dlg.open) return;
    if (!index) buildIndex();
    box.value = "";
    search();
    dlg.showModal();
  }
  $("#find").addEventListener("click", openSearch);
  box.addEventListener("input", search);
  dlg.addEventListener("click", e => { if (e.target === dlg) dlg.close(); });
  dlg.addEventListener("keydown", e => {
    const as = $$("a", hits);
    if (!as.length) return;
    if (e.key === "Enter") { e.preventDefault(); as[sel].click(); return; }
    const d = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!d) return;
    e.preventDefault();
    as[sel].setAttribute("aria-selected", "false");
    sel = (sel + d + as.length) % as.length;
    as[sel].setAttribute("aria-selected", "true");
    as[sel].scrollIntoView({ block: "nearest" });
  });
  addEventListener("keydown", e => {
    if ((e.key === "k" && (e.metaKey || e.ctrlKey)) || (e.key === "/" && !/^(INPUT|TEXTAREA)$/.test(document.activeElement.tagName))) {
      e.preventDefault();
      openSearch();
    } else if (e.key === "Escape") menu(false);
  });

  show();
})();
