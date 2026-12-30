"use strict";
document.documentElement.classList.add("js");

// ---------- Talking to the app ----------

const waiting = new Map();
let lastId = 0;

/** Asks the Rust side for something. Rejects with its error message. */
function ask(name, args = {}) {
  const id = ++lastId;
  window.ipc.postMessage(JSON.stringify({ id, name, args }));
  return new Promise((resolve, reject) => waiting.set(id, { resolve, reject }));
}

const act = (action) => ask("act", { action });

/** Called by the Rust side. */
globalThis.receive = (message) => handlers[message.type]?.(message);

const handlers = {
  reply({ id, value, error }) {
    const caller = waiting.get(id);
    waiting.delete(id);
    if (error === undefined) caller?.resolve(value);
    else caller?.reject(new Error(error));
  },
  live: ({ live }) => showLive(live),
  marked: showMarked,
  begin: ({ silent }) => beginLecture(silent),
  lines: ({ lines }) => addLines(lines),
  levels: ({ values, total }) => voice.add(values, total),
  saved: lectureSaved,
  studying: ({ path, on, ...job }) => (on ? startJob(path, "notes", job) : endJob(path, "notes")),
  making: ({ path, name, on, ...job }) => showMaking(path, name, on, job),
  notices: ({ list }) => showNotices(list),
  open: ({ path }) => (location.hash = noteLink(path)),
  updating: ({ percent }) => showUpdating(percent),
  waiting: ({ left }) => showWaiting(left),
  tested: showTrial,
  importing: showImport,
  downloading: ({ percent }) => showDownload(percent),
  closing: closeCurtain,
};

// ---------- Helpers ----------

const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
const calm = matchMedia("(prefers-reduced-motion: reduce)");

