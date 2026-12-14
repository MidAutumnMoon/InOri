use std::ffi::OsStr;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::COMPLETION_COMMAND;
use crate::Cmd;
use crate::EarlyExit;
use crate::HELP_LONG;
use crate::HELP_SHORT;
use crate::VERSION_LONG;
use crate::VERSION_SHORT;
use crate::help;
use crate::schema::Arity;
use crate::schema::AtomId;
use crate::schema::CmdSpec;
use crate::schema::FlagEnv;
use crate::schema::FlagSpec;
use crate::schema::MatchedValue;
use crate::schema::NamedSpecs;
use crate::schema::OptSpec;
use crate::schema::PosSpec;
use crate::schema::RawMatches;
use crate::schema::Schema;
use crate::schema::StrictMode;

#[derive(Clone, Copy)]
pub struct PosEntry<'cmd> {
    pub spec: &'cmd PosSpec,
    pub inside_optional: bool,
}

#[derive(Clone, Copy)]
struct FlagEntry<'cmd> {
    spec: &'cmd FlagSpec,
    owner_depth: usize,
}

#[derive(Clone, Copy)]
struct OptEntry<'cmd> {
    spec: &'cmd OptSpec,
    owner_depth: usize,
}

pub fn collect_top_commands(schema: &Schema) -> Vec<&CmdSpec> {
    let mut commands = Vec::new();
    collect_top_commands_inner(schema, &mut commands);
    commands
}

fn collect_top_commands_inner<'cmd>(
    schema: &'cmd Schema,
    commands: &mut Vec<&'cmd CmdSpec>,
) {
    match schema {
        Schema::Subcommands(spec) => {
            for group in &spec.groups {
                commands.extend(group.commands.iter());
            }
        }
        Schema::All(items) | Schema::OneOf(items) => {
            for item in items {
                collect_top_commands_inner(item, commands);
            }
        }
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            collect_top_commands_inner(inner, commands);
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Opt(_)
        | Schema::Pos(_) => {}
    }
}

pub fn find_subcommand<'cmd>(
    schema: &'cmd Schema,
    word: &str,
) -> Option<&'cmd CmdSpec> {
    collect_top_commands(schema).into_iter().find(|cmd| {
        cmd.name == word
            || cmd.short.is_some_and(|short_char| {
                word.len() == short_char.len_utf8()
                    && word.starts_with(short_char)
            })
            || cmd.aliases.contains(&word)
    })
}

pub fn collect_positions<'cmd>(
    schema: &'cmd Schema,
    inside_optional: bool,
    positions: &mut Vec<PosEntry<'cmd>>,
) {
    match schema {
        Schema::Pos(spec) => positions.push(PosEntry {
            spec,
            inside_optional,
        }),
        Schema::All(items) => {
            for item in items {
                collect_positions(item, inside_optional, positions);
            }
        }
        Schema::OneOf(items) => {
            for item in items {
                collect_positions(item, true, positions);
            }
        }
        Schema::Group { inner, .. } => {
            collect_positions(inner, inside_optional, positions);
        }
        Schema::Optional(inner) => {
            collect_positions(inner, true, positions);
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Opt(_)
        | Schema::Subcommands(_) => {}
    }
}

fn find_local_opt<'cmd>(
    schema: &'cmd Schema,
    predicate: &mut impl FnMut(&OptSpec) -> bool,
) -> Option<&'cmd OptSpec> {
    match schema {
        Schema::Opt(spec) => predicate(spec).then_some(spec),
        Schema::All(items) | Schema::OneOf(items) => {
            items.iter().find_map(|item| find_local_opt(item, predicate))
        }
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            find_local_opt(inner, predicate)
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Pos(_)
        | Schema::Subcommands(_) => None,
    }
}

pub fn find_opt_long<'cmd>(
    schema: &'cmd Schema,
    global_specs: &NamedSpecs<'cmd>,
    long_name: &str,
) -> Option<&'cmd OptSpec> {
    find_local_opt(schema, &mut |opt| opt_matches_long(opt, long_name))
        .or_else(|| {
            global_specs
                .options
                .iter()
                .copied()
                .find(|opt| opt_matches_long(opt, long_name))
        })
}

pub fn find_opt_short<'cmd>(
    schema: &'cmd Schema,
    global_specs: &NamedSpecs<'cmd>,
    short_char: char,
) -> Option<&'cmd OptSpec> {
    find_local_opt(schema, &mut |opt| {
        opt.name.short_char() == Some(short_char)
    })
    .or_else(|| {
        global_specs
            .options
            .iter()
            .copied()
            .find(|opt| opt.name.short_char() == Some(short_char))
    })
}

fn opt_matches_long(opt: &OptSpec, long_name: &str) -> bool {
    opt.name.long_name() == Some(long_name)
        || opt.visible_aliases.contains(&long_name)
        || opt.hidden_aliases.contains(&long_name)
}

