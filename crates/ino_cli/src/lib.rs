//! Schema-first CLI parser with three typed atoms (`flag`, `opt`, `pos`).

mod complete;
mod engine;
mod help;
mod schema;

use std::ffi::OsStr;
use std::ffi::OsString;
use std::fmt;
use std::io::Write as _;
use std::io::stderr;
use std::io::stdout;
use std::marker::PhantomData;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::num::NonZeroI8;
use std::num::NonZeroI16;
use std::num::NonZeroI32;
use std::num::NonZeroI64;
use std::num::NonZeroI128;
use std::num::NonZeroIsize;
use std::num::NonZeroU8;
use std::num::NonZeroU16;
use std::num::NonZeroU32;
use std::num::NonZeroU64;
use std::num::NonZeroU128;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;

use ino_color::AnsiSgr as _;
use ino_color::HasColors as _;
use ino_color::fg;
use ino_color::style;

use crate::schema::Arity;
use crate::schema::AtomId;
use crate::schema::CmdGroupSpec;
use crate::schema::CmdId;
use crate::schema::CmdSpec;
use crate::schema::Completer;
use crate::schema::DecodeErrors;
use crate::schema::FlagEnv;
use crate::schema::FlagSpec;
use crate::schema::MatchedValue;
use crate::schema::OptSpec;
use crate::schema::PosSpec;
use crate::schema::RawMatches;
use crate::schema::Schema;
use crate::schema::StrictMode;
use crate::schema::SubcommandsSpec;

/// Typed value parsed from an option, positional argument, or environment variable.
pub trait Value: Sized + 'static {
    fn parse_value(raw: &OsStr) -> Result<Self, String>;

    fn default_text(&self) -> Option<String> {
        None
    }

    fn possible_values() -> Vec<&'static str> {
        Vec::new()
    }
}

/// Fixed-set enum value with automatic parsing, help listing, and completion.
pub trait Choice: Copy + Eq + 'static {
    const VARIANTS: &'static [(&'static str, Self)];
}

impl<T> Value for T
where
    T: Choice,
{
    fn parse_value(raw: &OsStr) -> Result<Self, String> {
        let Some(text) = raw.to_str() else {
            return Err("invalid UTF-8".to_owned());
        };
        if let Some(&(_, value)) =
            Self::VARIANTS.iter().find(|&&(label, _)| label == text)
        {
            return Ok(value);
        }
        let expected: Vec<String> = Self::VARIANTS
            .iter()
            .map(|&(label, _)| format!("`{label}`"))
            .collect();
        Err(format!(
            "expected one of {}, got `{text}`",
            expected.join(", ")
        ))
    }

    fn default_text(&self) -> Option<String> {
        Self::VARIANTS
            .iter()
            .find(|&&(_, candidate)| candidate == *self)
            .map(|&(label, _)| label.to_owned())
    }

    fn possible_values() -> Vec<&'static str> {
        Self::VARIANTS.iter().map(|&(label, _)| label).collect()
    }
}

impl Value for OsString {
    fn parse_value(raw: &OsStr) -> Result<Self, String> {
        Ok(raw.to_os_string())
    }

    fn default_text(&self) -> Option<String> {
        Some(self.to_string_lossy().into_owned())
    }
}

impl Value for PathBuf {
    fn parse_value(raw: &OsStr) -> Result<Self, String> {
        Ok(Self::from(raw))
    }

    fn default_text(&self) -> Option<String> {
        Some(self.to_string_lossy().into_owned())
    }
}

impl Value for String {
    fn parse_value(raw: &OsStr) -> Result<Self, String> {
        raw.to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| "invalid UTF-8".to_owned())
    }

    fn default_text(&self) -> Option<String> {
        Some(self.clone())
    }
}

macro_rules! impl_from_str_value {
    ($($type:ty),* $(,)?) => {
        $(
            impl Value for $type {
                fn parse_value(raw: &OsStr) -> Result<Self, String> {
                    let Some(text) = raw.to_str() else {
                        return Err("invalid UTF-8".to_owned());
                    };
                    text.parse::<Self>().map_err(|error| error.to_string())
                }

                fn default_text(&self) -> Option<String> {
                    Some(self.to_string())
                }
            }
        )*
    };
}

impl_from_str_value!(
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    NonZeroU8,
    NonZeroU16,
    NonZeroU32,
    NonZeroU64,
    NonZeroU128,
    NonZeroUsize,
    NonZeroI8,
    NonZeroI16,
    NonZeroI32,
    NonZeroI64,
    NonZeroI128,
    NonZeroIsize,
    IpAddr,
    Ipv4Addr,
    Ipv6Addr,
    SocketAddr,
);

/// Supported shells for completion script generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    Elvish,
}

impl Shell {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
            Self::Elvish => "elvish",
        }
    }
}

impl fmt::Display for Shell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Choice for Shell {
    const VARIANTS: &'static [(&'static str, Self)] = &[
        ("bash", Self::Bash),
        ("zsh", Self::Zsh),
        ("fish", Self::Fish),
        ("elvish", Self::Elvish),
    ];
}

pub(crate) const COMPLETION_COMMAND: &str = "completion";
pub(crate) const COMPLETION_ABOUT: &str =
    "Generate shell completion scripts";
pub(crate) const HELP_SHORT: char = 'h';
pub(crate) const HELP_LONG: &str = "help";
pub(crate) const HELP_FLAG: &str = "--help";
pub(crate) const VERSION_SHORT: char = 'V';
pub(crate) const VERSION_LONG: &str = "version";
pub(crate) const VERSION_FLAG: &str = "--version";
pub(crate) const ANSI_RESET: &str = "\x1b[0m";

