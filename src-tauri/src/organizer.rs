//! Offline file re-organiser core: scan, group, propose, apply, undo.
//! No Tauri deps here so it stays unit-testable (and reusable by a CLI later).
//! Never deletes user files: only moves them, and every apply writes an undo log.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

// ponytail: O(n²) pairwise matrix per type family; above this we group by exact name signature
// instead. Upgrade path: blocking/ANN (e.g. MinHash LSH) if real folders exceed it.
const MAX_CLUSTER_FAMILY: usize = 6000;
const MAX_TEXT_CHARS: usize = 8000;
const MAX_PDF_BYTES: u64 = 30 * 1024 * 1024;
const UNDO_PREFIX: &str = ".flocksort-undo-";
const CACHE_FILE: &str = ".flocksort-cache.json";
/// Bump when text extraction changes, so old cached words are re-read.
const CACHE_VERSION: u32 = 4;

const NAME_STOP: &[&str] = &[
    "copy", "copia", "final", "finale", "new", "nuovo", "old", "draft", "bozza", "the", "and", "for",
    "of", "di", "del", "della", "la", "il", "le", "img", "dsc", "dscn", "pxl", "file", "doc",
    "untitled", "senza", "titolo", "rev",
];
/// Extra words left out of group labels only (not of matching: saved rules match name words,
/// so changing NAME_STOP would silently break them). They made labels like "Fb Files At" or "Hole With".
const LABEL_STOP: &[&str] = &[
    "with", "from", "into", "your", "our", "this", "that", "per", "con", "una", "dei", "delle", "gli",
    "files", "download", "downloads", "scan", "scansione", "document", "documento", "version", "versione",
    "och", "med", "som", "till", "för", "den", "det", // Swedish
];
const CONTENT_STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "you", "your", "our", "not",
    "have", "has", "will", "can", "all", "but", "any", "per", "con", "che", "non", "una", "dei",
    "delle", "sono", "alla", "nel", "nella", "gli", "come", "anche", "più", "dal", "dalla",
];

struct FileInfo {
    rel: String,
    parent: String,
    family: &'static str,
    year: Option<i64>,
    name_tokens: Vec<String>,
    content_tokens: Vec<String>,
    embedding: Option<Vec<f32>>,
    /// Folder unit: number of files inside (0 = a plain file).
    files_in: usize,
}

#[derive(Serialize, Clone, Debug)]
pub struct FileMove {
    pub src: String,
    /// Optional subfolder under the group's target (e.g. a year).
    pub sub: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Group {
    pub label: String,
    /// "existing" = join similar files' folder, "new" = create folder, "type" = loose file by type.
    pub kind: String,
    pub target: String,
    pub reason: String,
    pub score: f32,
    pub family: String,
    pub files: Vec<FileMove>,
    /// Group members already in the target (sample), shown in the UI for comparison.
    pub already: Vec<String>,
    /// Name words every file in the group shares: what a rule saved from this group matches.
    pub rule_words: Vec<String>,
    /// Members (in `files` or `already`) that are whole folders, with how many files they hold.
    pub dirs: BTreeMap<String, usize>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct MoveReq {
    pub src: String,
    pub dir: String,
}

/// Undo log contents, as read from its JSON Lines file.
#[derive(Default, Debug)]
struct UndoLog {
    moves: Vec<(String, String)>,
    created_dirs: Vec<String>,
}

/// One undo-log line (JSON Lines). Apply appends a line right after each change, so a crash
/// or kill mid-apply still leaves a log that undoes everything done so far.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum UndoLine {
    Dir(String),
    Move(String, String),
}

fn read_undo_log(path: &Path) -> Result<UndoLog, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut log = UndoLog::default();
    // A line cut short by a crash doesn't parse and is skipped: its change never completed.
    for line in text.lines().filter_map(|l| serde_json::from_str(l).ok()) {
        match line {
            UndoLine::Dir(d) => log.created_dirs.push(d),
            UndoLine::Move(s, d) => log.moves.push((s, d)),
        }
    }
    Ok(log)
}

fn undo_lines(log: &UndoLog) -> String {
    let dirs = log.created_dirs.iter().map(|d| UndoLine::Dir(d.clone()));
    let moves = log.moves.iter().map(|(s, d)| UndoLine::Move(s.clone(), d.clone()));
    dirs.chain(moves).map(|l| serde_json::to_string(&l).unwrap() + "\n").collect()
}

fn append_undo(log: &mut fs::File, line: UndoLine) -> Result<(), String> {
    use std::io::Write;
    log.write_all((serde_json::to_string(&line).unwrap() + "\n").as_bytes()).map_err(|e| format!("{UNDO_WRITE_FAILED}: {e}"))
}

const UNDO_WRITE_FAILED: &str = "could not write the undo log, stopped before the next file";

#[derive(Serialize, Debug)]
pub struct ApplyResult {
    pub moved: usize,
    pub trashed: usize,
    pub errors: Vec<String>,
    /// Stopped early by the user.
    pub cancelled: bool,
}

// ---------- scan ----------

fn family(ext: &str) -> &'static str {
    match ext {
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "tex" | "pages" | "epub" | "eml" => "Documents",
        "xls" | "xlsx" | "ods" | "csv" | "numbers" => "Spreadsheets",
        "ppt" | "pptx" | "odp" | "key" => "Presentations",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "webp" | "svg" | "raw"
        | "cr2" | "nef" | "dng" => "Images",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => "Audio",
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" => "Video",
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "xz" => "Archives",
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "java" | "go" | "rb" | "sh" | "html"
        | "css" | "json" | "xml" | "yaml" | "yml" | "toml" | "ipynb" => "Code",
        _ => "Other",
    }
}

fn name_tokens(stem: &str) -> Vec<String> {
    fn flush(out: &mut Vec<String>, cur: &mut String) {
        let t = cur.to_lowercase();
        cur.clear();
        if t.chars().count() >= 2 && !t.chars().all(|c| c.is_ascii_digit()) && !NAME_STOP.contains(&t.as_str()) {
            out.push(t);
        }
    }
    let (mut out, mut cur, mut prev) = (Vec::new(), String::new(), None::<char>);
    for c in stem.chars() {
        let boundary = match prev {
            // camelCase and letter<->digit switches split tokens: "InvoiceEnel2024" -> invoice enel 2024
            Some(p) => (p.is_lowercase() && c.is_uppercase()) || (p.is_alphabetic() != c.is_alphabetic()),
            None => false,
        };
        if boundary || !c.is_alphanumeric() {
            flush(&mut out, &mut cur);
        }
        if c.is_alphanumeric() {
            cur.push(c);
        }
        prev = Some(c);
    }
    flush(&mut out, &mut cur);
    out
}

fn content_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|w| (3..=30).contains(&w.chars().count()))
        .map(str::to_lowercase)
        .filter(|w| !CONTENT_STOP.contains(&w.as_str()))
        .take(400)
        .collect()
}

/// Text of an office-style zip (docx/xlsx/pptx/odf/epub): every entry `want` accepts, XML tags
/// stripped, a space after each paragraph-closing tag.
fn zip_xml_text(path: &Path, want: impl Fn(&str) -> bool, para_close: &str) -> Option<String> {
    let mut z = zip::ZipArchive::new(fs::File::open(path).ok()?).ok()?;
    let mut buf = Vec::new();
    for i in 0..z.len() {
        let Ok(mut f) = z.by_index(i) else { continue };
        if want(f.name()) && buf.len() < 2_000_000 {
            f.by_ref().take(2_000_000 - buf.len() as u64).read_to_end(&mut buf).ok()?;
            buf.push(b' ');
        }
    }
    if buf.is_empty() {
        return None;
    }
    let xml = String::from_utf8_lossy(&buf);
    let (mut out, mut rest) = (String::new(), &xml[..]);
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else { break };
        if rest[i + 1..].starts_with(para_close) {
            out.push(' ');
        }
        rest = &rest[i + j + 1..];
    }
    Some(out)
}

