"use strict";
// "Select a site" and the Tag footer text tab (Danny's mockup; bsfg
// spec/tag-text-writer.md). The list is drawn here and every change goes to
// Laravel, which hands the writing to this program's queue. Uses app.js's
// $, esc, api and toast. Texts from the AI only ever go through esc() or .value.

// Its own block: app.js already has top-level names such as `shown`.
{
// ---- sites ---------------------------------------------------------------------

(() => {
  const sel = $("siteSel"), note = $("siteNote");
  const current = document.body.dataset.site;
  let sites = [];
  const draw = () => {
    sel.innerHTML = sites.map((s) => `<option value="${esc(s.site)}"${s.connected ? "" : " disabled"}>${esc(s.site)}${s.connected ? "" : " (not connected yet)"}</option>`).join("")
      + '<option value="__add">Add a new site</option>';
    sel.value = current;
  };
  api("/api/start").then((d) => {
    sites = d.sites || [];
    draw();
  }).catch(() => {});
  const close = () => {
    $("addRow").hidden = true;
    sel.value = current;
  };
  sel.addEventListener("change", () => {
    if (sel.value !== "__add") {
      const to = sel.value;
      if (to === current) return void ($("addRow").hidden = true);
      // The page is loaded again, so nothing of two sites is ever on it at once.
      // Set back first: with a prompt not saved the browser asks, and he may stay.
      sel.value = current;
      location.href = "/?site=" + encodeURIComponent(to);
      return;
    }
    $("addRow").hidden = false;
    note.textContent = "";
    note.className = "dim";
    $("siteNew").value = "";
    $("siteNew").focus();
  });
  const add = async () => {
    try {
      const d = await api("/api/sites", { site: $("siteNew").value });
      sites = d.sites;
      draw();
      $("addRow").hidden = true;
      sel.value = current;
      note.className = "dim";
      note.textContent = `Added ${d.site}. The dev still needs to connect it before anything can be written for it.`;
      toast(`${d.site} added`);
    } catch (e) {
      note.className = "dim warnt";
      note.textContent = e.message;
      $("siteNew").focus();
    }
  };
  $("siteAdd").addEventListener("click", add);
  $("siteCancel").addEventListener("click", () => { close(); note.textContent = ""; });
  $("siteNew").addEventListener("keydown", (e) => {
    if (e.key === "Enter") add();
    if (e.key === "Escape") { close(); note.textContent = ""; }
  });
})();

// ---- the two tabs ----------------------------------------------------------------

const T = {
  rows: [], at: null, loaded: false, limits: { phrasly_max: 3, title_max: 55, description_max: 160, target_ai: 20 },
  sel: new Set(), open: new Set(), tab: new Map(), edits: new Map(),
  filter: "All", find: "", sortKey: null, sortDir: 0, chips: [],
};
const BUSY = ["queued", "writing", "humanizing", "finalizing"];
const tagWord = (n) => `${n} ${n === 1 ? "tag" : "tags"}`;

function showTab(tags) {
  $("viewGame").hidden = tags;
  $("viewTag").hidden = !tags;
  $("segGame").classList.toggle("on", !tags);
  $("segTag").classList.toggle("on", tags);
  $("segGame").setAttribute("aria-selected", String(!tags));
  $("segTag").setAttribute("aria-selected", String(tags));
  document.body.classList.toggle("tagview", tags);
  history.replaceState(null, "", tags ? "#tags" : location.pathname + location.search);
  if (tags && !T.loaded) tLoad();
  tBulk();
}
$("segGame").addEventListener("click", () => showTab(false));
$("segTag").addEventListener("click", () => showTab(true));

// ---- rows ----------------------------------------------------------------------

async function tLoad() {
  try {
    const d = await api("/api/tags/rows", {});
    T.rows = d.rows;
    T.at = d.at;
    T.limits = d.limits;
    T.loaded = true;
    tRender();
    tPoll();
  } catch (e) {
    $("tList").innerHTML = `<tr><td colspan="8" class="none">${esc(e.message)}</td></tr>`;
  }
}

// While anything is being written, what changed is asked for every 3 s.
function tPoll() {
  clearTimeout(tPoll.t);
  if (!T.rows.some((r) => BUSY.includes(r.status))) return;
  tPoll.t = setTimeout(async () => {
    try {
      const d = await api("/api/tags/rows", { since: T.at });
      T.at = d.at;
      const ids = new Set(d.ids);
      const gone = T.rows.filter((r) => !ids.has(r.id));
      T.rows = T.rows.filter((r) => ids.has(r.id));
      for (const r of d.rows) tPut(r, false);
      if (gone.length) tRender(); else tRefresh();
    } catch {}
    tPoll();
  }, 3000);
}

/** A row as the server has it now. Drawn in place, unless someone is typing in it. */
function tPut(row, draw = true) {
  if (!row) return;
  const i = T.rows.findIndex((x) => x.id === row.id);
  if (i < 0) T.rows.push(row);
  else {
    // A text the server just replaced is no longer an unsaved edit.
    if (T.rows[i].text_final !== row.text_final || BUSY.includes(row.status)) for (const f of ["text_final", "meta_title", "meta_description"]) T.edits.delete(`${row.id}:${f}`);
    T.rows[i] = row;
  }
  if (draw) tRefresh();
}

async function tReload() {
  const d = await api("/api/tags/rows", {});
  T.rows = d.rows;
  T.at = d.at;
  T.limits = d.limits;
  tRender();
  tPoll();
}

// ---- statuses, filters, counts (the mockup's recount) ----------------------------------

const PILL = { imported: "imp", queued: "", writing: "warm", humanizing: "warm", finalizing: "warm", ready: "good", ai: "bad", done: "info", failed: "bad" };
const group = (r) => (BUSY.includes(r.status) ? "In progress" : r.label);
const count = (name) => (name === "All" ? T.rows.length : T.rows.filter((r) => group(r) === name).length);
const shown = (r) => {
  const f = T.find.trim().toLowerCase();
  return (T.filter === "All" || group(r) === T.filter) && (!f || r.name.toLowerCase().includes(f));
};
const written = () => T.rows.filter((r) => ["ready", "done", "ai"].includes(r.status)).length;
const viewable = (r) => r.text_draft !== null;
const busy = (r) => BUSY.includes(r.status);
const okAi = (r) => r.status !== "ai" && r.ai_human !== null;
const okAi2 = (r) => r.ai_human_humanized !== null && 100 - r.ai_human_humanized <= T.limits.target_ai;
const qClass = (q) => (q >= 8 ? "good" : q >= 6 ? "warm" : "bad");
const words = (t) => ((t = String(t || "").trim()) ? t.split(/\s+/).length : 0);
const val = (r, f) => (T.edits.has(`${r.id}:${f}`) ? T.edits.get(`${r.id}:${f}`) : r[f] || "");

// Sorting by a header: first click highest (or A-Z) first, second reverses, third clears.
const SORT = {
  name: (r) => r.name.toLowerCase(),
  status: (r) => r.label,
  words: (r) => r.words,
  ai: (r) => (r.ai_human === null ? null : 100 - r.ai_human),
  quality: (r) => r.quality_final,
};
function visible() {
  const v = T.rows.filter(shown);
  if (!T.sortKey) return v;
  const key = SORT[T.sortKey], text = T.sortKey === "name" || T.sortKey === "status";
  return v.slice().sort((a, b) => {
    const x = key(a), y = key(b);
    // Rows with no value always go last.
    if (x === null || x === undefined) return y === null || y === undefined ? 0 : 1;
    if (y === null || y === undefined) return -1;
    const c = text ? String(x).localeCompare(String(y)) : y - x;
    return T.sortDir === 1 ? c : -c;
  });
}

// ---- hyperlinks: the first mention of another tag in the list, shown bold ----------------

// Too common to mean the tag (the mockup's list).
const STOP = new Set(["ai", "hd", "vr", "easy", "short", "family", "space", "cock", "pussy", "free", "game", "games", "story", "sex", "porn", "adult", "other"]);
let linkRe = null, linkFor = "";
function linkify(text, self) {
  const names = T.rows.map((r) => r.name).filter((n) => n.length >= 3 && !STOP.has(n.toLowerCase()));
  const sig = names.join("\u0001");
  if (sig !== linkFor) {
    linkFor = sig;
    const alts = names.slice().sort((a, b) => b.length - a.length).map((n) => n.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
    linkRe = alts.length ? new RegExp(`(?<![\\p{L}\\p{N}])(${alts.join("|")})s?(?![\\p{L}\\p{N}])`, "giu") : null;
  }
  const seen = new Set([self.toLowerCase()]);
  let out = "", last = 0, n = 0;
  if (linkRe) {
    for (const m of String(text).matchAll(linkRe)) {
      const key = m[1].toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      out += esc(text.slice(last, m.index)) + `<b class="lk">${esc(m[0])}</b>`;
      last = m.index + m[0].length;
      n++;
    }
  }
  return { html: out + esc(String(text).slice(last)), count: n };
}

// ---- drawing ---------------------------------------------------------------------

function tRender() {
  const v = visible();
  if (T.filter !== "All" && count(T.filter) === 0) {
    T.filter = "All";
    return tRender();
  }
  $("tList").innerHTML = v.length
    ? v.map((r) => summary(r) + (viewable(r) && T.open.has(r.id) ? detail(r) : "")).join("")
    : `<tr><td colspan="8" class="none">${esc(T.rows.length ? (T.find.trim() ? `No tags match "${T.find.trim()}".` : `No tags with status "${T.filter}".`) : "No tags in the list. Paste a new batch into the Import tags box above and press Submit.")}</td></tr>`;
  tCounts();
}

/** Redraws the rows without losing the box being typed in. */
function tRefresh() {
  const active = document.activeElement;
  const typing = active && active.closest && active.closest("tr.tdetail");
  if (!typing) return tRender();
  const keep = +typing.dataset.id;
  for (const r of T.rows) {
    const s = document.querySelector(`tr.trow[data-id="${r.id}"]`);
    if (s) s.outerHTML = summary(r);
    if (r.id === keep) continue;
    const d = document.querySelector(`tr.tdetail[data-id="${r.id}"]`);
    if (d && viewable(r) && T.open.has(r.id)) d.outerHTML = detail(r);
  }
  tCounts();
}

function summary(r) {
  const prev = r.status === "failed" && r.error ? r.error : r.text_final || (r.text_draft === null ? "Not written yet" : "Not finished yet: open it to see each step");
  const ai = r.ai_human === null ? "" : `<span class="pill ${okAi(r) ? "good" : "bad"}" title="${r.ai_human}% human">${100 - r.ai_human}% AI</span>`;
  const step = { writing: 1, humanizing: 2, finalizing: 3 }[r.status];
  const preview = busy(r)
    ? `<span class="stepper"><span class="${step >= 1 ? "on" : ""}">AI draft</span> — <span class="${step >= 2 ? "on" : ""}">Phrasly</span> — <span class="${step >= 3 ? "on" : ""}">Final + AI check</span></span>`
    : `<span class="tprev${r.status === "failed" ? " err" : ""}">${esc(prev)}</span>`;
  return `<tr class="trow${T.sel.has(r.id) ? " sel" : ""}${r.status === "done" ? " isdone" : ""}${busy(r) ? " running" : ""}" data-id="${r.id}">
    <td><input type="checkbox" class="tcb" ${T.sel.has(r.id) ? "checked" : ""} aria-label="Select ${esc(r.name)}"></td>
    <td class="tname">${r.status === "done" ? '<span class="tick" aria-hidden="true">✓</span>' : ""}<b>${esc(r.name)}</b></td>
    <td><span class="pill ${PILL[r.status] || ""}">${esc(r.label)}</span></td>
    <td>${r.words ?? ""}</td>
    <td>${ai}</td>
    <td>${r.quality_final ? `<span class="qb ${qClass(r.quality_final)}">${r.quality_final}</span>` : ""}</td>
    <td class="tpw">${preview}</td>
    <td>${viewable(r) ? `<button class="linkb tview">${T.open.has(r.id) ? "Close" : "View"}</button>` : ""}</td>
  </tr>`;
}

// The chain ① → ② → ③: each step's state, from the row's texts and status.
function stepState(r, n) {
  const key = ["text_draft", "text_humanized", "text_final"][n - 1];
  if ({ writing: 1, humanizing: 2, finalizing: 3 }[r.status] === n) return "running";
  // Laravel's claim wiped every step this run writes, so an empty step of a busy row is still to come.
  if (busy(r) && r[key] === null) return "queued";
  if (r[key] !== null) return "done";
  if (r.status === "failed" && r.next_step === ["draft", "humanize", "final"][n - 1]) return "failed";
  return "waiting";
}
const MARK = { running: " · running…", queued: " · queued", done: " ✓", failed: " · failed", waiting: "" };
function stepEmpty(r, n) {
  const st = stepState(r, n);
  if (st === "running") return n === 2 ? "Phrasly is rewriting the step 1 text…" : "The AI is fixing the step 2 Phrasly text…";
  if (st === "queued") return n === 2 ? "Runs after step 1, on its text." : "Runs after step 2, on its text.";
  if (st === "failed") return "This step failed. Run Selected carries on from here, or use the Regenerate buttons.";
  return n === 2 ? "Waiting for step 1." : "Waiting for step 2.";
}

function detail(r) {
  const t = T.tab.get(r.id) || (r.text_final !== null ? "c" : r.text_humanized !== null ? "b" : "a");
  const tabText = { a: r.text_draft, b: r.text_humanized, c: val(r, "text_final") }[t] || "";
  const links = linkify(tabText, r.name).count;
  const dis = busy(r) ? " disabled" : "";
  const copy = (k, label = "Copy") => `<button class="btn sm copy" data-copy="${k}">${label}</button>`;
  const read = (text) => `<div class="tread">${linkify(text, r.name).html}</div>`;
  const maxP = T.limits.phrasly_max;
  let panel;
  if (t === "a") {
    panel = `<p class="dim">The AI writes it from the Tag Text Prompt. Its text goes to step 2.</p>
      <div class="tbox">${read(r.text_draft)}${copy("text_draft")}</div>
      <div class="tact"><button class="btn sm" data-regen="draft"${dis}>Regenerate AI Draft</button><span class="dim">${words(r.text_draft)} words · reruns steps 1, 2 and 3</span></div>`;
  } else if (t === "b") {
    const full = r.phrasly_runs >= maxP;
    panel = `<p class="dim">Phrasly rewrites the step 1 text (strength: ${esc(r.phrasly_mode || T.limits.phrasly_mode || "")}). Its text goes to step 3.</p>
      ${r.text_humanized !== null ? `<div class="tbox">${read(r.text_humanized)}${copy("text_humanized")}</div>` : `<div class="tread empty${stepState(r, 2) === "failed" ? " err" : ""}">${esc(stepEmpty(r, 2))}</div>`}
      <div class="tact"><button class="btn sm go" data-regen="humanize"${busy(r) || full ? " disabled" : ""}${full ? ` title="Phrasly has run ${maxP} times on this draft. Regenerate the AI draft to start again."` : ""}>Regenerate Phrasly text</button>
        ${r.ai_human_humanized !== null ? `<span class="pill ${okAi2(r) ? "good" : "bad"}">AI check: ${r.ai_human_humanized}% human${okAi2(r) ? "" : " · too low"}</span>` : ""}
        <span class="dim">${r.text_humanized === null ? "" : `${words(r.text_humanized)} words · `}Phrasly run ${r.phrasly_runs} of ${maxP} · reruns steps 2 and 3</span></div>`;
  } else if (r.text_final === null) {
    panel = `<p class="dim">The AI fixes what Phrasly broke in the step 2 text (Final Step Prompt), with the step 1 draft for meaning.</p>
      <div class="tread empty${stepState(r, 3) === "failed" ? " err" : ""}">${esc(stepEmpty(r, 3))}</div>
      <div class="tact"><button class="btn sm" data-regen="final"${busy(r) || r.text_humanized === null ? " disabled" : ""}>Run Final step</button><span class="dim">Step 3 only: no Phrasly run</span></div>`;
  } else {
    const text = val(r, "text_final"), w = words(text), title = val(r, "meta_title"), desc = val(r, "meta_description");
    const tmax = T.limits.title_max, dmax = T.limits.description_max;
    panel = `<p class="dim">The AI fixed what Phrasly broke in the step 2 text (Final Step Prompt). Edit it here; it is saved when you click outside the box.</p>
      <b class="lbl">Text</b>
      <div class="tbox"><textarea class="tedit" data-f="text_final" spellcheck="false" aria-label="Final text">${esc(text)}</textarea>${copy("text_final")}</div>
      <div class="dim tcnt" data-cnt="text_final"><em class="${w < 150 || w > 200 ? "over" : ""}">${w} words · ${text.length.toLocaleString("en-US")} characters</em></div>
      <div class="metas">
        <div><b class="lbl">Meta title</b><div class="tbox"><textarea class="tedit one${title.length > tmax ? " over" : ""}" rows="1" data-f="meta_title" spellcheck="false" aria-label="Meta title">${esc(title)}</textarea>${copy("meta_title")}</div>
          <div class="dim tcnt" data-cnt="meta_title"><em class="${title.length > tmax ? "over" : ""}">${title.length} / ${tmax} characters</em></div></div>
        <div><b class="lbl">Meta description</b><div class="tbox"><textarea class="tedit one${desc.length > dmax ? " over" : ""}" rows="2" data-f="meta_description" spellcheck="false" aria-label="Meta description">${esc(desc)}</textarea>${copy("meta_description")}</div>
          <div class="dim tcnt" data-cnt="meta_description"><em class="${desc.length > dmax ? "over" : ""}">${desc.length} / ${dmax} characters</em></div></div>
      </div>
      <div class="tact right"><span class="dim">${w} words · ${r.edited ? `edited ${esc(r.edited)}` : `written ${esc(r.written || "")}`}</span>
        <span class="pill ${okAi(r) ? "good" : "bad"}">AI check: ${r.ai_human}% human</span>
        <button class="btn sm" data-regen="final"${dis} title="Step 3 only: the AI fixes the step 2 text again. No Phrasly run.">Regenerate Final</button>
        <button class="btn sm" data-regen="draft"${dis}>Regenerate AI Draft</button>
        <button class="btn sm go" data-done${r.status === "done" ? " disabled" : ""}>${r.status === "done" ? "Marked as done" : "Mark as done"}</button></div>`;
  }
  const tab = (k, n, label, q) => `<button class="ttab${t === k ? " on" : ""}" data-tab="${k}">${n}. ${label}${q ? ` <span class="dim">(${q})</span>` : ""}<em class="st ${stepState(r, n)}">${MARK[stepState(r, n)]}</em></button>`;
  return `<tr class="tdetail" data-id="${r.id}"><td colspan="8">
    <div class="ttabs">${tab("a", 1, "AI draft", r.quality_draft)}<i aria-hidden="true">→</i>${tab("b", 2, "Phrasly (humanized)")}<i aria-hidden="true">→</i>${tab("c", 3, "Final", r.quality_final)}
      <span class="spacer"></span><span class="dim">Hyperlinks (${links})</span></div>
    ${panel}
    ${r.error ? `<p class="err">${esc(r.error)}</p>` : ""}
  </td></tr>`;
}

function tCounts() {
  const n = T.rows.length, w = written(), prog = count("In progress"), done = count("Done"), failed = count("Failed");
  const parts = [`${w} of ${tagWord(n)} written`];
  if (done) parts.push(`${done} marked as done`);
  if (prog) parts.push(`${prog} in progress`);
  if (failed) parts.push(`${failed} failed`);
  $("tProg").textContent = n ? parts.join(" · ") : "No tags in the list";
  $("tBar").style.width = (n ? Math.round((w / n) * 100) : 0) + "%";
  $("tFilters").innerHTML = ["All", "Imported", "Ready", "Done", "In progress", "Reads as AI", "Failed"]
    .map((g) => [g, count(g)])
    .filter(([g, c]) => g === "All" || c > 0)
    .map(([g, c]) => `<button class="tab${T.filter === g ? " on" : ""}" data-g="${esc(g)}">${esc(g)} <b>${c}</b></button>`)
    .join(" ");
  const v = visible();
  $("tShowing").textContent = T.filter === "All" && !T.find.trim() ? `Showing all ${n}` : `Showing ${v.length}` + (T.filter === "All" ? "" : ` with status "${T.filter}"`);
  for (const id of [...T.sel]) if (!T.rows.some((r) => r.id === id)) T.sel.delete(id);
  const k = T.sel.size;
  $("tSelN").textContent = `${k} of ${n} selected`;
  $("tRun").textContent = k ? `Run Selected (${tagWord(k)})` : "Select tags to run";
  $("tRun").disabled = !k;
  if (!armed.rerun) $("tRerun").textContent = k ? `Rerun selected (${tagWord(k)})` : "Rerun selected";
  $("tAll").checked = v.length > 0 && v.every((r) => T.sel.has(r.id));
  $("tAll").indeterminate = k > 0 && !$("tAll").checked;
  for (const th of document.querySelectorAll("th[data-t]")) {
    const on = th.dataset.t === T.sortKey;
    th.classList.toggle("on", on);
    th.setAttribute("aria-sort", on ? (T.sortDir === 1 ? "ascending" : "descending") : "none");
    th.title = !on ? "Click to sort" : T.sortDir === 2 ? "Click again to reverse" : "Click again to clear the sort";
  }
  tBulk();
}

function tBulk() {
  const on = !$("viewTag").hidden && T.sel.size > 0;
  $("bulkTag").classList.toggle("show", on);
  $("tBulkN").textContent = `${T.sel.size} selected`;
}

// ---- clicks in the list -----------------------------------------------------------

$("tList").addEventListener("click", async (e) => {
  const tr = e.target.closest("tr[data-id]");
  if (!tr) return;
  const id = +tr.dataset.id, r = T.rows.find((x) => x.id === id);
  if (!r) return;
  disarm();
  if (tr.classList.contains("trow")) {
    // The tick box ticks; a row with nothing to view ticks anywhere; else the row opens.
    if (e.target.classList.contains("tcb") || !viewable(r)) {
      if (!e.target.classList.contains("tcb")) T.sel.has(id) ? T.sel.delete(id) : T.sel.add(id);
      else e.target.checked ? T.sel.add(id) : T.sel.delete(id);
      tr.classList.toggle("sel", T.sel.has(id));
      tr.querySelector(".tcb").checked = T.sel.has(id);
      return tCounts();
    }
    T.open.has(id) ? T.open.delete(id) : T.open.add(id);
    if (!T.open.has(id)) batchCheck();
    return tRender();
  }
  const b = e.target.closest("button");
  if (!b) return;
  if (b.dataset.tab) {
    T.tab.set(id, b.dataset.tab);
    return tRender();
  }
  if (b.dataset.copy) {
    const text = (b.dataset.copy === "text_draft" || b.dataset.copy === "text_humanized" ? r[b.dataset.copy] : val(r, b.dataset.copy)) || "";
    if (!text.trim()) return toast("Nothing to copy yet", "warn");
    try { await navigator.clipboard.writeText(text.trim()); } catch { return toast("Copy did not work in this browser", "bad"); }
    b.textContent = "Copied";
    setTimeout(() => (b.textContent = "Copy"), 1300);
    return;
  }
  if (b.dataset.regen) {
    b.disabled = true;
    try {
      tPut((await api(`/api/tags/${id}/regenerate`, { from: b.dataset.regen })).row);
      tPoll();
    } catch (err) {
      toast(err.message, "bad");
      tReload();
    }
    return;
  }
  if (b.hasAttribute("data-done")) {
    try {
      const d = await api("/api/tags/done", { ids: [id] });
      if (!d.done.length) toast("Only a written tag can be marked as done.", "warn");
      T.open.delete(id);
      await tReload();
      const row = document.querySelector(`tr.trow[data-id="${id}"]`);
      if (row) { row.classList.add("flash"); setTimeout(() => row.classList.remove("flash"), 1200); }
      batchCheck();
    } catch (err) {
      toast(err.message, "bad");
    }
  }
});

// Hand edits: kept while typing, saved when the box loses focus. Metas stay one line.
$("tList").addEventListener("input", (e) => {
  const box = e.target.closest(".tedit");
  if (!box) return;
  const id = +box.closest("tr").dataset.id, f = box.dataset.f;
  if (f !== "text_final" && /[\r\n]/.test(box.value)) box.value = box.value.replace(/[\r\n]+/g, " ");
  T.edits.set(`${id}:${f}`, box.value);
  const max = f === "meta_title" ? T.limits.title_max : T.limits.description_max;
  const cnt = box.closest("td").querySelector(`[data-cnt="${f}"] em`);
  if (f === "text_final") {
    const w = words(box.value);
    cnt.textContent = `${w} words · ${box.value.length.toLocaleString("en-US")} characters`;
    cnt.classList.toggle("over", w < 150 || w > 200);
  } else {
    cnt.textContent = `${box.value.length} / ${max} characters`;
    cnt.classList.toggle("over", box.value.length > max);
    box.classList.toggle("over", box.value.length > max);
  }
});
$("tList").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && e.target.classList.contains("one")) e.preventDefault();
});
$("tList").addEventListener("focusout", async (e) => {
  const box = e.target.closest(".tedit");
  if (!box) return;
  const id = +box.closest("tr").dataset.id, f = box.dataset.f, k = `${id}:${f}`, r = T.rows.find((x) => x.id === id);
  if (!r || !T.edits.has(k)) return;
  if (T.edits.get(k) === (r[f] || "")) return T.edits.delete(k);
  try {
    const d = await api(`/api/tags/${id}/edit`, { field: f, value: T.edits.get(k) });
    T.edits.delete(k);
    tPut(d.row);
  } catch (err) {
    toast(err.message, "bad");
  }
});

