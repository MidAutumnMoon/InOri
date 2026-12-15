use std::ffi::OsStr;
use std::ffi::OsString;
use std::fmt;

use indoc::formatdoc;

use crate::COMPLETION_ABOUT;
use crate::COMPLETION_COMMAND;
use crate::COMPLETION_ENV_VAR;
use crate::Candidate;
use crate::Command;
use crate::HELP_DESCRIPTION;
use crate::HELP_FLAG;
use crate::OptionName;
use crate::Shell;
use crate::VERSION_DESCRIPTION;
use crate::VERSION_FLAG;
use crate::engine;
use crate::engine::CompletionTarget;
use crate::schema::CommandSpec;
use crate::schema::ScopeSpecs;
use crate::schema::ValueSpec;

pub fn builtin_completion_command(
    root: &CommandSpec,
) -> Option<Command<String>> {
    if !root.has_completion {
        return None;
    }
    let root_names = root_script_names(root);
    let shell_argument =
        crate::positional::<Shell>("SHELL").help("Target shell");
    let top_commands = root.schema.top_commands();
    if top_commands.is_empty() {
        return Some(
            Command::new(COMPLETION_COMMAND)
                .about(COMPLETION_ABOUT)
                .parser(
                    shell_argument.map(move |shell| {
                        format_script(&root_names, shell)
                    }),
                ),
        );
    }

    let target_names = completion_target_names(root);
    let command_candidates: Vec<Candidate> =
        top_commands.into_iter().map(command_candidate).collect();
    let command_argument = crate::positional::<String>("COMMAND")
        .optional()
        .help("Subcommand name (omit for all)")
        .complete(move |prefix| {
            command_candidates
                .iter()
                .filter(|candidate| candidate.value.starts_with(prefix))
                .cloned()
                .collect()
        });

    Some(
        Command::new(COMPLETION_COMMAND)
            .about(COMPLETION_ABOUT)
            .parser(crate::zip(shell_argument, command_argument).try_map(
                move |(shell, target_command)| match target_command {
                    None => Ok(format_script(&root_names, shell)),
                    Some(name)
                        if target_names.contains(&name.as_str()) =>
                    {
                        Ok(format_script(&[name.as_str()], shell))
                    }
                    Some(name) => Err(engine::unknown_command_message(
                        &name,
                        target_names.iter().copied(),
                    )),
                },
            )),
    )
}

fn completion_target_names(root: &CommandSpec) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = root
        .schema
        .top_commands()
        .into_iter()
        .map(|command| command.name)
        .collect();
    if root.has_completion {
        names.push(COMPLETION_COMMAND);
    }
    names
}

fn root_script_names(root: &CommandSpec) -> Vec<&'static str> {
    let mut names = vec![root.name];
    if root.multicall {
        names.extend(completion_target_names(root));
    }
    names
}

pub fn root_script(root: &CommandSpec, shell: Shell) -> String {
    format_script(&root_script_names(root), shell)
}

pub fn subcommand_script(
    root: &CommandSpec,
    subcommand: &str,
    shell: Shell,
) -> Option<String> {
    completion_target_names(root)
        .contains(&subcommand)
        .then(|| format_script(&[subcommand], shell))
}

fn write_formatted(buffer: &mut String, args: fmt::Arguments<'_>) {
    if fmt::write(buffer, args).is_err() {
        // String::write_fmt is infallible.
    }
}