pub(crate) fn completion_command(
    has_subcommands: bool,
) -> Cmd<(Shell, Option<String>)> {
    let shell = pos::<Shell>("SHELL")
        .help("Target shell: bash, zsh, fish, elvish");
    let parser = if has_subcommands {
        let applet = pos::<String>("APPLET")
            .help("Subcommand name (omit for all)")
            .optional();
        zip(shell, applet)
    } else {
        shell.map(|shell| (shell, None))
    };
    Cmd::new(COMPLETION_COMMAND)
        .about(COMPLETION_ABOUT)
        .parser(parser)
}

/// Shell completion candidate returned by `.complete(...)` callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub value: String,
    pub description: Option<String>,
}

impl Candidate {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            description: None,
        }
    }

    pub fn with_description(
        value: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            value: value.into(),
            description: Some(description.into()),
        }
    }
}

impl From<String> for Candidate {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Candidate {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<(String, Option<String>)> for Candidate {
    fn from((value, description): (String, Option<String>)) -> Self {
        Self { value, description }
    }
}

/// Short (`-f`) and/or long (`--flag`) identifier for an option or flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Name {
    short: Option<char>,
    long: Option<&'static str>,
}

impl Name {
    pub(crate) const fn short_char(self) -> Option<char> {
        self.short
    }

    pub(crate) const fn long_name(self) -> Option<&'static str> {
        self.long
    }

    pub(crate) fn display_primary(self) -> String {
        match (self.short, self.long) {
            (Some(short), _) => format!("-{short}"),
            (None, Some(long)) => format!("--{long}"),
            (None, None) => String::new(),
        }
    }

    pub(crate) fn display_long_or_short(self) -> String {
        match (self.long, self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => String::new(),
        }
    }
}

impl From<char> for Name {
    fn from(short: char) -> Self {
        debug_assert!(
            short != '-',
            "short flag name must omit leading '-'"
        );
        Self {
            short: Some(short),
            long: None,
        }
    }
}

impl From<&'static str> for Name {
    fn from(long: &'static str) -> Self {
        debug_assert!(
            !long.is_empty() && !long.starts_with('-'),
            "long flag name must be non-empty and omit leading '-'"
        );
        Self {
            short: None,
            long: Some(long),
        }
    }
}

impl From<(char, &'static str)> for Name {
    fn from((short, long): (char, &'static str)) -> Self {
        debug_assert!(
            short != '-',
            "short flag name must omit leading '-'"
        );
        debug_assert!(
            !long.is_empty() && !long.starts_with('-'),
            "long flag name must be non-empty and omit leading '-'"
        );
        Self {
            short: Some(short),
            long: Some(long),
        }
    }
}

/// Name and optional short alias for a [`Cmd`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CmdName {
    short: Option<char>,
    name: &'static str,
}

impl From<&'static str> for CmdName {
    fn from(name: &'static str) -> Self {
        debug_assert!(
            !name.is_empty() && !name.starts_with('-'),
            "command name must be non-empty and omit leading '-'"
        );
        Self { short: None, name }
    }
}

