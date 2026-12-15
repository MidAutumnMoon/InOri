use std::ffi::OsStr;
use std::ffi::OsString;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::HELP_LONG;
use crate::HELP_SHORT;
use crate::Shell;
use crate::VERSION_LONG;
use crate::VERSION_SHORT;
use crate::Value as _;
use crate::schema::Arity;
use crate::schema::AtomId;
use crate::schema::COMPLETION_APPLET_METAVAR;
use crate::schema::COMPLETION_SHELL_METAVAR;
use crate::schema::CommandId;
use crate::schema::CommandSpec;
use crate::schema::DashDashMode;
use crate::schema::FlagEnv;
use crate::schema::FlagSpec;
use crate::schema::MatchedValue;
use crate::schema::OptionSpec;
use crate::schema::PositionalSpec;
use crate::schema::ROOT_SCOPE_DEPTH;
use crate::schema::RawMatches;
use crate::schema::Schema;
use crate::schema::ScopeSpecs;

#[derive(Clone, Copy)]
enum EarlyRequest<'command> {
    Help {
        depth: usize,
    },
    Version {
        name: &'command str,
        version: &'command str,
    },
}

struct ScopeFrame<'command> {
    command: &'command CommandSpec,
    matches: RawMatches,
}

#[derive(Clone)]
struct PositionalToken {
    raw: OsString,
    after_dash_dash: bool,
}

struct WalkState<'command> {
    frames: Vec<ScopeFrame<'command>>,
    skip_root_in_help_path: bool,
    positional_tokens: Vec<PositionalToken>,
    after_dash_dash: bool,
    pending_option: Option<&'command OptionSpec>,
    early_request: Option<EarlyRequest<'command>>,
    errors: Vec<String>,
    unknown_multicall: Option<OsString>,
    last_scope_args_empty: bool,
    current_specs: ScopeSpecs<'command>,
}

impl<'command> WalkState<'command> {
    fn record_early_request(&mut self, request: EarlyRequest<'command>) {
        if self.early_request.is_none() {
            self.early_request = Some(request);
        }
    }

    fn record_flag(&mut self, owner_depth: usize, spec: &FlagSpec) {
        let Some(frame) = self.frames.get_mut(owner_depth) else {
            return;
        };
        let count = frame.matches.flags.entry(spec.atom_id).or_insert(0);
        *count += 1;
        if !spec.repeatable && *count > 1 {
            self.errors.push(format!(
                "flag `{}` cannot be passed more than once",
                spec.name.display_long_or_short()
            ));
        }
    }