fn format_script(names: &[&str], shell: Shell) -> String {
    const FALLBACK_COMMAND_NAME: &str = "app";

    let primary_name =
        names.first().copied().unwrap_or(FALLBACK_COMMAND_NAME);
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
            let bash = formatdoc! {r#"
                _ino_cli_complete_{function_suffix}() {{
                    local IFS=$'\n'
                    local out
                    out=$({COMPLETION_ENV_VAR}=bash "${{COMP_WORDS[@]:0:COMP_CWORD+1}}" 2>/dev/null) || return 0
                    COMPREPLY=()
                    while IFS= read -r line; do
                        [ -n "$line" ] && COMPREPLY+=("${{line%%$'\t'*}}")
                    done <<< "$out"
                }}
            "#};
            script.push_str(&bash);
            for name in names {
                write_formatted(
                    &mut script,
                    format_args!(
                        "complete -o nosort -F _ino_cli_complete_{function_suffix} {name}\n"
                    ),
                );
            }
        }
        Shell::Zsh => {
            let joined_names = names.join(" ");
            let zsh = formatdoc! {r#"
                #compdef {joined_names}
                _ino_cli_complete_{function_suffix}() {{
                    local -a raw entries
                    local line val desc
                    raw=("${{(@f)$({COMPLETION_ENV_VAR}=zsh "${{(@)words[1,CURRENT]}}" 2>/dev/null)}}")
                    for line in "${{raw[@]}}"; do
                        [[ -z "$line" ]] && continue
                        if [[ "$line" == *$'\t'* ]]; then
                            val="${{line%%$'\t'*}}"
                            desc="${{line#*$'\t'}}"
                            entries+=("${{val}}:${{desc}}")
                        else
                            entries+=("${{line}}")
                        fi
                    done
                    _describe 'values' entries
                }}
                compdef _ino_cli_complete_{function_suffix} {joined_names}
            "#};
            script.push_str(&zsh);
        }
        Shell::Fish => {
            let fish = formatdoc! {r#"
                function _ino_cli_complete_{function_suffix}
                    set -l tokens (commandline -opc)
                    set -l current (commandline -ct)
                    set -l rest $tokens[2..]
                    {COMPLETION_ENV_VAR}=fish $tokens[1] $rest "$current" 2>/dev/null
                end
            "#};
            script.push_str(&fish);
            for name in names {
                write_formatted(
                    &mut script,
                    format_args!(
                        "complete -f -c {name} -a '(_ino_cli_complete_{function_suffix})'\n"
                    ),
                );
            }
        }
        Shell::Elvish => {
            for name in names {
                let elvish = formatdoc! {r#"
                    set edit:completion:arg-completer[{name}] = {{ |@args|
                        var rest = $args[1..]
                        var @lines = (E:{COMPLETION_ENV_VAR}=elvish {name} $@rest)
                        use str
                        for line $lines {{
                            var @parts = (str:split "\t" $line)
                            try {{
                                edit:complex-candidate $parts[0] &display=(printf "%-20s %s" $parts[0] $parts[1])
                            }} catch {{
                                edit:complex-candidate $line
                            }}
                        }}
                    }}
                "#};
                script.push_str(&elvish);
            }
        }
    }

    script
}

pub fn format_candidates(
    candidates: &[Candidate],
    shell: Shell,
) -> String {
    let mut output = String::new();
    for candidate in candidates {
        match (shell, &candidate.description) {
            (Shell::Bash, _) | (_, None) => {
                output.push_str(&candidate.value);
                output.push('\n');
            }
            (
                Shell::Zsh | Shell::Fish | Shell::Elvish,
                Some(description),
            ) => {
                write_formatted(
                    &mut output,
                    format_args!("{}\t{description}\n", candidate.value),
                );
            }
        }
    }
    output
}

pub fn collect_candidates(
    root: &CommandSpec,
    argv0: &OsStr,
    words: &[OsString],
) -> Vec<Candidate> {
    let (preceding_words, raw_cursor) = match words.split_last() {
        Some((last, preceding_words)) => {
            (preceding_words, last.as_os_str())
        }
        None => (&[][..], OsStr::new("")),
    };
    let cursor = raw_cursor.to_str().unwrap_or("");
    let completion_command = builtin_completion_command(root);

    match engine::completion_target(
        root,
        completion_command.as_ref().map(Command::spec),
        argv0,
        preceding_words,
        cursor,
    ) {
        None => Vec::new(),
        Some(CompletionTarget::OptionValue(option)) => {
            complete_value(&option.value, cursor)
        }
        Some(CompletionTarget::FlagOrOption { command, specs }) => {
            complete_flag_or_option(command, &specs, cursor)
        }
        Some(CompletionTarget::Argument {
            commands,
            positional,
        }) => {
            let mut candidates: Vec<Candidate> = commands
                .into_iter()
                .filter(|command| command.name.starts_with(cursor))
                .map(command_candidate)
                .collect();
            if let Some(positional) = positional {
                candidates
                    .extend(complete_value(&positional.value, cursor));
            }
            candidates
        }
    }
}

fn command_candidate(command: &CommandSpec) -> Candidate {
    Candidate {
        value: command.name.to_owned(),
        description: command
            .about
            .as_deref()
            .and_then(|text| text.lines().next())
            .map(ToOwned::to_owned),
    }
}

fn complete_value(spec: &ValueSpec, cursor: &str) -> Vec<Candidate> {
    if let Some(completer) = &spec.completer {
        return completer.complete(cursor);
    }
    spec.possible_values
        .iter()
        .filter(|value| value.starts_with(cursor))
        .map(|&value| Candidate::new(value))
        .collect()
}

fn push_named_candidate(
    candidates: &mut Vec<Candidate>,
    name: OptionName,
    hidden: bool,
    help: Option<&String>,
    cursor: &str,
) {
    if hidden {
        return;
    }
    let token = name.display_long_or_short();
    if token.starts_with(cursor) {
        candidates.push(Candidate {
            value: token,
            description: help.cloned(),
        });
    }
}

fn complete_flag_or_option(
    command: &CommandSpec,
    scope_specs: &ScopeSpecs<'_>,
    cursor: &str,
) -> Vec<Candidate> {
    if let Some((option_token, value_prefix)) = cursor.split_once('=')
        && let Some(long_name) = option_token.strip_prefix("--")
        && let Some(option_entry) = scope_specs.find_option_long(long_name)
    {
        return complete_value(&option_entry.spec.value, value_prefix)
            .into_iter()
            .map(|candidate| Candidate {
                value: format!("{option_token}={}", candidate.value),
                description: candidate.description,
            })
            .collect();
    }

    let mut candidates = Vec::new();
    for entry in &scope_specs.flags {
        push_named_candidate(
            &mut candidates,
            entry.spec.name,
            entry.spec.hidden,
            entry.spec.help.as_ref(),
            cursor,
        );
    }
    for entry in &scope_specs.options {
        push_named_candidate(
            &mut candidates,
            entry.spec.name,
            entry.spec.value.hidden,
            entry.spec.value.help.as_ref(),
            cursor,
        );
    }
    if HELP_FLAG.starts_with(cursor) {
        candidates.push(Candidate::with_description(
            HELP_FLAG,
            HELP_DESCRIPTION,
        ));
    }
    if command.version.is_some() && VERSION_FLAG.starts_with(cursor) {
        candidates.push(Candidate::with_description(
            VERSION_FLAG,
            VERSION_DESCRIPTION,
        ));
    }
    candidates
}
