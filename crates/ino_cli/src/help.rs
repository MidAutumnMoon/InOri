use std::fmt;

use ino_color::AnsiSgr as _;
use ino_color::fg;
use ino_color::style;
use unicode_width::UnicodeWidthStr as _;

use crate::COMPLETION_ABOUT;
use crate::COMPLETION_COMMAND;
use crate::HELP_DESCRIPTION;
use crate::HELP_FLAG;
use crate::HELP_LONG;
use crate::HELP_SHORT;
use crate::OptionName;
use crate::VERSION_DESCRIPTION;
use crate::VERSION_LONG;
use crate::VERSION_SHORT;
use crate::schema::Arity;
use crate::schema::CommandGroupSpec;
use crate::schema::DashDashMode;
use crate::schema::FlagSpec;
use crate::schema::OptionSpec;
use crate::schema::PositionalSpec;
use crate::schema::ResolvedScope;
use crate::schema::Schema;
use crate::schema::ScopeSpecs;
use crate::schema::ValueSpec;

const ROW_INDENT: &str = "    ";
const COLUMN_GAP: usize = 2;
const MAX_INLINE_OPTIONAL_OPTIONS: usize = 2;

pub struct RenderedText {
    pub plain: String,
    pub colored: String,
}

#[derive(Clone, Copy)]
enum TextStyle {
    Heading,
    Syntax,
    Dim,
    Error,
}

struct StyledWriter {
    plain: String,
    colored: String,
}

impl StyledWriter {
    fn new() -> Self {
        Self {
            plain: String::new(),
            colored: String::new(),
        }
    }

    fn push_plain(&mut self, text: &str) {
        self.plain.push_str(text);
        self.colored.push_str(text);
    }

    fn push_styled(&mut self, text_style: TextStyle, text: &str) {
        if text.is_empty() {
            return;
        }
        self.plain.push_str(text);
        push_style_prefix(&mut self.colored, text_style);
        self.colored.push_str(text);
        write_formatted(
            &mut self.colored,
            format_args!("\x1b[{}m", style::Reset::ATTR),
        );
    }

    fn push_heading(&mut self, heading: &str) {
        self.push_styled(TextStyle::Heading, heading);
    }

    fn push_syntax(&mut self, syntax: &str) {
        self.push_styled(TextStyle::Syntax, syntax);
    }

    fn push_dim(&mut self, text: &str) {
        self.push_styled(TextStyle::Dim, text);
    }

    fn push_error(&mut self, text: &str) {
        self.push_styled(TextStyle::Error, text);
    }

    fn newline(&mut self) {
        self.push_plain("\n");
    }

    fn finish(self) -> RenderedText {
        RenderedText {
            plain: self.plain,
            colored: self.colored,
        }
    }
}

fn write_formatted(buffer: &mut String, args: fmt::Arguments<'_>) {
    if fmt::write(buffer, args).is_err() {
        // String::write_fmt is infallible.
    }
}

fn push_style_prefix(output: &mut String, text_style: TextStyle) {
    match text_style {
        TextStyle::Heading => write_formatted(
            output,
            format_args!(
                "\x1b[{};{}m",
                fg::Yellow::ATTR,
                style::Bold::ATTR
            ),
        ),
        TextStyle::Syntax => {
            write_formatted(
                output,
                format_args!("\x1b[{}m", fg::Green::ATTR),
            );
        }
        TextStyle::Dim => {
            write_formatted(
                output,
                format_args!("\x1b[{}m", style::Dim::ATTR),
            );
        }
        TextStyle::Error => write_formatted(
            output,
            format_args!("\x1b[{};{}m", fg::Red::ATTR, style::Bold::ATTR),
        ),
    }
}

pub fn render_error(
    messages: &[String],
    scope: Option<&ResolvedScope<'_>>,
    fallback_command_name: &str,
) -> RenderedText {
    let mut writer = StyledWriter::new();
    for message in messages {
        writer.push_error("Error:");
        writer.push_plain(" ");
        writer.push_plain(message);
        writer.newline();
    }
    writer.newline();

    let command_display = scope.map_or_else(
        || fallback_command_name.to_owned(),
        |resolved_scope| {
            write_usage_line(&mut writer, resolved_scope);
            resolved_scope.path.join(" ")
        },
    );
    writer.push_plain(&format!(
        "Try `{command_display} {HELP_FLAG}` for more information.\n"
    ));

    writer.finish()
}

