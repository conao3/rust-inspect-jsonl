use clap::{Args, CommandFactory, Parser, Subcommand};
use serde::Serialize;
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, IsTerminal, Write};
use std::path::Path;

use rust_inspect_jsonl::error::{Result, other, parameter, target, write_stderr_line};
use rust_inspect_jsonl::output::{self, OutputFormat};
use rust_inspect_jsonl::{grammar, session};

const SESSION_LOG: &str = "session-log";
const STDOUT_BUFFER_CAPACITY: usize = 64 * 1024;

#[derive(Parser)]
#[command(
    name = "rust-inspect-jsonl",
    version,
    about = "Inspect Claude/Codex JSONL session logs"
)]
struct Cli {
    /// Output format, applied to each output line (json writes one JSON object per line)
    #[arg(long, global = true, help_heading = "Global Options", value_enum, default_value_t = OutputFormat::Json)]
    output: OutputFormat,
    /// Report each skipped line on stderr
    #[arg(long, global = true, help_heading = "Global Options")]
    debug: bool,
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
    /// Stream one normalized analysis event per JSON line of a session log (timestamp, type, tool name, usage, payload size), then one summary line
    #[command(name = "inspect-session")]
    Inspect(InspectSessionArgs),
}

#[derive(Args)]
struct InspectSessionArgs {
    /// JSONL input: use file://<path> for a file, - for stdin, or supply the log itself
    #[arg(long)]
    session_log: String,
    /// Omit events and print only the final parse summary
    #[arg(long)]
    summary_only: bool,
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

fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| other(error.to_string()))
}

fn open_session_log(session_log: String) -> Result<Box<dyn BufRead>> {
    if matches!(session_log.as_str(), "-" | "file:///dev/stdin") {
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

fn write_record<W: Write, T: Serialize>(
    out: &mut W,
    title: &str,
    record: &T,
    format: OutputFormat,
    flush_each_record: bool,
    pipe_closed: &mut bool,
) -> Result<()> {
    let mut map_io = |error: io::Error| {
        if error.kind() == io::ErrorKind::BrokenPipe {
            *pipe_closed = true;
        }
        other(format!("failed to write the output: {error}"))
    };
    match format {
        OutputFormat::Json => output::write_json_line(&mut *out, record).map_err(&mut map_io)?,
        OutputFormat::Text | OutputFormat::Table => {
            let line = output::render_line(title, to_value(record)?, format)?;
            out.write_all(line.as_bytes()).map_err(&mut map_io)?;
        }
    }
    if flush_each_record {
        out.flush().map_err(map_io)?;
    }
    Ok(())
}

fn run() -> Result<i32> {
    let mut root = Cli::command();
    root.build();
    let argv = grammar::prepare(&root, std::env::args_os().collect(), &[SESSION_LOG])?;
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 252 } else { 0 };
            let _ = error.print();
            return Ok(code);
        }
    };

    let Command::Session(SessionCommand::Inspect(args)) = cli.command;
    let is_stdin_input = matches!(args.session_log.as_str(), "-" | "file:///dev/stdin");
    let flush_each_record = is_stdin_input || io::stdout().is_terminal();
    let bare_file_hint =
        looks_like_bare_file_path(&args.session_log).then(|| args.session_log.clone());
    let title = grammar::pascal_case("inspect-session");
    let reader = open_session_log(args.session_log)?;
    let mut out = BufWriter::with_capacity(STDOUT_BUFFER_CAPACITY, io::stdout().lock());
    let mut pipe_closed = false;

    let stream_result = (|| -> Result<session::Summary> {
        let summary = {
            let mut emit_event = |event: session::Event<'_>| {
                write_record(
                    &mut out,
                    &title,
                    &event,
                    cli.output,
                    flush_each_record,
                    &mut pipe_closed,
                )
            };
            session::inspect(
                reader,
                (!args.summary_only).then_some(&mut emit_event),
                cli.debug,
            )?
        };
        write_record(
            &mut out,
            &title,
            &summary,
            cli.output,
            false,
            &mut pipe_closed,
        )?;
        out.flush().map_err(|error| {
            if error.kind() == io::ErrorKind::BrokenPipe {
                pipe_closed = true;
            }
            other(format!("failed to write the output: {error}"))
        })?;
        Ok(summary)
    })();

    let summary = match stream_result {
        Ok(summary) => summary,
        Err(_) if pipe_closed => return Ok(0),
        Err(error) => return Err(error),
    };

    if summary.parsed_lines == 0 && !summary.skipped_lines.is_empty() {
        let skipped = summary.skipped_lines.len();
        let hint = match bare_file_hint {
            Some(path) => format!(" (did you mean file://{path}?)"),
            None => String::new(),
        };
        return Err(target(format!(
            "--session-log is not JSONL: none of its {skipped} non-empty lines is JSON{hint}"
        )));
    }
    Ok(0)
}
