"use strict";
const $ = (s) => document.querySelector(s);
const $$ = (s) => [...document.querySelectorAll(s)];
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const ico = (id, cls = "") => `<svg class="i ${cls}"><use href="#i-${id}"/></svg>`;

let LANG = localStorage.getItem("lang") || null;
let STATE = { docs: [] };
let FILTER = "";              // station filter for the inbox ("" = all)
let SEARCH = "";              // text search filter for the inbox
let FILTER_ISSUES = false;    // quick toggle for errors / warnings
const selected = new Set();
const native = () => (window.pywebview && window.pywebview.api) || null;

function t(key, vars) {
  let s = (I18N[LANG] || I18N.zh)[key] ?? I18N.en[key] ?? key;
  if (vars) for (const [k, v] of Object.entries(vars)) s = s.replace(`{${k}}`, v);
  return s;
}

function applyLang() {
  document.documentElement.lang = LANG;
  $$("[data-i18n]").forEach((el) => (el.textContent = t(el.dataset.i18n)));
  $$("[data-i18n-title]").forEach((el) => (el.title = t(el.dataset.i18nTitle)));
  $$("[data-i18n-placeholder]").forEach((el) => (el.placeholder = t(el.dataset.i18nPlaceholder)));
  $$("[data-i18n-aria]").forEach((el) => el.setAttribute("aria-label", t(el.dataset.i18nAria)));
  $("#btnLang").textContent = LANG === "zh" ? "EN" : "中文";
  setInboxCollapsed(inboxCollapsed(), true);
  renderChips();
  resetLists();   // labels and tooltips live in the rows: rebuild them in the new language
  renderAll();
  if (RV.doc) renderReview();
}

function toast(msg, ms = 3500, action) {
  const el = $("#toast");
  el.innerHTML = esc(msg);
  if (action) {
    const b = document.createElement("button");
    b.className = "btn small";
    b.textContent = action.label;
    b.onclick = action.fn;
    el.appendChild(b);
  }
  el.classList.remove("hidden");
  clearTimeout(toast._t);
  toast._t = setTimeout(() => el.classList.add("hidden"), ms);
}

// Tell screen-reader users what changed without moving focus (polite live region).
// Clearing first makes the same sentence read again. Changes within 250 ms are
// read together, and of one kind (e.g. a search count while typing) only the last.
function announce(msg, kind = msg) {
  const el = $("#announcer");
  if (!el || !msg) return;
  const q = (announce.queue ||= new Map());
  q.delete(kind);
  q.set(kind, msg);
  clearTimeout(announce._t);
  announce._t = setTimeout(() => {
    const text = [...q.values()].slice(-3).join(" ");
    q.clear();
    el.textContent = "";
    setTimeout(() => { el.textContent = text; }, 60);
  }, 250);
}

// In-app Material 3 confirmation dialog (replaces native browser confirm()).
function confirmDialog({ title, message, confirmText, danger = false }) {
  return new Promise((resolve) => {
    const modal = $("#confirmModal"), okBtn = $("#confirmOk"), cancelBtn = $("#confirmCancel");
    $("#confirmTitle").textContent = title || t("confirmTitle");
    $("#confirmMsg").textContent = message || "";
    okBtn.textContent = confirmText || t("confirmBtn");
    okBtn.classList.toggle("danger", !!danger);
    modal.classList.remove("hidden");
    const done = (val) => {
      modal.classList.add("hidden");
      okBtn.onclick = cancelBtn.onclick = modal.onclick = null;
      confirmDialog._cancel = null;
      resolve(val);
    };
    confirmDialog._cancel = () => done(false);
    okBtn.onclick = () => done(true);
    cancelBtn.onclick = () => done(false);
    modal.onclick = (e) => { if (e.target === modal) done(false); };
    (danger ? cancelBtn : okBtn).focus();
  });
}

// Restart a one-shot CSS animation class, then drop it so later re-renders never replay it.
function playOnce(el, cls, ms) {
  if (!el) return;
  el.classList.remove(cls);
  void el.offsetWidth;
  el.classList.add(cls);
  clearTimeout(el["_t_" + cls]);
  el["_t_" + cls] = setTimeout(() => el.classList.remove(cls), ms);
}
// Move the pill behind the current station / tab. Same place = no change, so polling never animates it.
function placeSlider(box, el) {
  if (!box) return;
  let s = box.querySelector(":scope > .slider");
  if (!s) { s = document.createElement("span"); s.className = "slider"; box.prepend(s); }
  if (!el || !el.offsetWidth) { s.style.opacity = "0"; return; }
  const w = el.offsetWidth + "px", h = el.offsetHeight + "px", tr = `translate(${el.offsetLeft}px, ${el.offsetTop}px)`;
  if (s.style.width !== w) s.style.width = w;
  if (s.style.height !== h) s.style.height = h;
  if (s.style.transform !== tr) s.style.transform = tr;
  s.style.opacity = "1";
  if (!s.classList.contains("ready")) requestAnimationFrame(() => requestAnimationFrame(() => s.classList.add("ready")));
}
// The top bar's underline: its two ends ride two springs (see .ink in style.css).
// The end on the side it travels toward leads; the other follows, so the line
// stretches and draws back in. Same place = no change, so polling never moves it.
function placeInk(box, el) {
  if (!box) return;
  let ink = box.querySelector(":scope > .ink");
  if (!ink) { ink = document.createElement("span"); ink.className = "ink"; ink.setAttribute("aria-hidden", "true"); box.append(ink); }
  if (!el || !el.offsetWidth) { ink.style.opacity = "0"; return; }
  const inset = 10;
  const l = el.offsetLeft + inset, r = box.clientWidth - (el.offsetLeft + el.offsetWidth) + inset;
  const shown = ink.style.opacity === "1";
  if (shown && ink.style.left === l + "px" && ink.style.right === r + "px") return;
  // where the line is on screen now (it may still be moving), not where it was headed
  const was = ink.getBoundingClientRect().left - box.getBoundingClientRect().left;
  // appearing (first paint, or back from a branch filter): fade in where it belongs, no slide
  if (!shown) ink.classList.remove("ready");
  ink.classList.toggle("leftward", shown && !isNaN(was) && l < was);
  ink.style.left = l + "px";
  ink.style.right = r + "px";
  ink.style.opacity = "1";
  if (!ink.classList.contains("ready")) { void ink.offsetWidth; setTimeout(() => ink.classList.add("ready"), 50); }
}
function placeSliders() {
  placeInk($("#map .stations"), $("#map .station.sel"));
  placeSlider($(".tabs"), $(".tab.active"));
}
window.addEventListener("resize", placeSliders);

// Collapsible inbox, remembered per viewer.
// Collapsed, the inbox steps out entirely and a small floating button brings it back.
const inboxCollapsed = () => $(".desk").classList.contains("inbox-collapsed");
function setInboxCollapsed(c, quiet) {
  $(".desk").classList.toggle("inbox-collapsed", c);
  $("#btnExpandInbox").classList.toggle("hidden", !c);
  $("#inboxToggle").title = t("collapseInbox");
  $("#inboxToggle").setAttribute("aria-label", t("collapseInbox"));
  $("#btnExpandInbox").setAttribute("aria-label", t("expandInbox"));
  if (!quiet) {
    try { localStorage.setItem("inboxCollapsed", c ? "1" : ""); } catch {}
    (c ? $("#btnExpandInbox") : $("#inboxToggle")).focus();
  }
}
try { if (localStorage.getItem("inboxCollapsed") === "1") setInboxCollapsed(true, true); } catch {}
$("#inboxToggle").onclick = () => setInboxCollapsed(true);
$("#btnExpandInbox").onclick = () => setInboxCollapsed(false);

// Per-launch key injected by the server; required on every /api call.
const D2X_KEY = document.querySelector('meta[name="d2x-key"]')?.content || "";
const keyed = (url) => url + (url.includes("?") ? "&" : "?") + "k=" + encodeURIComponent(D2X_KEY);
function apiHeaders(json) {
  const h = { "X-D2X-Key": D2X_KEY };
  if (json) h["Content-Type"] = "application/json";
  return h;
}

async function api(path, opts = {}) {
  const res = await fetch(path, {
    ...opts,
    headers: apiHeaders(opts.body && !(opts.body instanceof FormData)),
  });
  const ct = res.headers.get("content-type") || "";
  const data = ct.includes("json") ? await res.json() : res;
  if (!res.ok && ct.includes("json")) throw Object.assign(new Error(data.error || res.status), { data });
  return data;
}

// ---------------- stations ----------------
// Where a document is on the line. Read = waiting or OCR, Build = AI table.
function stationOf(d) {
  if (d.status === "queued" || d.status === "ocr") return "read";
  if (d.status === "ai") return "build";
  if (d.status === "error") return "errors";
  if (d.confirmed) return "confirmed";
  return "review";
}
const erpDone = (d) => d.erp_state === "sent" || d.erp_state === "already";
const isBusy = (d) => ["queued", "ocr", "ai"].includes(d.status);
const toReview = () => (STATE.docs || []).filter((d) => d.status === "ready" && !d.confirmed);

// ---------------- state polling ----------------
let qrUrl = "";
async function refresh() {
  try {
    STATE = await api("/api/state");
  } catch (e) {
    return;
  }
  if (!LANG) { LANG = STATE.ui_lang || "zh"; applyLang(); }
  const urls = STATE.phone_urls || [];
  for (const sel of [$("#phoneUrl"), $("#phoneUrlBig")]) {
    if (sel.options.length !== urls.length || [...sel.options].some((o, i) => o.value !== urls[i])) {
      const cur = sel.value || qrUrl;
      sel.innerHTML = urls.map((u) => `<option value="${esc(u)}">${esc(u.replace(/^http:\/\//, "").replace(/\/m\/.*/, ""))}</option>`).join("");
      if (urls.includes(cur)) sel.value = cur;
    }
  }
  const want = urls.includes(qrUrl) ? qrUrl : (urls[0] || "");
  if (want && want !== $("#qr").dataset.u) {
    qrUrl = want;
    for (const img of [$("#qr"), $("#qrBig")]) {
      img.src = keyed("/api/qr.png?u=" + encodeURIComponent(qrUrl));
      img.title = qrUrl;
      img.dataset.u = qrUrl;
    }
    $("#phoneUrl").value = $("#phoneUrlBig").value = qrUrl;
  }
  const pc = $("#phoneCount");
  pc.textContent = STATE.phone_uploads ? t("phoneCount", { n: STATE.phone_uploads }) : "";
  if ((STATE.phone_uploads || 0) > (refresh.phoneSeen ?? STATE.phone_uploads ?? 0)) announce(t("srPhoneNew"));
  refresh.phoneSeen = STATE.phone_uploads || 0;
  pc.classList.toggle("hidden", !STATE.phone_uploads);
  $("#watchPath").textContent = $("#emptyWatch").textContent = STATE.watch_dir || "—";
  renderChips();
  if (RV.doc) {
    const s = STATE.docs.find((d) => d.id === RV.doc.id);
    if (!s) { forgetReviewTime(RV.doc.id); RV.doc = null; }
    else if ((s.status !== RV.doc.status || s.img_ver !== RV.doc.img_ver) && !RV.editing) {
      await openReview(RV.doc.id, true);
    }
  }
  if (!RV.doc && !RV.loading) {
    const next = toReview()[0];
    if (next) await openReview(next.id);
  }
  renderAll();
}

