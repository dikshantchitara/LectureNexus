"use strict";
// What stands around the notes: work in progress, notifications, reading tools, revising and
// jumping to things. It uses the helpers of app.js, and starts the page at its end.

const remember = (key, value) => localStorage.setItem(key, JSON.stringify(value));
const recall = (key, otherwise) => {
  try {
    return JSON.parse(localStorage.getItem(key)) ?? otherwise;
  } catch {
    return otherwise;
  }
};

// ---------- What is being written ----------

/** By path and name of the document. The notes themselves are called "notes". */
const jobs = new Map();
const jobKey = (path, name) => `${path} ${name}`;
/** Seconds that one step took the last time, by the name of the document. */
const pace = recall("pace", {});

/** A model only says when a step is done, so within a step the time it usually takes is shown. */
function startJob(path, name, { queued = false, done = 0, steps = 1, seconds = 0, percent } = {}) {
  const key = jobKey(path, name);
  const before = jobs.get(key);
  // What runs already does not go back into the queue.
  if (queued && before && !before.queued) return;
  const now = performance.now();
  if (before && !before.queued && done > before.done) pace[name] = (now - before.since) / 1000 / (done - before.done);
  const goesOn = before && !before.queued && before.done === done;
  jobs.set(key, { path, name, queued, done, steps, percent, since: goesOn ? before.since : now - seconds * 1000 });
  showJobs();
}

function endJob(path, name) {
  const key = jobKey(path, name);
  const job = jobs.get(key);
  if (!job) return;
  const took = (performance.now() - job.since) / 1000;
  if (!job.queued && job.done < job.steps && took > 2) pace[name] = took / (job.steps - job.done);
  remember("pace", pace);
  jobs.delete(key);
  showJobs();
}
function endAll(name) {
  for (const job of jobs.values()) if (job.name === name) jobs.delete(jobKey(job.path, name));
  showJobs();
}

function percentOf(job) {
  if (job.queued) return 0;
  if (job.percent !== undefined) return job.percent;
  const took = (performance.now() - job.since) / 1000;
  const inStep = 0.95 * (1 - Math.exp(-1.7 * took / (pace[job.name] ?? 20)));
  return Math.min(99, Math.round((Math.min(job.done, job.steps - 1) + inStep) / job.steps * 100));
}

function jobText(job) {
  if (job.queued) return "Waiting for its turn, something else is being written";
  if (job.name === "listening") return isDocument(job.path) ? "Reading the document" : "Listening to the file";
  if (job.name === "update") return job.percent < 100 ? "Fetching the new version" : "Starting it";
  if (job.name !== "notes") return `Writing: ${DOCUMENTS[job.name]?.[0] ?? "a document"}`;
  return job.steps > 1 ? `Writing the notes, step ${Math.min(job.done + 1, job.steps)} of ${job.steps}` : "Writing the notes";
}

/** A bar that shows how far a piece of work is. It fills itself in while it is on the page. */
function meter(key) {
  const bar = make("div", { className: "bar-of-work" }, make("i"));
  return make("div", { className: "meter", role: "status", data: { job: key } }, make("span", {}), make("b", {}), bar);
}

function showJobs() {
  for (const m of $$(".meter")) {
    const job = jobs.get(m.dataset.job);
    if (!job) continue;
    const percent = percentOf(job);
    m.classList.toggle("queued", job.queued);
    const text = jobText(job);
    if (m.children[0].textContent !== text) m.children[0].textContent = text;
    m.children[1].textContent = job.queued ? "" : `${percent}%`;
    $("i", m).style.transform = `scaleX(${percent / 100})`;
  }

  const own = openPath && jobs.get(jobKey(openPath, "notes"));
  const strip = $("#reader .writing");
  if (strip) strip.hidden = !own;
  for (const b of $$("#reader .study")) {
    b.disabled = Boolean(own);
    b.toggleAttribute("aria-busy", Boolean(own));
    if (own) b.setAttribute("aria-busy", "true");
    b.firstChild.textContent = !own ? b.dataset.label : own.queued ? "Waiting" : `Writing ${percentOf(own)}%`;
  }

  const busy = new Set([...jobs.values()].map((j) => j.path));
  for (const link of $$("#library .note")) link.classList.toggle("at-work", busy.has(link.dataset.path));

  const saved = decodeURIComponent($("#saved-open").hash.slice("#notes/".length));
  const job = jobs.get(jobKey(saved, "notes"));
  $("#saved-study").textContent = job ? `. The AI is writing, ${percentOf(job)}%` : "";

  $("#bell").classList.toggle("at-work", jobs.size > 0);
  const panel = $("#working");
  const wanted = [...jobs.keys()];
  if (panel.dataset.keys !== JSON.stringify(wanted)) {
    panel.dataset.keys = JSON.stringify(wanted);
    panel.replaceChildren(...[...jobs.values()].map((j) => make("div", { className: "at-work-now" },
      make("strong", {}, j.path.split("/").at(-1).replace(/\.(md|mp4)$/, "")), meter(jobKey(j.path, j.name)))));
    if (wanted.length) showJobs();
  }
}
setInterval(() => jobs.size && !document.hidden && showJobs(), 400);