/** A button that is off while its work goes on. */
function button(label, work, props = {}) {
  const b = make("button", { type: "button", ...props }, label);
  b.onclick = () => busyButton(b, async () => work(b));
  return b;
}
const sizeOf = (bytes) => (bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(bytes / 1e6))} MB`);

/** Text always goes in as text, never as HTML: titles and speech come from outside. */
function make(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key === "data") Object.assign(node.dataset, value);
    else if (key === "vars") for (const [k, v] of Object.entries(value)) node.style.setProperty(k, v);
    else if (key in node) node[key] = value;
    else node.setAttribute(key, value);
  }
  node.append(...children);
  return node;
}

function clock(seconds) {
  const s = Math.max(0, Math.floor(seconds));
  const pad = (n) => String(n).padStart(2, "0");
  const h = Math.floor(s / 3600);
  return h ? `${h}:${pad(Math.floor(s / 60) % 60)}:${pad(s % 60)}` : `${pad(Math.floor(s / 60))}:${pad(s % 60)}`;
}

/** Where something stands in the open note. The pages of a document are kept as minutes. */
const pageOf = (at) => Math.floor(at / 60);
const placeName = (at) => (note?.paged ? `p. ${pageOf(at)}` : clock(at));

let ownProblem = false;
let fading;
function showProblem(text) {
  const banner = $("#problem");
  // Whatever is outside an open dialog is covered by it.
  if (text) ($("dialog[open]") ?? document.body).append(banner);
  // It covers a part of the page. While nothing is recorded, the log is enough after a while.
  clearTimeout(fading);
  if (text) fading = setTimeout(() => live.phase === "idle" && !banner.matches(":hover, :focus-within") && $("button", banner).click(), 15000);
  if (text) {
    banner.hidden = false;
    $("p", banner).textContent = text;
  } else if (!banner.hidden) {
    move(banner, [{ opacity: 1 }, { opacity: 0, transform: "translateY(10px)" }], 160, { fill: "none" }).then(() => (banner.hidden = !live.problem && !ownProblem));
  }
}
/** For failed requests, which the Rust side does not track. */
function fail(error) {
  ownProblem = true;
  showProblem(error.message);
}
$("#problem button").onclick = () => {
  ownProblem = false;
  showProblem(null);
  ask("dismiss").catch(fail);
};

/** Says that something worked, for a moment. */
let saying;
function say(text) {
  const box = $("#said");
  box.textContent = text;
  box.hidden = false;
  clearTimeout(saying);
  saying = setTimeout(() => (box.hidden = true), 3000);
}

/** Opens `list` under `opener`, with their right sides in line where there is room. */
function popup(opener, list) {
  list.popover = "auto";
  opener.popoverTargetElement = list;
  list.addEventListener("toggle", (e) => {
    if (e.newState !== "open") return;
    const at = opener.getBoundingClientRect();
    list.style.top = `${at.bottom + 6}px`;
    list.style.left = `${Math.max(12, Math.min(at.right - list.offsetWidth, innerWidth - list.offsetWidth - 12))}px`;
  });
  return make("div", { className: "opens-menu" }, opener, list);
}

/** A button that opens a list of actions. Each group is its name and its buttons. */
function menu(label, ...groups) {
  const list = make("div", { className: "menu" }, ...groups.filter(([, ...items]) => items.length).map(([name, ...items]) =>
    make("div", { role: "group", "aria-label": name }, make("small", {}, name), ...items)));
  // One that asks again before it acts stays open.
  list.onclick = (e) => e.target.closest("button:not([data-stay])") && list.hidePopover();
  return popup(make("button", { type: "button", className: "opens" }, label, drawing("", "0 0 18 18", "M4 7 L9 12 L14 7")), list);
}

/** Works while the button shows that it is busy. */
async function busyButton(button, work) {
  button.disabled = true;
  button.setAttribute("aria-busy", "true");
  try {
    return await work();
  } catch (error) {
    fail(error);
  } finally {
    button.disabled = false;
    button.removeAttribute("aria-busy");
  }
}

// ---------- Motion ----------

const NS = "http://www.w3.org/2000/svg";
const EASE = "cubic-bezier(0.2, 0.8, 0.2, 1)";

function drawing(className, viewBox, ...lines) {
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("class", className);
  svg.setAttribute("viewBox", viewBox);
  svg.setAttribute("aria-hidden", "true");
  for (const d of lines) {
    const path = document.createElementNS(NS, "path");
    path.setAttribute("d", d);
    path.setAttribute("pathLength", "1");
    svg.append(path);
  }
  return svg;
}

const GLYPHS = {
  find: ["M10.5 4 A6.5 6.5 0 1 0 10.5 17 A6.5 6.5 0 1 0 10.5 4", "M15.3 15.3 L20 20"],
  aloud: ["M4 9.5 H7.5 L12 5.5 V18.5 L7.5 14.5 H4 Z", "M15 9 A4.5 4.5 0 0 1 15 15", "M17.5 6.5 A8 8 0 0 1 17.5 17.5"],
  look: ["M3.5 18 L8 6 L12.5 18", "M5 14 H11", "M14.5 18 L17.5 10 L20.5 18", "M15.5 15.5 H19.5"],
  focus: ["M4 9 V4 H9", "M15 4 H20 V9", "M20 15 V20 H15", "M9 20 H4 V15"],
  list: ["M4 5 H20 V19 H4 Z", "M9.5 5 V19"],
  star: ["M12 4 L14.4 9.3 L20 9.9 L15.8 13.8 L17 19.5 L12 16.6 L7 19.5 L8.2 13.8 L4 9.9 L9.6 9.3 Z"],
  close: ["M6 6 L18 18", "M18 6 L6 18"],
  up: ["M6 14.5 L12 8.5 L18 14.5"],
  down: ["M6 9.5 L12 15.5 L18 9.5"],
  back: ["M18 6 L9 12 L18 18 Z", "M6 6 V18"],
  next: ["M6 6 L15 12 L6 18 Z", "M18 6 V18"],
  play: ["M8 5 L19 12 L8 19 Z"],
  pause: ["M8.5 5.5 V18.5", "M15.5 5.5 V18.5"],
  done: ["M5 12.5 L10 17.5 L19.5 6.5"],
  info: ["M12 11 V17", "M12 7 V7.2"],
  problem: ["M12 6 V13.5", "M12 17.3 V17.5"],
};
const glyph = (name) => drawing("glyph", "0 0 24 24", ...GLYPHS[name]);
/** A square button with a picture. Its name shows when the pointer rests on it. */
const iconButton = (name, label, work, props = {}) => {
  const b = button("", work, { className: "icon-button", title: label, "aria-label": label, ...props });
  b.append(glyph(name));
  return b;
};

const move = (node, frames, duration, options = {}) =>
  node.animate(frames, { duration: calm.matches ? 1 : duration, easing: EASE, fill: "both", ...options, ...(calm.matches && { delay: 0 }) }).finished.catch(() => {});

const HIDDEN_RIGHT = "inset(-20% 100% -20% 0)";
const HIDDEN_LEFT = "inset(-20% 0 -20% 100%)";
const SHOWN = "inset(-20% 0 -20% 0)";

function curtain() {
  const line = drawing("", "0 0 300 20", "M4 12 C 80 2, 190 20, 296 7");
  return make("div", { className: "curtain", "aria-hidden": "true" }, make("b", {}, "LectureNexus"), line);
}

/** The name is written and underlined, then the board is handed over. Nothing waits for it. */
async function openCurtain() {
  if (calm.matches) return;
  const cloth = curtain();
  document.body.append(cloth);
  const underlined = move($("path", cloth), [{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }], 700, { delay: 700 });
  await move($("b", cloth), [{ clipPath: HIDDEN_RIGHT }, { clipPath: SHOWN }], 900, { easing: "ease-in-out" });
  await underlined;
  await new Promise((done) => setTimeout(done, 350));
  move($("main"), [{ opacity: 0, transform: "translateY(18px)" }, { opacity: 1, transform: "none" }], 800, { fill: "none" });
  inviteToStart();
  await move(cloth, [{ clipPath: SHOWN }, { clipPath: HIDDEN_LEFT }], 800, { easing: "cubic-bezier(0.7, 0, 0.2, 1)" });
  cloth.remove();
}

async function closeCurtain() {
  const cloth = curtain();
  $("svg", cloth).remove();
  document.body.append(cloth);
  if (live.phase !== "idle") $("b", cloth).textContent = "Still recording in the tray";
  move($("b", cloth), [{ opacity: 0 }, { opacity: 1 }], 400, { delay: 350 });
  await move(cloth, [{ clipPath: HIDDEN_RIGHT }, { clipPath: SHOWN }], 750, { easing: "cubic-bezier(0.7, 0, 0.2, 1)" });
  // Long enough to read. The app closes the window after 3 seconds in any case.
  if (!calm.matches) await new Promise((done) => setTimeout(done, live.phase === "idle" ? 500 : 1100));
  ask("closed");
}

/** A tap of chalk where the pointer comes down. */
addEventListener("pointerdown", (e) => {
  if (calm.matches || !e.target.closest("button:not(:disabled), a, .choice span, summary, input[type=checkbox]")) return;
  const rays = [-80, -30, 25, 95, 150, 215].map((degrees) => {
    const [x, y] = [Math.cos(degrees * Math.PI / 180), Math.sin(degrees * Math.PI / 180)];
    return `M${30 + x * 13} ${30 + y * 13} L${30 + x * 24} ${30 + y * 24}`;
  });
  const tap = drawing("tap", "0 0 60 60", ...rays);
  tap.style.left = `${e.clientX}px`;
  tap.style.top = `${e.clientY}px`;
  document.body.append(tap);
  move(tap, [{ transform: "scale(0.5)", opacity: 1 }, { transform: "scale(1)", opacity: 1, offset: 0.5 }, { transform: "scale(1.25)", opacity: 0 }], 380).then(() => tap.remove());
});

/** Circles the start button now and then, but not while the pointer is already on it. */
function inviteToStart() {
  if (live.phase !== "idle" || $("#record").hidden || document.hidden || $("#start").matches(":hover")) return;
  move($(".ring path"), [{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }], 900, { fill: "none" });
}
setInterval(inviteToStart, 9000);

// ---------- Teacher's marks ----------

/** Draws a mark over a line, measured from its text, so it fits however the text wraps. */
function mark(line, kind, delay, animate) {
  const text = $("p", line);
  const base = line.getBoundingClientRect();
  let range = document.createRange();
  range.selectNodeContents(text);
  if (kind === "formula") range = formulaRange(line, text) ?? range;
  const boxes = rows(range).map((r) => ({
    left: r.left - base.left, right: r.right - base.left, top: r.top - base.top, bottom: r.bottom - base.top,
  }));
  if (!boxes.length) return;
  // A steady hand is never straight. The wobble depends on the text, so redraws look the same.
  let seed = [...text.textContent].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7);
  const wobble = (size) => ((seed = (seed * 16807 + 11) % 2147483647) / 2147483647 - 0.5) * size;

  const paths = [];
  if (kind === "alert") {
    boxes.forEach((b, i) => {
      const stroke = (y, from, to) => `M${from} ${y + wobble(2)} C${from + (to - from) * 0.3} ${y - 2 + wobble(3)} ${from + (to - from) * 0.7} ${y + 2 + wobble(3)} ${to} ${y + wobble(3)}`;
      paths.push(stroke(b.bottom + 1, b.left, b.right));
      if (i === boxes.length - 1) paths.push(stroke(b.bottom + 6, b.left + 8, Math.max(b.left + 24, b.right - 14)));
    });
  } else if (kind === "definition") {
    const left = Math.min(...boxes.map((b) => b.left)) - 9;
    const right = Math.max(...boxes.map((b) => b.right)) + 9;
    const top = boxes[0].top - 1 + wobble(2);
    const bottom = boxes.at(-1).bottom + 2 + wobble(2);
    paths.push(`M${left + 8} ${top} L${left + wobble(2)} ${top + 1} L${left + wobble(2)} ${bottom} L${left + 9} ${bottom + wobble(2)}`);
    paths.push(`M${right - 8} ${top} L${right + wobble(2)} ${top + 1} L${right + wobble(2)} ${bottom} L${right - 9} ${bottom + wobble(2)}`);
  } else {
    const b = boxes[0];
    const [cx, cy] = [(b.left + b.right) / 2, (b.top + b.bottom) / 2];
    const [rx, ry] = [(b.right - b.left) / 2 + 6, (b.bottom - b.top) / 2 + 2];
    paths.push(`M${cx - rx * 0.7} ${cy - ry * 0.75} C${cx + rx * 0.2} ${cy - ry * 1.5} ${cx + rx * 1.25} ${cy - ry * 0.7} ${cx + rx} ${cy + ry * 0.2} C${cx + rx * 0.7} ${cy + ry * 1.4} ${cx - rx * 0.9} ${cy + ry * 1.3} ${cx - rx} ${cy} C${cx - rx * 1.02} ${cy - ry * 0.8} ${cx - rx * 0.4} ${cy - ry * 1.15} ${cx + rx * 0.1} ${cy - ry * 1.12}`);
  }
  const svg = drawing(animate ? "mark draw" : "mark", "0 0 1 1", ...paths);
  // One unit is one pixel, whatever the size of the line.
  svg.removeAttribute("viewBox");
  svg.dataset.kind = kind;
  $$("path", svg).forEach((path, i) => path.style.setProperty("--delay", `${delay + i * 130}ms`));
  line.append(svg);
}

/** One box per visual row. A range over several words can report several boxes in a row. */
function rows(range) {
  const out = [];
  for (const r of range.getClientRects()) {
    if (!r.width) continue;
    const last = out.at(-1);
    if (last && Math.abs(last.top - r.top) < 6) {
      last.left = Math.min(last.left, r.left);
      last.right = Math.max(last.right, r.right);
    } else out.push({ left: r.left, right: r.right, top: r.top, bottom: r.bottom });
  }
  return out;
}

/** The "O(n log n)" in a line, or else its time stamp. */
function formulaRange(line, text) {
  const range = document.createRange();
  const node = text.childNodes.length === 1 ? text.firstChild : null;
  const found = node?.nodeType === Node.TEXT_NODE && /\bO\s?\([^)]{1,24}\)/.exec(node.data);
  if (found) {
    range.setStart(node, found.index);
    range.setEnd(node, found.index + found[0].length);
  } else range.selectNodeContents($("time", line));
  return range;
}

/** What the three chalks mark in each kind of recording. */
const MARKS = {
  exam: { alert: "Important", definition: "Definition", formula: "O(n) or formula" },
  meeting: { alert: "Decision", formula: "To do" },
  summary: { alert: "Important", definition: "Definition", formula: "Number or formula" },
};
const kindNow = () => settings?.config.kind ?? "exam";
const kindsOf = (cues) => (kindNow() === "meeting" ? [cues.decision && "alert", cues.action && "formula"] : [
  cues.alert && "alert",
  cues.definition && "definition",
  (cues.complexity || cues.formula) && "formula",
]).filter(Boolean);

function lineOf(seconds, text, kinds, name = clock(seconds)) {
  const line = make("li", { className: "line" }, make("time", {}, name), make("p", {}, text));
  if (kinds.length) line.dataset.marked = kinds.join(" ");
  return line;
}

/** Marks follow the text when the window changes size. */
function redrawMarks(root) {
  for (const line of $$(".line[data-marked]", root)) {
    // Nothing can be measured on a hidden page. It is redrawn when it is shown.
    if (!$(".mark", line) || !line.offsetParent) continue;
    $$(".mark", line).forEach((m) => m.remove());
    line.dataset.marked.split(" ").forEach((kind) => mark(line, kind, 0, false));
  }
}
let lastWidth = innerWidth;
let resizing;
addEventListener("resize", () => {
  clearTimeout(resizing);
  resizing = setTimeout(() => {
    // Zero while minimised, when nothing can be measured.
    if (!innerWidth || innerWidth === lastWidth) return drawLateMarks();
    redrawMarks(document);
    drawLateMarks();
    placeNavLine();
    lastWidth = innerWidth;
  }, 150);
});

// ---------- Voice line ----------

const voice = {
  canvas: $("#voice"),
  /** One loudness per 30 ms, newest last. `total` counts all there have ever been, so every point
   *  and mark has a fixed number and stays in place whatever the window goes through. */
  levels: [],
  total: 0,
  /** Follows `total` smoothly, because loudness arrives in bursts. */
  shown: 0,
  marks: [],
  running: false,
  SHOWN: 260,
  /** When it was last painted, for steady motion at any rate. */
  painted: 0,

  add(values, total) {
    const continues = total - this.total === values.length && values.length < 60;
    if (continues) this.levels = [...this.levels, ...values].slice(-this.SHOWN);
    else {
      // The window was minimised or has just opened, so carry on from the newest sound.
      this.levels = values;
      this.shown = total;
    }
    this.total = total;
    this.marks = this.marks.filter((m) => m.at > total - this.SHOWN);
    this.draw();
  },
  /** The line settles when the recording pauses. */
  relax() {
    if (live.phase === "recording" || !this.levels.some((l) => l > 0.0005)) return;
    this.levels = this.levels.map((l) => l * 0.8);
    this.draw();
    setTimeout(() => this.relax(), 24);
  },
  drop(kind) {
    this.marks.push({ kind, at: this.total });
    this.draw();
  },
  clear() {
    this.levels = [];
    this.marks = [];
    this.draw();
  },
  draw() {
    if (this.running || $("#record").hidden || document.hidden) return;
    this.running = true;
    // Screens refresh up to 240 times a second. Painting each time takes the graphics card from the
    // lecture, and nobody sees the difference. Beside another window, a few times are enough.
    const pause = 1000 / (isAway() ? 15 : 60) - (performance.now() - this.painted);
    setTimeout(() => requestAnimationFrame((now) => {
      this.running = false;
      this.paint(Math.min(250, now - this.painted));
      this.painted = now;
      if (this.shown !== this.total) this.draw();
    }), Math.max(0, pause - 4));
  },
  /** `passed` is how many milliseconds ago it was last painted. */
  paint(passed) {
    const { canvas, levels, total } = this;
    const [w, h] = [canvas.clientWidth, canvas.clientHeight];
    // A minimised window has no size. Drawing then would only spoil the picture.
    if (!w || !h) return;
    const scale = devicePixelRatio;
    if (canvas.width !== Math.round(w * scale) || canvas.height !== Math.round(h * scale)) {
      canvas.width = Math.round(w * scale);
      canvas.height = Math.round(h * scale);
    }
    this.shown += (total - this.shown) * (1 - Math.exp(-passed / 100));
    if (total - this.shown < 0.05) this.shown = total;

    const c = canvas.getContext("2d");
    c.setTransform(scale, 0, 0, scale, 0, 0);
    c.clearRect(0, 0, w, h);
    const first = total - levels.length;
    const x = (at) => w - 12 - ((this.shown - 1 - at) / (this.SHOWN - 1)) * (w - 12);
    // Hearing is not linear, so quiet speech still moves the line.
    const y = (at) => h / 2 + (at % 2 ? 1 : -1) * Math.min(1, Math.sqrt(levels[at - first]) * 1.7) * (h / 2 - 12);
    const fade = c.createLinearGradient(0, 0, w, 0);
    fade.addColorStop(0, "transparent");
    fade.addColorStop(0.35, chalk.chalk);
    c.strokeStyle = fade;
    c.lineWidth = 2.2;
    c.lineJoin = c.lineCap = "round";
    c.beginPath();
    c.moveTo(0, h / 2);
    c.lineTo(levels.length ? Math.max(0, x(first)) : w - 12, h / 2);
    // The peaks of a curve through all points. They are so close together that straight lines between
    // them look the same, and take a quarter of the work.
    for (let at = first; at < total - 1; at++) {
      c.lineTo(x(at), 0.75 * y(at) + 0.125 * (y(Math.max(first, at - 1)) + y(at + 1)));
    }
    c.stroke();
    for (const m of this.marks) {
      c.strokeStyle = chalk[m.kind];
      c.lineWidth = 4;
      c.beginPath();
      c.moveTo(x(m.at), h / 2 - 26);
      c.lineTo(x(m.at) + 3, h / 2 + 26);
      c.stroke();
    }
  },
};
const chalk = Object.fromEntries(Object.entries({ chalk: "chalk", alert: "yellow", definition: "blue", formula: "pink" })
  .map(([use, name]) => [use, getComputedStyle(document.documentElement).getPropertyValue(`--color-${name}`).trim()]));
new ResizeObserver(() => voice.draw()).observe(voice.canvas);

/** While another window is in use, usually the lecture, nothing here moves without need. */
const isAway = () => !document.hasFocus();
const noticeFocus = () => document.body.classList.toggle("away", isAway());
addEventListener("focus", noticeFocus);
addEventListener("blur", noticeFocus);
noticeFocus();

/** Minimised, or on another screen of the app: nothing can be measured or watched. */
const outOfSight = () => document.hidden || !innerWidth || $("#record").hidden;
document.addEventListener("visibilitychange", () => {
  if (document.hidden) return;
  tick();
  voice.draw();
  if (!$("#record").hidden) drawLateMarks();
});

// ---------- Recording ----------

const IDLE = {
  exam: ["Play your lecture, then press start", "It listens and writes the notes for you."],
  meeting: ["Join your meeting, then press start", "Decisions and to-dos are written down for you."],
  summary: ["Play anything, then press start", "Podcasts, interviews and videos become a summary."],
};
/** What a session does when it makes more than notes. */
const WITH_VIDEO = {
  both: "It records the picture with its sound, and writes the notes too.",
  video: "It records the picture with its sound, and nothing else.",
};
let live = { phase: "idle", busy: false, elapsed: 0, video: null, problem: null, make: "notes", bytes: 0, microphone: null };
let liveAt = 0;
let counts = {};
const NEWEST = 300;

$("#start").onclick = () => act("start");
$("#pause").onclick = () => act(live.phase === "paused" ? "start" : "pause");
$("#save").onclick = (e) => {
  e.target.textContent = "Saving";
  act("save");
};
$("#finish").onclick = () => act("finish");
$("#mark-moment").onclick = () => act("mark");
$("#microphone").onclick = () => act("microphone");

/** A star on the voice line and among the lines, which works for the shortcut too. */
let unmark;
function showMarked() {
  voice.drop("alert");
  $("#mark-moment").textContent = "Marked";
  clearTimeout(unmark);
  unmark = setTimeout(() => ($("#mark-moment").textContent = "Mark this moment"), 1200);
  const list = $("#lines");
  const at = clock(live.elapsed + (live.phase === "recording" ? (performance.now() - liveAt) / 1000 : 0));
  list.append(make("li", { className: "line starred" }, make("time", {}, at), make("p", {}, "You marked this moment")));
  list.lastChild.scrollIntoView({ block: "nearest", behavior: calm.matches ? "instant" : "smooth" });
}

// ---------- What the video shows ----------

/** What this session makes, or the next one if none is running. */
const makeNow = () => (live.phase === "idle" ? settings?.config.make ?? "notes" : live.make);
const pictureOf = (id) => `/picture/${id}?${Date.now()}`;
let target = { id: "screen-0", name: "Whole screen" };

/** Keeps the small picture up to date, while somebody can see it. */
function showShot() {
  const filming = makeNow() !== "notes";
  $("#shot").hidden = !filming;
  document.body.dataset.make = makeNow();
  if (!filming || outOfSight()) return;
  $("#shot-picture").src = pictureOf(target.id);
}
$("#shot-picture").onload = () => $("#shot").classList.remove("empty");
$("#shot-picture").onerror = () => $("#shot").classList.add("empty");
setInterval(() => makeNow() !== "notes" && !$("#shot").classList.contains("empty") && live.phase !== "paused" && !$("#targets").open && !isAway() && showShot(), 2500);
// Windows has to draw the whole window once more for each picture, and a video in it stutters. So
// there are only new ones while somebody looks here.
addEventListener("focus", () => makeNow() !== "notes" && live.phase !== "paused" && showShot());

async function loadTargets() {
  const { all, chosen } = await ask("targets");
  target = all.find((t) => t.id === chosen) ?? target;
  $("#shot-name").textContent = target.name;
  return all;
}

/** Makes a list show these items. What stays keeps its button, so a click is never lost to an update. */
function fill(list, items, key, draw, update) {
  const old = new Map([...list.children].map((button) => [button.dataset.key, button]));
  const now = items.map((item) => {
    const button = old.get(key(item)) ?? draw(item);
    button.dataset.key = key(item);
    update(button, item);
    return button;
  });
  if (now.length !== old.size || now.some((button, i) => button !== list.children[i])) list.replaceChildren(...now);
}

/** Records this from now on. A minimised window is opened, and a tab comes to the front of its window. */
const pick = (button, args) => (button.onclick = () => busyButton(button, async () => {
  // Closed in any case, because it covers the message when something went wrong.
  await ask("choose", args).finally(() => $("#targets").close());
  await loadTargets();
  showShot();
}));

function drawTarget({ id, minimised }) {
  const picture = minimised ? make("span", { className: "shut" }, "Minimised, opens when you choose it") : make("img", { alt: "", src: pictureOf(id) });
  picture.onerror = () => picture.classList.add("empty");
  const button = make("button", { type: "button", className: "target" }, picture, make("span", { className: "name" }));
  pick(button, { id });
  return button;
}

async function fillTargets() {
  const all = await loadTargets();
  fill($("#target-list"), all, (t) => `${t.id} ${t.minimised}`, drawTarget, (button, { id, name }) => {
    button.ariaPressed = id === target.id;
    $(".name", button).textContent = name;
  });
}

async function fillTabs() {
  const tabs = await ask("tabs");
  $("#tabs").hidden = !tabs.length;
  fill($("#tab-list"), tabs, (t) => `${t.id} ${t.place} ${t.name}`, ({ id, place, name }) => {
    const button = make("button", { type: "button" }, name || "Tab without a name");
    pick(button, { id, place, name });
    return button;
  }, () => {});
}

$("#choose").onclick = (e) => busyButton(e.target, async () => {
  $("#target-list").replaceChildren();
  await fillTargets();
  $("#targets").showModal();
  move($("#targets"), [{ opacity: 0, transform: "translateY(16px)" }, { opacity: 1, transform: "none" }], 240, { fill: "none" });
  // Busy browsers take a moment, the windows do not wait for them.
  await fillTabs();
});
// Windows that open, close or change meanwhile, and the tabs after a look at the browser.
setInterval(() => $("#targets").open && !outOfSight() && fillTargets().catch(() => {}), 2000);
addEventListener("focus", () => $("#targets").open && fillTabs().catch(() => {}));
// A click beside it closes it, like a menu.
$("#targets").onclick = (e) => e.target === e.currentTarget && e.currentTarget.close();

// ---------- Questions while it is still going on ----------

async function askLive(question, title = question) {
  const reply = make("p", { className: "quiet studying" }, "Reading what was said so far");
  $("#live-answers").prepend(make("div", {}, make("h3", {}, title), reply));
  try {
    const { answer } = await ask("askLive", { question });
    reply.className = "";
    reply.textContent = answer;
  } catch (error) {
    reply.className = "taken";
    reply.textContent = error.message;
  }
}
$("#catch-up").onsubmit = (e) => {
  e.preventDefault();
  const question = $("#live-question").value.trim();
  if (!question) return;
  $("#live-question").value = "";
  busyButton($("#catch-up button"), () => askLive(question));
};
$("#missed").onclick = (e) => busyButton(e.target, () => askLive("What was said in the last ten minutes? Start with what matters most.", "What did I miss?"));

function showLive(next) {
  const before = live;
  live = next;
  liveAt = performance.now();
  document.body.dataset.phase = live.phase;
  const active = live.phase !== "idle";
  const writing = !active && live.busy && $("#lines").childElementCount + before.elapsed > 0 && live.elapsed > 0;
  $("#record-title").textContent = live.video && (active || writing) ? live.video.title
    : active ? (live.make === "video" ? "Recording the video" : "Listening") : writing ? "Writing your notes" : IDLE[kindNow()][0];
  $("#record-sub").textContent = writing && live.video ? "Writing your notes"
    : active && live.video ? live.video.author || "Notes are filed under this video"
    : active && live.make === "video" ? "It is filed in the library when you finish"
    : active ? (kindNow() === "meeting" ? "Filed under Meetings" : "No video title yet, so this is filed by date")
    : writing ? "The last words are still being written down"
    : WITH_VIDEO[makeNow()] ?? IDLE[kindNow()][1];
  const notes = live.make !== "video";
  $("#save").hidden = $("#mark-moment").hidden = $(".legend").hidden = !notes;
  $("#waiting").textContent = notes
    ? "The first lines appear after about 20 seconds of speech. You can close this window, recording goes on in the tray."
    : "You can close this window, recording goes on in the tray.";
  $("#microphone").hidden = live.microphone === null;
  $("#microphone").textContent = live.microphone ? "Turn microphone off" : "Turn microphone on";
  $("#catch-up").hidden = !notes || !canStudy() || !$("#lines .line");
  $("#choose").hidden = active;
  $("#shot-name").textContent = active && live.bytes ? `${target.name}, ${sizeOf(live.bytes)} so far` : target.name;
  // The window that was recorded may be gone.
  if (!active && before.phase !== "idle" && live.make !== "notes") loadTargets().then(showShot, fail);
  else if (active !== (before.phase !== "idle") || document.body.dataset.make !== makeNow()) showShot();
  $("#pause").textContent = live.phase === "paused" ? "Resume" : "Pause";
  if (live.phase === "paused" && before.phase === "recording") voice.relax();
  if (!live.busy) $("#save").textContent = "Save now";
  $("#start").disabled = active;
  $("#timer").hidden = !active;
  $("#recent").hidden = active || !$("#recent .note");
  $$("[data-setting=auto_record]").forEach((i) => (i.closest("label").hidden = active && live.elapsed > 0 && !i.checked));
  if (active !== (before.phase !== "idle") && !$("#record").hidden) $("main").scrollTo({ top: 0, behavior: calm.matches ? "instant" : "smooth" });
  if (active && before.phase === "idle") {
    $("#saved").hidden = true;
    // The start button is gone, so the keyboard moves on to what replaced it.
    if (document.activeElement === $("#start") || document.activeElement === document.body) $("#pause").focus({ focusVisible: false });
  }
  if (!live.problem && ownProblem) return tick();
  ownProblem = false;
  showProblem(live.problem);
  tick();
}

/** Only the digits that changed move. */
function showTime(node, time) {
  if (node.childElementCount !== time.length) {
    node.replaceChildren(...[...time].map((c) => make("span", {}, c)));
    return;
  }
  [...time].forEach((c, i) => {
    const digit = node.children[i];
    if (digit.textContent === c) return;
    digit.textContent = c;
    if (!isAway()) move(digit, [{ transform: "translateY(-35%)", opacity: 0 }, { transform: "none", opacity: 1 }], 200, { fill: "none" });
  });
}

function tick() {
  const running = live.phase === "recording" ? (performance.now() - liveAt) / 1000 : 0;
  const time = clock(live.elapsed + running);
  showTime($("#timer"), time);
  const now = $(".now");
  now.hidden = live.phase === "idle" || !$("#record").hidden;
  $(".now-state").textContent = live.phase === "paused" ? "Paused" : "Recording";
  $(".now-time").textContent = time;
}
setInterval(() => live.phase === "recording" && !document.hidden && tick(), 500);

/** A new note. The voice line runs on when only the video changed. */
function beginLecture(silent) {
  $("#lines").replaceChildren();
  $("#live-answers").replaceChildren();
  if (silent) voice.clear();
  counts = { alert: 0, definition: 0, formula: 0 };
  $$(".legend b").forEach((b) => (b.textContent = "0"));
  $("#waiting").hidden = false;
}

function addLines(lines) {
  if (!lines.length) return;
  $("#waiting").hidden = true;
  $("#catch-up").hidden = !canStudy() || live.phase === "idle";
  const list = $("#lines");
  // Many at once means the window was just opened, so there is nothing to act out.
  const animate = !calm.matches && lines.length < 12 && !outOfSight();
  const scroller = $("main");
  const following = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 160;
  let delay = 0;
  for (const { start, text, cues } of lines) {
    const kinds = kindsOf(cues);
    const line = lineOf(start, text, kinds);
    list.append(line);
    const words = text.split(/(?<=\s)/);
    // Long sentences are written faster, so a batch never keeps the reader waiting.
    const step = Math.min(24, 420 / words.length);
    if (animate) {
      $("p", line).replaceChildren(...words.map((w, i) => make("span", { className: "word", vars: { "--delay": `${delay + i * step}ms` } }, w)));
      delay += words.length * step;
    }
    const markAt = delay;
    setTimeout(() => {
      $("p", line).textContent = text;
      if (outOfSight()) line.dataset.late = "";
      else kinds.forEach((kind, i) => mark(line, kind, i * 200, animate));
      for (const kind of kinds) {
        counts[kind]++;
        const count = $(`.legend [data-kind=${kind}] b`);
        count.textContent = counts[kind];
        if (animate) {
          count.classList.remove("bump");
          void count.offsetWidth;
          count.classList.add("bump");
          voice.drop(kind);
        }
      }
    }, animate ? markAt + 280 : 0);
  }
  while (list.childElementCount > NEWEST) list.firstChild.remove();
  if (following) list.lastChild.scrollIntoView({ block: "nearest", behavior: animate ? "smooth" : "instant" });
}

/** Marks cannot be measured while the view is hidden, so they wait until it is shown. */
function drawLateMarks() {
  if (outOfSight()) return;
  for (const line of $$("#lines .line[data-late]")) {
    delete line.dataset.late;
    line.dataset.marked?.split(" ").forEach((kind) => mark(line, kind, 0, false));
  }
}

async function lectureSaved({ path, finished }) {
  $("#save").textContent = "Save now";
  if (!$("#notes").hidden) {
    showLibrary();
    if (openPath === path && !$("#reader .editor, #reader [contenteditable]")) openNote(path, { quiet: true });
  }
  loadRecent();
  if (!finished) return;
  $("#saved-study").textContent = "";
  $("#saved-title").textContent = path.split("/").at(-1).replace(/\.(md|mp4)$/, "");
  $("#saved-open").href = noteLink(path);
  $("#saved-open").textContent = path.endsWith(".mp4") ? "Watch it" : "Open the notes";
  if (live.phase !== "idle") return;
  // The page is wiped for the next recording.
  const old = $$("#lines .line");
  old.slice(0, -24).forEach((line) => line.remove());
  const seen = old.slice(-24);
  if (!calm.matches && !$("#record").hidden) {
    seen.forEach((line, i) => {
      line.style.setProperty("--delay", `${i * 22}ms`);
      line.classList.add("wiped");
    });
    await new Promise((done) => setTimeout(done, seen.length ? 560 + seen.length * 22 : 0));
  }
  seen.forEach((line) => line.remove());
  $("#saved").hidden = live.phase !== "idle";
  $("#saved").scrollIntoView({ block: "nearest", behavior: calm.matches ? "instant" : "smooth" });
}

// ---------- Notes ----------

/** A notice can also be about a page of the app, such as "#revise". */
const noteLink = (path) => (path.startsWith("#") ? path : `#notes/${encodeURIComponent(path)}`);
const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

