use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};

use clap::{Arg, ArgAction, Command, builder::ValueRange};

use crate::error::{Result, parameter};

const MAX_PARAMFILE_BYTES: u64 = 16 * 1024 * 1024;

pub fn pascal_case(kebab: &str) -> String {
    kebab
        .split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect()
}

fn read_paramfile_reader(mut reader: impl Read, raw_value: &str, max_bytes: u64) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            parameter(format!(
                "Error parsing parameter: Unable to load paramfile {raw_value}: {error}"
            ))
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(parameter(format!(
            "Error parsing parameter: Unable to load paramfile {raw_value}: file exceeds {max_bytes} bytes"
        )));
    }
    String::from_utf8(bytes).map_err(|error| {
        parameter(format!(
            "Error parsing parameter: Unable to load paramfile {raw_value}: {error}"
        ))
    })
}

fn expand_value_with<R: Read>(
    value: &str,
    open_stdin: &mut impl FnMut() -> R,
    max_bytes: u64,
) -> Result<String> {
    let Some(path) = value.strip_prefix("file://") else {
        return Ok(value.to_string());
    };
    if path == "/dev/stdin" {
        return read_paramfile_reader(open_stdin(), value, max_bytes);
    }
    let file = File::open(path).map_err(|error| {
        parameter(format!(
            "Error parsing parameter: Unable to load paramfile {value}: {error}"
        ))
    })?;
    let metadata = file.metadata().map_err(|error| {
        parameter(format!(
            "Error parsing parameter: Unable to load paramfile {value}: {error}"
        ))
    })?;
    if metadata.is_dir() {
        return Err(parameter(format!(
            "Error parsing parameter: Unable to load paramfile {value}: path is a directory"
        )));
    }
    read_paramfile_reader(file, value, max_bytes)
}

fn find_long<'a>(root: &'a Command, command: &'a Command, name: &str) -> Option<&'a Arg> {
    command
        .get_arguments()
        .find(|arg| arg.get_long() == Some(name))
        .or_else(|| {
            root.get_arguments()
                .find(|arg| arg.is_global_set() && arg.get_long() == Some(name))
        })
}

fn value_range(arg: &Arg) -> ValueRange {
    arg.get_num_args().unwrap_or_else(|| {
        if arg.get_action().takes_values() {
            ValueRange::SINGLE
        } else {
            ValueRange::EMPTY
        }
    })
}

fn should_expand(arg: &Arg, name: &str, streamed: &[&str]) -> bool {
    !streamed.contains(&name)
        && value_range(arg).takes_values()
        && !matches!(
            arg.get_action(),
            ArgAction::SetTrue
                | ArgAction::SetFalse
                | ArgAction::Count
                | ArgAction::Help
                | ArgAction::HelpShort
                | ArgAction::HelpLong
                | ArgAction::Version
        )
        && arg.get_possible_values().is_empty()
}

/// Returns the flag that a boolean flag negates or is negated by.
fn opposite_flag(root: &Command, command: &Command, arg: &Arg) -> Option<String> {
    let name = arg.get_long()?;
    let opposite = match name.strip_prefix("no-") {
        Some(positive) => positive.to_owned(),
        None => format!("no-{name}"),
    };
    let is_flag = |arg: &Arg| matches!(arg.get_action(), ArgAction::SetTrue);
    (is_flag(arg) && find_long(root, command, &opposite).is_some_and(is_flag)).then_some(opposite)
}

/// Expands `file://` values on known non-enum, non-streamed option parameters
/// rewrites a trailing `help` on a leaf operation into `--help`, and keeps only the
/// last of repeated or opposing `--flag` / `--no-flag` tokens.
pub fn prepare(root: &Command, raw: Vec<OsString>, streamed: &[&str]) -> Result<Vec<String>> {
    prepare_with(
        root,
        raw,
        streamed,
        &mut || io::stdin().lock(),
        MAX_PARAMFILE_BYTES,
    )
}

