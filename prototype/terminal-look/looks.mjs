// PROTOTYPE, throwaway. Three looks for the same run. Each returns a list of terminal lines.
import { SCENARIOS, bytes, byteRange, c, chosen, count, estimateNote, files, fit, gradient, isRough, len, mix, pad, padLeft, percent, questions, saves, settled, sides, snapshot, spaceNote, stamp, time, wrap } from "./kit.mjs";

const SPIN = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏";
const spin = (app) => SPIN[Math.floor(app.tick * 10) % 10];
const stopped = (app) => app.stage === "stopped";
const found = (s) => [s.images && `${files(s.images, "image")} (${bytes(s.imageBytes)})`, s.videos && `${files(s.videos, "video")} (${bytes(s.videoBytes)})`].filter(Boolean).join(" and ");
const spaceWarning = (s) => s.freeBytes && `Only ${bytes(s.freeBytes)} is free, and the originals take up ${bytes(s.imageBytes + s.videoBytes)}. Files that don't fit will be skipped.`;
const repaired = (s) => s.repaired && `Finished putting ${s.repaired} in place, after an earlier run crashed.`;
const missing = (paintCommand) => ["converto needs ffmpeg 7.1 or newer to convert the 12 videos here, and found 6.1.1.", "Nothing was changed. Update it, then run converto again:", "", paintCommand("  brew upgrade ffmpeg")];
const remaining = (s) => `${files(s.notReached.length, "file")} not reached. Run converto on this ${s.scenario.single ? "file" : "folder"} again to do the rest.`;
const shrunk = (s) => (s.bytes ? s.saved / s.bytes : 0);

// ───────────────────────── A: a conversation down the left-hand side ─────────────────────────