// ---------- Notifications ----------

let notices = [];
const ago = (time) => {
  const minutes = Math.round((Date.now() / 1000 - time) / 60);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes} min ago`;
  const date = new Date(time * 1000);
  const clockTime = date.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return date.toDateString() === new Date().toDateString() ? clockTime : `${date.toLocaleDateString(undefined, { day: "numeric", month: "short" })}, ${clockTime}`;
};

function showNotices(list) {
  const fresh = list.filter((n) => !n.seen).length;
  if (fresh > notices.filter((n) => !n.seen).length && !calm.matches) {
    move($("#bell svg"), [{ transform: "rotate(0)" }, { transform: "rotate(14deg)" }, { transform: "rotate(-11deg)" }, { transform: "rotate(6deg)" }, { transform: "rotate(0)" }], 520, { fill: "none" });
  }
  notices = list;
  const open = $("#notices").matches(":popover-open");
  $("#unseen").hidden = !fresh || open;
  $("#unseen").textContent = fresh > 9 ? "9+" : fresh;
  $("#bell").setAttribute("aria-label", fresh ? `Notifications, ${fresh} new` : "Notifications");
  if (open) drawNotices();
  if (open && fresh) ask("noticesSeen").catch(fail);
}

function drawNotices() {
  $("#clear-notices").hidden = !notices.length;
  $("#notice-list").replaceChildren(...notices.map((n) => {
    const body = [glyph(n.kind), make("span", {}, make("strong", {}, n.title), n.text), make("time", {}, ago(n.time))];
    const item = n.note ? make("a", { href: noteLink(n.note), onclick: () => $("#notices").hidePopover() }, ...body) : make("div", {}, ...body);
    return make("li", { data: { kind: n.kind }, className: n.seen ? "" : "new" }, item);
  }));
  if (!notices.length) $("#notice-list").append(make("li", { className: "quiet nothing" }, "Nothing yet. What the app does is listed here, also while its window is closed."));
}
$("#notices").addEventListener("toggle", (e) => {
  if (e.newState !== "open") return;
  drawNotices();
  $("#unseen").hidden = true;
  $("#bell").setAttribute("aria-label", "Notifications");
  notices = notices.map((n) => ({ ...n, seen: true }));
  ask("noticesSeen").catch(fail);
});
$("#clear-notices").onclick = () => ask("clearNotices").catch(fail);

// ---------- Reading: how the page looks ----------

const LOOKS = {
  paper: ["Page", { board: "Board", night: "Night", paper: "Paper" }],
  size: ["Text", { 0.9375: "Small", 1.0625: "Normal", 1.1875: "Large", 1.375: "Largest" }],
  width: ["Lines", { 38: "Short", 46: "Normal", 60: "Long" }],
  space: ["Spacing", { 1.45: "Tight", 1.6: "Normal", 1.85: "Airy" }],
  font: ["Letters", { body: "Plain", book: "Book" }],
};
const look = { paper: "board", size: "1.0625", width: "46", space: "1.6", font: "body", ...recall("look", {}) };

function applyLook() {
  const reader = $("#reader");
  reader.dataset.paper = look.paper;
  reader.dataset.font = look.font;
  reader.style.setProperty("--reading", `${look.size}rem`);
  reader.style.setProperty("--measure", `${look.width}em`);
  reader.style.setProperty("--leading", look.space);
  redrawMarks(reader);
}

function lookMenu() {
  const list = make("div", { className: "menu looks" }, ...Object.entries(LOOKS).map(([key, [name, choices]]) =>
    make("fieldset", { className: "choice" }, make("legend", {}, name), ...Object.entries(choices).map(([value, label]) => {
      const input = make("input", { type: "radio", name: `look-${key}`, value, checked: String(look[key]) === value });
      input.onchange = () => {
        look[key] = value;
        remember("look", look);
        applyLook();
      };
      return make("label", {}, input, make("span", {}, label));
    }))));
  return popup(iconButton("look", "How the page looks", () => {}), list);
}

/** The buttons at the right of the pages. */
const readingTools = () => [
  iconButton("find", "Find on this page (Ctrl+F)", openFind),
  iconButton("aloud", "Read aloud", () => ($("#aloud").hidden ? readAloud() : stopAloud())),
  lookMenu(),
  iconButton("focus", "Only the text (F11)", () => setFocus(!document.body.hasAttribute("data-focus"))),
];

function setFocus(on) {
  if (on === document.body.hasAttribute("data-focus")) return;
  document.body.toggleAttribute("data-focus", on);
  ask("fullscreen", { on }).catch(fail);
  if (on) say("Press Esc to come back");
  redrawMarks($("#reader"));
}

function starButton(path) {
  const isOn = () => Boolean(library.find((n) => n.path === path)?.starred);
  const b = iconButton("star", "", async () => {
    const on = !isOn();
    await ask("keep", { path, name: "star", value: on || null });
    const entry = library.find((n) => n.path === path);
    if (entry) entry.starred = on;
    show();
    if ($("#reader .home") && homeOnly === "starred") drawHome();
  }, { className: "icon-button star" });
  const show = () => {
    b.setAttribute("aria-pressed", isOn());
    b.title = isOn() ? "Take the star away" : "Star this recording";
    b.setAttribute("aria-label", b.title);
  };
  show();
  return b;
}

// ---------- Reading: where the reader was ----------

/** By path: how far down the notes, from 0 to 1, and when. */
const places = recall("places", {});
let placing;

const textPage = () => $(`#page-${page}`);
function followReading() {
  const at = textPage();
  const line = $("#reader .read-so-far");
  if (!at || !line) return;
  const room = at.scrollHeight - at.clientHeight;
  const share = room > 8 ? Math.min(1, at.scrollTop / room) : 0;
  line.style.transform = `scaleX(${share})`;
  if (page !== "notes" || !openPath || room <= 8) return;
  clearTimeout(placing);
  const path = openPath;
  placing = setTimeout(() => {
    places[path] = { at: Number(share.toFixed(3)), when: Date.now() };
    const newest = Object.entries(places).sort((a, b) => b[1].when - a[1].when);
    for (const [old] of newest.slice(200)) delete places[old];
    remember("places", places);
  }, 300);
}
$("#reader").addEventListener("scroll", (e) => {
  if (e.target === textPage()) followReading();
  hidePicker();
}, { capture: true, passive: true });

