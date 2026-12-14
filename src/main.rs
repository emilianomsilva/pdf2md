use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use sysinfo::{Pid, ProcessesToUpdate, System};

use pdf_inspector::{MarkdownOptions, MarkdownProfile, PdfOptions};
mod ui;

const USAGE: &str = "\
usage:
  pdf2md <input.pdf> [<output.md>]
  pdf2md -i <input.pdf> [-o <output.md>]
  pdf2md -r <source-dir> [-o <output-dir>]
  pdf2md -r <source-dir> -o <output.md> --aggregate

flags:
  -i, --input <file.pdf>    Input PDF file
  -o, --output <path>       Output Markdown file, or output directory in recursive mode
  -r, --recursive <dir>     Convert every PDF under <dir>, recursively
  -a, --aggregate           Combine recursive inputs into one Markdown file (requires -o)
      --jobs <n>            Maximum concurrent conversions
                            (default: automatic, limited by available CPU and memory)
      --images              Include image placeholders in the output
      --page-markers        Insert <!-- Page N --> markers between pages
      --password <pwd>      Password for a protected PDF
  -h, --help                Show this help

By default, Markdown files are written beside their PDFs. In recursive mode, -o selects an
output directory and preserves the source folder structure. With --aggregate, -o selects one
output Markdown file.";

struct Config {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    recursive_root: Option<PathBuf>,
    aggregate: bool,
    images: bool,
    page_markers: bool,
    password: Option<String>,
    jobs: Option<usize>,
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    match args.next() {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(format!("{flag} requires a value")),
    }
}

fn next_path(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<PathBuf, String> {
    let value = next_value(args, flag)?;
    if value.starts_with('-') && value.len() > 1 {
        return Err(format!("{flag} requires a value"));
    }
    Ok(PathBuf::from(value))
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut cfg = Config {
        input: None,
        output: None,
        recursive_root: None,
        aggregate: false,
        images: false,
        page_markers: false,
        password: None,
        jobs: None,
    };
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut output_flag: Option<PathBuf> = None;
    let mut input_flag: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-i" | "--input" => {
                if input_flag.is_some() {
                    return Err("input declared more than once".into());
                }
                input_flag = Some(next_path(&mut args, &arg)?);
            }
            "-o" | "--output" => {
                if output_flag.is_some() {
                    return Err("output declared more than once".into());
                }
                output_flag = Some(next_path(&mut args, &arg)?);
            }
            "-r" | "--recursive" => {
                if cfg.recursive_root.is_some() {
                    return Err("recursive root declared more than once".into());
                }
                cfg.recursive_root = Some(next_path(&mut args, &arg)?);
            }
            "-a" | "--aggregate" => cfg.aggregate = true,
            "--images" => cfg.images = true,
            "--page-markers" => cfg.page_markers = true,
            "--password" => cfg.password = Some(next_value(&mut args, &arg)?),
            "--jobs" => {
                let value = next_value(&mut args, &arg)?;
                let jobs = value
                    .parse::<usize>()
                    .map_err(|_| "--jobs requires a positive integer")?;
                if jobs == 0 {
                    return Err("--jobs must be greater than zero".into());
                }
                cfg.jobs = Some(jobs);
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("unknown argument: {other}"));
            }
            other => positional.push(PathBuf::from(other)),
        }
    }

    if cfg.recursive_root.is_some() {
        if input_flag.is_some() || !positional.is_empty() {
            return Err("recursive mode takes no positional or -i arguments".into());
        }
        if cfg.aggregate {
            if output_flag.is_none() {
                return Err("--aggregate requires --output".into());
            }
        }
        cfg.output = output_flag;
        return Ok(cfg);
    }

    if cfg.aggregate {
        return Err("--aggregate requires --recursive".into());
    }
    let (positional_input, positional_output) = if input_flag.is_some() {
        match positional.as_slice() {
            [] => (None, None),
            [only] => (None, Some(only)),
            _ => {
                return Err("expected at most one positional argument when --input is given".into())
            }
        }
    } else {
        match positional.as_slice() {
            [] => return Err("no input file given".into()),
            [only] => (Some(only), None),
            [first, second] => (Some(first), Some(second)),
            _ => {
                return Err(
                    "expected at most two positional arguments: <input.pdf> [output.md]".into(),
                )
            }
        }
    };
    if output_flag.is_some() && positional_output.is_some() {
        return Err("output declared both as positional and via --output".into());
    }
    cfg.input = Some(
        input_flag
            .or_else(|| positional_input.cloned())
            .expect("input presence checked above"),
    );
    cfg.output = output_flag.or_else(|| positional_output.cloned());
    Ok(cfg)
}