// What this edition ships: hide the controls of destinations it does not have.
function applyEdition() {
  if (STATE.app_name && document.title !== STATE.app_name) {
    document.title = STATE.app_name;
    $("#brandName").textContent = STATE.app_name;
  }
  const dm = hasDest("dynamod"), erp = hasDest("erp");
  for (const el of [$("#btnDm"), $("#btnDmFromWb"), $('.set-item[data-sec="dm"]')]) el.classList.toggle("hidden", !dm);
  for (const el of [$("#btnErpAll"), $("#rvErp"), $('.set-item[data-sec="erp"]')]) el.classList.toggle("hidden", !erp);
}

function renderAll() {
  applyEdition();
  renderMap();
  renderDocs();
  renderWork();
}

function renderModePickers() {
  const so = $("#selOcr"), sa = $("#selAi");
  if (document.activeElement !== so && STATE.ocr_mode) so.value = STATE.ocr_mode;
  if (document.activeElement !== sa && STATE.ai_mode_setting) sa.value = STATE.ai_mode_setting;
  so.querySelector('[value="vision"]').textContent = t(STATE.vision_ready ? "ocrOptVision" : "ocrOptVisionNo");
  sa.querySelector('[value="online"]').textContent = t("aiOptOnline").replace("DeepSeek", STATE.llm_model || "DeepSeek");
}
async function saveMode(key, value) {
  await api("/api/settings", { method: "POST", body: JSON.stringify({ [key]: value }) });
  toast(key === "OCR_MODE" && value === "vision" && !STATE.vision_ready ? t("visionNeedKey") : t("modeSaved"), 5000);
  refresh();
}
$("#selOcr").onchange = (e) => saveMode("OCR_MODE", e.target.value);
$("#selAi").onchange = (e) => saveMode("AI_MODE", e.target.value);

// The small text beside each picker says what is actually in use right now.
function renderChips() {
  if (!STATE.ai_mode) return;
  renderModePickers();
  const ai = $("#chipAi");
  if (!STATE.llm_ready) {
    ai.textContent = t("engNoKey");
    ai.className = "off";
    ai.title = t("clickToConfig");
  } else if (STATE.ai_mode === "online") {
    ai.textContent = STATE.llm_model || "LLM";
    ai.className = "";
    ai.removeAttribute("title");
  } else {
    ai.textContent = t("engRules");
    ai.className = "";
    ai.removeAttribute("title");
  }
  $("#chipOcr").textContent = STATE.ocr_engine === "vision" ? t("engVision") : t("engLocal");
}
$("#chipAi").onclick = (e) => {
  if (!e.currentTarget.classList.contains("off")) return;
  e.preventDefault();
  openSettings("ai");
};

const setText = (el, text) => { if (el.textContent !== text) el.textContent = text; };
const setClass = (el, cls) => { if (el.className !== cls) el.className = cls; };

// ---------------- the line map ----------------
// Line ink and label colour per destination (label colours are lighter for the ink bar).
const BRANCH = { excel: ["#1f8a4c", "#7fd3a0"], dynamod: ["#e9a300", "#ffd166"], erp: ["#2457c5", "#9db8ff"], other: ["#f7f5ef", "#f7f5ef"] };
const destName = (id) => t({ excel: "brExcel", dynamod: "brDm", erp: "brErp" }[id] || "dest_" + id);
const hasDest = (id) => (STATE.destinations || []).some((d) => d.id === id);
// Has this document reached that destination?
function delivered(d, id) {
  if (id === "excel") return !!d.exported_at;
  if (id === "erp") return erpDone(d);
  const r = (d.deliveries || {})[id];
  return !!r && !["failed", "check"].includes(r.state);
}
function renderMap() {
  const docs = STATE.docs || [];
  const n = (st) => docs.filter((d) => stationOf(d) === st).length;
  const stations = [["", t("stInbox"), docs.length], ["read", t("stRead"), n("read")], ["build", t("stBuild"), n("build")],
    ["review", t("stReview"), n("review")], ["confirmed", t("stConfirmed"), n("confirmed")]];
  if (n("errors")) stations.splice(4, 0, ["errors", t("stErrors"), n("errors")]);
  const hot = n("review") ? "review" : null;
  // Branches leave the line after "Confirmed", one per destination this edition ships.
  const dests = STATE.destinations || [{ id: "excel" }];
  // Rebuild only when the stations or branches change; counts are updated in place,
  // so polling never restarts an animation or eats a click.
  const sig = stations.map((x) => x[0] + ":" + x[1]).join("|") + "::" + dests.map((d) => d.id).join(",");
  if (sig !== renderMap.sig) {
    const labels = dests.map((d) => {
      const ink = BRANCH[d.id] || BRANCH.other;
      return `<button class="br" data-st="d:${esc(d.id)}" style="--br-dot:${ink[0]}" title="${esc(t("filterHint"))}"></button>`;
    });
    $("#map").innerHTML = `<div class="stations">${stations.map(([k, label]) =>
      `<button class="station" data-st="${k}" title="${esc(t("filterHint"))}">
        <span class="ring"></span><span class="lab">${esc(label)} <span class="n"></span></span></button>`).join("")}</div>
      <div class="branches">${labels.join("")}</div>`;
    renderMap.sig = sig;
  }
  for (const [k, , c] of stations) {
    const btn = $(`#map .station[data-st="${k}"]`);
    if (!btn) continue;
    btn.classList.toggle("hot", k === hot);
    btn.classList.toggle("err", k === "errors");
    btn.classList.toggle("sel", FILTER === k);   // "All" is the chosen view when nothing is filtered
    const num = btn.querySelector(".n"), next = String(c);
    if (num.textContent !== next) {
      const first = num.textContent === "";
      num.textContent = next;
      if (!first) { num.classList.remove("tick"); void num.offsetWidth; num.classList.add("tick"); }
    }
  }
  placeInk($("#map .stations"), $("#map .station.sel"));
  for (const d of dests) {
    const key = "d:" + d.id, br = $(`#map .br[data-st="${key}"]`);
    if (!br) continue;
    const c = docs.filter((x) => delivered(x, d.id)).length;
    br.classList.toggle("sel", FILTER === key);
    setText(br, destName(d.id) + (c ? " · " + c : ""));
  }
}
$("#map").addEventListener("click", (e) => {
  const b = e.target.closest("[data-st]");
  if (!b) return;
  setFilter(FILTER === b.dataset.st ? "" : b.dataset.st);
});
function setFilter(st) {
  FILTER = st;
  $("#filterChip").classList.toggle("hidden", !st);
  $("#filterName").textContent = !st ? "" : st.startsWith("d:") ? destName(st.slice(2)) : t("st" + st[0].toUpperCase() + st.slice(1));
  renderAll();
}
$("#filterChip").onclick = () => setFilter("");

// ---------------- inbox ----------------
const SRC = (s) => t("src_" + s);
function docMarker(d) {
  if (isBusy(d)) return "busy";
  if (d.status === "error") return "err";
  if (d.confirmed && erpDone(d)) return "erp";
  if (d.confirmed) return "ok";
  return "";
}
function docMeta(d) {
  if (isBusy(d)) return { cls: "", text: t("st_" + d.status) + (d.progress ? " · " + d.progress : "") };
  if (d.status === "error") return { cls: "err", text: d.error || t("st_error") };
  const parts = [d.ref, t("rows", { n: d.n_rows }), SRC(d.source), d.enhanced && d.enhanced.length ? t("enhancedTag") : ""];
  if (d.confirmed) parts.splice(1, 0, t("confirmed"));
  return { cls: d.warning ? "warn" : "", text: parts.filter(Boolean).join(" · ") };
}
// One row element per document, kept between polls and patched in place: the
// busy spinner keeps turning, focus and hover stay put, and clicks are never lost.
const docRows = new Map();
function resetLists() {
  renderMap.sig = null;
  for (const row of docRows.values()) row.remove();
  docRows.clear();
}
function createDocRow(id) {
  const row = document.createElement("div");
  row.className = "doc";
  row.dataset.id = id;
  row.setAttribute("role", "option");
  row.tabIndex = 0;
  row.innerHTML = `<input type="checkbox" class="sel" tabindex="-1" aria-label="${esc(t("selectOne"))}">
    <i class="mk"></i>
    <div class="doc-main"><div class="doc-title"></div><div class="doc-meta"></div></div>
    <div class="doc-side"><span class="amt"></span><span class="erp-tag"></span></div>
    <button class="del" data-act="del" tabindex="-1" title="${esc(t("del"))}">${ico("trash")}</button>`;
  return row;
}
function patchDocRow(row, d) {
  const open = !!(RV.doc && RV.doc.id === d.id);
  row.classList.toggle("open", open);
  row.setAttribute("aria-selected", String(open));
  const cb = row.querySelector(".sel");
  cb.checked = selected.has(d.id);
  setClass(row.querySelector(".mk"), ("mk " + docMarker(d)).trim());   // same class = the spinner keeps turning
  setText(row.querySelector(".doc-title"), d.status === "ready" || d.confirmed ? (d.title || d.name) : d.name);
  const m = docMeta(d), meta = row.querySelector(".doc-meta");
  setClass(meta, ("doc-meta " + m.cls).trim());
  setText(meta, m.text);
  const amt = row.querySelector(".amt");
  setText(amt, d.total || "");
  amt.classList.toggle("hidden", !d.total);
  const erp = row.querySelector(".erp-tag");
  setText(erp, d.erp_state ? t("erp_" + d.erp_state) : "");
  erp.classList.toggle("failed", d.erp_state === "failed");
  erp.classList.toggle("hidden", !d.erp_state);
  if (d.erp_message) erp.title = d.erp_message; else erp.removeAttribute("title");
  markReviewed(row, d.id);
}
function matchesSearch(d, q) {
  if (!q) return true;
  const hay = [d.title, d.name, d.ref, d.total].filter(Boolean).join(" ").toLowerCase();
  return hay.includes(q);
}
function hasIssue(d) {
  return d.status === "error" || !!d.warning || d.erp_state === "failed";
}
function renderDocs() {
  const all = STATE.docs || [];
  for (const id of [...selected]) if (!all.some((d) => d.id === id)) selected.delete(id);
  const q = SEARCH.trim().toLowerCase();
  let docs = FILTER.startsWith("d:") ? all.filter((d) => delivered(d, FILTER.slice(2)))
    : FILTER ? all.filter((d) => stationOf(d) === FILTER) : all;
  if (FILTER_ISSUES) docs = docs.filter(hasIssue);
  if (q) docs = docs.filter((d) => matchesSearch(d, q));
  renderDocs.visible = docs;
  const list = $("#docList");
  const shown = new Set(docs.map((d) => d.id));
  for (const [id, row] of docRows) if (!shown.has(id)) { row.remove(); docRows.delete(id); }
  let cursor = list.firstElementChild;
  const firstLoad = !renderDocs.known && docs.length > 0;
  for (const [i, d] of docs.entries()) {
    let row = docRows.get(d.id);
    if (!row) {
      row = createDocRow(d.id);
      docRows.set(d.id, row);
      // only documents that just arrived slide in; rows coming back from a filter appear at once
      if (firstLoad) row.style.setProperty("--i", Math.min(i, 12));
      if (renderDocs.known && !renderDocs.known.has(d.id)) {
        row.classList.add("arrive");
        row.addEventListener("animationend", () => row.classList.remove("arrive"), { once: true });
      }
    }
    patchDocRow(row, d);
    if (row !== cursor) list.insertBefore(row, cursor);
    else cursor = cursor.nextElementSibling;
  }
  if (firstLoad) playOnce(list, "stagger-in", 600 + 28 * Math.min(docs.length, 12));
  renderDocs.known = new Set(all.map((d) => d.id));
  // reading finished or failed since the last poll
  const was = renderDocs.status || new Map();
  for (const d of all) {
    const before = was.get(d.id);
    if (before && isBusy({ status: before }) && d.status === "ready") announce(t("srDocReady", { name: d.title || d.name }));
    if (before && before !== "error" && d.status === "error") announce(t("srDocError", { name: d.name }));
  }
  renderDocs.status = new Map(all.map((d) => [d.id, d.status]));
  // how many bills a search or filter leaves (said once typing pauses)
  const view = `${q}|${FILTER}|${FILTER_ISSUES}`;
  if (renderDocs.view !== undefined && view !== renderDocs.view) announce(t("srShown", { n: docs.length }), "shown");
  renderDocs.view = view;
  // select-all covers what the search / filter shows, in every status
  $("#selAll").checked = docs.length > 0 && docs.every((d) => selected.has(d.id));
  $("#selAll").disabled = !docs.length;
  $("#inboxCount").textContent = all.length ? t("docsCount", { n: all.length }) : "";
  const emptyMsg = $("#inboxEmpty");
  emptyMsg.classList.toggle("hidden", docs.length > 0);
  emptyMsg.textContent = all.length ? t("inboxEmptyFilter") : t("inboxEmpty");
  renderSelBar();
}
$("#inboxSearch").addEventListener("input", (e) => {
  SEARCH = e.target.value;
  $("#inboxSearchClear").classList.toggle("hidden", !SEARCH);
  renderDocs();
});
// Search: one element. Closed it is the magnifier; opening grows it into the field.
function setSearchOpen(open, { focus = true } = {}) {
  const box = $("#searchBox"), input = $("#inboxSearch"), btn = $("#searchToggle");
  if (box.classList.contains("open") === open) { if (open && focus) input.focus(); return; }
  box.classList.toggle("open", open);
  btn.setAttribute("aria-expanded", String(open));
  btn.tabIndex = open ? -1 : 0;
  input.tabIndex = open ? 0 : -1;
  if (open && focus) input.focus({ preventScroll: true });
  if (!open && focus) btn.focus({ preventScroll: true });
}
$("#searchToggle").onclick = () => setSearchOpen(true);
// fold back into the icon when it is left empty
$("#inboxSearch").addEventListener("blur", () => setTimeout(() => {
  if (!SEARCH && !$("#searchBox").contains(document.activeElement)) setSearchOpen(false, { focus: false });
}, 120));
$("#inboxSearch").addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  e.stopPropagation();
  if (SEARCH) $("#inboxSearchClear").click();
  setSearchOpen(false);
});
$("#inboxSearchClear").onclick = () => {
  SEARCH = "";
  $("#inboxSearch").value = "";
  $("#inboxSearchClear").classList.add("hidden");
  $("#inboxSearch").focus();
  renderDocs();
};
$("#filterIssues").onclick = (e) => {
  FILTER_ISSUES = !FILTER_ISSUES;
  e.currentTarget.setAttribute("aria-pressed", String(FILTER_ISSUES));
  renderDocs();
};
function renderSelBar() {
  const n = selected.size;
  $("#selBar").classList.toggle("hidden", !n);
  $("#selCount").textContent = t("selCount", { n });
  if (renderSelBar.n !== undefined && n !== renderSelBar.n) announce(n ? t("selCount", { n }) : t("srSelNone"), "sel");
  renderSelBar.n = n;
  // export / DynaMod / ERP act on the ready documents only; delete takes them all
  const ready = selectedReady().length;
  $("#btnExport").disabled = !ready;
  $("#btnErpAll").disabled = !STATE.erp_ready || !ready;
  $("#btnErpAll").title = STATE.erp_ready ? "" : t("erpNotSet");
  $("#btnDm").disabled = !native() || !ready;
  $("#btnDelSelText").textContent = t("delSelected", { n });
}

