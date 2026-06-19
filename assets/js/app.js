/* ==========================================================================
   Ayize Tutor — app.js
   Tema, TOC partilhado, navegação, progresso, quizzes, copy-code,
   linguagem Ayize para Prism, init Mermaid.
   ========================================================================== */

/* ---- 1. Mapa do curso (fonte única de verdade da navegação) ----------- */
const AYIZE_PARTS = [
  { n: 0,  id: "index",    file: "../index.html",        title: "Início",                       ready: true  },
  { n: 1,  id: "parte-01", file: "parte-01.html",        title: "Fundamentos Teóricos",         ready: true,  time: "45 min" },
  { n: 2,  id: "parte-02", file: "parte-02.html",        title: "Ambiente de Desenvolvimento",  ready: true,  time: "45 min" },
  { n: 3,  id: "parte-03", file: "parte-03.html",        title: "Arquitectura da Ayize",        ready: true,  time: "50 min" },
  { n: 4,  id: "parte-04", file: "parte-04.html",        title: "Lexer",                        ready: true,  time: "55 min" },
  { n: 5,  id: "parte-05", file: "parte-05.html",        title: "Parser & AST",                 ready: true,  time: "65 min" },
  { n: 6,  id: "parte-06", file: "parte-06.html",        title: "Sistema de Tipos",             ready: true,  time: "70 min" },
  { n: 7,  id: "parte-07", file: "parte-07.html",        title: "Análise Semântica",            ready: true,  time: "50 min" },
  { n: 8,  id: "parte-08", file: "parte-08.html",        title: "Interpretador & Shell iayize", ready: true,  time: "65 min" },
  { n: 9,  id: "parte-09", file: "parte-09.html",        title: "Compilador (LLVM)",            ready: true,  time: "80 min" },
  { n: 10, id: "parte-10", file: "parte-10.html",        title: "Runtime: CPU/GPU/NPU & Memória",ready: true,  time: "85 min" },
  { n: 11, id: "parte-11", file: "parte-11.html",        title: "Bootstrap (self-hosting)",     ready: true,  time: "50 min" },
  { n: 12, id: "parte-12", file: "parte-12.html",        title: "Toolchain ayize",              ready: true,  time: "55 min" },
  { n: 13, id: "parte-13", file: "parte-13.html",        title: "Plugin VSCode (LSP)",          ready: true,  time: "55 min" },
  { n: 14, id: "parte-14", file: "parte-14.html",        title: "Stdlib: Sistema & Rede",       ready: true,  time: "95 min" },
  { n: 15, id: "parte-15", file: "parte-15.html",        title: "Dados & Analytics",            ready: true,  time: "85 min" },
  { n: 16, id: "parte-16", file: "parte-16.html",        title: "Especialização LLM",           ready: true,  time: "90 min" },
];

// Pasta/crate do projecto ayize-lang/ em que cada parte mexe (realce de contexto).
const AYIZE_CRATES = {
  "parte-02": "ayize-lang/ (workspace + todos os crates)",
  "parte-04": "crates/ayize-lexer/",
  "parte-05": "crates/ayize-parser/",
  "parte-06": "crates/ayize-typeck/",
  "parte-07": "crates/ayize-sema/",
  "parte-08": "crates/ayize-interp/ + crates/ayize-repl/",
  "parte-09": "crates/ayize-compiler/",
  "parte-10": "crates/ayize-runtime/ + crates/ayize-hal/",
  "parte-11": "compiler/ (o compilador reescrito em .az)",
  "parte-12": "crates/ayize-cli/",
  "parte-13": "crates/ayize-lsp/ + tools/vscode-extension/",
  "parte-14": "crates/ayize-stdlib/ (io, net, http, tls, ssh, web, docs, sql, ebpf, netfilter, os)",
  "parte-15": "crates/ayize-stdlib/ (collections, dataframe, ndarray, pipeline)",
  "parte-16": "crates/ayize-stdlib/ (tensor, nn, optim, peft, trl, serve, dataset)",
};