fn flag_matches_long(flag: &FlagSpec, long_name: &str) -> bool {
    flag.name.long_name() == Some(long_name)
        || flag.visible_aliases.contains(&long_name)
        || flag.hidden_aliases.contains(&long_name)
}

struct ScopeFrame<'cmd> {
    cmd: &'cmd CmdSpec,
    matches: RawMatches,
}

pub fn evaluate<T>(
    root: &Cmd<T>,
    argv0: &OsStr,
    raw_args: &[OsString],
) -> Result<T, EarlyExit>
where
    T: 'static,
{
    evaluate_with_prefix(root, argv0, raw_args, &[])
}

fn evaluate_with_prefix<T>(
    root: &Cmd<T>,
    argv0: &OsStr,
    raw_args: &[OsString],
    path_prefix: &[String],
) -> Result<T, EarlyExit>
where
    T: 'static,
{
    let root_spec = root.spec_ref();
    let mut frames: Vec<ScopeFrame<'_>> = Vec::new();
    let mut remaining_args = raw_args;
    let mut skipped_path_frames = 0_usize;

    let invoked_name = Path::new(argv0).file_name();
    if root.is_multicall()
        && invoked_name
            .is_some_and(|name| name != OsStr::new(root_spec.name))
    {
        let invoked_os_name = invoked_name.unwrap_or(argv0);
        let invoked_text = invoked_os_name.to_str();
        if root.has_completion_command()
            && invoked_text == Some(COMPLETION_COMMAND)
        {
            return run_builtin_completion(root, path_prefix, raw_args);
        }
        let matched_subcommand = invoked_text.and_then(|name| {
            collect_top_commands(&root_spec.schema)
                .into_iter()
                .find(|cmd| cmd.name == name)
        });
        let Some(subcommand) = matched_subcommand else {
            return Err(EarlyExit::stderr(&format!(
                "unknown command `{}`",
                invoked_os_name.to_string_lossy()
            )));
        };
        frames.push(ScopeFrame {
            cmd: root_spec,
            matches: RawMatches::default(),
        });
        frames.push(ScopeFrame {
            cmd: subcommand,
            matches: RawMatches::default(),
        });
        skipped_path_frames = 1;
    } else {
        frames.push(ScopeFrame {
            cmd: root_spec,
            matches: RawMatches::default(),
        });
    }

    loop {
        let current_depth = frames.len() - 1;
        let current_cmd = frames
            .get(current_depth)
            .map(|frame| frame.cmd)
            .ok_or_else(|| EarlyExit::stderr("internal scope error"))?;
        let is_root_scope = current_depth == 0;

        let global_specs = collect_ancestor_global_specs(&frames, current_depth);

        let lex_outcome = lex_scope(
            current_cmd,
            current_depth,
            &global_specs,
            remaining_args,
            &mut frames,
            is_root_scope && root.has_completion_command(),
        );

        match lex_outcome {
            LexOutcome::EnterBuiltinCompletion(tail) => {
                let path = command_path(
                    &frames,
                    skipped_path_frames,
                    path_prefix,
                );
                return run_builtin_completion(root, &path, tail);
            }
            LexOutcome::EnterSubcommand { subcommand, tail } => {
                frames.push(ScopeFrame {
                    cmd: subcommand,
                    matches: RawMatches::default(),
                });
                remaining_args = tail;
            }
            LexOutcome::Finished(outcome) => {
                if outcome.help_requested {
                    let path = command_path(
                        &frames,
                        skipped_path_frames,
                        path_prefix,
                    );
                    let (plain, colored) = help::render_help(
                        &path,
                        current_cmd,
                        is_root_scope,
                        root.has_completion_command(),
                        &global_specs,
                    );
                    return Err(EarlyExit::stdout_styled(plain, colored));
                }
                if outcome.version_requested
                    && let Some(version) = current_cmd.version
                {
                    let text = format!("{} {version}\n", current_cmd.name);
                    return Err(EarlyExit::stdout(text));
                }
                if remaining_args.is_empty() && current_cmd.help_if_empty {
                    let path = command_path(
                        &frames,
                        skipped_path_frames,
                        path_prefix,
                    );
                    let (plain, colored) = help::render_help(
                        &path,
                        current_cmd,
                        is_root_scope,
                        root.has_completion_command(),
                        &global_specs,
                    );
                    return Err(EarlyExit::stdout_styled(plain, colored));
                }

                let mut scope_errors = outcome.errors;
                if let Some(frame) = frames.get_mut(current_depth) {
                    assign_positionals(
                        &current_cmd.schema,
                        &outcome.positional_tokens,
                        &mut frame.matches,
                        &mut scope_errors,
                    );
                }

                if !scope_errors.is_empty() {
                    return Err(EarlyExit::stderr(&scope_errors.join("\n")));
                }

                break;
            }
        }
    }

    for frame in &mut frames {
        let mut env_errors = Vec::new();
        resolve_env(&frame.cmd.schema, &mut frame.matches, &mut env_errors);
        if !env_errors.is_empty() {
            return Err(EarlyExit::stderr(&env_errors.join("\n")));
        }
    }

    while let Some(frame) = frames.pop() {
        let mut validation_errors = Vec::new();
        validate_schema(
            &frame.cmd.schema,
            &frame.matches,
            &mut validation_errors,
        );
        if !validation_errors.is_empty() {
            return Err(EarlyExit::stderr(&validation_errors.join("\n")));
        }
        if let Some(parent) = frames.last_mut() {
            let child_command_id = frame.cmd.command_id;
            parent.matches.subcommand =
                Some((child_command_id, Box::new(frame.matches)));
        } else {
            return root.run_decode(&frame.matches).map_err(|errors| {
                EarlyExit::stderr(&errors.messages().join("\n"))
            });
        }
    }

    Err(EarlyExit::stderr("internal scope stack empty"))
}

