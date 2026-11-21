---
name: run-organize
description: Launch the Organize Tauri app and drive it through WebDriver to check a UI change in the real app (click, read text, run JS, screenshot).
---

# Run and drive Organize

Uses `tauri-driver` (W3C WebDriver) via `driver.mjs`; no npm deps.

## Setup

- `cargo install tauri-driver --locked`; on Linux also `WebKitWebDriver` (package `webkit2gtk-driver`).
- Build the binary the driver launches: `cd src-tauri && cargo build --release`
  (rebuild after UI changes; `ui/` is embedded). Override with `ORGANIZE_APP=/path/to/binary`.
- Needs `$DISPLAY`. Headless: `Xvfb :99 & export DISPLAY=:99`. Without Xvfb the window opens on the real screen.

## Use

Call `node .claude/skills/run-organize/driver.mjs <cmd>` each time (one command per call):

```bash
D() { node .claude/skills/run-organize/driver.mjs "$@"; }
D up                                 # start driver + app
D root /path/to/test/folder          # set folder (skips native dialog)
D click '#analyze'; D wait '#groups .card' 20000
D eval 'return $("totals").innerText'
D ss shot.png
D down                               # always stop when done
```

## Limits

- Native dialogs (Choose folder…, Browse…) can't be driven; `root` sets the page state instead.
- Because `root` skips the dialog, the asset-protocol scope isn't granted: image previews won't load.
- Analyze writes `.organize-cache.json` and Apply writes undo logs into the folder; use a throwaway copy.