const LS = {
  theme: "ayize.theme",
  progress: "ayize.progress",
};

/** Mostra, no topo da parte, em que pasta do projecto estamos a trabalhar. */
function injectScopeBanner(currentId) {
  const folder = AYIZE_CRATES[currentId];
  const head = document.querySelector(".part-head");
  if (!folder || !head) return;
  const div = document.createElement("div");
  div.className = "scope-banner";
  div.innerHTML = `<span class="sb-ico">📁</span> Nesta parte mexes em <code>${folder}</code>`
    + ` <span class="sb-hint">· raiz do projecto: <code>ayize-lang/</code></span>`;
  head.appendChild(div);
}

/* ---- 2. Tema claro/escuro -------------------------------------------- */
function initTheme() {
  const saved = localStorage.getItem(LS.theme);
  const prefers = window.matchMedia("(prefers-color-scheme: dark)").matches;
  const theme = saved || (prefers ? "dark" : "light");
  document.documentElement.setAttribute("data-theme", theme);
}
function toggleTheme() {
  const cur = document.documentElement.getAttribute("data-theme");
  const next = cur === "dark" ? "light" : "dark";
  document.documentElement.setAttribute("data-theme", next);
  localStorage.setItem(LS.theme, next);
  syncMermaidTheme();
}

/* ---- 3. Progresso ----------------------------------------------------- */
function getProgress() {
  try { return JSON.parse(localStorage.getItem(LS.progress)) || {}; }
  catch { return {}; }
}
function setPartDone(id, done) {
  const p = getProgress(); p[id] = done; localStorage.setItem(LS.progress, JSON.stringify(p));
}

/* ---- 4. Render TOC lateral -------------------------------------------- */
function renderSidebar(currentId) {
  const nav = document.querySelector("[data-toc]");
  if (!nav) return;
  const progress = getProgress();

  // Resolve caminhos relativos consoante a página: raiz (index) vs partes/.
  const inPartes = currentId !== "index";
  const indexHref = inPartes ? "../index.html" : "index.html";
  const partHref = (p) => inPartes ? `${p.id}.html` : `partes/${p.id}.html`;

  const items = AYIZE_PARTS.filter(p => p.n > 0).map(p => {
    const active = p.id === currentId ? " active" : "";
    const done = progress[p.id] ? " done" : "";
    const href = p.ready ? partHref(p) : "#";
    const cls = p.ready ? "" : ' style="opacity:.5;pointer-events:none"';
    return `<li><a href="${href}" class="${active}${done}"${cls} data-part="${p.id}">
      <span class="num">${p.n}</span><span class="label">${p.title}</span></a></li>`;
  }).join("");

  nav.innerHTML = `
    <h2>Curso</h2>
    <ul class="toc">
      <li><a href="${indexHref}" class="${currentId==='index'?'active':''}">
        <span class="num">↩</span><span class="label">Início / Roadmap</span></a></li>
      ${items}
    </ul>
    <h2>Apêndices</h2>
    <ul class="toc">
      <li><a href="${inPartes ? "revisao.html" : "partes/revisao.html"}" class="${currentId==='revisao'?'active':''}">
        <span class="num">★</span><span class="label">Revisão & Mapa do projecto</span></a></li>
    </ul>
    <h2>Nesta página</h2>
    <ul class="toc toc-sub" data-onpage></ul>`;

  renderOnPageToc();
}

/* sub-índice da página actual a partir dos <h2 id> */
function renderOnPageToc() {
  const holder = document.querySelector("[data-onpage]");
  if (!holder) return;
  const heads = [...document.querySelectorAll(".content h2[id]")];
  if (!heads.length) { holder.closest("ul")?.previousElementSibling?.remove(); holder.remove(); return; }
  holder.innerHTML = heads.map(h =>
    `<li><a href="#${h.id}">${h.dataset.short || h.textContent}</a></li>`).join("");
}

