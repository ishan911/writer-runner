"use strict";
// The batch review page. Everything drawn comes from the database or from a
// model's answer, so every value goes through esc() or textContent.
const $ = (id) => document.getElementById(id);
const esc = (v) => String(v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const tb = $("tb"), pop = $("pop"), view = $("view");
const PAGE = 100; // rows drawn at once; the filters and counts are over all of them

let rows = [], batch = null, limits = {}, filter = "all", scope = "batch", sortKey = null, sortDown = true, shown = PAGE, pinned = null;
const open = new Set(); // rows whose tags are unfolded
const dirty = new Set(); // prompts typed in and not saved
let cache = new Map(); // "text:1" / "screenshots:1" → a promise; emptied on refresh

// The site this page is for. Every request names it (for_site, mod.rs), so a tab
// left open on one site never changes another.
/** Approve puts the game on this site at once: no review after it. */
const PUBLISHES = !!document.body.dataset.publish;
const SITE = { "X-Writer-Site": document.body.dataset.site };

async function api(path, body) {
  // X-Writer-Page tells the server this page is asking (own_page, mod.rs).
  const res = await fetch(path, body === undefined ? { headers: SITE } : { method: "POST", headers: { "Content-Type": "application/json", "X-Writer-Page": "1", ...SITE }, body: JSON.stringify(body) });
  if (res.status === 401) {
    toast("You have been logged out. Opening the admin…", "warn");
    setTimeout(() => (location.href = document.body.dataset.login), 1200);
    throw new Error("logged out");
  }
  if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || "The server did not answer. Try again.");
  return res.json();
}

/** One request per row until the next refresh, however often it is hovered. */
function get(kind, id) {
  const key = kind + ":" + id;
  if (!cache.has(key)) {
    const p = api(`/api/drafts/${id}/${kind}`);
    p.catch(() => cache.delete(key));
    cache.set(key, p);
  }
  return cache.get(key);
}

// Filament's notification card, as in the bsfg admin (owner, 2026-12-26: "a
// bubble like in bsfg admin panel"): top right, white with a tint of its
// colour, its heroicon, a close button. Replaces the full-width bar of
// 2026-12-25. Failures stay longer, as they need reading.
const TOAST_ICON = {
  ok: "M9 12.75 11.25 15 15 9.75M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Z",
  warn: "M12 9v3.75m9-.75a9 9 0 1 1-18 0 9 9 0 0 1 18 0Zm-9 3.75h.008v.008H12v-.008Z",
  bad: "m9.75 9.75 4.5 4.5m0-4.5-4.5 4.5M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Z",
};
const svg = (d, cls) => `<svg class="${cls}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><path stroke-linecap="round" stroke-linejoin="round" d="${d}"/></svg>`;

function toast(t, kind = "ok") {
  const el = $("toast");
  el.innerHTML = `<div class="toast-card">${svg(TOAST_ICON[kind] || TOAST_ICON.ok, "ti")}<p>${esc(t)}</p><button class="tx" aria-label="Close">${svg("M6 18 18 6M6 6l12 12", "")}</button></div>`;
  el.className = `toast ${kind} show`;
  el.querySelector(".tx").onclick = () => el.classList.remove("show");
  clearTimeout(toast.t);
  toast.t = setTimeout(() => el.classList.remove("show"), kind === "bad" ? 8000 : 5000);
}

async function load() {
  $("refresh").disabled = true;
  try {
    const d = await api("/api/rows");
    rows = d.rows;
    order();
    limits = d.limits;
    cache = new Map();
    drawn.clear();
    render();
    return true;
  } catch (e) {
    if (!rows.length) tb.innerHTML = `<tr><td colspan="11" class="none">${esc(e.message)}</td></tr>`;
    toast(e.message, "bad");
    return false;
  } finally {
    $("refresh").disabled = false;
  }
}

/** Being written on top, then the newest text first; a row stays put while it is written. */
function order() {
  const busy = (r) => (isBusy(r) ? 1 : 0);
  rows.sort((a, b) => busy(b) - busy(a) || (a.at < b.at ? 1 : a.at > b.at ? -1 : b.id - a.id));
}
const isBusy = (r) => r.status === "running" || r.status === "queued";

// ---- which rows, in which order ------------------------------------------

// An approved text leaves the list once Approve is pressed (owner, 2026-12-26):
// the list is what is still to check. It stays under "Sent to game approval",
// which is where Undo is.
const open_ = (r) => r.status !== "sent";
const FILTERS = { all: open_, clean: (r) => open_(r) && r.clean, flag: (r) => open_(r) && r.flagged, fail: (r) => r.status === "attention" && r.ai === null, sent: (r) => r.status === "sent" };
const tags = (r) => r.added.length + r.suggested.length;
// "Added" used to count the game's own tags (mostly from the F95 import) with
// what the AI found, so a queued game showed 30-60 tags in a blink and looked
// like research had been skipped (Danny, 2026-12-26). The two are split, and
// the AI's lines wait for its tags: they reach the draft with the writing step.
const onGame = (r) => r.added.filter((t) => t.on_game);
const found = (r) => r.added.filter((t) => !t.on_game);
const tagsPending = (r) => isBusy(r) && !found(r).length && !r.suggested.length;
const KEYS = {
  game: (r) => r.game.toLowerCase(), ai: (r) => r.ai, words: (r) => r.words, quality: (r) => r.quality,
  tags, shots: (r) => r.shots, meta: (r) => (r.meta_ok ? 1 : 0),
};

// The current batch's games, or the earlier ones. Danny checks a batch while it
// is written; with every text since the start on one list, that list only grew
// (owner, 2026-12-22). Earlier texts stay a click away, nothing is hidden for good.
// Before any batch was started here there is no split.
// The list is the last batch Generate opened (batch.view), not the one the bar
// follows: a batch Regenerate opened holds only the regenerated games, and as
// the list it hid all the others (Danny, 2026-12-23).
const split = () => !!batch && batch.view != null;
const inBatch = (r) => split() && r.run === batch.view;
const scoped = () => (split() ? rows.filter((r) => inBatch(r) === (scope === "batch")) : rows);

function visible() {
  const list = scoped().filter(FILTERS[filter]);
  if (!sortKey) return list; // as order() left them
  const key = KEYS[sortKey];
  return list.sort((a, b) => {
    const x = key(a), y = key(b);
    if (x === y) return 0;
    if (x === null || y === null) return x === null ? 1 : -1; // no value: last either way
    return (x < y ? -1 : 1) * (sortDown ? -1 : 1);
  });
}

// ---- drawing ---------------------------------------------------------------

const STEPS = ["Research", "Writing", "Humanising", "AI score check"];

/**
 * The bar under the steps (Danny's mockup): how far the game is, amber while it
 * is written, green and 100% once it has a text. Running: the same live
 * estimate as the status label, ticking with it. Stopped part-way: the steps
 * it got through. Waiting for a slot: 0.
 */
function done(r) {
  if (r.status === "running") return percent(r);
  if (r.status === "ready" || r.status === "sent" || (r.status === "attention" && r.ai !== null)) return 100;
  if (r.status === "queued") return 0;
  return Math.round((100 * Math.min(r.stage + (r.status === "waiting" ? 1 : 0), STEPS.length)) / STEPS.length);
}

