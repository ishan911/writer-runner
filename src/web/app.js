"use strict";
// The batch review page. Everything drawn comes from the database or from a
// model's answer, so every value goes through esc() or textContent.
const $ = (id) => document.getElementById(id);
const esc = (v) => String(v).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const tb = $("tb"), pop = $("pop"), view = $("view");
const PAGE = 100; // rows drawn at once; the filters and counts are over all of them

let rows = [], limits = {}, filter = "all", sortKey = null, sortDown = true, shown = PAGE, pinned = null;
const open = new Set(); // rows whose tags are unfolded
let cache = new Map(); // "text:1" / "screenshots:1" → a promise; emptied on refresh

async function api(path) {
  const res = await fetch(path);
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
    limits = d.limits;
    cache = new Map();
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

// ---- which rows, in which order ------------------------------------------

const FILTERS = { all: () => true, clean: (r) => r.clean, flag: (r) => r.flagged, sent: (r) => r.status === "sent" };
const tags = (r) => r.added.length + r.suggested.length;
const KEYS = {
  game: (r) => r.game.toLowerCase(), ai: (r) => r.ai, words: (r) => r.words, quality: (r) => r.quality,
  tags, shots: (r) => r.shots, meta: (r) => (r.meta_ok ? 1 : 0),
};

function visible() {
  const list = rows.filter(FILTERS[filter]);
  if (!sortKey) return list; // newest first, as the server sent them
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
  return `<tr class="row ${r.status}" data-id="${r.id}">
    <td><div class="game">${cover}<div><div class="gname" title="${esc(r.game)}">${esc(r.game)}</div><div class="dim">${esc([r.engine, when(r.at)].filter(Boolean).join(" · "))}</div></div></div></td>
    <td>${progress(r)}</td>
    <td>${score(r)}</td>
    <td>${r.words || r.status === "attention" ? `<button class="num ${words}" data-pop="text" aria-label="${r.words} words, show the text">${r.words}</button>` : `<span class="dim">…</span>`}</td>
    <td>${quality}</td>
    <td><div class="stack tg">${tagLine("Added", r.added.length, "")}${tagLine("Suggested", "+" + r.suggested.length, "dash")}${tagLine("Total", n, low ? "bad" : "good")}</div></td>
    <td><button class="num ${r.shots ? "" : "bad"}" data-pop="screenshots" aria-label="${r.shots} screenshots, show them">${r.shots}</button></td>
    <td><span class="pill ${r.meta_ok ? "good" : "warm"}">${r.meta_ok ? "&#10003; " : ""}${esc(r.meta)}</span></td>
    <td><span class="pill ${state}">${esc(r.label)}</span>${why}</td>
    <td><button class="btn sm" data-do="view">View</button></td></tr>` + (open.has(r.id) ? `<tr class="detail"><td colspan="10">${chips(r)}</td></tr>` : "");
}

function chips(r) {
  const list = (names, cls) => names.map((t) => `<span class="chip ${cls}">${esc(t)}</span>`).join("") || `<span class="dim">none</span>`;
  return `<div class="chips"><b>Added</b>${list(r.added, "")}<b>Suggested</b>${list(r.suggested, "sg")}</div>`;
}

function render() {
  const list = visible();
  tb.innerHTML = list.slice(0, shown).map(row).join("") || `<tr><td colspan="10" class="none">Nothing here.</td></tr>`;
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
  const busy = rows.filter((r) => r.status === "running" || r.status === "queued").length;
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
  if (await load()) toast("Game data refreshed");
});
load();