// ---- the bars above and below the list ------------------------------------------------

$("tFilters").addEventListener("click", (e) => {
  const b = e.target.closest("[data-g]");
  if (!b) return;
  T.filter = b.dataset.g === T.filter || b.dataset.g === "All" ? "All" : b.dataset.g;
  for (const r of T.rows) if (!shown(r)) T.open.delete(r.id);
  tRender();
});
$("tFind").addEventListener("input", () => {
  T.find = $("tFind").value;
  tRender();
});
for (const th of document.querySelectorAll("th[data-t]")) {
  th.addEventListener("click", () => {
    if (T.sortKey !== th.dataset.t) [T.sortKey, T.sortDir] = [th.dataset.t, 2];
    else if (T.sortDir === 2) T.sortDir = 1;
    else [T.sortKey, T.sortDir] = [null, 0];
    tRender();
  });
}
$("tAll").addEventListener("change", () => {
  for (const r of visible()) $("tAll").checked ? T.sel.add(r.id) : T.sel.delete(r.id);
  tRender();
});
$("tSelAll").addEventListener("click", () => {
  for (const r of visible()) T.sel.add(r.id);
  tRender();
});
const clearSel = () => {
  T.sel.clear();
  disarm();
  tRender();
};
$("tSelNone").addEventListener("click", clearSel);
$("tBulkNone").addEventListener("click", clearSel);