pub fn render_help(scope: &ResolvedScope<'_>) -> RenderedText {
    let command = scope.command;
    let globals = &scope.globals;
    let mut writer = StyledWriter::new();

    if let Some(about) = &command.about {
        writer.push_plain(about.trim_end());
        writer.push_plain("\n\n");
    }

    let include_completion = scope.is_root && command.has_completion;
    let mut subcommand_groups = Vec::new();
    command
        .schema
        .collect_subcommand_groups(&mut subcommand_groups);

    write_usage_line(&mut writer, scope);

    let mut positional_specs = Vec::new();
    command
        .schema
        .collect_positional_specs(&mut positional_specs);
    let positional_rows: Vec<HelpRow> = positional_specs
        .into_iter()
        .filter(|spec| !spec.value.hidden)
        .map(positional_row)
        .collect();
    if !positional_rows.is_empty() {
        writer.newline();
        writer.push_heading("Arguments:");
        writer.newline();
        write_rows(&mut writer, &positional_rows);
    }

    let mut ungrouped_options = Vec::new();
    let mut grouped_sections: Vec<OptionSection> = Vec::new();
    collect_option_sections(
        &command.schema,
        None,
        &mut ungrouped_options,
        &mut grouped_sections,
    );

    for entry in &globals.flags {
        if !entry.spec.hidden {
            ungrouped_options.push(flag_row(entry.spec));
        }
    }
    for entry in &globals.options {
        if !entry.spec.value.hidden {
            ungrouped_options.push(option_row(entry.spec));
        }
    }

    let local_specs = ScopeSpecs::for_local(&command.schema);
    let help_name = if local_specs.has_short(HELP_SHORT)
        || globals.has_short(HELP_SHORT)
    {
        OptionName::from(HELP_LONG)
    } else {
        OptionName::from((HELP_SHORT, HELP_LONG))
    };
    ungrouped_options.push(HelpRow {
        syntax: help_name.display_help(),
        description: HELP_DESCRIPTION.to_owned(),
        metadata: Vec::new(),
    });
    if command.version.is_some() {
        let version_name = if local_specs.has_short(VERSION_SHORT)
            || globals.has_short(VERSION_SHORT)
        {
            OptionName::from(VERSION_LONG)
        } else {
            OptionName::from((VERSION_SHORT, VERSION_LONG))
        };
        ungrouped_options.push(HelpRow {
            syntax: version_name.display_help(),
            description: VERSION_DESCRIPTION.to_owned(),
            metadata: Vec::new(),
        });
    }

    writer.newline();
    writer.push_heading("Options:");
    writer.newline();
    write_rows(&mut writer, &ungrouped_options);

    for section in grouped_sections {
        if !section.rows.is_empty() {
            writer.newline();
            writer.push_heading(&format!("{}:", section.heading));
            writer.newline();
            write_rows(&mut writer, &section.rows);
        }
    }

    render_command_sections(
        &mut writer,
        &subcommand_groups,
        include_completion,
    );

    writer.finish()
}

struct HelpRow {
    syntax: String,
    description: String,
    metadata: Vec<String>,
}

struct OptionSection {
    heading: &'static str,
    rows: Vec<HelpRow>,
}

struct ValueSyntax {
    metavar: &'static str,
    require_equals: bool,
}

fn write_usage_line(writer: &mut StyledWriter, scope: &ResolvedScope<'_>) {
    writer.push_heading("Usage:");
    writer.push_plain(" ");
    writer.push_plain(&scope.path.join(" "));
    let usage = render_usage(&scope.command.schema, &scope.globals);
    if !usage.is_empty() {
        writer.push_plain(" ");
        writer.push_plain(&usage);
    }
    writer.newline();
}

