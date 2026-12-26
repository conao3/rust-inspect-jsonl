use clap::builder::RangedU64ValueParser;
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde::Serialize;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, IsTerminal, StdoutLock, Write};
use std::path::Path;

use rust_inspect_jsonl::error::{Result, other, parameter, target, write_stderr_line};
use rust_inspect_jsonl::output::{self, OutputFormat};
use rust_inspect_jsonl::redact::Redactor;
use rust_inspect_jsonl::report::{PayloadEntry, SessionTotals, Timeline, TopList};
use rust_inspect_jsonl::session::{DEFAULT_MAX_LINE_BYTES, Event, Options, Summary};
use rust_inspect_jsonl::{grammar, merge, profile, session};

const STREAMED: [&str; 2] = ["session-log", "session-logs"];
const STDOUT_BUFFER_CAPACITY: usize = 64 * 1024;
const MAX_ITEMS_LIMIT: u64 = 10_000;

#[derive(Parser)]
#[command(
    name = "rust-inspect-jsonl",
    version,
    about = "Inspect Claude/Codex JSONL session logs"
)]
struct Cli {
    /// Output format, applied to each output record (json and text write one line per record)
    #[arg(long, global = true, help_heading = "Global Options", value_enum, default_value_t = OutputFormat::Json)]
    output: OutputFormat,
    /// Report each skipped line on stderr
    #[arg(long, global = true, help_heading = "Global Options")]
    debug: bool,
    /// Turn off --debug; the last of the two wins
    #[arg(long, global = true, help_heading = "Global Options")]
    no_debug: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect JSONL session logs
    #[command(subcommand)]
    Session(SessionCommand),
}

#[derive(Subcommand)]
enum SessionCommand {
    /// Stream one normalized analysis event per JSON line of a session log (timestamp, type, tool names, usage, payload size), then one summary record
    #[command(name = "inspect-session")]
    Inspect(InspectSessionArgs),
    /// Aggregate a session log into one record (time range, event types, tool calls, usage totals), then one summary record
    #[command(name = "summarize-session")]
    Summarize(SingleLogArgs),
    /// Measure tool concurrency, idle gaps and turn latency
    Profile(SingleLogArgs),
    /// Export a versioned session with turns, tool calls and token counts
    Normalize(SingleLogArgs),
    /// List the events with the highest value of one usage counter, then one summary record
    ListTopEvents(ListTopEventsArgs),
    /// Stream the elapsed time of each event in log order, then one summary record
    GetTimeline(SingleLogArgs),
    /// List the events with the largest payloads, then one summary record
    ListTopPayloads(ListTopPayloadsArgs),
    /// Stream the events of several session logs in time order, then one summary record per log
    MergeSessions(MergeSessionsArgs),
}

impl SessionCommand {
    /// Returns the table title, the input option, its logs, and the shared options.
    fn inputs(&self) -> (&'static str, &'static str, &[String], &ProcessingArgs) {
        let (title, input) = match self {
            Self::Inspect(args) => ("InspectSession", &args.input),
            Self::Profile(args) => ("Profile", args),
            Self::Normalize(args) => ("Normalize", args),
            Self::Summarize(args) => ("SummarizeSession", args),
            Self::ListTopEvents(args) => ("ListTopEvents", &args.input),
            Self::GetTimeline(args) => ("GetTimeline", args),
            Self::ListTopPayloads(args) => ("ListTopPayloads", &args.input),
            Self::MergeSessions(args) => {
                return (
                    "MergeSessions",
                    "--session-logs",
                    &args.session_logs,
                    &args.processing,
                );
            }
        };
        (
            title,
            "--session-log",
            std::slice::from_ref(&input.session_log),
            &input.processing,
        )
    }
}

#[derive(Args)]
struct ProcessingArgs {
    /// Skip lines longer than this many bytes
    #[arg(long, default_value_t = DEFAULT_MAX_LINE_BYTES, value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    max_line_bytes: u64,
    /// Exit with 254 after the normal output when any line was skipped
    #[arg(long)]
    strict: bool,
    /// Turn off --strict; the last of the two wins
    #[arg(long)]
    no_strict: bool,
    /// Replace tool names, string usage values, and log sources in the output
    #[arg(long)]
    redact: bool,
    /// Turn off --redact; the last of the two wins
    #[arg(long)]
    no_redact: bool,
}

#[derive(Args)]
struct SingleLogArgs {
    /// JSONL input: use file://<path> for a file, - for stdin, or supply the log itself
    #[arg(long)]
    session_log: String,
    #[command(flatten)]
    processing: ProcessingArgs,
}

#[derive(Args)]
struct InspectSessionArgs {
    #[command(flatten)]
    input: SingleLogArgs,
    /// Omit events and print only the final parse summary
    #[arg(long)]
    summary_only: bool,
    /// Turn off --summary-only; the last of the two wins
    #[arg(long)]
    no_summary_only: bool,
}

