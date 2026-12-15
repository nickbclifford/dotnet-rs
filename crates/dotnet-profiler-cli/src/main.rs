//! `dnprof`: reads a `dotnet-profiler` capture (written when `DOTNET_RS_PROFILE` is set on a
//! `profiler` build) and exports it for Firefox Profiler, as a text summary, or as folded stacks.
//! The capture may be plain JSON or compressed with zstd or gzip.

mod compressed;
mod firefox;
mod resolve;
mod summary;
mod symbols;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use dotnet_profiler::EventKind;
use dotnet_profiler::format::{Capture, FORMAT_VERSION};

use crate::resolve::{Kind, Names, ResolveQuality, ResolvedThread, event_leaf};
use crate::symbols::Symbolizer;

#[derive(Parser)]
#[command(name = "dnprof", about = "Export dotnet-rs VM profiler captures")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a Firefox Profiler profile; open it at https://profiler.firefox.com.
    Firefox {
        #[command(flatten)]
        input: Input,
        /// Output path; defaults to the capture path with a `.firefox.json` suffix in place of
        /// `.json`, `.json.zst` or `.json.gz`.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// One counter track per breakdown (each cache, say) instead of one per group.
        #[arg(long)]
        counter_detail: bool,
    },
    /// Print summary tables.
    Summary {
        #[command(flatten)]
        input: Input,
        /// Rows per table.
        #[arg(long, default_value_t = 15)]
        top: usize,
        /// Width of the function-name column.
        #[arg(long, default_value_t = 72)]
        width: usize,
    },
    /// Write folded stacks (`frame;frame;… value`) for Inferno or flamegraph.pl.
    Folded {
        #[command(flatten)]
        input: Input,
        /// Omit Rust frames, leaving the VM stack.
        #[arg(long)]
        vm_only: bool,
        /// What each stack's value counts: `cpu` (microseconds), `alloc` (estimated bytes
        /// allocated, with the type as the leaf frame), or an event kind such as `CacheMiss` or
        /// `TypeLoad` (events, with their detail as the leaf frame).
        #[arg(long, default_value = "cpu")]
        weight: Weight,
        /// Output path; defaults to standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Input {
    /// The capture file: JSON, or JSON compressed with zstd or gzip.
    capture: PathBuf,
    /// Keep every Rust frame instead of collapsing runs outside the workspace.
    #[arg(long)]
    all_rust_frames: bool,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dnprof: {error}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Firefox {
            input,
            output,
            counter_detail,
        } => {
            let loaded = Loaded::read(&input)?;
            let threads = loaded.resolve();
            let profile = firefox::export(&loaded.capture, &threads.threads, counter_detail);
            let output = output.unwrap_or_else(|| suffixed(&input.capture, "firefox.json"));
            let mut writer = BufWriter::new(File::create(&output)?);
            serde_json::to_writer(&mut writer, &profile)?;
            writer.flush()?;
            eprintln!(
                "dnprof: wrote {}; load it at https://profiler.firefox.com (Load a profile from file)",
                output.display()
            );
            threads.warn();
        }
        Command::Summary { input, top, width } => {
            let loaded = Loaded::read(&input)?;
            let threads = loaded.resolve();
            print!(
                "{}",
                summary::render(
                    &loaded.capture,
                    &threads.threads,
                    &threads.quality,
                    &threads.failed_objects,
                    &summary::Options { top, width },
                )
            );
        }
        Command::Folded {
            input,
            vm_only,
            weight,
            output,
        } => {
            let loaded = Loaded::read(&input)?;
            let threads = loaded.resolve();
            let mut writer: Box<dyn Write> = match output {
                Some(path) => Box::new(BufWriter::new(File::create(path)?)),
                None => Box::new(BufWriter::new(std::io::stdout().lock())),
            };
            write_folded(
                &mut writer,
                &loaded.capture,
                &threads.threads,
                vm_only,
                weight,
            )?;
            writer.flush()?;
            threads.warn();
        }
    }
    Ok(())
}

struct Loaded {
    capture: Capture,
    options: resolve::Options,
}

struct Resolved<'a> {
    threads: Vec<ResolvedThread<'a>>,
    quality: ResolveQuality,
    failed_objects: Vec<String>,
}

impl Resolved<'_> {
    fn warn(&self) {
        for failed in &self.failed_objects {
            eprintln!("dnprof: could not read symbols from {failed}");
        }
    }
}

