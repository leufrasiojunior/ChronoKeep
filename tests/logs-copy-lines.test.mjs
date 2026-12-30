import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const uiDir = path.join(repoRoot, "crates", "cr-gui", "ui");

function makeMockElement(id = "", tagName = "DIV") {
  const classes = new Set();
  const children = [];
  const listeners = new Map();
  let _innerHTML = "";
  let innerHTMLSetCount = 0;

  const el = {
    id,
    tagName: String(tagName).toUpperCase(),
    isContentEditable: false,
    textContent: "",
    value: "",
    checked: false,
    disabled: false,
    scrollHeight: 600,
    scrollTop: 580,
    clientHeight: 200,
    style: {
      setProperty(k, v) {
        this[k] = v;
      },
    },
    dataset: {},
    parentElement: null,
    children,
    _attrs: {},
    get _innerHTMLSetCount() {
      return innerHTMLSetCount;
    },
    resetInnerHTMLSetCount() {
      innerHTMLSetCount = 0;
    },
    get innerHTML() {
      return _innerHTML;
    },
    set innerHTML(val) {
      innerHTMLSetCount += 1;
      _innerHTML = String(val ?? "");
      children.length = 0;
      if (id === "log-output" && _innerHTML.includes("log-line")) {
        const regex = /<span class="(log-line[^"]*)" data-line-index="(\d+)" aria-selected="(true|false)">([\s\S]*?)<\/span>(?=<span class="log-line|$)/g;
        let match;
        while ((match = regex.exec(_innerHTML)) !== null) {
          const lineEl = makeMockElement("", "SPAN");
          lineEl.className = match[1];
          lineEl.dataset.lineIndex = match[2];
          lineEl.setAttribute("data-line-index", match[2]);
          lineEl.setAttribute("aria-selected", match[3]);
          lineEl.textContent = match[4].replace(/<[^>]+>/g, "");
          lineEl.parentElement = el;
          children.push(lineEl);
        }
      }
    },
    get className() {
      return Array.from(classes).join(" ");
    },
    set className(val) {
      classes.clear();
      for (const cls of String(val || "").split(/\s+/).filter(Boolean)) {
        classes.add(cls);
      }
    },
    classList: {
      add(...cls) {
        for (const c of cls) if (c) classes.add(c);
      },
      remove(...cls) {
        for (const c of cls) classes.delete(c);
      },
      toggle(c, force) {
        if (force === undefined) {
          if (classes.has(c)) {
            classes.delete(c);
            return false;
          }
          classes.add(c);
          return true;
        }
        if (force) classes.add(c);
        else classes.delete(c);
        return Boolean(force);
      },
      contains(c) {
        return classes.has(c);
      },
    },
    appendChild(child) {
      child.parentElement = el;
      children.push(child);
      return child;
    },
    removeChild(child) {
      const idx = children.indexOf(child);
      if (idx >= 0) {
        children.splice(idx, 1);
        child.parentElement = null;
      }
      return child;
    },
    contains(target) {
      if (!target) return false;
      if (target === el) return true;
      return children.some(
        (c) => c === target || (typeof c.contains === "function" && c.contains(target))
      );
    },
    setAttribute(name, val) {
      el._attrs[name] = String(val);
    },
    getAttribute(name) {
      return Object.prototype.hasOwnProperty.call(el._attrs, name) ? el._attrs[name] : null;
    },
    querySelectorAll(sel) {
      if (sel === ".log-line") {
        return children.filter((c) => c.classList && c.classList.contains("log-line"));
      }
      return [];
    },
    closest(sel) {
      if (sel === ".log-line") {
        let cur = el;
        while (cur) {
          if (cur.classList && cur.classList.contains("log-line")) return cur;
          cur = cur.parentElement;
        }
      }
      return null;
    },
    select() {},
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = listeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx !== -1) arr.splice(idx, 1);
    },
    dispatchEvent(evt) {
      const arr = listeners.get(evt?.type) || [];
      for (const fn of arr) fn(evt);
    },
  };
  return el;
}

function makeEvent(type, props = {}) {
  let defaultPrevented = false;
  return {
    type,
    shiftKey: false,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    key: "",
    target: null,
    ...props,
    preventDefault() {
      defaultPrevented = true;
    },
    get defaultPrevented() {
      return defaultPrevented;
    },
  };
}

