use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use crate::Candidate;
use crate::OptionName;

pub const ROOT_SCOPE_DEPTH: usize = 0;

static NEXT_ATOM_ID: AtomicUsize = AtomicUsize::new(1);
static NEXT_COMMAND_ID: AtomicUsize = AtomicUsize::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AtomId(pub usize);

impl AtomId {
    pub fn next() -> Self {
        Self(NEXT_ATOM_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandId(pub usize);

impl CommandId {
    pub fn next() -> Self {
        Self(NEXT_COMMAND_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagEnv {
    BoolValue(&'static str),
    Presence(&'static str),
}

impl FlagEnv {
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::BoolValue(name) | Self::Presence(name) => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arity {
    Required,
    Optional,
    Defaulted,
    ZeroOrMore,
    OneOrMore,
}

impl Arity {
    pub const fn is_required(self) -> bool {
        matches!(self, Self::Required | Self::OneOrMore)
    }

    pub const fn is_repeatable(self) -> bool {
        matches!(self, Self::ZeroOrMore | Self::OneOrMore)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashDashMode {
    Any,
    BeforeDashDash,
    AfterDashDash,
}

pub type CompleterFunction = Box<dyn Fn(&str) -> Vec<Candidate>>;

pub struct Completer(pub CompleterFunction);

impl Completer {
    pub fn complete(&self, prefix: &str) -> Vec<Candidate> {
        (self.0)(prefix)
    }
}

impl fmt::Debug for Completer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<completer>")
    }
}

#[derive(Debug)]
pub struct FlagSpec {
    pub atom_id: AtomId,
    pub name: OptionName,
    pub visible_aliases: Vec<&'static str>,
    pub hidden_aliases: Vec<&'static str>,
    pub env: Option<FlagEnv>,
    pub help: Option<String>,
    pub required: bool,
    pub repeatable: bool,
    pub global: bool,
    pub hidden: bool,
}

#[derive(Debug)]
pub struct ValueSpec {
    pub atom_id: AtomId,
    pub metavar: &'static str,
    pub help: Option<String>,
    pub default_display: Option<String>,
    pub show_default: bool,
    pub possible_values: Vec<&'static str>,
    pub completer: Option<Completer>,
    pub arity: Arity,
    pub hidden: bool,
}

impl ValueSpec {
    pub fn new(
        atom_id: AtomId,
        metavar: &'static str,
        possible_values: Vec<&'static str>,
    ) -> Self {
        Self {
            atom_id,
            metavar,
            help: None,
            default_display: None,
            show_default: true,
            possible_values,
            completer: None,
            arity: Arity::Required,
            hidden: false,
        }
    }
}

#[derive(Debug)]
pub struct OptionSpec {
    pub value: ValueSpec,
    pub name: OptionName,
    pub visible_aliases: Vec<&'static str>,
    pub hidden_aliases: Vec<&'static str>,
    pub env: Option<&'static str>,
    pub require_equals: bool,
    pub global: bool,
}

#[derive(Debug)]
pub struct PositionalSpec {
    pub value: ValueSpec,
    pub dash_dash_mode: DashDashMode,
}

#[derive(Debug)]
pub struct CommandSpec {
    pub command_id: CommandId,
    pub name: &'static str,
    pub short: Option<char>,
    pub aliases: Vec<&'static str>,
    pub about: Option<String>,
    pub version: Option<&'static str>,
    pub help_if_empty: bool,
    pub multicall: bool,
    pub has_completion: bool,
    pub schema: Schema,
}

impl CommandSpec {
    pub fn name_and_aliases(
        &self,
    ) -> impl Iterator<Item = &'static str> + '_ {
        std::iter::once(self.name).chain(self.aliases.iter().copied())
    }

    pub fn root_commands<'command>(
        &'command self,
        completion_spec: Option<&'command Self>,
    ) -> Vec<&'command Self> {
        let mut commands = self.schema.top_commands();
        if let Some(completion) = completion_spec {
            commands.push(completion);
        }
        commands
    }
}

#[derive(Debug)]
pub struct CommandGroupSpec {
    pub heading: Option<&'static str>,
    pub commands: Vec<CommandSpec>,
}

#[derive(Debug)]
pub struct SubcommandsSpec {
    pub groups: Vec<CommandGroupSpec>,
}

#[derive(Debug)]
pub enum Schema {
    Empty,
    Flag(FlagSpec),
    Option(OptionSpec),
    Positional(PositionalSpec),
    All(Vec<Self>),
    OneOf(Vec<Self>),
    Subcommands(SubcommandsSpec),
    Group {
        title: &'static str,
        inner: Box<Self>,
    },
    Optional(Box<Self>),
}

impl Schema {
    pub fn visit_leaves(
        &self,
        on_atom: &mut impl FnMut(AtomId) -> bool,
        on_command: &mut impl FnMut(CommandId) -> bool,
    ) -> bool {
        match self {
            Self::Empty => false,
            Self::Flag(spec) => on_atom(spec.atom_id),
            Self::Option(spec) => on_atom(spec.value.atom_id),
            Self::Positional(spec) => on_atom(spec.value.atom_id),
            Self::All(items) | Self::OneOf(items) => items
                .iter()
                .any(|item| item.visit_leaves(on_atom, on_command)),
            Self::Subcommands(spec) => spec.groups.iter().any(|group| {
                group
                    .commands
                    .iter()
                    .any(|command| on_command(command.command_id))
            }),
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.visit_leaves(on_atom, on_command)
            }
        }
    }

    pub fn any_matched(&self, matches: &RawMatches) -> bool {
        self.visit_leaves(
            &mut |atom_id| matches.atom_matched(atom_id),
            &mut |command_id| matches.command_matched(command_id),
        )
    }

    pub fn top_commands(&self) -> Vec<&CommandSpec> {
        let mut groups = Vec::new();
        self.collect_subcommand_groups(&mut groups);
        groups
            .into_iter()
            .flat_map(|group| group.commands.iter())
            .collect()
    }

    pub fn collect_subcommand_groups<'schema>(
        &'schema self,
        groups: &mut Vec<&'schema CommandGroupSpec>,
    ) {
        match self {
            Self::Subcommands(spec) => {
                groups.extend(spec.groups.iter());
            }
            Self::All(items) | Self::OneOf(items) => {
                for item in items {
                    item.collect_subcommand_groups(groups);
                }
            }
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.collect_subcommand_groups(groups);
            }
            Self::Empty
            | Self::Flag(_)
            | Self::Option(_)
            | Self::Positional(_) => {}
        }
    }

    pub fn has_positionals(&self) -> bool {
        match self {
            Self::Positional(_) => true,
            Self::All(items) | Self::OneOf(items) => {
                items.iter().any(Self::has_positionals)
            }
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.has_positionals()
            }
            Self::Empty
            | Self::Flag(_)
            | Self::Option(_)
            | Self::Subcommands(_) => false,
        }
    }

    pub fn has_subcommands(&self) -> bool {
        match self {
            Self::Subcommands(_) => true,
            Self::All(items) | Self::OneOf(items) => {
                items.iter().any(Self::has_subcommands)
            }
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.has_subcommands()
            }
            Self::Empty
            | Self::Flag(_)
            | Self::Option(_)
            | Self::Positional(_) => false,
        }
    }

    pub fn collect_positional_specs<'schema>(
        &'schema self,
        specs: &mut Vec<&'schema PositionalSpec>,
    ) {
        match self {
            Self::Positional(spec) => specs.push(spec),
            Self::All(items) | Self::OneOf(items) => {
                for item in items {
                    item.collect_positional_specs(specs);
                }
            }
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.collect_positional_specs(specs);
            }
            Self::Empty
            | Self::Flag(_)
            | Self::Option(_)
            | Self::Subcommands(_) => {}
        }
    }