impl From<(char, &'static str)> for CmdName {
    fn from((short, name): (char, &'static str)) -> Self {
        debug_assert!(short != '-', "short command alias must omit '-'");
        debug_assert!(
            !name.is_empty() && !name.starts_with('-'),
            "command name must be non-empty and omit leading '-'"
        );
        Self {
            short: Some(short),
            name,
        }
    }
}

/// Marker for a required atom (`T`).
#[derive(Debug, Clone, Copy)]
pub struct Req;

/// Marker for an optional atom (`Option<T>`).
#[derive(Debug, Clone, Copy)]
pub struct Optn;

/// Marker for a defaulted atom (`T`).
#[derive(Debug, Clone, Copy)]
pub struct Defaulted;

/// Marker for a zero-or-more atom (`Vec<T>`).
#[derive(Debug, Clone, Copy)]
pub struct Many;

/// Marker for a one-or-more atom (`Vec<T>`).
#[derive(Debug, Clone, Copy)]
pub struct Many1;

/// Marker for a counted flag (`usize`).
#[derive(Debug, Clone, Copy)]
pub struct Counted;

type DecodeFunction<T> =
    Box<dyn Fn(&RawMatches) -> Result<T, DecodeErrors>>;

/// Composable CLI parser producing a typed value `T`.
pub struct Parser<T> {
    schema: Schema,
    decode: DecodeFunction<T>,
}

impl<T> Parser<T>
where
    T: 'static,
{
    fn new(
        schema: Schema,
        decode: impl Fn(&RawMatches) -> Result<T, DecodeErrors> + 'static,
    ) -> Self {
        Self {
            schema,
            decode: Box::new(decode),
        }
    }

    pub(crate) fn into_parts(self) -> (Schema, DecodeFunction<T>) {
        (self.schema, self.decode)
    }

    /// Transform the parsed value infallibly.
    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Parser<U>
    where
        U: 'static,
    {
        let inner_decode = self.decode;
        Parser::new(self.schema, move |matches| {
            inner_decode(matches).map(&mapper)
        })
    }

    /// Transform or validate the parsed value, failing with an error message.
    pub fn try_map<U, E>(
        self,
        mapper: impl Fn(T) -> Result<U, E> + 'static,
    ) -> Parser<U>
    where
        U: 'static,
        E: fmt::Display,
    {
        let inner_decode = self.decode;
        Parser::new(self.schema, move |matches| {
            let value = inner_decode(matches)?;
            mapper(value)
                .map_err(|error| DecodeErrors::single(error.to_string()))
        })
    }

    /// Make this parser optional; returns `None` if none of its items matched.
    pub fn optional(self) -> Parser<Option<T>> {
        let match_set = MatchSet::from_schema(&self.schema);
        let inner_decode = self.decode;
        Parser::new(
            Schema::Optional(Box::new(self.schema)),
            move |matches| {
                if match_set.any_matched(matches) {
                    inner_decode(matches).map(Some)
                } else {
                    Ok(None)
                }
            },
        )
    }

    /// Group contained options and flags under a titled help section.
    #[must_use]
    pub fn group_help(self, title: &'static str) -> Self {
        Self {
            schema: Schema::Group {
                title,
                inner: Box::new(self.schema),
            },
            decode: self.decode,
        }
    }
}

/// Conversion into a [`Parser<T>`].
pub trait IntoParser<T> {
    fn into_parser(self) -> Parser<T>;
}

impl<T> IntoParser<T> for Parser<T> {
    fn into_parser(self) -> Self {
        self
    }
}

struct MatchSet {
    atoms: Vec<AtomId>,
    commands: Vec<CmdId>,
}

impl MatchSet {
    fn from_schema(schema: &Schema) -> Self {
        let mut atoms = Vec::new();
        let mut commands = Vec::new();
        let _: bool = schema.visit_leaves(
            &mut |atom_id| {
                atoms.push(atom_id);
                false
            },
            &mut |command_id| {
                commands.push(command_id);
                false
            },
        );
        Self { atoms, commands }
    }

    fn any_matched(&self, matches: &RawMatches) -> bool {
        self.atoms
            .iter()
            .any(|&atom_id| matches.atom_matched(atom_id))
            || self
                .commands
                .iter()
                .any(|&command_id| matches.command_matched(command_id))
    }
}

/// Valueless CLI flag (`--force`, `-v`).
pub struct Flag<T = bool, A = Defaulted> {
    spec: FlagSpec,
    decode: DecodeFunction<T>,
    marker: PhantomData<A>,
}

/// Define a valueless flag. Defaults to `bool` (`false` when absent).
pub fn flag(name: impl Into<Name>) -> Flag<bool, Defaulted> {
    let atom_id = AtomId::next();
    let spec = FlagSpec {
        atom_id,
        name: name.into(),
        visible_aliases: Vec::new(),
        hidden_aliases: Vec::new(),
        env: None,
        help: None,
        required: false,
        repeatable: false,
        global: false,
        hidden: false,
    };
    Flag {
        spec,
        decode: Box::new(move |matches| {
            Ok(matches.flag_count(atom_id) > 0)
        }),
        marker: PhantomData,
    }
}

impl<T, A> Flag<T, A> {
    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.spec.help = Some(text.into());
        self
    }

    /// Fallback to an environment variable parsed as boolean (`1`/`true`/`yes` vs `0`/`false`/`no`/empty).
    #[must_use]
    pub fn env(mut self, env_var: &'static str) -> Self {
        self.spec.env = Some(FlagEnv::BoolValue(env_var));
        self
    }

    /// Fallback to presence of an environment variable (any value counts as present).
    #[must_use]
    pub fn env_present(mut self, env_var: &'static str) -> Self {
        self.spec.env = Some(FlagEnv::Presence(env_var));
        self
    }

    #[must_use]
    pub fn alias(mut self, alias: &'static str) -> Self {
        debug_assert!(
            !alias.is_empty() && !alias.starts_with('-'),
            "alias must be non-empty and omit leading '-'"
        );
        self.spec.visible_aliases.push(alias);
        self
    }

    #[must_use]
    pub fn hidden_alias(mut self, alias: &'static str) -> Self {
        debug_assert!(
            !alias.is_empty() && !alias.starts_with('-'),
            "alias must be non-empty and omit leading '-'"
        );
        self.spec.hidden_aliases.push(alias);
        self
    }

    /// Accept this flag across subcommand boundaries.
    #[must_use]
    pub fn global(mut self) -> Self {
        self.spec.global = true;
        self
    }

    /// Hide this flag from `--help` and completions.
    #[must_use]
    pub fn hide(mut self) -> Self {
        self.spec.hidden = true;
        self
    }
}

impl Flag<bool, Defaulted> {
    /// Count how many times the flag appears (e.g. `-vvv` -> `3`).
    pub fn count(mut self) -> Flag<usize, Counted> {
        let atom_id = self.spec.atom_id;
        self.spec.repeatable = true;
        Flag {
            spec: self.spec,
            decode: Box::new(move |matches| {
                Ok(matches.flag_count(atom_id))
            }),
            marker: PhantomData,
        }
    }

    /// Require this flag to be present and yield `value`.
    pub fn req<V>(mut self, value: V) -> Flag<V, Req>
    where
        V: Clone + 'static,
    {
        let atom_id = self.spec.atom_id;
        let label = self.spec.name.display_primary();
        self.spec.required = true;
        Flag {
            spec: self.spec,
            decode: Box::new(move |matches| {
                if matches.flag_count(atom_id) > 0 {
                    Ok(value.clone())
                } else {
                    Err(DecodeErrors::single(format!(
                        "missing required flag `{label}`"
                    )))
                }
            }),
            marker: PhantomData,
        }
    }
}

impl<T, A> Flag<T, A>
where
    T: 'static,
{
    pub fn parser(self) -> Parser<T> {
        Parser {
            schema: Schema::Flag(self.spec),
            decode: self.decode,
        }
    }

    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Parser<U>
    where
        U: 'static,
    {
        self.parser().map(mapper)
    }

    pub fn try_map<U, E>(
        self,
        mapper: impl Fn(T) -> Result<U, E> + 'static,
    ) -> Parser<U>
    where
        U: 'static,
        E: fmt::Display,
    {
        self.parser().try_map(mapper)
    }
}

impl<T, A> IntoParser<T> for Flag<T, A>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        self.parser()
    }
}