function createLogsSandbox({
  initialLang = "pt-BR",
  logContentByTarget = {
    daemon: [
      "[2026-12-30 10:00:01] [INFO] Daemon started port=31337",
      "[2026-12-30 10:00:02] [DEBUG] Sync check app=12345 acct=67890",
      "[2026-12-30 10:00:03] [WARN] Retrying upload req=2",
      "[2026-12-30 10:00:04] [ERROR] Upload timeout resp=504",
      "[2026-12-30 10:00:05] [INFO] Recovered successfully",
    ].join("\n"),
    bridge: [
      "[2026-12-30 10:01:00] [INFO] Bridge DLL attached",
      "[2026-12-30 10:01:01] [DEBUG] Hooked steamclient64",
    ].join("\n"),
  },
} = {}) {
  const ids = [
    "page-logs",
    "select-log-target",
    "check-log-debug-mode",
    "check-log-auto-refresh",
    "log-live-dot",
    "btn-copy-log",
    "btn-refresh-log",
    "btn-clear-log",
    "terminal-target-badge",
    "terminal-lines-count",
    "terminal-last-updated",
    "log-selection-actions",
    "log-selection-hint",
    "btn-copy-selected-log",
    "btn-clear-log-selection",
    "log-output",
    "input-steam-dir",
    "toast",
    "wizard-overlay",
  ];

  const elements = new Map(ids.map((id) => [id, makeMockElement(id)]));
  elements.get("page-logs").classList.add("active");
  elements.get("select-log-target").value = "daemon";
  elements.get("check-log-auto-refresh").checked = true;
  elements.get("btn-copy-selected-log").disabled = true;
  elements.get("btn-clear-log-selection").style.display = "none";

  const docListeners = new Map();
  const winListeners = new Map();
  const clipboardWrites = [];
  const invokeCalls = [];
  const timers = new Set();
  const overlays = [];
  let nativeSelection = { isCollapsed: true, toString: () => "", anchorNode: null, focusNode: null };
  let activeElement = elements.get("log-output");

  const storage = new Map([["chronokeep_disclaimer_accepted", "true"]]);

  const trackedSetTimeout = (fn, ms) => {
    const handle = setTimeout(() => {
      timers.delete(handle);
      fn();
    }, ms);
    timers.add(handle);
    return handle;
  };
  const trackedClearTimeout = (handle) => {
    timers.delete(handle);
    clearTimeout(handle);
  };

  const documentMock = {
    documentElement: { setAttribute() {} },
    body: makeMockElement("body", "BODY"),
    title: "",
    get activeElement() {
      return activeElement;
    },
    execCommand() {
      return true;
    },
    getElementById(id) {
      return elements.get(id) || null;
    },
    createElement(tag) {
      return makeMockElement("", tag);
    },
    querySelector() {
      return null;
    },
    querySelectorAll(sel) {
      if (sel === ".fluent-dialog-overlay") {
        return overlays;
      }
      return [];
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = docListeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx !== -1) arr.splice(idx, 1);
    },
    dispatchEvent(evt) {
      const arr = docListeners.get(evt?.type) || [];
      for (const fn of arr) fn(evt);
    },
  };

  const sandbox = {
    console: { log() {}, debug() {}, info() {}, warn() {}, error() {} },
    innerWidth: 1280,
    innerHeight: 800,
    navigator: {
      language: initialLang,
      clipboard: {
        writeText: async (text) => {
          clipboardWrites.push(String(text));
        },
      },
    },
    document: documentMock,
    getSelection: () => nativeSelection,
    getComputedStyle: (el) => ({ display: el?.style?.display || "none" }),
    CSS: { escape: (v) => String(v) },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    setTimeout: trackedSetTimeout,
    clearTimeout: trackedClearTimeout,
    setInterval: () => 0,
    clearInterval: () => {},
    Date,
    Promise,
    URL,
    URLSearchParams,
    encodeURIComponent,
    decodeURIComponent,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Map,
    Set,
    RegExp,
    Error,
  };

  sandbox.window = sandbox;
  sandbox.window.addEventListener = (type, fn) => {
    if (!winListeners.has(type)) winListeners.set(type, []);
    winListeners.get(type).push(fn);
  };
  sandbox.window.removeEventListener = (type, fn) => {
    const arr = winListeners.get(type);
    if (!arr) return;
    const idx = arr.indexOf(fn);
    if (idx !== -1) arr.splice(idx, 1);
  };
  sandbox.window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        invokeCalls.push({ cmd, args });
        if (cmd === "get_logs") {
          return logContentByTarget[args?.logName || "daemon"] ?? "";
        }
        if (cmd === "clear_log") {
          logContentByTarget[args?.logName || "daemon"] = "";
          return { message: "Log limpo." };
        }
        return null;
      },
    },
  };

  vm.createContext(sandbox);

  const i18nSrc = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const storeSrc = fs.readFileSync(path.join(uiDir, "games-catalog-store.js"), "utf8");
  const wizardSrc = fs.readFileSync(path.join(uiDir, "onboarding-wizard.js"), "utf8");
  const appSrc = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");

  vm.runInContext(i18nSrc, sandbox, { filename: "i18n.js" });
  vm.runInContext(storeSrc, sandbox, { filename: "games-catalog-store.js" });
  vm.runInContext(wizardSrc, sandbox, { filename: "onboarding-wizard.js" });
  vm.runInContext(appSrc, sandbox, { filename: "app.js" });

  vm.runInContext(
    `
    applyLanguage(${JSON.stringify(initialLang)}, false);
    setupOnboardingWizard();
    setupActionHandlers();
    `,
    sandbox
  );

  return {
    sandbox,
    elements,
    clipboardWrites,
    invokeCalls,
    logContentByTarget,
    overlays,
    setNativeSelection(sel) {
      nativeSelection = sel;
    },
    setActiveElement(el) {
      activeElement = el;
    },
    cleanup() {
      for (const h of timers) {
        clearTimeout(h);
      }
      timers.clear();
    },
  };
}

