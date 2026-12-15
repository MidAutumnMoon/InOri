use std::ffi::OsStr;
use std::ffi::OsString;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::HELP_LONG;
use crate::HELP_SHORT;
use crate::VERSION_LONG;
use crate::VERSION_SHORT;
use crate::schema::Arity;
use crate::schema::CommandSpec;
use crate::schema::DashDashMode;
use crate::schema::FlagEnv;
use crate::schema::FlagSpec;
use crate::schema::MatchedValue;
use crate::schema::OptionSpec;
use crate::schema::PositionalSpec;
use crate::schema::ROOT_SCOPE_DEPTH;
use crate::schema::RawMatches;
use crate::schema::ResolvedScope;
use crate::schema::Schema;
use crate::schema::ScopeSpecs;
use crate::schema::Scoped;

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

struct ScopeStack<'command> {
    root: ScopeFrame<'command>,
    nested: Vec<ScopeFrame<'command>>,
    skip_root_in_path: bool,
}

impl<'command> ScopeStack<'command> {
    fn new(root: &'command CommandSpec) -> Self {
        Self {
            root: ScopeFrame {
                command: root,
                matches: RawMatches::default(),
            },
            nested: Vec::new(),
            skip_root_in_path: false,
        }
    }

    fn depth(&self) -> usize {
        self.nested.len()
    }

    fn current(&self) -> &ScopeFrame<'command> {
        self.nested.last().unwrap_or(&self.root)
    }

    fn current_mut(&mut self) -> &mut ScopeFrame<'command> {
        self.nested.last_mut().unwrap_or(&mut self.root)
    }

    fn frame_mut(
        &mut self,
        depth: usize,
    ) -> Option<&mut ScopeFrame<'command>> {
        if depth == ROOT_SCOPE_DEPTH {
            Some(&mut self.root)
        } else {
            self.nested.get_mut(depth - 1)
        }
    }

    fn push(&mut self, command: &'command CommandSpec) {
        self.nested.push(ScopeFrame {
            command,
            matches: RawMatches::default(),
        });
    }

    fn ancestors(
        &self,
        depth: usize,
    ) -> impl Iterator<Item = &'command CommandSpec> {
        depth.checked_sub(1).into_iter().flat_map(
            |nested_ancestor_count| {
                std::iter::once(self.root.command).chain(
                    self.nested
                        .iter()
                        .take(nested_ancestor_count)
                        .map(|frame| frame.command),
                )
            },
        )
    }

    fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = &mut ScopeFrame<'command>> {
        std::iter::once(&mut self.root).chain(self.nested.iter_mut())
    }

    fn current_scope(&self) -> ResolvedScope<'command> {
        self.resolved_scope(self.depth())
    }

    fn resolved_scope(&self, depth: usize) -> ResolvedScope<'command> {
        let frame = if depth == ROOT_SCOPE_DEPTH {
            &self.root
        } else {
            self.nested.get(depth - 1).unwrap_or(&self.root)
        };
        let skip_root = self.skip_root_in_path && depth > ROOT_SCOPE_DEPTH;
        let path = std::iter::once(&self.root)
            .chain(self.nested.iter())
            .take(depth + 1)
            .skip(usize::from(skip_root))
            .map(|scope_frame| scope_frame.command.name)
            .collect();
        let globals = ScopeSpecs::globals_from(self.ancestors(depth));
        ResolvedScope {
            path,
            command: frame.command,
            is_root: depth == ROOT_SCOPE_DEPTH,
            globals,
        }
    }

    fn into_matches_and_scope(
        mut self,
    ) -> (RawMatches, ResolvedScope<'command>) {
        let scope = self.current_scope();
        while let Some(frame) = self.nested.pop() {
            let child_command_id = frame.command.command_id;
            self.current_mut().matches.subcommand =
                Some((child_command_id, Box::new(frame.matches)));
        }
        (self.root.matches, scope)
    }
}

#[derive(Clone, Copy)]
enum WalkOutcome<'command> {
    Completed,
    PendingOption(&'command OptionSpec),
    UnknownCommand,
}

