"use strict";
// The batch review page. Everything drawn comes from the database or from a
// model's answer, so every value goes through esc() or textContent.
const $ = (id) => document.getElementById(id);
const esc = (v) => String(v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const tb = $("tb"), pop = $("pop"), view = $("view");
const PAGE = 100; // rows drawn at once; the filters and counts are over all of them

let rows = [], batch = null, limits = {}, filter = "all", sortKey = null, sortDown = true, shown = PAGE, pinned = null;
const open = new Set(); // rows whose tags are unfolded
let cache = new Map(); // "text:1" / "screenshots:1" → a promise; emptied on refresh

async function api(path, body) {
  // The header is what tells the server this page is asking (own_page, mod.rs).
  const res = await fetch(path, body === undefined ? {} : { method: "POST", headers: { "Content-Type": "application/json", "X-Writer-Page": "1" }, body: JSON.stringify(body) });
  if (res.status === 401) {
    toast("You have been logged out. Opening the admin…");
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

function toast(t) {
  $("toast").textContent = t;
  $("toast").classList.add("show");
  clearTimeout(toast.t);
  toast.t = setTimeout(() => $("toast").classList.remove("show"), 2500);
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
    if (!rows.length) tb.innerHTML = `<tr><td colspan="10" class="none">${esc(e.message)}</td></tr>`;
    toast(e.message);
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

const FILTERS = { all: () => true, clean: (r) => r.clean, flag: (r) => r.flagged, sent: (r) => r.status === "sent" };
const tags = (r) => r.added.length + r.suggested.length;
const KEYS = {
  game: (r) => r.game.toLowerCase(), ai: (r) => r.ai, words: (r) => r.words, quality: (r) => r.quality,
  tags, shots: (r) => r.shots, meta: (r) => (r.meta_ok ? 1 : 0),
};

function visible() {
  const list = rows.filter(FILTERS[filter]);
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

function progress(r) {
  return `<div class="prog">` + STEPS.map((name, i) => {
    const done = r.status === "ready" || r.status === "sent" || i < r.stage || (i === r.stage && r.status === "waiting");
    if (done) return `<span class="dot d" title="${name}: done">&#10003;</span>`;
    if (i === r.stage && r.status === "running") return `<span class="dot s" title="${name}: running"><i></i></span>`;
    // A finished text that needs a look has been through every step.
    if (i === r.stage && r.status === "attention") return r.ai !== null ? `<span class="dot d" title="${name}: done">&#10003;</span>` : `<span class="dot x" title="${name}: stopped here">!</span>`;
    return `<span class="dot" title="${name}"></span>`;
  }).join("") + `</div>`;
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
  const n = tags(r), low = n < limits.min_tags;
  const state = { ready: r.clean ? "good" : "info", sent: "good", running: "warm", attention: "bad" }[r.status] || "warm";
  // Why a finished text is not under Clean, which nothing else on the row says in words.
  const why = r.status === "ready" && r.problem ? `<div class="dim">${esc(r.problem)}</div>` : "";
  const tagLine = (name, count, cls) => `<button class="p ${cls}" data-do="tags" aria-expanded="${open.has(r.id)}"><span>${name}</span><span>${count}</span></button>`;
  const label = r.status === "running" ? `${esc(r.label)} <span class="pct" data-pct="${r.id}">${percent(r)}%</span>` : esc(r.label);
  return `<tr class="row ${r.status}" data-id="${r.id}">
    <td><div class="game">${cover}<div><div class="gname" title="${esc(r.game)}">${esc(r.game)}</div><div class="dim">${esc([r.engine, when(r.at)].filter(Boolean).join(" · "))}</div></div></div></td>
    <td>${progress(r)}</td>
    <td>${score(r)}</td>
    <td>${r.words || r.status === "attention" ? `<button class="num ${words}" data-pop="text" aria-label="${r.words} words, show the text">${r.words}</button>` : `<span class="dim">…</span>`}</td>
    <td>${quality}</td>
    <td><div class="stack tg">${tagLine("Added", r.added.length, "")}${tagLine("Suggested", "+" + r.suggested.length, "dash")}${tagLine("Total", n, low ? "bad" : "good")}</div></td>
    <td><button class="num ${r.shots ? "" : "bad"}" data-pop="screenshots" aria-label="${r.shots} screenshots, show them">${r.shots}</button></td>
    <td>${isBusy(r) && !r.meta_ok ? `<span class="dim">…</span>` : `<span class="pill ${r.meta_ok ? "good" : "warm"}">${r.meta_ok ? "&#10003; " : ""}${esc(r.meta)}</span>`}</td>
    <td><span class="pill ${state}">${label}</span>${why}</td>
    <td><button class="btn sm" data-do="view">View</button></td></tr>` + (open.has(r.id) ? `<tr class="detail"><td colspan="10">${chips(r)}</td></tr>` : "");
}

function chips(r) {
  const list = (names, cls) => names.map((t) => `<span class="chip ${cls}">${esc(t)}</span>`).join("") || `<span class="dim">none</span>`;
  return `<div class="chips"><b>Added</b>${list(r.added, "")}<b>Suggested</b>${list(r.suggested, "sg")}</div>`;
}

/** The rows on screen, kept while their HTML is the same: a batch changes a few
 *  at a time, and drawing all of them again would reload every picture. */
const drawn = new Map();

function nodes(r) {
  const html = row(r).replace(/(data-pct="\d+">)\d+/, "$1"); // the ticking number is not a change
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
  if (!els.length) tb.innerHTML = `<tr><td colspan="10" class="none">Nothing here.</td></tr>`;
  else if (els.length !== tb.children.length || els.some((e, i) => tb.children[i] !== e)) tb.replaceChildren(...els);
  $("more").hidden = list.length <= shown;
  $("more").textContent = `Show ${Math.min(PAGE, list.length - shown)} more`;
  for (const t of document.querySelectorAll(".tab")) {
    t.classList.toggle("on", t.dataset.f === filter);
    t.querySelector("b").textContent = rows.filter(FILTERS[t.dataset.f]).length;
  }
  for (const th of document.querySelectorAll("th[data-k]")) {
    const on = th.dataset.k === sortKey;
    th.classList.toggle("on", on);
    th.ariaSort = on ? (sortDown ? "descending" : "ascending") : "none";
  }
  const busy = rows.filter(isBusy).length;
  $("sub").textContent = `${rows.length} ${rows.length === 1 ? "game" : "games"} on this page${busy ? `, ${busy} still being written` : ""}.`;
}

// ---- the text, with the links "Add tag links" would make in bold ----------

/** Laravel's HTML rebuilt from text nodes: a link becomes <b>, nothing else survives. */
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
        const tag = { A: "b", P: "p" }[n.tagName];
        const el = tag ? document.createElement(tag) : to;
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
  const head = title(kind === "text" ? `${r.words} words` : `${r.shots} screenshots`);
  // A quick pass over the column would ask for every row on the way.
  await new Promise((ok) => setTimeout(ok, 120));
  if (show.btn !== btn) return;
  place(btn, `<div class="head">${head}</div><div class="dim">Loading…</div>`);
  try {
    const d = await get(kind, r.id);
    if (show.btn !== btn) return;
    if (kind === "text") {
      place(btn, `<div class="head">${head}${linkCount(d)}</div>`, textNodes(d));
    } else {
      place(btn, `<div class="head">${head}</div>` + (d.length
        ? `<div class="grid">${d.map((s) => `<a href="${esc(s.full)}" target="_blank" rel="noopener"><img src="${esc(s.thumb)}" alt=""></a>`).join("")}</div>`
        : `<div class="dim">No screenshots on this game.</div>`));
    }
  } catch (e) {
    if (show.btn === btn) place(btn, `<div class="head">${head}</div><div class="dim">${esc(e.message)}</div>`);
  }
}

function place(btn, html, node) {
  pop.innerHTML = html;
  if (node) pop.append(node);
  pop.classList.add("show");
  tb.querySelectorAll(".num.on").forEach((e) => e.classList.remove("on"));
  btn.classList.add("on");
  const b = btn.getBoundingClientRect(), w = pop.offsetWidth, h = pop.offsetHeight;
  pop.style.left = Math.min(Math.max(8, b.left + b.width / 2 - w / 2), innerWidth - w - 8) + "px";
  pop.style.top = (b.bottom + 8 + h > innerHeight - 8 ? Math.max(8, b.top - h - 8) : b.bottom + 8) + "px";
}

function hide() {
  show.btn = pinned = null;
  pop.classList.remove("show");
  tb.querySelectorAll(".num.on").forEach((e) => e.classList.remove("on"));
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
  const admin = document.body.dataset.admin;
  const edit = r.status === "sent" ? [`${admin}/games/${r.game_id}/edit`, "Open the game"] : [`${admin}/content-writer?games%5B0%5D=${r.game_id}`, "Edit in Content Writer"];
  const draw = (d) => {
    view.innerHTML = `<div class="head"><h2>${esc(r.game)}</h2>${d ? linkCount(d) : ""}</div><p class="dim">${r.words} words &middot; ${esc(r.label)}</p>
      <div id="vt" style="margin-top:14px"></div>
      ${d ? `<h4>Meta title</h4><p>${esc(d.draft.meta_title || "none")}</p><h4>Meta description</h4><p>${esc(d.draft.meta_description || "none")}</p>` : ""}
      ${d && d.draft.error ? `<h4>What went wrong</h4><p>${esc(d.draft.error)}</p>` : ""}
      <h4>Tags</h4>${chips(r)}
      <div class="foot"><a class="btn" href="${esc(edit[0])}" target="_blank" rel="noopener">${edit[1]}</a><button class="btn" data-close>Close</button></div>`;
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
    if (show.btn !== b) show(b);
    pinned = b;
  } else if (b.dataset.do === "view") {
    openView(rowOf(b));
  } else {
    const { id } = rowOf(b);
    if (!open.delete(id)) open.add(id);
    hide();
    render();
  }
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
  source = new EventSource("/api/live");
  source.onmessage = (e) => {
    const d = JSON.parse(e.data);
    if (d.rows.length || d.gone.length) {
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

/** How far one game is, from how long each step usually takes. */
function percent(r) {
  const usual = batch ? batch.typical : [75000, 10000, 5000, 12000];
  const all = usual.reduce((a, b) => a + b, 0);
  let s = since.get(r.id);
  if (!s || s[0] !== r.stage) since.set(r.id, (s = [r.stage, Date.now()]));
  const before = usual.slice(0, r.stage).reduce((a, b) => a + b, 0);
  // Never full before the step is: a slow one waits at 95% of its share.
  return Math.floor((100 * (before + Math.min(Date.now() - s[1], usual[r.stage] * 0.95))) / all);
}

const duration = (ms) => (ms < 60000 ? "less than a minute" : `about ${Math.round(ms / 60000)} min`);

function progressBar(b) {
  const was = batch;
  batch = b;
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
  $("genMain").textContent = n ? `Generate ${plural(n, "selected text", "selected texts")}` : `Generate ${take} texts`;
  const few = [...picked.values()].filter((g) => g.shots < info.min_screenshots).length;
  $("genNote").textContent = info.problem ? info.problem
    : writing ? "A batch is being written"
    : !take ? `No games waiting with ${info.min_screenshots} or more screenshots`
    : `About ${money(take)}` + (n ? (few ? `, ${few} under ${info.min_screenshots} screenshots` : ", only the ones ticked") : `, minimum ${info.min_screenshots} screenshots`);
  $("genGo").disabled = !!info.problem || writing || !take || sending;
}

/** Yes or no in a dialog of the page's own. */
function ask(title, lines, yes) {
  const box = $("ask");
  box.innerHTML = `<h2>${esc(title)}</h2>${lines.map((l) => `<p>${esc(l)}</p>`).join("")}<div class="foot"><button class="btn go" data-yes>${esc(yes)}</button><button class="btn" data-no>Cancel</button></div>`;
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
    render();
  } catch (e) {
    toast(e.message);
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
    toast(e.message);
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
const lists = [picker("ddG", "main", "Search or select games..."), picker("ddF", "f95", "Search or select F95 games...")];
document.addEventListener("click", (e) => {
  if (!e.target.closest(".dd")) closeLists();
});
addEventListener("keydown", (e) => e.key === "Escape" && closeLists());

loadStart();
load().then(live);