function track(note, tickOf) {
  const spot = (seconds, kind) => {
    const node = tickOf(seconds, kind);
    node.dataset.kind = kind;
    node.style.setProperty("--at", Math.min(1, seconds / Math.max(1, note.length)));
    return node;
  };
  return make("div", { className: "track" },
    ...note.definitions.map((s) => spot(s, "definition")), ...note.callouts.map((s) => spot(s, "alert")));
}

const iconOf = (note) => note.video
  ? drawing("icon film", "0 0 18 18", "M2.5 4 H15.5 V14 H2.5 Z", "M7.5 7 L11 9 L7.5 11 Z")
  : drawing("icon", "0 0 18 18", "M4.5 2.5 H10.5 L13.5 5.5 V15.5 H4.5 Z", "M7 9 H11", "M7 12 H11");

function noteItem(note) {
  const date = new Date(note.modified * 1000).toLocaleDateString(undefined, { day: "numeric", month: "short" });
  const facts = [note.duration, note.bytes && sizeOf(note.bytes)].filter(Boolean).join(", ");
  return make("li", {}, make("a", { className: "note", href: noteLink(note.path), data: { path: note.path } }, iconOf(note),
    make("span", { className: "note-title" }, note.title, make("span", { className: "sr" }, note.video ? ", with video" : "")),
    make("span", { className: "note-meta" }, make("span", {}, facts), make("span", {}, date))));
}

async function loadRecent() {
  try {
    const notes = await ask("notes", { query: "" });
    $("#recent ul").replaceChildren(...notes.slice(0, 3).map(noteItem));
    $("#recent").hidden = live.phase !== "idle" || !notes.length;
  } catch (error) {
    fail(error);
  }
}

let librarySearch = 0;
let library = [];
async function showLibrary() {
  const mine = ++librarySearch;
  const box = $("#library");
  if (!box.childElementCount) box.replaceChildren(...[1, 2, 3].map(() => make("div", { className: "skeleton" })));
  const query = $("#search").value.trim();
  try {
    const notes = await ask("notes", { query });
    if (mine !== librarySearch) return;
    library = notes;
  } catch (error) {
    box.replaceChildren(make("p", { className: "empty" }, error.message));
    return;
  }
  drawShelf();
}

/** Documents and videos have a shelf each. A recording with both stands on both, and opens at that page. */
let shelf = "notes";
const onShelf = (note, kind = shelf) => Boolean(kind === "video" ? note.video : note.note);
function drawShelf() {
  const box = $("#library");
  const query = $("#search").value.trim();
  for (const input of $$("#shelves input")) {
    input.checked = input.value === shelf;
    $("small", input.parentElement).textContent = library.filter((n) => onShelf(n, input.value)).length;
  }
  const shown = library.filter((n) => onShelf(n));
  if (shown.length) box.replaceChildren(make("ul", {}, folderItem(tree(shown), Boolean(query))));
  else if (query) box.replaceChildren(make("p", { className: "empty" }, `Nothing here mentions "${query}".`));
  else {
    const text = shelf === "video" ? "Choose “Notes and video” or “Only video” before you record, and the videos will be filed here." : "Your notes will be filed here, in a folder for each channel.";
    box.replaceChildren(make("div", { className: "empty" }, make("p", {}, text), make("a", { className: "button", href: "#record" }, "Record one")));
  }
  markOpenNote();
  showFoldButton();
  showJobs();
  if (!openPath && $("#reader .home")) drawHome();
}
$("#shelves").onchange = (e) => {
  shelf = e.target.value;
  drawShelf();
};

/** Groups the notes into the folders they are stored in. */
function tree(notes) {
  const root = { name: settings?.config.output_dir.split(/[\\/]/).at(-1) ?? "Notes", path: "", folders: new Map(), notes: [], count: 0 };
  for (const note of notes) {
    let place = root;
    root.count++;
    for (const name of note.folder.split("/").filter(Boolean)) {
      if (!place.folders.has(name)) {
        place.folders.set(name, { name, path: `${place.path}/${name}`, folders: new Map(), notes: [], count: 0 });
      }
      place = place.folders.get(name);
      place.count++;
    }
    place.notes.push(note);
  }
  return root;
}

const closedFolders = new Set(JSON.parse(localStorage.getItem("closedFolders") ?? "[]"));

function folderItem(folder, searching) {
  const inside = make("ul", {},
    ...[...folder.folders.values()].sort((a, b) => byName.compare(a.name, b.name)).map((f) => folderItem(f, searching)),
    // Course order: "Lecture 2" comes before "Lecture 10".
    ...folder.notes.sort((a, b) => byName.compare(a.title, b.title)).map(noteItem));
  const button = make("button", { className: "folder", data: { folder: folder.path } },
    drawing("", "0 0 18 18", "M6 3 L13 9 L6 15"), make("span", {}, folder.name), make("small", {}, String(folder.count)));
  const isOpen = searching || !closedFolders.has(folder.path);
  button.setAttribute("aria-expanded", isOpen);
  inside.hidden = !isOpen;
  button.onclick = () => setFolder(button, button.getAttribute("aria-expanded") !== "true");
  return make("li", {}, button, inside);
}

async function setFolder(button, open) {
  const inside = button.nextElementSibling;
  button.setAttribute("aria-expanded", open);
  closedFolders[open ? "delete" : "add"](button.dataset.folder);
  localStorage.setItem("closedFolders", JSON.stringify([...closedFolders]));
  showFoldButton();
  if (open) {
    inside.hidden = false;
    // The first few drop in one after another, and the rest come with the last of them.
    [...inside.children].forEach((item, i) =>
      move(item, [{ opacity: 0, transform: "translateY(-10px)" }, { opacity: 1, transform: "none" }], 220, { delay: Math.min(i, 6) * 28, fill: "backwards" }));
  } else {
    await move(inside, [{ opacity: 1 }, { opacity: 0, transform: "translateY(-8px)" }], 120, { fill: "none" });
    // It may have been opened again in the meantime.
    inside.hidden = button.getAttribute("aria-expanded") !== "true";
  }
}

const channelButtons = () => $$("#library .folder").filter((b) => b.dataset.folder);
function showFoldButton() {
  const anyOpen = channelButtons().some((b) => b.getAttribute("aria-expanded") === "true");
  $("#fold").textContent = anyOpen ? "Close all folders" : "Open all folders";
}
$("#fold").onclick = () => {
  const open = $("#fold").textContent === "Open all folders";
  channelButtons().forEach((b) => (b.getAttribute("aria-expanded") === "true") !== open && setFolder(b, open));
};
$("#browse").onclick = (e) => busyButton(e.target, () => ask("openFolder"));

let openPath = null;
function markOpenNote() {
  if (openPath) $("#home").removeAttribute("aria-current");
  else $("#home").setAttribute("aria-current", "page");
  for (const link of $$("#library .note")) {
    if (link.dataset.path === openPath) link.setAttribute("aria-current", "true");
    else link.removeAttribute("aria-current");
  }
}

let typing;
$("#search").oninput = () => {
  clearTimeout(typing);
  typing = setTimeout(showLibrary, 160);
};

/** The note on screen: its path, text, and earlier texts to go back to. */
let note = null;

// Each part of a recording has a page of its own, and only one is on screen.
const PAGES = { notes: "Notes", video: "Video", original: "Original", transcript: "Transcript", documents: "AI documents", ask: "Ask", marks: "My marks" };
let page = "notes";

const sheet = (name, ...children) => make("section", { className: "page", id: `page-${name}`, role: "tabpanel", "aria-labelledby": `tab-${name}`, data: { page: name } }, ...children);