function progress(r) {
  const p = done(r), full = p >= 100;
  return `<div class="pcol"><div class="prog">` + STEPS.map((name, i) => {
    const done = r.status === "ready" || r.status === "sent" || i < r.stage || (i === r.stage && r.status === "waiting");
    if (done) return `<span class="dot d" title="${name}: done">&#10003;</span>`;
    if (i === r.stage && r.status === "running") return `<span class="dot s" title="${name}: running"><i></i></span>`;
    // A finished text that needs a look has been through every step.
    if (i === r.stage && r.status === "attention") return r.ai !== null ? `<span class="dot d" title="${name}: done">&#10003;</span>` : `<span class="dot x" title="${name}: stopped here">!</span>`;
    return `<span class="dot" title="${name}"></span>`;
  }).join("") + `</div><div class="pline" role="progressbar" aria-label="Progress" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${p}">` +
    `<div class="pb${full ? " full" : ""}"><i data-bar="${r.id}" style="width:${p}%"></i></div><span class="pn${full ? " full" : ""}" data-pn="${r.id}">${p}%</span></div></div>`;
}

function score(r) {
  if (r.ai === null) return `<span class="dim">not checked</span>`;
  const p = (name, n, level) => `<div class="p ${level}"><span>${name}</span><span>${n}%</span></div>`;
  const over = r.ai > limits.target_ai;
  const c = r.classes;
  // One number from this site's detector: no split to show.
  if (!c) return `<div class="stack ai">${p("AI", r.ai, over ? "bad" : "good")}</div>`;
  const level = (n) => (n >= 20 ? "bad" : n >= 5 ? "warm" : "");
  return `<div class="stack ai">${p("AI", c.ai, level(c.ai))}${p("Mixed", c.mixed, level(c.mixed))}${p("Human", c.human, over ? "bad" : "good")}</div>`;
}

function when(at) {
  const d = new Date(at);
  return isNaN(d) ? "" : d.toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
}

function row(r) {
  const letters = esc(r.game.slice(0, 2).toUpperCase());
  const cover = r.cover ? `<img class="cover" src="${esc(r.cover)}" alt="" loading="lazy" data-letters="${letters}" data-full="${esc(r.cover_full)}">` : `<span class="cover">${letters}</span>`;
  const words = r.words < limits.min_words ? "bad" : r.words < limits.words_ok ? "warm" : "";
  const quality = r.quality === null ? `<span class="dim">none</span>` : `<span class="pill ${r.quality >= 7 ? "good" : r.quality >= 4 ? "warm" : "bad"}">${r.quality}/10</span>`;
  const n = tags(r), wait = tagsPending(r), low = !wait && n < limits.min_tags;
  const state = { ready: r.clean ? "good" : r.blocked ? "warm" : "info", sent: "good", running: "warm", attention: "bad" }[r.status] || "warm";
  // Why a finished text is not under Clean, which nothing else on the row says in words.
  const reason = r.blocked || (r.status === "ready" && r.problem);
  const why = reason ? `<div class="dim">${esc(reason)}</div>` : "";
  const tagLine = (name, count, cls, title) => `<button class="p ${cls}" data-do="tags" aria-expanded="${open.has(r.id)}" title="${title}"><span>${name}</span><span>${count}</span></button>`;
  const later = `<span class="dim">after research</span>`;
  const label = r.status === "running" ? `${esc(r.label)} <span class="pct" data-pct="${r.id}">${percent(r)}%</span>` : esc(r.label);
  return `<tr class="row ${r.status}" data-id="${r.id}">
    <td><input type="checkbox" data-sel aria-label="Select ${esc(r.game)}"${isBusy(r) ? " disabled" : ""}></td>
    <td><div class="game">${cover}<div><div class="gname" title="${esc(r.game)}">${esc(r.game)}</div><div class="dim">${esc([r.engine, when(r.at)].filter(Boolean).join(" · "))}</div></div></div></td>
    <td>${progress(r)}</td>
    <td>${score(r)}</td>
    <td>${r.words || r.status === "attention" ? `<button class="num ${words}" data-pop="text" aria-label="${r.words} words, show the text">${r.words}</button>` : `<span class="dim">…</span>`}</td>
    <td>${quality}</td>
    <td><div class="stack tg">${tagLine("On game", onGame(r).length, "", "Tags the game already had before the AI")}${wait ? later : tagLine("Found", "+" + found(r).length, "", "Tags the AI found and approved: Approve puts them on the game")}${wait ? "" : tagLine("Suggested", "+" + r.suggested.length, "dash", "Tags the AI is less sure of: click one to add it")}${wait ? "" : tagLine("Total", n, low ? "bad" : "good", "Every tag, on the game, found and suggested")}${deeperButton(r)}</div></td>
    <td><button class="num ${r.shots ? "" : "bad"}" data-pop="screenshots" aria-label="${r.shots} screenshots, show them">${r.shots}</button></td>
    <td>${isBusy(r) && !r.meta_ok ? `<span class="dim">…</span>` : `<button class="pill ${r.meta_ok ? "good" : "warm"}" data-pop="meta" aria-label="${esc(r.meta)}, show the meta title and description">${r.meta_ok ? "&#10003; " : ""}${esc(r.meta)}</button>`}</td>
    <td><span class="pill ${state}">${label}</span>${why}</td>
    <td><div class="acts">${buttons(r)}</div></td></tr>` + (open.has(r.id) ? `<tr class="detail"><td colspan="11">${chips(r)}</td></tr>` : "");
}

/** Under the tags of a finished text that is not sent yet. */
function deeperButton(r) {
  if (r.deeper === "running") return `<button class="deep" disabled><span class="mini"></span>Researching…</button>`;
  if (!can.deeper(r)) return "";
  const last = r.deeper === "failed" ? "The last search failed. Click to try again" : r.deeper === "done" ? `The last search found ${plural(r.fresh.length, "tag", "tags")}` : "A paid web search for more tags. The text is not touched";
  return `<button class="deep" data-do="deeper" title="${last}">Research deeper</button>`;
}

const BIN = `<svg viewBox="0 0 20 20" width="18" height="18" aria-hidden="true"><path d="M4 6h12M8 6V4h4v2M6 6l1 10h6l1-10M9 9v5M11 9v5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>`;

function buttons(r) {
  const off = isBusy(r) || r.deeper === "running" ? " disabled" : "";
  const main = r.status === "sent"
    ? `<button class="btn sm" data-do="undo"${r.can_undo ? "" : ' disabled title="Approved before Undo existed, so the old text was not kept"'}>Undo</button>`
    : `<button class="btn sm go" data-do="approve"${can.approve(r) ? "" : " disabled"}${r.blocked ? ` title="Can't be published: ${esc(r.blocked)}"` : ""}>Approve</button><button class="btn sm re" data-do="regenerate"${off}>Regenerate</button>`;
  return `${main}<button class="btn sm" data-do="view">View</button><button class="bin" data-do="delete" title="Delete the text" aria-label="Delete the text of ${esc(r.game)}"${off}>${BIN}</button>`;
}