fn write_rows(writer: &mut StyledWriter, rows: &[HelpRow]) {
    let max_syntax_width =
        rows.iter().map(|row| row.syntax.width()).max().unwrap_or(0);
    for row in rows {
        writer.push_plain(ROW_INDENT);
        writer.push_syntax(&row.syntax);

        if !row.description.is_empty() || !row.metadata.is_empty() {
            let padding = max_syntax_width
                .saturating_sub(row.syntax.width())
                + COLUMN_GAP;
            for _ in 0..padding {
                writer.push_plain(" ");
            }
            let mut needs_space = if row.description.is_empty() {
                false
            } else {
                writer.push_plain(&row.description);
                true
            };
            for tag in &row.metadata {
                if needs_space {
                    writer.push_plain(" ");
                }
                writer.push_dim(tag);
                needs_space = true;
            }
        }
        writer.newline();
    }
}

fn render_command_sections(
    writer: &mut StyledWriter,
    groups: &[&CommandGroupSpec],
    include_completion: bool,
) {
    if groups.is_empty() {
        if include_completion {
            writer.newline();
            writer.push_heading("Commands:");
            writer.newline();
            write_rows(writer, &[completion_help_row()]);
        }
        return;
    }

    let has_named_groups =
        groups.iter().any(|group| group.heading.is_some());
    for (index, group) in groups.iter().enumerate() {
        let mut rows = group_command_rows(group);
        let is_last = index + 1 == groups.len();
        if include_completion && !has_named_groups && is_last {
            rows.push(completion_help_row());
        }
        if rows.is_empty() {
            continue;
        }
        writer.newline();
        let heading = group.heading.unwrap_or("Commands");
        writer.push_heading(&format!("{heading}:"));
        writer.newline();
        write_rows(writer, &rows);
    }
    if include_completion && has_named_groups {
        writer.newline();
        writer.push_heading("Shell integration:");
        writer.newline();
        write_rows(writer, &[completion_help_row()]);
    }
}

fn completion_help_row() -> HelpRow {
    HelpRow {
        syntax: COMPLETION_COMMAND.to_owned(),
        description: COMPLETION_ABOUT.to_owned(),
        metadata: Vec::new(),
    }
}

fn group_command_rows(group: &CommandGroupSpec) -> Vec<HelpRow> {
    group
        .commands
        .iter()
        .map(|command| {
            let mut syntax = command.name.to_owned();
            if let Some(short) = command.short {
                write_formatted(&mut syntax, format_args!(", {short}"));
            }
            for alias in &command.aliases {
                write_formatted(&mut syntax, format_args!(", {alias}"));
            }
            let description = command
                .about
                .as_deref()
                .and_then(|text| text.lines().next())
                .unwrap_or("")
                .to_owned();
            HelpRow {
                syntax,
                description,
                metadata: Vec::new(),
            }
        })
        .collect()
}

fn collect_option_sections(
    schema: &Schema,
    current_group: Option<&'static str>,
    ungrouped: &mut Vec<HelpRow>,
    grouped: &mut Vec<OptionSection>,
) {
    match schema {
        Schema::Empty | Schema::Positional(_) | Schema::Subcommands(_) => {
        }
        Schema::Flag(spec) => {
            if !spec.hidden {
                push_option_row(
                    current_group,
                    flag_row(spec),
                    ungrouped,
                    grouped,
                );
            }
        }
        Schema::Option(spec) => {
            if !spec.value.hidden {
                push_option_row(
                    current_group,
                    option_row(spec),
                    ungrouped,
                    grouped,
                );
            }
        }
        Schema::All(items) | Schema::OneOf(items) => {
            for item in items {
                collect_option_sections(
                    item,
                    current_group,
                    ungrouped,
                    grouped,
                );
            }
        }
        Schema::Group { title, inner } => {
            collect_option_sections(
                inner,
                Some(title),
                ungrouped,
                grouped,
            );
        }
        Schema::Optional(inner) => {
            collect_option_sections(
                inner,
                current_group,
                ungrouped,
                grouped,
            );
        }
    }
}