function lookA(app) {
  const s = SCENARIOS[app.scenario], W = Math.min(app.width, 96) - 3, out = [""];
  const rail = c.dim("│"), say = (text = "") => out.push(text ? `${rail}  ${text}` : rail);
  const para = (text, paint = c.plain) => wrap(text, W).forEach((line) => say(paint(line)));
  const node = (mark, text) => { const [first, ...rest] = wrap(text, W); out.push(`${mark}  ${first}`); rest.forEach((line) => say(line)); };

  out.push(`${c.dim("┌")}  ${c.boldBlue("converto")}  ${c.dim(fit(s.target, W - 10))}`);
  say();
  if (s.missing) {
    node(c.red("■"), c.bold("ffmpeg is too old"));
    missing(c.cyan).forEach((line) => (line.startsWith("\x1b") || !line ? say(line) : para(line)));
    out.push(c.dim("└"));
    return out;
  }
  if (s.nothing) {
    node(c.yellow("◆"), c.bold("Nothing to convert"));
    para(`All ${count(s.skipped.reduce((n, [, k]) => n + k, 0))} images and videos here were skipped:`);
    s.skipped.forEach(([why, n]) => say(c.dim(`  ${count(n)} ${why}`)));
    out.push(c.dim("└"));
    return out;
  }
  if (s.repaired) { node(c.yellow("◇"), repaired(s)); say(); }
  node(c.green("◇"), `Found ${found(s)}`);
  say();
  const warn = () => { wrap(spaceWarning(s), W).forEach((line, i) => out.push(`${i ? rail : c.yellow("▲")}  ${c.yellow(line)}`)); say(); };
  if (app.next && s.freeBytes) warn();

  const list = questions(app);
  list.forEach((q, i) => {
    if (app.stage === "ask" && i > app.at) return;
    const pick = chosen(app, q);
    if (app.stage !== "ask" || i < app.at || settled(app, q)) {
      const text = `${pad(q.done, W < 50 ? 0 : 18)}${W < 50 ? ": " : ""}`;
      out.push(`${c.green("◇")}  ${c.dim(text)}${pick.label}${pick.estimate && app.measured >= 1 && W > 60 ? c.dim(`, ${saves(pick.estimate)}`) : ""}`);
      if (settled(app, q) && q.note) wrap(q.note, W - 18).forEach((line) => say(" ".repeat(W < 50 ? 0 : 18) + c.yellow(line)));
      if (i === list.length - 1) say();
      return;
    }
    if (i) say();
    node(c.blue("◆"), c.bold(q.title));
    const labelWidth = Math.max(...q.options.map((o) => o.label.length)) + 3;
    for (const option of q.options) {
      const on = option === pick, tone = option.danger ? c.red : c.boldBlue;
      const estimate = option.estimate && (app.measured < 1 ? c.dim("measuring…") : `${(option.estimate.low < 5 ? c.dim : c.green)(saves(option.estimate))}${c.dim(option.estimate.low < 5 ? "" : `  ${isRough(app) ? "roughly" : "about"} ${byteRange(option.estimate.from, option.estimate.to)}`)}`);
      const head = `${on ? tone("●") : c.dim("○")} ${on ? tone(option.label) : option.label}`;
      if (estimate && W > 66) say(pad(head, labelWidth + 2) + estimate); else { say(head); if (estimate) wrap(estimate.replace("  ", " "), W - 2).forEach((line) => say(`  ${line}`)); }
      wrap(option.text, W - 2).forEach((line) => say(`  ${c.dim(line)}`));
    }
    if (q.note) { say(); para(q.note, c.yellow); }
    if (q.measured) { say(); if (app.measured < 1) para(`${spin(app)} Trying a few images to see how much each choice saves`, c.dim); else para(estimateNote(app) || `The ${s.images > 1 ? "images take" : "image takes"} up ${bytes(s.imageBytes)} now.`, c.dim); }
    out.push(`${c.dim("└")}  ${c.dim(i ? "↑↓ choose   ⏎ next   ← back" : "↑↓ choose   ⏎ next")}`);
  });
  if (app.stage === "ask") return out;

  if (!app.next && s.freeBytes) warn();
  const r = snapshot(app);
  if (app.stage === "run") {
    const unsure = app.next && r.videos.total && !r.videos.done && r.elapsed < 60;
    out.push(`${c.blue(spin(app))}  ${c.bold("Converting")}  ${c.dim(unsure ? (W > 58 ? "working out how long this will take" : "timing…") : `${W > 40 ? "about " : ""}${time(r.eta)} left`)}`);
    const bar = (part, width, tone) => { const fill = Math.min(width, part * width), whole = Math.floor(fill); return tone("━".repeat(whole)) + (whole < width ? (fill - whole > 0.5 ? tone("╸") : c.dim("─")) + c.dim("─".repeat(width - whole - 1)) : ""); };
    const batch = (label, b, tone) => {
      if (!b.total) return;
      say();
      const live = b.active.reduce((n, a) => n + a.file.size * a.part, 0);
      const right = b.over ? "done" : b.total === 1 ? "" : `${count(b.done)} of ${count(b.total)}`;
      say(sides(c.bold(label), `${b.over ? c.green("✓ ") : ""}${right}${app.next && b.counts.failed && W > 38 ? c.red(`  ${count(b.counts.failed)} failed`) : ""}${b.saved && W > (app.next && b.counts.failed ? 50 : 38) ? c.dim("  saved ") + c.green(bytes(b.saved)) : ""}`, W));
      say(bar((b.doneBytes + live) / b.bytes, W, b.over ? c.green : tone));
      if (b.over || !b.active.length) return;
      if (b.active[0].file.kind === "image") {
        const others = b.active.length - 1;
        return say(c.dim(sides(fit(b.active[0].file.name, W - 30) + (others ? ` and ${others} more` : ""), W > 50 ? `about ${time(b.eta)} left` : "", W)));
      }
      const { file, phase, part } = b.active[0];
      const state = phase === "converting" ? `${percent(part)}   ${stamp(file.length * part)} of ${stamp(file.length)}` : phase;
      if (W > 60) { say(sides(c.dim(fit(file.name, W - len(state) - 4)), c.dim(state), W)); if (app.heading) say(sides("", c.dim(`heading for about ${bytes(file.result)}, down from ${bytes(file.size)}`), W)); } else { say(c.dim(fit(file.name, W))); say(c.dim(state)); }
    };
    batch("Images", r.images, c.blue);
    batch(s.videos > 1 ? "Videos" : "Video", r.videos, c.magenta);
    say();
    out.push(`${c.dim("└")}  ${c.dim(W > 50 ? "Ctrl+C stops now and keeps everything finished so far" : W > 38 ? "Ctrl+C stops, and keeps what's done" : "Ctrl+C stops")}`);
    return out;
  }

  if (app.next && s.single && !stopped(app)) {
    const file = [...r.images.finished, ...r.videos.finished][0];
    if (file.outcome === "converted") { node(c.boldGreen("◆"), `${c.bold(app.choices.originals === "keep" ? "The result is " : "Saved ")}${c.boldGreen(bytes(r.saved))}${app.choices.originals === "keep" ? c.bold(" smaller") : ""}${c.dim(` (${percent(shrunk(r))}) in ${time(r.elapsed)}`)}`); para(`${bytes(r.bytes)} is now ${bytes(r.left)}. ${spaceNote(r)}`); }
    else { node(c.yellow("◆"), c.bold(`Left as it was, because the result was ${file.note}`)); para(`${file.name} is still ${bytes(file.size)}.`); }
    out.push(c.dim("└"));
    return out;
  }
  const wide = W > 60, nameWidth = Math.min(46, W - 42);
  const itemise = (title, rows) => {
    if (!rows.length) return;
    node(c.dim("◇"), title);
    rows.forEach(([name, why]) => { if (wide) return say(`${pad(fit(name, nameWidth), nameWidth + 2)}${c.dim(why)}`); say(fit(name, W)); wrap(why, W - 2).forEach((line) => say(c.dim(`  ${line}`))); });
    say();
  };
  const one = (rows, single, many) => (rows.length === 1 ? single : many);
  itemise(`Left as ${one(r.dropped, "it was", "they were")}, because the ${one(r.dropped, "result wasn't", "results weren't")} enough smaller`, (app.next ? [...r.dropped].reverse() : r.dropped).map((f) => [f.name, f.note]));
  itemise(c.yellow("Skipped, because there wasn't room on the disk"), r.noRoom.map((f) => [f.name, bytes(f.size)]));
  itemise(c.red("Failed, with the originals untouched"), r.failed.map((f) => [f.name, f.note]));

  const tell = (mark, n, text) => n && wrap(text, W - 10).forEach((line, i) => say(`${i ? " " : mark} ${c.bold(padLeft(i ? "" : count(n), 6))}  ${line}`));
  const kept = app.next && r.choices.originals === "keep", why = app.lost ? `Stopped early, because ${s.target} was disconnected` : "Stopped early.";
  if (app.lost) node(c.yellow("■"), c.bold(why));
  if (app.next && !r.converted.length) node(app.lost ? rail : c.yellow("◆"), `${stopped(app) && !app.lost ? `${c.bold(why)} ` : ""}${c.bold("Nothing saved")}`);
  else if (kept) { node(c.boldGreen("◆"), `${c.bold("The results are ")}${c.boldGreen(`${bytes(r.freed - r.added)} smaller`)}${c.dim(` (${percent((r.freed - r.added) / r.freed)}) in ${time(r.elapsed)}`)}`); para(`They take up ${bytes(r.added)}, in “${s.name} (converted)”. The originals are still there, so nothing is freed yet.`); }
  else node(app.lost ? rail : stopped(app) ? c.yellow("■") : c.boldGreen("◆"), `${stopped(app) && !app.lost ? c.bold(`${why} `) : ""}${c.bold("Saved ")}${c.boldGreen(bytes(r.saved))}${c.dim(` (${percent(shrunk(r))}) in ${time(r.elapsed)}`)}`);
  if (!kept && !(app.next && !r.converted.length)) para(`${bytes(r.bytes)} is now ${bytes(r.left + r.waiting)}. ${spaceNote(r)}`);
  say();
  tell(c.green("✓"), r.converted.length, "converted");
  const lost = r.converted.filter((f) => f.lostTrack).length, mkv = r.converted.filter((f) => f.becameMkv).length;
  if (app.next) [lost && `${files(lost, "video")} lost a hidden data track, such as motion data`, mkv && `${files(mkv, "video")} became MKV, which QuickTime can't open`].filter(Boolean).forEach((text) => wrap(text, W - 10).forEach((line) => say(`${" ".repeat(10)}${c.dim(line)}`)));
  tell(c.yellow("−"), r.dropped.length, `left as ${one(r.dropped, "it was", "they were")}, listed above`);
  tell(c.red("✗"), r.failed.length, "failed, listed above");
  if (stopped(app)) tell(c.yellow("■"), r.notReached.length, "not reached");
  tell(c.dim("○"), r.skipped.reduce((n, [, k]) => n + k, 0), "skipped");
  const details = [...r.skipped.map(([why, n]) => `${count(n)} ${why}${why === "no room on the disk" ? ", listed above" : ""}`), ...(s.notOpened.length ? [`Not opened: ${s.notOpened.join(", ")}`] : [])];
  details.forEach((text) => wrap(text, W - 10).forEach((line) => say(`${" ".repeat(10)}${c.dim(line)}`)));
  if (stopped(app)) { say(); para(`Run converto on this ${s.single ? "file" : "folder"} again to do the rest.`, c.yellow); }
  out.push(c.dim("└"));
  return out;
}