#[derive(Args)]
struct ListTopEventsArgs {
    #[command(flatten)]
    input: SingleLogArgs,
    /// Top-level Usage counter to rank by; events without it are left out
    #[arg(long, default_value = "output_tokens")]
    usage_key: String,
    #[command(flatten)]
    top: TopArgs,
}

#[derive(Args)]
struct ListTopPayloadsArgs {
    #[command(flatten)]
    input: SingleLogArgs,
    #[command(flatten)]
    top: TopArgs,
}

#[derive(Args)]
struct TopArgs {
    /// Number of records to list
    #[arg(long, default_value_t = 10, value_parser = RangedU64ValueParser::<usize>::new().range(1..=MAX_ITEMS_LIMIT))]
    max_items: usize,
}

#[derive(Args)]
struct MergeSessionsArgs {
    /// JSONL inputs, each in the form --session-log takes; stdin at most once
    #[arg(long, required = true, num_args = 1..)]
    session_logs: Vec<String>,
    #[command(flatten)]
    processing: ProcessingArgs,
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(error) => {
            write_stderr_line(format_args!("error: {error}"));
            error.exit_code()
        }
    };
    std::process::exit(code);
}

fn is_stdin(session_log: &str) -> bool {
    matches!(session_log, "-" | "file:///dev/stdin")
}

fn open_session_log(session_log: String) -> Result<Box<dyn BufRead>> {
    if is_stdin(&session_log) {
        return Ok(Box::new(io::stdin().lock()));
    }

    match session_log.strip_prefix("file://") {
        Some(path) => {
            let file = File::open(path).map_err(|error| {
                parameter(format!(
                    "Error parsing parameter: Unable to load paramfile {session_log}: {error}"
                ))
            })?;
            let metadata = file.metadata().map_err(|error| {
                parameter(format!(
                    "Error parsing parameter: Unable to load paramfile {session_log}: {error}"
                ))
            })?;
            if metadata.is_dir() {
                return Err(parameter(format!(
                    "Error parsing parameter: Unable to load paramfile {session_log}: path is a directory"
                )));
            }
            Ok(Box::new(BufReader::new(file)))
        }
        None => Ok(Box::new(Cursor::new(session_log.into_bytes()))),
    }
}

fn looks_like_bare_file_path(raw: &str) -> bool {
    !raw.is_empty()
        && raw != "-"
        && !raw.starts_with("file://")
        && !raw.contains(['\n', '\r'])
        && Path::new(raw).exists()
}

fn bare_file_hint(raw: &str) -> String {
    if looks_like_bare_file_path(raw) {
        format!(" (did you mean file://{raw}?)")
    } else {
        String::new()
    }
}

struct RecordWriter {
    out: BufWriter<StdoutLock<'static>>,
    title: &'static str,
    format: OutputFormat,
    flush_each_record: bool,
    pipe_closed: bool,
}

impl RecordWriter {
    fn new(title: &'static str, format: OutputFormat, reads_stdin: bool) -> Self {
        Self {
            out: BufWriter::with_capacity(STDOUT_BUFFER_CAPACITY, io::stdout().lock()),
            title,
            format,
            flush_each_record: reads_stdin || io::stdout().is_terminal(),
            pipe_closed: false,
        }
    }

    fn check(&mut self, result: io::Result<()>) -> Result<()> {
        result.map_err(|error| {
            self.pipe_closed |= error.kind() == io::ErrorKind::BrokenPipe;
            other(format!("failed to write the output: {error}"))
        })
    }

    fn write_titled<T: Serialize>(&mut self, title: &str, record: &T) -> Result<()> {
        let result = match self.format {
            OutputFormat::Json => output::write_json_line(&mut self.out, record),
            OutputFormat::Text | OutputFormat::Table => {
                let value =
                    serde_json::to_value(record).map_err(|error| other(error.to_string()))?;
                let rendered = output::render_line(title, value, self.format)?;
                self.out.write_all(rendered.as_bytes())
            }
        };
        self.check(result)?;
        if self.flush_each_record {
            let result = self.out.flush();
            self.check(result)?;
        }
        Ok(())
    }

    fn record<T: Serialize>(&mut self, record: &T) -> Result<()> {
        self.write_titled(self.title, record)
    }

    fn summary(&mut self, summary: &Summary) -> Result<()> {
        self.write_titled("Summary", summary)
    }

    fn finish(&mut self) -> Result<()> {
        let result = self.out.flush();
        self.check(result)
    }
}

/// Passes each event of one log to `emit` after redaction.
fn inspect_events(
    reader: Box<dyn BufRead>,
    options: &Options,
    mut redactor: Option<Redactor>,
    mut emit: impl FnMut(&Event<'_>) -> Result<()>,
) -> Result<Summary> {
    session::inspect(
        reader,
        Some(|mut event: Event<'_>| {
            if let Some(redactor) = &mut redactor {
                redactor.apply(&mut event);
            }
            emit(&event)
        }),
        options,
    )
}