// Shift+click: everything shown between the last clicked row and this one
// takes this row's new state.
let selAnchor = null;
function selectRange(id, on) {
  const ids = (renderDocs.visible || []).map((d) => d.id);
  const a = ids.indexOf(selAnchor), b = ids.indexOf(id);
  if (a < 0 || b < 0) return false;
  for (const x of ids.slice(Math.min(a, b), Math.max(a, b) + 1)) on ? selected.add(x) : selected.delete(x);
  return true;
}

async function deleteSelected() {
  const ids = (STATE.docs || []).filter((d) => selected.has(d.id)).map((d) => d.id);
  if (!ids.length) return;
  const docs = STATE.docs.filter((d) => selected.has(d.id));
  const sent = docs.filter((d) => erpDone(d) || delivered(d, "dynamod")).length;
  const ok = await confirmDialog({
    title: t("confirmDeleteTitle"),
    message: sent ? t("bulkDelAskSent", { n: ids.length, m: sent }) : t("bulkDelAsk", { n: ids.length }),
    confirmText: t("deleteBtn"), danger: true,
  });
  if (!ok) return;
  const rows = ids.map((id) => docRows.get(id)).filter(Boolean);
  rows.forEach((r) => r.classList.add("leaving"));
  let r;
  try {
    [r] = await Promise.all([
      api("/api/docs/delete", { method: "POST", body: JSON.stringify({ ids }) }),
      new Promise((res) => setTimeout(res, 180)),
    ]);
  } catch (err) {
    rows.forEach((row) => row.classList.remove("leaving"));
    return toast(String(err.message || err), 5000);
  }
  for (const id of r.deleted || []) {
    selected.delete(id);
    forgetReviewTime(id);
    if (RV.doc && RV.doc.id === id) { RV.doc = null; RV.editing = false; }
  }
  const failed = r.failed || [];
  for (const f of failed) docRows.get(f.id)?.classList.remove("leaving");   // stay selected
  if (failed.length) toast(t("bulkDelPartial", { x: (r.deleted || []).length, y: failed.length }), 6000);
  else toast(t("bulkDelDone", { n: r.deleted.length }));
  refresh();
}
$("#btnDelSel").onclick = deleteSelected;

$("#docList").addEventListener("click", async (e) => {
  const row = e.target.closest(".doc");
  if (!row) return;
  const id = row.dataset.id;
  if (e.target.classList.contains("sel")) {
    const on = e.target.checked;
    if (!(e.shiftKey && selectRange(id, on))) on ? selected.add(id) : selected.delete(id);
    selAnchor = id;
    renderDocs();
    return;
  }
  if (e.shiftKey && !e.target.closest("[data-act=del]")) {
    // Shift+click on a row selects the range instead of opening it
    const on = !selected.has(id);
    if (!selectRange(id, on)) on ? selected.add(id) : selected.delete(id);
    selAnchor = id;
    getSelection()?.removeAllRanges();
    renderDocs();
    return;
  }
  if (e.target.closest("[data-act=del]")) {
    const ok = await confirmDialog({ title: t("confirmDeleteTitle"), message: t("deleteAsk"), confirmText: t("deleteBtn"), danger: true });
    if (!ok) return;
    row.classList.add("leaving");
    try {
      await Promise.all([api(`/api/doc/${id}`, { method: "DELETE" }), new Promise((r) => setTimeout(r, 180))]);
    } catch (err) {
      row.classList.remove("leaving");
      return toast(String(err.message || err), 5000);
    }
    selected.delete(id);
    forgetReviewTime(id);
    if (RV.doc && RV.doc.id === id) { RV.doc = null; RV.editing = false; }
    refresh();
    return;
  }
  const d = STATE.docs.find((x) => x.id === id);
  if (!d) return;
  if (d.status === "ready" || d.status === "error") {
    if (RV.editing && hasUnsaved()) {
      const ok = await confirmDialog({ title: t("confirmUnsavedTitle"), message: t("unsaved"), confirmText: t("discardBtn"), danger: true });
      if (!ok) return;
    }
    await openReview(id);
    renderAll();
  } else toast(t("stillReading"));
});

$("#docList").addEventListener("keydown", (e) => {
  if (e.key === "Delete" && selected.size && !anyModalOpen()) {
    e.preventDefault();
    deleteSelected();
    return;
  }
  const row = e.target.closest(".doc");
  if (!row || e.target !== row) return;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    (e.key === "ArrowDown" ? row.nextElementSibling : row.previousElementSibling)?.focus();
  } else if (e.key === "Enter") {
    e.preventDefault();
    row.click();
  } else if (e.key === " ") {
    e.preventDefault();
    const cb = row.querySelector(".sel");
    if (!cb.disabled) cb.click();
  }
});

$("#selAll").addEventListener("change", (e) => {
  for (const d of renderDocs.visible || []) e.target.checked ? selected.add(d.id) : selected.delete(d.id);
  selAnchor = null;
  renderDocs();
});

// ---------------- work area: empty / idle / review ----------------
function renderWork() {
  const docs = STATE.docs || [];
  const view = !docs.length ? "empty" : RV.doc ? "review" : "idle";
  const emptyWas = !$("#empty").classList.contains("hidden");
  $("#empty").classList.toggle("hidden", view !== "empty");
  if (view === "empty" && !emptyWas) {
    $("#empty").querySelectorAll(".empty-phone, .empty-ways > *").forEach((el, i) => el.style.setProperty("--i", i));
    playOnce($("#empty"), "stagger-in", 900);
  }
  $("#idle").classList.toggle("hidden", view !== "idle");
  $("#review").classList.toggle("hidden", view !== "review");
  if (view === "idle") {
    const busy = docs.filter(isBusy).length;
    $("#idleMsg").textContent = busy ? t("idleBusy", { n: busy }) : t("idleDone");
  }
  if (view === "review") renderNext();
}

// ---------------- adding files ----------------
async function uploadFiles(files) {
  if (!files.length) return;
  const fd = new FormData();
  for (const f of files) fd.append("files", f, f.name);
  const res = await api("/api/upload", { method: "POST", body: fd });
  if (res.added.length) toast(t("uploaded", { n: res.added.length }));
  if (res.rejected.length) toast(t("rejected", { f: res.rejected.join(", ") }), 5000);
  refresh();
}

$("#btnFiles").onclick = async () => {
  if (native()) {
    const paths = await native().open_files();
    if (paths && paths.length) {
      const r = await api("/api/add-paths", { method: "POST", body: JSON.stringify({ paths }) });
      toast(t("uploaded", { n: r.added.length }));
      refresh();
    }
  } else {
    const inp = document.createElement("input");
    inp.type = "file"; inp.multiple = true; inp.accept = "image/*,.pdf,.heic";
    inp.onchange = () => uploadFiles([...inp.files]);
    inp.click();
  }
};
// Empty state: a soft light follows the pointer along the cards' edges (purely visual).
(() => {
  const box = $("#empty");
  let raf = 0, ev = null;
  box.addEventListener("pointermove", (e) => {
    ev = e;
    if (raf) return;
    raf = requestAnimationFrame(() => {
      raf = 0;
      for (const card of box.querySelectorAll(".way")) {
        const r = card.getBoundingClientRect();
        card.style.setProperty("--mx", ev.clientX - r.left + "px");
        card.style.setProperty("--my", ev.clientY - r.top + "px");
      }
    });
  });
  box.addEventListener("pointerenter", () => box.classList.add("lit"));
  box.addEventListener("pointerleave", () => box.classList.remove("lit"));
})();
$("#emptyFiles").onclick = () => $("#btnFiles").click();