/** Called whenever a page of a recording comes up. */
function pageShown() {
  closeFind();
  hidePicker();
  stopAloud();
  followReading();
}

function goOnReading() {
  const at = places[openPath]?.at ?? 0;
  const notes = $("#page-notes");
  if (page !== "notes" || !notes || at < 0.03 || at > 0.97) return;
  notes.scrollTop = at * (notes.scrollHeight - notes.clientHeight);
  say("You left off here");
}

/** The last ones that were not read to their end. */
function drawGoOn(box) {
  const open = Object.entries(places).filter(([, p]) => p.at >= 0.03 && p.at <= 0.97)
    .sort((a, b) => b[1].when - a[1].when).map(([path, p]) => [library.find((n) => n.path === path), p.at]).filter(([n]) => n).slice(0, 3);
  box.hidden = !open.length;
  box.replaceChildren(make("h2", {}, "Go on reading"), make("div", { className: "tiles" }, ...open.map(([n, at]) =>
    make("a", { className: "tile", href: noteLink(n.path) }, make("strong", {}, n.title), make("small", {}, n.folder || "No folder"),
      make("span", { className: "bar-of-work" }, make("i", { vars: { transform: `scaleX(${at})` } })), make("small", {}, `${Math.round(at * 100)}% read`)))));
}

// ---------- Reading: finding and marking text ----------

/** The text of a part of the page in one piece, and where each bit of it stands. */
function textOf(root) {
  const nodes = [];
  let text = "";
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, (n) =>
    n.parentElement.closest(".edit-tools, .mark, input, .turn, .switch") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT);
  let block;
  while (walker.nextNode()) {
    const own = walker.currentNode.parentElement.closest("li, p, h2, h3, blockquote, summary, td, th");
    // Words of two paragraphs do not belong together.
    if (block && own !== block) text += "\n";
    block = own;
    nodes.push({ node: walker.currentNode, start: text.length });
    text += walker.currentNode.data;
  }
  return { text, nodes };
}
function rangeIn({ nodes }, from, to) {
  const spot = (at, end) => {
    const i = nodes.findLastIndex((n) => (end ? n.start < at : n.start <= at));
    return [nodes[i].node, at - nodes[i].start];
  };
  const range = document.createRange();
  range.setStart(...spot(from, false));
  range.setEnd(...spot(to, true));
  return range;
}
function bring(range) {
  const node = range.startContainer.parentElement;
  const closed = node.closest("details:not([open])");
  if (closed) closed.open = true;
  node.scrollIntoView({ block: "center", behavior: calm.matches ? "instant" : "smooth" });
}