// ---------------------------------------------------------------------------
// 1. Seleção por clique simples
// ---------------------------------------------------------------------------
test("S-01: clique simples seleciona linha, atualiza DOM/botões, alterna desmarcação e substitui ao clicar em outra linha", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);

  const output = sb.elements.get("log-output");
  const btnCopySelected = sb.elements.get("btn-copy-selected-log");
  const btnClear = sb.elements.get("btn-clear-log-selection");
  const hint = sb.elements.get("log-selection-hint");
  const lineEls = output.querySelectorAll(".log-line");

  assert.equal(lineEls.length, 5);
  assert.equal(btnCopySelected.disabled, true);
  assert.equal(btnClear.style.display, "none");

  // Clique simples na linha 1
  output.dispatchEvent(makeEvent("click", { target: lineEls[1] }));

  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1]);
  assert.equal(lineEls[1].classList.contains("selected"), true);
  assert.equal(lineEls[1].getAttribute("aria-selected"), "true");
  assert.equal(btnCopySelected.disabled, false);
  assert.equal(btnCopySelected.classList.contains("has-selection"), true);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (1)");
  assert.equal(btnClear.style.display, "inline-flex");
  assert.equal(hint.style.display, "none");

  // Clicar em outra linha substitui a seleção
  output.dispatchEvent(makeEvent("click", { target: lineEls[3] }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [3]);
  assert.equal(lineEls[1].classList.contains("selected"), false);
  assert.equal(lineEls[3].classList.contains("selected"), true);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (1)");

  // Clicar novamente na mesma linha única desmarca
  output.dispatchEvent(makeEvent("click", { target: lineEls[3] }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, []);
  assert.equal(lineEls[3].classList.contains("selected"), false);
  assert.equal(lineEls[3].getAttribute("aria-selected"), "false");
  assert.equal(btnCopySelected.disabled, true);
  assert.equal(btnCopySelected.classList.contains("has-selection"), false);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas");
  assert.equal(btnClear.style.display, "none");
  assert.equal(hint.style.display, "inline");
});