fn command_path(
    frames: &[ScopeFrame<'_>],
    skip: usize,
    prefix: &[String],
) -> Vec<String> {
    let mut path = prefix.to_vec();
    path.extend(
        frames
            .iter()
            .skip(skip)
            .map(|frame| frame.cmd.name.to_owned()),
    );
    path
}

fn collect_ancestor_global_specs<'cmd>(
    frames: &[ScopeFrame<'cmd>],
    current_depth: usize,
) -> NamedSpecs<'cmd> {
    let mut global_specs = NamedSpecs::default();
    for frame in frames.iter().take(current_depth) {
        global_specs.collect_global_specs(&frame.cmd.schema);
    }
    global_specs
}

struct ScopeLexResult {
    help_requested: bool,
    version_requested: bool,
    positional_tokens: Vec<(OsString, bool)>,
    errors: Vec<String>,
}

enum LexOutcome<'cmd> {
    EnterBuiltinCompletion(&'cmd [OsString]),
    EnterSubcommand {
        subcommand: &'cmd CmdSpec,
        tail: &'cmd [OsString],
    },
    Finished(ScopeLexResult),
}

fn lex_scope<'cmd>(
    cmd: &'cmd CmdSpec,
    current_depth: usize,
    global_specs: &NamedSpecs<'cmd>,
    args: &'cmd [OsString],
    frames: &mut [ScopeFrame<'_>],
    allow_builtin_completion: bool,
) -> LexOutcome<'cmd> {
    let mut local_specs = NamedSpecs::default();
    local_specs.collect_local_specs(&cmd.schema);
    let help_short_taken = local_specs.has_short(HELP_SHORT)
        || global_specs.has_short(HELP_SHORT);
    let version_short_taken = local_specs.has_short(VERSION_SHORT)
        || global_specs.has_short(VERSION_SHORT);

    let mut flag_entries: Vec<FlagEntry<'cmd>> = local_specs
        .flags
        .into_iter()
        .map(|spec| FlagEntry {
            spec,
            owner_depth: current_depth,
        })
        .collect();
    let mut opt_entries: Vec<OptEntry<'cmd>> = local_specs
        .options
        .into_iter()
        .map(|spec| OptEntry {
            spec,
            owner_depth: current_depth,
        })
        .collect();

    for &spec in &global_specs.flags {
        flag_entries.push(FlagEntry {
            spec,
            owner_depth: find_global_owner(frames, spec.atom_id),
        });
    }
    for &spec in &global_specs.options {
        opt_entries.push(OptEntry {
            spec,
            owner_depth: find_global_owner(frames, spec.atom_id),
        });
    }

    let has_subcommands = !collect_top_commands(&cmd.schema).is_empty()
        || allow_builtin_completion;
    let mut positional_specs = Vec::new();
    collect_positions(&cmd.schema, false, &mut positional_specs);
    let has_positionals = !positional_specs.is_empty();

    let mut help_requested = false;
    let mut version_requested = false;
    let mut after_dash_dash = false;
    let mut positional_tokens: Vec<(OsString, bool)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut index = 0_usize;

    while let Some(token) = args.get(index) {
        index += 1;

        if after_dash_dash {
            positional_tokens.push((token.clone(), true));
            continue;
        }

        if token == "--" {
            after_dash_dash = true;
            continue;
        }

        if let Some(long_body) = token.as_bytes().strip_prefix(b"--") {
            let (name_bytes, equals_value) = split_at_equals(long_body);
            let Ok(long_name) = std::str::from_utf8(name_bytes) else {
                errors.push(format!(
                    "unknown option `{}`",
                    token.to_string_lossy()
                ));
                continue;
            };

            if long_name == HELP_LONG && equals_value.is_none() {
                help_requested = true;
                continue;
            }
            if cmd.version.is_some()
                && long_name == VERSION_LONG
                && equals_value.is_none()
            {
                version_requested = true;
                continue;
            }

            if let Some(opt_entry) = opt_entries
                .iter()
                .find(|entry| opt_matches_long(entry.spec, long_name))
            {
                let value = match equals_value {
                    Some(value_bytes) => Some(
                        OsStr::from_bytes(value_bytes).to_os_string(),
                    ),
                    None if opt_entry.spec.require_equals => {
                        errors.push(format!(
                            "option `--{long_name}` requires `={}`",
                            opt_entry.spec.metavar
                        ));
                        None
                    }
                    None => take_next_value(
                        args,
                        &mut index,
                        &format!("--{long_name}"),
                        &flag_entries,
                        &opt_entries,
                        &mut errors,
                    ),
                };
                if let Some(raw_value) = value {
                    record_opt_value(
                        frames,
                        opt_entry.owner_depth,
                        opt_entry.spec,
                        raw_value,
                        &mut errors,
                    );
                }
                continue;
            }

            if let Some(flag_entry) = flag_entries
                .iter()
                .find(|entry| flag_matches_long(entry.spec, long_name))
            {
                if equals_value.is_some() {
                    errors.push(format!(
                        "flag `--{long_name}` does not take a value"
                    ));
                    continue;
                }
                record_flag(
                    frames,
                    flag_entry.owner_depth,
                    flag_entry.spec,
                    &mut errors,
                );
                continue;
            }

            let suggestion =
                suggest_long(long_name, &flag_entries, &opt_entries);
            match suggestion {
                Some(hint) => errors.push(format!(
                    "unknown option `--{long_name}`; did you mean `--{hint}`?"
                )),
                None => errors.push(format!("unknown option `--{long_name}`")),
            }
            continue;
        }

        if let Some(short_body) = token.as_bytes().strip_prefix(b"-")
            && !short_body.is_empty()
        {
            if is_unrecognized_negative_number(
                short_body,
                &flag_entries,
                &opt_entries,
            ) {
                positional_tokens.push((token.clone(), false));
                continue;
            }

            let Ok(cluster) = std::str::from_utf8(short_body) else {
                errors.push(format!(
                    "unknown flag `{}`",
                    token.to_string_lossy()
                ));
                continue;
            };

            let mut byte_offset = 0_usize;
            for short_char in cluster.chars() {
                byte_offset += short_char.len_utf8();
                let tail = cluster.get(byte_offset..).unwrap_or("");

                if short_char == HELP_SHORT
                    && !help_short_taken
                    && tail.is_empty()
                {
                    help_requested = true;
                    continue;
                }
                if short_char == VERSION_SHORT
                    && cmd.version.is_some()
                    && !version_short_taken
                    && tail.is_empty()
                {
                    version_requested = true;
                    continue;
                }

                if let Some(opt_entry) = opt_entries.iter().find(|entry| {
                    entry.spec.name.short_char() == Some(short_char)
                }) {
                    let value = if !tail.is_empty() {
                        let stripped =
                            tail.strip_prefix('=').unwrap_or(tail);
                        Some(OsString::from(stripped))
                    } else if opt_entry.spec.require_equals {
                        errors.push(format!(
                            "option `-{short_char}` requires `={}`",
                            opt_entry.spec.metavar
                        ));
                        None
                    } else {
                        take_next_value(
                            args,
                            &mut index,
                            &format!("-{short_char}"),
                            &flag_entries,
                            &opt_entries,
                            &mut errors,
                        )
                    };
                    if let Some(raw_value) = value {
                        record_opt_value(
                            frames,
                            opt_entry.owner_depth,
                            opt_entry.spec,
                            raw_value,
                            &mut errors,
                        );
                    }
                    break;
                }

                if let Some(flag_entry) = flag_entries.iter().find(|entry| {
                    entry.spec.name.short_char() == Some(short_char)
                }) {
                    if let Some(rest) = tail.strip_prefix('=') {
                        errors.push(format!(
                            "flag `-{short_char}` does not take a value (`{rest}`)"
                        ));
                        break;
                    }
                    record_flag(
                        frames,
                        flag_entry.owner_depth,
                        flag_entry.spec,
                        &mut errors,
                    );
                    continue;
                }

                errors.push(format!("unknown flag `-{short_char}`"));
                break;
            }
            continue;
        }

        if positional_tokens.is_empty()
            && has_subcommands
            && let Some(word) = token.to_str()
        {
            if allow_builtin_completion && word == COMPLETION_COMMAND {
                let tail = args.get(index..).unwrap_or(&[]);
                return LexOutcome::EnterBuiltinCompletion(tail);
            }
            if let Some(subcommand) = find_subcommand(&cmd.schema, word) {
                let tail = args.get(index..).unwrap_or(&[]);
                return LexOutcome::EnterSubcommand { subcommand, tail };
            }
            if !has_positionals {
                let hint = suggest_command(
                    word,
                    &cmd.schema,
                    allow_builtin_completion,
                );
                match hint {
                    Some(name) => errors.push(format!(
                        "unknown command `{word}`; did you mean `{name}`?"
                    )),
                    None => errors.push(format!("unknown command `{word}`")),
                }
                continue;
            }
        }

        positional_tokens.push((token.clone(), false));
    }

    LexOutcome::Finished(ScopeLexResult {
        help_requested,
        version_requested,
        positional_tokens,
        errors,
    })
}