let found = [];
let foundAt = 0;
function openFind() {
  if (!note || !textPage()) return;
  let bar = $("#reader .find");
  if (!bar) {
    const input = make("input", { type: "search", placeholder: "Find on this page", "aria-label": "Find on this page", autocomplete: "off", spellcheck: false });
    const count = make("span", { className: "quiet", role: "status" });
    const go = (step) => {
      if (!found.length) return;
      foundAt = (foundAt + step + found.length) % found.length;
      count.textContent = `${foundAt + 1} of ${found.length}`;
      CSS.highlights.set("found-now", new Highlight(found[foundAt]));
      bring(found[foundAt]);
    };
    input.oninput = () => {
      const words = input.value.toLowerCase();
      const all = textOf(textPage());
      const text = all.text.toLowerCase();
      found = [];
      // Below two letters nearly everything matches.
      for (let at = words.length > 1 ? text.indexOf(words) : -1; at >= 0 && found.length < 999; at = text.indexOf(words, at + words.length)) found.push(rangeIn(all, at, at + words.length));
      CSS.highlights.set("found", new Highlight(...found));
      CSS.highlights.delete("found-now");
      count.textContent = words.length > 1 && !found.length ? "Not on this page" : "";
      foundAt = 0;
      go(0);
    };
    input.onkeydown = (e) => {
      if (e.key !== "Enter") return;
      e.preventDefault();
      go(e.shiftKey ? -1 : 1);
    };
    bar = make("div", { className: "find", role: "search" }, input, count, iconButton("up", "The one before (Shift+Enter)", () => go(-1)),
      iconButton("down", "The next one (Enter)", () => go(1)), iconButton("close", "Close (Esc)", closeFind));
    $("#reader .reading-bar").after(bar);
  }
  const chosen = String(getSelection()).trim();
  if (chosen && chosen.length < 80 && !chosen.includes("\n")) $("input", bar).value = chosen;
  $("input", bar).select();
  $("input", bar).oninput();
}
function closeFind() {
  CSS.highlights.delete("found");
  CSS.highlights.delete("found-now");
  found = [];
  const bar = $("#reader .find");
  bar?.remove();
  return Boolean(bar);
}

const COLOURS = { yellow: "Yellow", blue: "Blue", pink: "Pink" };
/** The highlights of the open note that stand on its pages: each with its range. */
let placed = [];
const myMarks = () => note?.documents?.marks ?? [];

/** Finds a passage again, also after the text around it has changed. */
function placeOf(mark) {
  const root = $(`#page-${mark.page} .sheet`);
  if (!root) return null;
  const all = (placeOf.cache ??= new Map()).get(root) ?? placeOf.cache.set(root, textOf(root)).get(root);
  const spots = [];
  for (let at = all.text.indexOf(mark.quote); at >= 0; at = all.text.indexOf(mark.quote, at + 1)) spots.push(at);
  if (!spots.length) return null;
  const same = (at) => {
    let n = 0;
    while (n < mark.before.length && all.text[at - 1 - n] === mark.before.at(-1 - n)) n++;
    return n;
  };
  const at = spots.reduce((best, spot) => (same(spot) > same(best) ? spot : best));
  return rangeIn(all, at, at + mark.quote.length);
}

/** Paints the highlights, and lists them on their page. */
function showMyMarks() {
  placeOf.cache = null;
  placed = myMarks().map((mark) => ({ mark, range: placeOf(mark) }));
  for (const colour of Object.keys(COLOURS)) CSS.highlights.set(`mark-${colour}`, new Highlight(...placed.filter((p) => p.range && p.mark.colour === colour).map((p) => p.range)));
  CSS.highlights.set("mark-noted", new Highlight(...placed.filter((p) => p.range && p.mark.text).map((p) => p.range)));

  const tab = $("#tab-marks");
  if (!tab) return;
  tab.textContent = placed.length ? `${PAGES.marks} ${placed.length}` : PAGES.marks;
  const box = $("#my-marks");
  if (!placed.length) {
    box.replaceChildren(make("h2", {}, "Nothing marked yet"), make("p", { className: "quiet" }, "Select words in the notes or the transcript. You can colour them, write a note beside them, have them explained or read aloud."));
    return;
  }
  const copy = button("Copy all", async () => {
    await navigator.clipboard.writeText(placed.map(({ mark }) => `- ${mark.quote}${mark.text ? `\n  ${mark.text}` : ""}`).join("\n"));
    say("Copied");
  });
  box.replaceChildren(make("div", { className: "section-head" }, make("h2", {}, "My marks"), copy), make("ol", { className: "mark-list" }, ...placed.map(({ mark, range }) =>
    make("li", { data: { colour: mark.colour } }, make("blockquote", {}, mark.quote), ...(mark.text ? [make("p", {}, mark.text)] : []),
      ...(range ? [] : [make("small", {}, "These words are no longer in the text.")]),
      make("div", { className: "buttons plain-buttons" }, ...(range ? [button("Show it", () => goToMark(mark))] : []),
        button(mark.text ? "Change the note" : "Add a note", () => writeBeside(mark)), button("Remove", () => changeMarks((all) => all.filter((m) => m.id !== mark.id))))))));
}
function goToMark(mark) {
  showPage(mark.page);
  const range = placed.find((p) => p.mark.id === mark.id)?.range;
  if (range) bring(range);
}

async function changeMarks(change) {
  const { path } = note;
  const marks = change([...myMarks()]);
  await ask("keep", { path, name: "marks", value: marks.length ? marks : null });
  if (note?.path !== path) return;
  note.documents.marks = marks;
  const entry = library.find((n) => n.path === path);
  if (entry) entry.marks = marks.length;
  showMyMarks();
}

