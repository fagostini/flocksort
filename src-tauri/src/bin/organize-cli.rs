//! Command-line front-end: same engine as the desktop app, no window.
use organize::organizer::{self, ApplyResult, MoveReq, Opts};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "usage: organize-cli <plan|apply|undo> <folder> [options]

  plan    show the proposals (changes nothing)
  apply   move every proposed file and write an undo log (never deletes)
  undo    reverse the last apply in <folder>; repeat to go further back

options for plan / apply:
  --sim <0.2-0.9>        similarity threshold (default 0.5)
  --no-loose             don't sort loose top-level files into type folders
  --home-share <0-1>     home folder holds at least this share of the group (default 0.5)
  --folder-share <0-1>   group is at least this share of its home folder (default 0.33)
  --year-split <n>       year subfolders for new folders of at least n files (default 15)
  --ignore <glob>        skip file/folder names matching, e.g. '*.tmp' (repeatable)
  --ocr                  read text from scans and photos with tesseract (slow)
  --json                 plan only: print the proposals as JSON";

fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn num<T: std::str::FromStr>(flag: &str, v: Option<&String>) -> Result<T, String> {
    v.and_then(|v| v.parse().ok()).ok_or(format!("{flag} needs a number\n\n{USAGE}"))
}

fn run(args: Vec<String>) -> Result<(), String> {
    let (Some(cmd), Some(root)) = (args.first(), args.get(1)) else { return Err(USAGE.into()) };
    let root = Path::new(root);
    let (mut opts, mut json) = (Opts::default(), false);
    let mut it = args[2..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sim" => opts.min_sim = num(a, it.next())?,
            "--home-share" => opts.home_share = num(a, it.next())?,
            "--folder-share" => opts.folder_share = num(a, it.next())?,
            "--year-split" => opts.year_split_min = num(a, it.next())?,
            "--ignore" => opts.ignore.push(it.next().ok_or(format!("--ignore needs a pattern\n\n{USAGE}"))?.clone()),
            "--no-loose" => opts.singletons = false,
            "--ocr" => opts.ocr = true,
            "--json" => json = true,
            _ => return Err(format!("unknown option {a}\n\n{USAGE}")),
        }
    }
    let quiet = |_: &str, _: usize, _: usize| {};
    // ponytail: no Ctrl-C handling; interrupting `apply` mid-way leaves moved files without an
    // undo log for that run. Add the ctrlc crate and set this flag if that matters.
    let go = AtomicBool::new(false);
    match cmd.as_str() {
        "plan" | "apply" => {
            let groups = organizer::analyze(root, &opts, &quiet, &go)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&groups).map_err(|e| e.to_string())?);
                return Ok(());
            }
            let moves: Vec<MoveReq> = groups
                .iter()
                .flat_map(|g| {
                    g.files.iter().map(move |f| MoveReq {
                        src: f.src.clone(),
                        dir: if f.sub.is_empty() { g.target.clone() } else { format!("{}/{}", g.target, f.sub) },
                    })
                })
                .collect();
            for g in &groups {
                println!("{} [{}] -> {}/  ({:.0}% similar: {})", g.label, g.kind, g.target, g.score * 100.0, g.reason);
                for f in &g.files {
                    println!("    {}", f.src);
                }
            }
            if cmd == "plan" {
                println!("\n{} files in {} groups would move. Nothing changed; run `apply` to move them.", moves.len(), groups.len());
                return Ok(());
            }
            report("Moved", organizer::apply(root, &moves, &[], &quiet, &go))
        }
        "undo" => {
            let log = organizer::latest_undo_log(root).ok_or("Nothing to undo in this folder")?;
            report("Restored", organizer::undo(root, &log, &quiet, &go)?)
        }
        _ => Err(USAGE.into()),
    }
}

fn report(verb: &str, r: ApplyResult) -> Result<(), String> {
    println!("\n{verb} {} file(s).", r.moved);
    if r.errors.is_empty() {
        return Ok(());
    }
    Err(format!("{} problem(s):\n  {}", r.errors.len(), r.errors.join("\n  ")))
}
