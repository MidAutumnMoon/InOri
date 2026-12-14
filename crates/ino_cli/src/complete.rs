use std::ffi::OsStr;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::COMPLETION_ABOUT;
use crate::COMPLETION_COMMAND;
use crate::HELP_FLAG;
use crate::VERSION_FLAG;
use crate::Candidate;
use crate::Choice as _;
use crate::Shell;
use crate::engine;
use crate::schema::Arity;
use crate::schema::CmdSpec;
use crate::schema::NamedSpecs;
use crate::schema::OptSpec;
use crate::schema::PosSpec;
use crate::schema::StrictMode;
use crate::schema::push_fmt;

pub fn format_script(names: &[&str], shell: Shell) -> String {
    const FALLBACK_APP_NAME: &str = "app";

    let primary_name = names.first().copied().unwrap_or(FALLBACK_APP_NAME);
    let function_suffix: String = primary_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    let mut script = String::new();

    match shell {
        Shell::Bash => {
            push_fmt(
                &mut script,
                format_args!(
                    "_ino_cli_complete_{function_suffix}() {{\n    \
                     local IFS=$'\\n'\n    \
                     local out\n    \
                     out=$(_INO_CLI_COMPLETE=bash \"${{COMP_WORDS[@]:0:COMP_CWORD+1}}\" 2>/dev/null) || return 0\n    \
                     COMPREPLY=()\n    \
                     while IFS= read -r line; do\n        \
                         [ -n \"$line\" ] && COMPREPLY+=(\"${{line%%$'\\t'*}}\")\n    \
                     done <<< \"$out\"\n\
                     }}\n"
                ),
            );
            for name in names {
                push_fmt(
                    &mut script,
                    format_args!(
                        "complete -o nosort -F _ino_cli_complete_{function_suffix} {name}\n"
                    ),
                );
            }
        }
        Shell::Zsh => {
            let joined = names.join(" ");
            push_fmt(&mut script, format_args!("#compdef {joined}\n"));
            push_fmt(
                &mut script,
                format_args!(
                    "_ino_cli_complete_{function_suffix}() {{\n    \
                     local -a raw entries\n    \
                     local line val desc\n    \
                     raw=(\"${{(@f)$(_INO_CLI_COMPLETE=zsh \"${{(@)words[1,CURRENT]}}\" 2>/dev/null)}}\")\n    \
                     for line in \"${{raw[@]}}\"; do\n        \
                         [[ -z \"$line\" ]] && continue\n        \
                         if [[ \"$line\" == *$'\\t'* ]]; then\n            \
                             val=\"${{line%%$'\\t'*}}\"\n            \
                             desc=\"${{line#*$'\\t'}}\"\n            \
                             entries+=(\"${{val}}:${{desc}}\")\n        \
                         else\n            \
                             entries+=(\"${{line}}\")\n        \
                         fi\n    \
                     done\n    \
                     _describe 'values' entries\n\
                     }}\n\
                     compdef _ino_cli_complete_{function_suffix} {joined}\n"
                ),
            );
        }
        Shell::Fish => {
            push_fmt(
                &mut script,
                format_args!(
                    "function _ino_cli_complete_{function_suffix}\n    \
                     set -l tokens (commandline -opc)\n    \
                     set -l current (commandline -ct)\n    \
                     set -l rest $tokens[2..]\n    \
                     _INO_CLI_COMPLETE=fish $tokens[1] $rest \"$current\" 2>/dev/null\n\
                     end\n"
                ),
            );
            for name in names {
                push_fmt(
                    &mut script,
                    format_args!(
                        "complete -f -c {name} -a '(_ino_cli_complete_{function_suffix})'\n"
                    ),
                );
            }
        }
        Shell::Elvish => {
            for name in names {
                push_fmt(
                    &mut script,
                    format_args!(
                        "set edit:completion:arg-completer[{name}] = {{ |@args|\n    \
                         var rest = $args[1..]\n    \
                         var @lines = (E:_INO_CLI_COMPLETE=elvish {name} $@rest)\n    \
                         use str\n    \
                         for line $lines {{\n        \
                             var @parts = (str:split \"\\t\" $line)\n        \
                             try {{\n            \
                                 edit:complex-candidate $parts[0] &display=(printf \"%-20s %s\" $parts[0] $parts[1])\n        \
                             }} catch {{\n            \
                                 edit:complex-candidate $line\n        \
                             }}\n    \
                         }}\n\
                         }}\n"
                    ),
                );
            }
        }
    }

    script
}