/** The selected words as a new mark, or nothing if they cannot be marked. */
function markOfSelection(colour) {
  const range = getSelection().getRangeAt(0);
  const root = textPage()?.querySelector(".sheet");
  if (!root?.contains(range.commonAncestorContainer)) return null;
  const all = textOf(root);
  const spot = (node, offset) => {
    if (node.nodeType !== Node.TEXT_NODE) {
      // Between two parts of the page: the first text after that place.
      const probe = document.createRange();
      probe.setStart(node, offset);
      const after = all.nodes.find((n) => probe.comparePoint(n.node, 0) >= 0);
      return after ? after.start : all.text.length;
    }
    const known = all.nodes.find((n) => n.node === node);
    return known ? known.start + offset : -1;
  };
  let [from, to] = [spot(range.startContainer, range.startOffset), spot(range.endContainer, range.endOffset)];
  if (from < 0 || to <= from) return null;
  while (from < to && /\s/.test(all.text[from])) from++;
  while (to > from && /\s/.test(all.text[to - 1])) to--;
  if (from === to) return null;
  return { id: `${Date.now()}${Math.random().toString(36).slice(2, 6)}`, page, quote: all.text.slice(from, to), before: all.text.slice(Math.max(0, from - 40), from), colour, text: "" };
}

function writeBeside(mark, isNew = false) {
  const area = make("textarea", { rows: 4, value: mark.text });
  const go = make("button", { className: "primary" }, "Save the note");
  const form = panel("Your note", make("blockquote", {}, mark.quote.length > 220 ? `${mark.quote.slice(0, 220)}…` : mark.quote), make("label", {}, "What you want to remember", area), go);
  form.onsubmit = (e) => {
    e.preventDefault();
    busyButton(go, async () => {
      const changed = { ...mark, text: area.value.trim() };
      await changeMarks((all) => (isNew ? [...all, changed] : all.map((m) => (m.id === mark.id ? changed : m))));
      closePanel();
    });
  };
  area.focus();
}

const hidePicker = () => ($("#picker").hidden = true);
/** What can be done with selected words, or with a highlight that was clicked. */
function showPicker(at, mark) {
  const words = mark ? mark.quote : String(getSelection()).trim();
  const done = () => {
    hidePicker();
    getSelection().removeAllRanges();
  };
  const colours = Object.entries(COLOURS).map(([colour, name]) => button("", async () => {
    const fresh = mark ?? markOfSelection(colour);
    if (!fresh) return say("Only words of the notes and the transcript can be marked");
    done();
    await changeMarks((all) => (mark ? all.map((m) => (m.id === mark.id ? { ...m, colour } : m)) : [...all, fresh]));
  }, { className: "swatch", title: name, "aria-label": `Mark in ${name.toLowerCase()}`, data: { colour }, "aria-pressed": mark?.colour === colour }));
  const own = button(mark?.text ? "Change note" : "Note", () => {
    const fresh = mark ?? markOfSelection("yellow");
    if (!fresh) return say("Only words of the notes and the transcript can be marked");
    done();
    writeBeside(fresh, !mark);
  });
  const explain = button("Explain", () => {
    done();
    if (!canStudy()) return (location.hash = "#ai");
    showPage("ask");
    $("#page-ask input").value = `Explain this in simple words: "${words.slice(0, 400)}"`;
    $("#page-ask form").requestSubmit();
  });
  const listen = button("Listen", () => {
    done();
    speak([{ node: null, text: words }]);
  });
  const last = mark ? button("Remove", () => (done(), changeMarks((all) => all.filter((m) => m.id !== mark.id))))
    : button("Copy", async () => (await navigator.clipboard.writeText(words), done(), say("Copied")));
  const box = $("#picker");
  box.replaceChildren(...colours, own, explain, listen, last);
  box.hidden = false;
  box.style.left = `${Math.max(12, Math.min(at.left + at.width / 2 - box.offsetWidth / 2, innerWidth - box.offsetWidth - 12))}px`;
  box.style.top = `${at.top - box.offsetHeight - 10 > 60 ? at.top - box.offsetHeight - 10 : at.bottom + 10}px`;
}
// A press on it must not take the selection away.
$("#picker").onpointerdown = (e) => e.preventDefault();
addEventListener("pointerdown", (e) => !e.target.closest("#picker") && hidePicker());
$("#reader").addEventListener("pointerup", (e) => setTimeout(() => {
  if (!note || !e.target.isConnected || $("#reader [contenteditable], #reader .editor") || e.target.closest("button, input, a, summary, video")) return;
  const selection = getSelection();
  if (!selection.isCollapsed) {
    if (textPage()?.querySelector(".sheet, .result")?.contains(selection.anchorNode)) showPicker(selection.getRangeAt(0).getBoundingClientRect());
    return;
  }
  const caret = document.caretPositionFromPoint(e.clientX, e.clientY);
  const hit = caret && placed.find(({ range }) => range && document.contains(range.startContainer) && range.isPointInRange(caret.offsetNode, caret.offset));
  if (hit) showPicker(hit.range.getBoundingClientRect(), hit.mark);
}));
$("#reader").addEventListener("keyup", (e) => {
  if (e.shiftKey && e.key.startsWith("Arrow") && !getSelection().isCollapsed && note) showPicker(getSelection().getRangeAt(0).getBoundingClientRect());
});

// ---------- Reading aloud ----------