// ---------------------------------------------------------------------------
// 2. Seleção múltipla (Ctrl+clique / Meta+clique)
// ---------------------------------------------------------------------------
test("S-02: Ctrl+clique e Meta+clique selecionam linhas avulsas fora de ordem e alternam remoção", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const output = sb.elements.get("log-output");
  const btnCopySelected = sb.elements.get("btn-copy-selected-log");
  const lineEls = output.querySelectorAll(".log-line");

  output.dispatchEvent(makeEvent("click", { target: lineEls[4], ctrlKey: true }));
  output.dispatchEvent(makeEvent("click", { target: lineEls[1], metaKey: true }));
  output.dispatchEvent(makeEvent("click", { target: lineEls[3], ctrlKey: true }));

  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 3, 4]);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (3)");

  // Toggle de remoção mantém as restantes
  output.dispatchEvent(makeEvent("click", { target: lineEls[3], ctrlKey: true }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 4]);
  assert.equal(lineEls[3].classList.contains("selected"), false);
  assert.equal(lineEls[1].classList.contains("selected"), true);
  assert.equal(lineEls[4].classList.contains("selected"), true);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (2)");
});

// ---------------------------------------------------------------------------
// 3. Seleção de intervalo (Shift+clique)
// ---------------------------------------------------------------------------
test("S-03: Shift+clique seleciona intervalo contínuo ascendente e descendente preservando âncora e previne mousedown nativo", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const output = sb.elements.get("log-output");
  const lineEls = output.querySelectorAll(".log-line");

  // mousedown com Shift sobre .log-line chama preventDefault()
  const mouseDownEvt = makeEvent("mousedown", { target: lineEls[4], shiftKey: true });
  output.dispatchEvent(mouseDownEvt);
  assert.equal(mouseDownEvt.defaultPrevented, true);

  // Define âncora na linha 2
  output.dispatchEvent(makeEvent("click", { target: lineEls[2] }));
  assert.equal(sb.sandbox.window.getSelectedLogLinesState().anchorIndex, 2);

  // Shift+clique ascendente até linha 4 -> [2, 3, 4], âncora permanece 2
  output.dispatchEvent(makeEvent("click", { target: lineEls[4], shiftKey: true }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [2, 3, 4]);
  assert.equal(sb.sandbox.window.getSelectedLogLinesState().anchorIndex, 2);

  // Novo Shift+clique descendente até linha 0 -> ajusta intervalo usando mesma âncora 2 -> [0, 1, 2]
  output.dispatchEvent(makeEvent("click", { target: lineEls[0], shiftKey: true }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [0, 1, 2]);
  assert.equal(sb.sandbox.window.getSelectedLogLinesState().anchorIndex, 2);
});

// ---------------------------------------------------------------------------
// 4. Preservação de seleção livre de texto
// ---------------------------------------------------------------------------
test("S-04: arraste livre com window.getSelection() não altera linhas selecionadas e Ctrl+C respeita cópia nativa", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const output = sb.elements.get("log-output");
  const lineEls = output.querySelectorAll(".log-line");

  // Seleciona linha 1 primeiro
  output.dispatchEvent(makeEvent("click", { target: lineEls[1] }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1]);

  // Simula usuário arrastando texto dentro de #log-output
  sb.setNativeSelection({
    isCollapsed: false,
    toString: () => "port=31337",
    anchorNode: lineEls[0],
    focusNode: lineEls[0],
  });

  // Clique ao soltar o arraste não altera selectedLogLineIndices
  output.dispatchEvent(makeEvent("click", { target: lineEls[0] }));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1]);

  // Ctrl+C com seleção nativa ativa NÃO chama preventDefault() nem sobrescreve clipboard
  const keyEvt = makeEvent("keydown", { key: "c", ctrlKey: true });
  sb.sandbox.document.dispatchEvent(keyEvt);
  assert.equal(keyEvt.defaultPrevented, false);
  assert.equal(sb.clipboardWrites.length, 0);
});