    fn record_option_value(
        &mut self,
        owner_depth: usize,
        spec: &OptionSpec,
        raw_value: OsString,
    ) {
        let Some(frame) = self.frames.get_mut(owner_depth) else {
            return;
        };
        let values =
            frame.matches.values.entry(spec.value.atom_id).or_default();
        if !spec.value.arity.is_repeatable() && !values.is_empty() {
            self.errors.push(format!(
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

    fn help_outcome(
        &self,
        depth: usize,
    ) -> Result<ParseOutcome<'command>, Vec<String>> {
        let Some(frame) = self.frames.get(depth) else {
            return Err(vec!["internal scope error".to_owned()]);
        };
        let path = self
            .frames
            .iter()
            .take(depth + 1)
            .skip(usize::from(self.skip_root_in_help_path))
            .map(|entry| entry.command.name)
            .collect();
        let globals = ScopeSpecs::globals_from(
            self.frames.iter().take(depth).map(|entry| entry.command),
        );
        Ok(ParseOutcome::Help {
            path,
            command: frame.command,
            is_root: depth == ROOT_SCOPE_DEPTH,
            globals,
        })
    }
}

pub enum ParseOutcome<'command> {
    Matched(RawMatches),
    Help {
        path: Vec<&'command str>,
        command: &'command CommandSpec,
        is_root: bool,
        globals: ScopeSpecs<'command>,
    },
    Version {
        name: &'command str,
        version: &'command str,
    },
    Completion {
        shell: Shell,
        applet: Option<String>,
    },
}

pub enum CompletionTarget<'command> {
    OptionValue(&'command OptionSpec),
    FlagOrOption {
        command: &'command CommandSpec,
        specs: ScopeSpecs<'command>,
    },
    Argument {
        commands: Vec<&'command CommandSpec>,
        positional: Option<&'command PositionalSpec>,
    },
}

pub fn completion_target<'command>(
    root: &'command CommandSpec,
    completion_spec: Option<&'command CommandSpec>,
    argv0: &OsStr,
    preceding_words: &[OsString],
    cursor: &str,
) -> Option<CompletionTarget<'command>> {
    let state = walk_tokens(root, completion_spec, argv0, preceding_words);
    if state.unknown_multicall.is_some() {
        return None;
    }
    if let Some(option) = state.pending_option {
        return Some(CompletionTarget::OptionValue(option));
    }
    let current_frame = state.frames.last()?;
    if !state.after_dash_dash && cursor.starts_with('-') {
        return Some(CompletionTarget::FlagOrOption {
            command: current_frame.command,
            specs: state.current_specs,
        });
    }
    let commands =
        if !state.after_dash_dash && state.positional_tokens.is_empty() {
            state.current_specs.commands
        } else {
            Vec::new()
        };
    let positional = active_positional_slot(
        &current_frame.command.schema,
        &current_frame.matches,
        &state.positional_tokens,
        state.after_dash_dash,
    );
    Some(CompletionTarget::Argument {
        commands,
        positional,
    })
}

struct ScopeCursor<'command, 'args> {
    args: &'args [OsString],
    index: usize,
    depth: usize,
    command: &'command CommandSpec,
    specs: ScopeSpecs<'command>,
    help_short_taken: bool,
    version_short_taken: bool,
}

impl<'command, 'args> ScopeCursor<'command, 'args> {
    fn new(
        args: &'args [OsString],
        depth: usize,
        command: &'command CommandSpec,
        specs: ScopeSpecs<'command>,
    ) -> Self {
        let help_short_taken = specs.has_short(HELP_SHORT);
        let version_short_taken = specs.has_short(VERSION_SHORT);
        Self {
            args,
            index: 0,
            depth,
            command,
            specs,
            help_short_taken,
            version_short_taken,
        }
    }

    fn walk(
        &mut self,
        state: &mut WalkState<'command>,
    ) -> Option<(&'command CommandSpec, &'args [OsString])> {
        let has_subcommands = !self.specs.commands.is_empty();
        let has_positionals = self.command.schema.has_positionals();

        while let Some(token) = self.args.get(self.index) {
            self.index += 1;

            if state.after_dash_dash {
                state.positional_tokens.push(PositionalToken {
                    raw: token.clone(),
                    after_dash_dash: true,
                });
                continue;
            }
            if token == "--" {
                state.after_dash_dash = true;
                continue;
            }
            if let Some(long_body) = token.as_bytes().strip_prefix(b"--") {
                self.walk_long(token, long_body, state);
                continue;
            }
            if let Some(short_body) = token.as_bytes().strip_prefix(b"-")
                && !short_body.is_empty()
            {
                self.walk_short(token, short_body, state);
                continue;
            }
            if state.positional_tokens.is_empty()
                && has_subcommands
                && let Some(word) = token.to_str()
            {
                if let Some(subcommand) = self.specs.find_command(word) {
                    let tail = self.args.get(self.index..).unwrap_or(&[]);
                    return Some((subcommand, tail));
                }
                if !has_positionals {
                    match suggest_command(word, &self.specs) {
                        Some(name) => state.errors.push(format!(
                            "unknown command `{word}`; did you mean `{name}`?"
                        )),
                        None => state
                            .errors
                            .push(format!("unknown command `{word}`")),
                    }
                    continue;
                }
            }

            state.positional_tokens.push(PositionalToken {
                raw: token.clone(),
                after_dash_dash: false,
            });
        }

        None
    }

