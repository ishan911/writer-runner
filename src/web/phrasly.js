// Phrasly settings panel (Danny, Basecamp 2026-12-22): Phrasly's own Rewrite
// strength and Text settings, in its words, saved through Laravel to the same
// Settings as Writer settings in the admin. The next Phrasly call sends them.
{
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  let info = null, saved = null, now = null;

  const same = () => JSON.stringify(saved) === JSON.stringify(now);
  const summary = (s) => [info.modes.find((m) => m.key === s.mode)?.name, (info.lengths[s.sentence_length] || "") + " sentences",
    s.cleaner_grammar ? "Cleaner grammar" : null, s.proofread ? "Proofread" : null].filter(Boolean).join(" · ");

  function draw() {
    const at = info.modes.findIndex((m) => m.key === now.mode);
    $("phrLevels").innerHTML = info.modes.map((m, i) =>
      `<button type="button" class="ps-level${i === at ? " chosen" : ""}" role="radio" aria-checked="${i === at}" data-mode="${m.key}">` +
      `<span class="ps-bar${i <= at ? " on" : i === at + 1 ? " next" : ""}"></span><span class="ps-name">${esc(m.name)}</span></button>`).join("");
    const m = info.modes[at];
    $("phrHelp").innerHTML = m ? `<b>${esc(m.name)}.</b> ${esc(m.description)}` : "";
    $("phrLen").innerHTML = Object.entries(info.lengths).map(([k, v]) =>
      `<button type="button" role="radio" aria-checked="${k === now.sentence_length}" class="${k === now.sentence_length ? "on" : ""}" data-len="${k}">${esc(v)}</button>`).join("");
    $("phrGrammar").setAttribute("aria-checked", String(!!now.cleaner_grammar));
    $("phrProof").setAttribute("aria-checked", String(!!now.proofread));
    $("phrNow").textContent = summary(saved);
    $("phrSave").disabled = same();
    $("phrMsg").textContent = same() ? "" : "Not saved yet.";
    $("phrMsg").classList.remove("ok");
  }

  async function call(method, body) {
    const res = await fetch("/api/phrasly", { method, headers: { "content-type": "application/json", "x-writer-page": "1", "x-writer-site": document.body.dataset.site }, body: body && JSON.stringify(body) });
    const d = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(d.error || d.message || `Error ${res.status}`);
    return d;
  }

  function take(d) {
    info = d;
    saved = { ...d.settings };
    now = { ...d.settings };
    for (const p of document.querySelectorAll("#phr [data-help]")) p.textContent = d.help[p.dataset.help] || "";
    draw();
  }

  $("phrLevels").addEventListener("click", (e) => { const b = e.target.closest("[data-mode]"); if (b) { now.mode = b.dataset.mode; draw(); } });
  $("phrLen").addEventListener("click", (e) => { const b = e.target.closest("[data-len]"); if (b) { now.sentence_length = b.dataset.len; draw(); } });
  $("phrGrammar").addEventListener("click", () => { now.cleaner_grammar = !now.cleaner_grammar; draw(); });
  $("phrProof").addEventListener("click", () => { now.proofread = !now.proofread; draw(); });
  // Text settings only, as Phrasly's box: the strength stays as chosen.
  $("phrReset").addEventListener("click", () => { Object.assign(now, info.defaults); draw(); });
  $("phrSave").addEventListener("click", async () => {
    $("phrSave").disabled = true;
    $("phrMsg").textContent = "Saving…";
    try {
      take(await call("POST", now));
      // The grey line alone went unnoticed (2026-12-25): the same toast
      // as "Prompt saved", and the line turns green until the next change.
      $("phrMsg").textContent = "✓ Saved. The next Phrasly request uses these.";
      $("phrMsg").classList.add("ok");
      toast("Phrasly settings saved: " + summary(saved));
    } catch (e) {
      $("phrMsg").textContent = e.message;
      $("phrSave").disabled = false;
      toast("Phrasly settings not saved: " + e.message, "bad");
    }
  });

  call("GET").then(take).catch((e) => { $("phrNow").textContent = "could not load: " + e.message; });
}