$("#btnScan").onclick = async () => {
  try {
    const r = await api("/api/scan", { method: "POST", body: "{}" });
    if (r.ok) { toast(t("uploaded", { n: 1 })); refresh(); }
  } catch (e) {
    toast(t("scanErr", { e: e.data?.error || e.message }), 6000);
  }
};
$("#emptyScan").onclick = () => $("#btnScan").click();

$("#btnWatchOpen").onclick = () => native()?.open_path(STATE.watch_dir);
$("#btnWatchPick").onclick = async () => {
  const p = await native()?.pick_folder();
  if (p) { await api("/api/settings", { method: "POST", body: JSON.stringify({ WATCH_DIR: p }) }); refresh(); }
};
$("#emptyWatchPick").onclick = () => $("#btnWatchPick").click();

// Phone QR popover: grows from the Phone button; Esc or a click outside closes it.
function setPhonePop(open) {
  $("#phonePop").classList.toggle("hidden", !open);
  $("#btnPhone").classList.toggle("on", open);
  $("#btnPhone").setAttribute("aria-expanded", open);
}
$("#btnPhone").onclick = (e) => { e.stopPropagation(); setPhonePop($("#phonePop").classList.contains("hidden")); };
$("#phonePopClose").onclick = () => setPhonePop(false);
document.addEventListener("click", (e) => {
  if (!$("#phonePop").classList.contains("hidden") && !e.target.closest("#phonePop, #btnPhone")) setPhonePop(false);
  if (!$("#rerunMenu").classList.contains("hidden") && !e.target.closest("#rerunMenu, #rvRerun")) setRerun(false);
});
for (const sel of [$("#phoneUrl"), $("#phoneUrlBig")]) {
  sel.onchange = () => { qrUrl = sel.value; $("#qr").dataset.u = ""; refresh(); };
}

let dragDepth = 0;
window.addEventListener("dragenter", (e) => { e.preventDefault(); dragDepth++; $("#drop").classList.remove("hidden"); });
window.addEventListener("dragleave", (e) => { e.preventDefault(); if (--dragDepth <= 0) { dragDepth = 0; $("#drop").classList.add("hidden"); } });
window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => {
  e.preventDefault();
  dragDepth = 0;
  $("#drop").classList.add("hidden");
  uploadFiles([...(e.dataTransfer?.files || [])]);
});

// Ctrl+V: paste images (e.g. copied in WeChat, screenshots) or files copied in Explorer.
document.addEventListener("paste", (e) => {
  const tag = e.target?.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return; // normal text paste
  const cd = e.clipboardData;
  if (!cd) return;
  let files = [...(cd.files || [])];
  if (!files.length) {
    files = [...(cd.items || [])].filter((it) => it.kind === "file").map((it) => it.getAsFile()).filter(Boolean);
  }
  if (!files.length) return;
  e.preventDefault();
  const stamp = new Date().toTimeString().slice(0, 8).replace(/:/g, "");
  files = files.map((f, i) => {
    // Clipboard bitmaps arrive as "image.png"; give them a useful name.
    if (!f.name || /^image\.(png|jpe?g|bmp|gif)$/i.test(f.name)) {
      const ext = (f.type.split("/")[1] || "png").replace("jpeg", "jpg");
      return new File([f], `paste_${stamp}${files.length > 1 ? "_" + (i + 1) : ""}.${ext}`, { type: f.type });
    }
    return f;
  });
  uploadFiles(files);
});

// ---------------- export ----------------
const selectedReady = () => STATE.docs.filter((d) => selected.has(d.id) && d.status === "ready").map((d) => d.id);
$("#btnExport").onclick = async () => {
  const ids = selectedReady();
  if (!ids.length) return toast(t("noneSelected"));
  const mode = $("#exportMode").value;
  const stamp = new Date().toISOString().slice(0, 16).replace(/[-:T]/g, "");
  const name = `Doc2Excel_${stamp}.xlsx`;
  if (native()) {
    const path = await native().save_dialog(name);
    if (!path) return;
    const r = await api("/api/export", { method: "POST", body: JSON.stringify({ ids, mode, path }) });
    toast(t("exported", { p: r.path }), 8000, { label: t("openFile"), fn: () => native().open_path(r.path) });
    refresh();
  } else {
    const res = await fetch("/api/export", { method: "POST", headers: apiHeaders(true), body: JSON.stringify({ ids, mode }) });
    const blob = await res.blob();
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob); a.download = name; a.click();
    refresh();
  }
};

// ---------------- SmartAcc DynaMod ----------------
let dmLast = { workbook: "", out_dir: "" };

function showDmResult(r) {
  dmLast = { workbook: r.workbook || "", out_dir: r.out_dir || "" };
  const rows = (r.results || []).map((x) => {
    const status = x.ok
      ? `<td class="ok">${esc(t("dmOk", { n: x.lines }))}</td>`
      : `<td class="bad">${esc(t("dmBad"))}</td>`;
    const why = x.ok ? esc(x.path) : esc((x.problems || []).join("；"));
    return `<tr><td><b>${esc(x.doc_id)}</b><div class="why">${why}</div></td>${status}</tr>`;
  });
  $("#dmTable").innerHTML = rows.join("");
  const notes = [...(r.notes || [])];
  if ((r.results || []).some((x) => !x.ok) && r.workbook) notes.push(t("dmCheckInWb"));
  $("#dmNotes").textContent = notes.join(" ");
  $("#dmOpenWb").classList.toggle("hidden", !r.workbook || !native());
  $("#dmOpenDir").classList.toggle("hidden", !native());
  $("#dmResult").classList.remove("hidden");
}

function dmError(e) {
  const code = e.data?.error;
  if (code === "dm_workbook_missing") return toast(t("dmNeedWb"), 7000);
  if (code === "dm_not_workbook") return toast(t("dmNotWb"), 7000);
  if (code === "no_ready_docs") return toast(t("noneSelected"));
  toast(String(e.message || e), 7000);
}

$("#btnDm").onclick = async () => {
  const ids = selectedReady();
  if (!ids.length) return toast(t("noneSelected"));
  if (!native()) return;
  const stamp = new Date().toISOString().slice(0, 16).replace(/[-:T]/g, "");
  const path = await native().save_dialog(`进单整理_${stamp}.xlsx`);
  if (!path) return;
  try {
    showDmResult(await api("/api/dynamod/export", { method: "POST", body: JSON.stringify({ ids, path }) }));
  } catch (e) { dmError(e); }
};

$("#btnDmFromWb").onclick = async () => {
  if (!native()) return toast(t("needDesktop"));
  const path = await native().open_xlsx();
  if (!path) return;
  try {
    showDmResult(await api("/api/dynamod/from_workbook", { method: "POST", body: JSON.stringify({ path }) }));
  } catch (e) { dmError(e); }
};

$("#dmClose").onclick = () => $("#dmResult").classList.add("hidden");
$("#dmOpenWb").onclick = () => dmLast.workbook && native()?.open_path(dmLast.workbook);
$("#dmOpenDir").onclick = () => dmLast.out_dir && native()?.open_path(dmLast.out_dir);
$("#dmPickWb").onclick = async () => {
  const p = await native()?.open_xlsx();
  if (p) $('#settings [name="DYNAMOD_WORKBOOK"]').value = p;
};
$("#dmPickStock").onclick = async () => {
  const n = native();
  const p = await (n?.open_stock ? n.open_stock() : n?.open_xlsx());
  if (p) { $('#settings [name="DYNAMOD_STOCK_FILE"]').value = p; $("#dmStockInfo").textContent = t("dmStockUnsaved"); }
};
// What Doc2Excel read from the DynaMod barcode export (the saved setting).
async function showStockInfo() {
  const el = $("#dmStockInfo");
  if (!el) return;
  try {
    const s = await api("/api/dynamod/stock");
    el.className = "hint" + (s.set && !s.ok ? " warn" : "");
    el.textContent = !s.set ? t("dmStockNone")
      : s.ok ? t("dmStockOk", { n: s.items, b: s.barcodes }) + (s.suppliers ? t("dmStockSup", { s: s.suppliers }) : "")
      : t("dmStockErr", { e: s.error });
    $("#dmLearnedLine").classList.toggle("hidden", !s.learned);
    $("#dmLearnedText").textContent = s.learned ? t("dmLearned", { n: s.learned }) : "";
    showStockInfo.learned = s.learned || 0;
  } catch { el.textContent = ""; $("#dmLearnedLine").classList.add("hidden"); }
}
$("#dmLearnedClear").onclick = async () => {
  const n = showStockInfo.learned || 0;
  if (!n) return;
  const ok = await confirmDialog({ title: t("dmLearnedClearTitle"), message: t("dmLearnedClearAsk", { n }), confirmText: t("dmLearnedClearBtn"), danger: true });
  if (!ok) return;
  try {
    const r = await api("/api/dynamod/learned/clear", { method: "POST", body: "{}" });
    toast(t("dmLearnedCleared", { n: r.cleared }));
  } catch (e) { toast(String(e.message || e), 5000); }
  showStockInfo();
};
$("#dmPickOut").onclick = async () => {
  const p = await native()?.pick_folder();
  if (p) $('#settings [name="DYNAMOD_OUT_DIR"]').value = p;
};

// ---------------- review / edit ----------------
// textDraft: the OCR text being edited (null = not changed, show the doc's own text)
const RV = { doc: null, draft: null, undo: [], editing: false, page: 0, zoom: 1, viewRot: 0, loading: false, textDraft: null };

// ---------------- review time ----------------
// Time each document has been open in the review screen while the window is
// in front (paused on another document, a blurred window or a hidden page),
// kept per doc id in localStorage. Past REVIEWED_AFTER_MS the list marks the
// document as reviewed.
const REVIEWED_AFTER_MS = 10 * 60 * 1000;
const RT_KEY = "d2x.reviewTime";
const RT = { times: {}, id: null, since: 0, saved: 0 };
try { RT.times = JSON.parse(localStorage.getItem(RT_KEY)) || {}; } catch { RT.times = {}; }
const isReviewed = (id) => (RT.times[id] || 0) >= REVIEWED_AFTER_MS;
function saveReviewTime() {
  try { localStorage.setItem(RT_KEY, JSON.stringify(RT.times)); } catch { /* storage full or off: keep counting in memory */ }
  RT.saved = Date.now();
}
// Add the time since the last call to the document being timed, then time
// the document in front now (or none). Called every second and on every
// change of document, focus or visibility.
function reviewTick(force) {
  const now = Date.now();
  const timed = RT.id;
  if (timed && RT.since) {
    const before = isReviewed(timed);
    RT.times[timed] = (RT.times[timed] || 0) + (now - RT.since);
    if (!before && isReviewed(timed)) {
      const row = docRows.get(timed);
      if (row) markReviewed(row, timed);
      force = true;
    }
  }
  const shown = RV.doc && !$("#review").classList.contains("hidden");
  const front = document.visibilityState === "visible" && document.hasFocus() && shown ? RV.doc.id : null;
  if (front !== timed) force = true;
  RT.id = front;
  RT.since = front ? now : 0;
  if (force || now - RT.saved > 5000) saveReviewTime();
}
function forgetReviewTime(id) {
  if (RT.id === id) { RT.id = null; RT.since = 0; }
  if (id in RT.times) { delete RT.times[id]; saveReviewTime(); }
}
function markReviewed(row, id) {
  const on = isReviewed(id);
  row.classList.toggle("reviewed", on);
  if (on) {
    row.title = t("reviewedHint");
    const name = row.querySelector(".doc-title")?.textContent || "";
    row.setAttribute("aria-label", `${name} — ${t("reviewedHint")}`);
  } else {
    row.removeAttribute("title");
    row.removeAttribute("aria-label");
  }
}
setInterval(() => reviewTick(), 1000);
for (const ev of ["focus", "blur"]) window.addEventListener(ev, () => reviewTick(true));
document.addEventListener("visibilitychange", () => reviewTick(true));
window.addEventListener("pagehide", () => reviewTick(true));
const clone = (o) => JSON.parse(JSON.stringify(o));