/* ---- 5. Scrollspy ----------------------------------------------------- */
function initScrollSpy() {
  const links = [...document.querySelectorAll("[data-onpage] a")];
  if (!links.length) return;
  const map = new Map(links.map(a => [a.getAttribute("href").slice(1), a]));
  const obs = new IntersectionObserver((entries) => {
    entries.forEach(e => {
      if (e.isIntersecting) {
        links.forEach(l => l.classList.remove("active"));
        map.get(e.target.id)?.classList.add("active");
      }
    });
  }, { rootMargin: "-15% 0px -75% 0px" });
  document.querySelectorAll(".content h2[id]").forEach(h => obs.observe(h));
}

/* ---- 6. Navegação mobile --------------------------------------------- */
function initMobileNav() {
  const toggle = document.querySelector("[data-menu-toggle]");
  if (!toggle) return;
  let scrim = document.querySelector(".nav-scrim");
  if (!scrim) { scrim = document.createElement("div"); scrim.className = "nav-scrim"; document.body.appendChild(scrim); }
  const close = () => document.body.classList.remove("nav-open");
  toggle.addEventListener("click", () => document.body.classList.toggle("nav-open"));
  scrim.addEventListener("click", close);
  document.querySelectorAll("[data-toc] a").forEach(a => a.addEventListener("click", close));
}

/* ---- 7. Copy nos blocos de código ------------------------------------ */
function initCopyButtons() {
  document.querySelectorAll(".code-block").forEach(block => {
    const head = block.querySelector(".cb-head");
    const pre = block.querySelector("pre");
    if (!head || !pre || head.querySelector(".copy-btn")) return;
    if (!head.querySelector(".cb-spacer")) {
      const sp = document.createElement("span"); sp.className = "cb-spacer"; head.appendChild(sp);
    }
    const btn = document.createElement("button");
    btn.className = "copy-btn"; btn.type = "button"; btn.textContent = "Copiar";
    btn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(pre.innerText);
        btn.textContent = "Copiado ✓";
        setTimeout(() => (btn.textContent = "Copiar"), 1500);
      } catch { btn.textContent = "Erro"; }
    });
    head.appendChild(btn);
  });
}

/* ---- 8. Quizzes ------------------------------------------------------- */
function initQuizzes() {
  document.querySelectorAll(".quiz .q").forEach(q => {
    const fb = q.querySelector(".q-feedback");
    q.querySelectorAll(".opt").forEach(opt => {
      opt.addEventListener("click", () => {
        const isCorrect = opt.dataset.correct === "true";
        q.querySelectorAll(".opt").forEach(o => o.classList.remove("correct", "wrong"));
        opt.classList.add(isCorrect ? "correct" : "wrong");
        if (isCorrect) q.querySelectorAll(".opt[data-correct='true']").forEach(o => o.classList.add("correct"));
        if (fb) {
          fb.className = "q-feedback " + (isCorrect ? "ok" : "ko");
          fb.textContent = isCorrect ? ("✓ " + (opt.dataset.why || "Correcto!"))
                                     : ("✗ " + (opt.dataset.why || "Tenta novamente."));
        }
      });
    });
  });
}

/* ---- 9. Checkbox de progresso da parte ------------------------------- */
function initProgressCheck() {
  const cb = document.querySelector("[data-progress-check]");
  if (!cb) return;
  const id = cb.dataset.progressCheck;
  cb.checked = !!getProgress()[id];
  cb.addEventListener("change", () => {
    setPartDone(id, cb.checked);
    document.querySelector(`[data-toc] a[data-part="${id}"]`)?.classList.toggle("done", cb.checked);
  });
}