fn build_options(cfg: &Config) -> PdfOptions {
    let markdown = MarkdownOptions {
        profile: MarkdownProfile::Fidelity,
        include_images: cfg.images,
        include_page_numbers: cfg.page_markers,
        ..MarkdownOptions::default()
    };
    let mut options = PdfOptions::new().markdown(markdown);
    if let Some(password) = &cfg.password {
        options = options.password(password.clone());
    }
    options
}

fn extract_markdown(input: &Path, cfg: &Config) -> Result<String, String> {
    let result = pdf_inspector::process_pdf_with_options(input, build_options(cfg))
        .map_err(|e| e.to_string())?;
    result.markdown.ok_or_else(|| {
        "no text extracted (image-only or scanned PDF; OCR is not performed)".to_string()
    })
}

fn write_output(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("cannot create parent dir: {e}"))?;
        }
    }
    fs::write(path, contents.as_bytes()).map_err(|e| format!("cannot write output: {e}"))
}

fn convert_and_report(input: &Path, output: &Path, cfg: &Config) -> Result<(), String> {
    let markdown = extract_markdown(input, cfg)?;
    write_output(output, &markdown)?;
    println!(
        "{} -> {} ({} bytes)",
        input.display(),
        output.display(),
        markdown.len()
    );
    Ok(())
}

fn collect_pdfs(root: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(root).map_err(|e| format!("cannot read {}: {e}", root.display()))?;
    let mut entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_pdfs(&path, found)?;
        } else if name.to_lowercase().ends_with(".pdf") {
            found.push(path);
        }
    }
    Ok(())
}

fn recursive_output_path(
    pdf: &Path,
    root: &Path,
    output_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(output_dir) = output_dir {
        let relative = pdf
            .strip_prefix(root)
            .map_err(|_| format!("{} is not under {}", pdf.display(), root.display()))?;
        Ok(output_dir.join(relative).with_extension("md"))
    } else {
        Ok(pdf.with_extension("md"))
    }
}

fn memory_snapshot() -> (u64, u64, u64) {
    let Ok(mut system) = System::new() else {
        return (0, 0, 0);
    };
    system.refresh_memory();
    let cgroup = system.cgroup_limits();
    let total = cgroup
        .as_ref()
        .map(|m| m.total_memory)
        .filter(|m| *m > 0)
        .unwrap_or_else(|| system.total_memory());
    let available = cgroup
        .as_ref()
        .map(|m| m.free_memory)
        .unwrap_or_else(|| system.available_memory());
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let rss = system.process(pid).map(|p| p.memory()).unwrap_or(0);
    (total, available, rss)
}

#[derive(Default)]
struct Scheduler {
    next: usize,
    completed: usize,
    active: usize,
    limit: usize,
    reason: String,
    stopped: bool,
}