pub fn format_candidates(candidates: &[Candidate], shell: Shell) -> String {
    let mut output = String::new();
    for candidate in candidates {
        match (shell, &candidate.description) {
            (Shell::Bash, _) | (_, None) => {
                output.push_str(&candidate.value);
                output.push('\n');
            }
            (Shell::Zsh | Shell::Fish | Shell::Elvish, Some(description)) => {
                push_fmt(
                    &mut output,
                    format_args!("{}\t{description}\n", candidate.value),
                );
            }
        }
    }
    output
}

pub fn collect_candidates(
    root: &CmdSpec,
    multicall: bool,
    with_completion_command: bool,
    argv0: &OsStr,
    words: &[OsString],
) -> Vec<Candidate> {
    let mut current_cmd = root;
    let mut is_root = true;
    let mut global_specs = NamedSpecs::default();

    if multicall
        && let Some(invoked) =
            Path::new(argv0).file_name().and_then(OsStr::to_str)
        && invoked != root.name
    {
        if with_completion_command && invoked == COMPLETION_COMMAND {
            return complete_builtin_completion(root, words);
        }
        if let Some(subcommand) = engine::collect_top_commands(&root.schema)
            .into_iter()
            .find(|cmd| cmd.name == invoked)
        {
            global_specs.collect_global_specs(&root.schema);
            current_cmd = subcommand;
            is_root = false;
        } else {
            return Vec::new();
        }
    }

    let (completed, raw_cursor) = match words.split_last() {
        Some((last, prefix)) => (prefix, last.as_os_str()),
        None => (&[][..], OsStr::new("")),
    };

    let mut after_dash_dash = false;
    let mut expecting_option: Option<&OptSpec> = None;
    let mut normal_positional_count = 0_usize;
    let mut strict_positional_count = 0_usize;

    for (index, word) in completed.iter().enumerate() {
        if expecting_option.take().is_some() {
            continue;
        }

        if after_dash_dash {
            strict_positional_count += 1;
            continue;
        }

        if word == "--" {
            after_dash_dash = true;
            continue;
        }

        if let Some(long_body) = word.as_bytes().strip_prefix(b"--") {
            if long_body.contains(&b'=') {
                continue;
            }
            if let Ok(long_name) = std::str::from_utf8(long_body)
                && let Some(opt) = engine::find_opt_long(
                    &current_cmd.schema,
                    &global_specs,
                    long_name,
                )
                && !opt.require_equals
            {
                expecting_option = Some(opt);
            }
            continue;
        }

        if let Some(short_body) = word.as_bytes().strip_prefix(b"-")
            && !short_body.is_empty()
            && let Ok(short_text) = std::str::from_utf8(short_body)
            && short_text.chars().count() == 1
            && let Some(short_char) = short_text.chars().next()
            && let Some(opt) = engine::find_opt_short(
                &current_cmd.schema,
                &global_specs,
                short_char,
            )
            && !opt.require_equals
        {
            expecting_option = Some(opt);
            continue;
        }

        if normal_positional_count == 0
            && let Some(word_text) = word.to_str()
        {
            if is_root
                && with_completion_command
                && word_text == COMPLETION_COMMAND
            {
                let remaining = completed.get(index + 1..).unwrap_or(&[]);
                return complete_builtin_completion(root, remaining);
            }
            if let Some(subcommand) =
                engine::find_subcommand(&current_cmd.schema, word_text)
            {
                global_specs.collect_global_specs(&current_cmd.schema);
                current_cmd = subcommand;
                is_root = false;
                normal_positional_count = 0;
                strict_positional_count = 0;
                continue;
            }
        }

        normal_positional_count += 1;
    }

    let cursor = raw_cursor.to_str().unwrap_or("");

    if let Some(opt) = expecting_option {
        return complete_opt_value(opt, cursor);
    }

    if !after_dash_dash && cursor.starts_with('-') {
        return complete_flag_or_opt(current_cmd, &global_specs, cursor);
    }

    let mut candidates = Vec::new();
    if !after_dash_dash && normal_positional_count == 0 {
        for subcommand in engine::collect_top_commands(&current_cmd.schema) {
            if subcommand.name.starts_with(cursor) {
                candidates.push(Candidate {
                    value: subcommand.name.to_owned(),
                    description: subcommand
                        .about
                        .as_deref()
                        .and_then(|text| text.lines().next())
                        .map(ToOwned::to_owned),
                });
            }
        }
        if is_root
            && with_completion_command
            && COMPLETION_COMMAND.starts_with(cursor)
        {
            candidates.push(Candidate::with_description(
                COMPLETION_COMMAND,
                COMPLETION_ABOUT,
            ));
        }
    }

    let mut positional_specs = Vec::new();
    engine::collect_positions(
        &current_cmd.schema,
        false,
        &mut positional_specs,
    );
    let positional_index = if after_dash_dash {
        strict_positional_count
    } else {
        normal_positional_count
    };
    if let Some(spec) =
        pick_active_pos(&positional_specs, after_dash_dash, positional_index)
    {
        candidates.extend(complete_pos_value(spec, cursor));
    }

    candidates
}

