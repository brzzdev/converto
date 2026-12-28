# Prototype: converto's screens

Throwaway code for [What should the prompts, progress, and summary look like?](https://github.com/brzzdev/converto/issues/18). It converts nothing, the files and timings are made up, and this branch is never merged.

Look A, the conversation, was chosen. B and C are kept as the ones turned down.

- In a terminal: `node prototype/terminal-look/run.mjs`
- As a page: `node prototype/terminal-look/build-page.mjs screens.html`, then open `screens.html`

It leaves out three agreed details: the bell at the end of a run, `NO_COLOR`, and the "Nothing was changed" line after quitting early.