// ---------------------------------------------------------------------------
// 5. Botão "Copiar selecionadas", ordem crescente e toasts singular/plural
// ---------------------------------------------------------------------------
test("S-05: copiar selecionadas ordena linhas crescentemente em texto puro sem HTML e exibe toast singular/plural localizado", async (t) => {
  const sb = createLogsSandbox({ initialLang: "pt-BR" });
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const output = sb.elements.get("log-output");
  const btnCopySelected = sb.elements.get("btn-copy-selected-log");
  const toast = sb.elements.get("toast");
  const lineEls = output.querySelectorAll(".log-line");

  // Seleciona 1 linha e copia (singular pt-BR)
  output.dispatchEvent(makeEvent("click", { target: lineEls[2] }));
  const copiedOne = await sb.sandbox.window.copySelectedLogLines();
  assert.equal(copiedOne, true);
  assert.equal(sb.clipboardWrites.at(-1), "[2026-12-30 10:00:03] [WARN] Retrying upload req=2");
  assert.ok(!sb.clipboardWrites.at(-1).includes("<span"), "Texto copiado deve ser texto puro sem tags HTML");
  assert.equal(toast.textContent, "1 linha copiada!");
  assert.equal(btnCopySelected.textContent, "Copiado!");

  // Seleciona fora de ordem (3, 0, 2) e copia via clique no botão (plural pt-BR)
  sb.sandbox.window.clearLogLineSelection();
  output.dispatchEvent(makeEvent("click", { target: lineEls[3], ctrlKey: true }));
  output.dispatchEvent(makeEvent("click", { target: lineEls[0], ctrlKey: true }));
  output.dispatchEvent(makeEvent("click", { target: lineEls[2], ctrlKey: true }));

  btnCopySelected.dispatchEvent(makeEvent("click"));
  await new Promise((r) => setImmediate(r));

  assert.equal(
    sb.clipboardWrites.at(-1),
    [
      "[2026-12-30 10:00:01] [INFO] Daemon started port=31337",
      "[2026-12-30 10:00:03] [WARN] Retrying upload req=2",
      "[2026-12-30 10:00:04] [ERROR] Upload timeout resp=504",
    ].join("\n")
  );
  assert.equal(toast.textContent, "3 linhas copiadas!");

  // Alterna para en-US e valida toasts singular e plural em inglês
  sb.sandbox.applyLanguage("en-US", false);
  await sb.sandbox.window.copySelectedLogLines();
  assert.equal(toast.textContent, "3 lines copied!");

  sb.sandbox.window.handleLogLineClick(0);
  await sb.sandbox.window.copySelectedLogLines();
  assert.equal(toast.textContent, "1 line copied!");
});

// ---------------------------------------------------------------------------
// 6. Atalhos de teclado (Ctrl+C, Meta+C, Escape) e guardas de modal/página/input
// ---------------------------------------------------------------------------
test("S-06: Ctrl+C/Meta+C copiam selecionadas e Escape limpa apenas quando #page-logs está ativo sem modais ou inputs focados", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const pageLogs = sb.elements.get("page-logs");

  sb.sandbox.window.handleLogLineClick(1);
  sb.sandbox.window.handleLogLineClick(2, { ctrlKey: true });

  // Ctrl+C ativo em #page-logs sem seleção nativa -> preventDefault + copia
  const ctrlC = makeEvent("keydown", { key: "c", ctrlKey: true });
  sb.sandbox.document.dispatchEvent(ctrlC);
  await new Promise((r) => setImmediate(r));
  assert.equal(ctrlC.defaultPrevented, true);
  assert.equal(sb.clipboardWrites.length, 1);

  // Meta+C também funciona
  const metaC = makeEvent("keydown", { key: "C", metaKey: true });
  sb.sandbox.document.dispatchEvent(metaC);
  await new Promise((r) => setImmediate(r));
  assert.equal(metaC.defaultPrevented, true);
  assert.equal(sb.clipboardWrites.length, 2);

  // Ctrl+C fora de #page-logs não interfere
  pageLogs.classList.remove("active");
  const outsideC = makeEvent("keydown", { key: "c", ctrlKey: true });
  sb.sandbox.document.dispatchEvent(outsideC);
  assert.equal(outsideC.defaultPrevented, false);
  assert.equal(sb.clipboardWrites.length, 2);
  pageLogs.classList.add("active");

  // Ctrl+C com foco em INPUT não interfere
  const fakeInput = makeMockElement("search", "INPUT");
  sb.setActiveElement(fakeInput);
  const inputC = makeEvent("keydown", { key: "c", ctrlKey: true });
  sb.sandbox.document.dispatchEvent(inputC);
  assert.equal(inputC.defaultPrevented, false);
  sb.setActiveElement(sb.elements.get("log-output"));

  // Escape bloqueado quando .fluent-dialog-overlay está aberto
  const modalOverlay = makeMockElement("modal-any");
  modalOverlay.style.display = "flex";
  sb.overlays.push(modalOverlay);
  const escWithModal = makeEvent("keydown", { key: "Escape" });
  sb.sandbox.document.dispatchEvent(escWithModal);
  assert.equal(escWithModal.defaultPrevented, false);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 2]);
  sb.overlays.length = 0;

  // Escape bloqueado quando onboarding wizard está aberto
  sb.sandbox.window.openOnboardingWizard("manual");
  const escWithWizard = makeEvent("keydown", { key: "Escape" });
  sb.sandbox.document.dispatchEvent(escWithWizard);
  assert.equal(escWithWizard.defaultPrevented, false);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 2]);
  vm.runInContext("onboardingWizard.dismiss();", sb.sandbox);

  // Escape limpa seleção quando nenhum modal está aberto
  const escClean = makeEvent("keydown", { key: "Escape" });
  sb.sandbox.document.dispatchEvent(escClean);
  assert.equal(escClean.defaultPrevented, true);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, []);
});