    fn walk_long(
        &mut self,
        token: &OsStr,
        long_body: &[u8],
        state: &mut WalkState<'command>,
    ) {
        let (name_bytes, equals_value) = split_at_equals(long_body);
        let Ok(long_name) = std::str::from_utf8(name_bytes) else {
            state.errors.push(format!(
                "unknown option `{}`",
                token.to_string_lossy()
            ));
            return;
        };

        if long_name == HELP_LONG && equals_value.is_none() {
            state.record_early_request(EarlyRequest::Help {
                depth: self.depth,
            });
            return;
        }
        if let Some(version) = self.command.version
            && long_name == VERSION_LONG
            && equals_value.is_none()
        {
            state.record_early_request(EarlyRequest::Version {
                name: self.command.name,
                version,
            });
            return;
        }

        if let Some(option_entry) = self.specs.find_option_long(long_name)
        {
            let value = match equals_value {
                Some(value_bytes) => {
                    Some(OsStr::from_bytes(value_bytes).to_os_string())
                }
                None if option_entry.spec.require_equals => {
                    state.errors.push(format!(
                        "option `--{long_name}` requires `={}`",
                        option_entry.spec.value.metavar
                    ));
                    None
                }
                None => self.take_next_value(
                    &format!("--{long_name}"),
                    option_entry.spec,
                    state,
                ),
            };
            if let Some(raw_value) = value {
                state.record_option_value(
                    option_entry.owner_depth,
                    option_entry.spec,
                    raw_value,
                );
            }
            return;
        }

        if let Some(flag_entry) = self.specs.find_flag_long(long_name) {
            if equals_value.is_some() {
                state.errors.push(format!(
                    "flag `--{long_name}` does not take a value"
                ));
                return;
            }
            state.record_flag(flag_entry.owner_depth, flag_entry.spec);
            return;
        }

        match suggest_long(long_name, &self.specs) {
            Some(hint) => state.errors.push(format!(
                "unknown option `--{long_name}`; did you mean `--{hint}`?"
            )),
            None => state
                .errors
                .push(format!("unknown option `--{long_name}`")),
        }
    }

    fn walk_short(
        &mut self,
        token: &OsStr,
        short_body: &[u8],
        state: &mut WalkState<'command>,
    ) {
        if is_unrecognized_negative_number(short_body, &self.specs) {
            state.positional_tokens.push(PositionalToken {
                raw: token.to_os_string(),
                after_dash_dash: false,
            });
            return;
        }

        let Ok(cluster) = std::str::from_utf8(short_body) else {
            state.errors.push(format!(
                "unknown flag `{}`",
                token.to_string_lossy()
            ));
            return;
        };

        let mut byte_offset = 0_usize;
        for short_char in cluster.chars() {
            byte_offset += short_char.len_utf8();
            let tail = cluster.get(byte_offset..).unwrap_or("");

            if short_char == HELP_SHORT
                && !self.help_short_taken
                && tail.is_empty()
            {
                state.record_early_request(EarlyRequest::Help {
                    depth: self.depth,
                });
                continue;
            }
            if short_char == VERSION_SHORT
                && let Some(version) = self.command.version
                && !self.version_short_taken
                && tail.is_empty()
            {
                state.record_early_request(EarlyRequest::Version {
                    name: self.command.name,
                    version,
                });
                continue;
            }

            if let Some(option_entry) =
                self.specs.find_option_short(short_char)
            {
                let value = if !tail.is_empty() {
                    let stripped = tail.strip_prefix('=').unwrap_or(tail);
                    Some(OsString::from(stripped))
                } else if option_entry.spec.require_equals {
                    state.errors.push(format!(
                        "option `-{short_char}` requires `={}`",
                        option_entry.spec.value.metavar
                    ));
                    None
                } else {
                    self.take_next_value(
                        &format!("-{short_char}"),
                        option_entry.spec,
                        state,
                    )
                };
                if let Some(raw_value) = value {
                    state.record_option_value(
                        option_entry.owner_depth,
                        option_entry.spec,
                        raw_value,
                    );
                }
                break;
            }

            if let Some(flag_entry) =
                self.specs.find_flag_short(short_char)
            {
                if let Some(rest) = tail.strip_prefix('=') {
                    state.errors.push(format!(
                        "flag `-{short_char}` does not take a value (`{rest}`)"
                    ));
                    break;
                }
                state.record_flag(flag_entry.owner_depth, flag_entry.spec);
                continue;
            }

            state.errors.push(format!("unknown flag `-{short_char}`"));
            break;
        }
    }