function chips(r) {
  // A sent text's tags are on the game already; a busy one's are about to change.
  const fixed = r.status === "sent" || isBusy(r);
  const chip = (t, cls, title) => t.on_game || fixed
    ? `<span class="chip ${t.on_game ? "" : cls}">${esc(t.name)}</span>`
    : `<button class="chip ${cls}${r.fresh.includes(t.id) ? " new" : ""}" data-tag="${t.id}" data-accept="${cls === "sg"}" title="${title}">${esc(t.name)}</button>`;
  const list = (tags, cls, title) => tags.map((t) => chip(t, cls, title)).join("") || `<span class="dim">none</span>`;
  return `<div class="chips" data-draft="${r.id}"><b>On game</b>${list(onGame(r), "ok", "")}<b>Found</b>${list(found(r), "ok", "Approve puts it on the game. Click to take it back")}<b>Suggested</b>${list(r.suggested, "sg", "Click to add it")}</div>`;
}

/** The rows on screen, kept while their HTML is the same: a batch changes a few
 *  at a time, and drawing all of them again would reload every picture. */
const drawn = new Map();

function nodes(r) {
  // The ticking number and bar are not a change.
  const html = row(r).replace(/(data-pct="\d+">)\d+/, "$1").replace(/(data-bar="\d+" style="width:)\d+/, "$1").replace(/(data-pn="\d+">)\d+/, "$1").replace(/aria-valuenow="\d+"/, "");
  const old = drawn.get(r.id);
  if (old && old.html === html) return old.els;
  const t = document.createElement("template");
  t.innerHTML = row(r);
  const els = [...t.content.children];
  drawn.set(r.id, { html, els });
  return els;
}

function render() {
  const list = visible();
  const els = list.slice(0, shown).flatMap(nodes);
  if (!els.length) tb.innerHTML = `<tr><td colspan="11" class="none">Nothing here.</td></tr>`;
  else if (els.length !== tb.children.length || els.some((e, i) => tb.children[i] !== e)) tb.replaceChildren(...els);
  $("more").hidden = list.length <= shown;
  $("more").textContent = `Show ${Math.min(PAGE, list.length - shown)} more`;
  for (const t of document.querySelectorAll(".tab")) {
    t.classList.toggle("on", t.dataset.f === filter);
    t.querySelector("b").textContent = scoped().filter(FILTERS[t.dataset.f]).length;
  }
  const mine = split() ? rows.filter((r) => inBatch(r) && open_(r)).length : 0;
  $("scope").hidden = !split();
  for (const b of $("scope").querySelectorAll("button")) {
    b.classList.toggle("on", b.dataset.s === scope);
    b.querySelector("b").textContent = b.dataset.s === "batch" ? mine : rows.filter(open_).length - mine;
  }
  for (const th of document.querySelectorAll("th[data-k]")) {
    const on = th.dataset.k === sortKey;
    th.classList.toggle("on", on);
    th.ariaSort = on ? (sortDown ? "descending" : "ascending") : "none";
  }
  syncSelected();
  const here = scoped(), busy = here.filter(isBusy).length;
  const where = !batch ? "on this page" : scope === "batch" ? "in the latest batch" : "from earlier batches";
  $("sub").textContent = `${here.length} ${here.length === 1 ? "game" : "games"} ${where}${busy ? `, ${busy} still being written` : ""}.`;
}

// ---- the text, with its tag links (added, or a preview) underlined ---------

/** A tag link ("/harem") on the site this page writes for, or null: only http(s) goes into a link. */
function tagUrl(href) {
  try {
    const u = new URL(href, document.body.dataset.url);
    return /^https?:$/.test(u.protocol) ? u.href : null;
  } catch {
    return null;
  }
}

/** Laravel's HTML rebuilt from text nodes: only paragraphs and links survive. */
function textNodes(d) {
  const box = document.createElement("div");
  box.className = "text";
  if (!d.html) {
    for (const p of (d.draft.text || "No text yet.").split(/\n\s*\n/)) box.append(Object.assign(document.createElement("p"), { textContent: p }));
    return box;
  }
  const copy = (from, to) => {
    for (const n of from.childNodes) {
      if (n.nodeType === Node.TEXT_NODE) to.append(n.data);
      else if (n.nodeType === Node.ELEMENT_NODE) {
        const url = n.tagName === "A" ? tagUrl(n.getAttribute("href")) : null;
        const tag = url ? "a" : n.tagName === "P" ? "p" : null;
        const el = tag ? document.createElement(tag) : to;
        // The address on hover; a click opens it beside this page.
        if (url) Object.assign(el, { href: url, title: url, target: "_blank", rel: "noopener" });
        copy(n, el);
        if (tag) to.append(el);
      }
    }
  };
  copy(new DOMParser().parseFromString(d.html, "text/html").body, box);
  return box;
}

function linkCount(d) {
  return d.links === null ? `<span class="links off">Link preview not available</span>` : `<span class="links">Hyperlinks (${Number(d.links)})</span>`;
}

// ---- pop-ups: hover to look, click to keep open ----------------------------

const rowOf = (el) => rows.find((r) => r.id === +el.closest("tr").dataset.id);

async function show(btn) {
  const r = rowOf(btn), kind = btn.dataset.pop;
  show.btn = btn;
  const title = (t) => `<h3>${esc(r.game)} &middot; ${t}</h3>`;
  const head = title(kind === "text" ? `${r.words} words` : kind === "meta" ? "Meta" : `${r.shots} screenshots`);
  // A quick pass over the column would ask for every row on the way.
  await new Promise((ok) => setTimeout(ok, 120));
  if (show.btn !== btn) return;
  place(btn, `<div class="head">${head}</div><div class="dim">Loading…</div>`);
  try {
    // The meta comes with the text (one request, cached for both).
    const d = await get(kind === "meta" ? "text" : kind, r.id);
    if (show.btn !== btn) return;
    if (kind === "text") {
      place(btn, `<div class="head">${head}${linkCount(d)}</div>`, textNodes(d), linkFoot(r, d, pinned === btn));
    } else if (kind === "meta") {
      // Hover to read them without opening View (owner, 2026-12-26). The
      // description's count is against the same limits the badge checks.
      // The text answer is {draft: {meta_title, meta_description, …}, html, links}, as View reads it.
      const len = (s) => [...s].length;
      const titleText = d.draft?.meta_title || "", desc = d.draft?.meta_description || "";
      const n = len(desc), off = n < limits.meta_min || n > limits.meta_max;
      place(btn, `<div class="head">${head}</div><div class="meta-pop"><h4>Meta title <span class="dim">${len(titleText)} characters</span></h4><p>${titleText ? esc(titleText) : '<span class="dim">none</span>'}</p>`
        + `<h4>Meta description <span class="${off ? "bad-n" : "dim"}">${n} characters (${limits.meta_min}–${limits.meta_max})</span></h4><p>${desc ? esc(desc) : '<span class="dim">none</span>'}</p>`
        // On a text still to check only. The pop-up closes when the pointer
        // leaves the badge, so it says to click the badge first.
        + (can.meta(r) ? `<div class="meta-foot"><button class="btn sm" data-meta="${r.id}"${pinned === btn ? "" : " disabled"}>Regenerate meta</button><span class="dim">${pinned === btn ? "A new title and description from the text, by the Meta title prompt: two small AI calls." : "Click the badge to keep this open."}</span></div>` : "")
        + `</div>`);
    } else {
      place(btn, `<div class="head">${head}</div>` + (d.length
        ? `<div class="grid">${d.map((s) => `<a href="${esc(s.full)}" target="_blank" rel="noopener"><img src="${esc(s.thumb)}" alt=""></a>`).join("")}</div>`
        : `<div class="dim">No screenshots on this game.</div>`));
    }
  } catch (e) {
    if (show.btn === btn) place(btn, `<div class="head">${head}</div><div class="dim">${esc(e.message)}</div>`);
  }
}

/** "Add tag links", as under the bsfg editor. Only while Approve is still to come, and where the site can keep them. */
function linkFoot(r, d, kept) {
  if (!can.links(r) || typeof d.linked !== "boolean") return "";
  const say = !kept ? "Click the word count to keep this open."
    : d.linked ? "Links added. Approve sends them with the text."
    : d.links ? "Preview only: Approve sends no links until you add them." : "Approve sends no links until you add them.";
  return `<div class="meta-foot"><button class="btn sm" data-links="${r.id}"${kept ? "" : " disabled"}>Add tag links${d.linked ? " again" : ""}</button><span class="dim">${say}</span></div>`;
}

function place(btn, html, node, foot = "") {
  pop.innerHTML = html;
  if (node) pop.append(node);
  pop.insertAdjacentHTML("beforeend", foot);
  pop.classList.add("show");
  tb.querySelectorAll("[data-pop].on").forEach((e) => e.classList.remove("on"));
  btn.classList.add("on");
  const b = btn.getBoundingClientRect(), w = pop.offsetWidth, h = pop.offsetHeight;
  pop.style.left = Math.min(Math.max(8, b.left + b.width / 2 - w / 2), innerWidth - w - 8) + "px";
  pop.style.top = (b.bottom + 8 + h > innerHeight - 8 ? Math.max(8, b.top - h - 8) : b.bottom + 8) + "px";
}

function hide() {
  show.btn = pinned = null;
  pop.classList.remove("show");
  tb.querySelectorAll("[data-pop].on").forEach((e) => e.classList.remove("on"));
  if (late) render();
  late = false;
}

tb.addEventListener("mouseover", (e) => {
  const b = e.target.closest("[data-pop]");
  if (b && !pinned && show.btn !== b) show(b);
});
tb.addEventListener("mouseout", (e) => {
  if (e.target.closest("[data-pop]") && !pinned) hide();
});
document.addEventListener("click", (e) => {
  if (pinned && !e.target.closest("[data-pop], .pop")) hide();
});
addEventListener("keydown", (e) => e.key === "Escape" && hide());
addEventListener("scroll", (e) => {
  if (show.btn && !(e.target.closest && e.target.closest(".pop"))) hide();
}, true);

// ---- View ------------------------------------------------------------------

async function openView(r) {
  // A connected site has no Content Writer of its own: its game's form instead.
  const { game, draft } = document.body.dataset;
  const [to, label] = r.status !== "sent" && draft ? [draft, "Edit in Content Writer"] : [game, "Open the game"];
  const edit = [to.replace("{id}", r.game_id), label];
  const draw = (d) => {
    view.innerHTML = `<div class="head"><h2>${esc(r.game)}</h2>${d ? linkCount(d) : ""}</div><p class="dim">${r.words} words &middot; ${esc(r.label)}</p>
      <div id="vt" style="margin-top:14px"></div>
      ${d ? `<h4>Meta title</h4><p>${esc(d.draft.meta_title || "none")}</p><h4>Meta description</h4><p>${esc(d.draft.meta_description || "none")}</p>` : ""}
      ${d && d.draft.error ? `<h4>What went wrong</h4><p>${esc(d.draft.error)}</p>` : ""}
      <h4>Tags</h4>${chips(r)}
      <div class="foot">${edit[0] ? `<a class="btn" href="${esc(edit[0])}" target="_blank" rel="noopener">${edit[1]}</a>` : ""}<button class="btn" data-close>Close</button></div>`;
    if (d) $("vt").append(textNodes(d));
    else $("vt").textContent = "Loading…";
  };
  hide();
  draw(null);
  view.showModal();
  try {
    const d = await get("text", r.id);
    if (view.open) draw(d);
  } catch (e) {
    if (view.open) $("vt").textContent = e.message;
  }
}
view.addEventListener("click", (e) => {
  if (e.target === view || e.target.closest("[data-close]")) view.close();
});

// A thumbnail the CDN does not have: the picture as uploaded, then the game's
// first letters. (Error events do not bubble, so caught on the way down.)
tb.addEventListener("error", (e) => {
  const { full, letters } = e.target.dataset;
  if (full && e.target.src !== full) {
    delete e.target.dataset.full;
    e.target.src = full;
  } else if (letters) {
    e.target.replaceWith(Object.assign(document.createElement("span"), { className: "cover", textContent: letters }));
  }
}, true);

// ---- clicks ------------------------------------------------------------------

tb.addEventListener("click", (e) => {
  const b = e.target.closest("[data-pop], [data-do]");
  if (!b) return;
  if (b.dataset.pop) {
    if (pinned === b) return hide();
    // Already up from the hover: keep it. Otherwise (touch, keyboard) open it.
    // Meta and the text draw again once kept, as their buttons work only then.
    pinned = b;
    if (show.btn !== b || b.dataset.pop !== "screenshots") show(b);
  } else if (b.dataset.do === "view") {
    openView(rowOf(b));
  } else if (DO[b.dataset.do]) {
    DO[b.dataset.do]([rowOf(b)]);
  } else {
    const { id } = rowOf(b);
    if (!open.delete(id)) open.add(id);
    hide();
    render();
  }
});
$("scope").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (!b || b.dataset.s === scope) return;
  scope = b.dataset.s;
  filter = "all";
  shown = PAGE;
  selected.clear(); // a bulk action only on games in view
  hide();
  render();
});
$("tabs").addEventListener("click", (e) => {
  const t = e.target.closest(".tab");
  if (!t) return;
  filter = t.dataset.f;
  shown = PAGE;
  hide();
  render();
});
for (const th of document.querySelectorAll("th[data-k]")) {
  th.tabIndex = 0;
  th.title = "Click to sort";
  // Highest first, lowest first, then back to newest first.
  const sort = () => {
    if (sortKey !== th.dataset.k) [sortKey, sortDown] = [th.dataset.k, th.dataset.k !== "game"];
    else if (sortDown === (sortKey !== "game")) sortDown = !sortDown;
    else sortKey = null;
    hide();
    render();
  };
  th.addEventListener("click", sort);
  th.addEventListener("keydown", (e) => e.key === "Enter" && sort());
}
$("more").addEventListener("click", () => {
  shown += PAGE;
  render();
});
$("refresh").addEventListener("click", async () => {
  hide();
  loadStart();
  if (await load()) toast("Game data refreshed");
});

