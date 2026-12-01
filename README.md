<div align="center">

<img src="src-tauri/icons/icon.png" alt="Flocksort icon" width="128" height="128">

# Flocksort

**Offline file re-organiser: tidy large, messy folders by grouping files that belong together.**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg?logo=rust)](https://rustup.rs)
[![Tauri 2](https://img.shields.io/badge/Tauri-2-24C8DB.svg?logo=tauri&logoColor=white)](https://tauri.app)
![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey.svg)
![Offline](https://img.shields.io/badge/network-offline-success.svg)

[Features](#features) · [Requirements](#requirements) · [Installation](#installation) · [Usage](#usage) · [Command line](#command-line) · [How it works](#how-it-works) · [Limitations](#limitations)

</div>

---

A desktop app that helps tidy up large, messy folders. It scans a folder, groups files that belong together (by **type**, **name** and **content**) and proposes where to move them, either into a folder where similar files already live or into a new folder named after the group.

- 🔌 **Fully offline**: no cloud and no AI service. The only network access is the optional one-time download of the meaning model, and only when you click **Download model**.
- 🗑️ **Deletes only when you ask**: deleting is an explicit per-file choice, and deleted files go to the system Trash, so they can be recovered.
- 🧭 **You stay in control**: nothing changes until you review and confirm, and every move can be undone.

Built with Rust + [Tauri 2](https://tauri.app). The frontend is plain HTML/CSS/JS with no npm or build step.

## Quick start

```bash
git clone https://github.com/fagostini/flocksort.git
cd flocksort/src-tauri
cargo run --release
```

Needs Rust 1.85+ and the [platform prerequisites](#requirements). The first time, try it on a *copy* of a messy folder.

---

## Features

### 🧩 Grouping

- Groups files by **type family**: documents, spreadsheets, presentations, images, audio, video, archives, code. Different types are never mixed.
- Matches files by **name similarity**: names are split into words, and numbers, dates and noise words (`copy`, `final`, `v2`, `IMG`, `DSC`, …) are ignored, so `Invoice_Enel_2024_01.pdf` and `invoice-enel-march final.pdf` match.
- Matches files by **content similarity**: reads text from PDF, DOCX, XLSX, PPTX, ODT, ODS, ODP, EPUB, EML, TXT, MD, CSV, TEX and RTF.
- **Adjustable similarity threshold**: a slider sets how loose or strict the groups are.
- **Group by meaning** (optional): a small multilingual AI model, run locally, also groups files that are about the same thing in different words or languages (an Italian *bolletta luce* with an English *electricity bill*).
- **OCR for scans and photos of documents** (optional, off by default): with `tesseract` installed, images and PDFs without a text layer are read by OCR, so a scanned invoice groups with the other invoices.
- **Advanced settings** (remembered): when a folder counts as a group's existing home, when year subfolders start, and name patterns to ignore (`*.tmp`, `Backup*`).
- **Automatic group names** from the most typical words in each group (e.g. *Invoice Enel*, *Holiday Rome*).

### 📂 Proposals

- **Move to existing folder:** stragglers join the folder where most similar files already are.
- **Create new folder:** scattered files, or files mixed into a cluttered folder like `Downloads`, get their own folder.
- **Year subfolders** for large groups spanning several years (EXIF capture date for photos).
- **Sort loose files by type:** files at the top level with nothing similar go to `Documents/`, `Images/`, … (optional).
- Every proposal explains **why** it was made and shows a **similarity score** (hover the group's name and icon).

### 👀 Review & control

- One colour-coded card per group whose header reads as a single line: *N files from X* **→** *folder Y*.
- **Folders after the change**: an optional panel above the groups shows the resulting folder tree (+ in, − out, **new** folders), updated as you edit.
- **Previews on demand**: off by default (fast, and nothing is loaded until you ask). Turn them on with the **Previews** switch in the toolbar (remembered between sessions). Photos use the small thumbnail embedded by the camera when there is one (fast in big photo folders, and the only preview for HEIC and RAW files); PDFs show their first page (with `pdftoppm` installed) and other documents the first lines of their text. Previews load only as tiles scroll into view. A full-size viewer (←/→ to browse) is available any time by clicking an image tile.
- **Side-by-side comparison**: for "join existing folder" proposals, the files already in that folder are shown under the files to move.
- **Destination folder**: click the folder name in the card header to type a path, or the folder icon next to it to pick one with the system dialog. Only folders inside the chosen folder are accepted.
- **Cards start collapsed**, one line each, so the list is easy to scan; expand a card to see its files, or **Expand / Collapse** all from the toolbar. Files already set to Keep (e.g. remembered from last time) fold into a "N files kept where they are" section inside the card, and groups you skipped last time are listed apart at the bottom, collapsed, so the new proposals come first.
- Per-file **Move / Keep / Delete** choice (shown when you point at a file, and always on files not simply moving), per-group on/off switch, bulk include/skip, and filter chips by proposal type. The card's **⋯** menu holds **Set all**, **Merge into…** and **Remember**.
- **Edit groups**: drag a file onto another card to move it there, or use the file's **Group…** menu (keyboard-friendly), which also offers **New group** to split it off. **Merge into…** (card **⋯** menu) moves all its files into another group. Moved files go into the destination group's folder.
- **Rules**: tick **Remember** in a group's **⋯** menu and, after you apply, files of that type whose names contain the same words (e.g. *invoice enel*) are proposed for that folder on every later Analyze, first and in their own *Matches your rule* cards. You still review everything. Rules live in the folder (`.flocksort-rules.json`); see or forget them under **Advanced**, or with `flocksort-cli rules`.
- **Watch mode** (optional, while the app is open): **Watch this folder** moves *new* files (created after watching started; files moved around by you, apply or undo are never treated as new) that match a rule automatically, once they've been unchanged for a minute. Files that were there when watching started are never touched, nothing is deleted or overwritten, and each batch can be undone like any apply. `flocksort-cli watch <folder>` does the same from a terminal.
- **Remembers kept files** per folder: files you chose to keep are pre-set to Keep on the next scan.
- **Delete duplicates**: files already in the destination can be marked **Delete** too, e.g. after spotting a duplicate in the comparison row.
- Running total at the bottom ("11 files will be moved into 4 folders · 1 file will be deleted") and a confirmation dialog with a before/after folder tree (files in and out per folder, folders to be created marked **new**) and, separately in red, every file to delete.

### 🛡️ Safety

- **Nothing is deleted unless you choose Delete** for that file, and deleted files go to the **system Trash / Recycle Bin**, not removed permanently.
- **Undo** for every apply's moves, repeatable to go back several steps, and retryable if partially blocked. Deleted files are restored from the system Trash.
- No overwrites: name clashes get a ` (1)` suffix.
- Moves cannot leave the chosen folder.
- Hidden files, symlinks and dev folders (`node_modules`, `target`, …) are left alone.
- Corrupt or encrypted files are skipped gracefully; the scan never aborts.

### ✨ Other

- 100% offline and local; no account or network needed.
- Light and dark theme follow the system; keyboard navigable.
- **Progress bar with stages** (Count files → Read names & contents → Group similar files) showing "1,240 of 8,500 · 14%". It appears only for jobs longer than 0.4 seconds.
- **Cancel** a running scan (nothing changes), apply (stops before the next file; moves already done stay and can be undone) or undo (files not yet restored stay in the undo log; run Undo again to finish).
- Responsive UI: all work runs in the background.
- **Command-line tool** `flocksort-cli` (plan / apply / undo) using the same engine, for scripting and headless use.

---

## Requirements

| | |
|---|---|
| Rust toolchain | stable, **1.85 or newer** (developed with 1.100). Install via [rustup](https://rustup.rs). |
| Linux | WebKitGTK 4.1 and related system libraries (see below) |
| macOS | Xcode Command Line Tools (`xcode-select --install`) |
| Windows | Microsoft C++ Build Tools and WebView2 (preinstalled on Windows 10/11) |

Linux system packages (Debian/Ubuntu):

```bash
sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
  libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
```

For other distributions see [Tauri prerequisites](https://tauri.app/start/prerequisites/).

Optional, for OCR and PDF page previews (detected at runtime; the app works without them):

```bash
sudo apt install tesseract-ocr tesseract-ocr-ita poppler-utils   # add tesseract-ocr-<lang> per language
```

On macOS: `brew install tesseract tesseract-lang poppler`. On Windows, install Tesseract and poppler and put both on `PATH`.

The Tauri CLI is only needed to build installers (`cargo install tauri-cli --version '^2' --locked`).

## Installation

### Linux packages

Download the package for your distribution from the [latest release](https://github.com/fagostini/flocksort/releases/latest). Each one installs the app (with a menu entry) and the `flocksort-cli` command.

| Distribution | Package | Install |
|---|---|---|
| Debian, Ubuntu, Linux Mint, Pop!_OS | `.deb` | `sudo apt install ./Flocksort_<version>_amd64.deb` |
| Fedora, RHEL, openSUSE | `.rpm` | `sudo dnf install ./Flocksort-<version>-1.x86_64.rpm` (openSUSE: `sudo zypper install`) |
| Arch, Manjaro and any other | `.AppImage` | `chmod +x Flocksort_<version>_amd64.AppImage && ./Flocksort_<version>_amd64.AppImage` |

For OCR and PDF page previews, also install `tesseract` and `poppler-utils` (optional, see [Requirements](#requirements)). The packages are built on Ubuntu 24.04 for x86-64, so they need a distribution of the same age or newer.

The window header shows the version and the commit it was built from, e.g. *Flocksort 0.1.0 (414d974)*; please include it when reporting a bug.

### From source

```bash
git clone https://github.com/fagostini/flocksort.git
cd flocksort/src-tauri
cargo build --release
```

The binary is written to `src-tauri/target/release/flocksort`. Copy it anywhere on your `PATH`, or run it from there.

### Building installers

```bash
cd src-tauri
cargo tauri build
```

Bundles for the current platform are written to `src-tauri/target/release/bundle/` (`.deb`, `.rpm`, `.AppImage` on Linux; `.app`, `.dmg` on macOS; `.msi`, `.exe` on Windows). Installers must be built on the platform they target. To build only some Linux formats, pass e.g. `--bundles deb,rpm,appimage`.

To publish a release: bump `version` in `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`, commit, build, then `gh release create v<version> src-tauri/target/release/bundle/{deb/*.deb,rpm/*.rpm,appimage/*.AppImage}`.

If you change the icon, regenerate all sizes from a 1024×1024 PNG with `cargo tauri icon path/to/icon.png`.

### Development

Run it directly:

```bash
cd src-tauri
cargo run
```

Run the tests:

```bash
cd src-tauri
cargo test
```

## Usage

> [!TIP]
> The first time, try it on a *copy* of a messy folder.

1. **Choose folder…**: pick the folder to tidy (e.g. `Downloads`, `Documents`).
2. **Adjust the settings** (optional):
   - **Similarity** (0.2–0.9, default 0.5): lower values make bigger, looser groups; higher values make smaller, stricter groups.
   - **Sort loose top-level files into type folders**: files directly in the chosen folder that are similar to nothing else go to `Documents/`, `Images/`, `Spreadsheets/`, …
   - **Advanced**: see below.

   <details>
   <summary><b>Advanced settings</b></summary>

   A group joins an existing folder when that folder holds at least *X%* of the group (default 50) and the group is at least *Y%* of that folder (default 33); new folders of at least *N* files (default 15) spanning several years get year subfolders; **Read text from scans and photos (OCR, slow)** runs `tesseract` on images and on PDFs with no text layer (first 2 pages), in every language installed; results are cached, so only new files are slow next time. **Group by meaning too** asks before downloading the model (once, into the app's data folder, shown under the option; a progress bar shows the download); after that it runs offline. Pick the **Standard model** (240 MB, fast) or the **Large model** (1.1 GB, more accurate, slower); each is downloaded separately the first time it's used. It adds an *Understand meaning* step to Analyze (fast after the first scan, thanks to the cache). **Ignore** takes comma-separated name patterns (`*` and `?`, case-insensitive) matched against file and folder names. **Reset** restores the defaults.

   </details>

3. **Analyze**: the folder is scanned in three stages: count files, read names & contents, group similar files. On large folders a progress bar shows the current stage and percentage; **Cancel** stops the scan without changing anything.
4. **Folders are kept whole at first.** Every subfolder of the chosen folder is proposed as one unit, judged by all files anywhere inside it, so a tidy folder moves as a whole instead of being split up, and loose files similar to a folder are proposed to join it. Click a folder in the **kept whole** list (or **Look inside** on a folder tile) to have its own contents proposed one by one; its subfolders then become units in turn. **Look inside all** works file by file everywhere. Folders can be moved or kept, not deleted. The command-line tool always works file by file.
5. **Review the proposals.** Cards start collapsed, one line per group. Open **Folders after the change** for the resulting tree at a glance. Each card shows:
   - its name (the most typical words in the group, e.g. *Invoice Enel*), and a switch to include or skip the whole group
   - the kind of proposal (colour-coded):
     - 🟩 **Move to existing folder**: most of the group already lives in one folder, so the stragglers join it.
     - 🟧 **Create new folder**: the files are scattered, or mixed with unrelated files, so a new folder is proposed inside the deepest folder they share. Groups of 15+ files spanning several years are split into year subfolders (EXIF date for photos, modification date otherwise).
     - 🟪 **Sort by type**: loose top-level files with nothing similar.
   - why it was proposed and how similar the files are (hover the name and icon)
   - the plan, in the header: *N files from …* **→** a destination folder (relative to the chosen folder). Click the path to edit it, or the folder icon to pick one
   - a tile per file; **Move / Keep / Delete** and **Group…** appear when you point at it. A tile only notes its origin or destination when it differs from the header's
   - for "join existing folder": the files already there, for comparison, each with **Keep / Delete**
   - a **⋯** menu with **Set all** (Move / Keep / Delete the whole group), **Merge into…** and **Remember**.

   **Grid / List** in the toolbar switches between tiles and one row per file with a small preview.
   Previews are off by default: switch on **Previews** in the toolbar. Photos show an image, documents a text snippet.
   Click an image tile to open the full-size viewer: browse with ← / →, and choose Move / Keep / Delete from there too.
   Files you leave on **Keep** (or in a skipped group) when you apply are remembered for that folder: the next Analyze shows them again but already set to Keep, and groups where every file was kept start skipped, at the bottom. Set a file back to Move to forget it.
   To fix a grouping, drag a file onto another card, or pick a group (or **New group**) in the file's **Group…** menu; **Merge into…** in a card's **⋯** menu joins two groups. A group left empty disappears, and edits last until the next Analyze.
   The filter chips (*All / Join existing folder / New folder / Sort by type*) only change what you see; **Include all shown / Skip all shown** act on the visible cards.
6. **Review & apply…**: the bottom bar shows how many files will be moved and deleted. The confirmation shows the affected folders as a tree, with +N files in, −N out, and **new** on folders that will be created, plus, in red, every file going to the Trash. Everything included is applied, whatever the current filter.
7. **Undo last apply**: puts every moved file back where it was and removes folders the app created, if they are now empty. Repeat it to undo earlier applies. **Cancel** stops it; the files not yet restored stay in the log for the next Undo. Deleted files are not restored by Undo: restore them from your system Trash.

## Command line

`flocksort-cli` uses the same engine without a window. It never deletes, and `apply` writes the same undo log as the app.

```bash
cd src-tauri
cargo build --release --bin flocksort-cli
target/release/flocksort-cli plan ~/Downloads                 # show proposals, change nothing
target/release/flocksort-cli plan ~/Downloads --json          # proposals as JSON
target/release/flocksort-cli apply ~/Downloads --ignore '*.tmp' --sim 0.6
target/release/flocksort-cli undo ~/Downloads                 # repeat to go further back
```

`flocksort-cli download-model [--large]` fetches the standard (or large) meaning model into the same folder the app uses; add `--large` next to `--semantic` to group with the large one. `flocksort-cli rules <folder>` lists the folder's rules (`--forget <n>` deletes one); `plan` and `apply` follow them. Options: `--sim`, `--no-loose`, `--ocr`, `--semantic`, `--home-share`, `--folder-share`, `--year-split`, `--ignore <glob>` (repeatable), `--json`. Run it without arguments for help. `apply` moves every proposed file; files you marked Keep in the app are not remembered here. Interrupting `apply` with Ctrl-C is safe: the files moved so far can be undone.

<details>
<summary><b>What gets scanned</b></summary>

- Everything under the chosen folder, recursively.
- **Skipped:** hidden files and folders (names starting with `.`), `node_modules`, `target`, `__pycache__`, symlinks, and files whose names are not valid UTF-8.
- **Content is read from:** PDF (up to 30 MB, 10 s each), DOCX, XLSX, PPTX, ODT, ODS, ODP, EPUB, EML (subject + body text), TXT, MD, CSV, TEX and RTF. Other files are grouped by name and type only.

</details>

<details>
<summary><b>Safety details</b></summary>

- If a file with the same name already exists at the destination, the moved file is renamed (`report (1).pdf`); nothing is overwritten.
- Target folders that try to leave the chosen folder (`../`, absolute paths, or a folder outside it picked with the folder picker) are rejected.
- Deleting uses the system Trash (freedesktop Trash on Linux, Trash on macOS, Recycle Bin on Windows). Files are trashed before moves run. Only regular files inside the chosen folder can be deleted.
- Moves across filesystems fall back to copy, then size check, then removing the original.
- Each apply writes an undo log `.flocksort-undo-<timestamp>.json` in the chosen folder, one line per change, written right after each move, so even a crash or forced quit mid-apply can be undone. If the log can't be written, the apply stops before moving anything else. If an undo partially fails (e.g. a file was moved again meanwhile) or is cancelled, the remaining entries stay in the log so you can retry.
- Analyze keeps a cache `.flocksort-cache.json` in the chosen folder with the text read from each file (keyed by name, size and modified time, so it still applies after files are moved). Re-scans only read new or changed files. Delete the file to force a full re-read; in read-only folders nothing is cached.

</details>

## How it works

1. **Scan**: walk the folder and collect for each file its type family (from the extension), its year, its name tokens and its content tokens.
   - Name tokens: split on `_ - . space`, camelCase and letter/digit boundaries; numbers and noise words (`copy`, `final`, `img`, `dsc`, …) are dropped. `Invoice_Enel_2024_03-final.pdf` gives `invoice enel`.
2. **Vectorise**: separate TF-IDF vectors for names and contents. Similarity is the cosine similarity, averaged across name and content when both are available.
   - With **Group by meaning**, each file also gets an embedding from `paraphrase-multilingual-MiniLM-L12-v2` (standard: 384 numbers, quantized) or `multilingual-e5-base` (large: 768 numbers), via `fastembed`/ONNX Runtime; cached embeddings are dropped when the model changes; a pair's similarity is the higher of the word score and the rescaled meaning score.
3. **Cluster**: average-linkage hierarchical clustering (`kodama`) within each type family, cut at the chosen similarity.
   Before clustering, files inside folders the user hasn't opened are merged into one unit per folder (names, words and meaning of everything inside; most common type family).
4. **Propose**: pick each cluster's "home" folder, or create a new folder, as described above. A cluster holding one whole folder and loose files sends the files into that folder.

All logic lives in `src-tauri/src/organizer.rs`, which has no Tauri dependency.

## Project layout

```
src-tauri/
  Cargo.toml, build.rs, tauri.conf.json, capabilities/, icons/
  src/organizer.rs   scan, grouping, proposals, apply, undo, tests
  src/main.rs        Tauri commands (thin wrapper)
  src/lib.rs         exposes organizer to both binaries
  src/bin/flocksort-cli.rs   command-line front-end
ui/
  index.html, main.js, style.css
```

## Limitations

<details>
<summary>Known limitations (click to expand)</summary>

- **Meaning grouping is opt-in.** Without it, files are similar only if they share words, so "bill" and "invoice", or files in different languages, won't match. With it, the model sees each file's name and first 200 content words (no images, no layout), and a group linked only by meaning may get a generic name like *Documents*. The model's similarity scale is calibrated once for all file types.
- **OCR is optional and slow.** Without `tesseract`, scans and photos of documents are grouped by name only. With it, each image or scanned PDF takes about a second (first 2 pages only, 30 s limit per file), and every photo in the folder is OCR'd once, so leave it off for big photo folders.
- **Deleted files can't be undone in the app.** "Undo last apply" only reverses moves. Trashed files must be restored from the system Trash, which on Linux may not work for files on some removable or network drives.
- **The folder picker cannot create folders reliably on every platform.** Some system dialogs offer "New folder", others don't. To create a new folder, type its name in the path field (it's created on apply).
- **Progress is per file, not per byte.** One huge or awkward PDF can hold the bar still for a while, and during grouping the bar speeds up towards the end of each file type.
- **Scale:** clustering compares every pair of files within a type family. Above 6,000 files of one type it falls back to grouping files whose names contain exactly the same words (weaker grouping).
- **PDF text extraction is best-effort.** Some PDFs (unusual fonts, broken content streams) can't be read by `pdf-extract`. The app then retries with `lopdf` on the first 2 pages, and if that fails too, groups the file by name only. Each PDF gets 10 seconds; past that it is grouped by name (the stuck parser keeps running in the background until it finishes).
- **Previews**: JPEG, TIFF, HEIC and RAW photos use their embedded EXIF thumbnail (small, and not rotated by the EXIF orientation); HEIC/RAW files without one show a type badge. PNG, GIF, WebP and similar are shown full size, scaled down. PDFs show their rendered first page when `pdftoppm` (poppler) is installed; other documents, and PDFs without it, show a text snippet.
- **Only the top 3 words** form a group's label; labels can be odd for mixed groups (just edit the target).
- **Content formats:** XLSX reads only shared strings (not numbers or formulas). EML decodes base64, quoted-printable and encoded subjects, but non-Western charsets other than UTF-8 (e.g. Cyrillic ISO-8859-5) are read as Latin-1.
- **Undo only covers moves made by the app.** If files are changed by other programs between apply and undo, those entries are reported and kept for retry.
- Proposals are recomputed on each Analyze (file text comes from the cache; grouping reruns). Your edits to targets and groups are not saved, only which files you kept.

</details>

## Possible next steps

- **Smarter folder names**, optionally via a local LLM (e.g. Ollama), still fully offline.
- **More previews:** full-size HEIC/RAW decoding.
- **Custom type families** (which extensions count as documents, images, …).
- **Background watching:** watch mode runs only while the app (or `flocksort-cli watch`) is open; a system service or login item could keep it running.
- **Scale:** approximate nearest-neighbour or MinHash blocking for folders with tens of thousands of files.
- **Signed installers** (macOS notarisation, Windows code signing) and auto-update.

## License

Released under the [MIT License](LICENSE).
