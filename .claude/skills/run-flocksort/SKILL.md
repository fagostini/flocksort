---
name: run-flocksort
description: Launch the Flocksort Tauri app and drive it through WebDriver to check a UI change in the real app (click, read text, run JS, screenshot).
---

# Run and drive Flocksort

Uses `tauri-driver` (W3C WebDriver) via `driver.mjs`; no npm deps.

## Setup

- `cargo install tauri-driver --locked`; on Linux also `WebKitWebDriver` (package `webkit2gtk-driver`).
- Build the binary the driver launches: `cd src-tauri && cargo build --release`
  (rebuild after UI changes; `ui/` is embedded). Override with `FLOCKSORT_APP=/path/to/binary`.
- Needs `$DISPLAY`. Headless: `Xvfb :99 & export DISPLAY=:99`. Without Xvfb the window opens on the real screen.

## Use

Call `node .claude/skills/run-flocksort/driver.mjs <cmd>` each time (one command per call):

```bash
D() { node .claude/skills/run-flocksort/driver.mjs "$@"; }
D up                                 # start driver + app
D root /path/to/test/folder          # set folder (skips native dialog)
D click '#analyze'; D wait '#list .row' 20000   # then: D click '.row-pick' (a group) or '#overview' (the map)
D eval 'return $("totals").innerText'
D ss shot.png
D down                               # always stop when done
```

## Limits

- Native dialogs (Choose folder…, Browse…) can't be driven; `root` sets the page state instead.
- Because `root` skips the dialog, the asset-protocol scope isn't granted: image previews won't load.
- Analyze writes `.flocksort-cache.json` and Apply writes undo logs into the folder; use a throwaway copy.