// ---- live: rows and the batch as they change --------------------------------

let late = false; // rows changed under an open pop-up: drawn when it closes
let source = null;
const since = new Map(); // row → [stage, when this page first saw it there]

function live() {
  source = new EventSource("/api/live?site=" + encodeURIComponent(document.body.dataset.site));
  source.onmessage = (e) => {
    const d = JSON.parse(e.data);
    if (d.rows.length || d.gone.length) {
      for (const r of d.rows) searched(rows.find((x) => x.id === r.id), r);
      const gone = new Set([...d.gone, ...d.rows.map((r) => r.id)]);
      rows = rows.filter((r) => !gone.has(r.id)).concat(d.rows);
      for (const r of d.rows) cache.delete("text:" + r.id);
      order();
      if (pop.classList.contains("show")) late = true;
      else render();
    }
    progressBar(d.batch);
  };
  source.onerror = () => {
    // A dropped line is opened again by the browser; a refusal is not. Asking
    // for the rows then says why (logged out, or the runner restarting).
    if (source.readyState !== EventSource.CLOSED) return;
    setTimeout(async () => (await load()) ? live() : setTimeout(live, 10000), 3000);
  };
}

/** A search for more tags that just ended: say so and unfold what it found. */
function searched(was, r) {
  if (!was || was.deeper !== "running" || r.deeper === "running" || !r.deeper) return;
  if (r.fresh.length) open.add(r.id);
  toast(`${r.game}: ` + (r.deeper === "failed" ? "the tag search failed" : r.fresh.length ? `${plural(r.fresh.length, "new tag", "new tags")} suggested` : "no more tags found"));
}

