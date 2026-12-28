// PROTOTYPE, throwaway. Text helpers and the questions, shared by the three looks.
import { SCENARIOS, estimates, makeRun, clockAt, batchAt } from "./data.mjs";

const paint = (code) => (text) => (text === "" ? "" : `\x1b[${code}m${text}\x1b[0m`);
export const c = {
  bold: paint("1"), dim: paint("90"), red: paint("31"), green: paint("32"), yellow: paint("33"),
  blue: paint("34"), magenta: paint("35"), cyan: paint("36"), plain: (text) => text,
  boldBlue: paint("1;34"), boldGreen: paint("1;32"), boldMagenta: paint("1;35"),
  rgb: ([r, g, b], bold) => paint(`${bold ? "1;" : ""}38;2;${r};${g};${b}`),
  button: ([r, g, b]) => paint(`1;38;2;255;255;255;48;2;${r};${g};${b}`),
};
export const mix = (stops, at) => {
  const x = Math.min(0.9999, Math.max(0, at)) * (stops.length - 1), i = Math.floor(x);
  return stops[i].map((v, k) => Math.round(v + (stops[i + 1][k] - v) * (x - i)));
};
export const gradient = (text, stops, span = text.length, offset = 0) => [...text].map((ch, i) => (ch === " " ? ch : c.rgb(mix(stops, (i + offset) / Math.max(1, span - 1)))(ch))).join("");