function showPage(name) {
  const pages = $$("#reader .page");
  page = (pages.find((p) => p.dataset.page === name) ?? pages[0]).dataset.page;
  for (const p of pages) p.hidden = p.dataset.page !== page;
  for (const tab of $$("#reader [role=tab]")) {
    tab.setAttribute("aria-selected", tab.dataset.page === page);
    tab.tabIndex = tab.dataset.page === page ? 0 : -1;
  }
  // Nobody could stop a video that plays on a page out of sight.
  if (page !== "video") $("#reader video")?.pause();
  redrawMarks($(`#page-${page}`));
  pageShown();
}

/** The names of the pages, and what helps to read them. */
function readingBar(names) {
  const tabs = make("div", { className: "pages", role: "tablist", "aria-label": "Parts of this recording", hidden: names.length < 2 }, ...names.map((name) =>
    make("button", { type: "button", role: "tab", id: `tab-${name}`, "aria-controls": `page-${name}`, data: { page: name }, onclick: () => showPage(name) }, note?.paged && name === "transcript" ? "Text" : PAGES[name])));
  tabs.onkeydown = (e) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    showPage(names[(names.indexOf(page) + step + names.length) % names.length]);
    $(`#tab-${page}`).focus();
  };
  const label = () => ($("#notes").hasAttribute("data-wide") ? "Show the folders" : "Hide the folders");
  const wide = iconButton("list", label(), () => {
    localStorage.setItem("wide", $("#notes").toggleAttribute("data-wide") ? "yes" : "");
    wide.title = label();
    wide.setAttribute("aria-label", label());
    redrawMarks($("#reader"));
  }, { className: "icon-button wide" });
  return make("div", { className: "reading-bar" }, tabs, make("div", { className: "buttons" }, ...readingTools(), wide),
    make("div", { className: "read-so-far", "aria-hidden": "true" }));
}
$("#notes").toggleAttribute("data-wide", localStorage.getItem("wide") === "yes");

/** The headings beside the notes. The one being read is marked. */
function outline(doc, scroller) {
  const headings = $$("h2, h3", doc);
  const links = headings.map((h) => make("button", { type: "button", className: h.tagName === "H3" ? "inner" : "", onclick: () =>
    h.scrollIntoView({ block: "start", behavior: calm.matches ? "instant" : "smooth" }) }, h.dataset.name ?? h.textContent));
  const follow = () => {
    const top = scroller.getBoundingClientRect().top + 60;
    // At the end the last headings cannot reach the top any more.
    const atEnd = scroller.scrollTop > 0 && scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 4;
    const now = atEnd ? headings.length - 1 : Math.max(0, headings.findLastIndex((h) => h.getBoundingClientRect().top <= top));
    links.forEach((l, i) => (i === now ? l.setAttribute("aria-current", "true") : l.removeAttribute("aria-current")));
  };
  scroller.addEventListener("scroll", follow, { passive: true });
  links[0]?.setAttribute("aria-current", "true");
  return make("nav", { className: "outline", "aria-label": "On this page", hidden: headings.length < 2 }, make("h2", {}, "On this page"), ...links);
}

/** `quiet` shows a changed note again without moving anything the reader is looking at. */
async function openNote(path, { quiet = false } = {}) {
  openPath = path;
  $("#notes").toggleAttribute("data-reading", Boolean(path));
  markOpenNote();
  const reader = $("#reader");
  stopAloud();
  if (!path) {
    note = null;
    return showHome();
  }
  let found;
  try {
    found = await ask("note", { path });
  } catch (error) {
    if (openPath !== path) return;
    reader.classList.remove("paged");
    reader.replaceChildren(make("p", { className: "empty" }, error.message));
    return;
  }
  if (openPath !== path) return;
  note = { ...found, path, paged: /^- \*\*Length:\*\* /m.test(found.text), undo: note?.path === path ? note.undo : [] };
  const draft = readDraft(path);
  if (draft && !quiet) return openEditor(draft);
  const filed = library.find((n) => n.path === path);
  if (filed && !onShelf(filed)) {
    shelf = shelf === "video" ? "notes" : "video";
    drawShelf();
  }

  const order = $$("#library .note").map((a) => a.dataset.path);
  const forward = order.indexOf(path) >= order.indexOf(openNote.shown) ? 1 : -1;
  openNote.shown = path;
  const tops = new Map($$(".page", reader).map((page) => [page.dataset.page, page.scrollTop]));
  const playing = $("video", reader);
  const kept = quiet ? $$("#page-documents, #page-ask", reader) : [];
  reader.classList.toggle("still", quiet);
  reader.classList.add("paged");
  reader.replaceChildren(...renderNote(path, note));
  // A changed line must not stop the video or take away what the AI wrote.
  if (quiet && playing) $("video", reader)?.replaceWith(playing);
  for (const old of kept) $(`#${old.id}`)?.replaceWith(old);
  if (!quiet) page = shelf;
  drawDocuments(!kept.length);
  showMyMarks();
  showPage(page);
  showJobs();
  if (quiet) $$(".page", reader).forEach((p) => (p.scrollTop = tops.get(p.dataset.page) ?? 0));
  else goOnReading();
  if (!quiet) move(reader, [{ opacity: 0, transform: `translateX(${forward * 28}px)` }, { opacity: 1, transform: "none" }], 260, { fill: "none" });
  // Marks are drawn when their line first comes into view.
  const seen = new IntersectionObserver((entries) => {
    let i = 0;
    for (const { isIntersecting, target } of entries) {
      if (!isIntersecting) continue;
      seen.unobserve(target);
      target.dataset.marked.split(" ").forEach((kind) => mark(target, kind, 120 + 90 * i++, !quiet && !calm.matches));
    }
  }, { root: reader, rootMargin: "0px 0px -8% 0px" });
  $$(".line[data-marked]", reader).forEach((line) => seen.observe(line));
}

/** Saves a new text for the open note and shows it. The old one can be brought back. */
async function saveNote(text, { undoing = false } = {}) {
  const { path, text: base } = note;
  try {
    await ask("saveNote", { path, base, text });
    if (!undoing) note.undo.push(base);
  } finally {
    // Also after a refusal, to show what the note has become.
    if (note?.path === path) await openNote(path, { quiet: true });
  }
  showLibrary();
}
const undo = () => note?.undo.length && saveNote(note.undo.pop(), { undoing: true }).catch(fail);

/** Changes the rows of the Markdown and saves. */
const editRows = (change) => {
  const rows = note.text.split("\n");
  change(rows);
  return saveNote(rows.join("\n")).catch(fail);
};
const oneRow = (text) => text.replace(/\s+/g, " ").trim().replaceAll("<", "&lt;");
/** The start of a line with a time, and with a box to tick if it is a task. */
const STAMPED = /^- (?:\[([ x])\] )?`\[([\d:]+|p\. \d+)\]` /;
const secondsOf = (stamp) => stamp.startsWith("p. ") ? Number(stamp.slice(3)) * 60 : stamp.split(":").reduce((t, p) => t * 60 + Number(p), 0);

/** Copies a line to the important ones, in time order. */
function markImportant(rows, row) {
  let at = rows.findIndex((l) => l.startsWith("## ") && l.includes("Callouts"));
  if (at < 0) {
    at = rows.findIndex((l) => l.startsWith("## "));
    if (at < 0) at = rows.length;
    rows.splice(at, 0, "## ⚡ High-Priority Interview & Exam Callouts", "");
    if (row >= at) row += 2;
  }
  const line = rows[row].replace(/^- \[[ x]\] /, "- ");
  if (rows[at + 1]?.trim() === "_None found._") rows.splice(at + 1, 1);
  const time = secondsOf(STAMPED.exec(line)[2]);
  let to = at + 1;
  while (STAMPED.test(rows[to] ?? "") && secondsOf(STAMPED.exec(rows[to])[2]) <= time) {
    if (rows[to] === line) return;
    to++;
  }
  rows.splice(to, 0, line);
}

function editLine(line) {
  const text = $("p", line);
  const row = Number(line.dataset.row);
  // The Markdown, so that bold and code survive.
  const before = note.text.split("\n")[row].replace(STAMPED, "").replaceAll("&lt;", "<");
  text.textContent = before;
  $$(".mark, .edit-tools", line).forEach((n) => n.remove());
  text.contentEditable = "plaintext-only";
  text.focus();
  getSelection().selectAllChildren(text);
  getSelection().collapseToEnd();
  let done = false;
  const finish = (keep) => {
    if (done) return;
    done = true;
    text.removeAttribute("contenteditable");
    const now = oneRow(text.textContent);
    if (!keep || !now || now === oneRow(before)) return openNote(note.path, { quiet: true });
    editRows((rows) => (rows[row] = STAMPED.exec(rows[row])[0] + now));
  };
  text.onblur = () => finish(true);
  text.onkeydown = (e) => {
    if (e.key !== "Enter" && e.key !== "Escape") return;
    e.preventDefault();
    e.stopPropagation();
    finish(e.key === "Enter");
  };
}

/** One set of buttons that follows the pointer from line to line. */
$("#reader").addEventListener("pointerover", (e) => {
  const line = e.target.closest(".line[data-row]");
  if (!line || $(".edit-tools", line) || $("#reader [contenteditable]")) return;
  $("#reader .edit-tools")?.remove();
  const row = Number(line.dataset.row);
  const important = (line.dataset.marked ?? "").includes("alert");
  const tool = (label, work) => {
    const b = make("button", {}, label);
    b.onclick = work;
    return b;
  };
  const erase = async () => {
    line.style.setProperty("--delay", "0ms");
    if (!calm.matches) await move(line, [{ clipPath: SHOWN }, { clipPath: HIDDEN_LEFT }], 260);
    editRows((rows) => rows.splice(row, 1));
  };
  line.append(make("div", { className: "edit-tools" },
    tool("Edit", () => editLine(line)),
    important ? tool("Not important", erase) : tool("Important", () => editRows((rows) => markImportant(rows, row))),
    tool("Remove", erase)));
});
$("#reader").addEventListener("pointerleave", () => $("#reader .edit-tools")?.remove());

// Unsaved text survives a change of page, closing the window and a crash.
const draftKey = (path) => `draft:${path}`;
const readDraft = (path) => JSON.parse(localStorage.getItem(draftKey(path)) ?? "null");

/** The whole note as Markdown. */
function openEditor(draft) {
  const { path } = note;
  let base = draft?.base ?? note.text;
  const area = make("textarea", { value: draft?.text ?? note.text, spellcheck: true, "aria-label": "The note as Markdown" });
  const state = make("span", { className: "quiet", role: "status" }, draft ? "Your unsaved text is back" : "");
  const save = make("button", { className: "primary" }, "Save");
  const cancel = make("button", {}, "Discard changes");
  const leave = () => {
    localStorage.removeItem(draftKey(path));
    openNote(path, { quiet: false });
  };
  area.oninput = () => {
    localStorage.setItem(draftKey(path), JSON.stringify({ base, text: area.value }));
    state.textContent = "Not saved yet";
  };
  save.onclick = async () => {
    save.disabled = true;
    try {
      await ask("saveNote", { path, base, text: area.value });
      note.undo.push(base);
      leave();
      showLibrary();
    } catch (error) {
      state.textContent = error.message;
      // Saving again is then a decision to replace that other change.
      base = (await ask("note", { path }).catch(() => ({ text: base }))).text;
      save.textContent = "Save mine anyway";
    } finally {
      save.disabled = false;
    }
  };
  cancel.onclick = leave;
  area.onkeydown = (e) => {
    if (e.ctrlKey && e.key.toLowerCase() === "s") {
      e.preventDefault();
      save.click();
    }
  };
  $("#reader").classList.remove("still", "paged");
  $("#reader").replaceChildren(make("div", { className: "editor" }, make("div", { className: "buttons" }, save, cancel, state), area));
  area.focus();
  area.setSelectionRange(0, 0);
  area.scrollTop = 0;
}

/** A form in a window of its own. The last child is the button that does it. */
function panel(title, ...children) {
  const dialog = $("#panel");
  const go = children.pop();
  const form = make("form", {}, make("h2", { id: "panel-title" }, title), ...children, make("div", { className: "buttons" }, go, button("Cancel", () => dialog.close())));
  form.onsubmit = (e) => e.preventDefault();
  dialog.replaceChildren(form);
  dialog.showModal();
  move(dialog, [{ opacity: 0, transform: "translateY(16px)" }, { opacity: 1, transform: "none" }], 240, { fill: "none" });
  return form;
}
const closePanel = () => $("#panel").close();
// A handler that returns false would cancel the click, and with it the button that sends the form.
$("#panel").onclick = (e) => {
  if (e.target === e.currentTarget) closePanel();
};

function rewritePanel() {
  const { path, edited } = note;
  const how = select({
    exam: "With AI, for an exam", meeting: "With AI, as meeting minutes", summary: "With AI, as a summary",
    0.15: "Without AI, only the main lines", 0.27: "Without AI, a good overview", 0.45: "Without AI, most of it",
  });
  const go = make("button", { className: "primary" }, "Write them");
  const form = panel("Write the notes again", make("label", {}, "How to write them, from the transcript", how),
    make("p", { className: "quiet", hidden: !edited }, "Notes without AI replace your edits, and Undo brings them back. Notes with AI go into a new file."), go);
  form.onsubmit = (e) => {
    e.preventDefault();
    if (how.value in IDLE) return closePanel(), studyNote(path, how.value);
    busyButton(go, async () => {
      const before = note.text;
      await ask("rewriteNote", { path, ratio: Number(how.value) });
      closePanel();
      note.undo.push(before);
      await openNote(path);
      showLibrary();
    });
  };
}

/** Questions are answered from the transcript, and each answer leads to the place it comes from. */
function askPage(path) {
  const question = make("input", { placeholder: note.paged ? "What does it say about…" : "What was said about…" });
  const go = make("button", { className: "primary" }, "Ask");
  const place = make("div", { className: "result", "aria-live": "polite" }, make("p", { className: "quiet" }, note.paged ? "The answer comes from the text, with its pages." : "The answer comes from what was said, with the times where it was said."));
  const form = make("form", { className: "wish" }, make("label", {}, note.paged ? "Ask about this document" : "Ask about this recording", question), go);
  form.onsubmit = (e) => {
    e.preventDefault();
    if (!canStudy()) return (location.hash = "#ai");
    const text = question.value.trim();
    if (!text) return question.focus();
    busyButton(go, async () => {
      const reply = make("p", { className: "quiet studying" }, note.paged ? "Looking through the document" : "Looking through the transcript");
      place.replaceChildren(make("h2", {}, text), reply);
      try {
        const { answer, starts } = await ask("askNote", { path, question: text });
        question.value = "";
        reply.className = "";
        reply.textContent = answer;
        reply.after(make("div", { className: "buttons small" }, ...starts.map((at) => button(placeName(at), () => showInTranscript(at)))));
      } catch (error) {
        reply.className = "taken";
        reply.textContent = error.message;
      }
    });
  };
  return sheet("ask", make("div", { className: "sheet asking" }, form, place));
}