fn decode_required_value<T>(
    atom_id: AtomId,
    label: &str,
    matches: &RawMatches,
) -> Result<T, DecodeErrors>
where
    T: Value,
{
    let Some(matched_value) = matches.values_of(atom_id).last() else {
        return Err(DecodeErrors::single(format!("missing {label}")));
    };
    parse_matched_value(matched_value, label)
}

fn decode_optional_value<T>(
    atom_id: AtomId,
    label: &str,
    matches: &RawMatches,
) -> Result<Option<T>, DecodeErrors>
where
    T: Value,
{
    let Some(matched_value) = matches.values_of(atom_id).last() else {
        return Ok(None);
    };
    parse_matched_value(matched_value, label).map(Some)
}

fn decode_default_value<T>(
    atom_id: AtomId,
    label: &str,
    default: &T,
    matches: &RawMatches,
) -> Result<T, DecodeErrors>
where
    T: Value + Clone,
{
    let Some(matched_value) = matches.values_of(atom_id).last() else {
        return Ok(default.clone());
    };
    parse_matched_value(matched_value, label)
}

fn decode_default_with<T>(
    atom_id: AtomId,
    label: &str,
    fallback: &dyn Fn() -> T,
    matches: &RawMatches,
) -> Result<T, DecodeErrors>
where
    T: Value,
{
    let Some(matched_value) = matches.values_of(atom_id).last() else {
        return Ok(fallback());
    };
    parse_matched_value(matched_value, label)
}

fn decode_many_values<T>(
    atom_id: AtomId,
    label: &str,
    matches: &RawMatches,
) -> Result<Vec<T>, DecodeErrors>
where
    T: Value,
{
    let mut values = Vec::new();
    let mut errors = Vec::new();
    for matched_value in matches.values_of(atom_id) {
        match parse_matched_value(matched_value, label) {
            Ok(value) => values.push(value),
            Err(error) => errors.extend(error.into_messages()),
        }
    }
    if errors.is_empty() {
        Ok(values)
    } else {
        Err(DecodeErrors::from_messages(errors))
    }
}

fn decode_many1_values<T>(
    atom_id: AtomId,
    label: &str,
    matches: &RawMatches,
) -> Result<Vec<T>, DecodeErrors>
where
    T: Value,
{
    let matched_values = matches.values_of(atom_id);
    if matched_values.is_empty() {
        return Err(DecodeErrors::single(format!(
            "expected at least one {label}"
        )));
    }
    decode_many_values(atom_id, label, matches)
}

fn parse_matched_value<T>(
    matched_value: &MatchedValue,
    label: &str,
) -> Result<T, DecodeErrors>
where
    T: Value,
{
    T::parse_value(&matched_value.raw).map_err(|reason| {
        let source = matched_value.env_var.map_or_else(
            || label.to_owned(),
            |env_var| format!("environment variable `{env_var}`"),
        );
        let raw_text = matched_value.raw.to_string_lossy();
        DecodeErrors::single(format!(
            "invalid value `{raw_text}` for {source}: {reason}"
        ))
    })
}

/// Named option taking a value (`--mode <MODE>`, `-o <PATH>`).
pub struct Opt<T, A = Req> {
    spec: OptSpec,
    decode: DecodeFunction<T>,
    marker: PhantomData<A>,
}

/// Define a required named option taking a value.
pub fn opt<T>(name: impl Into<Name>, metavar: &'static str) -> Opt<T, Req>
where
    T: Value,
{
    let atom_id = AtomId::next();
    let name = name.into();
    let label = format!("`{}`", name.display_long_or_short());
    let spec = OptSpec {
        atom_id,
        name,
        metavar,
        visible_aliases: Vec::new(),
        hidden_aliases: Vec::new(),
        env: None,
        help: None,
        default_display: None,
        show_default: true,
        possible_values: T::possible_values(),
        completer: None,
        arity: Arity::Req,
        require_equals: false,
        global: false,
        hidden: false,
    };
    Opt {
        spec,
        decode: Box::new(move |matches| {
            decode_required_value(atom_id, &label, matches)
        }),
        marker: PhantomData,
    }
}

impl<T, A> Opt<T, A> {
    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.spec.help = Some(text.into());
        self
    }

    #[must_use]
    pub fn env(mut self, env_var: &'static str) -> Self {
        self.spec.env = Some(env_var);
        self
    }

    #[must_use]
    pub fn alias(mut self, alias: &'static str) -> Self {
        debug_assert!(
            !alias.is_empty() && !alias.starts_with('-'),
            "alias must be non-empty and omit leading '-'"
        );
        self.spec.visible_aliases.push(alias);
        self
    }

    #[must_use]
    pub fn hidden_alias(mut self, alias: &'static str) -> Self {
        debug_assert!(
            !alias.is_empty() && !alias.starts_with('-'),
            "alias must be non-empty and omit leading '-'"
        );
        self.spec.hidden_aliases.push(alias);
        self
    }

    /// Accept this option across subcommand boundaries.
    #[must_use]
    pub fn global(mut self) -> Self {
        self.spec.global = true;
        self
    }

    /// Hide this option from `--help` and completions.
    #[must_use]
    pub fn hide(mut self) -> Self {
        self.spec.hidden = true;
        self
    }

    /// Require `--opt=VAL` / `-o=VAL` / `-oVAL` instead of space-separated values.
    #[must_use]
    pub fn require_equals(mut self) -> Self {
        self.spec.require_equals = true;
        self
    }

    /// Omit `[default: ...]` from `--help`.
    #[must_use]
    pub fn hide_default(mut self) -> Self {
        self.spec.show_default = false;
        self
    }

    /// Register a dynamic completion callback receiving the raw prefix.
    #[must_use]
    pub fn complete<C>(
        mut self,
        callback: impl Fn(&str) -> Vec<C> + 'static,
    ) -> Self
    where
        C: Into<Candidate>,
    {
        self.spec.completer = Some(Completer(Box::new(move |prefix| {
            callback(prefix).into_iter().map(Into::into).collect()
        })));
        self
    }
}