    pub fn can_match_empty(&self) -> bool {
        match self {
            Self::Empty | Self::Optional(_) => true,
            Self::Flag(spec) => !spec.required,
            Self::Option(spec) => !spec.value.arity.is_required(),
            Self::Positional(spec) => !spec.value.arity.is_required(),
            Self::All(items) => items.iter().all(Self::can_match_empty),
            Self::OneOf(items) => items.iter().any(Self::can_match_empty),
            Self::Group { inner, .. } => inner.can_match_empty(),
            Self::Subcommands(_) => false,
        }
    }

    pub fn describe_branch(&self) -> String {
        match self {
            Self::Flag(spec) => {
                format!("`{}`", spec.name.display_long_or_short())
            }
            Self::Option(spec) => {
                format!("`{}`", spec.name.display_long_or_short())
            }
            Self::Positional(spec) => {
                format!("`<{}>`", spec.value.metavar)
            }
            Self::Group { inner, .. } | Self::Optional(inner) => {
                inner.describe_branch()
            }
            Self::All(items) => items
                .first()
                .map_or_else(|| "group".to_owned(), Self::describe_branch),
            Self::OneOf(items) => items
                .iter()
                .map(Self::describe_branch)
                .collect::<Vec<_>>()
                .join(" | "),
            Self::Subcommands(_) => "subcommand".to_owned(),
            Self::Empty => "default".to_owned(),
        }
    }
}