fn find_global_owner(frames: &[ScopeFrame<'_>], atom_id: AtomId) -> usize {
    for (depth, frame) in frames.iter().enumerate() {
        let mut global_specs = NamedSpecs::default();
        global_specs.collect_global_specs(&frame.cmd.schema);
        if global_specs.flags.iter().any(|spec| spec.atom_id == atom_id)
            || global_specs.options.iter().any(|spec| spec.atom_id == atom_id)
        {
            return depth;
        }
    }
    0
}

fn split_at_equals(bytes: &[u8]) -> (&[u8], Option<&[u8]>) {
    bytes.iter().position(|&byte| byte == b'=').map_or(
        (bytes, None),
        |equals_index| {
            let name_bytes = bytes.get(..equals_index).unwrap_or(bytes);
            let value_bytes = bytes.get(equals_index + 1..).unwrap_or(&[]);
            (name_bytes, Some(value_bytes))
        },
    )
}

fn is_unrecognized_negative_number(
    short_body: &[u8],
    flag_entries: &[FlagEntry<'_>],
    opt_entries: &[OptEntry<'_>],
) -> bool {
    let Some(first_byte) = short_body.first().copied() else {
        return false;
    };
    let looks_numeric = first_byte.is_ascii_digit() || first_byte == b'.';
    if !looks_numeric {
        return false;
    }
    let short_char = char::from(first_byte);
    !flag_entries
        .iter()
        .any(|entry| entry.spec.name.short_char() == Some(short_char))
        && !opt_entries
            .iter()
            .any(|entry| entry.spec.name.short_char() == Some(short_char))
}

fn take_next_value(
    args: &[OsString],
    index: &mut usize,
    option_label: &str,
    flag_entries: &[FlagEntry<'_>],
    opt_entries: &[OptEntry<'_>],
    errors: &mut Vec<String>,
) -> Option<OsString> {
    let Some(next_token) = args.get(*index) else {
        errors.push(format!("option `{option_label}` requires a value"));
        return None;
    };
    if next_token == "--" {
        errors.push(format!("option `{option_label}` requires a value"));
        return None;
    }
    if next_token.as_bytes().starts_with(b"--") {
        errors.push(format!(
            "option `{option_label}` requires a value, got `{}`",
            next_token.to_string_lossy()
        ));
        return None;
    }
    if let Some(short_body) = next_token.as_bytes().strip_prefix(b"-")
        && let Some(&first_byte) = short_body.first()
        && !is_unrecognized_negative_number(
            short_body,
            flag_entries,
            opt_entries,
        )
    {
        let short_char = char::from(first_byte);
        let is_known = short_char == HELP_SHORT
            || short_char == VERSION_SHORT
            || flag_entries
                .iter()
                .any(|entry| entry.spec.name.short_char() == Some(short_char))
            || opt_entries
                .iter()
                .any(|entry| entry.spec.name.short_char() == Some(short_char));
        if is_known {
            errors.push(format!(
                "option `{option_label}` requires a value, got `{}`",
                next_token.to_string_lossy()
            ));
            return None;
        }
    }
    *index += 1;
    Some(next_token.clone())
}

fn record_flag(
    frames: &mut [ScopeFrame<'_>],
    owner_depth: usize,
    spec: &FlagSpec,
    errors: &mut Vec<String>,
) {
    let Some(frame) = frames.get_mut(owner_depth) else {
        return;
    };
    let count = frame.matches.flags.entry(spec.atom_id).or_insert(0);
    *count += 1;
    if !spec.repeatable && *count > 1 {
        errors.push(format!(
            "flag `{}` cannot be passed more than once",
            spec.name.display_long_or_short()
        ));
    }
}

fn record_opt_value(
    frames: &mut [ScopeFrame<'_>],
    owner_depth: usize,
    spec: &OptSpec,
    raw_value: OsString,
    errors: &mut Vec<String>,
) {
    let Some(frame) = frames.get_mut(owner_depth) else {
        return;
    };
    let values = frame.matches.values.entry(spec.atom_id).or_default();
    let repeatable = matches!(spec.arity, Arity::Many | Arity::Many1);
    if !repeatable && !values.is_empty() {
        errors.push(format!(
            "option `{}` cannot be passed more than once",
            spec.name.display_long_or_short()
        ));
        return;
    }
    values.push(MatchedValue {
        raw: raw_value,
        env_var: None,
    });
}

fn assign_positionals(
    schema: &Schema,
    positional_tokens: &[(OsString, bool)],
    matches: &mut RawMatches,
    errors: &mut Vec<String>,
) {
    let mut positionals = Vec::new();
    collect_positions(schema, false, &mut positionals);

    let has_strict_positionals = positionals
        .iter()
        .any(|entry| entry.spec.strict_mode == StrictMode::AfterDashDash);

    let mut normal_tokens: Vec<OsString> = Vec::new();
    let mut strict_tokens: Vec<OsString> = Vec::new();

    for (raw_value, after_dash_dash) in positional_tokens {
        if *after_dash_dash && has_strict_positionals {
            strict_tokens.push(raw_value.clone());
        } else {
            normal_tokens.push(raw_value.clone());
        }
    }

    let normal_positionals: Vec<PosEntry<'_>> = positionals
        .iter()
        .copied()
        .filter(|entry| entry.spec.strict_mode != StrictMode::AfterDashDash)
        .collect();
    let strict_positionals: Vec<PosEntry<'_>> = positionals
        .iter()
        .copied()
        .filter(|entry| entry.spec.strict_mode == StrictMode::AfterDashDash)
        .collect();

    distribute_positionals(
        &normal_positionals,
        &normal_tokens,
        matches,
        errors,
    );
    distribute_positionals(
        &strict_positionals,
        &strict_tokens,
        matches,
        errors,
    );
}

fn distribute_positionals(
    positionals: &[PosEntry<'_>],
    tokens: &[OsString],
    matches: &mut RawMatches,
    errors: &mut Vec<String>,
) {
    let mut cursor = 0_usize;

    for (index, entry) in positionals.iter().enumerate() {
        let required_after: usize = positionals
            .get(index + 1..)
            .unwrap_or(&[])
            .iter()
            .map(|later| usize::from(positional_min_needed(*later)))
            .sum();
        let remaining = tokens.len().saturating_sub(cursor);

        match entry.spec.arity {
            Arity::Req => {
                if let Some(token) = tokens.get(cursor) {
                    cursor += 1;
                    matches.values.entry(entry.spec.atom_id).or_default().push(
                        MatchedValue {
                            raw: token.clone(),
                            env_var: None,
                        },
                    );
                } else if !entry.inside_optional {
                    errors.push(format!(
                        "missing required argument `<{}>`",
                        entry.spec.metavar
                    ));
                } else {
                    // Optional group handles absence.
                }
            }
            Arity::Opt | Arity::Defaulted => {
                if remaining > required_after
                    && let Some(token) = tokens.get(cursor)
                {
                    cursor += 1;
                    matches.values.entry(entry.spec.atom_id).or_default().push(
                        MatchedValue {
                            raw: token.clone(),
                            env_var: None,
                        },
                    );
                }
            }
            Arity::Many | Arity::Many1 => {
                let take_count = remaining.saturating_sub(required_after);
                if entry.spec.arity == Arity::Many1
                    && take_count == 0
                    && !entry.inside_optional
                {
                    errors.push(format!(
                        "expected at least one `<{}>`",
                        entry.spec.metavar
                    ));
                    continue;
                }
                if take_count > 0 {
                    let slice = tokens
                        .get(cursor..cursor + take_count)
                        .unwrap_or(&[]);
                    let values =
                        matches.values.entry(entry.spec.atom_id).or_default();
                    for token in slice {
                        values.push(MatchedValue {
                            raw: token.clone(),
                            env_var: None,
                        });
                    }
                    cursor += take_count;
                }
            }
        }
    }

    for extra in tokens.get(cursor..).unwrap_or(&[]) {
        errors.push(format!(
            "unexpected argument `{}`",
            extra.to_string_lossy()
        ));
    }
}

fn positional_min_needed(entry: PosEntry<'_>) -> bool {
    !entry.inside_optional
        && matches!(entry.spec.arity, Arity::Req | Arity::Many1)
}

fn resolve_env(
    schema: &Schema,
    matches: &mut RawMatches,
    errors: &mut Vec<String>,
) {
    match schema {
        Schema::Flag(spec) => {
            if matches.flag_count(spec.atom_id) == 0
                && let Some(flag_env) = spec.env
            {
                match flag_env {
                    FlagEnv::Presence(env_var) => {
                        if std::env::var_os(env_var).is_some() {
                            matches.flags.insert(spec.atom_id, 1);
                        }
                    }
                    FlagEnv::BoolValue(env_var) => {
                        if let Some(raw_value) = std::env::var_os(env_var) {
                            match parse_env_bool(&raw_value) {
                                Ok(true) => {
                                    matches.flags.insert(spec.atom_id, 1);
                                }
                                Ok(false) => {}
                                Err(message) => {
                                    errors.push(format!(
                                        "invalid value for environment variable `{env_var}`: {message}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        Schema::Opt(spec) => {
            if matches.values_of(spec.atom_id).is_empty()
                && let Some(env_var) = spec.env
                && let Some(raw_value) = std::env::var_os(env_var)
            {
                matches.values.entry(spec.atom_id).or_default().push(
                    MatchedValue {
                        raw: raw_value,
                        env_var: Some(env_var),
                    },
                );
            }
        }
        Schema::All(items) | Schema::OneOf(items) => {
            for item in items {
                resolve_env(item, matches, errors);
            }
        }
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            resolve_env(inner, matches, errors);
        }
        Schema::Empty | Schema::Pos(_) | Schema::Subcommands(_) => {}
    }
}

fn parse_env_bool(raw_value: &OsStr) -> Result<bool, String> {
    let Some(text) = raw_value.to_str() else {
        return Err("invalid UTF-8".to_owned());
    };
    let normalized = text.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" | "" => Ok(false),
        _ => Err(format!(
            "expected boolean (`1`/`true`/`yes` or `0`/`false`/`no`/empty), got `{text}`"
        )),
    }
}

fn validate_schema(
    schema: &Schema,
    matches: &RawMatches,
    errors: &mut Vec<String>,
) {
    match schema {
        Schema::Empty => {}
        Schema::Flag(spec) => {
            if spec.required && matches.flag_count(spec.atom_id) == 0 {
                errors.push(format!(
                    "missing required flag `{}`",
                    spec.name.display_primary()
                ));
            }
        }
        Schema::Opt(spec) => {
            let value_count = matches.values_of(spec.atom_id).len();
            match (spec.arity, value_count) {
                (Arity::Req, 0) => {
                    errors.push(format!(
                        "missing required option `{}`",
                        spec.name.display_long_or_short()
                    ));
                }
                (Arity::Many1, 0) => {
                    errors.push(format!(
                        "expected at least one `{}`",
                        spec.name.display_long_or_short()
                    ));
                }
                _ => {}
            }
        }
        Schema::Pos(spec) => {
            let value_count = matches.values_of(spec.atom_id).len();
            match (spec.arity, value_count) {
                (Arity::Req, 0) => {
                    errors.push(format!(
                        "missing required argument `<{}>`",
                        spec.metavar
                    ));
                }
                (Arity::Many1, 0) => {
                    errors.push(format!(
                        "expected at least one `<{}>`",
                        spec.metavar
                    ));
                }
                _ => {}
            }
        }
        Schema::All(items) => {
            for item in items {
                validate_schema(item, matches, errors);
            }
        }
        Schema::OneOf(branches) => {
            let matched_branch_indices: Vec<usize> = branches
                .iter()
                .enumerate()
                .filter_map(|(index, branch)| {
                    matches.any_matched(branch).then_some(index)
                })
                .collect();
            match matched_branch_indices.as_slice() {
                [] => {
                    if !branches.iter().any(can_match_empty) {
                        let choices: Vec<String> =
                            branches.iter().map(describe_branch).collect();
                        errors.push(format!(
                            "expected one of: {}",
                            choices.join(", ")
                        ));
                    }
                }
                [index] => {
                    if let Some(branch) = branches.get(*index) {
                        validate_schema(branch, matches, errors);
                    }
                }
                _ => {
                    let branch_names: Vec<String> = matched_branch_indices
                        .iter()
                        .filter_map(|&index| {
                            branches.get(index).map(describe_branch)
                        })
                        .collect();
                    errors.push(format!(
                        "{} cannot be used together",
                        branch_names.join(" and ")
                    ));
                }
            }
        }
        Schema::Subcommands(_) => {
            if matches.subcommand.is_none() {
                errors.push("missing subcommand".to_owned());
            }
        }
        Schema::Group { inner, .. } => {
            validate_schema(inner, matches, errors);
        }
        Schema::Optional(inner) => {
            if matches.any_matched(inner) {
                validate_schema(inner, matches, errors);
            }
        }
    }
}

fn can_match_empty(schema: &Schema) -> bool {
    match schema {
        Schema::Empty | Schema::Optional(_) => true,
        Schema::Flag(spec) => !spec.required,
        Schema::Opt(spec) => {
            matches!(spec.arity, Arity::Opt | Arity::Defaulted | Arity::Many)
        }
        Schema::Pos(spec) => {
            matches!(spec.arity, Arity::Opt | Arity::Defaulted | Arity::Many)
        }
        Schema::All(items) => items.iter().all(can_match_empty),
        Schema::OneOf(items) => items.iter().any(can_match_empty),
        Schema::Group { inner, .. } => can_match_empty(inner),
        Schema::Subcommands(_) => false,
    }
}

fn describe_branch(schema: &Schema) -> String {
    match schema {
        Schema::Flag(spec) => {
            format!("`{}`", spec.name.display_long_or_short())
        }
        Schema::Opt(spec) => {
            format!("`{}`", spec.name.display_long_or_short())
        }
        Schema::Pos(spec) => format!("`<{}>`", spec.metavar),
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            describe_branch(inner)
        }
        Schema::All(items) => items
            .first()
            .map_or_else(|| "group".to_owned(), describe_branch),
        Schema::OneOf(items) => items
            .iter()
            .map(describe_branch)
            .collect::<Vec<_>>()
            .join(" | "),
        Schema::Subcommands(_) => "subcommand".to_owned(),
        Schema::Empty => "default".to_owned(),
    }
}

fn run_builtin_completion<T>(
    root: &Cmd<T>,
    path_prefix: &[String],
    args: &[OsString],
) -> Result<T, EarlyExit>
where
    T: 'static,
{
    let has_subcommands =
        !collect_top_commands(&root.spec_ref().schema).is_empty();
    let completion_command = crate::completion_command(has_subcommands);
    let (shell, subcommand_name) = evaluate_with_prefix(
        &completion_command,
        OsStr::new(COMPLETION_COMMAND),
        args,
        path_prefix,
    )?;

    if let Some(subcommand_name) = subcommand_name {
        let Some(script) =
            root.subcommand_completion_script(&subcommand_name, shell)
        else {
            return Err(EarlyExit::stderr(&format!(
                "unknown subcommand `{subcommand_name}`"
            )));
        };
        return Err(EarlyExit::stdout(script));
    }

    Err(EarlyExit::stdout(root.completion_script(shell)))
}

fn suggest_long(
    input: &str,
    flag_entries: &[FlagEntry<'_>],
    opt_entries: &[OptEntry<'_>],
) -> Option<&'static str> {
    let candidates = flag_entries
        .iter()
        .filter(|entry| !entry.spec.hidden)
        .filter_map(|entry| entry.spec.name.long_name())
        .chain(
            opt_entries
                .iter()
                .filter(|entry| !entry.spec.hidden)
                .filter_map(|entry| entry.spec.name.long_name()),
        );
    best_fuzzy_match(input, candidates)
}

fn suggest_command(
    input: &str,
    schema: &Schema,
    include_completion: bool,
) -> Option<&'static str> {
    let commands = collect_top_commands(schema);
    let completion_candidate =
        include_completion.then_some(COMPLETION_COMMAND).into_iter();
    let candidates = commands
        .into_iter()
        .map(|cmd| cmd.name)
        .chain(completion_candidate);
    best_fuzzy_match(input, candidates)
}

fn best_fuzzy_match(
    input: &str,
    candidates: impl Iterator<Item = &'static str>,
) -> Option<&'static str> {
    const SHORT_INPUT_MAX_LEN: usize = 3;
    const SHORT_INPUT_MAX_DISTANCE: usize = 1;
    const LONG_INPUT_MAX_DISTANCE: usize = 2;

    let max_distance = if input.len() <= SHORT_INPUT_MAX_LEN {
        SHORT_INPUT_MAX_DISTANCE
    } else {
        LONG_INPUT_MAX_DISTANCE
    };
    let mut best_match: Option<(usize, &'static str)> = None;
    for candidate in candidates {
        let distance = levenshtein(input, candidate);
        if distance <= max_distance
            && best_match.is_none_or(|(previous_distance, _)| {
                distance < previous_distance
            })
        {
            best_match = Some((distance, candidate));
        }
    }
    best_match.map(|(_, name)| name)
}

fn levenshtein(left: &str, right: &str) -> usize {
    let right_characters: Vec<char> = right.chars().collect();
    let mut previous_row: Vec<usize> =
        (0..=right_characters.len()).collect();
    let mut current_row = vec![0_usize; right_characters.len() + 1];

    for (left_index, left_char) in left.chars().enumerate() {
        if let Some(first_cell) = current_row.first_mut() {
            *first_cell = left_index + 1;
        }
        for (right_index, &right_char) in
            right_characters.iter().enumerate()
        {
            let substitution_cost = usize::from(left_char != right_char);
            let delete_cost = previous_row
                .get(right_index + 1)
                .copied()
                .unwrap_or(0)
                + 1;
            let insert_cost = current_row
                .get(right_index)
                .copied()
                .unwrap_or(0)
                + 1;
            let replace_cost = previous_row
                .get(right_index)
                .copied()
                .unwrap_or(0)
                + substitution_cost;
            if let Some(cell) = current_row.get_mut(right_index + 1) {
                *cell = delete_cost
                    .min(insert_cost)
                    .min(replace_cost);
            }
        }
        std::mem::swap(&mut previous_row, &mut current_row);
    }
    previous_row.last().copied().unwrap_or(0)
}