const aloud = { parts: [], at: 0, turn: 0, rate: recall("rate", 1), voice: recall("voice", "") };
const hasHindi = (text) => /[\u0900-\u097F]/.test(text);
// Voices of the internet would send the text away.
const voices = () => speechSynthesis.getVoices().filter((v) => v.localService);
const voiceFor = (text) => {
  const language = hasHindi(text) ? "hi" : "en";
  const fit = voices().filter((v) => v.lang.startsWith(language));
  return fit.find((v) => v.name === aloud.voice) ?? fit.find((v) => v.lang.endsWith("IN")) ?? fit[0];
};
speechSynthesis.getVoices();

/** Every block of text on the page, from the first one in view on. */
function readAloud() {
  const root = textPage()?.querySelector(".sheet, .result");
  if (!root) return;
  const blocks = $$("h2, h3, p, li:not(.line), blockquote, summary, td, th", root).filter((n) => n.offsetParent && !n.closest(".turn, .edit-tools") && !$("p, li, h3", n));
  const parts = blocks.map((node) => {
    const copy = node.cloneNode(true);
    $$(".edit-tools, .mark, time, .from, button", copy).forEach((n) => n.remove());
    return { node, text: copy.textContent.trim().replace(/,$/, "") };
  }).filter((p) => p.text);
  const top = textPage().getBoundingClientRect().top;
  const first = parts.findIndex((p) => p.node.getBoundingClientRect().bottom > top + 20);
  speak(parts, Math.max(0, first));
}

function speak(parts, at = 0) {
  if (!parts.length) return say("There is nothing to read on this page");
  if (live.phase === "recording") return say("A recording is running, and it would hear the voice");
  if (!voices().length) return say("Windows has no voice installed. Add one in Windows under Speech.");
  Object.assign(aloud, { parts, at });
  const box = $("#aloud");
  const names = [...new Set(voices().filter((v) => v.lang.startsWith(hasHindi(parts[at].text) ? "hi" : "en")).map((v) => v.name))];
  const voice = select(Object.fromEntries(names.map((n) => [n, n.replace(/^Microsoft /, "").replace(/ - .*$/, "")])), voiceFor(parts[at].text)?.name);
  voice.setAttribute("aria-label", "Voice");
  voice.onchange = () => (remember("voice", (aloud.voice = voice.value)), sayPart());
  const rate = select({ 0.8: "Slow", 1: "Normal speed", 1.25: "Faster", 1.5: "Fast", 2: "Double" }, String(aloud.rate));
  rate.setAttribute("aria-label", "Speed");
  rate.onchange = () => (remember("rate", (aloud.rate = Number(rate.value))), sayPart());
  const toggle = iconButton("pause", "Pause", () => {
    const paused = speechSynthesis.paused;
    if (paused) speechSynthesis.resume();
    else speechSynthesis.pause();
    toggle.replaceChildren(glyph(paused ? "pause" : "play"));
    toggle.title = paused ? "Pause" : "Go on";
    toggle.setAttribute("aria-label", toggle.title);
  });
  const step = (by) => ((aloud.at = Math.min(parts.length - 1, Math.max(0, aloud.at + by))), toggle.title === "Go on" && toggle.click(), sayPart());
  const many = parts.length > 1;
  box.replaceChildren(...(many ? [iconButton("back", "Back", () => step(-1))] : []), toggle, ...(many ? [iconButton("next", "Next", () => step(1))] : []),
    rate, voice, iconButton("close", "Stop reading", stopAloud));
  box.hidden = false;
  sayPart();
}

function sayPart() {
  const turn = ++aloud.turn;
  speechSynthesis.cancel();
  const part = aloud.parts[aloud.at];
  $$("#reader .aloud").forEach((n) => n.classList.remove("aloud"));
  part.node?.classList.add("aloud");
  part.node?.scrollIntoView({ block: "center", behavior: calm.matches ? "instant" : "smooth" });
  const words = new SpeechSynthesisUtterance(part.text);
  words.voice = voiceFor(part.text) ?? null;
  words.rate = aloud.rate;
  words.onend = () => {
    // A later turn has taken over, or the reader pressed a button.
    if (turn !== aloud.turn) return;
    if (++aloud.at < aloud.parts.length) sayPart();
    else stopAloud();
  };
  words.onerror = (e) => turn === aloud.turn && !["canceled", "interrupted"].includes(e.error) && (stopAloud(), say("Windows cannot read this aloud"));
  speechSynthesis.speak(words);
}

function stopAloud() {
  if ($("#aloud").hidden) return false;
  aloud.turn++;
  speechSynthesis.cancel();
  $("#aloud").hidden = true;
  $$("#reader .aloud").forEach((n) => n.classList.remove("aloud"));
  return true;
}

// ---------- Revise ----------

let cards = [];
let hand = [];
let round = { known: 0, all: 0 };
const isDue = (card) => card.due * 1000 <= Date.now();

