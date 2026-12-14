# pdf2md

![Rust](https://img.shields.io/badge/rust-1.95%2B-dea584?logo=rust&logoColor=black)
![Edition](https://img.shields.io/badge/edition-2021-blue)
![pdf-inspector](https://img.shields.io/badge/pdf--inspector-1.27.2-4a86c8)
![ratatui](https://img.shields.io/badge/ratatui-0.30-8a2be2)
![crossterm](https://img.shields.io/badge/crossterm-0.29-2ea44f)
![sysinfo](https://img.shields.io/badge/sysinfo-0.40-555555)
![License](https://img.shields.io/badge/license-AGPL--3.0--or--later-orange)
![Platform](https://img.shields.io/badge/platform-Linux-lightgrey?logo=linux&logoColor=black)

Standalone, full-fidelity PDF to Markdown extractor, built on top of
[`pdf-inspector`](https://crates.io/crates/pdf-inspector) (Firecrawl).
Converts a single PDF or an entire tree of PDFs to Markdown —
with no OCR: image-only/scanned PDFs are reported as errors.

## Stack

| Component | Version | Role |
|---|---|---|
| Rust | 1.95+ (edition 2021) | Language and toolchain |
| `pdf-inspector` | 1.27.2 | Detection, text/layout extraction, and Markdown generation |
| `ratatui` | 0.30 | Interactive recursive-mode TUI |
| `crossterm` | 0.29 | Terminal: raw mode, keyboard/mouse events, alternate screen |
| `sysinfo` | 0.40 | System/cgroup memory and process RSS for the adaptive scheduler |

## Features

- Convert a single PDF or an entire directory recursively, preserving the folder structure.
- `--aggregate` mode: combine all PDFs into a single Markdown file.
- Adaptive job scheduler: limits concurrency by CPU, `--jobs`, process RSS, and system/cgroup memory headroom.
- Interactive TUI in recursive mode (progress bar, active jobs, memory metrics, navigable failure list).
- Support for password-protected PDFs (`--password`), image placeholders (`--images`), and page markers (`--page-markers`).

## Usage

```text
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
output Markdown file.
```

## Build and installation

Requires Rust 1.95 or later.

```bash
# Release build
cargo build --release

# Install the binary (~/.cargo/bin/pdf2md)
cargo install --path . --force
```

The release profile uses LTO and strip (`[profile.release]` in `Cargo.toml`).

## License

AGPL-3.0-or-later. See the `license` field in `Cargo.toml`.