/**
 * How far one game is: each step is an equal share of the bar (Danny,
 * 2026-12-22). Weighting by usual time made research most of it, and as
 * research is often reused or quick, the bar crawled, then jumped from ~20%
 * to ~85%. The usual time of the running step only paces it inside its share.
 */
function percent(r) {
  const usual = batch ? batch.typical : [75000, 10000, 5000, 12000];
  const share = 100 / STEPS.length;
  let s = since.get(r.id);
  if (!s || s[0] !== r.stage) since.set(r.id, (s = [r.stage, Date.now()]));
  // Never full before the step is: a slow one waits at 95% of its share.
  const inStep = Math.min((Date.now() - s[1]) / Math.max(usual[r.stage] || 1, 1), 0.95);
  return Math.floor(share * (r.stage + inStep));
}

const duration = (ms) => (ms < 60000 ? "less than a minute" : `about ${Math.round(ms / 60000)} min`);

function progressBar(b) {
  const was = batch;
  batch = b;
  // A new Generate batch: its games become the list. A regeneration's leaves
  // the list as it is.
  if ((was && was.view) !== (b && b.view)) {
    scope = "batch";
    shown = PAGE;
    render();
  }
  const on = b && (b.status === "running" || b.status === "paused" || b.busy > 0);
  $("runbar").classList.toggle("show", !!on);
  syncGenerate();
  if (on) {
    const stopping = b.status === "cancelled";
    $("runtxt").textContent = stopping ? `Stopping: ${b.busy} still finishing` : `Writing ${b.done} of ${b.total}`;
    $("runfill").style.width = (100 * b.done) / Math.max(1, b.total) + "%";
    $("runleft").textContent = stopping ? "" : duration(b.left_ms) + " left";
    $("runstop").hidden = stopping;
    return;
  }
  // Only a batch this page saw going, not one that ended yesterday.
  if (b && was && was.id === b.id && was.busy > 0) {
    toast(b.status === "cancelled" ? `Stopped. ${b.total - b.written} not written.` : `Batch finished: ${b.written} of ${b.total} written`);
    loadStart();
  }
}

setInterval(() => {
  for (const el of tb.querySelectorAll("[data-pct]")) {
    const r = rows.find((x) => x.id === +el.dataset.pct);
    if (r && r.status === "running") el.textContent = percent(r) + "%";
  }
  for (const el of tb.querySelectorAll("[data-bar]")) {
    const r = rows.find((x) => x.id === +el.dataset.bar);
    if (!r || r.status !== "running") continue;
    const p = percent(r);
    el.style.width = p + "%";
    const n = tb.querySelector(`[data-pn="${r.id}"]`);
    if (n) n.textContent = p + "%";
    el.closest(".pline")?.setAttribute("aria-valuenow", p);
  }
}, 1000);

// ---- Generate ---------------------------------------------------------------

let info = null, howMany = 50, sending = false;
const picked = new Map(); // game id → game, from both lists

const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
const money = (n) => "$" + (n * info.cost_per_game).toFixed(2);

async function loadStart() {
  try {
    info = await api("/api/start");
  } catch (e) {
    info = { problem: e.message };
  }
  syncGenerate();
}

function syncGenerate() {
  const n = picked.size;
  for (const b of document.querySelectorAll(".gn")) b.classList.toggle("on", !n && +b.dataset.n === howMany);
  if (!info) return;
  const take = n || Math.min(howMany, info.waiting || 0);
  const writing = batch && (batch.status === "running" || batch.status === "paused");
  $("genMain").textContent = n ? `Generate ${plural(n, "selected text", "selected texts")}` : `Generate ${plural(take, "text", "texts")}`;
  // The count buttons ask for up to N; Generate takes what qualifies. With 2
  // games waiting, "10" said 10 and the button "Generate 1 texts" with no reason
  // given, which read as a fault (owner, 2026-12-26).
  const short = !n && take > 0 && take < howMany;
  const few = [...picked.values()].filter((g) => g.shots < info.min_screenshots).length;
  // No minimum since 2026-12-26 (bsfg page.min_screenshots 0): then the notes
  // name no screenshot count, which would read "0 or more".
  const min = info.min_screenshots, withShots = min > 0 ? ` with ${min}+ screenshots` : "";
  $("genNote").textContent = info.problem ? info.problem
    : writing ? "A batch is being written"
    : !take ? `No games waiting${withShots}`
    : short ? `Only ${plural(take, "game is", "games are")} waiting${withShots} · about ${money(take)}`
    : `About ${money(take)}` + (n ? (few ? `, ${few} under ${min} screenshots` : ", only the ones ticked") : min > 0 ? `, minimum ${min} screenshots` : "");
  if (copied.size && !info.problem && !writing && take) $("genNote").textContent += " · prompts still copied";
  $("genGo").disabled = !!info.problem || writing || !take || sending;
}

/** Yes or no in a dialog of the page's own. */
function ask(title, lines, yes, cls = "go") {
  const box = $("ask");
  box.innerHTML = `<h2>${esc(title)}</h2>${lines.map((l) => `<p>${esc(l)}</p>`).join("")}<div class="foot"><button class="btn ${cls}" data-yes>${esc(yes)}</button><button class="btn" data-no>Cancel</button></div>`;
  box.showModal();
  return new Promise((done) => {
    box.onclick = (e) => {
      if (e.target.closest("[data-yes]")) box.close("yes");
      else if (e.target === box || e.target.closest("[data-no]")) box.close("no");
    };
    box.returnValue = "";
    box.onclose = () => done(box.returnValue === "yes");
  });
}

$("genGo").addEventListener("click", async () => {
  const games = [...picked.values()];
  const n = games.length || Math.min(howMany, info.waiting);
  const again = games.filter((g) => g.has_text);
  const big = n > info.ask_over;
  const lines = [];
  if (big) lines.push(`This writes ${n} games and costs about ${money(n)}.`);
  if (again.length) lines.push(`${plural(again.length, "game already has", "games already have")} a text here, which will be replaced: ${again.slice(0, 5).map((g) => g.name).join(", ")}${again.length > 5 ? "…" : ""}`);
  if (lines.length && !(await ask(`Generate ${plural(n, "text", "texts")}?`, lines, "Generate"))) return;
  sending = true;
  syncGenerate();
  try {
    const run = await api("/api/runs", { count: games.length ? null : n, games: games.map((g) => g.id), confirmed: big });
    toast(`Started writing ${plural(run.total, "game", "games")}`);
    picked.clear();
    lists.forEach((l) => l.draw());
    filter = "all";
    scope = "batch";
    render();
  } catch (e) {
    toast(e.message, "bad");
  }
  sending = false;
  syncGenerate();
});