/* ---- 10. Linguagem Ayize para o Prism -------------------------------- */
function registerAyizePrism() {
  if (typeof Prism === "undefined") return;
  Prism.languages.ayize = {
    "comment": [{ pattern: /\/\/.*/, greedy: true }, { pattern: /\/\*[\s\S]*?\*\//, greedy: true }],
    "string-interpolation": {
      pattern: /"(?:[^"\\]|\\.)*"/, greedy: true,
      inside: {
        "interpolation": {
          pattern: /\$\{[^}]*\}/,
          inside: { "punctuation": /\$\{|\}/, "expression": { pattern: /[\s\S]+/, inside: null } }
        },
        "string": /[\s\S]+/
      }
    },
    "keyword": /\b(?:fn|let|mut|if|else|for|in|while|loop|break|continue|return|defer|contract|type|match|chan|select|go|import|pub|const|self|is|as|spawn|pipeline|where|with|extern)\b/,
    "boolean": /\b(?:true|false|nil)\b/,
    "builtin-type": { pattern: /\b(?:int|float|f32|f64|i32|i64|bool|string|char|tensor|dyn|any|list|set|dict|DataFrame|ndarray|Result|Option|error)\b/, alias: "class-name" },
    "function": /\b[a-zA-Z_]\w*(?=\s*\()/,
    "number": /\b(?:0x[\da-fA-F]+|\d+\.?\d*(?:[eE][+-]?\d+)?)(?:f32|f64|i32|i64)?\b/,
    "operator": /@|->|<-|=>|\?|::|&&|\|\||[-+*/%=!<>]=?|\.\.=?/,
    "punctuation": /[{}[\];(),.:]/
  };
  // resolver a auto-referência da interpolação
  const interp = Prism.languages.ayize["string-interpolation"].inside.interpolation.inside.expression;
  interp.inside = Prism.languages.ayize;
  // alias .az
  Prism.languages.az = Prism.languages.ayize;
}

/* ---- 11. Mermaid ------------------------------------------------------ */
function initMermaid() {
  if (typeof mermaid === "undefined") return;
  mermaid.initialize({
    startOnLoad: false,
    theme: document.documentElement.getAttribute("data-theme") === "dark" ? "dark" : "neutral",
    securityLevel: "loose",
    fontFamily: "Inter, system-ui, sans-serif",
  });
  // guarda o source original para permitir re-render ao trocar de tema
  document.querySelectorAll(".mermaid").forEach(el => { el.dataset.src = el.textContent; });
  try { mermaid.run({ querySelector: ".mermaid" }); } catch (_) {}
}
function syncMermaidTheme() {
  if (typeof mermaid === "undefined") return;
  // re-render: o mermaid não re-tematiza on-the-fly de forma simples → recarrega os blocos
  document.querySelectorAll(".mermaid").forEach(el => {
    if (el.dataset.src) { el.removeAttribute("data-processed"); el.innerHTML = el.dataset.src; }
    else { el.dataset.src = el.textContent; }
  });
  try {
    mermaid.initialize({ theme: document.documentElement.getAttribute("data-theme") === "dark" ? "dark" : "neutral" });
    mermaid.run({ querySelector: ".mermaid" });
  } catch (_) {}
}

/* ---- 12. Bootstrap ---------------------------------------------------- */
document.addEventListener("DOMContentLoaded", () => {
  const currentId = document.body.dataset.part || "index";
  renderSidebar(currentId);
  injectScopeBanner(currentId);
  initMobileNav();
  initScrollSpy();
  initCopyButtons();
  initQuizzes();
  initProgressCheck();
  registerAyizePrism();
  if (typeof Prism !== "undefined") Prism.highlightAll();
  initMermaid();

  document.querySelector("[data-theme-toggle]")?.addEventListener("click", toggleTheme);

  // marca partes concluídas no sidebar
  const progress = getProgress();
  Object.keys(progress).forEach(id => {
    if (progress[id]) document.querySelector(`[data-toc] a[data-part="${id}"]`)?.classList.add("done");
  });

  // atalho de teclado: t = tema
  document.addEventListener("keydown", (e) => {
    if (e.target.matches("input,textarea")) return;
    if (e.key === "t") toggleTheme();
  });
});

// init tema imediatamente (evita flash)
initTheme();