fn run_command(
    command: SessionCommand,
    mut sources: Vec<(String, Box<dyn BufRead>)>,
    options: &Options,
    redactor: Option<Redactor>,
    out: &mut RecordWriter,
) -> Result<Vec<Summary>> {
    if matches!(command, SessionCommand::MergeSessions(_)) {
        return merge::merge(sources, options, redactor, |event| out.record(&event));
    }
    let Some((_, reader)) = sources.pop() else {
        return Err(other("no session log to read"));
    };
    let summary = match command {
        SessionCommand::MergeSessions(_) => Err(other("merge-sessions takes several logs")),
        SessionCommand::Inspect(args) if args.summary_only && !args.no_summary_only => {
            session::inspect(reader, None::<fn(Event<'_>) -> Result<()>>, options)
        }
        SessionCommand::Inspect(_) => {
            inspect_events(reader, options, redactor, |event| out.record(event))
        }
        SessionCommand::Profile(_) | SessionCommand::Normalize(_) => {
            let (report, summary) = profile::analyze(reader, options, redactor)?;
            if matches!(command, SessionCommand::Profile(_)) {
                out.record(&report.profile())?;
            } else {
                out.record(&report)?;
            }
            Ok(summary)
        }
        SessionCommand::Summarize(_) => {
            let mut totals = SessionTotals::default();
            let summary = inspect_events(reader, options, redactor, |event| {
                totals.add(event);
                Ok(())
            })?;
            out.record(&totals.finish())?;
            Ok(summary)
        }
        SessionCommand::GetTimeline(_) => {
            let mut timeline = Timeline::default();
            inspect_events(reader, options, redactor, |event| {
                out.record(&timeline.entry(event))
            })
        }
        SessionCommand::ListTopEvents(args) => {
            let mut top = TopList::new(args.top.max_items);
            let summary = inspect_events(reader, options, redactor, |event| {
                match event.usage.get(&args.usage_key).and_then(|v| v.as_u64()) {
                    Some(score) => top.offer(score, event.usage_id.as_deref(), event),
                    None => Ok(()),
                }
            })?;
            top.finish().try_for_each(|record| out.record(&record))?;
            Ok(summary)
        }
        SessionCommand::ListTopPayloads(args) => {
            let mut top = TopList::new(args.top.max_items);
            let summary = inspect_events(reader, options, redactor, |event| {
                top.offer(event.payload.chars as u64, None, &PayloadEntry::new(event))
            })?;
            top.finish().try_for_each(|record| out.record(&record))?;
            Ok(summary)
        }
    }?;
    Ok(vec![summary])
}

/// Names a log in merged output without echoing inline log text.
fn source_label(session_log: &str, number: usize, redact: bool) -> String {
    if redact {
        format!("source-{number}")
    } else if is_stdin(session_log) || session_log.starts_with("file://") {
        session_log.to_owned()
    } else {
        format!("inline-{number}")
    }
}

fn run() -> Result<i32> {
    let mut root = Cli::command();
    root.build();
    let argv = grammar::prepare(&root, std::env::args_os().collect(), &STREAMED)?;
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 252 } else { 0 };
            let _ = error.print();
            return Ok(code);
        }
    };

    let Command::Session(command) = cli.command;
    let (title, option, logs, processing) = command.inputs();
    let logs = logs.to_vec();
    let reads_stdin = match logs.iter().filter(|log| is_stdin(log)).count() {
        0 => false,
        1 => true,
        _ => return Err(parameter(format!("{option} can read stdin only once"))),
    };
    let options = Options {
        max_line_bytes: processing.max_line_bytes,
        debug: cli.debug && !cli.no_debug,
    };
    let strict = processing.strict && !processing.no_strict;
    let redact = processing.redact && !processing.no_redact;
    let redactor = redact.then(Redactor::default);
    let hints: Vec<String> = logs.iter().map(|log| bare_file_hint(log)).collect();
    let mut sources = Vec::with_capacity(logs.len());
    for (index, log) in logs.into_iter().enumerate() {
        let label = source_label(&log, index + 1, redact);
        sources.push((label, open_session_log(log)?));
    }

    let mut out = RecordWriter::new(title, cli.output, reads_stdin);
    let result =
        run_command(command, sources, &options, redactor, &mut out).and_then(|summaries| {
            for summary in &summaries {
                out.summary(summary)?;
            }
            out.finish()?;
            Ok(summaries)
        });
    let summaries = match result {
        Ok(summaries) => summaries,
        Err(_) if out.pipe_closed => return Ok(0),
        Err(error) => return Err(error),
    };

    for (summary, hint) in summaries.iter().zip(&hints) {
        if summary.parsed_lines == 0 && summary.skipped_count > 0 {
            let input = match &summary.source {
                Some(source) => format!("{option} {source}"),
                None => option.to_owned(),
            };
            return Err(target(format!(
                "{input} is not JSONL: none of its {} non-empty lines is a JSON object{hint}",
                summary.skipped_count
            )));
        }
    }
    let skipped: u64 = summaries.iter().map(|summary| summary.skipped_count).sum();
    if strict && skipped > 0 {
        return Err(target(format!("{option} has {skipped} skipped lines")));
    }
    Ok(0)
}
