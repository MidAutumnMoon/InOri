use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use crate::Candidate;
use crate::Name;

static NEXT_ATOM_ID: AtomicUsize = AtomicUsize::new(1);
static NEXT_CMD_ID: AtomicUsize = AtomicUsize::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AtomId(pub usize);

impl AtomId {
    pub fn next() -> Self {
        Self(NEXT_ATOM_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CmdId(pub usize);

impl CmdId {
    pub fn next() -> Self {
        Self(NEXT_CMD_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagEnv {
    BoolValue(&'static str),
    Presence(&'static str),
}

impl FlagEnv {
    pub const fn var_name(self) -> &'static str {
        match self {
            Self::BoolValue(name) | Self::Presence(name) => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arity {
    Req,
    Opt,
    Defaulted,
    Many,
    Many1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictMode {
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
    pub name: Name,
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
pub struct OptSpec {
    pub atom_id: AtomId,
    pub name: Name,
    pub metavar: &'static str,
    pub visible_aliases: Vec<&'static str>,
    pub hidden_aliases: Vec<&'static str>,
    pub env: Option<&'static str>,
    pub help: Option<String>,
    pub default_display: Option<String>,
    pub show_default: bool,
    pub possible_values: Vec<&'static str>,
    pub completer: Option<Completer>,
    pub arity: Arity,
    pub require_equals: bool,
    pub global: bool,
    pub hidden: bool,
}

#[derive(Debug)]
pub struct PosSpec {
    pub atom_id: AtomId,
    pub metavar: &'static str,
    pub help: Option<String>,
    pub default_display: Option<String>,
    pub show_default: bool,
    pub possible_values: Vec<&'static str>,
    pub completer: Option<Completer>,
    pub arity: Arity,
    pub strict_mode: StrictMode,
    pub hidden: bool,
}

#[derive(Debug)]
pub struct CmdSpec {
    pub command_id: CmdId,
    pub name: &'static str,
    pub short: Option<char>,
    pub aliases: Vec<&'static str>,
    pub about: Option<String>,
    pub version: Option<&'static str>,
    pub help_if_empty: bool,
    pub schema: Schema,
}

#[derive(Debug)]
pub struct CmdGroupSpec {
    pub heading: Option<&'static str>,
    pub commands: Vec<CmdSpec>,
}

#[derive(Debug)]
pub struct SubcommandsSpec {
    pub groups: Vec<CmdGroupSpec>,
}

#[derive(Debug)]
pub enum Schema {
    Empty,
    Flag(FlagSpec),
    Opt(OptSpec),
    Pos(PosSpec),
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
        on_command: &mut impl FnMut(CmdId) -> bool,
    ) -> bool {
        match self {
            Self::Empty => false,
            Self::Flag(spec) => on_atom(spec.atom_id),
            Self::Opt(spec) => on_atom(spec.atom_id),
            Self::Pos(spec) => on_atom(spec.atom_id),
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
}

#[derive(Default, Clone)]
pub struct NamedSpecs<'cmd> {
    pub flags: Vec<&'cmd FlagSpec>,
    pub options: Vec<&'cmd OptSpec>,
}

impl<'cmd> NamedSpecs<'cmd> {
    pub fn collect_global_specs(&mut self, schema: &'cmd Schema) {
        match schema {
            Schema::Flag(spec) if spec.global => self.flags.push(spec),
            Schema::Opt(spec) if spec.global => self.options.push(spec),
            Schema::All(items) | Schema::OneOf(items) => {
                for item in items {
                    self.collect_global_specs(item);
                }
            }
            Schema::Group { inner, .. } | Schema::Optional(inner) => {
                self.collect_global_specs(inner);
            }
            Schema::Empty
            | Schema::Flag(_)
            | Schema::Opt(_)
            | Schema::Pos(_)
            | Schema::Subcommands(_) => {}
        }
    }

    pub fn collect_local_specs(&mut self, schema: &'cmd Schema) {
        match schema {
            Schema::Flag(spec) => self.flags.push(spec),
            Schema::Opt(spec) => self.options.push(spec),
            Schema::All(items) | Schema::OneOf(items) => {
                for item in items {
                    self.collect_local_specs(item);
                }
            }
            Schema::Group { inner, .. } | Schema::Optional(inner) => {
                self.collect_local_specs(inner);
            }
            Schema::Empty | Schema::Pos(_) | Schema::Subcommands(_) => {}
        }
    }

    pub fn has_short(&self, short: char) -> bool {
        self.flags
            .iter()
            .any(|spec| spec.name.short_char() == Some(short))
            || self
                .options
                .iter()
                .any(|spec| spec.name.short_char() == Some(short))
    }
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
    pub subcommand: Option<(CmdId, Box<Self>)>,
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

    pub fn command_matched(&self, command_id: CmdId) -> bool {
        self.subcommand
            .as_ref()
            .is_some_and(|(matched_command_id, _)| {
                *matched_command_id == command_id
            })
    }

    pub fn any_matched(&self, schema: &Schema) -> bool {
        schema.visit_leaves(
            &mut |atom_id| self.atom_matched(atom_id),
            &mut |command_id| self.command_matched(command_id),
        )
    }
}

#[derive(Debug, Default)]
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

pub fn push_fmt(buffer: &mut String, args: fmt::Arguments<'_>) {
    if fmt::write(buffer, args).is_err() {
        // String::write_fmt is infallible.
    }
}