$("runstop").addEventListener("click", async () => {
  $("runstop").disabled = true;
  try {
    await api(`/api/runs/${batch.id}/stop`, {});
    toast("Stopping. Games already being worked on finish their step.");
  } catch (e) {
    toast(e.message, "bad");
  }
  $("runstop").disabled = false;
});

for (const b of document.querySelectorAll(".gn")) {
  b.addEventListener("click", () => {
    howMany = +b.dataset.n;
    picked.clear();
    lists.forEach((l) => l.draw());
    syncGenerate();
  });
}

/** One of the two pickers: the server searches, ticks stay across searches. */
function picker(id, list, placeholder) {
  const dd = $(id), btn = dd.querySelector(".ddb"), input = dd.querySelector("input"), box = dd.querySelector(".ddl");
  let games = [], asked = 0, timer;
  const draw = () => {
    const mine = [...picked.values()].filter((g) => g.list === list);
    btn.querySelector("span").textContent = mine.length ? plural(mine.length, "game", "games") + " selected" : placeholder;
    // Ticked ones first, also when the search no longer finds them.
    const show = mine.concat(games.filter((g) => !picked.has(g.id)));
    box.innerHTML = show.map((g) => `<label><input type="checkbox" value="${g.id}"${picked.has(g.id) ? " checked" : ""}><span class="n">${esc(g.name)}${g.has_text ? ' <span class="dim">has a text</span>' : ""}${g.published ? ' <span class="dim">live</span>' : ""}</span><span class="cnt${g.shots < info.min_screenshots ? " z" : ""}">${plural(g.shots, "screenshot", "screenshots")}</span></label>`).join("") || `<p class="dim">No games found.</p>`;
  };
  const search = async () => {
    const n = ++asked;
    try {
      const d = await api("/api/games", { list, search: input.value });
      if (n !== asked) return; // a later search is on its way
      games = d.games.map((g) => ({ ...g, list }));
      draw();
    } catch (e) {
      if (n === asked) box.innerHTML = `<p class="dim">${esc(e.message)}</p>`;
    }
  };
  btn.addEventListener("click", () => {
    const opening = !dd.classList.contains("open");
    closeLists();
    if (!opening || !info) return;
    dd.classList.add("open");
    btn.ariaExpanded = "true";
    if (!games.length) box.innerHTML = `<p class="dim">Loading…</p>`;
    input.focus();
    search();
  });
  input.addEventListener("input", () => {
    clearTimeout(timer);
    timer = setTimeout(search, 250);
  });
  box.addEventListener("change", (e) => {
    const g = games.find((x) => x.id === +e.target.value) || picked.get(+e.target.value);
    if (e.target.checked) picked.set(g.id, g);
    else {
      picked.delete(g.id);
      if (!games.some((x) => x.id === g.id)) games.unshift(g);
    }
    const top = box.scrollTop;
    btn.querySelector("span").textContent = [...picked.values()].some((x) => x.list === list) ? plural([...picked.values()].filter((x) => x.list === list).length, "game", "games") + " selected" : placeholder;
    box.scrollTop = top;
    syncGenerate();
  });
  return { draw: () => info && draw() };
}

function closeLists() {
  for (const d of document.querySelectorAll(".dd.open")) {
    d.classList.remove("open");
    d.querySelector(".ddb").ariaExpanded = "false";
  }
}
const lists = [picker("ddG", "main", "Search or select games..."), picker("ddF", "f95", "Search or select Vote games...")];
document.addEventListener("click", (e) => {
  if (!e.target.closest(".dd")) closeLists();
});
addEventListener("keydown", (e) => e.key === "Escape" && closeLists());

// ---- select, approve, undo, regenerate, delete --------------------------------

const selected = new Set();
let working = false; // one action at a time: its rows are about to change

/** Which rows an action is for; Laravel has the last word. */
const can = {
  approve: (r) => (r.status === "ready" || r.status === "attention") && r.words > 0 && !r.blocked && r.deeper !== "running",
  regenerate: (r) => !isBusy(r) && r.status !== "sent" && r.deeper !== "running",
  deeper: (r) => !isBusy(r) && r.status !== "sent" && r.words > 0 && r.deeper !== "running",
  undo: (r) => r.status === "sent" && r.can_undo,
  meta: (r) => !isBusy(r) && r.status !== "sent" && r.words > 0 && r.deeper !== "running",
  links: (r) => (r.status === "ready" || r.status === "attention") && r.words > 0 && r.deeper !== "running",
  delete: (r) => !isBusy(r) && r.deeper !== "running",
};
/** Few tags, and not looked for before: a second search finds the same. */
const lowTags = () => scoped().filter((r) => can.deeper(r) && r.deeper !== "done" && tags(r) < limits.min_tags);
const BULK = { approve: "Approve", regenerate: "Regenerate", deeper: "Research deeper (tags only)", undo: "Undo", delete: "Delete" };
const chosen = () => rows.filter((r) => selected.has(r.id));

function syncSelected() {
  const there = new Set(rows.filter((r) => !isBusy(r)).map((r) => r.id));
  for (const id of selected) if (!there.has(id)) selected.delete(id);
  for (const box of tb.querySelectorAll("[data-sel]")) box.checked = selected.has(+box.closest("tr").dataset.id);
  const list = visible().filter((r) => !isBusy(r)), n = list.filter((r) => selected.has(r.id)).length;
  $("all").checked = n > 0 && n === list.length;
  $("all").indeterminate = n > 0 && n < list.length;
  $("bulk").classList.toggle("show", selected.size > 0);
  $("selN").textContent = `${selected.size} selected`;
  for (const b of document.querySelectorAll("[data-bulk]")) {
    const c = chosen().filter(can[b.dataset.bulk]).length;
    b.textContent = `${BULK[b.dataset.bulk]} ${c}`;
    b.hidden = !c;
    b.disabled = working;
  }
  const clean = scoped().filter((r) => r.clean && can.approve(r)).length;
  $("selClean").disabled = $("apprClean").disabled = !clean || working;
  const low = lowTags().length;
  $("deepLow").hidden = !low;
  $("deepLow").disabled = working;
  $("deepLow").textContent = `Research deeper on all low tags ${low}`;
}

/** Sends the ids in parts, says how it went, and shows the rows as they are now. */
async function send(what, list, body, said) {
  if (working) return toast("Wait for the last action to finish.", "warn");
  working = true;
  syncSelected();
  const done = [], refused = [];
  try {
    for (let i = 0; i < list.length; i += 25) {
      if (list.length > 25) toast(`${BULK[what]}: ${i} of ${list.length} done`);
      const d = await api(`/api/drafts/${what}`, { drafts: list.slice(i, i + 25).map((r) => r.id), ...body });
      done.push(...d.done);
      refused.push(...d.refused);
    }
  } catch (e) {
    toast(e.message, "bad");
  }
  for (const id of done) selected.delete(id);
  working = false;
  await again();
  if (done.length) toast(done.length === 1 ? `${list.find((r) => r.id === done[0]).game}: ${said}` : `${done.length} games: ${said}`);
  if (refused.length) tell(done.length ? `${refused.length} left as they were` : "Nothing was changed", refused.map((r) => `${r.game}: ${r.why}`));
}