    fn take_next_value(
        &mut self,
        option_label: &str,
        option_spec: &'command OptionSpec,
        state: &mut WalkState<'command>,
    ) -> Option<OsString> {
        let Some(next_token) = self.args.get(self.index) else {
            state.pending_option = Some(option_spec);
            state
                .errors
                .push(format!("option `{option_label}` requires a value"));
            return None;
        };
        if next_token == "--" {
            state
                .errors
                .push(format!("option `{option_label}` requires a value"));
            return None;
        }
        if next_token.as_bytes().starts_with(b"--") {
            state.errors.push(format!(
                "option `{option_label}` requires a value, got `{}`",
                next_token.to_string_lossy()
            ));
            return None;
        }
        if let Some(short_body) = next_token.as_bytes().strip_prefix(b"-")
            && let Some(&first_byte) = short_body.first()
            && !is_unrecognized_negative_number(short_body, &self.specs)
        {
            let short_char = char::from(first_byte);
            let is_known = (!self.help_short_taken
                && short_char == HELP_SHORT)
                || (self.command.version.is_some()
                    && !self.version_short_taken
                    && short_char == VERSION_SHORT)
                || self.specs.has_short(short_char);
            if is_known {
                state.errors.push(format!(
                    "option `{option_label}` requires a value, got `{}`",
                    next_token.to_string_lossy()
                ));
                return None;
            }
        }
        self.index += 1;
        Some(next_token.clone())
    }
}

fn walk_tokens<'command>(
    root: &'command CommandSpec,
    completion_spec: Option<&'command CommandSpec>,
    argv0: &OsStr,
    args: &[OsString],
) -> WalkState<'command> {
    let mut state = WalkState {
        frames: vec![ScopeFrame {
            command: root,
            matches: RawMatches::default(),
        }],
        skip_root_in_help_path: false,
        positional_tokens: Vec::new(),
        after_dash_dash: false,
        pending_option: None,
        early_request: None,
        errors: Vec::new(),
        unknown_multicall: None,
        last_scope_args_empty: false,
        current_specs: ScopeSpecs::default(),
    };

    if root.multicall
        && let Some(invoked_name) = Path::new(argv0).file_name()
        && invoked_name != OsStr::new(root.name)
    {
        let matched = invoked_name.to_str().and_then(|name| {
            if let Some(completion) = completion_spec
                && completion.name == name
            {
                return Some(completion);
            }
            root.schema
                .top_commands()
                .into_iter()
                .find(|command| command.name == name)
        });
        let Some(subcommand) = matched else {
            state.unknown_multicall = Some(invoked_name.to_os_string());
            return state;
        };
        state.frames.push(ScopeFrame {
            command: subcommand,
            matches: RawMatches::default(),
        });
        state.skip_root_in_help_path = true;
    }

    let mut remaining_args = args;

    loop {
        let current_depth = state.frames.len() - 1;
        let Some(current_command) =
            state.frames.get(current_depth).map(|frame| frame.command)
        else {
            state.errors.push("internal scope error".to_owned());
            return state;
        };

        let specs = ScopeSpecs::for_scope(
            current_command,
            current_depth,
            state
                .frames
                .iter()
                .take(current_depth)
                .map(|frame| frame.command),
            completion_spec,
        );
        let mut cursor = ScopeCursor::new(
            remaining_args,
            current_depth,
            current_command,
            specs,
        );
        if let Some((subcommand, tail)) = cursor.walk(&mut state) {
            state.frames.push(ScopeFrame {
                command: subcommand,
                matches: RawMatches::default(),
            });
            remaining_args = tail;
            continue;
        }

        state.last_scope_args_empty = remaining_args.is_empty();
        state.current_specs = cursor.specs;
        break;
    }

    state
}