// ---------------------------------------------------------------------------
// 7. Estabilidade no auto-refresh e limpeza na troca/limpeza/rotação de log
// ---------------------------------------------------------------------------
test("S-07: auto-refresh idempotente preserva DOM/seleção, append preserva seleção, troca/limpeza/rotação limpam seleção", async (t) => {
  const sb = createLogsSandbox();
  t.after(() => sb.cleanup());

  await sb.sandbox.window.loadLogs(false);
  const output = sb.elements.get("log-output");
  const selectTarget = sb.elements.get("select-log-target");
  const btnClearLog = sb.elements.get("btn-clear-log");

  sb.sandbox.window.handleLogLineClick(1);
  sb.sandbox.window.handleLogLineClick(3, { ctrlKey: true });

  // Auto-refresh com conteúdo idêntico NÃO reescreve innerHTML e preserva seleção
  output.resetInnerHTMLSetCount();
  await sb.sandbox.window.loadLogs(true);
  assert.equal(output._innerHTMLSetCount, 0, "loadLogs(true) idêntico não deve reescrever output.innerHTML");
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 3]);

  // Auto-refresh com novas linhas no final preserva seleção cujos índices mantêm texto idêntico
  sb.logContentByTarget.daemon += "\n[2026-12-30 10:00:06] [INFO] New appended line";
  await sb.sandbox.window.loadLogs(true);
  assert.equal(output._innerHTMLSetCount, 1);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [1, 3]);

  // Rotação/deslizamento de janela (conteúdo nos índices selecionados divergiu) limpa seleção
  sb.logContentByTarget.daemon = [
    "[2026-12-30 10:05:00] [INFO] Rotated line 0",
    "[2026-12-30 10:05:01] [INFO] Rotated line 1",
    "[2026-12-30 10:05:02] [INFO] Rotated line 2",
    "[2026-12-30 10:05:03] [INFO] Rotated line 3",
  ].join("\n");
  await sb.sandbox.window.loadLogs(true);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, []);

  // Trocar select-log-target (daemon -> bridge) limpa seleção
  sb.sandbox.window.handleLogLineClick(0);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [0]);
  selectTarget.value = "bridge";
  selectTarget.dispatchEvent(makeEvent("change"));
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, []);
  assert.equal(sb.sandbox.window.getSelectedLogLinesState().target, "bridge");

  // Clicar em #btn-clear-log limpa seleção e log
  sb.sandbox.window.handleLogLineClick(0);
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, [0]);
  btnClearLog.dispatchEvent(makeEvent("click"));
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(sb.sandbox.window.getSelectedLogLinesState().selectedIndices, []);
});