// "Open at once": on All it opens Ready tags; on a filter tab, the tags in that tab.
const canOpen = (r) => r.text_final !== null && shown(r) && (T.filter !== "All" || r.status === "ready");
$("tOpenN").addEventListener("change", () => {
  T.open.clear();
  const want = +$("tOpenN").value;
  const first = visible().filter(canOpen).slice(0, want);
  for (const r of first) T.open.add(r.id);
  tRender();
  $("tOpenL").classList.toggle("on", want > 0);
  if (first.length) document.querySelector(`tr.trow[data-id="${first[0].id}"]`).scrollIntoView({ behavior: "smooth", block: "center" });
  batchCheck();
});
// When every tag of the batch is closed or done, the control goes back to None.
function batchCheck() {
  if (+$("tOpenN").value && !T.rows.some((r) => T.open.has(r.id))) {
    $("tOpenN").value = "0";
    $("tOpenL").classList.remove("on");
  }
}
$("tClose").addEventListener("click", () => {
  T.open.clear();
  $("tOpenN").value = "0";
  $("tOpenL").classList.remove("on");
  tRender();
});

$("tExport").addEventListener("click", async () => {
  const b = $("tExport");
  b.disabled = true;
  try {
    const d = await api("/api/tags/export", {});
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([d.csv], { type: "text/csv;charset=utf-8" }));
    a.download = "tag-texts.csv";
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
    b.textContent = `Exported ${tagWord(d.count)}`;
    setTimeout(() => (b.textContent = "Export all (CSV)"), 1800);
  } catch (e) {
    toast(e.message, "bad");
  }
  b.disabled = false;
});

