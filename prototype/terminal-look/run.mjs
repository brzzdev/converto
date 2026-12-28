// PROTOTYPE, throwaway: node prototype/terminal-look/run.mjs
import { stdin, stdout } from "node:process";
import { SCENARIOS, c, key, newApp, pad, step } from "./kit.mjs";
import { LOOKS, leftBehind, render } from "./looks.mjs";

if (!stdin.isTTY || !stdout.isTTY) { console.error("Run this in a terminal."); process.exit(1); }
const app = newApp();
const ids = Object.keys(SCENARIOS);
const restart = (changes) => Object.assign(app, { stage: "ask", at: 0, progress: 0, measured: 0, scroll: 0, tab: 0, choices: {} }, changes);

function draw() {
  app.width = stdout.columns;
  app.height = stdout.rows - 1;
  const lines = render(app);
  while (lines.length < app.height) lines.push("");
  const hints = [`1 2 3 look: ${LOOKS[app.variant].name}`, `s folder: ${SCENARIOS[app.scenario].label}`, "r restart", "f skip ahead", "q quit"];
  let bar = " ";
  for (const hint of hints) { if (bar.length + hint.length + 3 > app.width) break; bar += `${hint}   `; }
  stdout.write(`\x1b[?2026h\x1b[H${lines.map((line) => `${line}\x1b[K`).join("\r\n")}\r\n\x1b[7m${pad(bar, app.width)}\x1b[0m\x1b[?2026l`);
}

function leave() {
  stdout.write("\x1b[?25h\x1b[?1049l");
  stdin.setRawMode(false);
  if (["done", "stopped"].includes(app.stage)) console.log(leftBehind(app).join("\n"));
  process.exit(0);
}

const KEYS = { "\x1b[A": "up", "\x1b[B": "down", "\x1b[C": "right", "\x1b[D": "left", "\r": "enter" };
stdout.write("\x1b[?1049h\x1b[?25l");
stdin.setRawMode(true);
stdin.on("data", (data) => {
  const text = data.toString();
  if (text === "q") return leave();
  if (text === "\x03") return app.stage === "run" ? (key(app, "stop"), draw()) : leave();
  if ("123".includes(text)) app.variant = "ABC"[text - 1], (app.scroll = 0);
  if (text === "s") restart({ scenario: ids[(ids.indexOf(app.scenario) + 1) % ids.length] });
  if (text === "r") restart({});
  if (text === "f" && app.stage === "ask") app.measured = 1;
  if (text === "f" && app.stage === "run") app.progress += 0.1;
  if (KEYS[text]) key(app, KEYS[text]);
  draw();
});
setInterval(() => { step(app, 0.1); draw(); }, 100);
draw();
