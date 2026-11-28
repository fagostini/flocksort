//! Command-line front-end: same engine as the desktop app, no window.
use flocksort::organizer::{self, ApplyResult, MoveReq, Opts};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "usage: flocksort-cli <plan|apply|undo> <folder> [options]
       flocksort-cli rules <folder> [--forget <n>]
       flocksort-cli watch <folder> [--ignore <glob>]...
       flocksort-cli download-model [--large]

  plan    show the proposals (changes nothing)
  apply   move every proposed file and write an undo log (never deletes)
  undo    reverse the last apply in <folder>; repeat to go further back
  watch   keep running; move files that arrive later and match a rule (after 60 s unchanged).
          Each batch is a normal apply, so `undo` reverses it. Stop with Ctrl-C.
  rules   list the folder's saved rules (made in the app); --forget <n> deletes rule n
  download-model   fetch the meaning model (~240 MB, once) used by --semantic;
                   --large fetches the more accurate large model (~1.1 GB) instead

options for plan / apply:
  --sim <0.2-0.9>        similarity threshold (default 0.5)
  --no-loose             don't sort loose top-level files into type folders
  --home-share <0-1>     home folder holds at least this share of the group (default 0.5)
  --folder-share <0-1>   group is at least this share of its home folder (default 0.33)
  --year-split <n>       year subfolders for new folders of at least n files (default 15)
  --ignore <glob>        skip file/folder names matching, e.g. '*.tmp' (repeatable)
  --ocr                  read text from scans and photos with tesseract (slow)
  --semantic             also group by meaning, across wording and languages (needs download-model)
  --large                with --semantic: use the large model (needs download-model --large)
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

/// Same folder the desktop app uses: <data dir>/app.flocksort/model.
fn model_dir() -> Option<std::path::PathBuf> {
    let env = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let data = if cfg!(windows) {
        env("APPDATA")?
    } else if cfg!(target_os = "macos") {
        env("HOME")?.join("Library/Application Support")
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share")))?
    };
    Some(data.join("app.flocksort/model"))
}

fn run(args: Vec<String>) -> Result<(), String> {
    if args.first().map(String::as_str) == Some("download-model") {
        let spec = organizer::spec(if args.get(1).map(String::as_str) == Some("--large") { "large" } else { "small" });
        let dir = organizer::model_path(&model_dir().ok_or("can't find the user data folder")?, spec.id);
        eprintln!("Downloading the {} meaning model to {} (once)...", spec.id, dir.display());
        organizer::download_model(&dir, spec, &|_, _, _| {})?;
        println!("Model ready.");
        return Ok(());
    }
    let (Some(cmd), Some(root)) = (args.first(), args.get(1)) else { return Err(USAGE.into()) };
    let root = Path::new(root);
    if cmd == "watch" {
        let ignore: Vec<String> = args[2..].windows(2).filter(|w| w[0] == "--ignore").map(|w| w[1].clone()).collect();
        if organizer::load_rules(root).is_empty() {
            return Err("No rules in this folder yet: make some in the app (Remember on a group) first.".into());
        }
        let mut known = organizer::watch_snapshot(root, &ignore);
        eprintln!("Watching {} for new files that match a rule (Ctrl-C to stop)...", root.display());
        let never = AtomicBool::new(false);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let moves = organizer::rule_moves(root, &ignore, &mut known, organizer::WATCH_SETTLE);
            if moves.is_empty() {
                continue;
            }
            for m in &moves {
                println!("{} -> {}/", m.src, m.dir);
            }
            let r = organizer::apply(root, &moves, &[], &|_, _, _| {}, &never);
            for e in &r.errors {
                eprintln!("  problem: {e}");
            }
        }
    }
    if cmd == "rules" {
        let mut rules = organizer::load_rules(root);
        if let Some(n) = args.get(2).filter(|a| *a == "--forget").and(args.get(3)) {
            let i: usize = n.parse().ok().filter(|i| (1..=rules.len()).contains(i)).ok_or(format!("no rule {n}"))?;
            rules.remove(i - 1);
            organizer::save_rules(root, &rules)?;
        }
        if rules.is_empty() {
            println!("No rules in this folder. Tick \"Remember\" on a group in the app to make one.");
        }
        for (i, r) in rules.iter().enumerate() {
            println!("{}. {} with \"{}\" in the name -> {}/", i + 1, r.family, r.words.join(" "), r.target);
        }
        return Ok(());
    }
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
            "--semantic" => opts.semantic = true,
            "--large" => opts.model = "large".into(),
            "--json" => json = true,
            _ => return Err(format!("unknown option {a}\n\n{USAGE}")),
        }
    }
    opts.model_dir = model_dir();
    if opts.semantic && !opts.model_dir.as_deref().is_some_and(|d| organizer::model_ready(&organizer::model_path(d, &opts.model))) {
        let flag = if opts.model == "large" { " --large" } else { "" };
        return Err(format!("--semantic needs the model: run `flocksort-cli download-model{flag}` first"));
    }
    let quiet = |_: &str, _: usize, _: usize| {};
    // No Ctrl-C handler needed: apply appends to the undo log after every change, so an
    // interrupted run can still be undone.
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