struct WalkState<'command> {
    scopes: ScopeStack<'command>,
    positional_tokens: Vec<PositionalToken>,
    after_dash_dash: bool,
    early_request: Option<EarlyRequest<'command>>,
    errors: Vec<String>,
    outcome: WalkOutcome<'command>,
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
        let Some(frame) = self.scopes.frame_mut(owner_depth) else {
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
        let Some(frame) = self.scopes.frame_mut(owner_depth) else {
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
}

pub enum ParseOutcome<'command> {
    Matched {
        matches: RawMatches,
        scope: ResolvedScope<'command>,
    },
    Help(ResolvedScope<'command>),
    Version {
        name: &'command str,
        version: &'command str,
    },
}

pub struct ParseFailure<'command> {
    pub scope: Option<Box<ResolvedScope<'command>>>,
    pub errors: Vec<String>,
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
    let initial_applet =
        match resolve_multicall(root, completion_spec, argv0) {
            MulticallRoute::Root => None,
            MulticallRoute::Applet(applet) => Some(applet),
            MulticallRoute::Unknown(_) => return None,
        };
    let state = walk_tokens(
        root,
        completion_spec,
        initial_applet,
        preceding_words,
    );
    match state.outcome {
        WalkOutcome::UnknownCommand => return None,
        WalkOutcome::PendingOption(option) => {
            return Some(CompletionTarget::OptionValue(option));
        }
        WalkOutcome::Completed => {}
    }
    let current_frame = state.scopes.current();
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
            if state.positional_tokens.is_empty() && has_subcommands {
                if let Some(word) = token.to_str()
                    && let Some(subcommand) = self.specs.find_command(word)
                {
                    let tail = self.args.get(self.index..).unwrap_or(&[]);
                    return Some((subcommand, tail));
                }
                if !has_positionals {
                    state.errors.push(unknown_command_message_for(
                        &token.to_string_lossy(),
                        &self.specs.commands,
                    ));
                    state.outcome = WalkOutcome::UnknownCommand;
                    break;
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
            let inline_value = equals_value
                .map(|bytes| OsStr::from_bytes(bytes).to_os_string());
            self.consume_option(
                &format!("--{long_name}"),
                inline_value,
                option_entry,
                state,
            );
            return;
        }

        if let Some(flag_entry) = self.specs.find_flag_long(long_name) {
            let unexpected_value = equals_value
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned());
            Self::consume_flag(
                &format!("--{long_name}"),
                unexpected_value.as_deref(),
                flag_entry,
                state,
            );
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

            if self.is_builtin_help_short(short_char) && tail.is_empty() {
                state.record_early_request(EarlyRequest::Help {
                    depth: self.depth,
                });
                continue;
            }
            if self.is_builtin_version_short(short_char) && tail.is_empty()
            {
                if let Some(version) = self.command.version {
                    state.record_early_request(EarlyRequest::Version {
                        name: self.command.name,
                        version,
                    });
                }
                continue;
            }

            if let Some(option_entry) =
                self.specs.find_option_short(short_char)
            {
                let inline_value = (!tail.is_empty()).then(|| {
                    OsString::from(tail.strip_prefix('=').unwrap_or(tail))
                });
                self.consume_option(
                    &format!("-{short_char}"),
                    inline_value,
                    option_entry,
                    state,
                );
                break;
            }

            if let Some(flag_entry) =
                self.specs.find_flag_short(short_char)
            {
                let unexpected_value = tail.strip_prefix('=');
                Self::consume_flag(
                    &format!("-{short_char}"),
                    unexpected_value,
                    flag_entry,
                    state,
                );
                if unexpected_value.is_some() {
                    break;
                }
                continue;
            }

            state.errors.push(format!("unknown flag `-{short_char}`"));
            break;
        }
    }

    fn consume_option(
        &mut self,
        option_label: &str,
        inline_value: Option<OsString>,
        option_entry: Scoped<'command, OptionSpec>,
        state: &mut WalkState<'command>,
    ) {
        let value = match inline_value {
            Some(raw_value) => Some(raw_value),
            None if option_entry.spec.require_equals => {
                state.errors.push(format!(
                    "option `{option_label}` requires `={}`",
                    option_entry.spec.value.metavar
                ));
                None
            }
            None => self.take_next_value(
                option_label,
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
    }

    fn consume_flag(
        flag_label: &str,
        unexpected_value: Option<&str>,
        flag_entry: Scoped<'command, FlagSpec>,
        state: &mut WalkState<'command>,
    ) {
        if let Some(value) = unexpected_value {
            let message = if value.is_empty() {
                format!("flag `{flag_label}` does not take a value")
            } else {
                format!(
                    "flag `{flag_label}` does not take a value (got `{value}`)"
                )
            };
            state.errors.push(message);
            return;
        }
        state.record_flag(flag_entry.owner_depth, flag_entry.spec);
    }

    fn is_builtin_help_short(&self, short_char: char) -> bool {
        !self.help_short_taken && short_char == HELP_SHORT
    }

    fn is_builtin_version_short(&self, short_char: char) -> bool {
        self.command.version.is_some()
            && !self.version_short_taken
            && short_char == VERSION_SHORT
    }

    fn is_flag_like_token(&self, token: &OsStr) -> bool {
        let bytes = token.as_bytes();
        if bytes.starts_with(b"--") {
            return true;
        }
        let Some(short_body) = bytes.strip_prefix(b"-") else {
            return false;
        };
        let Some(&first_byte) = short_body.first() else {
            return false;
        };
        let short_char = char::from(first_byte);
        self.is_builtin_help_short(short_char)
            || self.is_builtin_version_short(short_char)
            || self.specs.has_short(short_char)
    }

    fn take_next_value(
        &mut self,
        option_label: &str,
        option_spec: &'command OptionSpec,
        state: &mut WalkState<'command>,
    ) -> Option<OsString> {
        let metavar = option_spec.value.metavar;
        let Some(next_token) = self.args.get(self.index) else {
            state.outcome = WalkOutcome::PendingOption(option_spec);
            state.errors.push(missing_option_value_error(
                option_label,
                metavar,
                None,
            ));
            return None;
        };
        if next_token == "--" {
            state.errors.push(missing_option_value_error(
                option_label,
                metavar,
                None,
            ));
            return None;
        }
        if self.is_flag_like_token(next_token) {
            state.errors.push(missing_option_value_error(
                option_label,
                metavar,
                Some(next_token),
            ));
            return None;
        }
        self.index += 1;
        Some(next_token.clone())
    }
}

fn missing_option_value_error(
    option_label: &str,
    metavar: &str,
    unexpected: Option<&OsStr>,
) -> String {
    unexpected.map_or_else(
        || format!("option `{option_label}` requires a value `<{metavar}>`"),
        |token| {
            format!(
                "option `{option_label}` requires a value `<{metavar}>`, got `{}`",
                token.to_string_lossy()
            )
        },
    )
}

enum MulticallRoute<'command, 'argv> {
    Root,
    Applet(&'command CommandSpec),
    Unknown(&'argv OsStr),
}

fn resolve_multicall<'command, 'argv>(
    root: &'command CommandSpec,
    completion_spec: Option<&'command CommandSpec>,
    argv0: &'argv OsStr,
) -> MulticallRoute<'command, 'argv> {
    if !root.multicall {
        return MulticallRoute::Root;
    }
    let Some(invoked_name) = Path::new(argv0).file_name() else {
        return MulticallRoute::Root;
    };
    if invoked_name == OsStr::new(root.name) {
        return MulticallRoute::Root;
    }
    let matched = invoked_name.to_str().and_then(|name| {
        root.root_commands(completion_spec)
            .into_iter()
            .find(|command| command.name == name)
    });
    matched.map_or(
        MulticallRoute::Unknown(invoked_name),
        MulticallRoute::Applet,
    )
}

fn walk_tokens<'command>(
    root: &'command CommandSpec,
    completion_spec: Option<&'command CommandSpec>,
    initial_applet: Option<&'command CommandSpec>,
    args: &[OsString],
) -> WalkState<'command> {
    let mut state = WalkState {
        scopes: ScopeStack::new(root),
        positional_tokens: Vec::new(),
        after_dash_dash: false,
        early_request: None,
        errors: Vec::new(),
        outcome: WalkOutcome::Completed,
        last_scope_args_empty: false,
        current_specs: ScopeSpecs::default(),
    };

    if let Some(applet) = initial_applet {
        state.scopes.push(applet);
        state.scopes.skip_root_in_path = true;
    }

    let mut remaining_args = args;

    loop {
        let current_depth = state.scopes.depth();
        let current_command = state.scopes.current().command;

        let specs = ScopeSpecs::for_scope(
            current_command,
            current_depth,
            state.scopes.ancestors(current_depth),
            completion_spec,
        );
        let mut cursor = ScopeCursor::new(
            remaining_args,
            current_depth,
            current_command,
            specs,
        );
        if let Some((subcommand, tail)) = cursor.walk(&mut state) {
            state.scopes.push(subcommand);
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
) -> Result<ParseOutcome<'command>, ParseFailure<'command>> {
    let initial_applet =
        match resolve_multicall(root, completion_spec, argv0) {
            MulticallRoute::Root => None,
            MulticallRoute::Applet(applet) => Some(applet),
            MulticallRoute::Unknown(invoked_name) => {
                let commands = root.root_commands(completion_spec);
                return Err(ParseFailure {
                    scope: None,
                    errors: vec![unknown_command_message_for(
                        &invoked_name.to_string_lossy(),
                        &commands,
                    )],
                });
            }
        };

    let mut state =
        walk_tokens(root, completion_spec, initial_applet, args);

    if let Some(request) = state.early_request {
        return Ok(match request {
            EarlyRequest::Help { depth } => {
                ParseOutcome::Help(state.scopes.resolved_scope(depth))
            }
            EarlyRequest::Version { name, version } => {
                ParseOutcome::Version { name, version }
            }
        });
    }

    if state.last_scope_args_empty
        && state.scopes.current().command.help_if_empty
    {
        return Ok(ParseOutcome::Help(state.scopes.current_scope()));
    }

    let last_frame = state.scopes.current_mut();
    assign_positionals(
        &last_frame.command.schema,
        &state.positional_tokens,
        &mut last_frame.matches,
        &mut state.errors,
    );

    if state.errors.is_empty() {
        for frame in state.scopes.iter_mut() {
            resolve_env(
                &frame.command.schema,
                &mut frame.matches,
                &mut state.errors,
            );
        }
    }
    if !state.errors.is_empty() {
        return Err(ParseFailure {
            scope: Some(Box::new(state.scopes.current_scope())),
            errors: state.errors,
        });
    }

    let (matches, scope) = state.scopes.into_matches_and_scope();
    Ok(ParseOutcome::Matched { matches, scope })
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
                            Err(reason) => {
                                errors.push(format_invalid_env(
                                    env_var, &raw_value, reason,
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

pub fn format_invalid_env(
    env_var: &str,
    raw_value: &OsStr,
    reason: &str,
) -> String {
    format!(
        "invalid value `{}` for environment variable `{env_var}`: {reason}",
        raw_value.to_string_lossy()
    )
}

fn parse_env_bool(raw_value: &OsStr) -> Result<bool, &'static str> {
    let Some(text) = raw_value.to_str() else {
        return Err("invalid UTF-8");
    };
    let normalized = text.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" | "" => Ok(false),
        _ => Err("expected `1`/`true`/`yes` or `0`/`false`/`no`/empty"),
    }
}

fn suggest_long(
    input: &str,
    scope_specs: &ScopeSpecs<'_>,
) -> Option<&'static str> {
    best_fuzzy_match(input, scope_specs.visible_long_names())
}

pub fn unknown_command_message(
    input: &str,
    candidates: impl IntoIterator<Item = &'static str>,
) -> String {
    best_fuzzy_match(input, candidates.into_iter()).map_or_else(
        || format!("unknown command `{input}`"),
        |suggestion| {
            format!(
                "unknown command `{input}`; did you mean `{suggestion}`?"
            )
        },
    )
}

fn unknown_command_message_for(
    input: &str,
    commands: &[&CommandSpec],
) -> String {
    unknown_command_message(
        input,
        commands
            .iter()
            .flat_map(|command| command.name_and_aliases()),
    )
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