impl Loaded {
    fn read(input: &Input) -> Result<Self> {
        let context =
            |error: &dyn std::fmt::Display| format!("{}: {error}", input.capture.display());
        let file = File::open(&input.capture).map_err(|error| context(&error))?;
        let reader = compressed::decompressing(file).map_err(|error| context(&error))?;
        let capture: Capture = serde_json::from_reader(reader).map_err(|error| context(&error))?;
        if capture.version != FORMAT_VERSION {
            return Err(format!(
                "{} has capture format {}, this dnprof reads {FORMAT_VERSION}",
                input.capture.display(),
                capture.version
            )
            .into());
        }
        Ok(Self {
            capture,
            options: resolve::Options {
                all_rust_frames: input.all_rust_frames,
            },
        })
    }

    fn resolve(&self) -> Resolved<'_> {
        let mut symbols = Symbolizer::new(&self.capture.objects);
        let mut quality = ResolveQuality::default();
        let threads = resolve::resolve(&self.capture, &mut symbols, &self.options, &mut quality);
        Resolved {
            threads,
            quality,
            failed_objects: symbols.failed_objects,
        }
    }
}

/// What `dnprof folded` weighs stacks by.
#[derive(Clone, Copy, Debug)]
enum Weight {
    Cpu,
    Allocation,
    Event(EventKind),
}

impl std::str::FromStr for Weight {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        match text {
            "cpu" => Ok(Self::Cpu),
            "alloc" => Ok(Self::Allocation),
            _ => EventKind::ALL
                .into_iter()
                .find(|kind| kind.name().eq_ignore_ascii_case(text))
                .map(Self::Event)
                .ok_or_else(|| {
                    let kinds: Vec<_> = EventKind::ALL.iter().map(|kind| kind.name()).collect();
                    format!(
                        "expected cpu, alloc or an event kind ({})",
                        kinds.join(", ")
                    )
                }),
        }
    }
}

fn write_folded(
    out: &mut dyn Write,
    capture: &Capture,
    threads: &[ResolvedThread<'_>],
    vm_only: bool,
    weight: Weight,
) -> std::io::Result<()> {
    let names = Names::new(capture);
    for resolved in threads {
        let thread = resolved.thread;
        // `(stack, leaf frame naming the record's detail)` → total.
        let mut totals: HashMap<(usize, Option<String>), u64> = HashMap::new();
        match weight {
            Weight::Cpu => {
                for (sample, &stack) in thread.samples.iter().zip(&resolved.sample_stacks) {
                    *totals.entry((stack, None)).or_default() += sample.1 / 1000;
                }
            }
            Weight::Allocation => {
                for (sample, &stack) in thread.allocations.iter().zip(&resolved.allocation_stacks) {
                    let leaf =
                        format!("new {}", names.detail(sample.3).unwrap_or("(unknown type)"));
                    *totals.entry((stack, Some(leaf))).or_default() += sample.1;
                }
            }
            Weight::Event(kind) => {
                let Some(index) = capture.event_kinds.iter().position(|k| k == kind.name()) else {
                    continue;
                };
                for (event, &stack) in thread.events.iter().zip(&resolved.event_stacks) {
                    if usize::from(event.1) == index {
                        let leaf = event_leaf(kind.name(), names.detail(event.2));
                        *totals.entry((stack, Some(leaf))).or_default() += 1;
                    }
                }
            }
        }
        let mut rows: Vec<_> = totals.into_iter().filter(|(_, total)| *total > 0).collect();
        rows.sort_unstable();
        for ((stack, leaf), total) in rows {
            write!(out, "{}", thread.name.replace(';', ":"))?;
            for entry in resolved.stacks[stack]
                .iter()
                .filter(|e| !vm_only || e.kind != Kind::Rust)
            {
                write!(out, ";{}", entry.name.replace(';', ":"))?;
            }
            if let Some(leaf) = leaf {
                write!(out, ";{}", leaf.replace(';', ":"))?;
            }
            writeln!(out, " {total}")?;
        }
    }
    Ok(())
}

/// `path` with its last extension replaced by `suffix`, looking past a `.zst` or `.gz`:
/// `capture.json`, `capture.json.zst` and `capture.json.gz` all become `capture.<suffix>`.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut base = path.to_path_buf();
    if matches!(
        base.extension().and_then(|e| e.to_str()),
        Some("zst" | "gz")
    ) {
        base.set_extension("");
    }
    let mut name = base.file_stem().unwrap_or(base.as_os_str()).to_os_string();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_outputs_replace_the_capture_extension() {
        for capture in [
            "run/capture.json",
            "run/capture.json.zst",
            "run/capture.json.gz",
            "run/capture",
        ] {
            assert_eq!(
                suffixed(Path::new(capture), "firefox.json"),
                Path::new("run/capture.firefox.json"),
                "{capture}"
            );
        }
        assert_eq!(
            suffixed(Path::new("capture-1.2.json.zst"), "firefox.json"),
            Path::new("capture-1.2.firefox.json")
        );
    }
}