pub struct Scoped<'command, T> {
    pub spec: &'command T,
    pub owner_depth: usize,
}

impl<T> Clone for Scoped<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Scoped<'_, T> {}

pub struct ResolvedScope<'command> {
    pub path: Vec<&'command str>,
    pub command: &'command CommandSpec,
    pub is_root: bool,
    pub globals: ScopeSpecs<'command>,
}

#[derive(Default, Clone)]
pub struct ScopeSpecs<'command> {
    pub flags: Vec<Scoped<'command, FlagSpec>>,
    pub options: Vec<Scoped<'command, OptionSpec>>,
    pub commands: Vec<&'command CommandSpec>,
}

impl<'command> ScopeSpecs<'command> {
    pub fn for_scope(
        current: &'command CommandSpec,
        current_depth: usize,
        ancestors: impl IntoIterator<Item = &'command CommandSpec>,
        completion_spec: Option<&'command CommandSpec>,
    ) -> Self {
        let mut specs = Self::default();
        specs.collect_flags_and_options(
            &current.schema,
            current_depth,
            false,
        );
        specs.commands = if current_depth == ROOT_SCOPE_DEPTH {
            current.root_commands(completion_spec)
        } else {
            current.schema.top_commands()
        };
        for (depth, ancestor) in ancestors.into_iter().enumerate() {
            specs.collect_flags_and_options(&ancestor.schema, depth, true);
        }
        specs
    }

    pub fn globals_from(
        ancestors: impl IntoIterator<Item = &'command CommandSpec>,
    ) -> Self {
        let mut specs = Self::default();
        for (depth, ancestor) in ancestors.into_iter().enumerate() {
            specs.collect_flags_and_options(&ancestor.schema, depth, true);
        }
        specs
    }

    pub fn for_local(schema: &'command Schema) -> Self {
        let mut specs = Self::default();
        specs.collect_flags_and_options(schema, ROOT_SCOPE_DEPTH, false);
        specs
    }

    fn collect_flags_and_options(
        &mut self,
        schema: &'command Schema,
        owner_depth: usize,
        global_only: bool,
    ) {
        match schema {
            Schema::Flag(spec) if !global_only || spec.global => {
                self.flags.push(Scoped { spec, owner_depth });
            }
            Schema::Option(spec) if !global_only || spec.global => {
                self.options.push(Scoped { spec, owner_depth });
            }
            Schema::All(items) | Schema::OneOf(items) => {
                for item in items {
                    self.collect_flags_and_options(
                        item,
                        owner_depth,
                        global_only,
                    );
                }
            }
            Schema::Group { inner, .. } | Schema::Optional(inner) => {
                self.collect_flags_and_options(
                    inner,
                    owner_depth,
                    global_only,
                );
            }
            Schema::Empty
            | Schema::Flag(_)
            | Schema::Option(_)
            | Schema::Positional(_)
            | Schema::Subcommands(_) => {}
        }
    }

    pub fn has_short(&self, short_char: char) -> bool {
        self.flags
            .iter()
            .any(|entry| entry.spec.name.short_char() == Some(short_char))
            || self.options.iter().any(|entry| {
                entry.spec.name.short_char() == Some(short_char)
            })
    }