pub fn parse_raw<'command>(
    root: &'command CommandSpec,
    completion_spec: Option<&'command CommandSpec>,
    argv0: &OsStr,
    args: &[OsString],
) -> Result<ParseOutcome<'command>, Vec<String>> {
    let mut state = walk_tokens(root, completion_spec, argv0, args);

    if let Some(unknown) = state.unknown_multicall {
        return Err(vec![format!(
            "unknown command `{}`",
            unknown.to_string_lossy()
        )]);
    }

    if let Some(request) = state.early_request {
        return match request {
            EarlyRequest::Help { depth } => state.help_outcome(depth),
            EarlyRequest::Version { name, version } => {
                Ok(ParseOutcome::Version { name, version })
            }
        };
    }

    let Some(last_depth) = state.frames.len().checked_sub(1) else {
        return Err(vec!["internal scope stack empty".to_owned()]);
    };
    if state.last_scope_args_empty
        && let Some(last_frame) = state.frames.get(last_depth)
        && last_frame.command.help_if_empty
    {
        return state.help_outcome(last_depth);
    }

    if let Some(last_frame) = state.frames.get_mut(last_depth) {
        assign_positionals(
            &last_frame.command.schema,
            &state.positional_tokens,
            &mut last_frame.matches,
            &mut state.errors,
        );
    }

    if !state.errors.is_empty() {
        return Err(state.errors);
    }

    let mut env_errors = Vec::new();
    for frame in &mut state.frames {
        resolve_env(
            &frame.command.schema,
            &mut frame.matches,
            &mut env_errors,
        );
    }
    if !env_errors.is_empty() {
        return Err(env_errors);
    }

    if let Some(last_frame) = state.frames.last()
        && last_frame.command.command_id == CommandId::COMPLETION
    {
        return extract_builtin_completion(&last_frame.matches);
    }

    while let Some(frame) = state.frames.pop() {
        if let Some(parent) = state.frames.last_mut() {
            let child_command_id = frame.command.command_id;
            parent.matches.subcommand =
                Some((child_command_id, Box::new(frame.matches)));
        } else {
            return Ok(ParseOutcome::Matched(frame.matches));
        }
    }

    Err(vec!["internal scope stack empty".to_owned()])
}

fn extract_builtin_completion<'command>(
    matches: &RawMatches,
) -> Result<ParseOutcome<'command>, Vec<String>> {
    let Some(shell_match) =
        matches.values_of(AtomId::COMPLETION_SHELL).last()
    else {
        return Err(vec![format!(
            "missing required argument `<{COMPLETION_SHELL_METAVAR}>`"
        )]);
    };
    let shell = Shell::parse(&shell_match.raw).map_err(|reason| {
            vec![format!(
                "invalid value `{}` for <{COMPLETION_SHELL_METAVAR}>: {reason}",
                shell_match.raw.to_string_lossy()
            )]
        })?;
    let applet = match matches.values_of(AtomId::COMPLETION_APPLET).last()
    {
        Some(applet_match) => {
            let Some(text) = applet_match.raw.to_str() else {
                return Err(vec![format!(
                    "invalid value `{}` for <{COMPLETION_APPLET_METAVAR}>: invalid UTF-8",
                    applet_match.raw.to_string_lossy()
                )]);
            };
            Some(text.to_owned())
        }
        None => None,
    };
    Ok(ParseOutcome::Completion { shell, applet })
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
    scope_specs: &ScopeSpecs<'_>,
) -> bool {
    let Some(first_byte) = short_body.first().copied() else {
        return false;
    };
    let looks_numeric = first_byte.is_ascii_digit() || first_byte == b'.';
    if !looks_numeric {
        return false;
    }
    !scope_specs.has_short(char::from(first_byte))
}