// ───────────────────────── B: one full-screen board ─────────────────────────

const AURORA = [[38, 178, 170], [64, 140, 240], [150, 105, 240]];
const SUNSET = [[240, 110, 90], [215, 90, 170], [150, 105, 240]];
const DIGITS = { 0: ["█▀█", "█ █", "▀▀▀"], 1: ["▀█ ", " █ ", "▀▀▀"], 2: ["▀▀█", "█▀▀", "▀▀▀"], 3: ["▀▀█", " ▀█", "▀▀▀"], 4: ["█ █", "▀▀█", "  ▀"], 5: ["█▀▀", "▀▀█", "▀▀▀"], 6: ["█▀▀", "█▀█", "▀▀▀"], 7: ["▀▀█", "  █", "  ▀"], 8: ["█▀█", "█▀█", "▀▀▀"], 9: ["█▀█", "▀▀█", "▀▀▀"], ".": [" ", " ", "▀"], "%": ["▀ █", " █ ", "█ ▀"] };
const big = (text) => [0, 1, 2].map((row) => [...text].map((ch) => DIGITS[ch][row]).join(" "));
const center = (text, width) => " ".repeat(Math.max(0, Math.floor((width - len(text)) / 2))) + text;

function panel(title, right, body, width, height) {
  const inner = width - 4;
  const top = `${c.dim("╭─ ")}${title}${c.dim(` ${"─".repeat(Math.max(1, width - len(title) - len(right) - (right ? 8 : 5)))} `.slice(0, right ? undefined : -1))}${right ? `${right}${c.dim(" ─")}` : ""}${c.dim("╮")}`;
  const rows = body.slice(0, height - 2);
  while (rows.length < height - 2) rows.push("");
  return [top, ...rows.map((row) => `${c.dim("│")} ${pad(row, inner)} ${c.dim("│")}`), c.dim(`╰${"─".repeat(width - 2)}╯`)];
}

