const THEMES = {
  Dark: { bg: "#010409", fg: "#e6edf3", 31: "#ff7b72", 32: "#3fb950", 33: "#d29922", 34: "#58a6ff", 35: "#bc8cff", 36: "#39c5cf", 90: "#6e7681" },
  Light: { bg: "#ffffff", fg: "#1f2328", 31: "#cf222e", 32: "#116329", 33: "#4d2d00", 34: "#0969da", 35: "#8250df", 36: "#1b7c83", 90: "#57606a" },
};
const $ = (id) => document.getElementById(id);
const app = newApp({ width: 100, measured: 0 });
let theme = "Dark";
const escapeText = (text) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;");
const toHtml = (line) => line.replace(/\x1b\[([\d;]+)m([^\x1b]*)\x1b\[0m|([^\x1b]+)/g, (_, code, styled, plain) => {
  if (plain !== undefined) return escapeText(plain);
  const parts = code.split(";").map(Number), css = [];
  for (let i = 0; i < parts.length; i++) {
    if (parts[i] === 1) css.push("font-weight:700");
    else if (parts[i] === 38 || parts[i] === 48) { css.push(`${parts[i] === 38 ? "color" : "background"}:rgb(${parts.slice(i + 2, i + 5)})`); i += 4; }
    else css.push(`color:${THEMES[theme][parts[i]]}`);
  }
  return `<span style="${css.join(";")}">${escapeText(styled)}</span>`;
});

const reset = (changes) => Object.assign(app, { at: 0, progress: 0, measured: 0, scroll: 0, tab: 0, stage: "ask", paused: false }, changes);
const SCREENS = { Questions: () => reset({}), Progress: () => reset({ stage: "run", measured: 1 }), Summary: () => reset({ stage: "done", measured: 1 }), "Stopped early": () => reset({ stage: "stopped", progress: 0.62, measured: 1 }) };
const screenNow = () => ({ ask: "Questions", run: "Progress", done: "Summary", stopped: "Stopped early" })[app.stage];

function buttons(id, entries) {
  for (const [label, act, on] of entries) {
    const button = document.createElement("button");
    button.textContent = label;
    button.onclick = () => { act(); draw(); };
    button.isOn = on;
    $(id).append(button);
  }
}
buttons("look", Object.entries(LOOKS).map(([id, look]) => [`${id}  ${look.name}`, () => { app.variant = id; app.scroll = 0; app.at = Math.min(app.at, questions(app).length - 1); }, () => app.variant === id]));
buttons("screen", Object.entries(SCREENS).map(([label, act]) => [label, act, () => screenNow() === label]));
buttons("width", [["Wide", 100], ["Standard", 80], ["Narrow", 44]].map(([label, width]) => [`${label} ${width}`, () => { app.width = width; }, () => app.width === width]));
buttons("theme", Object.keys(THEMES).map((name) => [name, () => { theme = name; }, () => theme === name]));
buttons("keys", [["↑", "up"], ["↓", "down"], ["←", "left"], ["→", "right"], ["Enter", "enter"], ["Ctrl+C", "stop"]].map(([label, name]) => [label, () => key(app, name)]));
buttons("keys", [["Pause", () => { app.paused = !app.paused; }, () => !!app.paused]]);
for (const [id, scenario] of Object.entries(SCENARIOS)) $("scenario").add(new Option(scenario.label, id));
$("scenario").onchange = (event) => { const act = SCREENS[screenNow()]; app.scenario = event.target.value; app.choices = {}; act(); draw(); };
$("progress").oninput = (event) => { app.stage = "run"; app.paused = true; app.progress = Math.min(0.999, event.target.value / 1000); draw(); };
$("term").onkeydown = (event) => {
  const name = { ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right", Enter: "enter" }[event.key] ?? (event.ctrlKey && event.key === "c" ? "stop" : null);
  if (!name) return;
  event.preventDefault();
  key(app, name);
  draw();
};
const HINTS = {
  ask: { B: "Every question is on one screen. Click the terminal to use your keyboard.", other: "One question at a time. Click the terminal to use your keyboard." },
  run: { other: "A whole run plays in 30 seconds. Images fill the first half, because they finish long before the videos. Drag the slider to jump." },
  done: { B: "Left and right switch lists. Up and down scroll.", other: "Up and down scroll back, as your terminal would." },
};
function draw() {
  for (const button of document.querySelectorAll("button")) if (button.isOn) button.setAttribute("aria-pressed", button.isOn());
  const lines = render(app);
  while (lines.length < app.height) lines.push("");
  const t = THEMES[theme], room = document.body.clientWidth - 32 - 22;
  $("frame").style.setProperty("--bg", t.bg);
  $("frame").style.setProperty("--fg", t.fg);
  $("term").style.fontSize = `${Math.min(13, Math.floor((room / app.width / 0.6187) * 20) / 20)}px`;
  $("term").innerHTML = lines.map((line) => pad(line, app.width)).map(toHtml).join("\n");
  $("progress").value = app.progress * 1000;
  const hint = HINTS[app.stage === "stopped" ? "done" : app.stage];
  $("hint").textContent = SCENARIOS[app.scenario].missing ? "converto checks its tools first, so this is all you'd see." : hint[app.variant] ?? hint.other;
}
setInterval(() => { step(app, 0.1); draw(); }, 100);
draw();
/*START*/