thread_local! {
    static QUIET_PANICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f`, turning a panic into `None` without printing it. Third-party PDF/font parsers panic on
/// odd files; that must not abort the scan or flood stderr. Panics elsewhere still print normally.
fn quiet_catch<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET_PANICS.with(|q| q.get()) {
                default(info)
            }
        }));
    });
    QUIET_PANICS.with(|q| q.set(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok().flatten();
    QUIET_PANICS.with(|q| q.set(false));
    r
}

const PDF_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// `pdf_text_inner` on a worker thread; gives up after PDF_TIMEOUT.
// ponytail: a timed-out worker can't be killed, it runs on in the background until the parser
// finishes. Fine for the rare pathological file; a subprocess would be needed to really kill it.
fn pdf_text(path: &Path) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(pdf_text_inner(&path));
    });
    rx.recv_timeout(PDF_TIMEOUT).ok().flatten()
}

/// pdf-extract first (best font handling); if it fails, lopdf on the first 2 pages.
fn pdf_text_inner(path: &Path) -> Option<String> {
    let non_empty = |t: &String| !t.trim().is_empty();
    quiet_catch(|| pdf_extract::extract_text(path).ok())
        .filter(non_empty)
        .or_else(|| {
            quiet_catch(|| {
                let doc = lopdf::Document::load(path).ok()?;
                let pages: Vec<u32> = doc.get_pages().keys().copied().take(2).collect();
                doc.extract_text(&pages).ok()
            })
        })
        .filter(non_empty)
}

/// Subject + body words of an email: MIME parts are walked, base64 / quoted-printable decoded,
/// `=?charset?B|Q?...?=` subjects decoded, HTML tags, styles and scripts dropped. Only text/* parts
/// count; attachments and undeclared binary are skipped.
fn eml_text(raw: &str) -> String {
    let (head, _) = split_head(raw);
    let h = headers(head);
    let mut out = decode_words(header(&h, "subject").unwrap_or(""));
    mime_text(raw, &mut out, 0);
    out
}

fn split_head(s: &str) -> (&str, &str) {
    if let Some(b) = s.strip_prefix("\r\n").or_else(|| s.strip_prefix('\n')) {
        return ("", b); // part with no headers
    }
    s.split_once("\r\n\r\n").or_else(|| s.split_once("\n\n")).unwrap_or((s, ""))
}

/// Unfolded (name lowercased, value) header pairs.
fn headers(head: &str) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    for l in head.lines() {
        if l.starts_with([' ', '\t']) {
            if let Some(last) = v.last_mut() {
                last.1.push(' ');
                last.1.push_str(l.trim());
            }
        } else if let Some((k, val)) = l.split_once(':') {
            v.push((k.trim().to_ascii_lowercase(), val.trim().to_string()));
        }
    }
    v
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// `boundary="x"` / `charset=utf-8` parameter of a header value.
fn param(v: &str, name: &str) -> Option<String> {
    v.split(';').skip(1).find_map(|p| {
        let (k, val) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case(name).then(|| val.trim().trim_matches('"').to_string())
    })
}

fn mime_text(part: &str, out: &mut String, depth: u8) {
    let (head, body) = split_head(part);
    let h = headers(head);
    let ct = header(&h, "content-type").unwrap_or("text/plain");
    let lc = ct.to_ascii_lowercase();
    if lc.starts_with("multipart/") {
        if depth > 8 {
            return;
        }
        // No boundary parameter: take it from the first delimiter line.
        let Some(b) = param(ct, "boundary").or_else(|| body.lines().find_map(|l| l.trim().strip_prefix("--").map(str::to_string)))
        else { return };
        for chunk in body.split(&format!("--{b}")).skip(1) {
            if chunk.starts_with("--") {
                break; // closing delimiter
            }
            let chunk = chunk.split_once('\n').map_or("", |(_, rest)| rest); // rest of the delimiter line
            mime_text(chunk, out, depth + 1);
        }
        return;
    }
    if !lc.starts_with("text/") {
        return;
    }
    let bytes = match header(&h, "content-transfer-encoding").map(str::to_ascii_lowercase).as_deref() {
        Some("base64") => b64(body),
        Some("quoted-printable") => qp(body, false),
        _ => body.as_bytes().to_vec(),
    };
    let Some(text) = decode_charset(bytes, param(ct, "charset").as_deref()) else { return };
    out.push(' ');
    out.push_str(&if lc.starts_with("text/html") { html_text(&text) } else { text });
}

/// Decode RFC 2047 encoded words; whitespace between adjacent encoded words is dropped.
fn decode_words(s: &str) -> String {
    let (mut out, mut rest, mut last_encoded) = (String::new(), s, false);
    while let Some(i) = rest.find("=?") {
        let (before, after) = rest.split_at(i);
        let mut it = after[2..].splitn(3, '?');
        let parsed = (|| {
            let (cs, enc, tail) = (it.next()?, it.next()?, it.next()?);
            let j = tail.find("?=")?;
            let bytes = match enc {
                "B" | "b" => b64(&tail[..j]),
                "Q" | "q" => qp(&tail[..j], true),
                _ => return None,
            };
            Some((decode_charset(bytes, Some(cs)).unwrap_or_default(), 2 + cs.len() + enc.len() + 2 + j + 2))
        })();
        let Some((word, used)) = parsed else {
            out.push_str(&rest[..i + 2]);
            rest = &rest[i + 2..];
            last_encoded = false;
            continue;
        };
        if !(last_encoded && before.trim().is_empty()) {
            out.push_str(before);
        }
        out.push_str(&word);
        rest = &after[used..];
        last_encoded = true;
    }
    out + rest
}

fn b64(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue, // whitespace, padding
        };
        acc = (acc << 6 | u32::from(v)) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Quoted-printable; `header` = Q-encoding, where `_` is a space.
fn qp(s: &str, header: bool) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match b[i] {
            b'=' => {
                let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
                if let Some(h) = hex {
                    out.push(u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap());
                    i += 3;
                } else {
                    // soft line break "=\r\n"
                    i += 1;
                    i += usize::from(b.get(i) == Some(&b'\r'));
                    i += usize::from(b.get(i) == Some(&b'\n'));
                }
                continue;
            }
            b'_' if header => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// No declared charset: must be valid UTF-8, otherwise it's binary and skipped.
// ponytail: every iso-8859-* / windows-125* is read as Latin-1; fine for Western text, wrong
// for e.g. Cyrillic. Add encoding_rs if non-Western mail matters.
fn decode_charset(b: Vec<u8>, charset: Option<&str>) -> Option<String> {
    match charset.map(str::to_ascii_lowercase) {
        Some(c) if c.starts_with("iso-8859") || c.starts_with("windows-125") || c == "latin1" => Some(b.iter().map(|&x| char::from(x)).collect()),
        Some(_) => Some(String::from_utf8_lossy(&b).into_owned()),
        None => String::from_utf8(b).ok(),
    }
}

/// Visible text of HTML: style/script blocks and tags become spaces.
// ponytail: only the common entities are decoded.
fn html_text(s: &str) -> String {
    let lc = s.to_ascii_lowercase(); // same byte offsets as `s`
    let (mut visible, mut i) = (String::new(), 0);
    while i < s.len() {
        let block = ["<style", "<script"].iter().filter_map(|t| lc[i..].find(t).map(|p| (p + i, &t[1..]))).min();
        let Some((p, tag)) = block else {
            visible.push_str(&s[i..]);
            break;
        };
        visible.push_str(&s[i..p]);
        let close = format!("</{tag}>");
        i = lc[p..].find(&close).map_or(s.len(), |q| p + q + close.len());
    }
    let mut in_tag = false;
    let text: String = visible
        .chars()
        .map(|c| {
            let hide = in_tag || c == '<';
            in_tag = hide && c != '>';
            if hide { ' ' } else { c }
        })
        .collect();
    text.replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'")
}

fn extract_text(path: &Path, ext: &str, size: u64) -> Option<String> {
    let text = match ext {
        "pdf" if size <= MAX_PDF_BYTES => pdf_text(path)?,
        "docx" => zip_xml_text(path, |n| n == "word/document.xml", "/w:p")?,
        "xlsx" => zip_xml_text(path, |n| n == "xl/sharedStrings.xml", "/si")?,
        "pptx" => zip_xml_text(path, |n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"), "/a:p")?,
        "odt" | "ods" | "odp" => zip_xml_text(path, |n| n == "content.xml", "/text:p")?,
        "epub" => zip_xml_text(path, |n| n.ends_with(".xhtml") || n.ends_with(".html"), "/p")?,
        "eml" => {
            let mut buf = Vec::new();
            fs::File::open(path).ok()?.take(65_536).read_to_end(&mut buf).ok()?;
            eml_text(&String::from_utf8_lossy(&buf))
        }
        "txt" | "md" | "csv" | "tex" | "rtf" => {
            let mut buf = Vec::new();
            fs::File::open(path).ok()?.take(16_384).read_to_end(&mut buf).ok()?;
            String::from_utf8_lossy(&buf).into_owned()
        }
        _ => return None,
    };
    Some(text.chars().take(MAX_TEXT_CHARS).collect())
}

fn exif_year(path: &Path) -> Option<i64> {
    let f = fs::File::open(path).ok()?;
    let ex = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok()?;
    let field = ex.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)?;
    match &field.value {
        exif::Value::Ascii(v) => std::str::from_utf8(v.first()?.get(..4)?).ok()?.parse().ok(),
        _ => None,
    }
}

/// First ~`max` characters of a file's text, whitespace collapsed, for document previews.
pub fn snippet(root: &Path, rel: &str, max: usize) -> Option<String> {
    let path = root.join(safe_rel(rel, false).ok()?);
    let meta = fs::metadata(&path).ok()?;
    let ext = path.extension()?.to_str()?.to_lowercase();
    let text = extract_text(&path, &ext, meta.len())?;
    let mut out = String::new();
    for w in text.split_whitespace() {
        if out.chars().count() + w.chars().count() > max {
            out.push('\u{2026}');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    (!out.is_empty()).then_some(out)
}

/// The small JPEG preview cameras embed in EXIF (JPEG, TIFF, HEIF and TIFF-based RAW files).
// ponytail: only the EXIF thumbnail (~160 px); HEIC files often have none, then the UI shows a badge.
pub fn exif_thumbnail(root: &Path, rel: &str) -> Option<Vec<u8>> {
    let f = fs::File::open(root.join(safe_rel(rel, false).ok()?)).ok()?;
    let ex = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok()?;
    let at = |t| ex.get_field(t, exif::In::THUMBNAIL)?.value.get_uint(0);
    let (off, len) = (at(exif::Tag::JPEGInterchangeFormat)? as usize, at(exif::Tag::JPEGInterchangeFormatLength)? as usize);
    let jpeg = ex.buf().get(off..off.checked_add(len)?)?;
    jpeg.starts_with(&[0xFF, 0xD8]).then(|| jpeg.to_vec())
}

// ---------- OCR & PDF rendering via optional external commands ----------

/// Extensions worth OCR-ing: images tesseract reads, and PDFs without a text layer.
const OCR_EXT: &[&str] = &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "webp"];
const OCR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Installed tesseract languages joined for `-l` (e.g. "eng+ita"), or None without tesseract.
pub fn ocr_langs() -> Option<&'static str> {
    static LANGS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    LANGS
        .get_or_init(|| {
            let out = std::process::Command::new("tesseract").arg("--list-langs").output().ok()?;
            let list = String::from_utf8_lossy(&out.stdout);
            let langs: Vec<&str> = list.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && !matches!(*l, "osd" | "equ" | "snum")).collect();
            (out.status.success() && !langs.is_empty()).then(|| langs.join("+"))
        })
        .as_deref()
}

/// Whether `pdftoppm` (poppler) is installed: PDF page rendering for OCR and thumbnails.
pub fn has_pdftoppm() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| std::process::Command::new("pdftoppm").arg("-v").output().is_ok())
}

/// Run a command, killing it after `timeout`. Returns stdout on success.
// ponytail: stdout is read after exit, so output over the pipe buffer (~64 KB) would stall until the
// timeout; fine for 1-2 OCR'd pages. Read it on a thread if that ever matters.
fn run_with_timeout(cmd: &mut std::process::Command, timeout: std::time::Duration) -> Option<Vec<u8>> {
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let end = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let mut out = Vec::new();
                child.stdout.take()?.read_to_end(&mut out).ok()?;
                return status.success().then_some(out);
            }
            None if std::time::Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
}

/// Fresh, empty scratch folder for rendered pages; removed by the caller.
fn scratch_dir() -> Option<PathBuf> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("flocksort-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    fs::create_dir_all(&d).ok()?;
    Some(d)
}

/// Render PDF pages `first..=last` as PNGs into `dir` (pdftoppm names them prefix-N.png).
fn render_pdf(pdf: &Path, dir: &Path, first: u32, last: u32, args: &[&str]) -> Vec<PathBuf> {
    let mut cmd = std::process::Command::new("pdftoppm");
    cmd.args(["-png", "-f", &first.to_string(), "-l", &last.to_string()]).args(args).arg(pdf).arg(dir.join("p"));
    if run_with_timeout(&mut cmd, OCR_TIMEOUT).is_none() {
        return Vec::new();
    }
    let mut pages: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    pages.sort();
    pages
}

/// OCR text of an image, or of the first 2 pages of a PDF.
fn ocr_text(path: &Path, ext: &str) -> Option<String> {
    let langs = ocr_langs()?;
    let ocr = |img: &Path| {
        let mut cmd = std::process::Command::new("tesseract");
        cmd.arg(img).arg("stdout").args(["-l", langs]);
        run_with_timeout(&mut cmd, OCR_TIMEOUT).map(|o| String::from_utf8_lossy(&o).into_owned())
    };
    if ext != "pdf" {
        return ocr(path).filter(|t| !t.trim().is_empty());
    }
    if !has_pdftoppm() {
        return None;
    }
    let dir = scratch_dir()?;
    let text: String = render_pdf(path, &dir, 1, 2, &["-r", "200", "-gray"]).iter().filter_map(|p| ocr(p)).collect::<Vec<_>>().join("\n");
    let _ = fs::remove_dir_all(&dir);
    (!text.trim().is_empty()).then_some(text)
}

/// First page of a PDF rendered as a small PNG (needs pdftoppm).
pub fn pdf_thumbnail(root: &Path, rel: &str, size: u32) -> Option<Vec<u8>> {
    let path = root.join(safe_rel(rel, false).ok()?);
    if !has_pdftoppm() || !path.is_file() {
        return None;
    }
    let dir = scratch_dir()?;
    let png = render_pdf(&path, &dir, 1, 1, &["-scale-to", &size.to_string()]).first().and_then(|p| fs::read(p).ok());
    let _ = fs::remove_dir_all(&dir);
    png
}

/// Unix seconds -> calendar year (Howard Hinnant's civil_from_days).
fn year_from_unix(secs: i64) -> i64 {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10) // months Jan/Feb belong to the next civil year
}

fn skipped(name: &std::ffi::OsStr) -> bool {
    let n = name.to_string_lossy();
    n.starts_with('.') || matches!(&*n, "node_modules" | "target" | "__pycache__")
}

/// Progress callback: (stage, done, total). total = 0 means "unknown yet".
/// Called for every item; the caller throttles (see main.rs).
/// Analyze settings; every field has a default, so callers (UI, CLI) set only what they change.
#[derive(Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Opts {
    /// Similarity threshold for grouping (0..1).
    pub min_sim: f32,
    /// Sort loose top-level files with nothing similar into type folders.
    pub singletons: bool,
    /// A "home" folder holds at least this share of the group...
    pub home_share: f32,
    /// ...and the group is at least this share of that folder.
    pub folder_share: f32,
    /// New folders with at least this many files spanning several years get year subfolders.
    pub year_split_min: usize,
    /// Glob patterns (`*`, `?`, case-insensitive) for file or folder names to skip.
    pub ignore: Vec<String>,
    /// OCR images and PDFs without a text layer (needs the `tesseract` command; slow).
    pub ocr: bool,
    /// Also compare files by meaning with the embedding model (must be downloaded first).
    pub semantic: bool,
    /// Which meaning model: "small" (default) or "large" (see MODELS).
    pub model: String,
    /// Folders whose contents are proposed one by one ("" = the top folder, always; "*" = all).
    /// Any other folder is proposed as a whole, judged by everything inside it.
    pub open: Vec<String>,
    /// Where the embedding model lives; set by the app / CLI, not by the UI.
    #[serde(skip)]
    pub model_dir: Option<PathBuf>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { min_sim: 0.5, singletons: true, home_share: 0.5, folder_share: 1.0 / 3.0, year_split_min: 15, ignore: Vec::new(), ocr: false, semantic: false, open: vec!["*".into()], model: "small".into(), model_dir: None }
    }
}

/// Case-insensitive glob match of a whole name: `*` any run, `?` one character.
fn glob(pat: &str, name: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.to_lowercase().chars().collect(), name.to_lowercase().chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(st) = star {
            i = st + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

pub type Progress<'a> = &'a dyn Fn(&'static str, usize, usize);
pub const CANCELLED: &str = "cancelled";

/// What scanning a file costs to compute (EXIF year, content words), keyed by
/// "name|size|mtime" so it survives the file being moved by an apply.
// ponytail: whole cache is one JSON file rewritten per scan (~3 KB per text file). Move to SQLite
// if folders with 100k+ documents make it slow.
type CacheEntry = (Option<i64>, Vec<String>, bool, Option<Vec<f32>>);

#[derive(Serialize, Deserialize, Default)]
struct Cache {
    version: u32,
    /// Meaning model the cached embeddings came from ("" = small, caches from before the choice).
    #[serde(default)]
    model: String,
    /// (EXIF year, content words, OCR was tried, meaning embedding)
    // ponytail: embeddings stored as JSON floats (~4 KB per file). Binary sidecar if caches get big.
    files: HashMap<String, CacheEntry>,
}

fn load_cache(root: &Path) -> Cache {
    fs::read(root.join(CACHE_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Cache>(&b).ok())
        .filter(|c| c.version == CACHE_VERSION)
        .unwrap_or_default()
}

/// Everything under `root` except hidden/dev folders and ignored names (dirs and files).
fn walk<'a>(root: &Path, ignore: &'a [String]) -> impl Iterator<Item = walkdir::DirEntry> + 'a {
    WalkDir::new(root)
        .into_iter()
        .filter_entry(move |e| {
            let n = e.file_name().to_string_lossy();
            e.depth() == 0 || !(skipped(e.file_name()) || ignore.iter().any(|p| glob(p, &n)))
        })
        .flatten()
}

// ---------- watch: apply rules to files that arrive while watching ----------

/// How long a new file must stay unchanged before watch moves it (lets downloads finish).
pub const WATCH_SETTLE: std::time::Duration = std::time::Duration::from_secs(60);

/// What watch remembers: when it started, and the files it has already looked at.
pub struct WatchState {
    since: SystemTime,
    /// "name|creation time": a move (apply, undo, the user) keeps both, so a file is judged once
    /// wherever it goes.
    seen: HashSet<String>,
}

/// Start watching now. Only files created after this moment are ever touched, judged by their
/// creation time, which moving a file doesn't change (unlike its path or modification time).
/// So files that apply or undo move around never look new.
// ponytail: needs the filesystem's creation time (statx btime on Linux); where there is none,
// watch moves nothing rather than guess. Mtime-based fallback if someone needs such a disk.
pub fn watch_snapshot(_root: &Path, _ignore: &[String]) -> WatchState {
    WatchState { since: SystemTime::now(), seen: HashSet::new() }
}

/// Moves the folder's rules call for, among files not in `known` that have been unchanged for
/// `settle`. Each file is considered once: it joins `known` as soon as it has settled.
// ponytail: polls with a directory walk (names and mtimes only). Use the notify crate if watched
// folders get huge.
pub fn rule_moves(root: &Path, ignore: &[String], known: &mut WatchState, settle: std::time::Duration) -> Vec<MoveReq> {
    let rules = load_rules(root);
    let now = SystemTime::now();
    let mut moves = Vec::new();
    for e in walk(root, ignore).filter(|e| e.file_type().is_file()) {
        let rel = rel_str(root, e.path());
        let Some(meta) = e.metadata().ok() else { continue };
        let Some(born) = meta.created().ok().filter(|t| *t >= known.since) else { continue }; // there before watching
        let key = format!("{}|{}", e.file_name().to_string_lossy(), born.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        if known.seen.contains(&key) {
            continue;
        }
        let age = meta.modified().ok().and_then(|t| now.duration_since(t).ok());
        if age.is_none_or(|a| a < settle) {
            continue; // still being written (or clock skew): look again next time
        }
        known.seen.insert(key);
        let path = Path::new(&rel);
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
        let tokens = name_tokens(path.file_stem().and_then(|s| s.to_str()).unwrap_or(""));
        let parent = path.parent().and_then(Path::to_str).unwrap_or("");
        if let Some(r) = rules.iter().find(|r| r.matches(family(&ext), &tokens)).filter(|r| !in_folder(parent, &r.target)) {
            moves.push(MoveReq { src: rel, dir: r.target.clone() });
        }
    }
    moves
}

fn scan(root: &Path, opts: &Opts, progress: Progress, cancel: &AtomicBool) -> Result<Vec<FileInfo>, String> {
    // Pass 1: list files (cheap) so pass 2 can report a real percentage.
    let mut entries = Vec::new();
    for e in walk(root, &opts.ignore) {
        if cancel.load(Relaxed) {
            return Err(CANCELLED.into());
        }
        if e.file_type().is_file() {
            entries.push(e); // symlinks and dirs are left alone
            progress("counting", entries.len(), 0);
        }
    }
    // Pass 2: read names, dates and contents (slow part: PDFs, DOCX).
    let total = entries.len();
    let mut files = Vec::with_capacity(total);
    let mut old = load_cache(root);
    // Without meaning grouping the cache keeps whichever model's vectors it has.
    let model_id = if opts.semantic { spec(&opts.model).id } else { spec(&old.model).id };
    if old.model.as_str() != model_id && !(old.model.is_empty() && model_id == "small") {
        old.files.values_mut().for_each(|e| e.3 = None); // other model's vectors don't compare
    }
    let loaded = old.files.len();
    let mut fresh = Cache { version: CACHE_VERSION, model: model_id.into(), files: HashMap::new() };
    let mut misses = 0;
    let mut keys = Vec::with_capacity(total); // cache key per pushed file, for embeddings below
    for (i, e) in entries.iter().enumerate() {
        if cancel.load(Relaxed) {
            return Err(CANCELLED.into());
        }
        progress("reading", i, total);
        let path = e.path();
        // Non-UTF-8 names are skipped: they could not round-trip through the UI safely.
        let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else { continue };
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let meta = e.metadata().ok();
        let size = meta.as_ref().map_or(0, |m| m.len());
        let fam = family(&ext);
        let mtime = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let mtime_year = mtime.map(|d| year_from_unix(d.as_secs() as i64));
        let key = mtime.map(|d| format!("{}|{size}|{}", e.file_name().to_string_lossy(), d.as_nanos()));
        // OCR only files that still have no words and weren't OCR'd before.
        let want_ocr = opts.ocr && OCR_EXT.contains(&ext.as_str()) && ocr_langs().is_some();
        let cached = key.as_ref().and_then(|k| old.files.remove(k));
        let (exif, content, ocr_done, embedding) = match cached {
            Some(hit) if !(want_ocr && hit.1.is_empty() && !hit.2) => hit,
            _ => {
                misses += 1;
                let exif = if fam == "Images" { exif_year(path) } else { None };
                let mut words = extract_text(path, &ext, size).map(|t| content_tokens(&t)).unwrap_or_default();
                if want_ocr && words.is_empty() {
                    words = ocr_text(path, &ext).map(|t| content_tokens(&t)).unwrap_or_default();
                }
                (exif, words, want_ocr, None)
            }
        };
        if let Some(k) = &key {
            fresh.files.insert(k.clone(), (exif, content.clone(), ocr_done, embedding.clone()));
        }
        keys.push(key);
        let year = exif.or(mtime_year);
        files.push(FileInfo {
            rel: rel.to_string(),
            parent: Path::new(rel).parent().and_then(Path::to_str).unwrap_or("").to_string(),
            family: fam,
            year,
            name_tokens: name_tokens(stem),
            content_tokens: content,
            embedding,
            files_in: 0,
        });
    }
    if opts.semantic {
        let embedded = embed_missing(&mut files, &keys, &mut fresh, opts, progress, cancel);
        release_memory(); // also after an error or cancel: the model is unloaded by now
        misses += embedded?;
    }
    // Rewrite only if something changed. A read-only folder just means no cache.
    if misses > 0 || fresh.files.len() != loaded || old.model != fresh.model {
        let _ = fs::write(root.join(CACHE_FILE), serde_json::to_vec(&fresh).unwrap());
    }
    progress("reading", total, total);
    Ok(files)
}

// ---------- meaning embeddings (optional; model downloaded once, on request) ----------

const MODEL_READY: &str = "flocksort-model-ready";
const EMBED_BATCH: usize = 8;
const EMBED_WORDS: usize = 200;

/// A downloadable meaning model.
pub struct ModelSpec {
    pub id: &'static str,
    kind: fastembed::EmbeddingModel,
    /// Folder next to the small model's ("model").
    folder: &'static str,
    /// Download size, for the progress bar.
    mb: usize,
    /// Text the model expects before each input (E5 models are trained with "query: ").
    prefix: &'static str,
    /// Raw cosine -> 0..1 similarity: (floor, ceil), see semantic_score.
    sem: (f32, f32),
}

pub const MODELS: [ModelSpec; 2] = [
    ModelSpec { id: "small", kind: fastembed::EmbeddingModel::ParaphraseMLMiniLML12V2Q, folder: "model", mb: 241, prefix: "", sem: (SEM_FLOOR, SEM_CEIL) },
    // Measured (FLOCKSORT_MODEL=large semantic_calibration): E5 cosines sit high and close together.
    // Unrelated topics 0.74-0.78 (0.784 as real files), same topic in other words or languages
    // 0.86-0.91 (0.841 for the Italian/English bill files). Floor just above the unrelated ones,
    // ceiling so that bill pair scores ~0.57, above the default 0.5 grouping threshold.
    // ponytail: the gap is only ~0.06 (small model: ~0.37), from 11 pairs; widen the sample if
    // large-model groups look too eager or too shy.
    ModelSpec { id: "large", kind: fastembed::EmbeddingModel::MultilingualE5Base, folder: "model-large", mb: 1075, prefix: "query: ", sem: (0.79, 0.88) },
];

/// Spec for a model id; unknown ids fall back to the small model.
pub fn spec(id: &str) -> &'static ModelSpec {
    MODELS.iter().find(|m| m.id == id).unwrap_or(&MODELS[0])
}

/// Where model `id` lives, given the small model's folder (`<data dir>/app.flocksort/model`).
pub fn model_path(base: &Path, id: &str) -> PathBuf {
    base.with_file_name(spec(id).folder)
}

/// Raw cosine of the small model -> the app's 0..1 similarity scale. Measured (semantic_calibration):
/// unrelated topics score < 0.1, same topic in other words or languages 0.45-0.8.
// ponytail: one global mapping; per-family calibration if some file types group too eagerly.
const SEM_FLOOR: f32 = 0.1;
const SEM_CEIL: f32 = 0.7;
fn semantic_score(cos: f32, (floor, ceil): (f32, f32)) -> f32 {
    ((cos - floor) / (ceil - floor)).clamp(0.0, 1.0)
}

/// Whether the embedding model has been downloaded into `dir`.
pub fn model_ready(dir: &Path) -> bool {
    dir.join(MODEL_READY).is_file()
}

fn load_model(dir: &Path, m: &ModelSpec) -> Result<fastembed::TextEmbedding, String> {
    let opts = fastembed::TextInitOptions::new(m.kind.clone())
        .with_cache_dir(dir.to_path_buf())
        .with_show_download_progress(false);
    fastembed::TextEmbedding::try_new(opts).map_err(|e| format!("could not load the meaning model: {e}"))
}

/// Download the model into `dir` (~220 MB) and check it loads. The app's only network access.
/// Progress is reported as ("downloading", MB in the folder, expected MB).
pub fn download_model(dir: &Path, m: &ModelSpec, progress: Progress) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // fastembed has no progress hook, but it downloads into `dir` (".part" files while in
    // flight), so the folder's size is the progress.
    // ponytail: total is the measured download size (ModelSpec::mb); update it if a model changes.
    let total = m.mb;
    let mb = || walkdir::WalkDir::new(dir).into_iter().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum::<u64>() as usize >> 20;
    std::thread::scope(|s| {
        let job = s.spawn(|| load_model(dir, m));
        while !job.is_finished() {
            progress("downloading", mb().min(total - 1), total);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        job.join().map_err(|_| "model download crashed".to_string())
    })??;
    progress("downloading", total, total);
    fs::write(dir.join(MODEL_READY), "").map_err(|e| e.to_string())
}

/// Text the model sees: name words, then the first content words.
fn embed_input(f: &FileInfo) -> String {
    f.name_tokens.iter().chain(f.content_tokens.iter().take(EMBED_WORDS)).map(String::as_str).collect::<Vec<_>>().join(" ")
}

/// Hand freed memory back to the system. glibc otherwise keeps close to 1 GB after the model unloads.
fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only returns unused heap pages; it takes no pointers and is thread-safe.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Embed files that have words but no cached embedding; returns how many were computed.
fn embed_missing(files: &mut [FileInfo], keys: &[Option<String>], cache: &mut Cache, opts: &Opts, progress: Progress, cancel: &AtomicBool) -> Result<usize, String> {
    let mut todo: Vec<usize> = (0..files.len()).filter(|&i| files[i].embedding.is_none() && !embed_input(&files[i]).is_empty()).collect();
    // A batch is padded to its longest text, so similar lengths go together. Longest first: the
    // progress bar speeds up rather than stalling near the end.
    todo.sort_by_cached_key(|&i| std::cmp::Reverse(embed_input(&files[i]).len()));
    if todo.is_empty() {
        return Ok(0);
    }
    let m = spec(&opts.model);
    let dir = opts.model_dir.as_deref().map(|d| model_path(d, m.id)).filter(|d| model_ready(d)).ok_or("The meaning model isn't downloaded yet")?;
    let mut model = load_model(&dir, m)?;
    for (n, chunk) in todo.chunks(EMBED_BATCH).enumerate() {
        if cancel.load(Relaxed) {
            return Err(CANCELLED.into());
        }
        progress("understanding", n * EMBED_BATCH, todo.len());
        let texts: Vec<String> = chunk.iter().map(|&i| format!("{}{}", m.prefix, embed_input(&files[i]))).collect();
        let vecs = model.embed(texts, Some(EMBED_BATCH)).map_err(|e| e.to_string())?;
        for (&i, mut v) in chunk.iter().zip(vecs) {
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
            v.iter_mut().for_each(|x| *x /= norm);
            if let Some(entry) = keys[i].as_ref().and_then(|k| cache.files.get_mut(k)) {
                entry.3 = Some(v.clone());
            }
            files[i].embedding = Some(v);
        }
    }
    progress("understanding", todo.len(), todo.len());
    Ok(todo.len())
}

// ---------- rules: saved "files named like this go there" decisions ----------

const RULES_FILE: &str = ".flocksort-rules.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Rule {
    /// Name words a file must all have (as produced by `name_tokens`).
    pub words: Vec<String>,
    /// Type family the file must belong to ("Documents", "Images", ...).
    pub family: String,
    /// Destination folder, relative to the chosen folder.
    pub target: String,
}

impl Rule {
    fn matches(&self, family: &str, name: &[String]) -> bool {
        self.family == family && !self.words.is_empty() && self.words.iter().all(|w| name.contains(w))
    }
}

/// Rules saved in the chosen folder (shared by the app and the CLI). Missing or unreadable = none.
pub fn load_rules(root: &Path) -> Vec<Rule> {
    fs::read(root.join(RULES_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Replace the folder's rules. Targets must stay inside the folder; empty word lists are dropped,
/// and a later rule with the same words and family replaces an earlier one.
pub fn save_rules(root: &Path, rules: &[Rule]) -> Result<(), String> {
    let mut out: Vec<Rule> = Vec::new();
    for r in rules {
        let words: Vec<String> = r.words.iter().map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect();
        if words.is_empty() {
            continue;
        }
        let target = safe_rel(&r.target, true)?.to_string_lossy().replace('\\', "/");
        out.retain(|o| !(o.words == words && o.family == r.family));
        out.push(Rule { words, family: r.family.clone(), target });
    }
    let path = root.join(RULES_FILE);
    if out.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    fs::write(path, serde_json::to_vec_pretty(&out).unwrap()).map_err(|e| e.to_string())
}

fn where_(dir: &str) -> &str {
    if dir.is_empty() { "the top folder" } else { dir }
}

fn title_case(words: &[String]) -> String {
    let cap = |w: &String| w.chars().next().map(|c| c.to_uppercase().chain(w.chars().skip(1)).collect()).unwrap_or_default();
    words.iter().map(cap).collect::<Vec<String>>().join(" ")
}

// ---------- vectors & clustering ----------

/// Sparse vector sorted by term id, L2-normalised.
type Vector = Vec<(u32, f32)>;

/// TF-IDF over all docs. Terms in a single doc are dropped: they can't make two files similar.
fn vectorize(docs: &[&Vec<String>]) -> (Vec<Vector>, Vec<String>) {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut vocab: Vec<String> = Vec::new();
    let mut df: Vec<u32> = Vec::new();
    for d in docs {
        // first-seen order (not HashSet order) so ids, and label word order on ties, are stable
        let mut seen = HashSet::new();
        for t in d.iter().map(String::as_str).filter(|t| seen.insert(*t)) {
            let id = *ids.entry(t).or_insert_with(|| {
                vocab.push(t.to_string());
                df.push(0);
                (vocab.len() - 1) as u32
            });
            df[id as usize] += 1;
        }
    }
    let n = docs.len() as f32;
    let vecs = docs
        .iter()
        .map(|d| {
            let mut counts: HashMap<u32, f32> = HashMap::new();
            for t in d.iter() {
                *counts.entry(ids[t.as_str()]).or_default() += 1.0;
            }
            let mut v: Vector = counts
                .into_iter()
                .filter(|(id, _)| df[*id as usize] >= 2)
                .map(|(id, c)| (id, (1.0 + c.ln()) * (((n + 1.0) / (df[id as usize] as f32 + 1.0)).ln() + 1.0)))
                .collect();
            v.sort_unstable_by_key(|(id, _)| *id);
            let norm = v.iter().map(|(_, w)| w * w).sum::<f32>().sqrt();
            v.iter_mut().for_each(|(_, w)| *w /= norm);
            v
        })
        .collect();
    (vecs, vocab)
}

fn cosine(a: &Vector, b: &Vector) -> f32 {
    let (mut i, mut j, mut s) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                s += a[i].1 * b[j].1;
                i += 1;
                j += 1;
            }
        }
    }
    s
}

struct Model {
    name: Vec<Vector>,
    content: Vec<Vector>,
    name_vocab: Vec<String>,
    content_vocab: Vec<String>,
    /// Unit-length meaning embeddings (semantic mode only).
    emb: Vec<Option<Vec<f32>>>,
    /// The meaning model's cosine calibration (floor, ceil).
    sem: (f32, f32),
}

impl Model {
    /// Blend of name and content similarity; uses whichever signals both files have. In semantic
    /// mode the meaning similarity can raise it (never lower it), so word matches still count.
    fn sim(&self, a: usize, b: usize) -> f32 {
        let lexical = self.lexical_sim(a, b);
        match (&self.emb[a], &self.emb[b]) {
            (Some(x), Some(y)) => lexical.max(semantic_score(x.iter().zip(y).map(|(p, q)| p * q).sum(), self.sem)),
            _ => lexical,
        }
    }

    fn lexical_sim(&self, a: usize, b: usize) -> f32 {
        let has = |v: &Vec<Vector>| !v[a].is_empty() && !v[b].is_empty();
        match (has(&self.name), has(&self.content)) {
            (true, true) => 0.5 * (cosine(&self.name[a], &self.name[b]) + cosine(&self.content[a], &self.content[b])),
            (true, false) => cosine(&self.name[a], &self.name[b]),
            (false, true) => cosine(&self.content[a], &self.content[b]),
            (false, false) => 0.0,
        }
    }

    fn label(&self, members: &[usize]) -> String {
        let top = |vecs: &Vec<Vector>, vocab: &Vec<String>| {
            let mut w: HashMap<u32, f32> = HashMap::new();
            for &m in members {
                for &(id, x) in &vecs[m] {
                    *w.entry(id).or_default() += x;
                }
            }
            let mut terms: Vec<_> = w.into_iter().collect();
            terms.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            label_words(terms.iter().map(|&(id, x)| (vocab[id as usize].as_str(), x)))
        };
        let l = top(&self.name, &self.name_vocab);
        if l.is_empty() { top(&self.content, &self.content_vocab) } else { l }
    }
}

/// Up to 3 words from terms sorted by weight, skipping 2-letter bits and LABEL_STOP words.
fn label_words<'a>(terms: impl Iterator<Item = (&'a str, f32)>) -> String {
    terms.filter(|(t, _)| t.chars().count() >= 3 && !LABEL_STOP.contains(t)).take(3).map(|(t, _)| title(t)).collect::<Vec<_>>().join(" ")
}

fn title(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Average-linkage hierarchical clustering, cut where similarity drops below `min_sim`.
/// `rows_done(i)` reports progress through the pairwise matrix (the slow part).
fn cluster(idx: &[usize], model: &Model, min_sim: f32, rows_done: &dyn Fn(usize), cancel: &AtomicBool) -> Result<Vec<Vec<usize>>, String> {
    let n = idx.len();
    if n < 2 {
        return Ok(idx.iter().map(|&i| vec![i]).collect());
    }
    let mut cond = Vec::with_capacity(n * (n - 1) / 2);
    for i in 0..n {
        if cancel.load(Relaxed) {
            return Err(CANCELLED.into());
        }
        rows_done(i);
        for j in i + 1..n {
            cond.push(1.0 - model.sim(idx[i], idx[j]));
        }
    }
    let dendro = kodama::linkage(&mut cond, n, kodama::Method::Average);
    let mut parent: Vec<usize> = (0..2 * n - 1).collect();
    for (s, step) in dendro.steps().iter().enumerate() {
        if step.dissimilarity <= 1.0 - min_sim {
            parent[step.cluster1] = n + s;
            parent[step.cluster2] = n + s;
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (leaf, &file) in idx.iter().enumerate() {
        let mut r = leaf;
        while parent[r] != r {
            r = parent[r];
        }
        groups.entry(r).or_default().push(file);
    }
    Ok(groups.into_values().collect())
}

fn avg_sim(members: &[usize], model: &Model) -> f32 {
    let m = &members[..members.len().min(50)];
    let (mut s, mut k) = (0.0, 0);
    for i in 0..m.len() {
        for j in i + 1..m.len() {
            s += model.sim(m[i], m[j]);
            k += 1;
        }
    }
    if k == 0 { 0.0 } else { s / k as f32 }
}

// ---------- proposals ----------

/// Whether folder `dir` is `target` or inside it: a rule's file there (e.g. in a year subfolder)
/// is already in place.
fn in_folder(dir: &str, target: &str) -> bool {
    target.is_empty() && dir.is_empty() || dir == target || (!target.is_empty() && dir.starts_with(&format!("{target}/")))
}

/// The folder `rel` (a file path) is proposed as part of: its shallowest ancestor folder that is
/// not open while every folder above it is. None = the file is proposed on its own.
fn unit_of(rel: &str, open: &[String]) -> Option<String> {
    if open.iter().any(|o| o == "*") {
        return None;
    }
    let mut cur = String::new();
    for part in Path::new(rel).parent()?.iter().filter_map(|p| p.to_str()) {
        cur = if cur.is_empty() { part.to_string() } else { format!("{cur}/{part}") };
        if !open.contains(&cur) {
            return Some(cur);
        }
    }
    None
}

/// Folders proposed as a whole for this `open` set, with their file counts.
pub fn closed_folders(root: &Path, ignore: &[String], open: &[String]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for e in walk(root, ignore).filter(|e| e.file_type().is_file()) {
        if let Some(u) = unit_of(&rel_str(root, e.path()), open) {
            *out.entry(u).or_default() += 1;
        }
    }
    out
}

/// Merge the files of each closed folder into one unit: its name plus every name, word and
/// meaning found anywhere inside it. Its type family is the most common one inside.
// ponytail: a folder's words are all its files' words concatenated; cap per file if huge folders
// make vectorizing slow.
fn fold_units(files: Vec<FileInfo>, open: &[String]) -> Vec<FileInfo> {
    let mut out = Vec::new();
    let mut folders: BTreeMap<String, Vec<FileInfo>> = BTreeMap::new();
    for f in files {
        match unit_of(&f.rel, open) {
            Some(u) => folders.entry(u).or_default().push(f),
            None => out.push(f),
        }
    }
    for (rel, inside) in folders {
        let mut fams: BTreeMap<&str, usize> = BTreeMap::new();
        inside.iter().for_each(|f| *fams.entry(f.family).or_default() += 1);
        let family = fams.iter().max_by_key(|(_, &c)| c).map(|(&f, _)| f).unwrap_or("Other");
        let mut name_tokens = name_tokens(Path::new(&rel).file_name().and_then(|n| n.to_str()).unwrap_or(""));
        let mut content_tokens = Vec::new();
        let mut sum: Option<Vec<f32>> = None;
        for f in &inside {
            name_tokens.extend(f.name_tokens.iter().cloned());
            content_tokens.extend(f.content_tokens.iter().cloned());
            if let Some(e) = &f.embedding {
                let s = sum.get_or_insert_with(|| vec![0.0; e.len()]);
                s.iter_mut().zip(e).for_each(|(a, b)| *a += b);
            }
        }
        let embedding = sum.map(|mut s| {
            let n = s.iter().map(|x| x * x).sum::<f32>().sqrt().max(f32::EPSILON);
            s.iter_mut().for_each(|x| *x /= n);
            s
        });
        let parent = Path::new(&rel).parent().and_then(Path::to_str).unwrap_or("").to_string();
        out.push(FileInfo { files_in: inside.len(), rel, parent, family, year: None, name_tokens, content_tokens, embedding });
    }
    out
}

pub fn analyze(root: &Path, opts: &Opts, progress: Progress, cancel: &AtomicBool) -> Result<Vec<Group>, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let scanned = scan(root, opts, progress, cancel)?;
    // Files a saved rule matches go straight to its folder and skip clustering. Matched before
    // folding, so rules also reach files inside folders kept whole; those files still count
    // towards their folder (it's judged by, and moves, everything inside it).
    let rules = load_rules(root);
    let mut ruled: Vec<Vec<FileMove>> = vec![Vec::new(); rules.len()];
    let scanned: Vec<FileInfo> = scanned
        .into_iter()
        .filter(|f| match rules.iter().position(|r| r.matches(f.family, &f.name_tokens)) {
            Some(r) => {
                if !in_folder(&f.parent, &rules[r].target) {
                    ruled[r].push(FileMove { src: f.rel.clone(), sub: String::new() });
                }
                unit_of(&f.rel, &opts.open).is_some() // ruled (or in place); kept only inside a closed folder
            }
            None => true,
        })
        .collect();
    let files = fold_units(scanned, &opts.open);
    progress("grouping", 0, files.len());
    let names: Vec<_> = files.iter().map(|f| &f.name_tokens).collect();
    let contents: Vec<_> = files.iter().map(|f| &f.content_tokens).collect();
    let (name, name_vocab) = vectorize(&names);
    let (content, content_vocab) = vectorize(&contents);
    let emb = files.iter().map(|f| f.embedding.clone().filter(|_| opts.semantic)).collect();
    let model = Model { name, content, name_vocab, content_vocab, emb, sem: spec(&opts.model).sem };

    let mut by_family: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut dir_total: HashMap<&str, usize> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        *dir_total.entry(&f.parent).or_default() += 1;
        by_family.entry(f.family).or_default().push(i);
    }
    let mut groups: Vec<Group> = rules
        .iter()
        .zip(ruled)
        .filter(|(_, mv)| !mv.is_empty())
        .map(|(r, mv)| Group {
            label: title_case(&r.words),
            kind: "rule".into(),
            target: r.target.clone(),
            reason: format!("Your rule: {} with \u{201c}{}\u{201d} in the name go to {}", r.family.to_lowercase(), r.words.join(" "), where_(&r.target)),
            score: 0.0,
            family: r.family.clone(),
            files: mv,
            already: Vec::new(),
            rule_words: r.words.clone(),
            dirs: BTreeMap::new(),
        })
        .collect();

    let mut loose: BTreeMap<&str, Vec<FileMove>> = BTreeMap::new();
    let mut grouped = 0; // files of already-finished families, for the progress bar
    for (fam, idx) in by_family {
        // ponytail: progress counts matrix rows, and later rows are cheaper, so the bar speeds up
        // towards the end of each family. Count pairs instead if that bothers anyone.
        let clusters = if idx.len() <= MAX_CLUSTER_FAMILY {
            cluster(&idx, &model, opts.min_sim, &|i| progress("grouping", grouped + i, files.len()), cancel)?
        } else {
            let mut sig: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for &i in &idx {
                let mut t = files[i].name_tokens.clone();
                t.sort();
                // empty signature -> unique key, so nameless files stay singletons
                let key = if t.is_empty() { format!("\0{i}") } else { t.join(" ") };
                sig.entry(key).or_default().push(i);
            }
            sig.into_values().collect()
        };
        for members in clusters {
            if members.len() == 1 {
                let f = &files[members[0]];
                if opts.singletons && f.parent.is_empty() && f.files_in == 0 && fam != "Other" {
                    loose.entry(fam).or_default().push(FileMove { src: f.rel.clone(), sub: String::new() });
                }
                continue;
            }
            if let Some(g) = propose(&members, &files, &dir_total, &model, fam, opts) {
                groups.push(g);
            }
        }
        grouped += idx.len();
        progress("grouping", grouped, files.len());
    }
    for (fam, mv) in loose {
        groups.push(Group {
            label: fam.to_string(),
            kind: "type".into(),
            target: fam.to_string(),
            reason: format!("{} loose file(s) in the top folder with nothing similar, grouped by type", mv.len()),
            score: 0.0,
            family: fam.to_string(),
            files: mv,
            already: Vec::new(),
            rule_words: Vec::new(),
            dirs: BTreeMap::new(),
        });
    }
    // Words shared by every file's name; a rule saved from the group matches files with all of them.
    // Folders kept whole don't count: rules match files, whatever their destination folder is called.
    let tokens: HashMap<&str, &Vec<String>> = files.iter().filter(|f| f.files_in == 0).map(|f| (f.rel.as_str(), &f.name_tokens)).collect();
    for g in groups.iter_mut().filter(|g| g.kind != "rule" && g.kind != "type") {
        let mut names = g.files.iter().map(|f| f.src.as_str()).chain(g.already.iter().map(String::as_str)).filter_map(|s| tokens.get(s));
        let mut common: Vec<String> = names.next().map(|t| t.to_vec()).unwrap_or_default();
        for t in names {
            common.retain(|w| t.contains(w));
        }
        common.dedup();
        g.rule_words = common;
    }
    // Which members are folders, for the UI. Rules only match files, so none for groups that move folders.
    let units: HashMap<&str, usize> = files.iter().filter(|f| f.files_in > 0).map(|f| (f.rel.as_str(), f.files_in)).collect();
    for g in &mut groups {
        g.dirs = g.files.iter().map(|f| f.src.as_str()).chain(g.already.iter().map(String::as_str))
            .filter_map(|s| units.get(s).map(|&n| (s.to_string(), n))).collect();
        if g.files.iter().any(|f| g.dirs.contains_key(&f.src)) {
            g.rule_words.clear();
        }
    }
    // A destination that is (or is inside) a folder another group moves follows that folder to its
    // new place, so files don't land in a folder that is about to leave (or recreate it).
    // apply() moves such folders before the files headed into them.
    // ponytail: one pass; a folder moving into a folder that itself moves isn't chased further.
    let moved: Vec<(String, String)> = groups
        .iter()
        .flat_map(|g| g.files.iter().filter(|f| g.dirs.contains_key(&f.src)).map(move |f| {
            let dir = if f.sub.is_empty() { g.target.clone() } else { format!("{}/{}", g.target, f.sub) };
            let name = Path::new(&f.src).file_name().and_then(|n| n.to_str()).unwrap_or("");
            (f.src.clone(), if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") })
        }))
        .collect();
    for g in &mut groups {
        if let Some((from, to)) = moved.iter().find(|(from, _)| in_folder(&g.target, from) && !g.files.iter().any(|f| &f.src == from)) {
            g.target = format!("{to}{}", &g.target[from.len()..]);
        }
    }
    let rank = |k: &str| match k { "rule" => 0, "existing" => 1, "new" => 2, _ => 3 };
    groups.sort_by(|a, b| rank(&a.kind).cmp(&rank(&b.kind)).then(b.score.total_cmp(&a.score)));
    Ok(groups)
}

/// Deepest folder containing all given folders ("" = root).
fn common_ancestor<'a>(dirs: impl Iterator<Item = &'a str>) -> String {
    let mut common: Option<Vec<&str>> = None;
    for d in dirs {
        let parts: Vec<&str> = d.split('/').filter(|s| !s.is_empty()).collect();
        common = Some(match common {
            None => parts,
            Some(c) => c.iter().zip(&parts).take_while(|(a, b)| a == b).map(|(a, _)| *a).collect(),
        });
    }
    common.unwrap_or_default().join("/")
}

fn propose(members: &[usize], files: &[FileInfo], dir_total: &HashMap<&str, usize>, model: &Model, fam: &str, opts: &Opts) -> Option<Group> {
    let len = members.len();
    let mut per_dir: BTreeMap<&str, usize> = BTreeMap::new();
    for &m in members {
        *per_dir.entry(&files[m].parent).or_default() += 1;
    }
    // Most populated folder; BTreeMap order makes ties deterministic.
    let (home, count) = per_dir.iter().fold(("", 0), |best, (d, c)| if *c > best.1 { (*d, *c) } else { best });
    // Members linked only by meaning may share no words: fall back to the type family.
    let label = Some(model.label(members)).filter(|l| !l.is_empty()).unwrap_or_else(|| fam.to_string());
    let score = avg_sim(members, model);

    // Home = a folder (not the root) holding most of the group, where the group is also a big
    // share of the folder. A messy Downloads with 2 related files out of 300 is not their home.
    // Defaults 1/2 and 1/3 (Opts::home_share / folder_share).
    // One whole folder among loose files: the files join that folder. Also when a new folder's
    // name would land on a member folder (it would be moved into itself).
    let folders: Vec<usize> = members.iter().copied().filter(|&m| files[m].files_in > 0).collect();
    let base = common_ancestor(per_dir.keys().copied());
    let new_target = if base.is_empty() { label.clone() } else { format!("{base}/{label}") };
    let clash = folders.iter().copied().find(|&m| new_target == files[m].rel || new_target.starts_with(&format!("{}/", files[m].rel)));
    if let Some(h) = clash.or(if folders.len() == 1 { Some(folders[0]) } else { None }) {
        let home = &files[h].rel;
        let mv: Vec<FileMove> = members.iter().filter(|&&m| m != h).map(|&m| FileMove { src: files[m].rel.clone(), sub: String::new() }).collect();
        return Some(Group {
            label,
            kind: "existing".into(),
            target: home.clone(),
            reason: format!("{} similar to what folder {home} holds", plural(mv.len(), "item")),
            score,
            family: fam.to_string(),
            files: mv,
            already: vec![home.clone()],
            rule_words: Vec::new(),
            dirs: BTreeMap::new(),
        });
    }

    let c = count as f32;
    if !home.is_empty() && count >= 2 && c >= opts.home_share * len as f32 && c >= opts.folder_share * dir_total[home] as f32 {
        let mv: Vec<FileMove> = members
            .iter()
            .filter(|&&m| files[m].parent != home)
            .map(|&m| FileMove { src: files[m].rel.clone(), sub: String::new() })
            .collect();
        if mv.is_empty() {
            return None; // already organised
        }
        return Some(Group {
            label,
            kind: "existing".into(),
            target: home.to_string(),
            reason: format!("{count} of {len} similar files are already in {home}"),
            score,
            family: fam.to_string(),
            files: mv,
            already: members.iter().filter(|&&m| files[m].parent == home).take(12).map(|&m| files[m].rel.clone()).collect(),
            rule_words: Vec::new(),
            dirs: BTreeMap::new(),
        });
    }

    let target = new_target;
    let years: HashSet<i64> = members.iter().filter_map(|&m| files[m].year).collect();
    let by_year = len >= opts.year_split_min && years.len() > 1;
    let mv: Vec<FileMove> = members
        .iter()
        .map(|&m| {
            let sub = match files[m].year {
                Some(y) if by_year => y.to_string(),
                _ => String::new(),
            };
            FileMove { src: files[m].rel.clone(), sub }
        })
        .filter(|f| {
            let dest = if f.sub.is_empty() { target.clone() } else { format!("{target}/{}", f.sub) };
            Path::new(&f.src).parent() != Some(Path::new(&dest))
        })
        .collect();
    if mv.is_empty() {
        return None;
    }
    let mut reason = if per_dir.len() == 1 {
        format!("{len} similar files mixed with unrelated ones, gathering into their own folder")
    } else {
        format!("{len} similar files spread over {} folders", per_dir.len())
    };
    if by_year {
        reason += ", split by year";
    }
    Some(Group { label, kind: "new".into(), target, reason, score, family: fam.to_string(), files: mv, already: Vec::new(), rule_words: Vec::new(), dirs: BTreeMap::new() })
}

fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
}

// ---------- apply / undo ----------

/// Relative path that cannot escape the root (no `..`, no absolute paths). Empty allowed only if `allow_empty`.
fn safe_rel(s: &str, allow_empty: bool) -> Result<PathBuf, String> {
    let p = PathBuf::from(s.trim());
    if !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("unsafe path '{s}'"));
    }
    if p.as_os_str().is_empty() && !allow_empty {
        return Err("empty path".into());
    }
    Ok(p)
}

fn rel_str(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().into_owned()
}

/// First free name in `dir`: "a.pdf", "a (1).pdf", "a (2).pdf"...
// ponytail: exists-check then rename has a tiny race window if another program creates the same
// name in between; acceptable for an interactive desktop tool.
fn free_name(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if first.symlink_metadata().is_err() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or(name).to_string_lossy();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|c| c.symlink_metadata().is_err())
        .unwrap()
}

/// Rename; across filesystems fall back to copy + verify size + remove original.
fn move_file(src: &Path, dst: &Path) -> Result<(), String> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // ponytail: folders only move by rename; copy them across drives if anyone needs it
        Err(e) if e.kind() == ErrorKind::CrossesDevices && src.is_dir() => Err("folder is on another drive, can't move it".into()),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            let copied = fs::copy(src, dst).map_err(|e| e.to_string());
            let src_len = fs::metadata(src).map(|m| m.len()).ok();
            if copied.is_err() || copied.as_ref().ok() != src_len.as_ref() {
                let _ = fs::remove_file(dst); // remove only our partial copy; original untouched
                return Err(copied.err().unwrap_or_else(|| "copy size mismatch".into()));
            }
            fs::remove_file(src).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Send files to the system Trash (recoverable from there, not via the app's undo).
fn trash_files(root: &Path, rels: &[String], progress: Progress, cancel: &AtomicBool, errors: &mut Vec<String>) -> (usize, bool) {
    let mut trashed = 0;
    for (i, rel) in rels.iter().enumerate() {
        if cancel.load(Relaxed) {
            return (trashed, true);
        }
        progress("trashing", i, rels.len());
        let r = safe_rel(rel, false).and_then(|p| {
            let path = root.join(p);
            if !path.symlink_metadata().map(|m| m.is_file()).unwrap_or(false) {
                return Err("file no longer exists".into());
            }
            trash::delete(&path).map_err(|e| e.to_string())
        });
        match r {
            Ok(()) => trashed += 1,
            Err(e) => errors.push(format!("{rel}: could not move to Trash: {e}")),
        }
    }
    (trashed, false)
}

/// Trash first, then move. Cancelling stops before the next file; moves done so far are kept
/// and logged for undo.
pub fn apply(root: &Path, moves: &[MoveReq], trash: &[String], progress: Progress, cancel: &AtomicBool) -> ApplyResult {
    let mut errors = Vec::new();
    let (trashed, mut cancelled) = trash_files(root, trash, progress, cancel, &mut errors);
    let (mut moved, mut logged) = (0, 0);
    if moves.is_empty() {
        return ApplyResult { moved, trashed, errors, cancelled };
    }
    // Created before the first change, so no file is ever moved without an undo record.
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = root.join(format!("{UNDO_PREFIX}{ms}.json"));
    let mut log = match fs::OpenOptions::new().append(true).create_new(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            errors.push(format!("could not create the undo log, nothing was moved: {e}"));
            return ApplyResult { moved, trashed, errors, cancelled };
        }
    };
    // Order: files leaving a folder that moves, then folders, then everything else (which may be
    // headed into a moved folder's new place, see analyze).
    let is_dir = |m: &MoveReq| safe_rel(&m.src, false).is_ok_and(|p| root.join(p).symlink_metadata().is_ok_and(|md| md.is_dir()));
    let dirs: Vec<&str> = moves.iter().filter(|m| is_dir(m)).map(|m| m.src.as_str()).collect();
    let rank = |m: &MoveReq| {
        if dirs.contains(&m.src.as_str()) { 1 } else if dirs.iter().any(|d| in_folder(Path::new(&m.src).parent().and_then(Path::to_str).unwrap_or(""), d)) { 0 } else { 2 }
    };
    let mut moves: Vec<&MoveReq> = moves.iter().collect();
    moves.sort_by_key(|m| rank(m)); // stable: keeps the UI's order within each rank
    for (i, m) in moves.iter().enumerate() {
        if cancel.load(Relaxed) {
            cancelled = true;
            break;
        }
        progress("moving", i, moves.len());
        let r = (|| -> Result<(), String> {
            let src_rel = safe_rel(&m.src, false)?;
            let dir_rel = safe_rel(&m.dir, true)?;
            let src = root.join(&src_rel);
            let is_dir = match src.symlink_metadata() {
                Ok(md) if md.is_file() => false,
                Ok(md) if md.is_dir() => true,
                _ => return Err("file no longer exists".into()),
            };
            if is_dir && dir_rel.starts_with(&src_rel) {
                return Err("a folder can't be moved into itself".into());
            }
            let dir = root.join(&dir_rel);
            if src.parent() == Some(dir.as_path()) {
                return Ok(());
            }
            let mut cur = PathBuf::new();
            for c in dir_rel.components() {
                cur.push(c);
                let p = root.join(&cur);
                match p.symlink_metadata() {
                    Ok(md) if md.is_dir() => {}
                    Ok(_) => return Err(format!("'{}' exists and is not a folder", cur.display())),
                    Err(_) => {
                        fs::create_dir(&p).map_err(|e| e.to_string())?;
                        logged += 1;
                        append_undo(&mut log, UndoLine::Dir(cur.to_string_lossy().into_owned()))?;
                    }
                }
            }
            let dst = free_name(&dir, src_rel.file_name().unwrap());
            move_file(&src, &dst)?;
            moved += 1;
            logged += 1;
            append_undo(&mut log, UndoLine::Move(src_rel.to_string_lossy().into_owned(), rel_str(root, &dst)))
        })();
        if let Err(e) = r {
            let stop = e.starts_with(UNDO_WRITE_FAILED);
            errors.push(format!("{}: {e}", m.src));
            if stop {
                break;
            }
        }
    }
    drop(log);
    if logged == 0 {
        let _ = fs::remove_file(&path); // nothing changed: no empty log to undo
    }
    ApplyResult { moved, trashed, errors, cancelled }
}

/// Which of these folders (relative to root) don't exist yet. Unsafe paths are left out.
pub fn missing_dirs(root: &Path, dirs: &[String]) -> Vec<String> {
    dirs.iter().filter(|d| safe_rel(d, true).is_ok_and(|p| !root.join(p).is_dir())).cloned().collect()
}

pub fn latest_undo_log(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(UNDO_PREFIX))
        .map(|e| e.path())
        .max()
}

/// Reverse an apply. Failed moves, and those skipped after a cancel, stay in the log so undo can
/// be run again to finish.
pub fn undo(root: &Path, log_path: &Path, progress: Progress, cancel: &AtomicBool) -> Result<ApplyResult, String> {
    let log = read_undo_log(log_path)?;
    let mut left = UndoLog { moves: Vec::new(), created_dirs: log.created_dirs.clone() };
    let (mut moved, mut errors, mut cancelled) = (0, Vec::new(), false);
    for (i, (src, dst)) in log.moves.iter().rev().enumerate() {
        cancelled |= cancel.load(Relaxed);
        if cancelled {
            left.moves.push((src.clone(), dst.clone()));
            continue;
        }
        progress("restoring", i, log.moves.len());
        let r = (|| -> Result<(), String> {
            let (s, d) = (root.join(safe_rel(src, false)?), root.join(safe_rel(dst, false)?));
            if s.symlink_metadata().is_ok() {
                return Err("original location is occupied by another file".into());
            }
            if !d.is_file() && !d.is_dir() {
                return Err("moved file is missing".into());
            }
            if let Some(p) = s.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            move_file(&d, &s)
        })();
        match r {
            Ok(()) => moved += 1,
            Err(e) => {
                errors.push(format!("{dst} -> {src}: {e}"));
                left.moves.push((src.clone(), dst.clone()));
            }
        }
    }
    // Only folders this app created, deepest first, and only if empty (remove_dir fails otherwise).
    for d in log.created_dirs.iter().rev() {
        if let Ok(p) = safe_rel(d, false) {
            let _ = fs::remove_dir(root.join(p));
        }
    }
    if left.moves.is_empty() {
        fs::remove_file(log_path).map_err(|e| e.to_string())?;
    } else {
        left.moves.reverse();
        fs::write(log_path, undo_lines(&left)).map_err(|e| e.to_string())?;
    }
    Ok(ApplyResult { moved, trashed: 0, errors, cancelled })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path) -> Vec<String> {
        let mut v: Vec<String> = WalkDir::new(root)
            .min_depth(1)
            .into_iter()
            .flatten()
            .map(|e| rel_str(root, e.path()))
            .filter(|p| p != CACHE_FILE)
            .collect();
        v.sort();
        v
    }

    #[test]
    fn label_words_skip_noise() {
        // filler and 2-letter bits dropped, at most 3 words
        assert_eq!(label_words([("fb", 9.0), ("files", 8.0), ("at", 7.0), ("invoice", 6.0)].into_iter()), "Invoice");
        assert_eq!(label_words([("och", 6.0), ("lego", 5.0), ("build", 4.0), ("instructions", 3.0), ("box", 1.0)].into_iter()), "Lego Build Instructions");
        assert_eq!(label_words([("at", 1.0)].into_iter()), ""); // empty: caller falls back
    }

    #[test]
    fn tokens_and_years() {
        assert_eq!(name_tokens("Invoice_Enel_2024_03-final"), ["invoice", "enel"]);
        assert_eq!(name_tokens("myTaxReturn2023 copy"), ["my", "tax", "return"]);
        assert_eq!(name_tokens("IMG_1234"), Vec::<String>::new());
        assert_eq!(year_from_unix(0), 1970);
        assert_eq!(year_from_unix(1_704_067_199), 2023); // 2023-12-31 23:59:59
        assert_eq!(year_from_unix(1_704_067_200), 2024); // 2024-01-01
    }

    #[test]
    fn parser_panics_are_contained() {
        assert_eq!(quiet_catch::<()>(|| panic!("bad font")), None);
        assert_eq!(quiet_catch(|| Some(1)), Some(1));
        assert!(!QUIET_PANICS.with(|q| q.get()), "quiet mode must be reset after a panic");
        let junk = std::env::temp_dir().join(format!("flocksort-junk-{}.pdf", std::process::id()));
        fs::write(&junk, b"%PDF-1.4 not really a pdf").unwrap();
        assert_eq!(pdf_text(&junk), None);
        fs::remove_file(junk).unwrap();
    }

    /// Touches the real system Trash, so not run by default: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn trash_really_moves_to_trash() {
        let dir = std::env::current_dir().unwrap().join("target/trash-test");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("flocksort-trash-test.txt"), "x").unwrap();
        let r = apply(&dir, &[], &["flocksort-trash-test.txt".into()], &|_, _, _| {}, &AtomicBool::new(false));
        assert_eq!(r.trashed, 1, "{:?}", r.errors);
        assert!(!dir.join("flocksort-trash-test.txt").exists());
    }

    #[test]
    fn office_zip_text() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!("flocksort-zip-{}.pptx", std::process::id()));
        let mut w = zip::ZipWriter::new(fs::File::create(&p).unwrap());
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, body) in [
            ("ppt/slides/slide1.xml", "<p:sld><a:p><a:t>Quarterly</a:t></a:p><a:p><a:t>budget</a:t></a:p></p:sld>"),
            ("ppt/slides/slide2.xml", "<a:p><a:t>forecast</a:t></a:p>"),
            ("ppt/notesSlides/notesSlide1.xml", "<a:t>ignored</a:t>"),
        ] {
            w.start_file(name, opt).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        let t = extract_text(&p, "pptx", 0).unwrap();
        assert_eq!(t.split_whitespace().collect::<Vec<_>>(), ["Quarterly", "budget", "forecast"]);
        assert_eq!(extract_text(&p, "xlsx", 0), None, "no sharedStrings entry -> no text");
        fs::remove_file(p).unwrap();
    }

    #[test]
    fn previews_snippet_and_exif_thumbnail() {
        let root = std::env::temp_dir().join(format!("flocksort-prev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "Quarterly   budget\n\nforecast for 2025 and beyond").unwrap();
        assert_eq!(snippet(&root, "a.txt", 100).as_deref(), Some("Quarterly budget forecast for 2025 and beyond"));
        assert_eq!(snippet(&root, "a.txt", 20).as_deref(), Some("Quarterly budget\u{2026}"));
        assert_eq!(snippet(&root, "../a.txt", 20), None, "paths outside the root are refused");
        assert_eq!(snippet(&root, "missing.pdf", 20), None);
        // TIFF/EXIF with only an IFD1 thumbnail pointing at a tiny fake JPEG.
        let thumb = [0xFF, 0xD8, 0xFF, 0xD9];
        let mut t: Vec<u8> = b"II*\0".to_vec();
        t.extend(8u32.to_le_bytes());
        t.extend(0u16.to_le_bytes()); // IFD0: no entries
        t.extend(14u32.to_le_bytes()); // -> IFD1 at 14
        t.extend(2u16.to_le_bytes());
        for (tag, v) in [(0x0201u16, 44u32), (0x0202, thumb.len() as u32)] {
            t.extend(tag.to_le_bytes());
            t.extend(4u16.to_le_bytes());
            t.extend(1u32.to_le_bytes());
            t.extend(v.to_le_bytes());
        }
        t.extend(0u32.to_le_bytes());
        assert_eq!(t.len(), 44);
        t.extend(thumb);
        fs::write(root.join("photo.tif"), &t).unwrap();
        assert_eq!(exif_thumbnail(&root, "photo.tif").as_deref(), Some(&thumb[..]));
        assert_eq!(exif_thumbnail(&root, "a.txt"), None);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Needs tesseract + pdftoppm + ImageMagick `convert`; skipped (passes) when they're missing.
    #[test]
    fn ocr_reads_scans_when_enabled() {
        if ocr_langs().is_none() || !has_pdftoppm() {
            eprintln!("tesseract/pdftoppm not installed: skipping");
            return;
        }
        let root = std::env::temp_dir().join(format!("flocksort-ocr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let made = std::process::Command::new("convert")
            .current_dir(&root)
            .args(["-size", "1400x400", "xc:white", "-pointsize", "60", "-fill", "black",
                   "-annotate", "+60+150", "Electricity invoice", "-annotate", "+60+280", "Total amount due", "scan.png"])
            .status()
            .is_ok_and(|s| s.success())
            && std::process::Command::new("convert").current_dir(&root).args(["scan.png", "scan.pdf"]).status().is_ok_and(|s| s.success());
        if !made {
            eprintln!("ImageMagick convert not available: skipping");
            return;
        }
        let go = AtomicBool::new(false);
        let words = |o: &Opts| {
            let mut f = scan(&root, o, &|_, _, _| {}, &go).unwrap();
            f.sort_by(|a, b| a.rel.cmp(&b.rel));
            f.into_iter().map(|f| (f.rel, f.content_tokens)).collect::<Vec<_>>()
        };
        assert!(words(&Opts::default()).iter().all(|(_, w)| w.is_empty()), "no OCR unless enabled");
        let on = words(&Opts { ocr: true, ..Opts::default() });
        for (rel, w) in &on {
            assert!(w.contains(&"electricity".to_string()) && w.contains(&"invoice".to_string()), "{rel}: {w:?}");
        }
        assert_eq!(on, words(&Opts { ocr: true, ..Opts::default() }), "cached result is reused");
        let png = pdf_thumbnail(&root, "scan.pdf", 320).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        fs::remove_dir_all(&root).unwrap();
    }

    /// Downloads the model into target/ on first run: `cargo test -- --ignored semantic`
    /// (`FLOCKSORT_MODEL=large` for the large one).
    #[test]
    #[ignore]
    fn semantic_calibration() {
        let ms = spec(&std::env::var("FLOCKSORT_MODEL").unwrap_or_default());
        // Opts.model_dir names the small model's folder; model_path() finds the chosen one from it.
        let base = std::env::current_dir().unwrap().join("target/model");
        let dir = model_path(&base, ms.id);
        download_model(&dir, ms, &|_, _, _| {}).unwrap();
        let mut m = load_model(&dir, ms).unwrap();
        let pairs = [
            ("electricity bill enel march total due", "bolletta luce enel marzo importo da pagare"),
            ("invoice electricity supplier payment", "bill power company amount owed"),
            ("holiday rome colosseum trip", "vacanza roma viaggio"),
            ("curriculum vitae work experience education", "resume career skills employment history"),
            ("electricity bill enel march total due", "holiday rome colosseum trip"),
            ("invoice electricity supplier payment", "chocolate cake recipe flour sugar eggs"),
            ("contratto affitto appartamento", "apartment rental lease agreement"),
            ("quarterly budget forecast marketing", "concert ticket stadium row seat"),
            ("tax return 2023 income", "dog vaccination veterinary record"),
        ];
        for (a, b) in pairs {
            let v = m.embed(vec![format!("{}{a}", ms.prefix), format!("{}{b}", ms.prefix)], None).unwrap();
            let n = |x: &Vec<f32>| x.iter().map(|p| p * p).sum::<f32>().sqrt();
            let cos = v[0].iter().zip(&v[1]).map(|(p, q)| p * q).sum::<f32>() / (n(&v[0]) * n(&v[1]));
            eprintln!("{cos:.3} -> {:.3}  {a} | {b}", semantic_score(cos, ms.sem));
        }
        let root = std::env::temp_dir().join(format!("flocksort-sem-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (p, body) in [
            ("a/scansione_7.txt", "Bolletta luce Enel marzo importo da pagare entro il 15"),
            ("b/doc_19.txt", "Electricity bill from the power company for March, total amount due"),
            ("a/x.mp3", "x"), ("a/y.zip", "x"), ("b/z.mp4", "x"), ("b/w.xlsx", "x"),
            ("c/notes_3.txt", "Recipe chocolate cake flour sugar eggs butter"),
        ] {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, body).unwrap();
        }
        let go = AtomicBool::new(false);
        let grouped = |semantic| {
            let o = Opts { semantic, model: ms.id.into(), model_dir: Some(base.clone()), singletons: false, ..Opts::default() };
            analyze(&root, &o, &|_, _, _| {}, &go).unwrap().iter().map(|g| { let mut f: Vec<_> = g.files.iter().map(|f| f.src.clone()).collect(); f.sort(); f }).collect::<Vec<_>>()
        };
        // the same pair as real files (name words + content), as Analyze embeds them
        let o = Opts { semantic: true, model: ms.id.into(), model_dir: Some(base.clone()), ..Opts::default() };
        let files = scan(&root, &o, &|_, _, _| {}, &go).unwrap();
        let emb = |n: &str| files.iter().find(|f| f.rel.ends_with(n)).unwrap().embedding.clone().unwrap();
        let (x, y, z) = (emb("scansione_7.txt"), emb("doc_19.txt"), emb("notes_3.txt"));
        let dot = |a: &Vec<f32>, b: &Vec<f32>| a.iter().zip(b).map(|(p, q)| p * q).sum::<f32>();
        eprintln!("files: bills {:.3}, bill vs recipe {:.3}, {:.3}", dot(&x, &y), dot(&x, &z), dot(&y, &z));
        assert!(grouped(false).is_empty());
        assert_eq!(grouped(true), [["a/scansione_7.txt", "b/doc_19.txt"]]);
        let o = Opts { semantic: true, model: ms.id.into(), model_dir: Some(base.clone()), singletons: false, ..Opts::default() };
        assert_eq!(analyze(&root, &o, &|_, _, _| {}, &go).unwrap()[0].label, "Documents", "no shared words: family name");
        assert_eq!(grouped(true), [["a/scansione_7.txt", "b/doc_19.txt"]], "cached embeddings give the same result");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn undo_log_survives_a_crash() {
        let root = std::env::temp_dir().join(format!("flocksort-undolog-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in ["a/1.txt", "a/2.txt", "a/3.txt"] {
            fs::create_dir_all(root.join("a")).unwrap();
            fs::write(root.join(f), f).unwrap();
        }
        let go = AtomicBool::new(false);
        let mv = |s: &str| MoveReq { src: s.into(), dir: "b/c".into() };
        let r = apply(&root, &[mv("a/1.txt"), mv("a/2.txt"), mv("a/3.txt")], &[], &|_, _, _| {}, &go);
        assert_eq!((r.moved, r.errors.len()), (3, 0));
        // Simulate a kill while the last line was being written: cut it in half.
        let log = latest_undo_log(&root).unwrap();
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 5, "2 folders + 3 moves, one line each:\n{text}");
        fs::write(&log, &text[..text.len() - 12]).unwrap();
        let u = undo(&root, &log, &|_, _, _| {}, &go).unwrap();
        assert_eq!((u.moved, u.errors.len()), (2, 0), "{:?}", u.errors);
        assert!(root.join("a/1.txt").exists() && root.join("a/2.txt").exists() && root.join("b/c/3.txt").exists());
        // Nothing to move -> no empty log left behind.
        let r = apply(&root, &[MoveReq { src: "a/1.txt".into(), dir: "a".into() }], &[], &|_, _, _| {}, &go);
        assert_eq!(r.moved, 0);
        assert!(latest_undo_log(&root).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rules_send_matching_files_and_skip_clustering() {
        let root = std::env::temp_dir().join(format!("flocksort-rules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for p in ["Docs/Invoices/Invoice_Enel_2023_11.pdf", "Downloads/Invoice_Enel_2024_01.pdf", "Downloads/invoice-enel-march.pdf",
                  "Downloads/enel_contract.pdf", "Downloads/invoice_enel.jpg", "Downloads/a.mp3", "Downloads/b.zip"] {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        let go = AtomicBool::new(false);
        let run = || analyze(&root, &Opts { singletons: false, ..Opts::default() }, &|_, _, _| {}, &go).unwrap();
        // Without rules: the usual "join existing folder" group, offering its shared name words.
        let before = run();
        assert!(before.iter().any(|g| g.rule_words.contains(&"enel".to_string())), "{before:#?}");
        assert!(save_rules(&root, &[Rule { words: vec!["x".into()], family: "Documents".into(), target: "../out".into() }]).is_err());
        let rule = Rule { words: vec!["Invoice".into(), "enel".into()], family: "Documents".into(), target: "Docs/Invoices".into() };
        save_rules(&root, &[rule.clone(), rule]).unwrap();
        assert_eq!(load_rules(&root).len(), 1, "duplicates collapse");
        let gs = run();
        let r = gs.iter().find(|g| g.kind == "rule").expect("rule group");
        assert_eq!(gs[0].kind, "rule", "rule groups come first");
        let mut srcs: Vec<_> = r.files.iter().map(|f| f.src.as_str()).collect();
        srcs.sort();
        assert_eq!(srcs, ["Downloads/Invoice_Enel_2024_01.pdf", "Downloads/invoice-enel-march.pdf"], "not the contract, not the jpg");
        assert!(r.label == "Invoice Enel" && r.target == "Docs/Invoices");
        assert!(!gs.iter().any(|g| g.kind != "rule" && g.files.iter().any(|f| f.src.contains("nvoice") && f.src.ends_with(".pdf"))));
        save_rules(&root, &[]).unwrap();
        assert!(!root.join(RULES_FILE).exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn watch_moves_only_new_settled_rule_matches() {
        let root = std::env::temp_dir().join(format!("flocksort-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mk = |p: &str| {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        };
        mk("Archive/invoice_enel_2019.pdf"); // there before watching: never touched
        save_rules(&root, &[Rule { words: vec!["invoice".into(), "enel".into()], family: "Documents".into(), target: "Docs/Invoices".into() }]).unwrap();
        let mut known = watch_snapshot(&root, &[]);
        std::thread::sleep(std::time::Duration::from_millis(50)); // filesystem clocks are coarse
        // moved after watching started (e.g. by undo): keeps its creation time, so not new
        fs::create_dir_all(root.join("Downloads")).unwrap();
        fs::rename(root.join("Archive/invoice_enel_2019.pdf"), root.join("Downloads/invoice_enel_2019.pdf")).unwrap();
        mk("Downloads/Invoice_Enel_May.pdf");
        mk("Downloads/holiday.jpg");
        mk("Docs/Invoices/invoice_enel_june.pdf"); // already where the rule wants it
        assert!(rule_moves(&root, &[], &mut known, WATCH_SETTLE).is_empty(), "too fresh: wait for it to settle");
        let moves = rule_moves(&root, &[], &mut known, std::time::Duration::ZERO);
        assert_eq!(moves.len(), 1);
        assert_eq!((moves[0].src.as_str(), moves[0].dir.as_str()), ("Downloads/Invoice_Enel_May.pdf", "Docs/Invoices"));
        assert!(rule_moves(&root, &[], &mut known, std::time::Duration::ZERO).is_empty(), "each file considered once");
        // ...even after something else moves it to a new path
        fs::rename(root.join("Downloads/Invoice_Enel_May.pdf"), root.join("Invoice_Enel_May.pdf")).unwrap();
        assert!(rule_moves(&root, &[], &mut known, std::time::Duration::ZERO).is_empty(), "moved file isn't new");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn settings_change_grouping() {
        assert!(glob("*.TMP", "a.tmp") && glob("backup*", "Backup 2024") && glob("?.txt", "a.txt"));
        assert!(!glob("*.tmp", "a.tmp.pdf") && !glob("?.txt", "ab.txt"));
        let root = std::env::temp_dir().join(format!("flocksort-opts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // Docs holds 2 of 3 invoices, but the invoices are only 2 of 6 files there.
        for p in ["Docs/invoice_enel_1.pdf", "Docs/invoice_enel_2.pdf", "Docs/a.mp3", "Docs/b.mp4", "Docs/c.zip", "Docs/d.xlsx",
                  "Downloads/invoice_enel_3.pdf", "Downloads/x.mp3", "Downloads/Backup/invoice_enel_4.pdf", "Downloads/junk.tmp"] {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        let go = AtomicBool::new(false);
        let run = |o: &Opts| analyze(&root, o, &|_, _, _| {}, &go).unwrap();
        let ignore = vec!["backup".into(), "*.TMP".into()];
        let all = |gs: &[Group]| gs.iter().flat_map(|g| g.files.iter().map(|f| f.src.clone()).chain(g.already.clone())).collect::<Vec<_>>();
        let strict = run(&Opts { ignore: ignore.clone(), folder_share: 0.5, ..Opts::default() });
        assert!(!strict.iter().any(|g| g.kind == "existing"), "{strict:#?}");
        assert!(all(&strict).iter().all(|s| !s.contains("Backup") && !s.ends_with(".tmp")), "ignored files must not appear");
        let loose = run(&Opts { ignore, folder_share: 0.3, ..Opts::default() });
        assert!(loose.iter().any(|g| g.kind == "existing" && g.target == "Docs"), "{loose:#?}");
        assert!(all(&run(&Opts::default())).iter().any(|s| s.contains("Backup")));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn eml_mime_decoding() {
        let mail = "Subject: =?UTF-8?B?RmF0dHVyYQ==?= =?UTF-8?B?IGx1Y2U=?= =?ISO-8859-1?Q?_caf=E9_bar?=\r\n\
            Content-Type: multipart/mixed;\r\n boundary=\"OUT\"\r\n\r\npreamble ignored\r\n\
            --OUT\r\nContent-Type: multipart/alternative; boundary=IN\r\n\r\n\
            --IN\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n\
            Bolletta luce=C3=A0 soft=\r\nbreak\r\n\
            --IN\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: base64\r\n\r\n\
            PHN0eWxlPi5mb28gewogIGNvbG9yOiByZWQgfQo8L3N0eWxlPjxwPkVuZWwmbmJzcDtlbmVyZ2lhPC9wPg==\r\n\
            --IN--\r\n\
            --OUT\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n\
            --OUT--\r\n";
        let words: Vec<_> = eml_text(mail).split_whitespace().map(str::to_owned).collect();
        assert_eq!(words, ["Fattura", "luce", "café", "bar", "Bolletta", "luceà", "softbreak", "Enel", "energia"]);
    }

    #[test]
    fn eml_words() {
        let mail = "From: a@b.c\r\nSubject: Enel invoice March\r\nContent-Type: multipart/alternative\r\n\r\n\
            --xyz\r\nContent-Type: text/html\r\n\r\n<p>Your <b>electricity</b> bill</p>\r\n\
            --xyz\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJcfsj6IKNSAwIG9iago8PC9MZW5ndGggNiAwIFI+Pg==\r\n--xyz--\r\n";
        let words: Vec<_> = eml_text(mail).split_whitespace().map(str::to_owned).collect();
        assert_eq!(words, ["Enel", "invoice", "March", "Your", "electricity", "bill"]);
    }

    #[test]
    fn scan_cache_hits_and_invalidates() {
        let root = std::env::temp_dir().join(format!("flocksort-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/notes.txt"), "shopping list milk").unwrap();
        let go = AtomicBool::new(false);
        let words = |r: &Path| scan(r, &Opts::default(), &|_, _, _| {}, &go).unwrap()[0].content_tokens.clone();
        assert_eq!(words(&root), ["shopping", "list", "milk"]);

        // Plant a marker in the cache: a second scan must use it instead of re-reading.
        let mut c = load_cache(&root);
        assert_eq!(c.files.len(), 1);
        c.files.values_mut().for_each(|v| v.1 = vec!["cached".into()]);
        fs::write(root.join(CACHE_FILE), serde_json::to_vec(&c).unwrap()).unwrap();
        assert_eq!(words(&root), ["cached"]);

        // Moving the file keeps the hit (same name, size, mtime); changing its size re-reads it.
        fs::rename(root.join("a/notes.txt"), root.join("notes.txt")).unwrap();
        assert_eq!(words(&root), ["cached"]);
        fs::write(root.join("notes.txt"), "shopping list milk eggs").unwrap();
        assert_eq!(words(&root), ["shopping", "list", "milk", "eggs"]);
        assert_eq!(load_cache(&root).files.len(), 1, "stale entries are dropped");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn safe_paths() {
        assert!(safe_rel("../etc", true).is_err());
        assert!(safe_rel("/etc", true).is_err());
        assert!(safe_rel("", false).is_err());
        assert!(safe_rel("Docs/Invoices/", true).is_ok());
    }

    #[test]
    fn closed_folders_move_whole_and_attract_loose_files() {
        let root = std::env::temp_dir().join(format!("flocksort-units-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for p in ["Invoices/2023/invoice_enel_01.pdf", "Invoices/2023/invoice_enel_02.pdf", "Invoices/invoice_enel_03.pdf",
            "invoice_enel_04.pdf", "Trips/rome/holiday_rome_1.jpg", "Trips/rome/holiday_rome_2.jpg", "Trips/rome/holiday_rome_3.jpg"] {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        assert_eq!(unit_of("Invoices/2023/a.pdf", &[]), Some("Invoices".into()));
        assert_eq!(unit_of("Invoices/2023/a.pdf", &["Invoices".into()]), Some("Invoices/2023".into()));
        assert_eq!(unit_of("Invoices/a.pdf", &["Invoices".into()]), None);
        assert_eq!(unit_of("a.pdf", &[]), None);
        assert!(in_folder("Invoices/2023", "Invoices") && in_folder("Invoices", "Invoices"));
        assert!(!in_folder("Invoices2", "Invoices") && !in_folder("Invoices", "") && in_folder("", ""));
        assert_eq!(unit_of("Invoices/2023/a.pdf", &["*".into()]), None);
        let open: Vec<String> = Vec::new();
        assert_eq!(closed_folders(&root, &[], &open).into_iter().collect::<Vec<_>>(), [("Invoices".to_string(), 3), ("Trips".to_string(), 3)]);

        let go = AtomicBool::new(false);
        let o = Opts { open: open.clone(), singletons: false, ..Opts::default() };
        let groups = analyze(&root, &o, &|_, _, _| {}, &go).unwrap();
        // the loose invoice joins the Invoices folder; nothing inside a closed folder is proposed
        let g = groups.iter().find(|g| g.target == "Invoices").unwrap_or_else(|| panic!("{groups:#?}"));
        assert_eq!(g.kind, "existing");
        assert_eq!(g.files.iter().map(|f| f.src.as_str()).collect::<Vec<_>>(), ["invoice_enel_04.pdf"]);
        assert_eq!(g.dirs.get("Invoices"), Some(&3));
        assert_eq!(g.rule_words, ["invoice", "enel"], "joining a folder kept whole can still be remembered");
        assert!(groups.iter().flat_map(|g| &g.files).all(|f| !f.src.contains('/')), "{groups:#?}");

        // a saved rule still reaches a file inside a folder kept whole
        save_rules(&root, &[Rule { words: vec!["holiday".into()], family: "Images".into(), target: "Photos".into() }]).unwrap();
        let groups = analyze(&root, &o, &|_, _, _| {}, &go).unwrap();
        let r = groups.iter().find(|g| g.kind == "rule").unwrap_or_else(|| panic!("{groups:#?}"));
        assert_eq!(r.files.len(), 3);
        assert!(r.files.iter().all(|f| f.src.starts_with("Trips/rome/")));
        // ...and those files still count towards their folder kept whole
        let t = groups.iter().flat_map(|g| g.dirs.iter()).find(|(d, _)| *d == "Trips");
        assert!(t.is_none_or(|(_, &n)| n == 3), "{groups:#?}");
        assert_eq!(closed_folders(&root, &[], &open).get("Trips"), Some(&3));
        fs::remove_file(root.join(RULES_FILE)).unwrap();

        // folders move by rename and come back with undo; never into themselves
        let before = tree(&root);
        let r = apply(&root, &[MoveReq { src: "Trips".into(), dir: "Archive".into() }, MoveReq { src: "Invoices".into(), dir: "Invoices/x".into() }], &[], &|_, _, _| {}, &go);
        assert_eq!(r.moved, 1);
        assert!(r.errors[0].contains("into itself"), "{:?}", r.errors);
        assert!(root.join("Archive/Trips/rome/holiday_rome_1.jpg").is_file());
        undo(&root, &latest_undo_log(&root).unwrap(), &|_, _, _| {}, &go).unwrap();
        assert_eq!(tree(&root), before);

        // whatever order the UI sends: files leave a moving folder first, then the folder moves,
        // then files go into its new place (no "Trips (1)", no missing sources)
        let r = apply(&root, &[
            MoveReq { src: "invoice_enel_04.pdf".into(), dir: "Archive/Trips".into() },
            MoveReq { src: "Trips".into(), dir: "Archive".into() },
            MoveReq { src: "Trips/rome/holiday_rome_1.jpg".into(), dir: "Photos".into() },
        ], &[], &|_, _, _| {}, &go);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        for p in ["Photos/holiday_rome_1.jpg", "Archive/Trips/invoice_enel_04.pdf", "Archive/Trips/rome/holiday_rome_2.jpg"] {
            assert!(root.join(p).is_file(), "{p}: {:?}", tree(&root));
        }
        undo(&root, &latest_undo_log(&root).unwrap(), &|_, _, _| {}, &go).unwrap();
        assert_eq!(tree(&root), before);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn plan_apply_undo_roundtrip() {
        let root = std::env::temp_dir().join(format!("flocksort-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (p, body) in [
            ("Docs/Invoices/Invoice_Enel_2023_11.pdf", "x"),
            ("Docs/Invoices/Invoice_Enel_2023_12.pdf", "x"),
            ("Docs/Invoices/Invoice_Enel_2024_02.pdf", "x"),
            ("Downloads/Invoice_Enel_2024_01.pdf", "x"),
            ("Downloads/holiday_rome_1.jpg", "x"),
            ("Downloads/holiday_rome_2.jpg", "x"),
            // unrelated clutter: makes Downloads not a "home" for the rome photos
            ("Downloads/setup_tool.zip", "x"),
            ("Downloads/budget.xlsx", "x"),
            ("Downloads/song.mp3", "x"),
            ("Downloads/clip.mp4", "x"),
            ("Downloads/readme.md", "x"),
            ("notes.txt", "shopping list milk eggs"),
        ] {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, body).unwrap();
        }
        let before = tree(&root);

        let go = AtomicBool::new(false);
        let last = std::cell::RefCell::new(Vec::new());
        let groups = analyze(&root, &Opts::default(), &|s, d, t| last.borrow_mut().push((s, d, t)), &go).unwrap();
        let seen = last.borrow();
        let n = before.iter().filter(|p| root.join(p).is_file()).count();
        assert!(seen.contains(&("counting", n, 0)));
        assert!(seen.contains(&("reading", n, n)));
        assert_eq!(seen.last(), Some(&("grouping", n, n)));
        assert!(seen.iter().all(|&(_, d, t)| t == 0 || d <= t), "done never exceeds total");
        // cancelling stops the scan with a recognisable error
        assert_eq!(analyze(&root, &Opts::default(), &|_, _, _| {}, &AtomicBool::new(true)).unwrap_err(), CANCELLED);
        let find = |k: &str, t: &str| groups.iter().find(|g| g.kind == k && g.target == t).unwrap_or_else(|| panic!("no {k} group {t}: {groups:#?}"));
        let inv = find("existing", "Docs/Invoices");
        assert_eq!(inv.files.iter().map(|f| f.src.as_str()).collect::<Vec<_>>(), ["Downloads/Invoice_Enel_2024_01.pdf"]);
        assert_eq!(inv.already.len(), 3);
        let rome = find("new", "Downloads/Holiday Rome");
        assert_eq!(rome.files.len(), 2);
        let probe = ["", "Docs/Invoices", "Downloads/Holiday Rome", "../escape"].map(String::from);
        assert_eq!(missing_dirs(&root, &probe), ["Downloads/Holiday Rome"]);
        let docs = find("type", "Documents");
        assert_eq!(docs.files[0].src, "notes.txt");

        // Apply everything, plus a hostile request that must be rejected.
        let mut moves: Vec<MoveReq> = groups
            .iter()
            .flat_map(|g| g.files.iter().map(move |f| MoveReq { src: f.src.clone(), dir: g.target.clone() }))
            .collect();
        moves.push(MoveReq { src: "notes.txt".into(), dir: "../escape".into() });
        // unsafe/missing trash requests are refused without touching anything
        let bad = apply(&root, &[], &["../x".into(), "missing.txt".into()], &|_, _, _| {}, &go);
        assert_eq!((bad.trashed, bad.errors.len()), (0, 2));
        let res = apply(&root, &moves, &[], &|_, _, _| {}, &go);
        assert_eq!(res.moved, 4, "{:?}", res.errors);
        assert_eq!(res.errors.len(), 1);
        assert!(root.join("Docs/Invoices/Invoice_Enel_2024_01.pdf").is_file());
        assert!(root.join("Downloads/Holiday Rome/holiday_rome_2.jpg").is_file());
        assert!(root.join("Documents/notes.txt").is_file());
        assert!(!root.parent().unwrap().join("escape").exists());

        let log = latest_undo_log(&root).unwrap();
        // a cancelled undo restores nothing and keeps the whole log for a later retry
        let res = undo(&root, &log, &|_, _, _| {}, &AtomicBool::new(true)).unwrap();
        assert!(res.cancelled && res.moved == 0);
        let res = undo(&root, &log, &|_, _, _| {}, &go).unwrap();
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        assert_eq!(tree(&root), before, "undo must restore the exact tree");
        fs::remove_dir_all(&root).unwrap();
    }
}
