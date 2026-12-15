//! Schema-first CLI parser with three typed atoms (`flag`, `option`, `positional`).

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

use ino_color::HasColors as _;

use crate::engine::ParseOutcome;
use crate::help::RenderedText;
use crate::schema::Arity;
use crate::schema::AtomId;
use crate::schema::CommandGroupSpec;
use crate::schema::CommandId;
use crate::schema::CommandSpec;
use crate::schema::Completer;
use crate::schema::DashDashMode;
use crate::schema::DecodeErrors;
use crate::schema::FlagEnv;
use crate::schema::FlagSpec;
use crate::schema::MatchedValue;
use crate::schema::OptionSpec;
use crate::schema::PositionalSpec;
use crate::schema::RawMatches;
use crate::schema::ResolvedScope;
use crate::schema::Schema;
use crate::schema::SubcommandsSpec;
use crate::schema::ValueSpec;

/// Typed value parsed from an option, positional argument, or environment variable.
pub trait Value: Sized + 'static {
    /// Parse a raw token; return an error describing what was expected without repeating the rejected value.
    fn parse(raw: &OsStr) -> Result<Self, String>;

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

fn expected_choice_variants<T>() -> String
where
    T: Choice,
{
    let labels: Vec<String> = T::VARIANTS
        .iter()
        .map(|&(label, _)| format!("`{label}`"))
        .collect();
    format!("expected one of {}", labels.join(", "))
}