#[derive(Clone, Copy)]
struct PositionalEntry<'command> {
    spec: &'command PositionalSpec,
    inside_optional: bool,
}

fn collect_active_positionals<'command>(
    schema: &'command Schema,
    matches: &RawMatches,
    has_tokens: bool,
    inside_optional: bool,
    entries: &mut Vec<PositionalEntry<'command>>,
) {
    match schema {
        Schema::Positional(spec) => entries.push(PositionalEntry {
            spec,
            inside_optional,
        }),
        Schema::All(items) => {
            for item in items {
                collect_active_positionals(
                    item,
                    matches,
                    has_tokens,
                    inside_optional,
                    entries,
                );
            }
        }
        Schema::OneOf(branches) => {
            let matched_branches: Vec<&Schema> = branches
                .iter()
                .filter(|branch| branch.any_matched(matches))
                .collect();
            let chosen_branch = match matched_branches.as_slice() {
                [single] => Some(*single),
                [] if has_tokens => {
                    branches.iter().find(|branch| branch.has_positionals())
                }
                _ if has_tokens => matched_branches
                    .into_iter()
                    .find(|branch| branch.has_positionals()),
                _ => None,
            };
            if let Some(branch) = chosen_branch {
                collect_active_positionals(
                    branch, matches, has_tokens, true, entries,
                );
            }
        }
        Schema::Group { inner, .. } => {
            collect_active_positionals(
                inner,
                matches,
                has_tokens,
                inside_optional,
                entries,
            );
        }
        Schema::Optional(inner) => {
            collect_active_positionals(
                inner, matches, has_tokens, true, entries,
            );
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Option(_)
        | Schema::Subcommands(_) => {}
    }
}

fn is_required_positional(entry: PositionalEntry<'_>) -> bool {
    !entry.inside_optional && entry.spec.value.arity.is_required()
}

fn positional_take_count(
    entry: PositionalEntry<'_>,
    remaining: usize,
    required_after: usize,
) -> usize {
    let available = remaining.saturating_sub(required_after);
    match entry.spec.value.arity {
        Arity::Required if !entry.inside_optional => {
            usize::from(remaining > 0)
        }
        Arity::Required | Arity::Optional | Arity::Defaulted => {
            usize::from(available > 0)
        }
        Arity::ZeroOrMore | Arity::OneOrMore => available,
    }
}

fn distribute_range<'command>(
    entries: &[PositionalEntry<'command>],
    tokens: &[PositionalToken],
    range: Range<usize>,
    on_assign: &mut impl FnMut(usize, &'command PositionalSpec, &OsString),
    on_unexpected: &mut impl FnMut(&OsString),
) {
    let mut cursor = range.start;
    for (entry_index, &entry) in entries.iter().enumerate() {
        let required_after = entries
            .get(entry_index + 1..)
            .unwrap_or(&[])
            .iter()
            .filter(|&&later| is_required_positional(later))
            .count();
        let remaining = range.end.saturating_sub(cursor);
        let token_count =
            positional_take_count(entry, remaining, required_after);
        for token_index in cursor..cursor + token_count {
            if let Some(token) = tokens.get(token_index) {
                on_assign(token_index, entry.spec, &token.raw);
            }
        }
        cursor += token_count;
    }
    for token_index in cursor..range.end {
        if let Some(token) = tokens.get(token_index) {
            on_unexpected(&token.raw);
        }
    }
}

fn distribute_positional_tokens<'command>(
    positionals: &[PositionalEntry<'command>],
    tokens: &[PositionalToken],
    mut on_assign: impl FnMut(usize, &'command PositionalSpec, &OsString),
    mut on_unexpected: impl FnMut(&OsString),
) {
    // `walk_tokens` emits `!after_dash_dash` before `after_dash_dash`.
    let dash_dash_split =
        tokens.partition_point(|token| !token.after_dash_dash);
    let has_after_dash_dash = positionals.iter().any(|entry| {
        entry.spec.dash_dash_mode == DashDashMode::AfterDashDash
    });

    if has_after_dash_dash {
        let before_dash_dash_entries: Vec<PositionalEntry<'command>> =
            positionals
                .iter()
                .copied()
                .filter(|entry| {
                    entry.spec.dash_dash_mode
                        != DashDashMode::AfterDashDash
                })
                .collect();
        let after_dash_dash_entries: Vec<PositionalEntry<'command>> =
            positionals
                .iter()
                .copied()
                .filter(|entry| {
                    entry.spec.dash_dash_mode
                        == DashDashMode::AfterDashDash
                })
                .collect();
        distribute_range(
            &before_dash_dash_entries,
            tokens,
            0..dash_dash_split,
            &mut on_assign,
            &mut on_unexpected,
        );
        distribute_range(
            &after_dash_dash_entries,
            tokens,
            dash_dash_split..tokens.len(),
            &mut on_assign,
            &mut on_unexpected,
        );
        return;
    }

    let has_before_dash_dash = positionals.iter().any(|entry| {
        entry.spec.dash_dash_mode == DashDashMode::BeforeDashDash
    });
    if !has_before_dash_dash {
        distribute_range(
            positionals,
            tokens,
            0..tokens.len(),
            &mut on_assign,
            &mut on_unexpected,
        );
        return;
    }

    let mut before_cursor = 0_usize;
    let mut after_cursor = dash_dash_split;

    for (entry_index, &entry) in positionals.iter().enumerate() {
        let mut required_before = 0_usize;
        let mut required_any = 0_usize;
        for &later in positionals.get(entry_index + 1..).unwrap_or(&[]) {
            if !is_required_positional(later) {
                continue;
            }
            match later.spec.dash_dash_mode {
                DashDashMode::BeforeDashDash => required_before += 1,
                DashDashMode::Any => required_any += 1,
                DashDashMode::AfterDashDash => {}
            }
        }

        let before_remaining =
            dash_dash_split.saturating_sub(before_cursor);
        let after_remaining = tokens.len().saturating_sub(after_cursor);

        if entry.spec.dash_dash_mode == DashDashMode::BeforeDashDash {
            let required_any_overflow =
                required_any.saturating_sub(after_remaining);
            let token_count = positional_take_count(
                entry,
                before_remaining,
                required_before + required_any_overflow,
            );
            for token_index in before_cursor..before_cursor + token_count {
                if let Some(token) = tokens.get(token_index) {
                    on_assign(token_index, entry.spec, &token.raw);
                }
            }
            before_cursor += token_count;
        } else {
            let is_unconditional_required = !entry.inside_optional
                && entry.spec.value.arity == Arity::Required;
            let desired_count = positional_take_count(
                entry,
                before_remaining + after_remaining,
                required_before + required_any,
            );
            let max_before = if is_unconditional_required {
                before_remaining
            } else {
                before_remaining.saturating_sub(required_before)
            };
            let take_before = desired_count.min(max_before);
            let take_after =
                (desired_count - take_before).min(after_remaining);

            for token_index in before_cursor..before_cursor + take_before {
                if let Some(token) = tokens.get(token_index) {
                    on_assign(token_index, entry.spec, &token.raw);
                }
            }
            before_cursor += take_before;

            for token_index in after_cursor..after_cursor + take_after {
                if let Some(token) = tokens.get(token_index) {
                    on_assign(token_index, entry.spec, &token.raw);
                }
            }
            after_cursor += take_after;
        }
    }

    for token_index in
        (before_cursor..dash_dash_split).chain(after_cursor..tokens.len())
    {
        if let Some(token) = tokens.get(token_index) {
            on_unexpected(&token.raw);
        }
    }
}

fn assign_positionals(
    schema: &Schema,
    positional_tokens: &[PositionalToken],
    matches: &mut RawMatches,
    errors: &mut Vec<String>,
) {
    let mut positionals = Vec::new();
    collect_active_positionals(
        schema,
        matches,
        !positional_tokens.is_empty(),
        false,
        &mut positionals,
    );
    distribute_positional_tokens(
        &positionals,
        positional_tokens,
        |_, spec, raw| {
            matches.values.entry(spec.value.atom_id).or_default().push(
                MatchedValue {
                    raw: raw.clone(),
                    env_var: None,
                },
            );
        },
        |extra| {
            errors.push(format!(
                "unexpected argument `{}`",
                extra.to_string_lossy()
            ));
        },
    );
}

fn active_positional_slot<'command>(
    schema: &'command Schema,
    matches: &RawMatches,
    tokens: &[PositionalToken],
    cursor_after_dash_dash: bool,
) -> Option<&'command PositionalSpec> {
    let mut tokens_with_cursor = Vec::with_capacity(tokens.len() + 1);
    tokens_with_cursor.extend(tokens.iter().cloned());
    let cursor_index = tokens_with_cursor.len();
    tokens_with_cursor.push(PositionalToken {
        raw: OsString::new(),
        after_dash_dash: cursor_after_dash_dash,
    });

    let mut positionals = Vec::new();
    collect_active_positionals(
        schema,
        matches,
        true,
        false,
        &mut positionals,
    );

    let mut slot: Option<&'command PositionalSpec> = None;
    distribute_positional_tokens(
        &positionals,
        &tokens_with_cursor,
        |token_index, spec, _| {
            if token_index == cursor_index {
                slot = Some(spec);
            }
        },
        |_| {},
    );
    slot
}

fn resolve_env(
    schema: &Schema,
    matches: &mut RawMatches,
    errors: &mut Vec<String>,
) {
    let local_specs = ScopeSpecs::for_local(schema);
    for entry in local_specs.flags {
        let spec = entry.spec;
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
    for entry in local_specs.options {
        let spec = entry.spec;
        if matches.values_of(spec.value.atom_id).is_empty()
            && let Some(env_var) = spec.env
            && let Some(raw_value) = std::env::var_os(env_var)
        {
            matches.values.entry(spec.value.atom_id).or_default().push(
                MatchedValue {
                    raw: raw_value,
                    env_var: Some(env_var),
                },
            );
        }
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

fn suggest_long(
    input: &str,
    scope_specs: &ScopeSpecs<'_>,
) -> Option<&'static str> {
    let candidates = scope_specs
        .flags
        .iter()
        .filter(|entry| !entry.spec.hidden)
        .filter_map(|entry| entry.spec.name.long_name())
        .chain(
            scope_specs
                .options
                .iter()
                .filter(|entry| !entry.spec.value.hidden)
                .filter_map(|entry| entry.spec.name.long_name()),
        );
    best_fuzzy_match(input, candidates)
}

fn suggest_command(
    input: &str,
    scope_specs: &ScopeSpecs<'_>,
) -> Option<&'static str> {
    let candidates =
        scope_specs.commands.iter().map(|command| command.name);
    best_fuzzy_match(input, candidates)
}

fn best_fuzzy_match(
    input: &str,
    candidates: impl Iterator<Item = &'static str>,
) -> Option<&'static str> {
    const SHORT_INPUT_MAX_LENGTH: usize = 3;
    const SHORT_INPUT_MAX_DISTANCE: usize = 1;
    const LONG_INPUT_MAX_DISTANCE: usize = 2;

    let max_distance = if input.len() <= SHORT_INPUT_MAX_LENGTH {
        SHORT_INPUT_MAX_DISTANCE
    } else {
        LONG_INPUT_MAX_DISTANCE
    };
    let mut best_match: Option<(usize, &'static str)> = None;
    for candidate in candidates {
        let distance = strsim::levenshtein(input, candidate);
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
