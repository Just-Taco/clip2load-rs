// Release builds are GUI-subsystem apps (no console window); CLI mode re-attaches
// to the parent console.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod gui;
mod engine;
mod storage;

use std::path::PathBuf;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = args.first().map(String::as_str) {
        if matches!(cmd, "scan" | "patch" | "help" | "--help" | "-h" | "--version" | "-V") {
            attach_console();
            std::process::exit(cli(&args));
        }
    }
    if let Err(e) = gui::run() {
        eprintln!("clip2load: {e}");
    }
}

#[cfg(windows)]
fn attach_console() {
    // SAFETY: plain Win32 call without pointers.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
}
#[cfg(not(windows))]
fn attach_console() {}

const HELP: &str = "clip2load – make FiveM Rockstar Editor clips load in GTA V single player

USAGE:
  clip2load                      start the GUI
  clip2load scan [-a] <clip>...  list FiveM map/asset resources referenced by clips
                                 (-a also lists script-only resources)
  clip2load patch [options] <clip>...
        -r, --resource <name>    block a resource (repeatable, * and ? allowed);
                                 default: the GUI's saved block list
        -i, --ignore-case        ASCII case-insensitive matching
        --replace <text>         overwrite with repeating text instead of zeros
        -n, --dry-run            only report what would be patched
  Clip arguments may also be folders (all *.clip inside are used).
";

fn expand_clips(items: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for it in items {
        let p = PathBuf::from(it);
        if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut v: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("clip")))
                    .collect();
                v.sort();
                out.extend(v);
            }
        } else {
            out.push(p);
        }
    }
    out
}

fn cli(args: &[String]) -> i32 {
    match args[0].as_str() {
        "--version" | "-V" => {
            println!("clip2load {VERSION}");
            0
        }
        "scan" => {
            let verbose = args[1..].iter().any(|a| a == "-a" || a == "--all");
            let rest: Vec<String> = args[1..].iter().filter(|a| *a != "-a" && *a != "--all").cloned().collect();
            let files = expand_clips(&rest);
            if files.is_empty() {
                eprintln!("scan: no clips given");
                return 2;
            }
            let mut code = 0;
            for f in files {
                let t = std::time::Instant::now();
                match engine::scan_file(&f) {
                    Ok(found) => {
                        let mut rows: Vec<_> = found.into_iter().collect();
                        rows.sort_by(|a, b| a.1.kind().cmp(&b.1.kind()).then_with(|| a.0.cmp(&b.0)));
                        let maps = rows.iter().filter(|r| r.1.kind() == engine::ResourceKind::Map).count();
                        println!(
                            "{} ({} resources, {maps} with map data, {} ms)",
                            f.display(),
                            rows.len(),
                            t.elapsed().as_millis()
                        );
                        for (name, i) in rows {
                            if i.kind() == engine::ResourceKind::Script && !verbose {
                                continue;
                            }
                            println!(
                                "  {:<7} {name:<40} {:>5} files ({} map)",
                                i.kind().label(),
                                i.files,
                                i.map_files
                            );
                        }
                    }
                    Err(e) => {
                        eprintln!("{}: {e}", f.display());
                        code = 1;
                    }
                }
            }
            code
        }
        "patch" => {
            let paths = storage::AppPaths::detect();
            let mut opts = engine::PatchOptions::default();
            let mut resources = Vec::new();
            let mut clips = Vec::new();
            let mut it = args[1..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "-r" | "--resource" => match it.next() {
                        Some(r) => resources.push(r.clone()),
                        None => {
                            eprintln!("{a} needs a value");
                            return 2;
                        }
                    },
                    "-i" | "--ignore-case" => opts.case_insensitive = true,
                    "-n" | "--dry-run" => opts.dry_run = true,
                    "--replace" => match it.next() {
                        Some(t) => {
                            opts.mode = engine::PatchMode::Replace;
                            opts.replacement = t.clone();
                        }
                        None => {
                            eprintln!("--replace needs a value");
                            return 2;
                        }
                    },
                    other => clips.push(other.to_string()),
                }
            }
            if resources.is_empty() {
                resources = storage::load_blocked(&paths.resources_file()).ok().flatten().unwrap_or_default();
            }
            for r in &resources {
                if let Err(e) = engine::validate_pattern(r) {
                    eprintln!("'{r}': {e}");
                    return 2;
                }
            }
            let files = expand_clips(&clips);
            let on_event = |ev: engine::BatchEvent| {
                if let engine::BatchEvent::FileDone { done, total, result } = ev {
                    let status = match &result.error {
                        Some(e) => format!("ERROR {e}"),
                        None if result.patch_count() == 0 => "no matches".into(),
                        None => format!(
                            "{} {} patch(es) [{}]",
                            if result.dry_run { "would apply" } else { "applied" },
                            result.patch_count(),
                            result.per_pattern.iter().map(|(k, v)| format!("{k} x{v}")).collect::<Vec<_>>().join(", ")
                        ),
                    };
                    println!("[{done}/{total}] {} - {status} ({} ms)", result.name, result.millis);
                }
            };
            match engine::run_batch(&files, &resources, &opts, &paths.backups, &on_event) {
                Ok((s, _)) => {
                    println!(
                        "\n{} processed, {} {}, {} total patches, {} errors in {} ms",
                        s.processed,
                        s.patched,
                        if s.dry_run { "would be patched" } else { "patched" },
                        s.total_patches,
                        s.errors,
                        s.millis
                    );
                    if let Some(b) = s.backup_dir {
                        println!("Backups: {}", b.display());
                    }
                    if s.errors > 0 { 1 } else { 0 }
                }
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            }
        }
        _ => {
            print!("{HELP}");
            0
        }
    }
}