// ---- OCR text: tidy into aligned columns ----
// The OCR gives "cell | cell | cell" per line. Cells are trimmed, empty cells and
// blank lines dropped, and runs of lines with the same number of cells are padded
// so their "|" line up. Widths are measured in the text box's own font, so
// Chinese and Latin text still align.
let measureCtx = null;
function textWidth(s) {
  if (!measureCtx) {
    measureCtx = document.createElement("canvas").getContext("2d");
    const cs = getComputedStyle($("#ocrText"));
    measureCtx.font = `${cs.fontSize} ${cs.fontFamily}`;
  }
  return measureCtx.measureText(s).width;
}
const PAGE_MARK = /^\s*-{2,}\s*page\s+\d+\s*-{2,}\s*$/i;
function tidyOcr(text) {
  const lines = String(text).replace(/\r\n?/g, "\n").split("\n");
  const out = [];   // items: string (page mark) or array of cells
  for (const ln of lines) {
    if (PAGE_MARK.test(ln)) { out.push(ln.trim()); continue; }
    const cells = ln.split("|").map((c) => c.replace(/\s+/g, " ").trim()).filter(Boolean);
    if (cells.length) out.push(cells);
  }
  const sp = textWidth(" ") || 1, MAX = 30 * sp;
  const res = [];
  for (let i = 0; i < out.length;) {
    if (typeof out[i] === "string") {
      if (res.length) res.push("");
      res.push(out[i++]);
      continue;
    }
    if (out[i].length < 2) { res.push(out[i++][0]); continue; }
    // a block of consecutive rows with two or more cells: column k of each row is
    // padded to the widest column k in the block (a row's last cell is never padded)
    let j = i;
    while (j < out.length && Array.isArray(out[j]) && out[j].length > 1) j++;
    const block = out.slice(i, j);
    const n = Math.max(...block.map((r) => r.length));
    const widths = Array.from({ length: n }, (_, c) =>
      Math.min(MAX, Math.max(0, ...block.filter((r) => c < r.length - 1).map((r) => textWidth(r[c])))));
    for (const r of block) {
      res.push(r.map((cell, c) => {
        if (c === r.length - 1 || block.length < 2) return cell;
        const pad = Math.max(0, Math.round((widths[c] - textWidth(cell)) / sp));
        return cell + " ".repeat(pad);
      }).join(" | "));
    }
    i = j;
  }
  return res.join("\n");
}
// The OCR text as shown (edited, or tidied).
const shownText = () => RV.textDraft ?? tidyOcr(RV.doc?.text || "");

async function openReview(id, keepPage) {
  RV.loading = true;
  try {
    const doc = await api(`/api/doc/${id}`);
    const sameDoc = RV.doc && RV.doc.id === id;
    reviewTick();   // the time so far goes to the document shown until now
    RV.doc = doc;
    reviewTick(true);
    RV.draft = clone(doc.table || { title: "", fields: [], columns: ["Text"], rows: [] });
    RV.undo = [];
    RV.textDraft = null;
    RV.editing = false;
    if (!keepPage || !sameDoc) {
      RV.page = 0; RV.zoom = 1; RV.viewRot = 0;
      // a new bill starts at its top-left corner, on both sides
      for (const el of [$("#imgWrap"), $("#tabTable"), $("#tabText")]) el.scrollTo(0, 0);
    }
    renderReview();
    if (!sameDoc) {
      playOnce($("#tabTable"), "match-cut", 200);
      playOnce($("#fieldsGrid"), "stagger-in", 240 + 20 * RV.draft.fields.length);
      playOnce($("#itemsGrid"), "stagger-in", 240 + 18 * Math.min(RV.draft.rows.length + 1, 16));
    }
  } finally {
    RV.loading = false;
  }
}

// ---- the page image ----
// Fetched (not just img.src = url) so a new document never shows the previous
// one's photo while its own loads, and a late answer is dropped: every load is
// tagged with doc id | page | img_ver-rotate, and only the current tag may land.
const IMG = { key: "", src: "", ctl: null, blob: "" };
function showImgState(state) {   // "" | "loading" | "error"
  const box = $("#imgState");
  box.classList.toggle("hidden", !state);
  box.classList.toggle("err", state === "error");
  $("#imgStateText").textContent = state === "loading" ? t("imgLoading") : state === "error" ? t("imgFailed") : "";
  $("#imgRetry").classList.toggle("hidden", state !== "error");
  $("#imgWrap").setAttribute("aria-busy", String(state === "loading"));
}
async function loadPageImage(key, src, bust = false) {
  IMG.ctl?.abort();
  const ctl = (IMG.ctl = new AbortController());
  IMG.key = key;
  IMG.src = src;
  const img = $("#rvImg");
  img.classList.add("pending");
  delete img.dataset.key;
  img.removeAttribute("src");
  if (IMG.blob) { URL.revokeObjectURL(IMG.blob); IMG.blob = ""; }
  showImgState("loading");
  try {
    const res = await fetch(bust ? `${src}&r=${Date.now()}` : src, { signal: ctl.signal, cache: "no-store" });
    if (!res.ok) throw new Error(String(res.status));
    const blob = await res.blob();
    if (IMG.key !== key || ctl.signal.aborted) return;   // the pane moved on
    IMG.blob = URL.createObjectURL(blob);
    img.dataset.key = key;
    img.src = IMG.blob;
  } catch {
    if (IMG.key === key && !ctl.signal.aborted) showImgState("error");
  }
}
$("#imgRetry").onclick = () => loadPageImage(IMG.key, IMG.src, true);

function renderReview() {
  const d = RV.doc;
  if (!d) return;
  const busy = isBusy(d);
  $("#tTitle").value = RV.draft.title || "";
  $("#tTitle").placeholder = d.name;
  $("#tTitle").readOnly = !RV.editing;
  $("#rvMeta").textContent = [d.name, SRC(d.source), d.engine && t("eng_" + d.engine), d.mode && t("mode_" + d.mode),
    d.confirmed ? t("confirmed") : ""].filter(Boolean).join("  ·  ");
  $("#rvBadge").classList.toggle("hidden", !(d.enhanced && d.enhanced.length));
  const warn = busy ? t("rereading") : (d.error || d.warning || "");
  $("#rvWarn").textContent = warn;
  $("#rvWarnBox").classList.toggle("hidden", !warn);
  $("#rvWarnBox").classList.toggle("err", !!d.error && !busy);
  const n = d.pages || 1;
  $("#rvPages").innerHTML = n > 1 ? Array.from({ length: n }, (_, i) => `<button class="${i === RV.page ? "active" : ""}" data-p="${i}">${i + 1}</button>`).join("") : "";
  // v= changes when the page image changes (rotation / re-read), so the browser reloads it
  const ver = `${d.img_ver || 0}-${d.rotate || 0}`;
  const key = `${d.id}|${RV.page}|${ver}`;
  if (IMG.key !== key) loadPageImage(key, keyed(`/api/doc/${d.id}/page/${RV.page}.jpg?v=${ver}`));
  applyZoom();
  const ta = $("#ocrText");
  ta.readOnly = !RV.editing || busy;
  // never overwrite what the user is typing; otherwise show the tidied text
  if (RV.textDraft === null) {
    const want = tidyOcr(d.text || "");
    if (ta.value !== want) ta.value = want;
  }
  $("#review").classList.toggle("editing", RV.editing);
  $("#rvUndo").disabled = !RV.undo.length;
  $("#rvEdit").disabled = busy;
  $("#rvRerun").disabled = busy;
  $("#rotLeft").disabled = $("#rotRight").disabled = busy || RV.editing;
  $("#rvConfirm").disabled = d.status !== "ready";
  $("#rvConfirmLabel").textContent = RV.editing ? t("saveConfirm") : t("confirmNext");
  $("#rvErp").disabled = !STATE.erp_ready;
  $("#rvErp").title = STATE.erp_ready ? "" : t("erpNotSet");
  renderGrids();
  renderCheck();
  renderNext();
  placeSlider($(".tabs"), $(".tab.active"));
}

// The bill that "Confirm & next" will open.
function nextDoc() {
  const list = toReview().filter((d) => !RV.doc || d.id !== RV.doc.id);
  if (!RV.doc) return list[0];
  const order = (STATE.docs || []).map((d) => d.id);
  const here = order.indexOf(RV.doc.id);
  return list.find((d) => order.indexOf(d.id) > here) || list[0];
}
function renderNext() {
  const nx = nextDoc();
  $("#rvNext").innerHTML = nx
    ? `${esc(t("nextLabel"))}<b>${esc(nx.title || nx.name)}</b>`
    : `${esc(t("nextLabel"))}<b>${esc(t("nextNone"))}</b>`;
}