    pub fn find_option_long(
        &self,
        long_name: &str,
    ) -> Option<Scoped<'command, OptionSpec>> {
        self.options.iter().copied().find(|entry| {
            matches_long(
                entry.spec.name,
                &entry.spec.visible_aliases,
                &entry.spec.hidden_aliases,
                long_name,
            )
        })
    }

    pub fn find_flag_long(
        &self,
        long_name: &str,
    ) -> Option<Scoped<'command, FlagSpec>> {
        self.flags.iter().copied().find(|entry| {
            matches_long(
                entry.spec.name,
                &entry.spec.visible_aliases,
                &entry.spec.hidden_aliases,
                long_name,
            )
        })
    }

    pub fn visible_long_names(
        &self,
    ) -> impl Iterator<Item = &'static str> + '_ {
        let flag_names = self.flags.iter().flat_map(|entry| {
            spec_visible_long_names(
                entry.spec.name,
                &entry.spec.visible_aliases,
                entry.spec.hidden,
            )
        });
        let option_names = self.options.iter().flat_map(|entry| {
            spec_visible_long_names(
                entry.spec.name,
                &entry.spec.visible_aliases,
                entry.spec.value.hidden,
            )
        });
        flag_names.chain(option_names)
    }

    pub fn find_option_short(
        &self,
        short_char: char,
    ) -> Option<Scoped<'command, OptionSpec>> {
        self.options
            .iter()
            .copied()
            .find(|entry| entry.spec.name.short_char() == Some(short_char))
    }

    pub fn find_flag_short(
        &self,
        short_char: char,
    ) -> Option<Scoped<'command, FlagSpec>> {
        self.flags
            .iter()
            .copied()
            .find(|entry| entry.spec.name.short_char() == Some(short_char))
    }

    pub fn find_command(
        &self,
        word: &str,
    ) -> Option<&'command CommandSpec> {
        self.commands.iter().copied().find(|command| {
            command.name_and_aliases().any(|name| name == word)
                || command.short.is_some_and(|short_char| {
                    word.len() == short_char.len_utf8()
                        && word.starts_with(short_char)
                })
        })
    }
}

fn long_name_and_visible_aliases<'spec>(
    name: OptionName,
    visible_aliases: &'spec [&'static str],
) -> impl Iterator<Item = &'static str> + 'spec {
    name.long_name()
        .into_iter()
        .chain(visible_aliases.iter().copied())
}

fn spec_visible_long_names<'spec>(
    name: OptionName,
    visible_aliases: &'spec [&'static str],
    hidden: bool,
) -> impl Iterator<Item = &'static str> + 'spec {
    (!hidden)
        .then(|| long_name_and_visible_aliases(name, visible_aliases))
        .into_iter()
        .flatten()
}

fn matches_long(
    name: OptionName,
    visible_aliases: &[&'static str],
    hidden_aliases: &[&'static str],
    long_name: &str,
) -> bool {
    long_name_and_visible_aliases(name, visible_aliases)
        .chain(hidden_aliases.iter().copied())
        .any(|candidate| candidate == long_name)
}

#[derive(Debug, Clone)]
pub struct MatchedValue {
    pub raw: OsString,
    pub env_var: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct RawMatches {
    pub flags: BTreeMap<AtomId, usize>,
    pub values: BTreeMap<AtomId, Vec<MatchedValue>>,
    pub subcommand: Option<(CommandId, Box<Self>)>,
}

impl RawMatches {
    pub fn flag_count(&self, atom_id: AtomId) -> usize {
        self.flags.get(&atom_id).copied().unwrap_or(0)
    }

    pub fn values_of(&self, atom_id: AtomId) -> &[MatchedValue] {
        self.values.get(&atom_id).map_or(&[], Vec::as_slice)
    }

    pub fn atom_matched(&self, atom_id: AtomId) -> bool {
        self.flag_count(atom_id) > 0 || !self.values_of(atom_id).is_empty()
    }

    pub fn command_matched(&self, command_id: CommandId) -> bool {
        self.subcommand
            .as_ref()
            .is_some_and(|(matched_command_id, _)| {
                *matched_command_id == command_id
            })
    }
}

#[derive(Debug)]
pub struct DecodeErrors(Vec<String>);

impl DecodeErrors {
    pub fn single(message: String) -> Self {
        Self(vec![message])
    }

    pub fn from_messages(messages: Vec<String>) -> Self {
        Self(messages)
    }

    pub fn messages(&self) -> &[String] {
        &self.0
    }

    pub fn into_messages(self) -> Vec<String> {
        self.0
    }

    pub fn merge(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }
}
