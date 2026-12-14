//! `dnprof`: reads a `dotnet-profiler` capture (written when `DOTNET_RS_PROFILE` is set on a
//! `profiler` build) and exports it for Firefox Profiler, as a text summary, or as folded stacks.

mod firefox;
mod resolve;
mod summary;
mod symbols;

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use dotnet_profiler::format::{Capture, FORMAT_VERSION};

use crate::resolve::{Kind, ResolveQuality, ResolvedThread};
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
        /// Output path; defaults to the capture path with a `.firefox.json` suffix.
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
    /// Write folded stacks (`frame;frame;… cpu-µs`) for Inferno or flamegraph.pl.
    Folded {
        #[command(flatten)]
        input: Input,
        /// Omit Rust frames, leaving the VM stack.
        #[arg(long)]
        vm_only: bool,
        /// Output path; defaults to standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Input {
    /// The capture file.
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
            output,
        } => {
            let loaded = Loaded::read(&input)?;
            let threads = loaded.resolve();
            let mut writer: Box<dyn Write> = match output {
                Some(path) => Box::new(BufWriter::new(File::create(path)?)),
                None => Box::new(BufWriter::new(std::io::stdout().lock())),
            };
            write_folded(&mut writer, &threads.threads, vm_only)?;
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
        let file = File::open(&input.capture)
            .map_err(|error| format!("{}: {error}", input.capture.display()))?;
        let capture: Capture = serde_json::from_reader(BufReader::new(file))
            .map_err(|error| format!("{}: {error}", input.capture.display()))?;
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

fn write_folded(
    out: &mut dyn Write,
    threads: &[ResolvedThread<'_>],
    vm_only: bool,
) -> std::io::Result<()> {
    for resolved in threads {
        let mut totals = vec![0u64; resolved.stacks.len()];
        for (sample, &stack) in resolved.thread.samples.iter().zip(&resolved.sample_stacks) {
            totals[stack] += sample.1;
        }
        for (stack, ns) in resolved.stacks.iter().zip(totals) {
            if ns == 0 {
                continue;
            }
            write!(out, "{}", resolved.thread.name.replace(';', ":"))?;
            for entry in stack.iter().filter(|e| !vm_only || e.kind != Kind::Rust) {
                write!(out, ";{}", entry.name.replace(';', ":"))?;
            }
            writeln!(out, " {}", ns / 1000)?;
        }
    }
    Ok(())
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or(path.as_os_str());
    let mut name = stem.to_os_string();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}