/** The rows as they are now, without the full redraw a Refresh does. */
async function again() {
  try {
    rows = (await api("/api/rows")).rows;
    cache = new Map();
    order();
  } catch (e) {
    toast(e.message, "bad");
  }
  render();
}

function tell(title, lines) {
  $("ask").onclose = null;
  $("ask").innerHTML = `<h2>${esc(title)}</h2><ul>${lines.map((l) => `<li>${esc(l)}</li>`).join("")}</ul><div class="foot"><button class="btn" data-no>Close</button></div>`;
  $("ask").onclick = (e) => (e.target === $("ask") || e.target.closest("[data-no]")) && $("ask").close();
  if (!$("ask").open) $("ask").showModal();
}

const names = (list) => list.slice(0, 5).map((r) => r.game).join(", ") + (list.length > 5 ? ` and ${list.length - 5} more` : "");
/** Why a row is not clean, as its Status column says it. */
const why = (r) => (r.status === "attention" ? r.label : r.problem);

const DO = {
  async approve(list) {
    list = list.filter(can.approve);
    const not = list.filter((r) => !r.clean);
    const lines = [`${list.length === 1 ? "It goes" : "They go"} to Game Approval. Nothing is published.`];
    if (not.length) {
      lines.push(...not.slice(0, 8).map((r) => `${r.game}: ${why(r)}`));
      if (not.length > 8) lines.push(`and ${not.length - 8} more`);
    }
    const title = not.length ? (list.length === 1 ? "This text is not clean. Approve it anyway?" : `${not.length} of ${list.length} texts are not clean. Approve all anyway?`) : `Approve ${plural(list.length, "text", "texts")}?`;
    // One clean text: one click, and Undo is right there. Never asked where Approve
    // publishes (jerkdolls; owner, 2026-12-30), clean or not.
    if (!PUBLISHES && (not.length || list.length > 1) && !(await ask(title, lines, not.length ? "Approve anyway" : "Approve"))) return;
    await send("approve", list, { anyway: not.length > 0 }, PUBLISHES ? "published" : "sent to Game Approval");
  },
  async undo(list) {
    list = list.filter(can.undo);
    if (list.length > 1 && !(await ask(`Undo ${list.length} approvals?`, [`Each game ${PUBLISHES ? "goes off the site and " : ""}gets back the text, meta and tags it had before.`], "Undo", ""))) return;
    await send("undo", list, {}, PUBLISHES ? "off the site, back as before Approve" : "back as before Approve");
  },
  async delete(list) {
    list = list.filter(can.delete);
    const sent = list.filter((r) => r.status === "sent").length;
    const lines = [names(list), "Only the text here is deleted. The games stay, and can be picked again."];
    if (sent) lines.push(`${sent === list.length ? "It was" : `${sent} were`} ${PUBLISHES ? "published" : "sent to Game Approval"} already: that stays as it is, but can no longer be undone.`);
    if (!(await ask(`Delete ${plural(list.length, "text", "texts")}?`, lines, "Delete", "del"))) return;
    await send("delete", list, {}, "text deleted");
  },
  async deeper(list) {
    list = list.filter(can.deeper);
    // One game: one click, as Regenerate.
    if (list.length > 1 && !(await ask(`Research more tags for ${list.length} games?`, [`That is ${list.length} paid web searches, and they cannot be stopped once started.`, "What they find is only suggested. The texts, scores and meta are not touched."], "Research deeper"))) return;
    await send("deeper", list, {}, "looking for more tags. The text is not touched");
  },
  async regenerate(list) {
    list = list.filter(can.regenerate);
    const edited = list.filter((r) => r.edited), big = list.length > (info?.ask_over ?? 50);
    const lines = [];
    if (list.length > 1) lines.push(`Writes ${list.length} texts again and keeps their research. At most ${money(list.length)}.`);
    if (edited.length) lines.push(`Edited by hand, which will be lost: ${names(edited)}`);
    if (lines.length && !(await ask(`Regenerate ${plural(list.length, "text", "texts")}?`, lines, "Regenerate", "re"))) return;
    if (working) return toast("Wait for the last action to finish.", "warn");
    working = true;
    syncSelected();
    try {
      await api("/api/drafts/regenerate", { drafts: list.map((r) => r.id), confirmed: big });
      list.forEach((r) => selected.delete(r.id));
      toast(`Writing ${plural(list.length, "text", "texts")} again`);
    } catch (e) {
      toast(e.message, "bad");
    }
    working = false;
    await again();
  },
};

tb.addEventListener("change", (e) => {
  if (!e.target.matches("[data-sel]")) return;
  const { id } = rowOf(e.target);
  e.target.checked ? selected.add(id) : selected.delete(id);
  syncSelected();
});
$("all").addEventListener("change", (e) => {
  for (const r of visible()) if (!isBusy(r)) e.target.checked ? selected.add(r.id) : selected.delete(r.id);
  syncSelected();
});
$("selNone").addEventListener("click", () => {
  selected.clear();
  syncSelected();
});
$("selClean").addEventListener("click", () => {
  selected.clear();
  for (const r of scoped()) if (r.clean && can.approve(r)) selected.add(r.id);
  syncSelected();
});
$("deepLow").addEventListener("click", () => DO.deeper(lowTags()));
$("apprClean").addEventListener("click", () => DO.approve(scoped().filter((r) => r.clean)));
for (const b of document.querySelectorAll("[data-bulk]")) b.addEventListener("click", () => DO[b.dataset.bulk](chosen()));

/** A click on a tag, in the table or in View. */
document.addEventListener("click", async (e) => {
  const t = e.target.closest("[data-tag]");
  if (!t) return;
  const box = t.closest(".chips"), id = +box.dataset.draft;
  for (const c of box.querySelectorAll("[data-tag]")) c.disabled = true;
  try {
    await api(`/api/drafts/${id}/tag`, { tag: +t.dataset.tag, accept: t.dataset.accept === "true" });
  } catch (err) {
    toast(err.message, "bad");
  }
  await again();
  drawn.delete(id); // its buttons were switched off
  render();
  const r = rows.find((x) => x.id === id);
  if (view.contains(box) && r) box.outerHTML = chips(r);
});

// ---- prompts --------------------------------------------------------------------

// Bold looks bold, as in Content Writer's prompt boxes (bsfg spec/description-writer.md,
// "Bold in the prompt boxes is plain Markdown"): the prompt itself stays plain text with
// **bold**, as saved and as sent to the AI. In: escape, then **x** -> <b>. Out, on every
// edit: the box's DOM back to text. Paste is plain text only, so the only HTML in the box
// is its own <b> and line breaks. The two functions are the same as Content Writer's.
const mdToHtml = (t) => esc(t || "").replace(/\*\*([^\n]+?)\*\*/g, "<b>$1</b>");
function htmlToMd(root) {
  const runs = [];
  const push = (text, bold) => {
    const last = runs[runs.length - 1];
    if (last && last.bold === bold) last.text += text;
    else runs.push({ text, bold });
  };
  const isBold = (n, bold) => {
    if (n.nodeName === "B" || n.nodeName === "STRONG") return true;
    const w = n.style && n.style.fontWeight;
    return w ? w === "bold" || parseInt(w, 10) >= 600 : bold;
  };
  const walk = (node, bold) => {
    for (const n of node.childNodes) {
      if (n.nodeType === 3) { push(n.nodeValue, bold); continue; }
      if (n.nodeType !== 1) continue;
      if (n.nodeName === "BR") { if (n !== root.lastChild) push("\n", false); continue; }
      if ((n.nodeName === "DIV" || n.nodeName === "P") && runs.length && !runs[runs.length - 1].text.endsWith("\n")) push("\n", false);
      walk(n, isBold(n, bold));
    }
  };
  walk(root, false);
  // Per line, with spaces outside the markers: "** x **" is not bold in Markdown.
  return runs.map((r) => !r.bold ? r.text : r.text.split("\n").map((line) => {
    const m = line.match(/^(\s*)([\s\S]*?)(\s*)$/);
    return m[2] ? m[1] + "**" + m[2] + "**" + m[3] : line;
  }).join("\n")).join("").replace(/\u00a0/g, " ");
}