const NUM = /^[+-]?(RM\s*)?[\d,]*\.?\d+$/i;
const toNum = (s) => parseFloat(String(s).replace(/RM|,|\s/gi, ""));
const TOTAL_KEY = /total|amount\s*due|jumlah|合计|总计|总额/i, SUB_KEY = /sub\s*-?\s*total|小计|tax|gst|sst|discount/i;
const AMT_COL = /^(total|amount|amt|jumlah|nett?\s*amount|金额|合计|小计)\b/i;
// Proof line: do the line totals add up to the bill's total?
function renderCheck() {
  const tb = RV.draft, box = $("#rvCheck");
  let total = null;
  for (const f of tb.fields) if (TOTAL_KEY.test(f.key) && !SUB_KEY.test(f.key) && NUM.test(String(f.value).trim())) total = toNum(f.value);
  let col = -1;
  tb.columns.forEach((c, j) => { if (AMT_COL.test(String(c).trim())) col = j; });
  const vals = col < 0 ? [] : tb.rows.map((r) => String(r[col] ?? "").trim()).filter((v) => v && NUM.test(v)).map(toNum);
  const id = RV.doc && RV.doc.id;
  if (total === null || !vals.length) { box.classList.add("hidden"); renderCheck.prev = { id, ok: null }; return; }
  const sum = vals.reduce((a, b) => a + b, 0);
  // Tax, service charge, discount and rounding sit between the line totals and the bill total.
  let adj = 0, subtotal = null;
  for (const f of tb.fields) {
    const v = String(f.value).trim();
    if (!NUM.test(v)) continue;
    if (/sub\s*-?\s*total|小计/i.test(f.key)) subtotal = toNum(v);
    else if (/tax|gst|sst|service|charge|税|服务费/i.test(f.key)) adj += toNum(v);
    else if (/discount|rebate|less|折扣/i.test(f.key)) adj -= Math.abs(toNum(v));
    else if (/round/i.test(f.key)) adj += toNum(v);
  }
  const near = (a, b) => Math.abs(a - b) < 0.015;
  const ok = near(sum, total) || near(sum + adj, total) || (subtotal !== null && near(sum, subtotal));
  box.classList.remove("hidden");
  box.classList.toggle("bad", !ok);
  // the totals just came to agree while editing this bill: one green pulse
  const prevId = renderCheck.prev && renderCheck.prev.id, prevOk = renderCheck.prev ? renderCheck.prev.ok : null;
  if (ok && prevId === id && prevOk === false) playOnce(box, "pulse", 560);
  renderCheck.prev = { id, ok };
  box.querySelector("use").setAttribute("href", ok ? "#i-check" : "#i-alert");
  const said = ok ? t("checkOk", { t: total.toFixed(2) }) : t("checkBad", { s: sum.toFixed(2), t: total.toFixed(2) });
  box.querySelector("span").textContent = said;
  // read out only when the result flips while editing, not on every bill opened
  if (prevOk !== null && prevId === id && prevOk !== ok) announce(said, "check");
}

function renderGrids() {
  const tb = RV.draft, ed = RV.editing;
  // Read-only (not disabled) outside edit mode, so text can still be selected and copied.
  const ro = ed ? "" : "readonly";
  $("#tTitle").readOnly = !ed;
  $("#fieldsGrid").innerHTML = tb.fields.map((f, i) => `<div class="fcell" style="--i:${i}">
      <input class="k" data-f="${i}" data-k="key" value="${esc(f.key)}" ${ro} aria-label="${esc(t("key"))}">
      <input class="v" data-f="${i}" data-k="value" value="${esc(f.value)}" ${ro} aria-label="${esc(f.key || t("value"))}">
      <button class="x edit-only" data-delf="${i}" title="${esc(t("del"))}">${ico("x")}</button></div>`).join("");
  $("#fieldsGrid").classList.toggle("hidden", !tb.fields.length && !ed);
  const numeric = tb.columns.map((_, j) => {
    const v = tb.rows.map((r) => String(r[j] ?? "").trim()).filter(Boolean);
    return v.length > 0 && v.filter((x) => NUM.test(x)).length / v.length > 0.7;
  });
  const width = (j) => {
    const vis = (s) => [...String(s || "")].reduce((n, ch) => n + (ch.charCodeAt(0) > 0x2e80 ? 2 : 1), 0);
    const m = Math.max(vis(tb.columns[j]), ...tb.rows.map((r) => vis(r[j])));
    return Math.min(42, Math.max(numeric[j] ? 5 : 6, m + 2));
  };
  $("#itemsGrid").innerHTML =
    `<tr><th class="rn">#</th>${tb.columns.map((c, j) => `<th style="min-width:${width(j)}ch"><div class="th"><input data-col="${j}" value="${esc(c)}" ${ro}><button class="x edit-only" data-delc="${j}" title="${esc(t("del"))}">${ico("x")}</button></div></th>`).join("")}<th class="edit-only"></th></tr>` +
    tb.rows.map((r, i) => `<tr style="--i:${Math.min(i + 1, 15)}"><td class="rn">${i + 1}</td>${r.map((v, j) => `<td class="${numeric[j] ? "num" : ""}"><input data-r="${i}" data-c="${j}" value="${esc(v)}" ${ro}></td>`).join("")}<td class="edit-only"><button class="x" data-delr="${i}" title="${esc(t("del"))}">${ico("x")}</button></td></tr>`).join("");
}

function snapshot() {
  RV.undo.push(clone(RV.draft));
  if (RV.undo.length > 200) RV.undo.shift();
  $("#rvUndo").disabled = false;
}

// One undo step per field: the first change after a field gets focus saves the table as it was.
let lastEdited = null;
$("#tabTable").addEventListener("focusin", (e) => {
  lastEdited = null;
  if (e.target.tagName === "INPUT") e.target._focusVal = e.target.value;
});
$("#tabTable").addEventListener("input", (e) => {
  if (!RV.editing) return;
  const el = e.target;
  if (el !== lastEdited) { snapshot(); lastEdited = el; }
  const tb = RV.draft;
  if (el.id === "tTitle") tb.title = el.value;
  else if (el.dataset.f !== undefined) tb.fields[+el.dataset.f][el.dataset.k] = el.value;
  else if (el.dataset.col !== undefined) tb.columns[+el.dataset.col] = el.value;
  else if (el.dataset.r !== undefined) tb.rows[+el.dataset.r][+el.dataset.c] = el.value;
  renderCheck();
});
$("#tabTable").addEventListener("click", (e) => {
  if (!RV.editing) return;
  const b = e.target.closest("button.x");
  if (!b) return;
  const tb = RV.draft;
  if (b.dataset.delf !== undefined) { snapshot(); tb.fields.splice(+b.dataset.delf, 1); }
  else if (b.dataset.delr !== undefined) { snapshot(); tb.rows.splice(+b.dataset.delr, 1); }
  else if (b.dataset.delc !== undefined) {
    if (tb.columns.length <= 1) return;
    snapshot(); const j = +b.dataset.delc; tb.columns.splice(j, 1); tb.rows.forEach((r) => r.splice(j, 1));
  } else return;
  renderGrids();
  renderCheck();
});
// Enter moves down a row in the item grid, like a spreadsheet.
$("#itemsGrid").addEventListener("keydown", (e) => {
  if (e.key !== "Enter" || e.ctrlKey || e.metaKey || e.target.dataset.r === undefined) return;
  e.preventDefault();
  const r = +e.target.dataset.r + (e.shiftKey ? -1 : 1), c = e.target.dataset.c;
  $(`#itemsGrid input[data-r="${r}"][data-c="${c}"]`)?.focus();
});

$("#addField").onclick = () => { snapshot(); RV.draft.fields.push({ key: "", value: "" }); renderGrids(); $(`#fieldsGrid input[data-f="${RV.draft.fields.length - 1}"]`)?.focus(); };
$("#addRow").onclick = () => { snapshot(); RV.draft.rows.push(RV.draft.columns.map(() => "")); renderGrids(); $(`#itemsGrid input[data-r="${RV.draft.rows.length - 1}"][data-c="0"]`)?.focus(); };
$("#addCol").onclick = () => { snapshot(); RV.draft.columns.push(t("newColumn")); RV.draft.rows.forEach((r) => r.push("")); renderGrids(); };

const hasUnsaved = () => RV.undo.length > 0 || RV.textDraft !== null;
$("#rvEdit").onclick = () => {
  RV.editing = true;
  renderReview();
  (activeTab() === "text" ? $("#ocrText") : $("#tTitle")).focus();
};
// OCR text: double-click to edit; typing keeps a draft until Save / Cancel.
$("#ocrText").addEventListener("dblclick", () => {
  if (RV.editing || !RV.doc || isBusy(RV.doc) || RV.doc.status !== "ready") return;
  const ta = $("#ocrText"), a = ta.selectionStart, b = ta.selectionEnd;
  RV.editing = true;
  renderReview();
  ta.focus();
  ta.setSelectionRange(a, b);
});
$("#ocrText").addEventListener("input", (e) => {
  RV.textDraft = e.target.value;
  $("#rvUndo").disabled = !RV.undo.length;
});
// Ctrl+C on the OCR text tab: with a selection the browser copies just that;
// with nothing selected, all of the text is copied. Done in the copy event, which
// writes the clipboard synchronously and needs no clipboard permission. The
// browser fires no copy event for an empty selection, so Ctrl+C first selects all
// of the text, lets the copy happen, then puts the caret back.
const onTextTab = () => RV.doc && activeTab() === "text" && !anyModalOpen() && !$("#review").classList.contains("hidden");
let copyAll = null;
document.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "c" || e.shiftKey || e.altKey || !onTextTab()) return;
  const ae = document.activeElement, ta = $("#ocrText");
  if (ae && ae !== ta && /^(INPUT|TEXTAREA|SELECT)$/.test(ae.tagName)) return;
  if (ae === ta ? ta.selectionEnd > ta.selectionStart : !window.getSelection().isCollapsed) return;
  copyAll = { caret: ae === ta ? ta.selectionStart : 0, top: ta.scrollTop, left: ta.scrollLeft };
  ta.focus({ preventScroll: true });
  ta.select();
  setTimeout(() => {
    if (!copyAll) return;
    ta.setSelectionRange(copyAll.caret, copyAll.caret);
    ta.scrollTop = copyAll.top; ta.scrollLeft = copyAll.left;
    copyAll = null;
  }, 0);
}, true);
document.addEventListener("copy", () => {
  if (!onTextTab()) return;
  const ae = document.activeElement;
  if (ae && ae !== $("#ocrText") && /^(INPUT|TEXTAREA|SELECT)$/.test(ae.tagName)) return;
  toast(t(copyAll ? "copiedText" : "copiedSel"));
});
// Save edited OCR text; offers to rebuild the table from it.
async function saveText() {
  if (RV.textDraft === null) return;
  const id = RV.doc.id;
  try {
    const r = await api(`/api/doc/${id}/text`, { method: "PUT", body: JSON.stringify({ text: RV.textDraft }) });
    RV.doc.text = r.text;
    RV.textDraft = null;
    toast(t("textSaved"), 8000, { label: t("textRebuild"), fn: async () => {
      await api(`/api/doc/${id}/redo`, { method: "POST", body: JSON.stringify({ kind: "ai" }) });
      toast(t("rereading"), 4000);
      await refresh();
    } });
    return true;
  } catch (err) {
    toast(t("textSaveFail", { e: err.message || err }), 6000);
    return false;
  }
}
// Double-click any value to start editing right there.
$("#tabTable").addEventListener("dblclick", (e) => {
  if (RV.editing || !RV.doc || isBusy(RV.doc) || RV.doc.status !== "ready") return;
  const el = e.target.closest("input");
  if (!el) return;
  const sel = el.id === "tTitle" ? "#tTitle"
    : el.dataset.f !== undefined ? `#fieldsGrid input[data-f="${el.dataset.f}"][data-k="${el.dataset.k}"]`
    : el.dataset.col !== undefined ? `#itemsGrid input[data-col="${el.dataset.col}"]`
    : el.dataset.r !== undefined ? `#itemsGrid input[data-r="${el.dataset.r}"][data-c="${el.dataset.c}"]` : null;
  RV.editing = true;
  renderReview();
  const target = sel && $(sel);
  if (target) { target.focus(); target.select(); }
});
$("#rvUndo").onclick = () => { if (RV.undo.length) { RV.draft = RV.undo.pop(); lastEdited = null; renderReview(); } };
$("#rvCancel").onclick = () => { RV.draft = clone(RV.doc.table || RV.draft); RV.undo = []; RV.textDraft = null; RV.editing = false; renderReview(); };
// Confirm (saving any edits), then open the next bill waiting for review.
$("#rvConfirm").onclick = async () => {
  if (!RV.doc || RV.doc.status !== "ready") return;
  const btn = $("#rvConfirm");
  btn.disabled = true;
  try {
    const textEdited = RV.textDraft !== null;
    if (textEdited && !(await saveText())) return;
    const r = await api(`/api/doc/${RV.doc.id}/table`, { method: "PUT", body: JSON.stringify({ table: RV.draft, confirmed: true }) });
    RV.doc.table = r.table; RV.doc.confirmed = true;
    RV.draft = clone(r.table); RV.undo = []; RV.editing = false;
    selected.add(RV.doc.id);
    const nx = nextDoc();
    if (nx) {
      if (!textEdited) toast(t("confirmedNextMsg"));
      await openReview(nx.id);
    } else {
      toast(t("allReviewed"), 5000);
      renderReview();
    }
  } finally {
    btn.disabled = false;
  }
  refresh();
};
function setRerun(open) {
  $("#rerunMenu").classList.toggle("hidden", !open);
  $("#rvRerun").setAttribute("aria-expanded", open);
}
$("#rvRerun").onclick = (e) => { e.stopPropagation(); setRerun($("#rerunMenu").classList.contains("hidden")); };
async function redo(kind) {
  setRerun(false);
  await api(`/api/doc/${RV.doc.id}/redo`, { method: "POST", body: JSON.stringify({ kind }) });
  toast(t("rereading"), 4000);
  await refresh();
}
$("#rvRedoAi").onclick = () => redo("ai");
$("#rvRedoOcr").onclick = () => redo("full");