$("tRun").addEventListener("click", async () => {
  const ids = [...T.sel];
  if (!ids.length) return;
  try {
    const d = await api("/api/tags/run", { ids });
    T.sel.clear();
    toast(d.queued ? `Writing ${tagWord(d.queued)}.` + (d.skipped ? ` ${d.skipped} already written or running, so skipped: use Rerun selected on those.` : "") : "Nothing to run: the ticked tags are already written or running. Use Rerun selected to write them again.");
    await tReload();
  } catch (e) {
    toast(e.message, "bad");
  }
});

// Delete selected and Rerun selected replace what is there: the first click
// asks, the second does it (no pop-up boxes, as the mockup).
const armed = { del: false, rerun: false, bulk: false };
const LABEL = { del: ["tDelete", "Delete selected"], rerun: ["tRerun", null], bulk: ["tBulkRerun", "Regenerate all Selected"] };
function disarm(which) {
  // Only when something was armed: a recount here would untick "select all"
  // between its click and its change event.
  if (!(which ? armed[which] : Object.values(armed).some(Boolean))) return;
  for (const k of which ? [which] : Object.keys(armed)) {
    if (!armed[k]) continue;
    clearTimeout(armed[k]);
    armed[k] = false;
    $(LABEL[k][0]).classList.remove("armed");
    if (LABEL[k][1]) $(LABEL[k][0]).textContent = LABEL[k][1];
  }
  if (T.loaded) tCounts();
}
function arm(which, text) {
  disarm();
  $(LABEL[which][0]).classList.add("armed");
  $(LABEL[which][0]).textContent = text;
  armed[which] = setTimeout(() => disarm(which), 4000);
}
$("tDelete").addEventListener("click", async () => {
  const ids = [...T.sel];
  if (!ids.length) {
    $("tDelete").textContent = "Tick some tags first";
    return setTimeout(() => !armed.del && ($("tDelete").textContent = "Delete selected"), 1400);
  }
  if (!armed.del) return arm("del", `Click again to delete ${tagWord(ids.length)}`);
  disarm();
  try {
    const d = await api("/api/tags/delete", { ids });
    T.sel.clear();
    if (d.skipped) toast(`${d.skipped} running, so not deleted.`);
    await tReload();
  } catch (e) {
    toast(e.message, "bad");
  }
});
async function rerun(which) {
  const ids = [...T.sel];
  if (!ids.length) return toast("Tick some tags first", "warn");
  if (!armed[which]) return arm(which, `Click again to rerun ${tagWord(ids.length)}`);
  disarm();
  try {
    const d = await api("/api/tags/rerun", { ids, from: $("tFrom").value });
    T.sel.clear();
    toast(d.queued ? `${tagWord(d.queued)} sent back to be written again` + (d.skipped ? `. ${d.skipped} skipped: running, or Phrasly already ran ${T.limits.phrasly_max} times on the draft.` : "") : "Nothing to rerun: the ticked tags are running.");
    await tReload();
  } catch (e) {
    toast(e.message, "bad");
  }
}
$("tRerun").addEventListener("click", () => rerun("rerun"));
$("tBulkRerun").addEventListener("click", () => rerun("bulk"));
$("tFrom").addEventListener("change", () => disarm());

