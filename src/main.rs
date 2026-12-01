use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use sysinfo::{Pid, ProcessesToUpdate, System};

use pdf_inspector::{MarkdownOptions, MarkdownProfile, PdfOptions};

const USAGE: &str = "\
usage:
  pdf2md <input.pdf> [<output.md>]
  pdf2md -i <input.pdf> [-o <output.md>]
  pdf2md -r <dir>                          one .md per PDF, mirroring the tree
  pdf2md -r <dir> -o <out.md> --aggregate  every PDF under <dir> into ONE markdown
  pdf2md -r <dir> --jobs <n>               cap concurrent conversions (default: automatic)

flags:
  -i, --input <file.pdf>    input PDF
  -o, --output <file.md>    output markdown path
  -r, --recursive <dir>     process every *.pdf under <dir>, recursively
  -a, --aggregate           merge all recursive inputs into a single output (-o required)
      --jobs <n>             maximum concurrent files; 1 disables parallelism
      --images              include image placeholders in the output
      --page-markers        insert <!-- Page N --> markers between pages
      --password <pwd>      password for protected PDFs
  -h, --help                show this help

without an explicit output, each input.pdf produces an input.md beside it";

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
        } else if output_flag.is_some() {
            return Err("--output with --recursive also requires --aggregate".into());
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

fn memory_snapshot() -> (u64, u64, u64) {
    let mut system = System::new();
    system.refresh_memory();
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let rss = system.process(pid).map(|p| p.memory()).unwrap_or(0);
    (system.total_memory(), system.available_memory(), rss)
}

// Processes files in bounded waves. The observed RSS increase per completed
// conversion is used to size subsequent waves against a 50% total-RAM budget.
fn convert_paths_adaptive(pdfs: &[PathBuf], cfg: &Config) -> Vec<Result<String, String>> {
    let (total_mem, _, baseline_rss) = memory_snapshot();
    let cpu_cap = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let job_cap = cfg.jobs.unwrap_or(cpu_cap).min(cpu_cap).max(1);
    let budget = total_mem / 2;
    let mut per_job_estimate = 512 * 1024 * 1024u64;
    let mut results: Vec<Option<Result<String, String>>> = (0..pdfs.len()).map(|_| None).collect();
    let mut next = 0;

    while next < pdfs.len() {
        let (_, available, rss) = memory_snapshot();
        let app_used = rss.saturating_sub(baseline_rss);
        let budget_left = budget.saturating_sub(baseline_rss.saturating_add(app_used));
        let memory_jobs = ((budget_left.min(available)) / per_job_estimate).max(1) as usize;
        let wave = (pdfs.len() - next).min(job_cap).min(memory_jobs).max(1);
        let indices: Vec<usize> = (next..next + wave).collect();
        let before = rss;
        let peak = Arc::new(AtomicU64::new(rss));
        let running = Arc::new(AtomicBool::new(true));
        let (batch, peak_rss) = std::thread::scope(|scope| {
            let peak_sampler = Arc::clone(&peak);
            let running_sampler = Arc::clone(&running);
            let sampler = scope.spawn(move || {
                while running_sampler.load(Ordering::Relaxed) {
                    let sample = memory_snapshot().2;
                    peak_sampler.fetch_max(sample, Ordering::Relaxed);
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                peak_sampler.load(Ordering::Relaxed)
            });
            let results: Vec<(usize, Result<String, String>)> = indices
                .par_iter()
                .map(|&i| (i, extract_markdown(&pdfs[i], cfg)))
                .collect();
            running.store(false, Ordering::Relaxed);
            let peak = sampler.join().unwrap_or(rss);
            (results, peak)
        });
        for (index, result) in batch {
            results[index] = Some(result);
        }
        let increase = peak_rss.saturating_sub(before);
        if wave > 0 && increase > 0 {
            per_job_estimate = per_job_estimate
                .max(increase / wave as u64)
                .max(64 * 1024 * 1024);
        }
        next += wave;
    }
    results.into_iter().map(Option::unwrap).collect()
}

fn run_aggregate(root: &Path, pdfs: &[PathBuf], cfg: &Config) -> Result<(), ()> {
    let output = cfg
        .output
        .as_deref()
        .expect("aggregate output validated at parse time");
    let mut document = String::new();
    let mut converted = 0usize;
    let mut failures = 0usize;
    for (pdf, result) in pdfs.iter().zip(convert_paths_adaptive(pdfs, cfg)) {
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
            }
            Err(message) => {
                eprintln!("pdf2md: {}: {} (skipped)", pdf.display(), message);
                failures += 1;
            }
        }
    }
    if converted == 0 {
        eprintln!("pdf2md: every input failed; nothing written");
        return Err(());
    }
    if let Err(message) = write_output(output, &document) {
        eprintln!("pdf2md: {message}");
        return Err(());
    }
    println!(
        "{converted}/{total} PDFs -> {} ({} bytes)",
        output.display(),
        document.len(),
        total = pdfs.len()
    );
    if failures == 0 {
        Ok(())
    } else {
        Err(())
    }
}

fn run_recursive(root: &Path, cfg: &Config) -> Result<(), ()> {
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
        return run_aggregate(root, &pdfs, cfg);
    }
    let mut failures = false;
    let results = convert_paths_adaptive(&pdfs, cfg);
    for (pdf, result) in pdfs.iter().zip(results) {
        let output = pdf.with_extension("md");
        match result.and_then(|markdown| {
            write_output(&output, &markdown)?;
            println!(
                "{} -> {} ({} bytes)",
                pdf.display(),
                output.display(),
                markdown.len()
            );
            Ok(())
        }) {
            Ok(()) => {}
            Err(message) => {
                eprintln!("pdf2md: {}: {}", pdf.display(), message);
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