/** Plays the video from there, on its own page. */
function playFrom(seconds) {
  const video = $("#reader video");
  if (!video) return;
  showPage("video");
  video.currentTime = seconds;
  video.play().catch(() => {});
}

/** The pages of a PDF as they look. Each is drawn when it comes near. */
function originalPage(path) {
  const place = make("div", { className: "leaves" }, make("p", { className: "quiet" }, "Opening the document"));
  ask("pages", { path }).then((shapes) => place.replaceChildren(...shapes.map((shape, i) =>
    make("figure", { className: "leaf", vars: { "--shape": 1 / shape } },
      make("img", { loading: "lazy", alt: `Page ${i + 1}`, src: `/page/${i + 1}/${encodeURIComponent(path)}` }), make("figcaption", {}, `${i + 1} of ${shapes.length}`)))))
    .catch((error) => place.replaceChildren(make("p", { className: "taken" }, error.message)));
  return sheet("original", place);
}

function showOriginal(number) {
  showPage("original");
  $$("#page-original .leaf")[number - 1]?.scrollIntoView({ block: "start", behavior: calm.matches ? "instant" : "smooth" });
}

/** Points at a line, on whichever page it is. */
function pointAt(line) {
  if (!line) return;
  showPage(line.closest(".page").dataset.page);
  line.scrollIntoView({ block: "center", behavior: calm.matches ? "instant" : "smooth" });
  line.classList.remove("found");
  void line.offsetWidth;
  line.classList.add("found");
}

/** Plays the video there, shows the page of the document, or else opens the transcript at the last line that starts by then. */
function showInTranscript(seconds) {
  if (note.video) return playFrom(seconds);
  if (note.original === "pdf") return showOriginal(pageOf(seconds));
  const lines = $$("#page-transcript .line");
  pointAt(lines.findLast((l) => Number(l.dataset.at) <= seconds) ?? lines[0]);
}

function exportMenu() {
  const { path } = note;
  const save = (label, form) => button(label, async () => (await ask("exportNote", { path, form })) && say("Saved"));
  return menu("Export",
    ["Share", button("Print or save as PDF", printNote), button("Copy for Word or email", async () => {
      await copyFormatted();
      say("Copied, now paste it");
    })],
    ["Save as", save("Flashcards for Anki or Excel", "cards"), save("Subtitles", "srt"), save("Markdown", "md")],
    ["Open", button("In another program", () => ask("openNote", { path }))]);
}

/** The note without the transcript and the app's own buttons, as formatted text. */
async function copyFormatted() {
  const page = make("div", {}, ...$$("#reader h1, #reader .facts, #page-notes .sheet").map((part) => part.cloneNode(true)));
  $$(".mark, .edit-tools, .writing", page).forEach((n) => n.remove());
  $$("details", page).forEach((d) => d.replaceWith(...[...d.children].map((c) => make(c.tagName === "SUMMARY" ? "h4" : "p", {}, c.textContent))));
  $$("time", page).forEach((t) => t.replaceWith(`${t.textContent} `));
  $$(".track", page).forEach((t) => t.remove());
  $$("button", page).forEach((b) => b.replaceWith(b.textContent));
  $$("input", page).forEach((i) => i.replaceWith(i.checked ? "Done: " : ""));
  $$("li p", page).forEach((p) => p.replaceWith(...p.childNodes));
  $$("*", page).forEach((n) => [...n.attributes].forEach((a) => n.removeAttribute(a.name)));
  await navigator.clipboard.write([new ClipboardItem({
    "text/html": new Blob([page.innerHTML], { type: "text/html" }),
    "text/plain": new Blob([page.innerText], { type: "text/plain" }),
  })]);
}

/** Everything that was missed is written in the background, one after the other. */
function showWaiting(left) {
  const box = $("#background");
  box.hidden = !left;
  $("span", box).textContent = `Writing in the background, ${left} ${left === 1 ? "recording" : "recordings"} left`;
}
const canStudy = () => Boolean(settings?.canWrite);

/** `style` is for a note that is taken for another kind of recording. */
async function studyNote(path, style = null) {
  if (!canStudy()) return (location.hash = "#ai");
  const before = note.text;
  // Something else may be written right now, and then this one is next.
  startJob(path, "notes", { queued: true });
  try {
    const to = await ask("studyNote", { path, style });
    if (openPath !== path) return;
    if (to !== path) return location.replace(noteLink(to));
    note.undo.push(before);
    await openNote(path);
    say("The notes are written");
  } catch (error) {
    fail(error);
  } finally {
    endJob(path, "notes");
  }
}

function studyButton(path, exam) {
  const label = exam ? "Write again" : "Write with AI";
  return make("button", { type: "button", className: exam ? "study" : "study primary", data: { label }, title: "Has the AI write these notes from the transcript", onclick: () => studyNote(path) }, make("span", {}, label));
}