// ---------------------------------------------------------------------------
// 8. Paridade i18n.js (R10) e refreshDynamicUI()
// ---------------------------------------------------------------------------
test("S-08: i18n.js tem paridade 1:1 das 6 chaves em pt-BR e en-US e refreshDynamicUI() atualiza botão imediatamente", async (t) => {
  const sb = createLogsSandbox({ initialLang: "pt-BR" });
  t.after(() => sb.cleanup());

  const expectedKeys = [
    "logs.btn_copy_selected",
    "logs.btn_copy_selected_count",
    "logs.btn_clear_selection",
    "logs.selection_hint",
    "logs.toast_copied_line_one",
    "logs.toast_copied_lines_many",
  ];

  const dicts = vm.runInContext("({ en: CHRONO_LOCALES['en-US'], pt: CHRONO_LOCALES['pt-BR'] })", sb.sandbox);
  for (const key of expectedKeys) {
    assert.equal(typeof dicts.en[key], "string", `Chave ausente em en-US: ${key}`);
    assert.ok(dicts.en[key].length > 0, `Chave vazia em en-US: ${key}`);
    assert.equal(typeof dicts.pt[key], "string", `Chave ausente em pt-BR: ${key}`);
    assert.ok(dicts.pt[key].length > 0, `Chave vazia em pt-BR: ${key}`);
  }
  assert.deepEqual(Object.keys(dicts.en).sort(), Object.keys(dicts.pt).sort(), "Paridade total en-US/pt-BR preservada");

  await sb.sandbox.window.loadLogs(false);
  sb.sandbox.window.handleLogLineClick(0);
  sb.sandbox.window.handleLogLineClick(2, { ctrlKey: true });

  const btnCopySelected = sb.elements.get("btn-copy-selected-log");
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (2)");

  sb.sandbox.applyLanguage("en-US", true);
  assert.equal(btnCopySelected.textContent, "Copy selected (2)");

  sb.sandbox.applyLanguage("pt-BR", true);
  assert.equal(btnCopySelected.textContent, "Copiar selecionadas (2)");
});

// ---------------------------------------------------------------------------
// 9. Marcação HTML e CSS tema-safe + user-select (R10 / S-20)
// ---------------------------------------------------------------------------
test("S-09: index.html e styles.css habilitam user-select: text, estilizam .log-line.selected para claro/escuro e evitam hex hardcoded", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  // HTML markup esperado
  assert.ok(html.includes('id="log-selection-actions"'));
  assert.ok(html.includes('id="log-selection-hint"'));
  assert.ok(html.includes('id="btn-copy-selected-log"'));
  assert.ok(html.includes('id="btn-clear-log-selection"'));
  assert.ok(html.includes('id="btn-copy-log"'), "#btn-copy-log deve ser mantido inalterado");
  assert.match(html, /<pre[^>]*id="log-output"[^>]*tabindex="0"[^>]*aria-multiselectable="true"/);

  // CSS: user-select: text liberado em .terminal-body
  assert.match(css, /\.terminal-body,\s*\.terminal-body\s*\*\s*\{[^}]*user-select:\s*text;/s);

  // CSS: .log-line.selected para tema escuro e [data-theme="light"]
  assert.match(css, /\.log-line\.selected\s*\{[^}]*background:\s*rgba\(/s);
  assert.match(css, /\[data-theme="light"\]\s*\.log-line\.selected\s*\{[^}]*background:\s*rgba\(/s);

  // Extrai bloco novo entre .terminal-header-right e .terminal-badge e bloco de .log-line até .log-ts
  const selectionStart = css.indexOf(".terminal-header-right");
  const selectionEnd = css.indexOf(".terminal-badge");
  assert.ok(selectionStart !== -1 && selectionEnd > selectionStart);
  const selectionCss = css.slice(selectionStart, selectionEnd);

  const logLineStart = css.indexOf("/* Syntax tags in log viewer */");
  const logLineEnd = css.indexOf(".log-ts {");
  assert.ok(logLineStart !== -1 && logLineEnd > logLineStart);
  const logLineCss = css.slice(logLineStart, logLineEnd);

  const addedCss = `${selectionCss}\n${logLineCss}`;
  assert.ok(
    !addedCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    "Novas regras CSS não devem usar hex hardcoded em background/background-color"
  );
});