impl<T> Value for T
where
    T: Choice,
{
    fn parse(raw: &OsStr) -> Result<Self, String> {
        let Some(text) = raw.to_str() else {
            return Err("invalid UTF-8".to_owned());
        };
        Self::VARIANTS
            .iter()
            .find_map(|&(label, value)| (label == text).then_some(value))
            .ok_or_else(expected_choice_variants::<Self>)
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

pub(crate) const COMPLETION_COMMAND: &str = "completion";
pub(crate) const COMPLETION_ABOUT: &str =
    "Generate shell completion scripts";
pub(crate) const COMPLETION_ENV_VAR: &str = "_INO_CLI_COMPLETE";
pub(crate) const HELP_SHORT: char = 'h';
pub(crate) const HELP_LONG: &str = "help";
pub(crate) const HELP_FLAG: &str = "--help";
pub(crate) const HELP_DESCRIPTION: &str = "Print help";
pub(crate) const VERSION_SHORT: char = 'V';
pub(crate) const VERSION_LONG: &str = "version";
pub(crate) const VERSION_FLAG: &str = "--version";
pub(crate) const VERSION_DESCRIPTION: &str = "Print version";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionNameKind {
    Short(char),
    Long(&'static str),
    Both(char, &'static str),
}

/// Short (`-f`) and/or long (`--flag`) identifier for an option or flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionName(OptionNameKind);

impl OptionName {
    pub(crate) const fn short_char(self) -> Option<char> {
        match self.0 {
            OptionNameKind::Short(short)
            | OptionNameKind::Both(short, _) => Some(short),
            OptionNameKind::Long(_) => None,
        }
    }

    pub(crate) const fn long_name(self) -> Option<&'static str> {
        match self.0 {
            OptionNameKind::Long(long) | OptionNameKind::Both(_, long) => {
                Some(long)
            }
            OptionNameKind::Short(_) => None,
        }
    }

    pub(crate) fn display_short_or_long(self) -> String {
        match self.0 {
            OptionNameKind::Short(short)
            | OptionNameKind::Both(short, _) => {
                format!("-{short}")
            }
            OptionNameKind::Long(long) => format!("--{long}"),
        }
    }

    pub(crate) fn display_long_or_short(self) -> String {
        match self.0 {
            OptionNameKind::Long(long) | OptionNameKind::Both(_, long) => {
                format!("--{long}")
            }
            OptionNameKind::Short(short) => format!("-{short}"),
        }
    }

    pub(crate) fn display_help(self) -> String {
        const SHORT_OPTION_COLUMN_PADDING: &str = "    ";
        match self.0 {
            OptionNameKind::Both(short, long) => {
                format!("-{short}, --{long}")
            }
            OptionNameKind::Short(short) => format!("-{short}"),
            OptionNameKind::Long(long) => {
                format!("{SHORT_OPTION_COLUMN_PADDING}--{long}")
            }
        }
    }
}

impl From<char> for OptionName {
    fn from(short: char) -> Self {
        debug_assert!(
            short != '-',
            "short flag name must omit leading '-'"
        );
        Self(OptionNameKind::Short(short))
    }
}

impl From<&'static str> for OptionName {
    fn from(long: &'static str) -> Self {
        debug_assert!(
            !long.is_empty() && !long.starts_with('-'),
            "long flag name must be non-empty and omit leading '-'"
        );
        Self(OptionNameKind::Long(long))
    }
}

impl From<(char, &'static str)> for OptionName {
    fn from((short, long): (char, &'static str)) -> Self {
        debug_assert!(
            short != '-',
            "short flag name must omit leading '-'"
        );
        debug_assert!(
            !long.is_empty() && !long.starts_with('-'),
            "long flag name must be non-empty and omit leading '-'"
        );
        Self(OptionNameKind::Both(short, long))
    }
}

impl Value for OsString {
    fn parse(raw: &OsStr) -> Result<Self, String> {
        Ok(raw.to_os_string())
    }

    fn default_text(&self) -> Option<String> {
        Some(self.to_string_lossy().into_owned())
    }
}

impl Value for PathBuf {
    fn parse(raw: &OsStr) -> Result<Self, String> {
        Ok(Self::from(raw))
    }

    fn default_text(&self) -> Option<String> {
        Some(self.to_string_lossy().into_owned())
    }
}

impl Value for String {
    fn parse(raw: &OsStr) -> Result<Self, String> {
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
                fn parse(raw: &OsStr) -> Result<Self, String> {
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

/// Name and optional short alias for a [`Command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandName {
    short: Option<char>,
    name: &'static str,
}

impl From<&'static str> for CommandName {
    fn from(name: &'static str) -> Self {
        debug_assert!(
            !name.is_empty() && !name.starts_with('-'),
            "command name must be non-empty and omit leading '-'"
        );
        Self { short: None, name }
    }
}

impl From<(char, &'static str)> for CommandName {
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
pub struct Required;

/// Marker for an optional atom (`Option<T>`).
#[derive(Debug, Clone, Copy)]
pub struct Optional;

/// Marker for a defaulted atom (`T`).
#[derive(Debug, Clone, Copy)]
pub struct Defaulted;

/// Marker for a zero-or-more atom (`Vec<T>`).
#[derive(Debug, Clone, Copy)]
pub struct ZeroOrMore;

/// Marker for a one-or-more atom (`Vec<T>`).
#[derive(Debug, Clone, Copy)]
pub struct OneOrMore;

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
    commands: Vec<CommandId>,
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
pub fn flag(name: impl Into<OptionName>) -> Flag<bool, Defaulted> {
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
    pub fn env_bool(mut self, env_var: &'static str) -> Self {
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
    pub fn required<V>(mut self, value: V) -> Flag<V, Required>
    where
        V: Clone + 'static,
    {
        let atom_id = self.spec.atom_id;
        let label = self.spec.name.display_long_or_short();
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

#[derive(Clone, Copy)]
enum ValueTarget {
    Option(OptionName),
    Argument(&'static str),
}

impl ValueTarget {
    fn missing_message(self) -> String {
        match self {
            Self::Option(name) => format!(
                "missing required option `{}`",
                name.display_long_or_short()
            ),
            Self::Argument(metavar) => {
                format!("missing required argument `<{metavar}>`")
            }
        }
    }

    fn invalid_message(
        self,
        matched_value: &MatchedValue,
        reason: &str,
    ) -> String {
        if let Some(env_var) = matched_value.env_var {
            return engine::format_invalid_env(
                env_var,
                &matched_value.raw,
                reason,
            );
        }
        let target = match self {
            Self::Option(name) => {
                format!("`{}`", name.display_long_or_short())
            }
            Self::Argument(metavar) => format!("`<{metavar}>`"),
        };
        format!(
            "invalid value `{}` for {target}: {reason}",
            matched_value.raw.to_string_lossy()
        )
    }
}

fn decode_last_value<T>(
    atom_id: AtomId,
    target: ValueTarget,
    matches: &RawMatches,
) -> Result<Option<T>, DecodeErrors>
where
    T: Value,
{
    let Some(matched_value) = matches.values_of(atom_id).last() else {
        return Ok(None);
    };
    parse_matched_value(matched_value, target).map(Some)
}

fn decode_many_values<T>(
    atom_id: AtomId,
    target: ValueTarget,
    matches: &RawMatches,
) -> Result<Vec<T>, DecodeErrors>
where
    T: Value,
{
    let mut values = Vec::new();
    let mut errors = Vec::new();
    for matched_value in matches.values_of(atom_id) {
        match parse_matched_value(matched_value, target) {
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

fn parse_matched_value<T>(
    matched_value: &MatchedValue,
    target: ValueTarget,
) -> Result<T, DecodeErrors>
where
    T: Value,
{
    T::parse(&matched_value.raw).map_err(|reason| {
        DecodeErrors::single(
            target.invalid_message(matched_value, &reason),
        )
    })
}

fn decode_required<T>(
    atom_id: AtomId,
    target: ValueTarget,
) -> DecodeFunction<T>
where
    T: Value,
{
    Box::new(move |matches| {
        decode_last_value(atom_id, target, matches)?
            .ok_or_else(|| DecodeErrors::single(target.missing_message()))
    })
}

fn decode_default<T>(
    atom_id: AtomId,
    target: ValueTarget,
    value: T,
) -> DecodeFunction<T>
where
    T: Value + Clone,
{
    decode_default_with(atom_id, target, move || value.clone())
}

fn decode_default_with<T>(
    atom_id: AtomId,
    target: ValueTarget,
    fallback: impl Fn() -> T + 'static,
) -> DecodeFunction<T>
where
    T: Value,
{
    Box::new(move |matches| {
        Ok(decode_last_value(atom_id, target, matches)?
            .unwrap_or_else(&fallback))
    })
}

fn decode_optional<T>(
    atom_id: AtomId,
    target: ValueTarget,
) -> DecodeFunction<Option<T>>
where
    T: Value,
{
    Box::new(move |matches| decode_last_value(atom_id, target, matches))
}

fn decode_many<T>(
    atom_id: AtomId,
    target: ValueTarget,
) -> DecodeFunction<Vec<T>>
where
    T: Value,
{
    Box::new(move |matches| decode_many_values(atom_id, target, matches))
}

fn decode_one_or_more<T>(
    atom_id: AtomId,
    target: ValueTarget,
) -> DecodeFunction<Vec<T>>
where
    T: Value,
{
    Box::new(move |matches| {
        if matches.values_of(atom_id).is_empty() {
            return Err(DecodeErrors::single(target.missing_message()));
        }
        decode_many_values(atom_id, target, matches)
    })
}

fn decode_one_or_more_optional<T>(
    atom_id: AtomId,
    target: ValueTarget,
) -> DecodeFunction<Option<Vec<T>>>
where
    T: Value,
{
    Box::new(move |matches| {
        if matches.values_of(atom_id).is_empty() {
            Ok(None)
        } else {
            decode_many_values(atom_id, target, matches).map(Some)
        }
    })
}

/// Named option taking a value (`--mode <MODE>`, `-o <PATH>`).
pub struct ValueOption<T, A = Required> {
    spec: OptionSpec,
    decode: DecodeFunction<T>,
    marker: PhantomData<A>,
}

/// Define a required named option taking a value.
pub fn option<T>(
    name: impl Into<OptionName>,
    metavar: &'static str,
) -> ValueOption<T, Required>
where
    T: Value,
{
    let atom_id = AtomId::next();
    let name = name.into();
    let spec = OptionSpec {
        value: ValueSpec::new(atom_id, metavar, T::possible_values()),
        name,
        visible_aliases: Vec::new(),
        hidden_aliases: Vec::new(),
        env: None,
        require_equals: false,
        global: false,
    };
    ValueOption {
        spec,
        decode: decode_required(atom_id, ValueTarget::Option(name)),
        marker: PhantomData,
    }
}

impl<T, A> ValueOption<T, A> {
    fn with_arity<U, NextArity>(
        mut self,
        arity: Arity,
        default_display: Option<String>,
        build_decode: impl FnOnce(AtomId, ValueTarget) -> DecodeFunction<U>,
    ) -> ValueOption<U, NextArity> {
        let atom_id = self.spec.value.atom_id;
        let target = ValueTarget::Option(self.spec.name);
        self.spec.value.arity = arity;
        if let Some(display) = default_display {
            self.spec.value.default_display = Some(display);
        }
        ValueOption {
            spec: self.spec,
            decode: build_decode(atom_id, target),
            marker: PhantomData,
        }
    }

    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.spec.value.help = Some(text.into());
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
        self.spec.value.hidden = true;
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
        self.spec.value.show_default = false;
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
        self.spec.value.completer =
            Some(Completer(Box::new(move |prefix| {
                callback(prefix).into_iter().map(Into::into).collect()
            })));
        self
    }
}

impl<T> ValueOption<T, Required>
where
    T: Value,
{
    pub fn default(self, value: T) -> ValueOption<T, Defaulted>
    where
        T: Clone,
    {
        let display = value.default_text();
        self.with_arity(Arity::Defaulted, display, |atom_id, target| {
            decode_default(atom_id, target, value)
        })
    }

    pub fn default_with(
        self,
        fallback: impl Fn() -> T + 'static,
    ) -> ValueOption<T, Defaulted> {
        self.with_arity(Arity::Defaulted, None, |atom_id, target| {
            decode_default_with(atom_id, target, fallback)
        })
    }

    pub fn optional(self) -> ValueOption<Option<T>, Optional> {
        self.with_arity(Arity::Optional, None, decode_optional)
    }

    pub fn many(self) -> ValueOption<Vec<T>, ZeroOrMore> {
        self.with_arity(Arity::ZeroOrMore, None, decode_many)
    }

    pub fn one_or_more(self) -> ValueOption<Vec<T>, OneOrMore> {
        self.with_arity(Arity::OneOrMore, None, decode_one_or_more)
    }
}

impl<T> ValueOption<Vec<T>, OneOrMore>
where
    T: Value,
{
    pub fn optional(self) -> ValueOption<Option<Vec<T>>, Optional> {
        self.with_arity(
            Arity::ZeroOrMore,
            None,
            decode_one_or_more_optional,
        )
    }
}

impl<T, A> ValueOption<T, A>
where
    T: 'static,
{
    pub fn parser(self) -> Parser<T> {
        Parser {
            schema: Schema::Option(self.spec),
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

impl<T, A> IntoParser<T> for ValueOption<T, A>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        self.parser()
    }
}

/// Positional argument (`<GAME_DIR>`, `[PATH]...`).
pub struct Positional<T, A = Required> {
    spec: PositionalSpec,
    decode: DecodeFunction<T>,
    marker: PhantomData<A>,
}

/// Define a required positional argument.
pub fn positional<T>(metavar: &'static str) -> Positional<T, Required>
where
    T: Value,
{
    let atom_id = AtomId::next();
    let spec = PositionalSpec {
        value: ValueSpec::new(atom_id, metavar, T::possible_values()),
        dash_dash_mode: DashDashMode::Any,
    };
    Positional {
        spec,
        decode: decode_required(atom_id, ValueTarget::Argument(metavar)),
        marker: PhantomData,
    }
}

impl<T, A> Positional<T, A> {
    fn with_arity<U, NextArity>(
        mut self,
        arity: Arity,
        default_display: Option<String>,
        build_decode: impl FnOnce(AtomId, ValueTarget) -> DecodeFunction<U>,
    ) -> Positional<U, NextArity> {
        let atom_id = self.spec.value.atom_id;
        let target = ValueTarget::Argument(self.spec.value.metavar);
        self.spec.value.arity = arity;
        if let Some(display) = default_display {
            self.spec.value.default_display = Some(display);
        }
        Positional {
            spec: self.spec,
            decode: build_decode(atom_id, target),
            marker: PhantomData,
        }
    }

    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.spec.value.help = Some(text.into());
        self
    }

    #[must_use]
    pub fn hide(mut self) -> Self {
        self.spec.value.hidden = true;
        self
    }

    #[must_use]
    pub fn hide_default(mut self) -> Self {
        self.spec.value.show_default = false;
        self
    }

    /// Match only positional tokens appearing after `--`.
    #[must_use]
    pub fn after_dash_dash(mut self) -> Self {
        self.spec.dash_dash_mode = DashDashMode::AfterDashDash;
        self
    }

    /// Match only positional tokens appearing before `--`.
    #[must_use]
    pub fn before_dash_dash(mut self) -> Self {
        self.spec.dash_dash_mode = DashDashMode::BeforeDashDash;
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
        self.spec.value.completer =
            Some(Completer(Box::new(move |prefix| {
                callback(prefix).into_iter().map(Into::into).collect()
            })));
        self
    }
}

impl<T> Positional<T, Required>
where
    T: Value,
{
    pub fn default(self, value: T) -> Positional<T, Defaulted>
    where
        T: Clone,
    {
        let display = value.default_text();
        self.with_arity(Arity::Defaulted, display, |atom_id, target| {
            decode_default(atom_id, target, value)
        })
    }

    pub fn default_with(
        self,
        fallback: impl Fn() -> T + 'static,
    ) -> Positional<T, Defaulted> {
        self.with_arity(Arity::Defaulted, None, |atom_id, target| {
            decode_default_with(atom_id, target, fallback)
        })
    }

    pub fn optional(self) -> Positional<Option<T>, Optional> {
        self.with_arity(Arity::Optional, None, decode_optional)
    }

    pub fn many(self) -> Positional<Vec<T>, ZeroOrMore> {
        self.with_arity(Arity::ZeroOrMore, None, decode_many)
    }

    pub fn one_or_more(self) -> Positional<Vec<T>, OneOrMore> {
        self.with_arity(Arity::OneOrMore, None, decode_one_or_more)
    }
}

impl<T> Positional<Vec<T>, OneOrMore>
where
    T: Value,
{
    pub fn optional(self) -> Positional<Option<Vec<T>>, Optional> {
        self.with_arity(
            Arity::ZeroOrMore,
            None,
            decode_one_or_more_optional,
        )
    }
}

impl<T, A> Positional<T, A>
where
    T: 'static,
{
    pub fn parser(self) -> Parser<T> {
        Parser {
            schema: Schema::Positional(self.spec),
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

impl<T, A> IntoParser<T> for Positional<T, A>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        self.parser()
    }
}

/// Produce `value` without consuming CLI arguments.
pub fn constant<T>(value: T) -> Parser<T>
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
    push_flattened_schema(&mut schemas, left_parser.schema);
    push_flattened_schema(&mut schemas, right_parser.schema);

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

fn push_flattened_schema(schemas: &mut Vec<Schema>, schema: Schema) {
    match schema {
        Schema::Empty => {}
        Schema::All(children) => schemas.extend(children),
        Schema::Flag(spec) => schemas.push(Schema::Flag(spec)),
        Schema::Option(spec) => schemas.push(Schema::Option(spec)),
        Schema::Positional(spec) => schemas.push(Schema::Positional(spec)),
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

struct OneOfBranch<T> {
    match_set: MatchSet,
    label: String,
    can_match_empty: bool,
    decode: DecodeFunction<T>,
}

/// Choose exactly one branch from `branches`.
pub fn one_of<T, I>(branches: I) -> Parser<T>
where
    T: 'static,
    I: IntoIterator,
    I::Item: IntoParser<T>,
{
    let mut schemas = Vec::new();
    let mut compiled_branches = Vec::new();

    for branch in branches {
        let parser = branch.into_parser();
        compiled_branches.push(OneOfBranch {
            match_set: MatchSet::from_schema(&parser.schema),
            label: parser.schema.describe_branch(),
            can_match_empty: parser.schema.can_match_empty(),
            decode: parser.decode,
        });
        schemas.push(parser.schema);
    }

    Parser::new(Schema::OneOf(schemas), move |matches| {
        let matched_branches: Vec<&OneOfBranch<T>> = compiled_branches
            .iter()
            .filter(|branch| branch.match_set.any_matched(matches))
            .collect();

        match matched_branches.as_slice() {
            [branch] => (branch.decode)(matches),
            [] => {
                let mut combined_errors: Option<DecodeErrors> = None;
                for branch in &compiled_branches {
                    if branch.can_match_empty {
                        match (branch.decode)(matches) {
                            Ok(value) => return Ok(value),
                            Err(error) => {
                                combined_errors =
                                    Some(match combined_errors {
                                        Some(existing) => {
                                            existing.merge(error)
                                        }
                                        None => error,
                                    });
                            }
                        }
                    }
                }
                if let Some(errors) = combined_errors {
                    return Err(errors);
                }
                let choices: Vec<&str> = compiled_branches
                    .iter()
                    .map(|branch| branch.label.as_str())
                    .collect();
                Err(DecodeErrors::single(format!(
                    "expected one of {}",
                    choices.join(", ")
                )))
            }
            [first, second] => Err(DecodeErrors::single(format!(
                "{} and {} cannot be used together",
                first.label, second.label
            ))),
            [preceding @ .., last] => {
                let preceding_labels = preceding
                    .iter()
                    .map(|branch| branch.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(DecodeErrors::single(format!(
                    "{preceding_labels}, and {} cannot be used together",
                    last.label
                )))
            }
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitStream {
    Stdout,
    Stderr,
}

/// Early termination outcome (`--help`, `--version`, completion, or parse error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlyExit {
    stream: ExitStream,
    plain: String,
    colored: Option<String>,
}

impl EarlyExit {
    pub(crate) fn stdout(plain: String) -> Self {
        Self {
            stream: ExitStream::Stdout,
            plain,
            colored: None,
        }
    }

    pub(crate) fn stdout_styled(rendered: RenderedText) -> Self {
        Self {
            stream: ExitStream::Stdout,
            plain: rendered.plain,
            colored: Some(rendered.colored),
        }
    }

    pub(crate) fn stderr_styled(rendered: RenderedText) -> Self {
        Self {
            stream: ExitStream::Stderr,
            plain: rendered.plain,
            colored: Some(rendered.colored),
        }
    }

    pub const fn exit_code(&self) -> ExitCode {
        match self.stream {
            ExitStream::Stdout => ExitCode::SUCCESS,
            ExitStream::Stderr => ExitCode::FAILURE,
        }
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
        let write_result = match self.stream {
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
        if write_result.is_err() {
            return self.exit_code();
        }
        self.exit_code()
    }
}

/// Top-level command or subcommand definition.
pub struct Command<T> {
    spec: CommandSpec,
    decode: DecodeFunction<T>,
}

impl<T> Command<T> {
    pub(crate) const fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn error_exit(
        &self,
        messages: &[String],
        scope: Option<&ResolvedScope<'_>>,
    ) -> EarlyExit {
        EarlyExit::stderr_styled(help::render_error(
            messages,
            scope,
            self.spec.name,
        ))
    }
}

impl Command<()> {
    pub fn new(name: impl Into<CommandName>) -> Self {
        let command_name = name.into();
        Self {
            spec: CommandSpec {
                command_id: CommandId::next(),
                name: command_name.name,
                short: command_name.short,
                aliases: Vec::new(),
                about: None,
                version: None,
                help_if_empty: false,
                multicall: false,
                has_completion: false,
                schema: Schema::Empty,
            },
            decode: Box::new(|_| Ok(())),
        }
    }
}

impl<T> Command<T>
where
    T: 'static,
{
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
        self.spec.multicall = true;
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
    pub fn completion_command(mut self) -> Self {
        self.spec.has_completion = true;
        self
    }

    /// Attach an argument/subcommand parser to this command.
    pub fn parser<U>(mut self, parser: impl IntoParser<U>) -> Command<U>
    where
        U: 'static,
    {
        let parser = parser.into_parser();
        self.spec.schema = parser.schema;
        Command {
            spec: self.spec,
            decode: parser.decode,
        }
    }

    /// Attach a fixed value with no additional arguments.
    pub fn value<U>(self, value: U) -> Command<U>
    where
        U: Clone + 'static,
    {
        self.parser(constant(value))
    }

    pub fn map<U>(self, mapper: impl Fn(T) -> U + 'static) -> Command<U>
    where
        U: 'static,
    {
        let inner_decode = self.decode;
        Command {
            spec: self.spec,
            decode: Box::new(move |matches| {
                inner_decode(matches).map(&mapper)
            }),
        }
    }

    /// Parse arguments from `std::env::args_os()`.
    pub fn parse_process(&self) -> Result<T, EarlyExit> {
        let mut environment_args = std::env::args_os();
        let argv0 = environment_args
            .next()
            .unwrap_or_else(|| OsString::from(self.spec.name));
        let raw_args: Vec<OsString> = environment_args.collect();

        if let Some(shell_value) = std::env::var_os(COMPLETION_ENV_VAR)
            && let Ok(shell) = Shell::parse(&shell_value)
        {
            let candidates = self.complete(argv0, raw_args);
            let output = complete::format_candidates(&candidates, shell);
            return Err(EarlyExit::stdout(output));
        }

        self.parse_args_with_argv0(argv0, raw_args)
    }

    /// Parse explicit argument tokens using this command's configured name as `argv[0]`.
    pub fn parse_args<I, S>(&self, args: I) -> Result<T, EarlyExit>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.parse_args_with_argv0(self.spec.name, args)
    }

    /// Parse explicit `argv[0]` and argument tokens (useful for multicall tests).
    pub fn parse_args_with_argv0<I, S>(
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
        let completion_command =
            complete::builtin_completion_command(&self.spec);
        let completion_spec =
            completion_command.as_ref().map(Command::spec);

        match engine::parse_raw(
            &self.spec,
            completion_spec,
            argv0.as_ref(),
            &collected_args,
        ) {
            Ok(ParseOutcome::Matched { matches, scope }) => {
                if let Some(completion) = &completion_command
                    && let Some((matched_command_id, subcommand_matches)) =
                        &matches.subcommand
                    && *matched_command_id == completion.spec.command_id
                {
                    return match (completion.decode)(subcommand_matches) {
                        Ok(script) => Err(EarlyExit::stdout(script)),
                        Err(errors) => Err(self
                            .error_exit(errors.messages(), Some(&scope))),
                    };
                }

                (self.decode)(&matches).map_err(|errors| {
                    self.error_exit(errors.messages(), Some(&scope))
                })
            }
            Ok(ParseOutcome::Help(scope)) => {
                Err(EarlyExit::stdout_styled(help::render_help(&scope)))
            }
            Ok(ParseOutcome::Version { name, version }) => {
                Err(EarlyExit::stdout(format!("{name} {version}\n")))
            }
            Err(failure) => {
                Err(self
                    .error_exit(&failure.errors, failure.scope.as_deref()))
            }
        }
    }

    /// Parse `std::env::args_os()` or emit diagnostics and exit the process.
    pub fn parse_or_exit(&self) -> T {
        match self.parse_process() {
            Ok(value) => value,
            Err(early_exit) => {
                let exit_code = early_exit.emit();
                if exit_code == ExitCode::SUCCESS {
                    std::process::exit(0);
                }
                std::process::exit(1);
            }
        }
    }

    /// Render a shell completion script for this command (plus multicall applets if enabled).
    pub fn completion_script(&self, shell: Shell) -> String {
        complete::root_script(&self.spec, shell)
    }

    /// Render a shell completion script targeting one named subcommand.
    pub fn subcommand_completion_script(
        &self,
        subcommand: &str,
        shell: Shell,
    ) -> Option<String> {
        complete::subcommand_script(&self.spec, subcommand, shell)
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
            argv0.as_ref(),
            &collected_words,
        )
    }
}

struct CommandGroup<T> {
    heading: Option<&'static str>,
    commands: Vec<Command<T>>,
}

/// Builder for grouped or flat subcommand sets.
pub struct Subcommands<T> {
    groups: Vec<CommandGroup<T>>,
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
    pub fn command(mut self, command: Command<T>) -> Self {
        if let Some(CommandGroup {
            heading: None,
            commands,
        }) = self.groups.last_mut()
        {
            commands.push(command);
        } else {
            self.groups.push(CommandGroup {
                heading: None,
                commands: vec![command],
            });
        }
        self
    }

    #[must_use]
    pub fn group(
        mut self,
        heading: &'static str,
        commands: impl IntoIterator<Item = Command<T>>,
    ) -> Self {
        self.groups.push(CommandGroup {
            heading: Some(heading),
            commands: commands.into_iter().collect(),
        });
        self
    }
}

impl<T> IntoParser<T> for Subcommands<T>
where
    T: 'static,
{
    fn into_parser(self) -> Parser<T> {
        let mut group_specs = Vec::new();
        let mut decoders: Vec<(CommandId, DecodeFunction<T>)> = Vec::new();

        for group in self.groups {
            let mut command_specs = Vec::new();
            for command in group.commands {
                decoders.push((command.spec.command_id, command.decode));
                command_specs.push(command.spec);
            }
            group_specs.push(CommandGroupSpec {
                heading: group.heading,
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
    I: IntoIterator<Item = Command<T>>,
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