async function showRevise() {
  const board = $("#revise-board");
  try {
    cards = await ask("cards");
  } catch (error) {
    return board.replaceChildren(make("p", { className: "empty" }, error.message));
  }
  const from = $("#revise-from");
  const before = from.value;
  const titles = new Map(cards.map((c) => [c.path, c.title]));
  from.replaceChildren(make("option", { value: "" }, "All recordings"), ...[...titles].sort((a, b) => byName.compare(a[1], b[1])).map(([path, title]) => make("option", { value: path }, title)));
  from.value = titles.has(before) ? before : "";
  from.disabled = !cards.length;
  deal();
}
$("#revise-from").onchange = () => deal();

/** Puts together what is due, or everything. */
function deal(everything = false) {
  const from = $("#revise-from").value;
  const chosen = cards.filter((c) => !from || c.path === from);
  // Shuffled, or the order gives the answers away. What is due longest comes first.
  hand = chosen.filter((c) => everything || isDue(c)).map((c) => [c, Math.random()]).sort((a, b) => a[0].due - b[0].due || a[1] - b[1]).map(([c]) => c).slice(0, 60);
  round = { known: 0, all: hand.length };
  if (hand.length) return showCard();
  const next = Math.min(...chosen.map((c) => c.due));
  const text = !chosen.length ? "Cards come from the questions and definitions in AI notes, and from quizzes. Record or write some notes first."
    : `Everything is done for now. The next card comes back ${new Date(next * 1000).toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long" })}.`;
  $("#revise-board").replaceChildren(make("div", { className: "empty" }, make("p", {}, text),
    chosen.length ? button(`Practise all ${chosen.length} anyway`, () => deal(true)) : make("a", { className: "button", href: "#notes" }, "Open the library")));
}

function showCard() {
  const card = hand[0];
  const board = $("#revise-board");
  if (!card) {
    board.replaceChildren(make("div", { className: "empty" }, make("h2", {}, `${round.known} of ${round.all} known at the first try`),
      make("p", {}, round.known === round.all ? "These come back in a few days, each time later." : "The ones you missed are due again whenever you come back."),
      make("div", { className: "buttons" }, button("Go on", () => showRevise(), { className: "primary" }), make("a", { className: "button", href: "#notes" }, "Open the library"))));
    return;
  }
  const answer = make("div", { className: "answer-side", hidden: true }, make("p", {}, card.back));
  const turn = button("Show the answer", () => {
    answer.hidden = false;
    turn.hidden = true;
    rate.hidden = false;
    if (!calm.matches) move(answer, [{ opacity: 0, transform: "translateY(-8px)" }, { opacity: 1, transform: "none" }], 240, { fill: "none" });
    $(".knew", rate).focus({ focusVisible: false });
  }, { className: "primary turn-card" });
  const rated = async (known) => {
    // Missed cards come again at the end of the round, and count only once.
    hand.shift();
    if (known && !card.missed) round.known++;
    if (!known) hand.push(Object.assign(card, { missed: true }));
    const due = ask("rateCard", { path: card.path, front: card.front, known: known && !card.missed });
    showCard();
    card.due = await due;
  };
  const rate = make("div", { className: "buttons rate", hidden: true }, button("Not yet", () => rated(false), { className: "missed" }), button("I knew it", () => rated(true), { className: "primary knew" }));
  const left = new Set(hand).size;
  const sheetOf = make("article", { className: "card" }, make("small", {}, card.title), make("h2", {}, card.front), answer);
  board.replaceChildren(make("div", { className: "round" }, make("span", { className: "bar-of-work" }, make("i", { vars: { transform: `scaleX(${1 - left / round.all})` } })), make("small", {}, `${left} left`)),
    sheetOf, make("div", { className: "card-tools" }, turn, rate, make("small", { className: "quiet" }, "Space turns the card, 1 is not yet, 2 is I knew it")));
  if (!calm.matches) move(sheetOf, [{ opacity: 0, transform: "translateX(24px)" }, { opacity: 1, transform: "none" }], 260, { fill: "none" });
}

// ---------- Jumping to things ----------

const ACTIONS = [
  ["Start recording", () => ((location.hash = "#record"), act("start")), () => live.phase === "idle"],
  ["Finish the recording", () => act("finish"), () => live.phase !== "idle"],
  ["Make notes from a file", () => ((location.hash = "#record"), $("#import").click()), () => live.phase === "idle"],
  ["Record", () => (location.hash = "#record")],
  ["Library", () => (location.hash = "#notes")],
  ["Revise with cards", () => (location.hash = "#revise")],
  ["AI keys and models", () => (location.hash = "#ai")],
  ["Connect Notion or a folder", () => (location.hash = "#connect")],
  ["Settings", () => (location.hash = "#settings")],
  ["Log", () => (location.hash = "#log")],
  ["Notifications", () => $("#notices").showPopover()],
  ["Keyboard shortcuts", () => showKeys()],
];

