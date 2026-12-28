// PROTOTYPE, throwaway: node build-page.mjs out.html, for clicking through the looks in a browser.
import { readFileSync, writeFileSync } from "node:fs";
const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8").replace(/^import .*$/gm, "").replace(/^export \{.*$/gm, "").replace(/^export /gm, "");
const code = ["data.mjs", "kit.mjs", "looks.mjs", "page.js"].map(read).join("\n");
writeFileSync(process.argv[2], readFileSync(new URL("page.html", import.meta.url), "utf8").replace("/*CODE*/", () => code.replaceAll("</script", "<\\/script")));