fn prepare_with<R: Read>(
    root: &Command,
    raw: Vec<OsString>,
    streamed: &[&str],
    open_stdin: &mut impl FnMut() -> R,
    max_bytes: u64,
) -> Result<Vec<String>> {
    let mut argv = Vec::with_capacity(raw.len());
    for token in raw {
        let token = token
            .into_string()
            .map_err(|token| parameter(format!("argument is not UTF-8: {token:?}")))?;
        argv.push(token);
    }

    let mut command = root;
    let mut path = Vec::new();
    let mut saw_leaf_positional = false;
    let mut flags: HashMap<String, usize> = HashMap::new();
    let mut superseded = Vec::new();
    let mut index = 1;
    while index < argv.len() {
        let token = argv[index].clone();
        if token == "--" {
            break;
        }
        if let Some(rest) = token.strip_prefix("--") {
            if let Some((name, value)) = rest.split_once('=') {
                if find_long(root, command, name)
                    .is_some_and(|arg| should_expand(arg, name, streamed))
                {
                    let expanded = expand_value_with(value, open_stdin, max_bytes)?;
                    argv[index] = format!("--{name}={expanded}");
                }
            } else if let Some(arg) = find_long(root, command, rest) {
                if let Some(opposite) = opposite_flag(root, command, arg) {
                    superseded.extend(flags.remove(&opposite));
                    superseded.extend(flags.insert(rest.to_owned(), index));
                }
                let range = value_range(arg);
                let expand = should_expand(arg, rest, streamed);
                let mut taken = 0;
                while range.takes_values() && index + 1 < argv.len() && taken < range.max_values() {
                    let required = range.min_values() > 0 && taken < range.min_values();
                    let optional_match = !argv[index + 1].starts_with("--")
                        && arg
                            .get_possible_values()
                            .iter()
                            .any(|value| value.matches(&argv[index + 1], false));
                    if !(required || optional_match) {
                        break;
                    }
                    index += 1;
                    taken += 1;
                    if expand {
                        argv[index] = expand_value_with(&argv[index], open_stdin, max_bytes)?;
                    }
                }
            }
        } else if !token.starts_with('-') {
            if let Some(subcommand) = command.find_subcommand(&token) {
                command = subcommand;
                path.push(token);
            } else if !command.has_subcommands() && !path.is_empty() {
                if token == "help" && !saw_leaf_positional && index + 1 == argv.len() {
                    argv[index] = "--help".to_string();
                } else {
                    saw_leaf_positional = true;
                }
            }
        }
        index += 1;
    }
    let mut position = 0;
    argv.retain(|_| {
        position += 1;
        !superseded.contains(&(position - 1))
    });
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn sample_command() -> Command {
        let mut cmd = Command::new("rust-inspect-jsonl")
            .arg(
                Arg::new("output")
                    .long("output")
                    .global(true)
                    .value_parser(["json", "text", "table"]),
            )
            .arg(
                Arg::new("debug")
                    .long("debug")
                    .global(true)
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("no-debug")
                    .long("no-debug")
                    .global(true)
                    .action(ArgAction::SetTrue),
            )
            .subcommand(
                Command::new("session").subcommand(
                    Command::new("inspect-session")
                        .arg(Arg::new("session-log").long("session-log"))
                        .arg(Arg::new("query").long("query"))
                        .arg(
                            Arg::new("summary-only")
                                .long("summary-only")
                                .action(ArgAction::SetTrue),
                        ),
                ),
            );
        cmd.build();
        cmd
    }

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn pascal_case_joins_kebab_words() {
        assert_eq!(pascal_case("inspect-session"), "InspectSession");
        assert_eq!(pascal_case("session-log"), "SessionLog");
        assert_eq!(pascal_case("cc"), "Cc");
    }

    #[test]
    fn trailing_help_rewrites_only_at_leaf_end() {
        let cmd = sample_command();
        assert_eq!(
            prepare(&cmd, os_args(&["bin", "help"]), &["session-log"]).unwrap(),
            vec!["bin", "help"]
        );
        assert_eq!(
            prepare(&cmd, os_args(&["bin", "session", "help"]), &["session-log"]).unwrap(),
            vec!["bin", "session", "help"]
        );
        assert_eq!(
            prepare(
                &cmd,
                os_args(&["bin", "session", "inspect-session", "help"]),
                &["session-log"]
            )
            .unwrap(),
            vec!["bin", "session", "inspect-session", "--help"]
        );
        assert_eq!(
            prepare(
                &cmd,
                os_args(&["bin", "session", "inspect-session", "help", "extra"]),
                &["session-log"]
            )
            .unwrap(),
            vec!["bin", "session", "inspect-session", "help", "extra"]
        );
        assert_eq!(
            prepare(
                &cmd,
                os_args(&["bin", "session", "inspect-session", "extra", "help"]),
                &["session-log"]
            )
            .unwrap(),
            vec!["bin", "session", "inspect-session", "extra", "help"]
        );
    }

    #[test]
    fn file_urls_expand_only_for_known_non_streamed_value_options() {
        let cmd = sample_command();
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rust-inspect-jsonl-grammar-{}-{id}.txt",
            std::process::id()
        ));
        std::fs::write(&path, "loaded-query").unwrap();
        let file_arg = format!("file://{}", path.display());

        let expanded_sep = prepare(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--session-log",
                &file_arg,
                "--query",
                &file_arg,
            ]),
            &["session-log"],
        )
        .unwrap();
        assert_eq!(expanded_sep[4], file_arg);
        assert_eq!(expanded_sep[6], "loaded-query");

        let expanded_eq = prepare(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                &format!("--session-log={file_arg}"),
                &format!("--query={file_arg}"),
            ]),
            &["session-log"],
        )
        .unwrap();
        assert_eq!(expanded_eq[3], format!("--session-log={file_arg}"));
        assert_eq!(expanded_eq[4], "--query=loaded-query");

        let unexpanded = prepare(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--output",
                "file:///nonexistent/enum",
                "--output=file:///nonexistent/enum2",
                "file:///nonexistent/positional",
                "--",
                "--query",
                "file:///nonexistent/after-double-dash",
            ]),
            &["session-log"],
        )
        .unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(unexpanded[4], "file:///nonexistent/enum");
        assert_eq!(unexpanded[5], "--output=file:///nonexistent/enum2");
        assert_eq!(unexpanded[6], "file:///nonexistent/positional");
        assert_eq!(unexpanded[9], "file:///nonexistent/after-double-dash");
    }

    #[test]
    fn required_option_consumes_double_dash_prefixed_value() {
        let cmd = sample_command();
        let prepared = prepare(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--session-log",
                "--literal-value",
                "help",
            ]),
            &["session-log"],
        )
        .unwrap();
        assert_eq!(
            prepared,
            vec![
                "bin",
                "session",
                "inspect-session",
                "--session-log",
                "--literal-value",
                "--help"
            ]
        );

        let not_help = prepare(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--session-log",
                "--query",
                "file:///nonexistent/not-a-query",
            ]),
            &["session-log"],
        )
        .unwrap();
        assert_eq!(not_help[4], "--query");
        assert_eq!(not_help[5], "file:///nonexistent/not-a-query");
    }

    #[test]
    fn last_boolean_flag_wins_across_command_levels() {
        let cmd = sample_command();
        let leaf = ["session", "inspect-session"];
        for (before, after, expected) in [
            (&["--debug"][..], &["--no-debug"][..], &["--no-debug"][..]),
            (&["--no-debug"], &["--debug"], &["--debug"]),
            (&["--debug", "--debug"], &[], &["--debug"]),
            (&["--debug", "--no-debug"], &["--debug"], &["--debug"]),
        ] {
            let raw = [&["bin"], before, &leaf, after].concat();
            let prepared = prepare(&cmd, os_args(&raw), &["session-log"]).unwrap();
            let flags: Vec<&String> = prepared.iter().filter(|t| t.starts_with("--")).collect();
            assert_eq!(flags, expected, "{raw:?}");
            assert_eq!(prepared.len(), 3 + expected.len());
        }

        let value = [
            "bin",
            "session",
            "inspect-session",
            "--debug",
            "--session-log",
            "--no-debug",
        ];
        assert_eq!(
            prepare(&cmd, os_args(&value), &["session-log"]).unwrap(),
            value
        );
    }

    #[test]
    fn dev_stdin_and_size_limit_are_enforced_for_paramfiles() {
        let cmd = sample_command();
        let from_stdin = prepare_with(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--query=file:///dev/stdin",
            ]),
            &["session-log"],
            &mut || Cursor::new(b"stdin-payload".to_vec()),
            64,
        )
        .unwrap();
        assert_eq!(from_stdin[3], "--query=stdin-payload");

        let err = prepare_with(
            &cmd,
            os_args(&[
                "bin",
                "session",
                "inspect-session",
                "--query",
                "file:///dev/stdin",
            ]),
            &["session-log"],
            &mut || Cursor::new(vec![b'a'; 65]),
            64,
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 252);
        assert!(err.message().contains("exceeds 64 bytes"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_os_string_is_rejected_with_parameter_error() {
        use std::os::unix::ffi::OsStringExt;

        let cmd = sample_command();
        let raw = vec![OsString::from("bin"), OsString::from_vec(vec![0xff, 0xfe])];
        let err = prepare(&cmd, raw, &["session-log"]).unwrap_err();
        assert_eq!(err.exit_code(), 252);
        assert!(err.message().contains("not UTF-8"));
    }
}