$("tBulkDone").addEventListener("click", async () => {
  const ids = [...T.sel];
  try {
    const d = await api("/api/tags/done", { ids });
    T.sel.clear();
    const skipped = ids.length - d.done.length;
    toast(`${d.done.length} marked as done` + (skipped ? `. ${skipped} skipped, not ready or already done.` : ""));
    for (const id of d.done) T.open.delete(id);
    await tReload();
    batchCheck();
  } catch (e) {
    toast(e.message, "bad");
  }
});

// ---- Import tags (the mockup's chips box) ---------------------------------------------------

function drawChips() {
  $("tChips").innerHTML = T.chips.map((c, i) => `<span class="chip">${esc(c)}<button data-i="${i}" aria-label="Remove ${esc(c)}">&times;</button></span>`).join("");
  $("tCount").textContent = tagWord(T.chips.length);
  $("tSubmit").textContent = `Submit (${tagWord(T.chips.length)})`;
}
function addChips(text) {
  $("tMsg").hidden = true;
  for (const part of String(text).split(/[,\n\r;]+/)) {
    const name = part.trim().replace(/\s+/g, " ");
    if (name && !T.chips.some((t) => t.toLowerCase() === name.toLowerCase())) T.chips.push(name);
  }
  drawChips();
}
const tIn = $("tIn");
let hold = null, holdLoop = null;
const stopHold = () => {
  clearTimeout(hold);
  clearInterval(holdLoop);
  hold = holdLoop = null;
};
tIn.addEventListener("keydown", (e) => {
  if (e.key === "Enter" || e.key === ",") {
    e.preventDefault();
    addChips(tIn.value);
    tIn.value = "";
  } else if ((e.key === "Backspace" || e.key === "Delete") && !tIn.value) {
    e.preventDefault();
    if (e.repeat || hold || holdLoop) return;
    T.chips.pop();
    drawChips();
    // Held down: one after another.
    hold = setTimeout(() => (holdLoop = setInterval(() => (T.chips.length ? (T.chips.pop(), drawChips()) : stopHold()), 90)), 350);
  }
});
tIn.addEventListener("keyup", (e) => (e.key === "Backspace" || e.key === "Delete") && stopHold());
tIn.addEventListener("paste", (e) => {
  const t = e.clipboardData.getData("text");
  if (/[,\n\r;]/.test(t)) {
    e.preventDefault();
    addChips(tIn.value + t);
    tIn.value = "";
  }
});
tIn.addEventListener("blur", () => {
  stopHold();
  if (tIn.value.trim()) {
    addChips(tIn.value);
    tIn.value = "";
  }
});
$("tBox").addEventListener("click", (e) => {
  const x = e.target.closest("button[data-i]");
  if (x) {
    T.chips.splice(+x.dataset.i, 1);
    drawChips();
  }
  tIn.focus();
});
$("tSubmit").addEventListener("click", async () => {
  if (tIn.value.trim()) {
    addChips(tIn.value);
    tIn.value = "";
  }
  if (!T.chips.length) return tIn.focus();
  const msg = $("tMsg");
  try {
    const d = await api("/api/tags/import", { names: T.chips });
    msg.className = "imsg " + (d.added ? "ok" : "warn");
    msg.textContent = (d.added ? `Added ${tagWord(d.added)} to the list.` : "Nothing added.") + (d.skipped ? ` ${d.skipped} already in the list, so skipped.` : "");
    msg.hidden = false;
    if (d.added) {
      T.chips = [];
      drawChips();
      T.filter = "Imported";
      await tReload();
      $("tResults").scrollIntoView({ behavior: "smooth", block: "start" });
    }
  } catch (e) {
    msg.className = "imsg warn";
    msg.textContent = e.message;
    msg.hidden = false;
  }
});

addEventListener("click", (e) => {
  if (!e.target.closest("#tDelete, #tRerun, #tBulkRerun, #tFrom")) disarm();
});

if (location.hash === "#tags" && !document.body.classList.contains("no-tags")) showTab(true);
}
