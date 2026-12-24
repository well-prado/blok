// The errors of a BLOK page app that no page of its own can show (BLOK-254). `blokctl` serves this
// file and puts it before the app's bundle on every page. Without it, a visit answered with
// something that is not a page opens Inertia's white window with the raw answer inside.
//
// - A visit that finds the app down or starting waits for `/ready`, a minute at most, and opens the page again, once.
//   After that there is a button: an error never repeats by itself (docs/guides/modular-projects.md).
// - A write is never sent again. The notice says it may not have been saved.
// - A page that crashed, or whose files did not load, says so and offers a reload.
//
// The app wins: a listener of its own that calls `preventDefault()` on `inertia:httpException` or
// `inertia:networkError` keeps this quiet. Colors: the `--blok-notice-*` properties below.
(() => {
  const SLOW_MS = 4000;
  const READY_MS = 60000;
  const ASK_MS = 2000;
  const AGAIN_MS = 60000;
  const KEY = "blok.reopened";
  const TEXT = {
    en: {
      slow: "Still loading. The app may be starting.",
      waking: ["Opening the app", "It was idle and is starting now. The page opens by itself."],
      down: ["The app did not answer", "It may be restarting. Try again in a moment."],
      offline: ["No connection", "The app could not be reached. Check your internet and try again."],
      unsaved: ["We could not confirm it was saved", "The app did not answer. Check whether it was saved before sending it again."],
      failed: ["Something went wrong", "The app could not finish this. Try again, and if it goes on, tell whoever runs it."],
      denied: ["You do not have access to this", ""],
      missing: ["This page does not exist", ""],
      many: ["Too many tries in a row", "Wait a minute and try again."],
      crashed: ["This page stopped working", "Reload it to go on. What was already saved is safe."],
      lost: ["This page did not load", "Part of it did not arrive. Reload it to try again."],
      part: "Part of this page did not load.",
      again: "Try again", reload: "Reload the page", back: "Go back", cancel: "Cancel", close: "Close",
    },
    pt: {
      slow: "Ainda carregando. O aplicativo pode estar iniciando.",
      waking: ["Abrindo o aplicativo", "Ele estava em repouso e está iniciando. A página abre sozinha."],
      down: ["O aplicativo não respondeu", "Ele pode estar reiniciando. Tente de novo em instantes."],
      offline: ["Sem conexão", "Não foi possível falar com o aplicativo. Confira sua internet e tente de novo."],
      unsaved: ["Não deu para confirmar se foi salvo", "O aplicativo não respondeu. Confira se foi salvo antes de enviar de novo."],
      failed: ["Algo deu errado", "O aplicativo não conseguiu concluir. Tente de novo e, se continuar, avise quem cuida dele."],
      denied: ["Você não tem acesso a isto", ""],
      missing: ["Esta página não existe", ""],
      many: ["Muitas tentativas seguidas", "Espere um minuto e tente de novo."],
      crashed: ["Esta página parou de funcionar", "Recarregue para continuar. O que já foi salvo está seguro."],
      lost: ["Esta página não carregou", "Uma parte dela não chegou. Recarregue para tentar de novo."],
      part: "Parte desta página não carregou.",
      again: "Tentar de novo", reload: "Recarregar a página", back: "Voltar", cancel: "Cancelar", close: "Fechar",
    },
  };
  const t = TEXT[/^pt\b/i.test(document.documentElement.lang || navigator.language) ? "pt" : "en"];
  const CSS = `
    dialog, .bar { font: inherit; color: var(--blok-notice-text, CanvasText); background: var(--blok-notice-bg, Canvas);
      border: 1px solid var(--blok-notice-border, color-mix(in srgb, currentColor 16%, transparent)); box-sizing: border-box; }
    dialog { width: min(26rem, calc(100vw - 2rem)); padding: 1.5rem; border-radius: var(--blok-notice-radius, 12px); }
    dialog::backdrop { background: rgb(0 0 0 / .55); }
    h2 { font-size: 1.125rem; line-height: 1.5rem; font-weight: 600; margin: 0; }
    p { margin: .5rem 0 0; line-height: 1.5; overflow-wrap: anywhere; }
    small { display: block; margin-top: .75rem; opacity: .65; overflow-wrap: anywhere; }
    .do { display: flex; flex-wrap: wrap; gap: .5rem; margin-top: 1.25rem; }
    button { font: inherit; font-weight: 500; min-height: 2.5rem; padding: 0 1rem; border-radius: calc(var(--blok-notice-radius, 12px) - 4px);
      border: 1px solid color-mix(in srgb, currentColor 24%, transparent); background: transparent; color: inherit; cursor: pointer; }
    button.main { border-color: transparent; background: var(--blok-notice-accent, CanvasText); color: var(--blok-notice-accent-text, Canvas); }
    button:focus-visible { outline: 2px solid var(--blok-notice-focus, Highlight); outline-offset: 2px; }
    .run { height: 3px; margin-top: 1.25rem; overflow: hidden; border-radius: 3px; background: color-mix(in srgb, currentColor 14%, transparent); }
    .run i { display: block; width: 30%; height: 100%; border-radius: 3px; background: var(--blok-notice-focus, currentColor); animation: run 1.4s ease-in-out infinite alternate; }
    @keyframes run { to { transform: translateX(233%); } }
    @media (prefers-reduced-motion: reduce) { .run i { animation: none; width: 100%; } }
    .bar { position: fixed; z-index: 2147483000; left: 50%; bottom: max(1rem, env(safe-area-inset-bottom)); transform: translateX(-50%);
      display: flex; align-items: center; gap: .75rem; width: max-content; max-width: calc(100vw - 2rem); padding: .5rem .5rem .5rem 1rem; border-radius: var(--blok-notice-radius, 12px); box-shadow: 0 6px 24px rgb(0 0 0 / .18); }
    .bar.plain { padding: .625rem 1rem; }
    .bar button { min-height: 2rem; padding: 0 .75rem; flex: none; }`;

  let shadow = null;
  let bar = null;
  let dialog = null;
  /** Bumped by each new dialog and by closing one, so a wait that was given up opens nothing. */
  let turn = 0;

  const el = (tag, props, ...inside) => {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...inside);
    return node;
  };
  // A shadow root: the app's CSS does not reach in. An adopted sheet: a strict style-src allows it.
  const root = () => {
    if (!shadow) {
      const host = el("div", { id: "blok-notice" });
      shadow = host.attachShadow({ mode: "open" });
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(CSS);
      shadow.adoptedStyleSheets = [sheet];
    }
    if (!shadow.host.isConnected) document.body.append(shadow.host);
    return shadow;
  };
  const closeBar = () => { bar?.remove(); bar = null; };
  const showBar = (kind, text, buttons = []) => {
    closeBar();
    bar = el("div", { className: buttons.length ? "bar" : "bar plain", role: "status" }, el("span", {}, text), ...buttons.map(button));
    bar.dataset.kind = kind;
    root().append(bar);
  };
  const button = ([label, run, main]) => {
    const b = el("button", { type: "button", className: main ? "main" : "" }, label);
    b.addEventListener("click", run);
    return b;
  };
  const closeDialog = () => { turn++; dialog?.remove(); dialog = null; };
  const showDialog = ([title, text], { code, busy, buttons }) => {
    closeBar();
    closeDialog();
    const h = el("h2", { id: "title" }, title);
    dialog = el("dialog", {}, h);
    dialog.setAttribute("aria-labelledby", "title");
    if (text) dialog.append(el("p", {}, text));
    if (code) dialog.append(el("small", {}, code));
    if (busy) dialog.append(el("div", { className: "run" }, el("i", {})));
    dialog.append(el("div", { className: "do" }, ...buttons.map(button)));
    dialog.addEventListener("cancel", (e) => { e.preventDefault(); closeDialog(); });
    root().append(dialog);
    dialog.showModal();
    return turn;
  };

  /** Asks for up to READY_MS whether the app answers, while `wanted()`. An edge may hold one question that long. */
  const ready = async (wanted) => {
    const until = Date.now() + READY_MS;
    while (wanted() && Date.now() < until) {
      try { if ((await fetch("/ready", { cache: "no-store", signal: AbortSignal.timeout(until - Date.now()) })).ok) return true; } catch { if (navigator.onLine === false) return false; }
      await new Promise((r) => setTimeout(r, ASK_MS));
    }
    return false;
  };
  /** True the first time `url` fails; false when it was opened again by itself a moment ago. */
  const firstTime = (url) => {
    try {
      const last = JSON.parse(sessionStorage.getItem(KEY) || "null");
      if (last && last.url === url && Date.now() - last.at < AGAIN_MS) return false;
      sessionStorage.setItem(KEY, JSON.stringify({ url, at: Date.now() }));
      return true;
    } catch { return false; }
  };
  const open = (url) => {
    const to = new URL(url, location.href);
    // The same address with a #fragment would only scroll.
    if (to.pathname + to.search === location.pathname + location.search) location.reload();
    else location.assign(to.href);
  };
  /** Waits for the app, then opens the page; what failed stays on screen when the app does not come. */
  const reopen = async (url, failed) => {
    const mine = showDialog(t.waking, { busy: true, buttons: [[t.cancel, closeDialog]] });
    const up = await ready(() => mine === turn);
    if (mine !== turn) return;
    if (up) open(url);
    else failed();
  };

  /** The visit the person is waiting for: not a prefetch, a poll or a deferred prop. */
  let visit = null;
  let slow = 0;
  const done = () => { clearTimeout(slow); visit = null; if (bar?.dataset.kind === "slow") closeBar(); };
  document.addEventListener("inertia:start", ({ detail }) => {
    if (detail.visit.async || detail.visit.prefetch) return;
    done();
    visit = detail.visit;
    slow = setTimeout(() => showBar("slow", t.slow), SLOW_MS);
  });
  document.addEventListener("inertia:finish", ({ detail }) => { if (detail.visit.id === visit?.id) done(); });
  document.addEventListener("inertia:success", () => { if (bar?.dataset.kind === "part") closeBar(); });

  const KIND = { 401: "denied", 403: "denied", 404: "missing", 429: "many" };
  const say = (status, data) => {
    const [title, text] = t[KIND[status] ?? "failed"];
    const own = status < 500 && typeof data?.message === "string" ? data.message : "";
    const code = [status >= 400 ? status : "", typeof data?.error === "string" && /^[\w.-]{1,64}$/.test(data.error) ? data.error : ""].filter(Boolean).join(" ");
    return [[title, own || text], code];
  };
  /** `down`: nothing of the app answered (it is starting, restarting or out of reach). */
  const failed = (down, status, data) => {
    if (!visit) return showBar("part", t.part, [[t.reload, () => location.reload(), true], [t.close, closeBar]]);
    const url = String(visit.url);
    const read = String(visit.method).toLowerCase() === "get";
    const [words, code] = say(status, data);
    if (!read) {
      showDialog(down ? t.unsaved : words, { code, buttons: [[t.back, closeDialog, true]] });
      return;
    }
    const again = () => reopen(url, stop);
    const stop = () => showDialog(down ? (navigator.onLine === false ? t.offline : t.down) : words, {
      code, buttons: [...(KIND[status] && status !== 429 ? [] : [[t.again, again, true]]), [t.back, closeDialog]],
    });
    if (down && navigator.onLine !== false && firstTime(url)) again();
    else stop();
  };
  const listen = () => {
    document.addEventListener("inertia:httpException", (e) => {
      const { status, headers, data } = e.detail.response;
      // A page of the app's own (blok.json `inertia.errorPage`): Inertia shows it.
      if (e.defaultPrevented || headers?.["x-inertia"]) return;
      e.preventDefault();
      failed([502, 503, 504].includes(status), status, data);
    });
    document.addEventListener("inertia:networkError", (e) => {
      if (e.defaultPrevented) return;
      e.preventDefault();
      failed(true, 0, null);
    });
  };
  // After the app's bundle ran, so its own listeners come first and may take the error.
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", listen);
  else listen();

  // A page that crashed leaves its root empty: a render error no boundary caught, or files that did not load.
  const empty = () => { const app = document.getElementById("app"); return app !== null && app.childElementCount === 0; };
  let booted = false;
  document.addEventListener("inertia:navigate", () => { booted = true; });
  const crashed = (words = t.crashed) => setTimeout(() => {
    if (empty() && !dialog) showDialog(words, { buttons: [[t.reload, () => location.reload(), true]] });
  }, booted ? 200 : 2000);
  addEventListener("error", (e) => {
    if (!(e.target instanceof Element)) crashed();
    else if (e.target.tagName === "SCRIPT") crashed(t.lost);
  }, true);
  addEventListener("unhandledrejection", () => crashed());
  // A page's own file is gone (a new deploy) or did not arrive: a full load brings the current ones, once,
  // and only when the app answers: this page is still on screen, a full load of an app that is down is not.
  addEventListener("vite:preloadError", () => {
    const url = String(visit?.url ?? location.href);
    const stop = () => showDialog(t.lost, { buttons: [[t.reload, () => reopen(url, stop), true]] });
    if (firstTime(url)) reopen(url, stop);
    else stop();
  });
})();