fn push_option_row(
    title: Option<&'static str>,
    row: HelpRow,
    ungrouped: &mut Vec<HelpRow>,
    grouped: &mut Vec<OptionSection>,
) {
    let Some(heading) = title else {
        ungrouped.push(row);
        return;
    };
    if let Some(section) = grouped
        .iter_mut()
        .find(|existing| existing.heading == heading)
    {
        section.rows.push(row);
    } else {
        grouped.push(OptionSection {
            heading,
            rows: vec![row],
        });
    }
}

fn format_named_syntax(
    name: OptionName,
    visible_aliases: &[&'static str],
    value_syntax: Option<&ValueSyntax>,
) -> String {
    let mut syntax = name.display_help();
    for alias in visible_aliases {
        write_formatted(&mut syntax, format_args!(", --{alias}"));
    }
    if let Some(&ValueSyntax {
        metavar,
        require_equals,
    }) = value_syntax
    {
        if require_equals {
            write_formatted(&mut syntax, format_args!("=<{metavar}>"));
        } else {
            write_formatted(&mut syntax, format_args!(" <{metavar}>"));
        }
    }
    syntax
}

fn push_value_metadata(value: &ValueSpec, metadata: &mut Vec<String>) {
    if !value.possible_values.is_empty() {
        metadata.push(format!(
            "[possible values: {}]",
            value.possible_values.join(", ")
        ));
    }
    if value.show_default
        && let Some(default) = &value.default_display
    {
        metadata.push(format!("[default: {default}]"));
    }
}

fn flag_row(spec: &FlagSpec) -> HelpRow {
    let mut metadata = Vec::new();
    if let Some(flag_env) = spec.env {
        metadata.push(format!("[env: {}]", flag_env.env_var()));
    }
    HelpRow {
        syntax: format_named_syntax(
            spec.name,
            &spec.visible_aliases,
            None,
        ),
        description: spec.help.clone().unwrap_or_default(),
        metadata,
    }
}

fn option_row(spec: &OptionSpec) -> HelpRow {
    let mut metadata = Vec::new();
    if let Some(env_var) = spec.env {
        metadata.push(format!("[env: {env_var}]"));
    }
    push_value_metadata(&spec.value, &mut metadata);
    HelpRow {
        syntax: format_named_syntax(
            spec.name,
            &spec.visible_aliases,
            Some(&ValueSyntax {
                metavar: spec.value.metavar,
                require_equals: spec.require_equals,
            }),
        ),
        description: spec.value.help.clone().unwrap_or_default(),
        metadata,
    }
}

fn positional_row(spec: &PositionalSpec) -> HelpRow {
    let mut metadata = Vec::new();
    push_value_metadata(&spec.value, &mut metadata);
    HelpRow {
        syntax: format_positional_usage(spec, false),
        description: spec.value.help.clone().unwrap_or_default(),
        metadata,
    }
}

fn format_positional_usage(
    spec: &PositionalSpec,
    force_optional: bool,
) -> String {
    let effective_arity = if force_optional {
        match spec.value.arity {
            Arity::Required | Arity::Optional | Arity::Defaulted => {
                Arity::Optional
            }
            Arity::ZeroOrMore | Arity::OneOrMore => Arity::ZeroOrMore,
        }
    } else {
        spec.value.arity
    };
    let metavar = spec.value.metavar;
    let base_usage = match effective_arity {
        Arity::Required => format!("<{metavar}>"),
        Arity::Optional | Arity::Defaulted => format!("[{metavar}]"),
        Arity::ZeroOrMore => format!("[{metavar}]..."),
        Arity::OneOrMore => format!("<{metavar}>..."),
    };
    if spec.dash_dash_mode == DashDashMode::AfterDashDash {
        match effective_arity {
            Arity::Optional | Arity::Defaulted | Arity::ZeroOrMore => {
                format!("[-- {}]", base_usage.trim_matches(['[', ']']))
            }
            Arity::Required | Arity::OneOrMore => {
                format!("-- {base_usage}")
            }
        }
    } else {
        base_usage
    }
}

fn render_usage(schema: &Schema, globals: &ScopeSpecs<'_>) -> String {
    let optional_named_count = count_optional_named(schema, false)
        + globals
            .flags
            .iter()
            .filter(|entry| !entry.spec.hidden)
            .count()
        + globals
            .options
            .iter()
            .filter(|entry| !entry.spec.value.hidden)
            .count();

    let summarize_optional_options = optional_named_count
        > MAX_INLINE_OPTIONAL_OPTIONS
        || schema.has_subcommands();

    let mut parts = Vec::new();
    if summarize_optional_options && optional_named_count > 0 {
        parts.push("[OPTIONS]".to_owned());
    }
    collect_usage_parts(
        schema,
        summarize_optional_options,
        false,
        &mut parts,
    );
    parts.join(" ")
}

fn count_optional_named(schema: &Schema, inside_optional: bool) -> usize {
    match schema {
        Schema::Empty
        | Schema::Positional(_)
        | Schema::Subcommands(_)
        | Schema::OneOf(_) => 0,
        Schema::Flag(spec) => usize::from(
            !spec.hidden && (inside_optional || !spec.required),
        ),
        Schema::Option(spec) => usize::from(
            !spec.value.hidden
                && (inside_optional || !spec.value.arity.is_required()),
        ),
        Schema::All(items) => items
            .iter()
            .map(|item| count_optional_named(item, inside_optional))
            .sum(),
        Schema::Group { inner, .. } => {
            count_optional_named(inner, inside_optional)
        }
        Schema::Optional(inner) => count_optional_named(inner, true),
    }
}

fn collect_usage_parts(
    schema: &Schema,
    summarize_optional_options: bool,
    inside_optional: bool,
    parts: &mut Vec<String>,
) {
    match schema {
        Schema::Empty => {}
        Schema::Flag(spec) => {
            if spec.hidden {
                return;
            }
            if spec.required && !inside_optional {
                parts.push(spec.name.display_short_or_long());
            } else if !summarize_optional_options {
                parts.push(format!(
                    "[{}]",
                    spec.name.display_short_or_long()
                ));
            } else {
                // Summarized into [OPTIONS].
            }
        }
        Schema::Option(spec) => {
            if spec.value.hidden {
                return;
            }
            let separator = if spec.require_equals { "=" } else { " " };
            let token = format!(
                "{}{separator}<{}>",
                spec.name.display_short_or_long(),
                spec.value.metavar
            );
            let is_optional =
                inside_optional || !spec.value.arity.is_required();
            if is_optional {
                if !summarize_optional_options {
                    parts.push(format!("[{token}]"));
                }
            } else {
                parts.push(token);
            }
        }
        Schema::Positional(spec) => {
            if !spec.value.hidden {
                parts.push(format_positional_usage(spec, inside_optional));
            }
        }
        Schema::All(items) => {
            for item in items {
                collect_usage_parts(
                    item,
                    summarize_optional_options,
                    inside_optional,
                    parts,
                );
            }
        }
        Schema::OneOf(items) => {
            let mut branches = Vec::new();
            for item in items {
                let mut branch_parts = Vec::new();
                collect_usage_parts(item, false, false, &mut branch_parts);
                if !branch_parts.is_empty() {
                    branches.push(branch_parts.join(" "));
                }
            }
            if branches.len() == 1 {
                if let Some(single_branch) = branches.into_iter().next() {
                    if inside_optional {
                        parts.push(format!("[{single_branch}]"));
                    } else {
                        parts.push(single_branch);
                    }
                }
            } else if !branches.is_empty() {
                let joined_branches = branches.join(" | ");
                if inside_optional {
                    parts.push(format!("[{joined_branches}]"));
                } else {
                    parts.push(format!("({joined_branches})"));
                }
            } else {
                // Empty alternative set produces no usage token.
            }
        }
        Schema::Subcommands(_) => {
            if inside_optional {
                parts.push("[COMMAND] [ARGS]...".to_owned());
            } else {
                parts.push("<COMMAND> [ARGS]...".to_owned());
            }
        }
        Schema::Group { inner, .. } => {
            collect_usage_parts(
                inner,
                summarize_optional_options,
                inside_optional,
                parts,
            );
        }
        Schema::Optional(inner) => {
            collect_usage_parts(
                inner,
                summarize_optional_options,
                true,
                parts,
            );
        }
    }
}