/** Markdown that a model or the user wrote freely, as nodes. */
function prose(text) {
  const inline = (s) => s.replaceAll("&lt;", "<").split(/(`[^`]+`|\*\*[^*]+\*\*)/).filter(Boolean).map((part) =>
    part[0] === "`" ? make("code", {}, part.slice(1, -1)) : part.startsWith("**") ? make("strong", {}, part.slice(2, -2)) : part);
  const out = [];
  let open = null;
  for (const raw of text.split("\n")) {
    const row = raw.trim();
    const heading = /^(#{1,6}) (.*)$/.exec(row);
    const item = /^(?:([-*+])|\d+[.)]) (.*)$/.exec(row);
    const cells = /^\|(.*)\|$/.exec(row);
    if (!row || /^([-*_])\1{2,}$/.test(row)) open = null;
    else if (heading) {
      open = null;
      out.push(make(heading[1].length < 3 ? "h2" : "h3", {}, ...inline(heading[2])));
    } else if (item) {
      const tag = item[1] ? "UL" : "OL";
      if (open?.tagName !== tag) out.push((open = make(tag, { className: item[1] ? "points" : "steps" })));
      // Boxes to tick make no sense in a text that is not saved.
      open.append(make("li", { className: /^\s{2,}/.test(raw) ? "inner" : "" }, ...inline(item[2].replace(/^\[[ xX]\] /, ""))));
    } else if (cells) {
      if (/^[\s:|-]+$/.test(cells[1])) continue;
      const first = open?.tagName !== "TABLE";
      if (first) out.push((open = make("table")));
      open.append(make("tr", {}, ...cells[1].split("|").map((c) => make(first ? "th" : "td", {}, ...inline(c.trim())))));
    } else if (open?.tagName === "P") open.append(" ", ...inline(row.replace(/^> /, "")));
    else out.push((open = make("p", {}, ...inline(row.replace(/^> /, "")))));
  }
  return out;
}

const LANGUAGES = ["Hindi", "Hinglish", "English", "Bengali", "Tamil", "Telugu", "Marathi", "Gujarati", "Kannada", "Malayalam", "Punjabi", "Urdu", "Spanish", "French", "German", "Portuguese", "Arabic", "Chinese", "Japanese"];

/** What a model can make from a note. The first ones are written without being asked for. */
const DOCUMENTS = {
  sheet: ["Cheat sheet", "Facts, formulas and steps to look up, on one page."],
  simple: ["Explained simply", "The subject from the beginning, in plain words."],
  quiz: ["Quiz", "Questions that show whether you understood it."],
  email: ["Follow-up email", "What was decided and who does what, ready to send."],
  article: ["Article", "Flowing text for somebody who was not there."],
  translate: ["Translation", "The notes in another language."],
  own: ["Your own wish", "Say what you want, and it is written from the notes."],
};
/** Why the last try failed, by path and name. */
const failed = new Map();
let shownDocument = "sheet";

/** The background helper started one, or is done with it. */
async function showMaking(path, name, on, job) {
  if (on) startJob(path, name, job);
  else endJob(path, name);
  if (path !== openPath || !note) return;
  if (!on) {
    const { documents } = await ask("note", { path }).catch(() => note);
    if (path !== openPath || !note) return;
    note.documents = documents;
  }
  drawDocuments(name === shownDocument);
}

async function makeDocument(name, wish = "") {
  if (!canStudy()) return (location.hash = "#ai");
  const { path } = note;
  const key = jobKey(path, name);
  if (jobs.has(key)) return;
  startJob(path, name);
  failed.delete(key);
  drawDocuments(true);
  try {
    const made = await ask("makeDocument", { path, name, wish });
    if (note?.path === path) note.documents[name] = made;
  } catch (error) {
    failed.set(key, error.message);
  } finally {
    endJob(path, name);
    if (note?.path === path) drawDocuments(name === shownDocument);
  }
}

/** The list on the left, and with `all` also the document beside it. */
function drawDocuments(all) {
  const place = $("#page-documents");
  if (!place) return;
  const { path, documents } = note;
  for (const b of $$(".kinds button", place)) {
    const { name } = b.dataset;
    b.setAttribute("aria-pressed", name === shownDocument);
    $("small", b).textContent = jobs.has(jobKey(path, name)) ? "Writing" : documents[name] ? "Ready" : "Not written yet";
  }
  if (!all) return;
  const name = shownDocument;
  const [title, about] = DOCUMENTS[name];
  const key = jobKey(path, name);
  const made = documents[name];
  const work = jobs.has(key);

  // A translation needs a language, and an own wish the wish.
  const field = name === "translate" ? select(Object.fromEntries(LANGUAGES.map((l) => [l, l])), made?.wish || "Hindi")
    : name === "own" ? make("input", { value: made?.wish ?? "", placeholder: "Compare the two methods in a table" }) : null;
  const go = button(made ? "Write again" : "Write it", () => (field && !field.value.trim() ? field.focus() : makeDocument(name, field?.value ?? "")), { className: made ? "" : "primary", disabled: work });
  const label = field && make("label", {}, name === "translate" ? "Language" : "What to write", field);
  const tools = made && !work ? [go] : work ? [] : [go];
  if (made?.text) {
    tools.push(button("Copy", async () => {
      await navigator.clipboard.writeText(made.text);
      say("Copied");
    }), button("Save as a document", async () => {
      const recording = $("#reader h1").textContent;
      await ask("addNote", { path, title: `${recording}: ${name === "translate" ? made.wish : title.toLowerCase()}`, text: made.text });
      showLibrary();
      say("Saved in the same folder");
    }));
  }
  const text = make("div", { className: "prose" });
  const body = work ? [meter(key), make("p", { className: "quiet" }, "You can go on with something else. The bell tells you when it is ready.")]
    : failed.has(key) ? [make("p", { className: "taken" }, failed.get(key))]
    : made ? [text] : [make("p", { className: "quiet" }, about)];
  if (made?.questions && !work) playQuiz(text, made.questions);
  else if (made && !work) text.append(...prose(made.text));
  $(".result", place).replaceChildren(
    make("div", { className: "result-head" }, make("div", {}, make("h2", {}, title), make("small", {}, made && !work ? `Written by ${made.model}` : "")),
      make("form", { className: "wish", onsubmit: (e) => (e.preventDefault(), go.click()) }, ...(label && !work ? [label] : []), ...tools)),
    ...body);
}

function documentsPage() {
  const kinds = Object.entries(DOCUMENTS).map(([name, [title]]) => button(title, () => {
    shownDocument = name;
    drawDocuments(true);
  }, { data: { name } }));
  kinds.forEach((b) => b.append(make("small", {})));
  if (!note.documents[shownDocument]) shownDocument = Object.keys(DOCUMENTS).find((name) => note.documents[name]) ?? "sheet";
  return sheet("documents", make("div", { className: "side-by-side papers" }, make("nav", { className: "kinds", "aria-label": "Documents" }, ...kinds), make("div", { className: "result", "aria-live": "polite" })));
}

/** One question after the other. The first try counts. */
function playQuiz(place, questions) {
  let at = 0;
  let right = 0;
  const show = () => {
    if (at === questions.length) {
      place.replaceChildren(make("div", {}, make("h3", {}, `${right} of ${questions.length} right`),
        make("p", { className: "quiet" }, right === questions.length ? "You know this one." : "Read the parts you missed, then try again."),
        make("div", { className: "buttons small" }, button("Once more", () => playQuiz(place, questions)))));
      return;
    }
    const { question, options, answer, why } = questions[at];
    const next = button(at + 1 < questions.length ? "Next question" : "See the result", () => (at++, show()), { className: "primary", hidden: true });
    const verdict = make("p", { role: "status" });
    // Models like to put the right one in the same place.
    const mixed = options.map((text, n) => ({ text, n, key: Math.random() })).sort((a, b) => a.key - b.key);
    const buttons = mixed.map(({ text, n }) => {
      const b = make("button", { type: "button", className: "option" }, text);
      b.onclick = () => {
        right += n === answer;
        buttons.forEach((other, i) => {
          other.disabled = true;
          if (mixed[i].n === answer) other.dataset.verdict = "right";
        });
        if (n !== answer) b.dataset.verdict = "wrong";
        verdict.textContent = `${n === answer ? "Right." : `Not quite. It is: ${options[answer]}.`} ${why}`;
        next.hidden = false;
        next.focus();
      };
      return b;
    });
    place.replaceChildren(make("div", {}, make("h3", {}, question), make("small", {}, `Question ${at + 1} of ${questions.length}`),
      make("div", { className: "options" }, ...buttons), verdict, next));
  };
  show();
}

/** What the list of all recordings shows, and in which order. */
let homeOnly = "all";
let homeOrder = { by: "date", down: true };
const COLUMNS = {
  name: ["Name", (n) => n.title],
  folder: ["Folder", (n) => n.folder || "No folder"],
  what: ["What there is", (n) => [n.note && (n.exam ? "AI notes" : "Notes"), n.video && "Video", n.marks && `${n.marks} ${n.marks === 1 ? "mark" : "marks"}`].filter(Boolean).join(", ")],
  length: ["Length", (n) => n.duration, (n) => n.length],
  date: ["Date", (n) => new Date(n.modified * 1000).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" }), (n) => n.modified],
};
const FILTERS = { all: ["All", () => true], starred: ["Starred", (n) => n.starred], marks: ["With my marks", (n) => n.marks], video: ["With video", (n) => n.video] };

function drawHome() {
  const seconds = library.reduce((sum, n) => sum + (n.duration.includes("page") ? 0 : n.length), 0);
  const hours = seconds >= 3600 ? `${Math.floor(seconds / 3600)} h ${Math.round(seconds % 3600 / 60)} min` : `${Math.max(1, Math.round(seconds / 60))} min`;
  $(".home .lead").textContent = library.length ? `${library.length} ${library.length === 1 ? "recording" : "recordings"}, ${hours} of speech` : "Your recordings will be listed here.";
  drawGoOn($(".home .go-on"));

  const place = $("#reader .recordings");
  place.hidden = !library.length;
  const [, text, value = text] = COLUMNS[homeOrder.by];
  const shown = library.filter(FILTERS[homeOnly][1]).sort((a, b) => (homeOrder.down ? -1 : 1) * (typeof value(a) === "number" ? value(a) - value(b) : byName.compare(value(a), value(b))));
  $("thead", place).replaceChildren(make("tr", {}, make("th", { className: "star-column" }, make("span", { className: "sr" }, "Star")), ...Object.entries(COLUMNS).map(([by, [name]]) => {
    const sort = button(name, () => {
      homeOrder = { by, down: homeOrder.by === by ? !homeOrder.down : by === "date" || by === "length" };
      drawHome();
    }, { data: { by } });
    if (homeOrder.by === by) sort.append(glyph(homeOrder.down ? "down" : "up"));
    return make("th", { scope: "col", "aria-sort": homeOrder.by !== by ? "none" : homeOrder.down ? "descending" : "ascending" }, sort);
  })));
  $("tbody", place).replaceChildren(...shown.map((n) => make("tr", {}, make("td", { className: "star-column" }, n.note ? starButton(n.path) : ""),
    make("td", {}, make("a", { href: noteLink(n.path) }, iconOf(n), n.title)), ...["folder", "what", "length", "date"].map((c) => make("td", {}, COLUMNS[c][1](n))))));
  $(".nothing", place).hidden = shown.length > 0;
  for (const b of $$(".switch button", place)) b.setAttribute("aria-pressed", b.dataset.only === homeOnly);
}

/** What the reader shows while no note is open. */
function showHome() {
  const question = make("input", { placeholder: "When is the project due?" });
  const go = make("button", { className: "primary" }, "Ask");
  const answers = make("div", { className: "answers", "aria-live": "polite" });
  const form = make("form", { className: "wish" }, make("label", {}, "Ask all your notes at once", question), go);
  form.onsubmit = (e) => {
    e.preventDefault();
    const text = question.value.trim();
    if (!canStudy()) return (location.hash = "#ai");
    if (!text) return question.focus();
    busyButton(go, async () => {
      const reply = make("p", { className: "quiet studying" }, "Looking through your notes");
      answers.replaceChildren(make("div", {}, make("h3", {}, text), reply));
      question.value = "";
      try {
        const { answer, sources } = await ask("askAll", { question: text });
        reply.className = "";
        reply.textContent = answer;
        reply.after(make("div", { className: "buttons small" }, ...sources.map((s) => make("a", { className: "button", href: noteLink(s.path) }, s.title))));
      } catch (error) {
        reply.className = "taken";
        reply.textContent = error.message;
      }
    });
  };
  $("#reader").classList.remove("paged");
  $("#reader").replaceChildren(make("div", { className: "home" }, make("a", { className: "button back", href: "#notes" }, "All folders"),
    make("div", {}, make("h1", {}, "Library"), make("p", { className: "lead" })), make("section", { className: "go-on", hidden: true }), make("section", { className: "ask-all" }, form, answers),
    make("section", { className: "recordings" }, make("div", { className: "section-head" }, make("h2", {}, "All recordings"),
      make("div", { className: "switch" }, ...Object.entries(FILTERS).map(([only, [name]]) => button(name, () => ((homeOnly = only), drawHome()), { data: { only } })))),
      make("table", {}, make("thead"), make("tbody")), make("p", { className: "quiet nothing", hidden: true }, "Nothing here yet."))));
  drawHome();
}
$("#home").onclick = () => {
  // On a narrow window the folders make room for it.
  $("#notes").toggleAttribute("data-reading", true);
  if (!openPath) showHome();
};

/** The video of a note, with its subtitles, and what can be done with it. */
function player(path, film) {
  const video = make("video", { controls: true, preload: "metadata", src: `/video/${encodeURIComponent(film)}#t=0.1` });
  if (path !== film) {
    const track = make("track", { kind: "subtitles", label: "Subtitles", srclang: "en", src: `/subtitles/${encodeURIComponent(path)}` });
    video.append(track);
    // What is being said lights up beside the video, and stays in view unless the pointer is there.
    video.ontimeupdate = () => {
      for (const list of $$("#reader .cues")) {
        const before = $(".said", list);
        const now = [...list.children].findLast((l) => Number(l.dataset.at) <= video.currentTime + 0.05);
        if (now === before) continue;
        before?.classList.remove("said");
        now?.classList.add("said");
        if (now && !list.hidden && !list.matches(":hover")) list.scrollTo({ top: now.offsetTop - list.clientHeight / 3, behavior: calm.matches ? "instant" : "smooth" });
      }
    };
  }
  video.onerror = () => video.isConnected && fail(new Error("This video cannot be played. Open it with another player to see more."));
  return make("div", { className: "player" }, video);
}

/** The video beside its times: the moments that matter, or every line. */
function videoPage(path, film, strip, moments, said) {
  const stage = make("div", { className: "stage-side" }, player(path, film), ...strip, videoButtons(film));
  const lists = [["Key moments", moments], ["Every line", said]].filter(([, rows]) => rows.length).map(([label, rows]) => {
    const list = make("ol", { className: "cues", "aria-label": label }, ...rows.map(({ at, text, kind }) => {
      const go = make("button", { type: "button", onclick: () => playFrom(at) }, make("time", {}, clock(at)), make("span", {}, text));
      return make("li", { data: { at, kind } }, go);
    }));
    return { label, list };
  });
  if (!lists.length) return sheet("video", stage);
  const choose = lists.map(({ label, list }) => button(label, () => show(list)));
  const show = (wanted) => lists.forEach(({ list }, i) => {
    list.hidden = list !== wanted;
    choose[i].setAttribute("aria-pressed", list === wanted);
  });
  show(lists[0].list);
  return sheet("video", make("div", { className: "side-by-side watch" }, stage,
    make("div", { className: "times" }, make("div", { className: "switch" }, ...choose), ...lists.map((l) => l.list))));
}

function clipPanel() {
  const { video: film } = note;
  const video = $("#reader video");
  const field = (label, value) => {
    const input = make("input", { value: clock(value), required: true, pattern: "\\d+(:\\d{1,2}){0,2}", title: "Minutes and seconds, such as 12:30" });
    return [input, make("div", { className: "wish" }, make("label", {}, label, input), button("Take it from the player", () => (input.value = clock(video.currentTime))))];
  };
  const [from, fromRow] = field("From", video.currentTime);
  const [to, toRow] = field("To", Math.min(video.duration || 0, video.currentTime + 60));
  const go = make("button", { className: "primary" }, "Save the clip");
  // Under the player and not over it, because the times come from there.
  const open = $("#reader .clip");
  if (open) return open.remove();
  const form = make("form", { className: "clip" }, fromRow, toRow, go);
  $("#reader .stage-side").append(form);
  form.onsubmit = (e) => {
    e.preventDefault();
    busyButton(go, async () => {
      if (await ask("cutVideo", { path: film, from: secondsOf(from.value), to: secondsOf(to.value) + 1 })) say("The clip is saved"), form.remove();
    });
  };
}

const videoButtons = (film) => make("div", { className: "buttons plain-buttons" },
  button("Save a clip", clipPanel),
  button("Save only the sound", async () => (await ask("cutVideo", { path: film, picture: false })) && say("The sound is saved")),
  button("Open in another player", () => ask("openNote", { path: film })));

/** What is needed now and then. */
function moreMenu() {
  const { path, video: film, notionLink } = note;
  const alone = path === film;
  const notion = [];
  if (settings?.notionConnected && !alone) {
    notion.push(button(notionLink ? "Update in Notion" : "Send to Notion", async () => {
      say("Sending to Notion");
      const link = await ask("notionSend", { path });
      if (note?.path === path) note.notionLink = link;
      say("Sent to Notion");
    }));
  }
  if (notionLink) notion.push(button("Open in Notion", () => ask("openNotion", { path })));
  const remove = [deleteButton(alone ? "Delete the video" : film ? "Delete notes and video" : note.original ? "Delete notes and document" : "Delete the notes")];
  if (film && !alone) remove.unshift(deleteButton("Delete only the video", film, () => openNote(path)));
  return menu("More",
    ["Notes", ...(alone ? [] : [button("Write again in another way", rewritePanel)])],
    ["File", ...(note.original ? [button("Open the document", () => ask("openOriginal", { path }))] : []), button("Rename or move", movePanel), button("Show in folder", () => ask("revealNote", { path }))],
    ["Notion", ...notion],
    ["Delete", ...remove]);
}

/** Who speaks, and a way to say who they are. */
function voicesRow() {
  const { voices } = note;
  if (!voices?.length) return [];
  return [make("div", { className: "voices" }, ...voices.map(({ name, share }) => make("span", {}, whoOf(name), ` ${share}%`)),
    button(voices.some((v) => /^(Speaker \d+|Others)$/.test(v.name)) ? "Name the speakers" : "Change the names", voicesPanel))];
}
const whoOf = (name) => make("b", { className: "who", data: { voice: note.voices.findIndex((v) => v.name === name) % 5 } }, name);

function voicesPanel() {
  const { path, voices } = note;
  const inputs = voices.map(({ name, words }) => {
    const input = make("input", { value: /^(Speaker \d+|Others|Me)$/.test(name) ? "" : name, placeholder: name, maxLength: 40, autocomplete: "off" });
    input.setAttribute("list", "people");
    return [input, make("label", {}, make("span", {}, whoOf(name), words ? ` “${words}”` : ""), input)];
  });
  // Names from other meetings, because it is often the same people.
  const people = JSON.parse(localStorage.getItem("people") ?? "[]");
  const go = make("button", { className: "primary" }, "Save the names");
  const form = panel("Who is speaking?", ...inputs.map(([, label]) => label), make("datalist", { id: "people" }, ...people.map((value) => make("option", { value }))),
    make("p", { className: "quiet" }, "The app hears that voices differ, not whose they are. If one person was taken for two, give both the same name."), go);
  form.classList.add("people");
  form.onsubmit = (e) => {
    e.preventDefault();
    const names = inputs.map(([input], i) => [voices[i].name, input.value.trim()]).filter(([old, now]) => now && now !== old);
    if (!names.length) return closePanel();
    busyButton(go, async () => {
      await ask("nameVoices", { path, names });
      localStorage.setItem("people", JSON.stringify([...new Set([...names.map(([, now]) => now), ...people])].slice(0, 60)));
      closePanel();
      // Earlier texts have the old names.
      if (note?.path === path) note.undo = [];
      if (openPath === path) await openNote(path, { quiet: true });
      say("The names are changed");
    });
  };
}

/** Printed with the answers and without the transcript. */
function printNote() {
  const closed = $$("#reader .qa:not([open])");
  closed.forEach((qa) => (qa.open = true));
  addEventListener("afterprint", () => closed.forEach((qa) => (qa.open = false)), { once: true });
  print();
}

function movePanel() {
  const { path } = note;
  const at = path.lastIndexOf("/");
  const name = make("input", { value: $("#reader h1").textContent, required: true });
  const folder = make("input", { value: at < 0 ? "" : path.slice(0, at) });
  folder.setAttribute("list", "folders");
  const known = make("datalist", { id: "folders" }, ...[...new Set(library.map((n) => n.folder))].map((f) => make("option", { value: f })));
  const go = make("button", { className: "primary" }, "Move");
  const form = panel("Rename or move", make("label", {}, "Title", name), make("label", {}, "Folder", folder), known,
    make("p", { className: "quiet" }, "A new folder name creates the folder. Use / for a folder inside a folder."), go);
  form.onsubmit = (e) => {
    e.preventDefault();
    busyButton(go, async () => {
      const to = await ask("moveNote", { path, folder: folder.value, name: name.value });
      closePanel();
      await showLibrary();
      if (to === path) await openNote(path, { quiet: true });
      else location.replace(noteLink(to));
    });
  };
}

/** The first press asks, the second one does it. */
function deleteButton(label = "Delete", path = note.path, after = () => location.replace("#notes")) {
  const b = make("button", { type: "button", data: { stay: "" } }, label);
  let sure = false;
  const calmDown = () => {
    sure = false;
    b.textContent = label;
  };
  b.onblur = calmDown;
  b.onclick = () => {
    if (!sure) {
      sure = true;
      b.textContent = "Move to Recycle Bin?";
      return;
    }
    busyButton(b, async () => {
      // Windows does not delete a file that is being played.
      const video = $("#reader video");
      if (video) {
        video.removeAttribute("src");
        video.load();
      }
      await ask("deleteNote", { path });
      localStorage.removeItem(draftKey(path));
      if (!calm.matches) await move($("#reader"), [{ clipPath: SHOWN }, { clipPath: HIDDEN_LEFT }], 320, { fill: "none" });
      after();
      showLibrary();
    });
  };
  return b;
}

/** Links to the lectures before and after this one in the same folder. */
function turnPage(path) {
  const { folder } = library.find((n) => n.path === path) ?? {};
  const shelf = library.filter((n) => n.folder === folder).sort((a, b) => byName.compare(a.title, b.title));
  const at = shelf.findIndex((n) => n.path === path);
  const link = (note, label) => make("a", { className: "button", href: noteLink(note.path) }, `${label}: ${note.title}`);
  const links = [shelf[at - 1] && link(shelf[at - 1], "Previous"), shelf[at + 1] && at >= 0 && link(shelf[at + 1], "Next")].filter(Boolean);
  return make("nav", { className: "turn", hidden: !links.length, "aria-label": "Other lectures in this folder" }, ...links);
}

/** Turns a notes file into the page. It only needs to know the Markdown that this app writes. */
function renderNote(path, { text, video: film, exam = /\n- \*\*(Written by|Exam notes):\*\* /.test(text) }) {
  const plain = (s) => s.replaceAll("&lt;", "<");
  const names = new Set(note.voices?.map((v) => v.name));
  /** What is said, with the name of who begins to speak. */
  const speech = (s) => {
    const [who] = s.split(": ", 1);
    return names.has(plain(who)) && who.length < s.length ? [whoOf(plain(who)), ...inline(s.slice(who.length))] : inline(s);
  };
  const inline = (s) => plain(s).split(/(`[^`]+`|\*\*[^*]+\*\*)/).filter(Boolean).map((part) =>
    part[0] === "`" ? make("code", {}, part.slice(1, -1)) : part.startsWith("**") ? make("strong", {}, part.slice(2, -2)) : part);

  const facts = make("div", { className: "facts" });
  const body = [];
  const said = [];
  // Everything with a time, for the page of the video.
  const moments = [];
  const lines = [];
  // Only notes that this app wrote have its form.
  const isOwn = !text || /^- \*\*(Duration|Length|Recorded|Written by|Exam notes):\*\* /m.test(text);
  if (!isOwn) body.push(make("div", { className: "prose" }, ...prose(text.replace(/^# .*$/m, ""))));
  const times = { callouts: [], definitions: [], length: 1 };
  // Whether a time leads to a place in a video or a page of a PDF.
  const canShow = film || note.original === "pdf";
  let place = body;
  let list = null;
  let points = null;
  let section = "";
  let title = library.find((n) => n.path === path)?.title ?? path.split("/").at(-1);
  title = !isOwn && /^# (.*)$/m.test(text) ? plain(/^# (.*)$/m.exec(text)[1]) : title;
  for (const [number, raw] of (isOwn ? text.split("\n") : []).entries()) {
    const row = raw.trim();
    const item = STAMPED.exec(row);
    if (!item) list = row ? null : list;
    if (!row.startsWith("- ")) points = null;
    if (!row || row === "</details>") continue;
    if (row.startsWith("# ")) title = plain(row.slice(2));
    else if (row === "<details>") {
      place = said;
    } else if (row.startsWith("<summary>")) {
      section = "Transcript";
    } else if (row.startsWith("## ")) {
      // The file has a pictogram in front of each heading. Here the marks do that job.
      section = plain(row.slice(3)).replace(/^\P{L}+/u, "");
      place.push(make("h2", {}, section));
    } else if (row.startsWith("### ")) {
      const [, stamp, name] = /^### \[([\d:]+|p\. \d+)\] (.*)$/.exec(row) ?? [null, "", row.slice(4)];
      const from = stamp && canShow ? button(`from ${stamp}`, () => showInTranscript(secondsOf(stamp)), { className: "from" }) : `from ${stamp}`;
      place.push(make("h3", { data: { name: plain(name) } }, ...(stamp ? [`${plain(name)}, `, from] : [plain(name)])));
      if (stamp) moments.push({ at: secondsOf(stamp), text: plain(name), kind: "topic" });
    } else if (item) {
      const at = secondsOf(item[2]);
      const words = row.slice(item[0].length);
      times.length = Math.max(times.length, at);
      const kinds = [];
      if (/Callouts|Decisions/.test(section)) (kinds.push("alert"), times.callouts.push(at));
      if (section.includes("Definitions")) (kinds.push("definition"), times.definitions.push(at));
      if (kinds.length && /\bO\s?\([^)]{1,24}\)/.test(words)) kinds.push("formula");
      if (item[1]) times.callouts.push(at);
      if (!list) place.push((list = make("ol", { className: "lines" })));
      const line = lineOf(at, "", kinds, placeName(at));
      $("p", line).append(...speech(words));
      if (item[1]) {
        const box = make("input", { type: "checkbox", checked: item[1] === "x", "aria-label": "Done" });
        box.onchange = () => editRows((rows) => (rows[number] = rows[number].replace(/^- \[[ x]\]/, box.checked ? "- [x]" : "- [ ]")));
        line.classList.add("task");
        line.append(box);
      }
      if (canShow) $("time", line).replaceChildren(button(placeName(at), () => showInTranscript(at), { "aria-label": film ? `Play from ${clock(at)}` : `Show page ${pageOf(at)}` }));
      const what = { at, text: $("p", line).textContent, kind: kinds[0] ?? "" };
      if (section === "Transcript") lines.push(what);
      else {
        // The same line can stand in several parts of the notes.
        const same = moments.find((m) => m.at === at && m.text === what.text);
        if (same) same.kind ||= what.kind;
        else moments.push(what);
      }
      line.dataset.at = at;
      line.dataset.row = number;
      list.append(line);
    } else if (section.startsWith("Key Concepts") && row.startsWith("- ")) {
      const terms = [...row.matchAll(/`([^`]+)`/g)].map((m) => plain(m[1]));
      place.push(make("ul", { className: "terms" }, ...terms.map((t, i) => make("li", { vars: { "--delay": `${Math.min(i * 22, 280)}ms` } }, t))));
    } else if (section.includes("Exam Questions") && row.startsWith("- ")) {
      // An answer stays hidden until it is asked for, so the questions work as a test.
      if (raw.startsWith("- ")) place.push(make("details", { className: "qa" }, make("summary", {}, plain(row.slice(2).replaceAll("**", "")))));
      else body.at(-1).append(make("p", {}, ...inline(row.slice(2))));
    } else if (section && row.startsWith("- ")) {
      if (!points) place.push((points = make("ul", { className: /^(Quick Revision|Summary|Key Points)$/.test(section) ? "points key" : "points" })));
      points.append(make("li", {}, ...inline(row.slice(2))));
    } else {
      const node = make("p", { className: "quiet" }, ...inline(row.replace(/^- /, "").replace(/^_(.*)_$/, "$1").replace(" | ", ", ")));
      (section ? place : { push: (n) => facts.append(n) }).push(node);
    }
  }

  const back = make("a", { className: "button back", href: "#notes" }, "All folders");
  const words = text.split("<details>")[0].split(/\s+/).length;
  if (path !== film && words > 60) facts.append(make("p", { className: "quiet" }, `${Math.max(1, Math.round(words / 190))} min to read`));
  const head = (...tools) => make("header", {}, make("div", { className: "title" }, make("h1", {}, title), facts, ...voicesRow()), make("div", { className: "buttons" }, back, ...tools),
    make("div", { className: "writing", hidden: true }, meter(jobKey(path, "notes"))));
  if (path === film) {
    const write = button("Make notes from this video", async (b) => {
      b.textContent = "Listening to the video";
      try {
        await ask("makeNotes", { path });
        await showLibrary();
        if (openPath === path) location.replace(noteLink(path.replace(/\.mp4$/, ".md")));
      } finally {
        b.textContent = "Make notes from this video";
      }
    }, { className: "primary" });
    return [head(write, moreMenu()),
      readingBar(["video"]), videoPage(path, film, [], [], [])];
  }

  const strip = track(times, (at, kind) => {
    const jump = make("button", { title: placeName(at), "aria-label": `Go to ${placeName(at)}` });
    jump.onclick = () => film ? playFrom(at) : pointAt($$(`#page-notes .line[data-marked~="${kind}"]`).find((l) => Number(l.dataset.at) === at));
    return jump;
  });
  const strips = times.callouts.length + times.definitions.length ? [strip] : [];
  const doc = make("div", { className: "sheet" }, ...(film ? [] : strips), ...body);
  const pages = [sheet("notes")];
  pages[0].append(make("div", { className: "reading" }, make("div", {}, doc, turnPage(path)), outline(doc, pages[0])));
  if (film) pages.push(videoPage(path, film, strips, moments.sort((a, b) => a.at - b.at), lines));
  if (note.original === "pdf") pages.push(originalPage(path));
  if (said.length) {
    const label = note.paged ? "Find in the text" : "Find in the transcript";
    const find = make("input", { type: "search", placeholder: label, "aria-label": label, autocomplete: "off" });
    const all = said.flatMap((part) => $$(".line", part));
    const none = make("p", { className: "quiet", hidden: true, role: "status" }, "No line has these words.");
    find.oninput = () => {
      const words = find.value.trim().toLowerCase();
      all.forEach((l) => (l.hidden = !$("p", l).textContent.toLowerCase().includes(words)));
      none.hidden = all.some((l) => !l.hidden);
    };
    pages.push(sheet("transcript", make("div", { className: "sheet" }, find, none, ...said)));
  }
  pages.push(documentsPage(), askPage(path), sheet("marks", make("div", { className: "sheet", id: "my-marks" })));
  const tools = [starButton(path), studyButton(path, exam), button("Edit", () => openEditor()), exportMenu(), moreMenu()];
  if (note.undo.length) tools.unshift(button("Undo", undo));
  return [head(...tools), readingBar(pages.map((p) => p.dataset.page)), ...pages];
}

// ---------- Settings and connections ----------

let settings = null;
const NAMES = { en: "English", hinglish: "Hinglish", auto: "Auto" };
const languageName = (code) => NAMES[code] ?? new Intl.DisplayNames(undefined, { type: "language", fallback: "code" }).of(code);
const lookUp = (path) => path.split(".").reduce((value, key) => value[key], settings.config);
const nest = (path, value) => path.split(".").reduceRight((inner, key) => ({ [key]: inner }), value);

async function change(patch) {
  try {
    showSettings(await ask("settings", patch));
    const note = $("#settings-saved");
    note.textContent = "Saved.";
    clearTimeout(change.timer);
    change.timer = setTimeout(() => (note.textContent = ""), 1600);
  } catch (error) {
    fail(error);
    showSettings(settings);
  }
}

/** A dropdown from values and their names. */
const select = (choices, chosen) => {
  const list = make("select", {}, ...Object.entries(choices).map(([value, name]) => make("option", { value }, name)));
  if (chosen !== undefined) list.value = chosen;
  return list;
};

/** Picks the option of a dropdown. A value from the settings file that has none gets its own. */
function showChoice(list, value) {
  // The file stores 32-bit numbers, which would show as 0.0005000000237.
  const text = typeof value === "number" ? String(Number(value.toPrecision(6))) : value;
  $(".own", list)?.remove();
  if (![...list.options].some((o) => o.value === text)) list.append(make("option", { value: text, className: "own" }, `Your own: ${text}`));
  list.value = text;
}

function showSettings(next) {
  settings = next;
  showWaiting(next.waiting);
  const { config } = settings;
  const languages = Object.keys(config.models).sort((a, b) => (a === "en" ? -1 : b === "en" ? 1 : byName.compare(a, b)));
  $$("#language label").forEach((l) => l.remove());
  $("#language").append(...["auto", ...languages].map((code) => {
    const input = make("input", { type: "radio", name: "language", value: code, checked: code === config.language });
    input.onchange = () => change({ language: code });
    return make("label", {}, input, make("span", {}, languageName(code)));
  }));

  for (const input of $$("[data-setting]")) {
    if (input === document.activeElement && input.type !== "checkbox") continue;
    const value = lookUp(input.dataset.setting);
    if (input.type === "checkbox") input.checked = value;
    else if (input.tagName === "TEXTAREA") input.value = value.join("\n");
    else showChoice(input, value);
  }
  $$("#kind input").forEach((i) => (i.checked = i.value === config.kind));
  $$("#make input").forEach((i) => (i.checked = i.value === config.make));
  $("#consent").hidden = config.kind !== "meeting";
  document.body.dataset.kind = config.kind;
  for (const item of $$(".legend li")) {
    const label = MARKS[config.kind][item.dataset.kind];
    item.hidden = !label;
    $("span", item).textContent = label ?? "";
  }
  for (const button of $$("[data-hotkey]")) {
    const keys = config.hotkeys[button.dataset.hotkey];
    const instead = settings.shortcutsReplaced[keys];
    button.textContent = (instead ?? keys).replaceAll("+", " + ");
    $(".taken", button.parentElement)?.remove();
    if (instead) button.previousElementSibling.append(make("small", { className: "taken" }, `Another program uses ${keys.replaceAll("+", " + ")}, so this works instead`));
    if (settings.shortcutsTaken.includes(keys)) {
      button.previousElementSibling.append(make("small", { className: "taken" }, "Another program uses these keys, choose others"));
    }
  }
  $("#models").replaceChildren(...languages.map((code) => make("div", { className: "row" },
    make("span", {}, languageName(code)), make("small", { className: "model-file" }, config.models[code].split(/[\\/]/).at(-1)))));
  $("#version").textContent = settings.version;
  $("#install").hidden = settings.installed;
  $("#installed").hidden = !settings.installed;
  $("#sign-in").checked = settings.startsAtSignIn;
  $("#log-path").textContent = settings.logFile;

  $("#output-path").textContent = config.output_dir;
  const copying = Boolean(config.folder.path);
  $("#route-folder").dataset.on = copying;
  $("#copy-path").textContent = config.folder.path;
  $("#stop-copy").hidden = !copying;
  showAi();
  if (live.phase === "idle") showLive(live);
  const notion = settings.notionConnected && Boolean(config.notion.parent);
  $("#route-notion").dataset.on = notion;
  $("#notion-form").hidden = notion;
  $("#notion-on").hidden = !notion;
}

for (const input of $$("[data-setting]")) {
  input.onchange = () => {
    const before = lookUp(input.dataset.setting);
    const value = input.type === "checkbox" ? input.checked
      : input.tagName === "TEXTAREA" ? input.value.split("\n").map((l) => l.trim()).filter(Boolean)
      : typeof before === "number" ? Number(input.value) : input.value;
    change(nest(input.dataset.setting, value));
  };
}
// In a call, the user's own voice is only heard by the microphone.
$$("#kind input").forEach((i) => (i.onchange = () => change({ kind: i.value, listen: i.value === "meeting" ? "both" : "pc" })));

$$("#make input").forEach((i) => (i.onchange = async () => {
  await change({ make: i.value });
  if (i.value !== "notes") await loadTargets().catch(fail);
}));

$("#import").onclick = $("#add-files").onclick = (e) => busyButton(e.currentTarget, () => ask("importFiles"));
$("#install").onclick = (e) => busyButton(e.currentTarget, async () => {
  await ask("install");
  settings.installed = true;
  showSettings(settings);
  say("Installed. It is in the start menu now");
});
$("#sign-in").onchange = async (e) => {
  try {
    showSettings(await ask("startAtSignIn", { on: e.target.checked }));
  } catch (error) {
    e.target.checked = !e.target.checked;
    fail(error);
  }
};
$("#check-update").onclick = (e) => busyButton(e.currentTarget, async () => {
  const place = $("#update");
  place.replaceChildren(make("p", { className: "quiet studying" }, "Looking for a new version"));
  try {
    const found = await ask("checkUpdate");
    if (!found) return place.replaceChildren(make("p", {}, "This is the newest version."));
    const go = button("Update and start again", async () => {
      startJob("app", "update", { percent: 0 });
      go.replaceWith(meter(jobKey("app", "update")));
      try {
        await ask("installUpdate");
      } catch (error) {
        place.replaceChildren(make("p", { className: "taken" }, error.message));
      } finally {
        endJob("app", "update");
      }
    }, { className: "primary" });
    place.replaceChildren(make("h3", {}, `Version ${found.version} is there, ${sizeOf(found.size)}`), make("div", { className: "prose" }, ...prose(found.about)), go);
  } catch (error) {
    place.replaceChildren(make("p", { className: "taken" }, error.message));
  }
});
const showUpdating = (percent) => startJob("app", "update", { percent });
$("#import-stop").onclick = (e) => {
  e.target.disabled = true;
  ask("stopImport").catch(fail);
};
const isDocument = (name) => /\.(pdf|docx|pptx|txt|md)$/i.test(name);
function showImport({ name, percent, left }) {
  const box = $("#importing");
  if (box.hidden && name) $("#import-stop").disabled = false;
  box.hidden = !name;
  $("#import-name").textContent = `${isDocument(name) ? "Reading" : "Listening to"} ${name}${left ? `, ${left} more after it` : ""}`;
  $("#import-progress").value = percent;
  if (name) startJob(name, "listening", { percent });
  else endAll("listening");
}

for (const button of $$("[data-hotkey]")) {
  let listening = false;
  const stop = () => {
    if (!listening) return;
    listening = false;
    button.setAttribute("aria-pressed", "false");
    ask("listenForShortcuts", { on: true }).catch(fail);
    showSettings(settings);
  };
  button.onclick = async () => {
    listening = true;
    button.setAttribute("aria-pressed", "true");
    button.textContent = "Press the keys";
    await ask("listenForShortcuts", { on: false }).catch(fail);
  };
  button.onblur = stop;
  button.onkeydown = async (e) => {
    if (!listening) return;
    if (e.key === "Tab") return;
    e.preventDefault();
    if (e.key === "Escape") return stop();
    const key = /^(?:Key([A-Z])|Digit(\d)|(F\d{1,2}))$/.exec(e.code);
    const held = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift"].filter(Boolean);
    // A bare letter would be taken away from every other program.
    if (!key || (!key[3] && !e.ctrlKey && !e.altKey)) return;
    listening = false;
    button.setAttribute("aria-pressed", "false");
    await change({ hotkeys: { [button.dataset.hotkey]: [...held, key[1] ?? key[2] ?? key[3]].join("+") } });
    ask("listenForShortcuts", { on: true }).then(() => ask("ready")).then(showSettings).catch(fail);
  };
  // Enter and space would otherwise click the button again while it listens.
  button.onkeyup = (e) => listening && e.preventDefault();
}

$("#add-model").onsubmit = (e) => {
  e.preventDefault();
  const code = $("#model-code").value;
  busyButton($("button", e.target), async () => {
    const file = await ask("pickModel");
    if (!file) return;
    await change({ models: { [code]: file } });
    $("#model-code").value = "";
  });
};

$("#open-folder").onclick = (e) => busyButton(e.target, () => ask("openFolder"));
const pickFor = (button, patch) => (button.onclick = () => busyButton(button, async () => {
  const folder = await ask("pickFolder");
  if (folder) await change(patch(folder));
}));
pickFor($("#change-folder"), (output_dir) => ({ output_dir }));
pickFor($("#pick-copy"), (path) => ({ folder: { path } }));
$("#stop-copy").onclick = () => change({ folder: { path: "" } });

// ---------- AI ----------

/** What each model did in its test, to label it in the lists. */
const trials = JSON.parse(localStorage.getItem("trials") ?? "{}");
const rememberTrial = (service, { model, seconds, grade }) => {
  trials[`${service} ${model}`] = { seconds, grade };
  localStorage.setItem("trials", JSON.stringify(trials));
};
const shortName = (model) => model.split("/").at(-1);
const verdict = (grade) => (grade >= 80 ? "very good" : grade >= 50 ? "good" : "weak");
function modelLabel(service, model) {
  const t = trials[`${service} ${model}`];
  return shortName(model) + (t ? `, ${verdict(t.grade)}, ${Math.round(t.seconds)} s` : "");
}

/** The service list only changes when keys do, so that nothing closes while it is used. */
let shownServices = "";
const allModels = {};
function showAi() {
  const { config, services } = settings;
  const ready = services.filter((s) => s.keys.length);
  const wanted = config.exam_notes.service;
  const list = $("#ai-service");
  list.replaceChildren(...select({ "": "Automatic", ...Object.fromEntries(ready.map((s) => [s.id, s.name])), local: "Only this PC, never online" }).children);
  list.value = ready.some((s) => s.id === wanted) || wanted === "local" ? wanted : "";
  const online = wanted === "local" ? [] : [...ready].sort((a, b) => (b.id === wanted) - (a.id === wanted)).map((s) => s.name);
  const chain = [...online, ...(settings.localModel ? ["the model on this PC"] : []), "the built-in notes"];
  $("#ai-chain").textContent = chain.length > 1 ? `Now: ${chain[0]}. If that fails: ${chain.slice(1).join(", then ")}.`
    : "Now: the built-in notes, which pick the important lines. Add a key or a model on this PC for much better ones.";

  if (!$("#key-service").options.length) {
    $("#key-service").replaceChildren(...services.map((s) => make("option", { value: s.id }, `${s.name}, ${s.note}`)));
    showKeyForm();
  }
  const state = JSON.stringify([ready, config.exam_notes.models]);
  if (state !== shownServices) {
    shownServices = state;
    $("#services").replaceChildren(...ready.map(serviceItem));
  }

  $("#local-state").textContent = settings.localModel ? `${settings.localModel} is ready. It works without the internet, and nothing leaves this PC.`
    : settings.ollama ? `Works without the internet, and nothing leaves this PC. It needs a one-time download of ${settings.offeredModel}.`
    : "Works without the internet. First install Ollama, a free program, then come back here.";
  $("#local-get").hidden = Boolean(settings.localModel) || !settings.ollama;
  $("#local-page").hidden = settings.ollama;
}

const refreshSettings = async () => showSettings(await ask("settings"));
const saveModels = (id, models) => change({ exam_notes: { models: { [id]: models } } });

function serviceItem(service) {
  const { id, name, keys } = service;
  const saved = settings.config.exam_notes.models[id] ?? [];
  const status = make("p", { className: "answer", role: "status" });
  const model = make("select", { "aria-label": `Model at ${name}` });
  const fill = () => {
    const more = (allModels[id] ?? []).filter((m) => !saved.includes(m));
    model.replaceChildren(
      ...(saved.length ? [] : [make("option", { value: "" }, "Picked by itself")]),
      ...saved.map((m) => make("option", { value: m }, modelLabel(id, m))),
      ...(allModels[id] ? [make("optgroup", { label: "Not tested yet" }, ...more.map((m) => make("option", { value: m }, shortName(m))))]
        : [make("option", { value: "more" }, "Show all models")]));
    model.value = saved[0] ?? "";
  };
  fill();
  model.onchange = async () => {
    const wanted = model.value;
    model.disabled = true;
    try {
      if (wanted === "more") {
        status.textContent = `Asking ${name} for its models`;
        allModels[id] = await ask("listModels", { service: id });
        status.textContent = "Open the list again to choose one. It is tested before it is used.";
        fill();
      } else if (saved.includes(wanted)) await saveModels(id, [wanted, ...saved.filter((m) => m !== wanted)]);
      else {
        status.textContent = `Testing ${shortName(wanted)}, up to a minute`;
        rememberTrial(id, await ask("tryModel", { service: id, model: wanted }));
        await saveModels(id, [wanted, ...saved].slice(0, 5));
      }
    } catch (error) {
      status.textContent = `${shortName(wanted)}: ${error.message}`;
      fill();
    } finally {
      model.disabled = false;
    }
  };

  const rows = keys.map((key, place) => {
    const remove = make("button", {}, "Remove");
    remove.onclick = () => busyButton(remove, async () => {
      await ask("removeKey", { service: id, place, key });
      if (keys.length === 1 && settings.config.exam_notes.service === id) await change({ exam_notes: { service: "" } });
      await refreshSettings();
    });
    return make("li", {}, make("span", {}, place ? `Backup key ${key}` : `Key ${key}`), make("small", { className: "key-state" }), remove);
  });
  const test = make("button", {}, keys.length > 1 ? "Test the keys" : "Test the key");
  test.onclick = () => busyButton(test, async () => {
    rows.forEach((r) => ($("small", r).textContent = "Testing"));
    const results = await ask("testKeys", { service: id }).catch((e) => keys.map(() => e.message));
    rows.forEach((r, i) => {
      $("small", r).textContent = results[i] ?? "Works";
      $("small", r).classList.toggle("taken", Boolean(results[i]));
    });
  });
  const more = make("button", {}, "Add a backup key");
  more.onclick = () => {
    $("#key-service").value = id;
    showKeyForm();
    $("#key-text").focus();
  };
  return make("div", { className: "service" }, make("h2", {}, name),
    make("label", { className: "row" }, make("span", {}, "Model", make("small", {}, saved.length > 1 ? `${saved.length - 1} more as backup` : "")), model),
    status, make("ul", { className: "key-list" }, ...rows), make("div", { className: "buttons" }, more, test));
}

$("#ai-service").onchange = (e) => change({ exam_notes: { service: e.target.value } });

function showKeyForm() {
  const id = $("#key-service").value;
  $("#key-url-row").hidden = $("#key-model-row").hidden = id !== "custom";
  $("#key-url").required = id === "custom";
  $("#key-page").hidden = !settings.services.find((s) => s.id === id).hasPage;
}
$("#key-service").onchange = showKeyForm;
$("#key-page").onclick = (e) => busyButton(e.target, () => ask("openKeysPage", { service: $("#key-service").value }));
$("#local-page").onclick = (e) => busyButton(e.target, () => ask("openOllamaPage"));

/** One tested model. The list fills while the others are still at work. */
function showTrial({ service, model, seconds, grade }) {
  if (grade !== null) rememberTrial(service, { model, seconds, grade });
  const text = grade === null ? "does not work" : `${verdict(grade)}, ${seconds.toFixed(0)} s`;
  $("#trials").append(make("li", { data: { ok: grade !== null } }, make("span", {}, shortName(model)), make("small", {}, text)));
}

const keyAnswer = $("#key-answer");
$("#key-form").onsubmit = (e) => {
  e.preventDefault();
  busyButton($("button.primary", e.target), async () => {
    const custom = $("#key-service").value === "custom";
    const url = custom ? $("#key-url").value : "";
    $("#trials").replaceChildren();
    keyAnswer.className = "answer studying";
    keyAnswer.textContent = "Testing the key and its models, up to a minute";
    try {
      const results = await ask("addKeys", { keys: $("#key-text").value, service: $("#key-service").value, url, model: custom ? $("#key-model").value : "" });
      const models = {};
      const lines = [];
      for (const { id, name, added, bad, models: found } of results) {
        const names = found.map((t) => t.model);
        // A model the user chose before stays in front.
        const before = settings.config.exam_notes.models[id] ?? [];
        if (added) {
          models[id] = [...new Set([...before.slice(0, 1), ...names, ...before])].slice(0, 5);
          lines.push(`${name}: ${added === 1 ? "the key works" : `${added} keys work`}. Best model: ${shortName(names[0])}.`);
        }
        for (const { key, reason } of bad) lines.push(`${name}: the key ${key} was not added. ${reason}.`);
      }
      if (Object.keys(models).length) {
        await change({ exam_notes: { models, ...(url && { custom_url: url }) } });
        $("#key-text").value = "";
      }
      keyAnswer.textContent = lines.join("\n");
    } catch (error) {
      keyAnswer.textContent = error.message;
    } finally {
      keyAnswer.className = "answer";
    }
  });
};

function showDownload(percent) {
  $("#local-progress").hidden = false;
  $("#local-progress").value = percent;
  $("#local-state").textContent = `Downloading, ${percent}% done. You can go on using the app.`;
}
$("#local-get").onclick = (e) => busyButton(e.target, async () => {
  $("#local-state").textContent = "Starting the download";
  try {
    await ask("downloadModel");
  } finally {
    $("#local-progress").hidden = true;
    showSettings(await ask("settings"));
  }
});

const notionAnswer = $("#route-notion .answer");
$("#notion-form").onsubmit = async (e) => {
  e.preventDefault();
  const button = $("button", e.target);
  const [token, parent] = [$("#notion-token").value, $("#notion-parent").value];
  button.disabled = true;
  notionAnswer.textContent = "Asking Notion";
  try {
    await ask("notionConnect", { token, parent });
    $("#notion-token").value = "";
    await change({ notion: { parent } });
    notionAnswer.textContent = "Connected.";
  } catch (error) {
    notionAnswer.textContent = error.message;
  } finally {
    button.disabled = false;
  }
};
$("#notion-off").onclick = (e) => busyButton(e.target, async () => {
  await ask("notionDisconnect");
  await change({ notion: { parent: "" } });
  notionAnswer.textContent = "Disconnected. The pages in Notion stay where they are.";
});

// ---------- Log ----------

let logText = "";
async function showLog(first) {
  let text;
  try {
    text = await ask("log");
  } catch (error) {
    return fail(error);
  }
  if (text === logText && !first) return;
  const fresh = !first && text.length > logText.length;
  logText = text;
  const problems = $("#log-filter input:checked").value === "problems";
  const box = $("#log-lines");
  const atEnd = first || box.scrollHeight - box.scrollTop - box.clientHeight < 60;
  const known = box.childElementCount;
  const lines = text.split("\n").filter(Boolean).slice(-600).map((row) => {
    const [, stamp, level, message] = /^(\S+Z)\s+(\w+)\s(.*)$/.exec(row) ?? [null, "", "INFO", row];
    return { time: stamp && new Date(stamp).toLocaleTimeString(undefined, { hour12: false }), level, message, stamp };
  }).filter((l) => !problems || l.level === "WARN" || l.level === "ERROR");
  box.replaceChildren(...lines.map((l, i) => make("li", { className: fresh && i >= known ? "log-line fresh" : "log-line", data: { level: l.level } },
    make("time", { title: l.stamp }, l.time), make("p", {}, l.message))));
  if (!lines.length) box.append(make("li", { className: "quiet" }, problems ? "No problems." : "Nothing yet."));
  if (atEnd) box.scrollTop = box.scrollHeight;
}
$("#log-filter").onchange = () => showLog(true);
$("#copy-log").onclick = (e) => busyButton(e.target, async () => {
  await navigator.clipboard.writeText(logText);
  e.target.textContent = "Copied";
  setTimeout(() => (e.target.textContent = "Copy"), 1400);
});
setInterval(() => !$("#log").hidden && !document.hidden && showLog(false), 1500);

// ---------- Views ----------

const VIEWS = ["record", "notes", "revise", "ai", "connect", "settings", "log"];
let view = null;

function route() {
  const [name, ...rest] = location.hash.slice(1).split("/");
  const next = VIEWS.includes(name) ? name : "record";
  const path = next === "notes" ? decodeURIComponent(rest.join("/")) || null : null;
  if (next === view) {
    if (next === "notes") openNote(path);
    return;
  }
  document.documentElement.style.setProperty("--direction", VIEWS.indexOf(next) >= VIEWS.indexOf(view) ? 1 : -1);
  const swap = () => {
    view = next;
    for (const v of VIEWS) $(`#${v}`).hidden = v !== next;
    $$(".rail a").forEach((a) => (a.hash === `#${next}` ? a.setAttribute("aria-current", "page") : a.removeAttribute("aria-current")));
    placeNavLine();
    $("main").scrollTop = 0;
    tick();
    if (next === "record") {
      loadRecent();
      drawLateMarks();
      voice.draw();
      // Back to the newest line, not to the top.
      if (live.phase !== "idle") $("#lines").lastChild?.scrollIntoView({ block: "nearest" });
    }
    // The page links in a note need the library.
    if (next === "notes") showLibrary().then(() => openNote(path));
    if (next === "revise") showRevise();
    if (next === "log") showLog(true);
  };
  if (next !== "notes") {
    openNote.shown = null;
    stopAloud();
    setFocus(false);
  }
  if (view && !calm.matches) document.startViewTransition(swap);
  else swap();
}
function placeNavLine() {
  const link = $(".rail a[aria-current]");
  if (link) $(".nav-line").style.transform = `translateY(${link.offsetTop + (link.offsetHeight - 44) / 2}px)`;
}
addEventListener("hashchange", route);
document.fonts.ready.then(placeNavLine);

// The browser's own menu only makes sense where there is text to copy or paste.
addEventListener("contextmenu", (e) => {
  if (!e.target.closest("input, textarea") && !String(getSelection())) e.preventDefault();
});