const anyModalOpen = () => !$("#settings").classList.contains("hidden") || !$("#dmResult").classList.contains("hidden") || !$("#confirmModal").classList.contains("hidden");
document.addEventListener("keydown", async (e) => {
  // Ctrl+F opens the inbox search
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f" && !anyModalOpen() && !$(".desk").classList.contains("inbox-collapsed")) {
    e.preventDefault();
    setSearchOpen(true);
    $("#inboxSearch").select();
    return;
  }
  if (e.key === "Escape") {
    if (!$("#confirmModal").classList.contains("hidden")) { confirmDialog._cancel?.(); return; }
    if (!$("#rerunMenu").classList.contains("hidden")) return setRerun(false);
    if (!$("#phonePop").classList.contains("hidden")) return setPhonePop(false);
    if (!$("#dmResult").classList.contains("hidden")) return $("#dmResult").classList.add("hidden");
    if (!$("#settings").classList.contains("hidden")) return $("#settings").classList.add("hidden");
    if (RV.editing) {
      if (hasUnsaved()) {
        const ok = await confirmDialog({ title: t("confirmUnsavedTitle"), message: t("unsaved"), confirmText: t("discardBtn"), danger: true });
        if (!ok) return;
      }
      $("#rvCancel").click();
      return;
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key === "Enter" && RV.doc && !anyModalOpen() && !$("#review").classList.contains("hidden")) {
    e.preventDefault();
    $("#rvConfirm").click();
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z" && !e.shiftKey && RV.editing && RV.undo.length) {
    const ae = document.activeElement;
    if (ae?.tagName === "TEXTAREA") return;   // the text box keeps its own undo
    if (ae?.tagName !== "INPUT" || ae.value === ae._focusVal) {
      e.preventDefault();
      $("#rvUndo").click();
    }
  }
});
$("#rvPages").addEventListener("click", (e) => { const p = e.target.dataset.p; if (p !== undefined) { RV.page = +p; renderReview(); } });
async function rotateDoc(deg) {
  const d = RV.doc;
  if (!d || RV.editing) return;
  if (d.confirmed || JSON.stringify(RV.draft) !== JSON.stringify(d.table || RV.draft)) {
    const ok = await confirmDialog({ title: t("confirmRotateTitle"), message: t("rotateConfirm"), confirmText: t("confirmBtn") });
    if (!ok) return;
  }
  try {
    await api(`/api/doc/${d.id}/rotate`, { method: "POST", body: JSON.stringify({ deg }) });
  } catch (e) {
    return toast(String(e.message || e), 5000);
  }
  RV.viewRot = 0;
  toast(t("rotating"), 4000);
  await openReview(d.id, true);   // shows the turned image now; the table follows when re-read
  refresh();
}
$("#rotLeft").onclick = () => rotateDoc(-90);
$("#rotRight").onclick = () => rotateDoc(90);
$("#rotPreview").onclick = () => {
  RV.viewRot = (RV.viewRot + 90) % 360;
  applyZoom();
};

// Divider between photo and result: drag (or arrow keys) to change the split, double-click to reset.
(() => {
  const split = $("#splitter"), left = $("#review .pane.original"), body = $("#review");
  const KEY = "d2x.split";
  const apply = (pct) => { left.style.width = Math.min(80, Math.max(20, pct)) + "%"; };
  const save = () => { try { localStorage.setItem(KEY, parseFloat(left.style.width)); } catch {} };
  try { const v = parseFloat(localStorage.getItem(KEY)); if (v) apply(v); } catch {}
  split.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    split.setPointerCapture(e.pointerId);
    split.classList.add("dragging");
    body.classList.add("resizing");
    const r = body.getBoundingClientRect();
    const move = (ev) => apply(((ev.clientX - r.left) / r.width) * 100);
    const up = () => {
      split.removeEventListener("pointermove", move);
      split.classList.remove("dragging");
      body.classList.remove("resizing");
      save();
    };
    split.addEventListener("pointermove", move);
    split.addEventListener("pointerup", up, { once: true });
    split.addEventListener("pointercancel", up, { once: true });
  });
  split.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    const cur = parseFloat(left.style.width) || 44;
    apply(cur + (e.key === "ArrowLeft" ? -2 : 2));
    save();
  });
  split.addEventListener("dblclick", () => { left.style.width = ""; try { localStorage.removeItem(KEY); } catch {} });
})();

function applyZoom() {
  const wrap = $("#imgWrap"), img = $("#rvImg");
  const side = RV.viewRot === 90 || RV.viewRot === 270;
  if (side && img.naturalWidth && img.naturalHeight) {
    // A quarter turn swaps width and height. Size the image so its turned width
    // matches the zoom, pin the turn to the top-left corner (nothing is pushed
    // above or left of the scroll area), and reserve the turned height below.
    const avail = wrap.clientWidth - 40;                     // .img-wrap side padding
    const h = RV.zoom * avail, w = h * img.naturalWidth / img.naturalHeight;
    img.style.width = w + "px";
    img.style.transformOrigin = "top left";
    img.style.transform = RV.viewRot === 90 ? "rotate(90deg) translateY(-100%)" : "rotate(270deg) translateX(-100%)";
    img.style.margin = `0 0 ${w - h}px ${Math.max(0, (avail - h) / 2)}px`;
  } else {
    img.style.width = RV.zoom * 100 + "%";
    img.style.transformOrigin = img.style.margin = "";
    img.style.transform = RV.viewRot === 180 ? "rotate(180deg)" : "";
  }
  $("#zoomLevel").textContent = Math.round(RV.zoom * 100) + "%";
  wrap.classList.toggle("can-pan", wrap.scrollWidth > wrap.clientWidth || wrap.scrollHeight > wrap.clientHeight);
}
// Zoom so the point under (ax, ay) - pixels inside the photo pane, default its
// centre - stays where it is.
function setZoom(z, ax, ay) {
  const wrap = $("#imgWrap"), prev = RV.zoom;
  const next = Math.min(4, Math.max(0.3, z));
  if (Math.abs(next - prev) < 1e-4) return;
  const cx = ax ?? wrap.clientWidth / 2, cy = ay ?? wrap.clientHeight / 2;
  const left = (wrap.scrollLeft + cx) * (next / prev) - cx, top = (wrap.scrollTop + cy) * (next / prev) - cy;
  RV.zoom = next;
  applyZoom();
  wrap.scrollLeft = left;
  wrap.scrollTop = top;
}
$("#zoomIn").onclick = () => setZoom(RV.zoom * 1.25);
$("#zoomOut").onclick = () => setZoom(RV.zoom / 1.25);
$("#zoomLevel").onclick = () => setZoom(1);
$("#zoomFit").onclick = () => {
  RV.zoom = 1;
  applyZoom();
  $("#imgWrap").scrollTo(0, 0);
};
(() => {
  const wrap = $("#imgWrap"), img = $("#rvImg");
  const at = (e) => { const r = wrap.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
  // Ctrl + wheel zooms at the pointer; the plain wheel still scrolls a long receipt.
  wrap.addEventListener("wheel", (e) => {
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    setZoom(RV.zoom * (e.deltaY < 0 ? 1.15 : 1 / 1.15), ...at(e));
  }, { passive: false });
  // Double-click: 100% <-> 180% at the pointer.
  img.addEventListener("dblclick", (e) => setZoom(Math.abs(RV.zoom - 1) < 0.05 ? 1.8 : 1, ...at(e)));
  // Drag with the left button to move a zoomed photo (not on the scrollbars).
  let pan = null;
  wrap.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || !wrap.classList.contains("can-pan")) return;
    const [x, y] = at(e);
    if (x >= wrap.clientWidth || y >= wrap.clientHeight) return;   // on a scrollbar
    pan = { id: e.pointerId, x: e.clientX, y: e.clientY, sl: wrap.scrollLeft, st: wrap.scrollTop, moved: false };
    wrap.setPointerCapture(e.pointerId);
  });
  wrap.addEventListener("pointermove", (e) => {
    if (!pan || e.pointerId !== pan.id) return;
    const dx = e.clientX - pan.x, dy = e.clientY - pan.y;
    if (!pan.moved && Math.abs(dx) + Math.abs(dy) < 3) return;   // a click, not a drag
    pan.moved = true;
    wrap.classList.add("panning");
    wrap.scrollLeft = pan.sl - dx;
    wrap.scrollTop = pan.st - dy;
  });
  const end = (e) => {
    if (!pan || e.pointerId !== pan.id) return;
    pan = null;
    wrap.classList.remove("panning");
  };
  wrap.addEventListener("pointerup", end);
  wrap.addEventListener("pointercancel", end);
  new ResizeObserver(() => applyZoom()).observe(wrap);
  img.addEventListener("load", () => {
    if (img.dataset.key !== IMG.key) return;
    img.classList.remove("pending");
    showImgState("");
    applyZoom();
  });
  img.addEventListener("error", () => { if (img.dataset.key && img.dataset.key === IMG.key) showImgState("error"); });
})();