// Prompts that came with a new site, not yet its own: the same words on two sites
// about the same games make two pages that say the same.
const copied = new Map(); // key → the site it came from
function drawCopied() {
  const el = $("copied"), from = [...new Set(copied.values())].join(", ");
  el.hidden = !copied.size;
  el.textContent = copied.size ? `These prompts were copied from ${from}. Change them for ${document.body.dataset.site}: ${[...copied.keys()].map((k) => $("viewGame").querySelector(`.prompt[data-key="${k}"] b`)?.textContent || k).join(", ")}.` : "";
  syncGenerate();
}
const fill = {}; // key → puts a prompt from the server into its box

for (const box of document.querySelectorAll(".prompt")) {
  const { key } = box.dataset, ed = box.querySelector(".rich"), save = box.querySelector(".save"), reset = box.querySelector(".reset"), bold = box.querySelector(".bold");
  let saved = null, text = "";
  const keep = Object.assign(document.createElement("button"), { className: "btn sm keep", textContent: "Keep as is", title: "This prompt is right for this site too", hidden: true });
  save.after(keep);
  const sync = () => {
    const changed = saved !== null && text !== saved.text;
    save.disabled = !changed || !text.trim();
    reset.disabled = !changed;
    box.querySelector(".wc").textContent = `${(text.replace(/\*\*/g, "").match(/\S+/g) || []).length} words`;
    box.querySelector(".ver").textContent = saved === null ? "" : (saved.version ? `v${saved.version}, ${saved.copied_from ? `copied from ${saved.copied_from}, not changed yet` : `saved by ${saved.saved}`}` : document.body.dataset.connected ? "none yet" : "built-in") + (changed ? " · not saved yet" : "");
    box.querySelector(".ver").classList.toggle("iscopy", !!saved?.copied_from);
    keep.hidden = !saved?.copied_from || changed;
    dirty[changed ? "add" : "delete"](key);
  };
  const paint = (t) => {
    text = t;
    ed.innerHTML = mdToHtml(t);
  };
  const put = (p) => {
    // As the box gives it back, so an untouched prompt is not "changed".
    paint(p.text.replace(/\r\n?/g, "\n"));
    saved = { ...p, text: htmlToMd(ed) };
    text = saved.text;
    ed.contentEditable = "true";
    bold.disabled = false;
    // The notice is on the games' tab; a tag prompt says it on its own box.
    if (saved.copied_from && box.closest("#viewGame")) copied.set(key, saved.copied_from);
    else copied.delete(key);
    drawCopied();
    sync();
  };
  fill[key] = put;
  box.addEventListener("toggle", async () => {
    if (!box.open || saved) return;
    try {
      const p = (await api("/api/prompts"))[key];
      if (!saved) put(p); // read meanwhile, and maybe typed in
    } catch (e) {
      toast(e.message, "bad");
      box.open = false;
    }
  });
  const toBold = () => {
    const s = getSelection();
    if (!s.rangeCount || s.isCollapsed || !ed.contains(s.anchorNode)) return toast("Select some words in the prompt first", "warn");
    // The box and the page would otherwise jump to the bottom.
    const top = ed.scrollTop, pageY = scrollY;
    document.execCommand("bold");
    ed.scrollTop = top;
    scrollTo({ top: pageY });
  };
  try { document.execCommand("styleWithCSS", false, false); } catch {}
  ed.addEventListener("input", () => { text = htmlToMd(ed); sync(); });
  ed.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b") { e.preventDefault(); toBold(); }
    else if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); document.execCommand("insertLineBreak"); }
  });
  ed.addEventListener("paste", (e) => {
    e.preventDefault();
    document.execCommand("insertText", false, e.clipboardData.getData("text/plain"));
  });
  ed.addEventListener("drop", (e) => e.preventDefault());
  // mousedown, not click: a click would take the selection away first.
  bold.addEventListener("mousedown", (e) => { e.preventDefault(); toBold(); });
  reset.addEventListener("click", () => put(saved));
  const store = async () => {
    save.disabled = keep.disabled = true;
    const sent = text;
    try {
      const p = await api("/api/prompts", { key, text: sent, version: saved.version });
      const typed = text; // he may have gone on typing
      put(p);
      if (typed !== sent) { paint(typed); }
      toast(`Prompt saved (v${p.version})`);
    } catch (e) {
      toast(e.message, "bad");
    }
    keep.disabled = false;
    sync();
  };
  save.addEventListener("click", store);
  keep.addEventListener("click", store);
}
// Which are copies is worth knowing before a box is opened.
if (document.body.dataset.connected) {
  api("/api/prompts").then((all) => {
    for (const [key, p] of Object.entries(all)) if (fill[key] && !dirty.has(key)) fill[key](p);
  }).catch(() => {});
}
addEventListener("beforeunload", (e) => dirty.size && e.preventDefault());

loadStart();
load().then(live);

// "Regenerate meta" in the Meta pop-up: one paid call on the click, so one at
// a time, and the pop-up shows the new pair when it comes back.
pop.addEventListener("click", async (e) => {
  const b = e.target.closest("[data-meta]");
  if (!b || b.disabled) return;
  const r = rows.find((x) => x.id === +b.dataset.meta);
  b.disabled = true;
  b.textContent = "Writing…";
  try {
    const d = await api(`/api/drafts/${r.id}/meta`, {});
    cache.delete("text:" + r.id);
    toast(d.problem ? `${r.game}: new meta kept, but ${d.problem.charAt(0).toLowerCase() + d.problem.slice(1)}` : `${r.game}: meta regenerated`, d.problem ? "warn" : "ok");
  } catch (err) {
    toast(err.message, "bad");
  }
  await again();
  const badge = tb.querySelector(`tr[data-id="${r.id}"] [data-pop="meta"]`);
  if (badge) {
    pinned = badge;
    show(badge);
  } else hide();
});

// "Add tag links" in the text's pop-up: free, and shown at once.
pop.addEventListener("click", async (e) => {
  const b = e.target.closest("[data-links]");
  if (!b || b.disabled) return;
  const r = rows.find((x) => x.id === +b.dataset.links), badge = pinned;
  b.disabled = true;
  try {
    const d = await api(`/api/drafts/${r.id}/links`, {});
    cache.delete("text:" + r.id);
    toast(d.added ? `${r.game}: ${plural(d.added, "tag link", "tag links")} added` : `${r.game}: no new tag links`, "ok");
  } catch (err) {
    toast(err.message, "bad");
  }
  // Closed, or another one opened, while it was asked: leave that as it is.
  if (badge && pinned === badge) show(badge);
});