fn complete_builtin_completion(
    root: &CmdSpec,
    words: &[OsString],
) -> Vec<Candidate> {
    let top_commands = engine::collect_top_commands(&root.schema);
    let (completed, raw_cursor) = match words.split_last() {
        Some((last, prefix)) => (prefix, last.as_os_str()),
        None => (&[][..], OsStr::new("")),
    };
    let cursor = raw_cursor.to_str().unwrap_or("");
    let positional_count = completed
        .iter()
        .filter(|word| !word.to_string_lossy().starts_with('-'))
        .count();

    if positional_count == 0 {
        return Shell::VARIANTS
            .iter()
            .filter(|&&(name, _)| name.starts_with(cursor))
            .map(|&(name, _)| Candidate::new(name))
            .collect();
    }
    if positional_count == 1 && !top_commands.is_empty() {
        return top_commands
            .into_iter()
            .filter(|cmd| cmd.name.starts_with(cursor))
            .map(|cmd| Candidate {
                value: cmd.name.to_owned(),
                description: cmd
                    .about
                    .as_deref()
                    .and_then(|text| text.lines().next())
                    .map(ToOwned::to_owned),
            })
            .collect();
    }
    Vec::new()
}

fn complete_opt_value(opt: &OptSpec, cursor: &str) -> Vec<Candidate> {
    if let Some(completer) = &opt.completer {
        return completer.complete(cursor);
    }
    opt.possible_values
        .iter()
        .filter(|value| value.starts_with(cursor))
        .map(|&value| Candidate::new(value))
        .collect()
}

fn complete_pos_value(pos: &PosSpec, cursor: &str) -> Vec<Candidate> {
    if let Some(completer) = &pos.completer {
        return completer.complete(cursor);
    }
    pos.possible_values
        .iter()
        .filter(|value| value.starts_with(cursor))
        .map(|&value| Candidate::new(value))
        .collect()
}

fn complete_flag_or_opt(
    cmd: &CmdSpec,
    global_specs: &NamedSpecs<'_>,
    cursor: &str,
) -> Vec<Candidate> {
    if let Some((flag_name, value_prefix)) = cursor.split_once('=')
        && let Some(long_name) = flag_name.strip_prefix("--")
        && let Some(opt) =
            engine::find_opt_long(&cmd.schema, global_specs, long_name)
    {
        return complete_opt_value(opt, value_prefix)
            .into_iter()
            .map(|candidate| Candidate {
                value: format!("{flag_name}={}", candidate.value),
                description: candidate.description,
            })
            .collect();
    }

    let mut named_specs = global_specs.clone();
    named_specs.collect_local_specs(&cmd.schema);

    let mut candidates = Vec::new();
    for flag in named_specs.flags {
        if flag.hidden {
            continue;
        }
        let token = flag.name.display_long_or_short();
        if token.starts_with(cursor) {
            candidates.push(Candidate {
                value: token,
                description: flag.help.clone(),
            });
        }
    }
    for opt in named_specs.options {
        if opt.hidden {
            continue;
        }
        let token = opt.name.display_long_or_short();
        if token.starts_with(cursor) {
            candidates.push(Candidate {
                value: token,
                description: opt.help.clone(),
            });
        }
    }
    if HELP_FLAG.starts_with(cursor) {
        candidates.push(Candidate::with_description(HELP_FLAG, "Print help"));
    }
    if cmd.version.is_some() && VERSION_FLAG.starts_with(cursor) {
        candidates.push(Candidate::with_description(
            VERSION_FLAG,
            "Print version",
        ));
    }
    candidates
}

fn pick_active_pos<'cmd>(
    positionals: &[engine::PosEntry<'cmd>],
    after_dash_dash: bool,
    index: usize,
) -> Option<&'cmd PosSpec> {
    let applicable: Vec<&PosSpec> = positionals
        .iter()
        .filter(|entry| match entry.spec.strict_mode {
            StrictMode::Any => true,
            StrictMode::BeforeDashDash => !after_dash_dash,
            StrictMode::AfterDashDash => after_dash_dash,
        })
        .map(|entry| entry.spec)
        .collect();

    let mut remaining_before = index;
    for spec in applicable {
        match spec.arity {
            Arity::Many | Arity::Many1 => return Some(spec),
            Arity::Req | Arity::Opt | Arity::Defaulted => {
                if remaining_before == 0 {
                    return Some(spec);
                }
                remaining_before -= 1;
            }
        }
    }
    None
}