export const len = (text) => [...text.replace(/\x1b\[[\d;]*m/g, "")].length;
export const pad = (text, width) => text + " ".repeat(Math.max(0, width - len(text)));
export const padLeft = (text, width) => " ".repeat(Math.max(0, width - len(text))) + text;
export const sides = (left, right, width) => left + " ".repeat(Math.max(1, width - len(left) - len(right))) + right;
export const fit = (name, width) => {
  if (name.length <= width) return name;
  if (width < 8) return name.slice(0, Math.max(0, width - 1)) + "…";
  const tail = Math.min(9, Math.floor(width / 3));
  return name.slice(0, width - tail - 1) + "…" + name.slice(-tail);
};
export const wrap = (text, width) => {
  const lines = [""];
  for (const word of text.split(" ")) {
    const last = lines[lines.length - 1];
    if (last && len(last) + 1 + len(word) > width) lines.push(word);
    else lines[lines.length - 1] = last ? `${last} ${word}` : word;
  }
  return lines;
};

export const count = (n) => n.toLocaleString("en-GB");
export const files = (n, noun) => `${count(n)} ${noun}${n === 1 ? "" : "s"}`;
export const bytes = (n) => {
  const [unit, size] = n >= 1e9 ? ["GB", 1e9] : n >= 1e6 ? ["MB", 1e6] : ["KB", 1e3];
  const value = n / size;
  const text = value >= 100 || unit === "KB" || (unit === "MB" && value >= 10) ? Math.round(value) : value.toFixed(1).replace(/\.0$/, "");
  return `${text} ${unit}`;
};
const twoFigures = (n) => { const step = 10 ** (Math.floor(Math.log10(n)) - 1); return Math.round(n / step) * step; };
export const byteRange = (a, b) => {
  const [low, lowUnit] = bytes(twoFigures(a)).split(" "), [high, highUnit] = bytes(twoFigures(b)).split(" ");
  return lowUnit === highUnit ? `${low} to ${high} ${highUnit}` : `${low} ${lowUnit} to ${high} ${highUnit}`;
};
export const time = (s) => {
  if (s < 60) return `${Math.max(1, Math.round(s / 5) * 5)} s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  if (m < 1440) return `${Math.floor(m / 60)} h ${m % 60} min`;
  const h = Math.round(m / 60);
  return `${Math.floor(h / 24)} day${h < 48 ? "" : "s"} ${h % 24} h`;
};
export const stamp = (s) => `${s >= 3600 ? Math.floor(s / 3600) + ":" : ""}${String(Math.floor(s / 60) % 60).padStart(s >= 3600 ? 2 : 1, "0")}:${String(Math.floor(s) % 60).padStart(2, "0")}`;
export const percent = (x) => `${Math.floor(x * 100)}%`;

const estimateCache = {};
export function questions(app) {
  const s = SCENARIOS[app.scenario];
  const list = [];
  if (s.cloud) list.push({ id: "cloud", row: "In the cloud", title: `${files(s.cloud[0], "file")} (${bytes(s.cloud[1])}) are only in the cloud. Download them?`, done: "Cloud-only files", options: [
    { value: "leave", label: "Leave them", text: "Convert only what's already on this computer" },
    { value: "download", label: "Download them", text: "Each one downloads when its turn comes, and stays downloaded" },
  ] });
  if (s.images) {
    const e = (estimateCache[app.scenario] ??= estimates(s));
    list.push({ id: "image", row: s.images > 1 ? "Images" : "Image", title: s.images > 1 ? "Which format for the images?" : "Which format for the image?", done: s.images > 1 ? "Images" : "Image", measured: true, options: [
      { value: "jxl", label: "JPEG XL", text: "Looks the same. Opens in Apple apps and most new browsers", estimate: e.jxl },
      { value: "webp", label: "WebP", text: "Looks the same. Opens almost everywhere", estimate: e.webp },
      { value: "lossless", label: "JPEG XL lossless", text: "Keeps every pixel exactly", estimate: e.lossless },
    ] });
  }
  if (s.videos) list.push({ id: "video", row: s.videos > 1 ? "Videos" : "Video", title: `Which format for the video${s.videos > 1 ? "s" : ""}?`, done: s.videos > 1 ? "Videos" : "Video", note: s.noAv1 && "AV1 isn't offered, because the installed ffmpeg can't write it", options: [
    { value: "h265", label: "H.265", text: "Plays on almost any recent device" },
    ...(s.noAv1 ? [] : [{ value: "av1", label: "AV1", text: "Similar size, much faster to convert, needs newer devices" }]),
  ] });
  const it = s.single ? "original" : "originals";
  const keep = { value: "keep", label: `Keep the ${it}`, short: "Keep", text: s.single ? `The result goes beside it, as “${s.name} (converted).mp4”` : `Results go beside this folder, in “${s.name} (converted)”` };
  list.push({ id: "originals", row: s.single ? "Original" : "Originals", title: `What should happen to the ${it}?`, done: s.single ? "Original" : "Originals", options: s.noTrash
    ? [keep, { value: "delete", label: "Delete originals permanently", short: "Delete permanently", text: "This disk has no Trash", danger: true }]
    : [{ value: "trash", label: "Move to the Trash", short: "Move to the Trash", text: s.single ? "Once its result passes every check" : "Each one goes once its result passes every check" }, keep] });
  list.push({ id: "mode", row: "Mode", title: "How hard should converto work?", done: "Mode", options: [
    { value: "fast", label: "Fast", text: "Finishes soonest, but other heavy work may slow down" },
    { value: "gentle", label: "Gentle", text: "Takes about 3 to 4 times as long, and other work barely slows down" },
  ] });
  return list;
}

export const chosen = (app, question) => question.options.find((o) => o.value === app.choices[question.id]) ?? question.options[0];
export const saves = (e) => (e.low < 5 ? "saves little or nothing" : `saves ${e.low} to ${e.high}%`);
export const isRough = (app) => SCENARIOS[app.scenario].images < 5;
export const estimateNote = (app) => {
  const n = SCENARIOS[app.scenario].animations;
  return [isRough(app) && "A rough estimate, from only a few images.", n && `${files(n, "animation")} left out of it.`].filter(Boolean).join(" ");
};

export function newApp(overrides = {}) {
  return { variant: "A", scenario: "everyday", width: 107, height: 30, stage: "ask", at: 0, choices: {}, progress: 0, measured: 0, tick: 0, tab: 0, scroll: 0, next: true, ...overrides };
}

const runs = new Map();
export function snapshot(app) {
  const scenario = SCENARIOS[app.scenario];
  const choices = Object.fromEntries(questions(app).map((q) => [q.id, chosen(app, q).value]));
  const key = app.scenario + JSON.stringify(choices);
  if (!runs.has(key)) runs.set(key, makeRun(scenario, choices));
  const run = runs.get(key), now = app.stage === "done" ? Infinity : clockAt(run, app.progress);
  const images = batchAt(run.images, now), videos = batchAt(run.videos, now);
  const both = [images, videos];
  const noRoom = both.flatMap((b) => b.finished.filter((f) => f.outcome === "skipped"));
  const sum = (key) => both.reduce((total, b) => total + b[key], 0);
  const all = (outcome) => both.flatMap((b) => b.finished.filter((f) => f.outcome === outcome));
  const skipped = [...scenario.skipped, ...(scenario.cloud && choices.cloud === "leave" ? [["only in the cloud", scenario.cloud[0], "2022/ferry-0311.jpg"]] : []), ...all("skipped").map((f) => [f.note, 1, f.name])];
  return { scenario, choices, noRoom, images, videos, elapsed: Math.min(now, run.total), eta: Math.max(images.eta, videos.eta), bytes: sum("bytes"), left: sum("left"), waiting: sum("waiting"), saved: sum("saved"), freed: sum("freedBytes"), added: sum("convertedBytes"), over: images.over && videos.over,
    converted: all("converted"), dropped: all("dropped").sort((a, b) => b.size - a.size), failed: all("failed"), skipped, notReached: both.flatMap((b) => b.unreached) };
}

export const spaceNote = (s) => {
  if (s.choices.originals === "keep") return `The originals are still there. The results take up ${bytes(s.added)}, in “${s.scenario.name} (converted)”.`;
  if (s.choices.originals === "delete") return "The originals were deleted, so the space is free now.";
  return `Empty the Trash to free ${bytes(s.freed)}.`;
};

export const settled = (app, question) => app.next && app.variant === "A" && question.options.length === 1;

export function key(app, name) {
  const list = questions(app);
  if (SCENARIOS[app.scenario].nothing || SCENARIOS[app.scenario].missing) return;
  if (app.stage === "ask") {
    const q = list[app.at], sheet = app.variant === "B";
    const move = (step) => { const i = q.options.indexOf(chosen(app, q)); app.choices[q.id] = q.options[Math.min(q.options.length - 1, Math.max(0, i + step))].value; };
    if (name === "up") sheet ? (app.at = Math.max(0, app.at - 1)) : move(-1);
    if (name === "down") sheet ? (app.at = Math.min(list.length - 1, app.at + 1)) : move(1);
    if (name === "left") sheet ? move(-1) : (app.at = Math.max(0, app.at - 1));
    if (name === "left" && settled(app, list[app.at])) app.at = Math.max(0, app.at - 1);
    if (name === "right" && sheet) move(1);
    if (name === "enter") { if (sheet || app.at === list.length - 1) Object.assign(app, { stage: "run", progress: 0 }); else { app.at++; if (settled(app, list[app.at])) app.at++; } }
    return;
  }
  if (app.stage === "run" && name === "stop") return void Object.assign(app, { stage: "stopped", tab: 0, scroll: 0 });
  if (app.stage === "run") return;
  if (name === "up") app.scroll = app.variant === "B" ? Math.max(0, app.scroll - 1) : app.scroll + 1;
  if (name === "down") app.scroll = app.variant === "B" ? app.scroll + 1 : Math.max(0, app.scroll - 1);
  if (name === "left") Object.assign(app, { tab: Math.max(0, app.tab - 1), scroll: 0 });
  if (name === "right") Object.assign(app, { tab: Math.min(4, app.tab + 1), scroll: 0 });
}

export function step(app, seconds) {
  app.tick += seconds;
  if (app.stage === "ask") app.measured = Math.min(1, app.measured + seconds / 5);
  if (app.stage === "run" && !app.paused) {
    app.progress += seconds / 30;
    if (app.progress >= 1) Object.assign(app, { stage: "done", tab: 0, scroll: 0 });
  }
}
export { SCENARIOS };