// ---- copy / save: OCR text tab -> plain text; table tab -> spreadsheet text ----
const activeTab = () => document.querySelector(".tab.active")?.dataset.tab || "table";
function cellText(v) {
  let s = String(v ?? "");
  // CSV/clipboard formula injection: text from a scan like "=HYPERLINK(...)" must
  // not run when pasted or opened in Excel. Plain numbers like -12.50 are kept.
  if (/^[=+\-@\t\r]/.test(s) && !/^[+-]?[\d,]*\.?\d+%?$/.test(s)) s = "'" + s;
  return /[\t\n"]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}
function tableAsDelimited(sep) {
  const tb = RV.draft, lines = [];
  if (tb.title) lines.push(cellText(tb.title));
  for (const f of tb.fields) lines.push([f.key, f.value].map(cellText).join(sep));
  if (lines.length) lines.push("");
  lines.push(tb.columns.map(cellText).join(sep));
  for (const r of tb.rows) lines.push(r.map(cellText).join(sep));
  return lines.join("\r\n");
}
function baseName() {
  const n = (RV.draft.title || RV.doc.name || "document").replace(/\.[a-z0-9]+$/i, "");
  return n.replace(/[\\/:*?"<>|]+/g, "_").slice(0, 80).trim() || "document";
}
async function copyText(text) {
  if (native()?.copy_text) return native().copy_text(text);
  await navigator.clipboard.writeText(text);
  return true;
}
// Text the user selected in the current tab (OCR text, or inside one table cell).
function selectedText() {
  const el = document.activeElement;
  if (el && /^(INPUT|TEXTAREA)$/.test(el.tagName) && el.closest(".tab-body") && el.selectionEnd > el.selectionStart) {
    return el.value.slice(el.selectionStart, el.selectionEnd);
  }
  const sel = window.getSelection();
  const tab = activeTab() === "text" ? $("#tabText") : $("#tabTable");
  if (sel && !sel.isCollapsed && tab.contains(sel.anchorNode) && tab.contains(sel.focusNode)) return sel.toString();
  return "";
}
// Keep focus (and the selection inside a cell) when the Copy button is pressed.
$("#rvCopy").addEventListener("mousedown", (e) => e.preventDefault());
$("#rvCopy").onclick = async () => {
  const isText = activeTab() === "text";
  const part = selectedText();
  try {
    const ok = await copyText(part || (isText ? shownText() : tableAsDelimited("\t")));
    if (ok === false) throw new Error("clipboard busy");
    toast(t(part ? "copiedSel" : isText ? "copiedText" : "copiedTable"));
  } catch (e) {
    toast(t("copyFail", { e: e.message || e }), 5000);
  }
};
$("#rvSave").onclick = async () => {
  const isText = activeTab() === "text";
  const content = isText ? shownText() : tableAsDelimited(",");
  const name = baseName() + (isText ? ".txt" : ".csv");
  if (native()?.save_text) {
    const path = await native().save_text(content, name);
    if (path) toast(t("savedTo", { p: path }), 8000, { label: t("openFile"), fn: () => native().open_path(path) });
  } else {
    // UTF-8 BOM so Excel shows Chinese in the CSV correctly.
    const blob = new Blob(["﻿" + content], { type: isText ? "text/plain" : "text/csv" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob); a.download = name; a.click();
  }
};

$$(".tab").forEach((b) => b.onclick = () => {
  $$(".tab").forEach((x) => { x.classList.toggle("active", x === b); x.setAttribute("aria-selected", x === b); });
  placeSlider($(".tabs"), b);
  $("#tabTable").classList.toggle("hidden", b.dataset.tab !== "table");
  $("#tabText").classList.toggle("hidden", b.dataset.tab !== "text");
});

// ---------------- settings ----------------
function showSection(sec) {
  $$(".set-item").forEach((b) => b.classList.toggle("active", b.dataset.sec === sec));
  $$(".set-sec").forEach((s) => s.classList.toggle("hidden", s.dataset.sec !== sec));
}
$$(".set-item").forEach((b) => b.onclick = () => showSection(b.dataset.sec));
function sectionStates(s) {
  const put = (id, text, cls) => { const el = $(id); el.textContent = text; el.className = cls || ""; };
  put("#secAiState", STATE.llm_ready ? t("setOn", { m: STATE.llm_model || "LLM" }) : t("setNoKey"), STATE.llm_ready ? "ok" : "warn");
  put("#secVisionState", STATE.vision_ready ? t("setOn", { m: s.VISION_MODEL || "" }) : t("setVisionOff"), STATE.vision_ready ? "ok" : "");
  put("#secPhotoState", s.PHOTO_ENHANCE === "off" ? t("optEnhanceOffShort") : t("optEnhanceAutoShort"));
  put("#secErpState", STATE.erp_ready ? t("setErpOn") : t("setErpOff"), STATE.erp_ready ? "ok" : "warn");
  put("#secDmState", s.DYNAMOD_WORKBOOK ? t("setDmOn") : t("setDmOff"), s.DYNAMOD_WORKBOOK ? "ok" : "");
  put("#secVerState", STATE.version || "");
}
async function openSettings(sec = "ai") {
  const s = await api("/api/settings");
  const dlg = $("#settings");
  dlg.querySelectorAll("[name]").forEach((el) => {
    if (el.type === "password") {
      el.value = "";
      el.placeholder = s[el.name + "_SET"] ? t("keyKeep") : t("keyNotSet");
    } else el.value = s[el.name] ?? "";
  });
  $("#envPath").textContent = s.ENV_PATH;
  const kn = $("#keyNote");
  kn.dataset.i18n = s.KEY_STORAGE === "env" ? "keyNoteEnv" : "keyNote";
  kn.textContent = t(kn.dataset.i18n);
  $("#verCurrent").textContent = STATE.version || "?";
  $("#checkResult").textContent = "";
  $("#erpTestResult").textContent = "";
  sectionStates(s);
  showStockInfo();
  showSection(sec);
  dlg.classList.remove("hidden");
}
$("#btnSettings").onclick = () => openSettings("ai");
$("#setCancel").onclick = () => $("#settings").classList.add("hidden");
$("#settings").addEventListener("click", (e) => { if (e.target.id === "settings") $("#settings").classList.add("hidden"); });
$("#dmResult").addEventListener("click", (e) => { if (e.target.id === "dmResult") $("#dmResult").classList.add("hidden"); });
$("#setSave").onclick = async () => {
  const body = {};
  $("#settings").querySelectorAll("[name]").forEach((el) => (body[el.name] = el.value));
  try {
    await api("/api/settings", { method: "POST", body: JSON.stringify(body) });
  } catch (e) {
    if (e.data?.error === "key_required" || e.data?.error === "bad_model") {
      toast(t(e.data.error === "bad_model" ? "badModel" : "keyRequired"), 9000);
      const field = $(`#settings [name="${e.data.field}"]`);
      if (field) { showSection(field.closest(".set-sec").dataset.sec); field.focus(); }
      return;
    }
    throw e;
  }
  $("#settings").classList.add("hidden");
  toast(t("saved"));
  refresh();
};

$("#btnLang").onclick = async () => {
  LANG = LANG === "zh" ? "en" : "zh";
  localStorage.setItem("lang", LANG);
  applyLang();
  api("/api/settings", { method: "POST", body: JSON.stringify({ UI_LANG: LANG }) }).catch(() => {});
};

if (LANG) applyLang();
refresh().then(() => checkUpdate(false));
setInterval(refresh, 1500);

// ---------------- self-update (GitHub Releases) ----------------
const UPD = { latest: "", busy: false, closed: false };
function showUpdateBar(msg, withButton) {
  $("#updateMsg").textContent = msg;
  $("#btnUpdate").classList.toggle("hidden", !withButton);
  $("#updateClose").classList.toggle("hidden", UPD.busy);
  $("#updateBar").classList.remove("hidden");
}
async function checkUpdate(manual) {
  const out = $("#checkResult");
  if (manual) { out.className = "hint"; out.textContent = t("checking"); }
  let r;
  try { r = await api("/api/update/check"); } catch (e) { r = { ok: false, error: e.message }; }
  if (!r.ok) {
    if (manual) { out.textContent = t("updateCheckFail", { e: r.error }); out.className = "hint err-text"; }
    return;  // at startup a failed check (offline) stays silent
  }
  if (r.dev) { if (manual) out.textContent = t("updateDev"); return; }
  if (!r.update) { if (manual) { out.textContent = t("upToDate"); out.className = "hint ok-text"; } return; }
  UPD.latest = r.latest;
  if (manual) out.textContent = t("updateAvail", { v: r.latest });
  if (manual || !UPD.closed) showUpdateBar(t("updateAvail", { v: r.latest }), true);
}
$("#btnCheckUpdate").onclick = () => checkUpdate(true);
$("#updateClose").onclick = () => { UPD.closed = true; $("#updateBar").classList.add("hidden"); };
$("#btnUpdate").onclick = async () => {
  if (UPD.busy) return;
  try {
    await api("/api/update/install", { method: "POST", body: "{}" });
  } catch (e) {
    showUpdateBar(t("updateFail", { e: e.data?.error || e.message }), true);
    return;
  }
  UPD.busy = true;
  $("#settings").classList.add("hidden");
  showUpdateBar(t("updateDownloading", { v: UPD.latest, p: 0 }), false);
  const poll = setInterval(async () => {
    let s;
    try { s = await api("/api/update/status"); } catch { return; }  // app is closing
    if (s.state === "downloading") {
      const p = s.total ? Math.floor((s.done / s.total) * 100) : 0;
      showUpdateBar(t("updateDownloading", { v: UPD.latest, p }), false);
    } else if (s.state === "installing") {
      showUpdateBar(t("updateInstalling"), false);
    } else if (s.state === "error") {
      clearInterval(poll);
      UPD.busy = false;
      showUpdateBar(t("updateFail", { e: s.error }), true);
    }
  }, 500);
};


// ---------------- AI ERP: send original files to the ERP scan queue ----------------
async function sendToErp(ids) {
  if (!STATE.erp_ready) { toast(t("erpNotSet"), 5000); return; }
  let sent = 0, already = 0, failed = 0, lastErr = "";
  for (const id of ids) {
    const d = STATE.docs.find((x) => x.id === id);
    if (d) { d.erp_state = "sending"; renderDocs(); }
    try {
      const r = await api(`/api/doc/${id}/erp`, { method: "POST", body: "{}" });
      if (r.state === "sent") sent++; else if (r.state === "already") already++; else { failed++; lastErr = r.error; }
      if (r.code === "unauthorized" || r.code === "unreachable" || r.code === "not_configured") {
        failed += ids.length - (sent + already + failed); break;  // same error for every file
      }
    } catch (e) { failed++; lastErr = e.message; }
  }
  await refresh();
  const msg = [sent && t("erpSentN", { n: sent }), already && t("erpAlreadyN", { n: already }),
               failed && t("erpFailedN", { n: failed, e: lastErr })].filter(Boolean).join(" · ");
  toast(msg, failed ? 9000 : 4000);
}
$("#btnErpAll").onclick = () => {
  const ids = selectedReady();
  if (!ids.length) return toast(t("noneSelected"));
  sendToErp(ids);
};
$("#rvErp").onclick = () => RV.doc && sendToErp([RV.doc.id]);
$("#erpTest").onclick = async () => {
  const out = $("#erpTestResult");
  const url = $('#settings [name="ERP_URL"]').value.trim(), tok = $('#settings [name="ERP_TOKEN"]').value;
  out.className = "hint";
  out.textContent = t("erpTesting");
  try {  // save first so the test uses what is typed
    await api("/api/settings", { method: "POST", body: JSON.stringify({ ERP_URL: url, ERP_TOKEN: tok }) });
  } catch (e) {
    out.textContent = e.data?.error === "key_required" ? t("keyRequired") : e.message;
    return;
  }
  const r = await api("/api/erp/ping", { method: "POST", body: "{}" });
  out.textContent = r.ok ? t("erpOk", { u: r.user || "?", q: r.queue ?? 0 }) : "✕ " + r.error;
  out.className = "hint " + (r.ok ? "ok-text" : "err-text");
  refresh();
};