function mosaic(b, width, rows, app) {
  const columns = Math.floor(width / 2), cells = Math.min(columns * rows, b.total), out = [];
  const order = [...b.finished, ...b.unreached].sort((x, y) => x.start - y.start);
  const active = new Set(b.active.map((a) => a.file)), unreached = new Set(b.unreached);
  let line = "";
  for (let i = 0; i < cells; i++) {
    const slice = order.slice(Math.floor((i * b.total) / cells), Math.floor(((i + 1) * b.total) / cells));
    const isActive = slice.some((f) => active.has(f)), isWaiting = slice.every((f) => unreached.has(f));
    const paint = isActive ? (Math.floor(app.tick * 4 + i) % 2 ? c.bold : c.dim) : isWaiting ? c.dim : slice.filter((f) => f.outcome === "failed").length * 3 >= slice.length ? c.red : slice.filter((f) => f.outcome === "dropped").length * 2 >= slice.length ? c.yellow : c.rgb(mix(AURORA, i / cells));
    line += paint(isWaiting && !isActive ? "·" : "■") + " ";
    if ((i + 1) % columns === 0 || i === cells - 1) { out.push(line); line = ""; }
  }
  return { lines: out, each: Math.round(b.total / cells) };
}

function lookB(app) {
  if (SCENARIOS[app.scenario].nothing) return lookA(app);
  const s = SCENARIOS[app.scenario], W = app.width, H = app.height, out = [];
  const narrow = W < 88;
  const title = sides(` ${gradient("converto", AURORA)}`, c.dim(`${fit(s.target, W - 16)} `), W);
  const fill = (footer) => { while (out.length < H - 1) out.push(""); out.length = H - 1; out.push(footer); return out; };
  out.push(title);

  if (s.missing) {
    const body = ["", c.bold("ffmpeg is too old"), "", ...missing(c.cyan).flatMap((line) => (line.startsWith("\x1b") ? [line] : wrap(line, Math.min(W, 70) - 4))), ""];
    out.push("", ...panel(c.red("Can't start"), "", body, Math.min(W, 70), body.length + 2));
    return fill("");
  }

  if (app.stage === "ask") {
    out.push("");
    const total = s.imageBytes + s.videoBytes, barWidth = W - 2, imagePart = Math.max(s.images ? 1 : 0, Math.round((barWidth * s.imageBytes) / total));
    out.push(" " + gradient("█".repeat(imagePart), AURORA) + gradient("█".repeat(barWidth - imagePart), SUNSET));
    const tags = [s.images && `${c.rgb(AURORA[1])("■")} ${files(s.images, "image")}, ${bytes(s.imageBytes)}`, s.videos && `${c.rgb(SUNSET[1])("■")} ${files(s.videos, "video")}, ${bytes(s.videoBytes)}`].filter(Boolean);
    if (narrow) tags.forEach((tag) => out.push(` ${tag}`)); else out.push(` ${tags.join("     ")}`);
    if (s.repaired) wrap(repaired(s), W - 2).forEach((line) => out.push(` ${c.green(line)}`));
    if (s.freeBytes) wrap(spaceWarning(s), W - 2).forEach((line) => out.push(` ${c.yellow(line)}`));
    out.push("");
    const list = questions(app);
    list.forEach((q, i) => {
      const here = i === app.at, pick = chosen(app, q);
      const chips = q.options.map((o) => { const text = ` ${narrow ? o.short ?? o.label : o.short ?? o.label} `; return o === pick ? (here ? c.button(o.danger ? [190, 50, 50] : [56, 110, 215])(text) : c.bold(`[${text.trim()}]`)) : c.dim(text); });
      const columns = q.options.map((o, k) => (o.estimate && !narrow ? Math.max(len(chips[k]), 18) : len(chips[k])));
      const label = `${here ? c.rgb(AURORA[1], true)("▌") : " "}${here ? c.bold(q.row) : q.row}`;
      if (narrow) { out.push(label); let line = "  "; for (const chip of chips) { if (len(line) + len(chip) > W) { out.push(line); line = "  "; } line += chip + " "; } out.push(line); }
      else out.push(pad(label, 16) + chips.map((chip, k) => pad(chip, columns[k])).join("  "));
      const indent = narrow ? 3 : 17;
      let detail = pick.text;
      if (q.id === "cloud") detail = `${files(s.cloud[0], "file")}, ${bytes(s.cloud[1])}. ${pick.text}`;
      if (pick.estimate) {
        const e = pick.estimate, value = app.measured < 1 ? `${spin(app)} measuring…` : `${narrow ? `${saves(e)}, ` : ""}${isRough(app) ? "roughly" : "about"} ${byteRange(e.from, e.to)}`;
        if (!narrow) {
          let line = " ".repeat(16);
          q.options.forEach((o, k) => { const text = app.measured < 1 ? "…" : saves(o.estimate); line += pad((o === pick ? c.green : c.dim)(` ${text}`), columns[k] + 2); });
          out.push(line);
        }
        wrap(value, W - indent).forEach((line) => out.push(" ".repeat(indent) + c.green(line)));
      }
      if (here || !narrow) wrap(detail, W - indent - 1).forEach((line) => out.push(" ".repeat(indent) + c.dim(line)));
      if (q.measured && estimateNote(app) && app.measured >= 1) wrap(estimateNote(app), W - indent - 1).forEach((line) => out.push(" ".repeat(indent) + c.yellow(line)));
      if (q.note) wrap(q.note, W - indent - 1).forEach((line) => out.push(" ".repeat(indent) + c.yellow(line)));
      if (!narrow || W > 60) out.push("");
    });
    return fill(narrow ? c.dim(" ↑↓ row  ←→ change  ⏎ start") : sides(c.dim(" ↑↓ move   ←→ change   Ctrl+C quit"), `${c.button([56, 110, 215])("  Start  ⏎  ")} `, W));
  }

  const r = snapshot(app), over = app.stage !== "run";
  const [value, unit] = bytes(r.saved).split(" ");
  const small = W < 60;
  out.push("");
  if (over && stopped(app)) out.push(center(c.yellow("Stopped early"), W));
  if (value !== "0") big(value).forEach((row, i) => { const tail = i === 1 ? `  ${c.bold(unit)} saved` : i === 2 ? c.dim(`  ${percent(shrunk(r))} smaller`) : ""; const width = len(row) + 14; out.push(" ".repeat(Math.max(0, Math.floor((W - width) / 2))) + gradient(row, AURORA) + tail); });
  else out.push("", center(c.dim("Nothing saved yet"), W), "");
  const line = over ? `${bytes(r.bytes)} is now ${bytes(r.left + r.waiting)}. ${spaceNote(r)}` : `about ${time(r.eta)} left`;
  out.push("", ...wrap(line, W - 2).map((text) => center(over ? text : c.dim(text), W)), "");

  if (!over) {
    const both = r.images.total && r.videos.total, room = H - out.length - 1;
    const beside = both && !narrow;
    const pw = beside ? Math.floor((W - 1) / 2) : W, ph = beside ? room : both ? [Math.min(small ? 7 : 9, Math.floor(room / 2)), 0] : room;
    if (!beside && both) ph[1] = room - ph[0];
    const imageHeight = beside || !both ? ph : ph[0], videoHeight = beside || !both ? ph : ph[1];
    const tally = (b) => small ? [c.green(`✓ ${count(b.counts.converted)}`), c.yellow(`− ${count(b.counts.dropped)}`), c.red(`✗ ${count(b.counts.failed)}`)].join("  ") : [b.counts.converted && c.green(`${count(b.counts.converted)} converted`), b.counts.dropped && c.yellow(`${count(b.counts.dropped)} dropped`), b.counts.failed && c.red(`${count(b.counts.failed)} failed`), b.counts.skipped && c.dim(`${count(b.counts.skipped)} skipped`)].filter(Boolean).join(c.dim(" · "));
    const imagePanel = () => {
      const b = r.images, m = mosaic(b, pw - 4, Math.max(1, imageHeight - (small ? 4 : 6)), app);
      const body = [...m.lines, "", tally(b) || c.dim("starting…")];
      if (!small) body.push(c.dim(b.over ? "all done" : `${m.each > 1 ? `one square is about ${m.each} images, ` : ""}about ${time(b.eta)} left`));
      return panel(c.bold("Images"), `${count(b.done)} of ${count(b.total)}`, body, pw, imageHeight);
    };
    const videoPanel = () => {
      const b = r.videos, inner = pw - 4, body = [], now = b.active[0];
      if (now) {
        const { file, phase, part } = now;
        body.push(c.bold(fit(file.name.split("/").pop(), inner)));
        const fillCells = Math.round(inner * part);
        body.push(gradient("█".repeat(fillCells), SUNSET, inner) + c.dim("░".repeat(inner - fillCells)));
        body.push(phase === "converting" ? sides(percent(part), c.dim(`${stamp(file.length * part)} of ${stamp(file.length)}`), inner) : c.dim(`${spin(app)} ${phase}`));
        if (b.total === 1) body.push("", sides(c.dim("Original"), bytes(file.size), inner), sides(c.dim("Result so far"), bytes(file.result * part), inner), sides(c.dim("Heading for"), part > 0.02 ? c.green(`about ${bytes(file.result)}`) : c.dim("…"), inner));
      }
      if (b.total > 1) {
        body.push("");
        const rows = Math.max(0, videoHeight - 2 - body.length - 1), order = [...b.finished].reverse();
        order.slice(0, Math.max(0, rows - 1)).forEach((f) => { const right = f.outcome === "converted" ? `${c.dim(`${bytes(f.size)} → `)}${c.green(bytes(f.result))}` : (f.outcome === "failed" ? c.red : c.yellow)(f.outcome); body.push(sides(`${f.outcome === "converted" ? c.green("✓") : f.outcome === "failed" ? c.red("✗") : c.yellow("−")} ${fit(f.name.split("/").pop(), inner - len(right) - 4)}`, right, inner)); });
        const waiting = b.unreached.length - b.active.length;
        if (waiting) body.push(c.dim(`${waiting} waiting, ${small ? "" : "about "}${time(b.eta)} left`)); else if (b.over) body.push(c.dim("all done"));
      }
      return panel(c.bold(b.total > 1 ? "Videos" : "Video"), `${count(b.done)} of ${count(b.total)}`, body, pw, videoHeight);
    };
    if (beside) { const left = imagePanel(), right = videoPanel(); left.forEach((row, i) => out.push(`${row} ${right[i]}`)); }
    else { if (r.images.total) out.push(...imagePanel()); if (r.videos.total) out.push(...videoPanel()); }
    return fill(c.dim(small ? " Ctrl+C stop" : " Ctrl+C stops now and keeps everything finished so far"));
  }

  const skips = r.skipped.reduce((n, [, k]) => n + k, 0);
  const tabs = [
    ["Failed", r.failed.length, c.red, r.failed.map((f) => [f.name, f.note])],
    ["Dropped", r.dropped.length, c.yellow, r.dropped.map((f) => [f.name, f.note])],
    ["Skipped", skips, c.plain, [...r.skipped.map(([why, n, example]) => [`${count(n)} ${why}`, n > 1 ? `such as ${example}` : example]), ...s.notOpened.map((text) => [text, "not opened"])]],
    ["Converted", r.converted.length, c.green, [...r.converted].sort((x, y) => y.size - y.result - x.size + x.result).slice(0, 200).map((f) => [f.name, `${bytes(f.size)} → ${bytes(f.result)}`])],
    ...(stopped(app) ? [["Not reached", r.notReached.length, c.yellow, r.notReached.slice(0, 200).map((f) => [f.name, bytes(f.size)])]] : []),
  ].filter(([, n]) => n);
  const tab = Math.min(app.tab, tabs.length - 1);
  if (stopped(app)) wrap(remaining(r), W - 2).forEach((text) => out.push(center(c.yellow(text), W)));
  let tabLine = " ";
  tabs.forEach(([name, n, tone], i) => { const text = ` ${name} ${count(n)} `; const cell = i === tab ? c.button([56, 110, 215])(text) : tone(text); if (len(tabLine) + len(cell) > W) { out.push(tabLine); tabLine = " "; } tabLine += cell + " "; });
  out.push(tabLine, c.dim("─".repeat(W)));
  const rows = tabs[tab][3], room = H - out.length - 1;
  app.scroll = Math.min(app.scroll, Math.max(0, rows.length - room));
  rows.slice(app.scroll, app.scroll + room).forEach(([name, why]) => { const reason = fit(why, Math.floor(W * 0.5)); out.push(sides(` ${fit(name, W - len(reason) - 4)}`, `${c.dim(reason)} `, W)); });
  return fill(c.dim(W < 72 ? " ←→ lists  ↑↓ scroll  q quit" : " ←→ switch list   ↑↓ scroll   q close, leaving a short summary behind"));
}