// Persistent workers consult a live admission limit. The supervisor updates
// that limit from process RSS, system/cgroup headroom, CPU count, and --jobs.
fn convert_paths_adaptive(
    pdfs: &[PathBuf],
    cfg: &Config,
    ui_state: Option<&Arc<Mutex<ui::UiState>>>,
) -> Vec<Result<String, String>> {
    let (_, _, baseline_rss) = memory_snapshot();
    let cpu_cap = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let job_cap = cfg.jobs.unwrap_or(cpu_cap).min(cpu_cap).max(1);
    let mut estimate = 256 * 1024 * 1024u64;
    let scheduler = Arc::new((
        Mutex::new(Scheduler {
            limit: 1,
            reason: "calibrating memory".into(),
            ..Scheduler::default()
        }),
        Condvar::new(),
    ));
    let results = Arc::new(Mutex::new(
        (0..pdfs.len())
            .map(|_| None)
            .collect::<Vec<Option<Result<String, String>>>>(),
    ));

    std::thread::scope(|scope| {
        for _ in 0..job_cap {
            let scheduler = Arc::clone(&scheduler);
            let results = Arc::clone(&results);
            scope.spawn(move || loop {
                let index = {
                    let (lock, signal) = &*scheduler;
                    let mut state = lock.lock().unwrap();
                    while !state.stopped
                        && (state.next >= pdfs.len() || state.active >= state.limit)
                    {
                        state = signal.wait(state).unwrap();
                    }
                    if state.stopped || state.next >= pdfs.len() {
                        return;
                    }
                    let index = state.next;
                    state.next += 1;
                    state.active += 1;
                    index
                };
                let name = pdfs[index]
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if let Some(ui) = ui_state {
                    if let Ok(mut ui) = ui.lock() {
                        ui.begin(name.clone());
                    }
                }
                let result = extract_markdown(&pdfs[index], cfg);
                if let Some(ui) = ui_state {
                    if let Ok(mut ui) = ui.lock() {
                        ui.finish(&name, result.as_ref().err().map(|e| format!("{name}: {e}")));
                    }
                }
                results.lock().unwrap()[index] = Some(result);
                let (lock, signal) = &*scheduler;
                let mut state = lock.lock().unwrap();
                state.active -= 1;
                state.completed += 1;
                signal.notify_all();
            });
        }

        loop {
            let (total, available, rss) = memory_snapshot();
            let (lock, signal) = &*scheduler;
            let mut state = lock.lock().unwrap();
            if state.completed >= pdfs.len() {
                state.stopped = true;
                signal.notify_all();
                break;
            }
            let active = state.active;
            let used_estimate = rss.saturating_sub(baseline_rss);
            if active > 0 && used_estimate > 0 {
                let observed = used_estimate / active as u64;
                let guarded = observed.saturating_mul(5) / 4;
                estimate = ((estimate.saturating_mul(3) + guarded) / 4)
                    .clamp(64 * 1024 * 1024, total.max(64 * 1024 * 1024));
            }
            let budget = total / 2;
            let app_headroom = budget.saturating_sub(rss);
            let reserve = (total / 10).max(512 * 1024 * 1024);
            let system_headroom = available.saturating_sub(reserve);
            let by_app = (app_headroom / estimate) as usize;
            let by_system = (system_headroom / estimate) as usize;
            let memory_limit = by_app.min(by_system);
            let mut limit = memory_limit.min(cpu_cap).min(job_cap);
            if active == 0 && limit == 0 {
                limit = 1;
            }
            let reason = if memory_limit < job_cap {
                if by_app <= by_system {
                    "App memory (50%)"
                } else {
                    "Available memory"
                }
            } else if cfg.jobs.map(|n| n < cpu_cap).unwrap_or(false) {
                "--jobs"
            } else {
                "CPU"
            }
            .to_string();
            state.limit = limit;
            state.reason = reason.clone();
            signal.notify_all();
            drop(state);
            if let Some(ui) = ui_state {
                if let Ok(mut ui) = ui.lock() {
                    ui.scheduler(limit, reason);
                    ui.memory = format!("{} / {}", bytes(rss), bytes(budget));
                    ui.system_memory =
                        format!("{} free / {} total", bytes(available), bytes(total));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
    Arc::try_unwrap(results)
        .ok()
        .unwrap()
        .into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut number = value as f64;
    let mut unit = 0;
    while number >= 1024.0 && unit < UNITS.len() - 1 {
        number /= 1024.0;
        unit += 1;
    }
    format!("{number:.1} {}", UNITS[unit])
}

fn run_aggregate(
    root: &Path,
    pdfs: &[PathBuf],
    cfg: &Config,
    ui_state: Option<&Arc<std::sync::Mutex<ui::UiState>>>,
) -> Result<(), ()> {
    let output = cfg
        .output
        .as_deref()
        .expect("aggregate output validated at parse time");
    let mut document = String::new();
    let mut converted = 0usize;
    let mut failures = 0usize;
    let mut input_bytes = 0u64;
    for (pdf, result) in pdfs.iter().zip(convert_paths_adaptive(pdfs, cfg, ui_state)) {
        match result {
            Ok(markdown) => {
                if converted > 0 {
                    document.push_str("\n---\n\n");
                }
                let relative = pdf.strip_prefix(root).unwrap_or(pdf.as_path());
                document.push_str("# ");
                document.push_str(&relative.display().to_string());
                document.push_str("\n\n");
                document.push_str(markdown.trim());
                document.push('\n');
                converted += 1;
                input_bytes += fs::metadata(pdf)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
            }
            Err(message) => {
                if ui_state.is_none() {
                    eprintln!("pdf2md: {}: {} (skipped)", pdf.display(), message);
                }
                failures += 1;
            }
        }
    }
    if converted == 0 {
        if ui_state.is_none() {
            eprintln!("pdf2md: every input failed; nothing written");
        }
        return Err(());
    }
    if let Err(message) = write_output(output, &document) {
        if let Some(state) = ui_state {
            if let Ok(mut state) = state.lock() {
                state.output_failure(format!("{}: {message}", output.display()));
            }
        }
        if ui_state.is_none() {
            eprintln!("pdf2md: {message}");
        }
        return Err(());
    }
    if let Some(state) = ui_state {
        if let Ok(mut state) = state.lock() {
            state.record_sizes(input_bytes, document.len() as u64);
        }
    }
    if ui_state.is_none() {
        println!(
            "{converted}/{total} PDFs -> {} ({} bytes)",
            output.display(),
            document.len(),
            total = pdfs.len()
        );
    }
    if failures == 0 {
        Ok(())
    } else {
        Err(())
    }
}

fn run_recursive_inner(
    root: &Path,
    cfg: &Config,
    ui_state: Option<&Arc<std::sync::Mutex<ui::UiState>>>,
) -> Result<(), ()> {
    let mut pdfs = Vec::new();
    if let Err(message) = collect_pdfs(root, &mut pdfs) {
        eprintln!("pdf2md: {message}");
        return Err(());
    }
    if pdfs.is_empty() {
        eprintln!("pdf2md: no PDF files found under {}", root.display());
        return Err(());
    }
    if cfg.aggregate {
        return run_aggregate(root, &pdfs, cfg, ui_state);
    }
    let mut failures = false;
    let results = convert_paths_adaptive(&pdfs, cfg, ui_state);
    for (pdf, result) in pdfs.iter().zip(results) {
        let output = match recursive_output_path(pdf, root, cfg.output.as_deref()) {
            Ok(output) => output,
            Err(message) => {
                if ui_state.is_none() {
                    eprintln!("pdf2md: {}: {}", pdf.display(), message);
                }
                failures = true;
                continue;
            }
        };
        match result.and_then(|markdown| {
            if let Err(message) = write_output(&output, &markdown) {
                if let Some(state) = ui_state {
                    if let Ok(mut state) = state.lock() {
                        state.output_failure(format!("{}: {message}", output.display()));
                    }
                }
                return Err(message);
            }
            if let Some(state) = ui_state {
                let input_bytes = fs::metadata(pdf)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                if let Ok(mut state) = state.lock() {
                    state.record_sizes(input_bytes, markdown.len() as u64);
                }
            }
            if ui_state.is_none() {
                println!(
                    "{} -> {} ({} bytes)",
                    pdf.display(),
                    output.display(),
                    markdown.len()
                );
            }
            Ok(())
        }) {
            Ok(()) => {}
            Err(message) => {
                if ui_state.is_none() {
                    eprintln!("pdf2md: {}: {}", pdf.display(), message);
                }
                failures = true;
            }
        }
    }
    if failures {
        Err(())
    } else {
        Ok(())
    }
}

fn run_recursive(root: &Path, cfg: &Config) -> Result<(), ()> {
    let interactive = ui::terminal_available();
    let pdfs = if interactive {
        let mut paths = Vec::new();
        if collect_pdfs(root, &mut paths).is_ok() && !paths.is_empty() {
            Some(paths)
        } else {
            None
        }
    } else {
        None
    };
    let state = pdfs.map(|paths| Arc::new(std::sync::Mutex::new(ui::UiState::new(paths.len()))));
    let done = Arc::new(AtomicBool::new(false));
    let ui_thread = state.as_ref().map(|state| {
        let state = Arc::clone(state);
        let done = Arc::clone(&done);
        std::thread::spawn(move || ui::run(state, done))
    });
    let result = run_recursive_inner(root, cfg, state.as_ref());
    done.store(true, Ordering::Release);
    if let Some(thread) = ui_thread {
        let _ = thread.join();
    }
    result
}

fn main() -> ExitCode {
    if std::env::args().count() == 1 {
        eprintln!("pdf2md: no arguments given\n\n{USAGE}");
        return ExitCode::from(2);
    }
    let cfg = match parse_args(std::env::args().skip(1)) {
        Ok(cfg) => cfg,
        Err(message) => {
            eprintln!("pdf2md: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match &cfg.recursive_root {
        Some(root) => run_recursive(root, &cfg),
        None => {
            let input = cfg.input.as_deref().expect("input validated at parse time");
            let output = cfg
                .output
                .clone()
                .unwrap_or_else(|| input.with_extension("md"));
            convert_and_report(input, &output, &cfg).map_err(|_| ())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}