let quickItems = [];
let quickAt = 0;
async function openQuick() {
  if ($("dialog[open]")) return;
  $("#quick-text").value = "";
  $("#quick").showModal();
  if (!library.length) library = await ask("notes", { query: "" }).catch(() => []);
  fillQuick();
}
function fillQuick() {
  const text = $("#quick-text").value.trim();
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const fits = (s) => words.every((w) => s.toLowerCase().includes(w));
  const recent = (n) => Math.max(n.modified * 1000, places[n.path]?.when ?? 0);
  const recordings = library.filter((n) => fits(`${n.title} ${n.folder}`)).sort((a, b) => recent(b) - recent(a)).slice(0, words.length ? 12 : 5);
  quickItems = [
    ...recordings.map((n) => ({ name: n.title, about: n.folder || "Recording", icon: iconOf(n), run: () => (location.hash = noteLink(n.path)) })),
    ...ACTIONS.filter(([name, , when]) => fits(name) && (!when || when())).map(([name, run]) => ({ name, about: "", icon: glyph("next"), run })),
    ...(text ? [{ name: `Search every word for "${text}"`, about: "", icon: glyph("find"), run: () => {
      $("#search").value = text;
      if (view === "notes") showLibrary();
      else location.hash = "#notes";
    } }] : []),
  ];
  quickAt = 0;
  $("#quick-list").replaceChildren(...quickItems.map((item, i) => make("li", { role: "option", id: `quick-${i}`, onclick: () => runQuick(i), onpointermove: () => i !== quickAt && pickQuick(i) }, item.icon, make("span", {}, item.name), make("small", {}, item.about))));
  pickQuick(0);
}
function pickQuick(i) {
  quickAt = (i + quickItems.length) % quickItems.length;
  $$("#quick-list li").forEach((l, n) => l.setAttribute("aria-selected", n === quickAt));
  $("#quick-text").setAttribute("aria-activedescendant", `quick-${quickAt}`);
  $(`#quick-${quickAt}`)?.scrollIntoView({ block: "nearest" });
}
function runQuick(i) {
  $("#quick").close();
  quickItems[i]?.run();
}
$("#quick-open").onclick = openQuick;
$("#quick-text").oninput = fillQuick;
$("#quick").onkeydown = (e) => {
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (step) pickQuick(quickAt + step);
  else if (e.key === "Enter") runQuick(quickAt);
  else return;
  e.preventDefault();
};
$("#quick").onclick = (e) => {
  if (e.target === e.currentTarget) $("#quick").close();
};

function showKeys() {
  const keys = (name) => {
    const own = settings.config.hotkeys[name];
    return settings.shortcutsTaken.includes(own) ? "Not free, choose others" : settings.shortcutsReplaced[own] ?? own;
  };
  const table = (title, rows) => [make("h3", {}, title), make("dl", { className: "key-table" }, ...rows.flatMap(([what, press]) => [make("dt", {}, what), make("dd", {}, make("kbd", {}, press.replaceAll("+", " + ")))]))];
  const go = button("Change them", () => (closePanel(), (location.hash = "#settings")), { className: "primary" });
  panel("Keyboard shortcuts",
    ...table("Everywhere in Windows, also when the window is closed", [["Start or go on", keys("start")], ["Pause", keys("pause")], ["Save, or finish while paused", keys("export")], ["Mark this moment", keys("mark")], ["Open the window", keys("open")]]),
    ...table("In this window", [["Search or jump to anything", "Ctrl+K"], ["Find on this page", "Ctrl+F"], ["Search the library", "Ctrl+Shift+F"], ["Only the text", "F11"], ["Undo a change to the notes", "Ctrl+Z"], ["This list", "F1"]]), go);
}

addEventListener("keydown", (e) => {
  const key = e.key.toLowerCase();
  const typing = e.target.closest("input, textarea, select, [contenteditable]");
  const does = (work) => (e.preventDefault(), work());
  if (e.ctrlKey && key === "k") return does(openQuick);
  if (e.key === "F1") return does(() => !$("dialog[open]") && settings && showKeys());
  if ($("dialog[open]")) return;
  if (e.ctrlKey && key === "f") {
    return does(() => {
      if (!e.shiftKey && view === "notes" && openPath && $("#reader.paged")) return openFind();
      if (view !== "notes") location.hash = "#notes";
      $("#notes").removeAttribute("data-wide");
      setTimeout(() => $("#search").select(), 50);
    });
  }
  if (e.ctrlKey && key === "z" && view === "notes" && !typing) return does(undo);
  if (e.key === "F11" && view === "notes" && openPath) return does(() => setFocus(!document.body.hasAttribute("data-focus")));
  if (e.key === "Escape" && !$("#picker").hidden) return does(hidePicker);
  if (e.key === "Escape" && view === "notes" && !$(":popover-open") && !$("#reader [contenteditable]")) return closeFind() || stopAloud() || setFocus(false);
  if (view === "revise" && !typing && !e.ctrlKey && !e.altKey) {
    const press = (selector) => {
      const b = $(selector, $("#revise-board"));
      if (b && b.offsetParent) does(() => b.click());
    };
    if (e.key === " " && !e.target.closest("button, a")) press(".turn-card");
    if (e.key === "1") press(".missed");
    if (e.key === "2") press(".knew");
  }
});

// ---------- Start ----------

document.body.dataset.phase = "idle";
applyLook();
openCurtain();
route();
ask("ready").then(showSettings).then(loadTargets).catch(fail);