// ───────────────────────── C: the folder is a bar, and it shrinks ─────────────────────────

const EMBER = [236, 120, 60];
const ember = c.rgb(EMBER), emberBold = c.rgb(EMBER, true);

function meltBar(kept, waiting, gone, width) {
  const total = kept + waiting + gone || 1;
  const a = Math.round((kept / total) * width), g = Math.round((gone / total) * width);
  return ember("█".repeat(a)) + c.dim("▒".repeat(Math.max(0, width - a - g))) + c.dim("·".repeat(g));
}

function lookC(app) {
  if (SCENARIOS[app.scenario].nothing) return lookA(app);
  const s = SCENARIOS[app.scenario], W = Math.min(app.width, 100) - 4, out = [""], say = (text = "") => out.push(text ? `  ${text}` : "");
  const small = W < 64, para = (text, paint = c.plain) => wrap(text, W).forEach((line) => say(paint(line)));
  if (s.missing) { say(c.bold("Can't start: ffmpeg is too old")); say(); missing(ember).forEach((line) => (line.startsWith("\x1b") || !line ? say(line) : para(line))); return out; }
  if (s.repaired) { para(repaired(s), c.dim); say(); }

  const list = questions(app);
  if (app.stage === "ask") {
    const q = list[app.at], pick = chosen(app, q);
    say(sides(c.bold(fit(s.target, W - 8)), c.dim(`${app.at + 1} of ${list.length}`), W));
    para(found(s), c.dim);
    say();
    const past = list.slice(0, app.at).map((p) => (chosen(app, p).short ?? chosen(app, p).label));
    if (past.length) { para(past.join("  ›  "), ember); say(); }
    if (q.measured && app.measured < 1) {
      para("Trying a few images to see what you'd save", c.bold);
      say();
      const width = Math.min(W, 60), at = Math.round(width * app.measured);
      say(ember("█".repeat(at)) + c.dim("▒".repeat(width - at)));
      return out;
    }
    para(q.title, c.bold);
    say();
    const barWidth = small ? W - 2 : Math.min(44, W - 57);
    if (q.measured) { const now = c.dim("█".repeat(barWidth)); if (small) { say(`  Now, ${bytes(s.imageBytes)}`); say(`  ${now}`); } else say(`  ${pad("Now", 19)}${now}  ${bytes(s.imageBytes)}`); say(); }
    for (const option of q.options) {
      const on = option === pick, tone = option.danger ? c.red : emberBold, head = `${on ? tone("›") : " "} ${on ? tone(option.label) : option.label}`;
      if (option.estimate) {
        const e = option.estimate, solid = Math.round((barWidth * (100 - e.high)) / 100), maybe = Math.round((barWidth * (e.high - e.low)) / 100);
        const bar = pad((on ? ember : c.plain)("█".repeat(solid)) + (on ? ember : c.dim)("▒".repeat(maybe)), barWidth), size = byteRange(e.from, e.to);
        if (small) { say(head); say(`  ${bar}`); say(`  ${c.bold(saves(e))}${c.dim(e.low < 5 ? "" : `, ${size}`)}`); }
        else say(`${pad(head, 21)}${bar}  ${on ? c.bold(saves(e)) : saves(e)}${c.dim(e.low < 5 ? "" : `, ${size}`)}`);
        wrap(option.text, W - (small ? 2 : 21)).forEach((line) => say(" ".repeat(small ? 2 : 21) + c.dim(line)));
        say();
      } else { say(head); wrap(option.text, W - 2).forEach((line) => say(`  ${c.dim(line)}`)); say(); }
    }
    if (q.note) { para(q.note, c.dim); say(); }
    if (q.measured && estimateNote(app)) { para(estimateNote(app), c.dim); say(); }
    say(c.dim(app.at ? "↑↓ choose   ⏎ next   ← back" : "↑↓ choose   ⏎ next"));
    return out;
  }

  const r = snapshot(app);
  say(c.bold(fit(s.target, W)));
  para(list.map((q) => chosen(app, q).short ?? chosen(app, q).label).join("  ›  "), ember);
  if (s.freeBytes) para(spaceWarning(s), c.yellow);
  say();
  const notable = [...r.images.finished, ...r.videos.finished].filter((f) => f.outcome !== "converted" || f.kind === "video").sort((a, b) => a.end - b.end);
  const log = (f) => {
    const good = f.outcome === "converted", why = good ? `${bytes(f.size)} → ${bytes(f.result)}` : f.note, mark = good ? c.green("✓") : f.outcome === "failed" ? c.red("✗") : c.yellow("=");
    const tone = good ? c.dim : f.outcome === "failed" ? c.red : c.yellow;
    if (small) { say(`${mark} ${fit(f.name, W - 2)}`); wrap(why, W - 2).forEach((line) => say(`  ${tone(line)}`)); return; }
    const nameWidth = Math.min(46, W - 42); say(`${mark} ${pad(fit(f.name, nameWidth), nameWidth + 2)}${tone(why)}`);
  };
  notable.forEach(log);
  if (notable.length) say();

  if (app.stage === "run") {
    const batch = (label, b) => {
      if (!b.total) return;
      let kept = b.left, waiting = b.waiting, gone = b.saved;
      for (const { file, part } of b.active) { if (file.outcome !== "converted") continue; kept += file.result * part; waiting -= file.size * part; gone += (file.size - file.result) * part; }
      const right = gone > 1e6 ? `${ember(`−${bytes(gone)}`)}` : c.dim("nothing yet");
      say(sides(`${c.bold(label)}  ${b.total === 1 ? "" : c.dim(`${count(b.done)} of ${count(b.total)}`)}`, right, W));
      say(meltBar(kept, waiting, gone, W));
      if (b.over) { say(c.dim(`Done: ${bytes(b.bytes)} is now ${bytes(b.left)}`)); say(); return; }
      const now = b.active[0];
      if (now?.file.kind === "video") {
        const state = now.phase === "converting" ? `${percent(now.part)}, at ${stamp(now.file.length * now.part)} of ${stamp(now.file.length)}` : now.phase;
        if (small) { say(fit(now.file.name, W)); say(c.dim(state)); say(c.dim(`about ${time(b.eta)} left`)); }
        else say(sides(`${fit(now.file.name, W - len(state) - 26)}  ${c.dim(state)}`, c.dim(`about ${time(b.eta)} left`), W));
      } else if (now) say(sides(c.dim(fit(now.file.name, W - 22)), c.dim(small ? time(b.eta) : `about ${time(b.eta)} left`), W));
      say();
    };
    batch("Images", r.images);
    batch(s.videos > 1 ? "Videos" : "Video", r.videos);
    para(`${ember("█")} ${c.dim("kept")}   ${c.dim("▒ still to do")}   ${c.dim("· gone")}`);
    return out;
  }

  if (stopped(app)) { para(`Stopped early, with ${remaining(r)}`, c.yellow); say(); }
  const width = small ? W : Math.min(60, W - 24), after = r.left + r.waiting, kept = Math.max(1, Math.round((after / r.bytes) * width));
  if (small) { say(`Before, ${bytes(r.bytes)}`); say(c.dim("█".repeat(width))); say(`After, ${bytes(after)}`); say(ember("█".repeat(kept)) + c.dim("·".repeat(width - kept))); }
  else { say(`Before  ${c.dim("█".repeat(width))}  ${bytes(r.bytes)}`); say(`After   ${ember("█".repeat(kept))}${c.dim("·".repeat(width - kept))}  ${bytes(after)}`); }
  say();
  para(`${emberBold(`${bytes(r.saved)} saved`)}, ${percent(shrunk(r))} smaller, in ${time(r.elapsed)}.`);
  para(spaceNote(r));
  say();
  const row = (n, text) => n && wrap(text, W - 8).forEach((line, i) => say(`${padLeft(i ? "" : count(n), 6)}  ${line}`));
  row(r.converted.length, "converted");
  row(r.dropped.length, `left as ${r.dropped.length === 1 ? "it was" : "they were"}, because the result wasn't enough smaller ${c.yellow("(= above)")}`);
  row(r.failed.length, `failed, with the original${r.failed.length === 1 ? "" : "s"} untouched ${c.red("(✗ above)")}`);
  const skips = r.skipped.reduce((n, [, k]) => n + k, 0);
  row(skips, `never tried: ${r.skipped.map(([why, n]) => `${count(n)} ${why}`).join(", ")}`);
  if (s.notOpened.length) para(`        Not opened: ${s.notOpened.join(", ")}`, c.dim);
  return out;
}

// What stays in the terminal's history once converto exits.
export function leftBehind(app) {
  if (app.variant !== "B" || !["done", "stopped"].includes(app.stage)) return LOOKS[app.variant].render(app);
  const r = snapshot(app);
  return [`${gradient("converto", AURORA)}  ${c.bold(`${bytes(r.saved)} saved`)}, ${percent(shrunk(r))} smaller. ${spaceNote(r)}`, `          ${count(r.converted.length)} converted, ${count(r.dropped.length)} dropped, ${count(r.failed.length)} failed, ${count(r.skipped.reduce((n, [, k]) => n + k, 0))} skipped${stopped(app) ? `, ${count(r.notReached.length)} not reached` : ""}`];
}

export const LOOKS = { A: { name: "Conversation", render: lookA }, B: { name: "Board", render: lookB }, C: { name: "Shrinking bar", render: lookC } };

export function render(app) {
  const lines = LOOKS[app.variant].render(app);
  if (app.variant === "B") return lines;
  const most = Math.max(0, lines.length - app.height);
  app.scroll = Math.min(app.scroll, most);
  const end = lines.length - app.scroll;
  return lines.slice(Math.max(0, end - app.height), end);
}