impl<T> Opt<T, Req>
where
    T: Value,
{
    pub fn default(mut self, value: T) -> Opt<T, Defaulted>
    where
        T: Clone,
    {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Defaulted;
        self.spec.default_display = value.default_text();
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_default_value(atom_id, &label, &value, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn default_with(
        mut self,
        fallback: impl Fn() -> T + 'static,
    ) -> Opt<T, Defaulted> {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Defaulted;
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_default_with(atom_id, &label, &fallback, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn optional(mut self) -> Opt<Option<T>, Optn> {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Opt;
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_optional_value(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn many(mut self) -> Opt<Vec<T>, Many> {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Many;
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_many_values(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn many1(mut self) -> Opt<Vec<T>, Many1> {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Many1;
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_many1_values(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }
}

impl<T> Opt<Vec<T>, Many1>
where
    T: Value,
{
    pub fn optional(mut self) -> Opt<Option<Vec<T>>, Optn> {
        let atom_id = self.spec.atom_id;
        let label =
            format!("`{}`", self.spec.name.display_long_or_short());
        self.spec.arity = Arity::Many;
        Opt {
            spec: self.spec,
            decode: Box::new(move |matches| {
                if matches.values_of(atom_id).is_empty() {
                    Ok(None)
                } else {
                    decode_many_values(atom_id, &label, matches).map(Some)
                }
            }),
            marker: PhantomData,
        }
    }
}

impl<T, A> Opt<T, A>
where
    T: 'static,
{
    pub fn parser(self) -> Parser<T> {
        Parser {
            schema: Schema::Opt(self.spec),
            decode: self.decode,
        }
    }

    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Parser<U>
    where
        U: 'static,
    {
        self.parser().map(mapper)
    }

    pub fn try_map<U, E>(
        self,
        mapper: impl Fn(T) -> Result<U, E> + 'static,
    ) -> Parser<U>
    where
        U: 'static,
        E: fmt::Display,
    {
        self.parser().try_map(mapper)
    }
}

impl<T, A> IntoParser<T> for Opt<T, A>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        self.parser()
    }
}

/// Positional argument (`<GAME_DIR>`, `[PATH]...`).
pub struct Pos<T, A = Req> {
    spec: PosSpec,
    decode: DecodeFunction<T>,
    marker: PhantomData<A>,
}

/// Define a required positional argument.
pub fn pos<T>(metavar: &'static str) -> Pos<T, Req>
where
    T: Value,
{
    let atom_id = AtomId::next();
    let label = format!("<{metavar}>");
    let spec = PosSpec {
        atom_id,
        metavar,
        help: None,
        default_display: None,
        show_default: true,
        possible_values: T::possible_values(),
        completer: None,
        arity: Arity::Req,
        strict_mode: StrictMode::Any,
        hidden: false,
    };
    Pos {
        spec,
        decode: Box::new(move |matches| {
            decode_required_value(atom_id, &label, matches)
        }),
        marker: PhantomData,
    }
}

impl<T, A> Pos<T, A> {
    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.spec.help = Some(text.into());
        self
    }

    #[must_use]
    pub fn hide(mut self) -> Self {
        self.spec.hidden = true;
        self
    }

    #[must_use]
    pub fn hide_default(mut self) -> Self {
        self.spec.show_default = false;
        self
    }

    /// Match only positional tokens appearing after `--`.
    #[must_use]
    pub fn strict(mut self) -> Self {
        self.spec.strict_mode = StrictMode::AfterDashDash;
        self
    }

    /// Match only positional tokens appearing before `--`.
    #[must_use]
    pub fn non_strict(mut self) -> Self {
        self.spec.strict_mode = StrictMode::BeforeDashDash;
        self
    }

    /// Register a dynamic completion callback receiving the raw prefix.
    #[must_use]
    pub fn complete<C>(
        mut self,
        callback: impl Fn(&str) -> Vec<C> + 'static,
    ) -> Self
    where
        C: Into<Candidate>,
    {
        self.spec.completer = Some(Completer(Box::new(move |prefix| {
            callback(prefix).into_iter().map(Into::into).collect()
        })));
        self
    }
}

impl<T> Pos<T, Req>
where
    T: Value,
{
    pub fn default(mut self, value: T) -> Pos<T, Defaulted>
    where
        T: Clone,
    {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Defaulted;
        self.spec.default_display = value.default_text();
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_default_value(atom_id, &label, &value, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn default_with(
        mut self,
        fallback: impl Fn() -> T + 'static,
    ) -> Pos<T, Defaulted> {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Defaulted;
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_default_with(atom_id, &label, &fallback, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn optional(mut self) -> Pos<Option<T>, Optn> {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Opt;
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_optional_value(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn many(mut self) -> Pos<Vec<T>, Many> {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Many;
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_many_values(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }

    pub fn many1(mut self) -> Pos<Vec<T>, Many1> {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Many1;
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                decode_many1_values(atom_id, &label, matches)
            }),
            marker: PhantomData,
        }
    }
}

impl<T> Pos<Vec<T>, Many1>
where
    T: Value,
{
    pub fn optional(mut self) -> Pos<Option<Vec<T>>, Optn> {
        let atom_id = self.spec.atom_id;
        let label = format!("<{}>", self.spec.metavar);
        self.spec.arity = Arity::Many;
        Pos {
            spec: self.spec,
            decode: Box::new(move |matches| {
                if matches.values_of(atom_id).is_empty() {
                    Ok(None)
                } else {
                    decode_many_values(atom_id, &label, matches).map(Some)
                }
            }),
            marker: PhantomData,
        }
    }
}

impl<T, A> Pos<T, A>
where
    T: 'static,
{
    pub fn parser(self) -> Parser<T> {
        Parser {
            schema: Schema::Pos(self.spec),
            decode: self.decode,
        }
    }

    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Parser<U>
    where
        U: 'static,
    {
        self.parser().map(mapper)
    }

    pub fn try_map<U, E>(
        self,
        mapper: impl Fn(T) -> Result<U, E> + 'static,
    ) -> Parser<U>
    where
        U: 'static,
        E: fmt::Display,
    {
        self.parser().try_map(mapper)
    }
}

impl<T, A> IntoParser<T> for Pos<T, A>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        self.parser()
    }
}

/// Produce `value` without consuming CLI arguments.
pub fn pure<T>(value: T) -> Parser<T>
where
    T: Clone + 'static,
{
    Parser::new(Schema::Empty, move |_| Ok(value.clone()))
}

/// Combine two parsers sequentially into a pair.
pub fn zip<A, B>(
    left: impl IntoParser<A>,
    right: impl IntoParser<B>,
) -> Parser<(A, B)>
where
    A: 'static,
    B: 'static,
{
    let left_parser = left.into_parser();
    let right_parser = right.into_parser();

    let mut schemas = Vec::new();
    push_all_schema(&mut schemas, left_parser.schema);
    push_all_schema(&mut schemas, right_parser.schema);

    let left_decode = left_parser.decode;
    let right_decode = right_parser.decode;

    Parser::new(Schema::All(schemas), move |matches| {
        match (left_decode(matches), right_decode(matches)) {
            (Ok(first), Ok(second)) => Ok((first, second)),
            (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
            (Err(left_error), Err(right_error)) => {
                Err(left_error.merge(right_error))
            }
        }
    })
}

fn push_all_schema(schemas: &mut Vec<Schema>, schema: Schema) {
    match schema {
        Schema::Empty => {}
        Schema::All(children) => schemas.extend(children),
        Schema::Flag(spec) => schemas.push(Schema::Flag(spec)),
        Schema::Opt(spec) => schemas.push(Schema::Opt(spec)),
        Schema::Pos(spec) => schemas.push(Schema::Pos(spec)),
        Schema::OneOf(items) => schemas.push(Schema::OneOf(items)),
        Schema::Subcommands(spec) => {
            schemas.push(Schema::Subcommands(spec));
        }
        Schema::Group { title, inner } => {
            schemas.push(Schema::Group { title, inner });
        }
        Schema::Optional(inner) => {
            schemas.push(Schema::Optional(inner));
        }
    }
}

/// Choose exactly one branch from `branches`.
pub fn one_of<T, I>(branches: I) -> Parser<T>
where
    T: 'static,
    I: IntoIterator,
    I::Item: IntoParser<T>,
{
    let mut schemas = Vec::new();
    let mut decoders = Vec::new();
    let mut match_sets = Vec::new();

    for branch in branches {
        let parser = branch.into_parser();
        match_sets.push(MatchSet::from_schema(&parser.schema));
        schemas.push(parser.schema);
        decoders.push(parser.decode);
    }

    Parser::new(Schema::OneOf(schemas), move |matches| {
        if let Some(index) =
            match_sets.iter().position(|set| set.any_matched(matches))
            && let Some(decoder) = decoders.get(index)
        {
            return decoder(matches);
        }
        let mut combined_errors = DecodeErrors::default();
        for decoder in &decoders {
            match decoder(matches) {
                Ok(value) => return Ok(value),
                Err(error) => {
                    combined_errors = combined_errors.merge(error);
                }
            }
        }
        Err(combined_errors)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitStream {
    Stdout,
    Stderr,
}

/// Early termination outcome (`--help`, `--version`, completion, or parse error).
#[derive(Debug, Clone, PartialEq)]
pub struct EarlyExit {
    stream: ExitStream,
    code: ExitCode,
    plain: String,
    colored: Option<String>,
}

impl EarlyExit {
    pub(crate) fn stdout(plain: String) -> Self {
        Self {
            stream: ExitStream::Stdout,
            code: ExitCode::SUCCESS,
            plain,
            colored: None,
        }
    }

    pub(crate) fn stdout_styled(plain: String, colored: String) -> Self {
        Self {
            stream: ExitStream::Stdout,
            code: ExitCode::SUCCESS,
            plain,
            colored: Some(colored),
        }
    }

    pub(crate) fn stderr(message: &str) -> Self {
        let plain = format!("Error: {message}\n");
        let colored = format!(
            "\x1b[{};{}mError:{ANSI_RESET} {message}\n",
            fg::Red::ATTR,
            style::Bold::ATTR,
        );
        Self {
            stream: ExitStream::Stderr,
            code: ExitCode::FAILURE,
            plain,
            colored: Some(colored),
        }
    }

    pub fn exit_code(&self) -> ExitCode {
        self.code
    }

    pub fn is_stdout(&self) -> bool {
        self.stream == ExitStream::Stdout
    }

    pub fn is_stderr(&self) -> bool {
        self.stream == ExitStream::Stderr
    }

    /// Plain unstyled message text, suitable for assertions and logs.
    pub fn message(&self) -> &str {
        &self.plain
    }

    fn rendered_text(&self, has_colors: bool) -> &str {
        if has_colors {
            self.colored.as_deref().unwrap_or(&self.plain)
        } else {
            &self.plain
        }
    }

    /// Write the message to the appropriate stream and return its [`ExitCode`].
    pub fn emit(&self) -> ExitCode {
        let written = match self.stream {
            ExitStream::Stdout => {
                let handle = stdout();
                let text = self.rendered_text(handle.has_colors());
                handle.lock().write_all(text.as_bytes())
            }
            ExitStream::Stderr => {
                let handle = stderr();
                let text = self.rendered_text(handle.has_colors());
                handle.lock().write_all(text.as_bytes())
            }
        };
        if written.is_err() {
            return self.code;
        }
        self.code
    }
}

type CmdDecodeFunction<T> =
    Box<dyn Fn(&RawMatches) -> Result<T, DecodeErrors>>;

/// Top-level command or subcommand definition.
pub struct Cmd<T> {
    spec: CmdSpec,
    decode: CmdDecodeFunction<T>,
    multicall: bool,
    has_completion: bool,
}

impl Cmd<()> {
    pub fn new(name: impl Into<CmdName>) -> Self {
        let command_name = name.into();
        Self {
            spec: CmdSpec {
                command_id: CmdId::next(),
                name: command_name.name,
                short: command_name.short,
                aliases: Vec::new(),
                about: None,
                version: None,
                help_if_empty: false,
                schema: Schema::Empty,
            },
            decode: Box::new(|_| Ok(())),
            multicall: false,
            has_completion: false,
        }
    }
}

impl<T> Cmd<T>
where
    T: 'static,
{
    pub(crate) fn spec_ref(&self) -> &CmdSpec {
        &self.spec
    }

    pub(crate) const fn is_multicall(&self) -> bool {
        self.multicall
    }

    pub(crate) const fn has_completion_command(&self) -> bool {
        self.has_completion
    }

    pub(crate) fn run_decode(
        &self,
        matches: &RawMatches,
    ) -> Result<T, DecodeErrors> {
        (self.decode)(matches)
    }

    #[must_use]
    pub fn about(mut self, text: impl Into<String>) -> Self {
        self.spec.about = Some(text.into());
        self
    }

    #[must_use]
    pub fn alias(mut self, alias: &'static str) -> Self {
        debug_assert!(
            !alias.is_empty() && !alias.starts_with('-'),
            "command alias must be non-empty and omit leading '-'"
        );
        self.spec.aliases.push(alias);
        self
    }

    /// Enable `-V` / `--version` on this command.
    #[must_use]
    pub fn version(mut self, version: &'static str) -> Self {
        self.spec.version = Some(version);
        self
    }

    /// Route directly to a matching top-level subcommand when `argv[0]` differs from the binary name.
    #[must_use]
    pub fn multicall(mut self) -> Self {
        self.multicall = true;
        self
    }

    /// Print `--help` and exit 0 when invoked with no arguments.
    #[must_use]
    pub fn help_if_empty(mut self) -> Self {
        self.spec.help_if_empty = true;
        self
    }

    /// Register a built-in `completion <SHELL>` subcommand handled during parsing.
    #[must_use]
    pub fn with_completion_cmd(mut self) -> Self {
        self.has_completion = true;
        self
    }

    /// Attach an argument/subcommand parser to this command.
    pub fn parser<U>(mut self, parser: impl IntoParser<U>) -> Cmd<U>
    where
        U: 'static,
    {
        let (schema, decode) = parser.into_parser().into_parts();
        self.spec.schema = schema;
        Cmd {
            spec: self.spec,
            decode,
            multicall: self.multicall,
            has_completion: self.has_completion,
        }
    }

    /// Attach a fixed value with no additional arguments.
    pub fn value<U>(self, value: U) -> Cmd<U>
    where
        U: Clone + 'static,
    {
        self.parser(pure(value))
    }

    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Cmd<U>
    where
        U: 'static,
    {
        let inner_decode = self.decode;
        Cmd {
            spec: self.spec,
            decode: Box::new(move |matches| {
                inner_decode(matches).map(&mapper)
            }),
            multicall: self.multicall,
            has_completion: self.has_completion,
        }
    }

    /// Parse arguments from `std::env::args_os()`.
    pub fn parse_env(&self) -> Result<T, EarlyExit> {
        if let Some(shell_value) = std::env::var_os("_INO_CLI_COMPLETE")
            && let Ok(shell) = Shell::parse_value(&shell_value)
        {
            let mut environment_args = std::env::args_os();
            let argv0 = environment_args
                .next()
                .unwrap_or_else(|| OsString::from(self.spec.name));
            let words: Vec<OsString> = environment_args.collect();
            let candidates = self.complete(argv0, words);
            let output = complete::format_candidates(&candidates, shell);
            return Err(EarlyExit::stdout(output));
        }

        let mut environment_args = std::env::args_os();
        let argv0 = environment_args
            .next()
            .unwrap_or_else(|| OsString::from(self.spec.name));
        let raw_args: Vec<OsString> = environment_args.collect();
        engine::evaluate(self, &argv0, &raw_args)
    }

    /// Parse explicit argument tokens using this command's configured name as `argv[0]`.
    pub fn parse_args<I, S>(&self, args: I) -> Result<T, EarlyExit>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.parse_argv(self.spec.name, args)
    }

    /// Parse explicit `argv[0]` and argument tokens (useful for multicall tests).
    pub fn parse_argv<I, S>(
        &self,
        argv0: impl AsRef<OsStr>,
        args: I,
    ) -> Result<T, EarlyExit>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let collected_args: Vec<OsString> =
            args.into_iter().map(Into::into).collect();
        engine::evaluate(self, argv0.as_ref(), &collected_args)
    }

    /// Parse `std::env::args_os()` or emit diagnostics and exit the process.
    pub fn run(&self) -> T {
        match self.parse_env() {
            Ok(value) => value,
            Err(early) => {
                let code = early.emit();
                if code == ExitCode::SUCCESS {
                    std::process::exit(0);
                }
                std::process::exit(1);
            }
        }
    }

    /// Render a shell completion script for this command (plus multicall applets if enabled).
    pub fn completion_script(&self, shell: Shell) -> String {
        let mut names = vec![self.spec.name];
        if self.multicall {
            for cmd in engine::collect_top_commands(&self.spec.schema) {
                names.push(cmd.name);
            }
            if self.has_completion {
                names.push(COMPLETION_COMMAND);
            }
        }
        complete::format_script(&names, shell)
    }

    /// Render a shell completion script targeting one named subcommand.
    pub fn subcommand_completion_script(
        &self,
        subcommand: &str,
        shell: Shell,
    ) -> Option<String> {
        let found = engine::collect_top_commands(&self.spec.schema)
            .into_iter()
            .find(|cmd| cmd.name == subcommand);
        (found.is_some()
            || (self.has_completion && subcommand == COMPLETION_COMMAND))
            .then(|| complete::format_script(&[subcommand], shell))
    }

    /// Compute runtime completion candidates for the given `argv[0]` and argument words.
    pub fn complete<I, S>(
        &self,
        argv0: impl AsRef<OsStr>,
        words: I,
    ) -> Vec<Candidate>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let collected_words: Vec<OsString> =
            words.into_iter().map(Into::into).collect();
        complete::collect_candidates(
            &self.spec,
            self.multicall,
            self.has_completion,
            argv0.as_ref(),
            &collected_words,
        )
    }
}

/// Builder for grouped or flat subcommand sets.
pub struct Subcommands<T> {
    groups: Vec<(Option<&'static str>, Vec<Cmd<T>>)>,
}

impl<T> Default for Subcommands<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Subcommands<T> {
    pub fn new() -> Self {
        Self { groups: Vec::new() }
    }

    #[must_use]
    pub fn command(mut self, command: Cmd<T>) -> Self {
        if let Some((None, commands)) = self.groups.last_mut() {
            commands.push(command);
        } else {
            self.groups.push((None, vec![command]));
        }
        self
    }

    #[must_use]
    pub fn group(
        mut self,
        heading: &'static str,
        commands: impl IntoIterator<Item = Cmd<T>>,
    ) -> Self {
        self.groups
            .push((Some(heading), commands.into_iter().collect()));
        self
    }
}

impl<T> IntoParser<T> for Subcommands<T>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        let mut group_specs = Vec::new();
        let mut decoders: Vec<(CmdId, CmdDecodeFunction<T>)> = Vec::new();

        for (heading, commands) in self.groups {
            let mut command_specs = Vec::new();
            for command in commands {
                decoders.push((command.spec.command_id, command.decode));
                command_specs.push(command.spec);
            }
            group_specs.push(CmdGroupSpec {
                heading,
                commands: command_specs,
            });
        }

        Parser::new(
            Schema::Subcommands(SubcommandsSpec {
                groups: group_specs,
            }),
            move |matches| {
                let Some((matched_command_id, inner_matches)) =
                    &matches.subcommand
                else {
                    return Err(DecodeErrors::single(
                        "missing subcommand".to_owned(),
                    ));
                };
                for (command_id, decoder) in &decoders {
                    if command_id == matched_command_id {
                        return decoder(inner_matches);
                    }
                }
                Err(DecodeErrors::single(
                    "unrecognized subcommand".to_owned(),
                ))
            },
        )
    }
}

/// Build a parser selecting among flat subcommands.
pub fn subcommands<T, I>(commands: I) -> Parser<T>
where
    T: 'static,
    I: IntoIterator<Item = Cmd<T>>,
{
    let mut builder = Subcommands::new();
    for command in commands {
        builder = builder.command(command);
    }
    builder.into_parser()
}

/// Combine named parsers into a struct or enum variant using standard Rust syntax.
#[macro_export]
macro_rules! fields {
    ($($constructor:ident)::+ { $($body:tt)+ }) => {
        $crate::__fields_named!(@munch [$($constructor)::+] [] $($body)+)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __fields_named {
    (@munch $constructor:tt [$($accumulator:tt)*] $field:ident : $expression:expr , $($remaining:tt)+) => {
        $crate::__fields_named!(@munch $constructor [$($accumulator)* ($field : $expression)] $($remaining)+)
    };
    (@munch $constructor:tt [$($accumulator:tt)*] $field:ident : $expression:expr ,) => {
        $crate::__fields_named!(@build $constructor $($accumulator)* ($field : $expression))
    };
    (@munch $constructor:tt [$($accumulator:tt)*] $field:ident : $expression:expr) => {
        $crate::__fields_named!(@build $constructor $($accumulator)* ($field : $expression))
    };

    (@build [$($constructor:ident)::+] ($field:ident : $expression:expr)) => {
        $crate::IntoParser::into_parser($expression)
            .map(|$field| $($constructor)::+ { $field })
    };
    (@build [$($constructor:ident)::+] ($first:ident : $first_expression:expr) $(($field:ident : $expression:expr))+) => {
        $crate::__fields_named!(
            @zip [$($constructor)::+] [$first $($field)+] [$first] [$crate::IntoParser::into_parser($first_expression)] $(($field : $expression))+
        )
    };

    (@zip [$($constructor:ident)::+] [$($all_fields:ident)+] [$($pattern:tt)*] [$accumulator:expr]) => {
        $accumulator.map(|$($pattern)*| $($constructor)::+ { $($all_fields),+ })
    };
    (@zip [$($constructor:ident)::+] [$($all_fields:ident)+] [$($pattern:tt)*] [$accumulator:expr] ($next:ident : $next_expression:expr) $($remaining:tt)*) => {
        $crate::__fields_named!(
            @zip [$($constructor)::+] [$($all_fields)+] [($($pattern)*, $next)] [$crate::zip($accumulator, $crate::IntoParser::into_parser($next_expression))] $($remaining)*
        )
    };
}
