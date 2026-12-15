use ino_color::AnsiSgr as _;
use ino_color::fg;
use ino_color::style;
use unicode_width::UnicodeWidthStr as _;

use crate::ANSI_RESET;
use crate::COMPLETION_ABOUT;
use crate::COMPLETION_COMMAND;
use crate::HELP_LONG;
use crate::HELP_SHORT;
use crate::Name;
use crate::VERSION_LONG;
use crate::VERSION_SHORT;
use crate::schema::Arity;
use crate::schema::CmdGroupSpec;
use crate::schema::CmdSpec;
use crate::schema::FlagSpec;
use crate::schema::NamedSpecs;
use crate::schema::OptSpec;
use crate::schema::PosSpec;
use crate::schema::Schema;
use crate::schema::StrictMode;
use crate::schema::SubcommandsSpec;
use crate::schema::push_fmt;

const INDENT: &str = "    ";
const COLUMN_GAP: usize = 2;
const MAX_INLINE_OPTIONAL_OPTIONS: usize = 2;

#[derive(Clone, Copy)]
enum TextStyle {
    Heading,
    Syntax,
    Dim,
}

struct HelpWriter {
    plain_text: String,
    styled_spans: Vec<(usize, usize, TextStyle)>,
}

impl HelpWriter {
    fn new() -> Self {
        Self {
            plain_text: String::new(),
            styled_spans: Vec::new(),
        }
    }

    fn push_plain(&mut self, text: &str) {
        self.plain_text.push_str(text);
    }

    fn push_styled(&mut self, text_style: TextStyle, text: &str) {
        let start = self.plain_text.len();
        self.plain_text.push_str(text);
        let end = self.plain_text.len();
        if start < end {
            self.styled_spans.push((start, end, text_style));
        }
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

    fn newline(&mut self) {
        self.push_plain("\n");
    }

    fn finish(self) -> (String, String) {
        let mut colored_text =
            String::with_capacity(self.plain_text.len());
        let mut offset = 0_usize;
        for (start, end, text_style) in &self.styled_spans {
            if let Some(plain_segment) =
                self.plain_text.get(offset..*start)
            {
                colored_text.push_str(plain_segment);
            }
            push_style_prefix(&mut colored_text, *text_style);
            if let Some(styled_text) = self.plain_text.get(*start..*end) {
                colored_text.push_str(styled_text);
            }
            colored_text.push_str(ANSI_RESET);
            offset = *end;
        }
        if let Some(remaining_text) = self.plain_text.get(offset..) {
            colored_text.push_str(remaining_text);
        }
        (self.plain_text, colored_text)
    }
}

fn push_style_prefix(output: &mut String, text_style: TextStyle) {
    match text_style {
        TextStyle::Heading => push_fmt(
            output,
            format_args!(
                "\x1b[{};{}m",
                fg::Yellow::ATTR,
                style::Bold::ATTR
            ),
        ),
        TextStyle::Syntax => {
            push_fmt(output, format_args!("\x1b[{}m", fg::Green::ATTR));
        }
        TextStyle::Dim => {
            push_fmt(output, format_args!("\x1b[{}m", style::Dim::ATTR));
        }
    }
}

pub fn render_help(
    command_path: &[String],
    cmd: &CmdSpec,
    is_root: bool,
    with_completion_command: bool,
    global_specs: &NamedSpecs<'_>,
) -> (String, String) {
    let mut writer = HelpWriter::new();

    if let Some(about) = &cmd.about {
        writer.push_plain(about.trim_end());
        writer.push_plain("\n\n");
    }

    writer.push_heading("Usage:");
    writer.push_plain(" ");
    writer.push_plain(&command_path.join(" "));
    let usage = render_usage(
        &cmd.schema,
        is_root && with_completion_command,
        global_specs,
    );
    if !usage.is_empty() {
        writer.push_plain(" ");
        writer.push_plain(&usage);
    }
    writer.newline();

    let mut positional_rows = Vec::new();
    collect_positional_rows(&cmd.schema, &mut positional_rows);
    if !positional_rows.is_empty() {
        writer.newline();
        writer.push_heading("Arguments:");
        writer.newline();
        write_rows(&mut writer, &positional_rows);
    }

    let mut sections: Vec<(Option<&'static str>, Vec<HelpRow>)> =
        Vec::new();
    collect_option_sections(&cmd.schema, None, &mut sections);

    let mut root_options = take_ungrouped_rows(&mut sections);
    for flag in &global_specs.flags {
        if !flag.hidden {
            root_options.push(flag_row(flag));
        }
    }
    for opt in &global_specs.options {
        if !opt.hidden {
            root_options.push(opt_row(opt));
        }
    }
    root_options.push(HelpRow {
        syntax: format!("-{HELP_SHORT}, --{HELP_LONG}"),
        description: "Print help".to_owned(),
        metadata: Vec::new(),
    });
    if cmd.version.is_some() {
        root_options.push(HelpRow {
            syntax: format!("-{VERSION_SHORT}, --{VERSION_LONG}"),
            description: "Print version".to_owned(),
            metadata: Vec::new(),
        });
    }

    writer.newline();
    writer.push_heading("Options:");
    writer.newline();
    write_rows(&mut writer, &root_options);

    for (title, rows) in sections {
        if let Some(heading) = title
            && !rows.is_empty()
        {
            writer.newline();
            writer.push_heading(&format!("{heading}:"));
            writer.newline();
            write_rows(&mut writer, &rows);
        }
    }

    render_command_sections(
        &mut writer,
        &cmd.schema,
        is_root && with_completion_command,
    );

    writer.finish()
}

struct HelpRow {
    syntax: String,
    description: String,
    metadata: Vec<String>,
}

fn write_rows(writer: &mut HelpWriter, rows: &[HelpRow]) {
    let width =
        rows.iter().map(|row| row.syntax.width()).max().unwrap_or(0);
    for row in rows {
        writer.push_plain(INDENT);
        writer.push_syntax(&row.syntax);

        let mut detail = row.description.clone();
        for tag in &row.metadata {
            if !detail.is_empty() {
                detail.push(' ');
            }
            detail.push_str(tag);
        }

        if !detail.is_empty() {
            let padding =
                width.saturating_sub(row.syntax.width()) + COLUMN_GAP;
            for _ in 0..padding {
                writer.push_plain(" ");
            }
            if row.description.is_empty() {
                writer.push_dim(&detail);
            } else {
                writer.push_plain(&row.description);
                for tag in &row.metadata {
                    writer.push_plain(" ");
                    writer.push_dim(tag);
                }
            }
        }
        writer.newline();
    }
}

fn take_ungrouped_rows(
    sections: &mut Vec<(Option<&'static str>, Vec<HelpRow>)>,
) -> Vec<HelpRow> {
    let mut ungrouped = Vec::new();
    let mut grouped_sections = Vec::new();
    for (title, rows) in sections.drain(..) {
        if title.is_none() {
            ungrouped.extend(rows);
        } else {
            grouped_sections.push((title, rows));
        }
    }
    *sections = grouped_sections;
    ungrouped
}

fn render_command_sections(
    writer: &mut HelpWriter,
    schema: &Schema,
    include_completion: bool,
) {
    let subcommands_spec = find_subcommands(schema);
    match subcommands_spec {
        Some(spec) => {
            let has_named_groups =
                spec.groups.iter().any(|group| group.heading.is_some());
            for (index, group) in spec.groups.iter().enumerate() {
                let mut rows = group_command_rows(group);
                let is_last = index + 1 == spec.groups.len();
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
        None if include_completion => {
            writer.newline();
            writer.push_heading("Commands:");
            writer.newline();
            write_rows(writer, &[completion_help_row()]);
        }
        None => {}
    }
}

fn completion_help_row() -> HelpRow {
    HelpRow {
        syntax: COMPLETION_COMMAND.to_owned(),
        description: COMPLETION_ABOUT.to_owned(),
        metadata: Vec::new(),
    }
}

fn group_command_rows(group: &CmdGroupSpec) -> Vec<HelpRow> {
    group
        .commands
        .iter()
        .map(|cmd| {
            let mut syntax = cmd.name.to_owned();
            if let Some(short) = cmd.short {
                push_fmt(&mut syntax, format_args!(", -{short}"));
            }
            for alias in &cmd.aliases {
                push_fmt(&mut syntax, format_args!(", {alias}"));
            }
            let description = cmd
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

fn find_subcommands(schema: &Schema) -> Option<&SubcommandsSpec> {
    match schema {
        Schema::Subcommands(spec) => Some(spec),
        Schema::All(items) | Schema::OneOf(items) => {
            items.iter().find_map(find_subcommands)
        }
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            find_subcommands(inner)
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Opt(_)
        | Schema::Pos(_) => None,
    }
}

fn collect_positional_rows(schema: &Schema, rows: &mut Vec<HelpRow>) {
    match schema {
        Schema::Pos(spec) if !spec.hidden => {
            rows.push(positional_row(spec));
        }
        Schema::All(items) | Schema::OneOf(items) => {
            for item in items {
                collect_positional_rows(item, rows);
            }
        }
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            collect_positional_rows(inner, rows);
        }
        Schema::Empty
        | Schema::Flag(_)
        | Schema::Opt(_)
        | Schema::Pos(_)
        | Schema::Subcommands(_) => {}
    }
}

fn collect_option_sections(
    schema: &Schema,
    current_group: Option<&'static str>,
    sections: &mut Vec<(Option<&'static str>, Vec<HelpRow>)>,
) {
    match schema {
        Schema::Empty | Schema::Pos(_) | Schema::Subcommands(_) => {}
        Schema::Flag(spec) => {
            if !spec.hidden {
                push_section_row(sections, current_group, flag_row(spec));
            }
        }
        Schema::Opt(spec) => {
            if !spec.hidden {
                push_section_row(sections, current_group, opt_row(spec));
            }
        }
        Schema::All(items) | Schema::OneOf(items) => {
            for item in items {
                collect_option_sections(item, current_group, sections);
            }
        }
        Schema::Group { title, inner } => {
            collect_option_sections(inner, Some(title), sections);
        }
        Schema::Optional(inner) => {
            collect_option_sections(inner, current_group, sections);
        }
    }
}

fn push_section_row(
    sections: &mut Vec<(Option<&'static str>, Vec<HelpRow>)>,
    title: Option<&'static str>,
    row: HelpRow,
) {
    if let Some((_, rows)) =
        sections.iter_mut().find(|(existing, _)| *existing == title)
    {
        rows.push(row);
    } else {
        sections.push((title, vec![row]));
    }
}

fn format_named_syntax(
    name: Name,
    visible_aliases: &[&'static str],
    suffix: Option<(&'static str, bool)>,
) -> String {
    let mut syntax = match (name.short_char(), name.long_name()) {
        (Some(short), Some(long)) => format!("-{short}, --{long}"),
        (Some(short), None) => format!("-{short}"),
        (None, Some(long)) => format!("    --{long}"),
        (None, None) => String::new(),
    };
    for alias in visible_aliases {
        push_fmt(&mut syntax, format_args!(", --{alias}"));
    }
    if let Some((metavar, require_equals)) = suffix {
        if require_equals {
            push_fmt(&mut syntax, format_args!("=<{metavar}>"));
        } else {
            push_fmt(&mut syntax, format_args!(" <{metavar}>"));
        }
    }
    syntax
}

fn flag_row(spec: &FlagSpec) -> HelpRow {
    let mut metadata = Vec::new();
    if let Some(flag_env) = spec.env {
        metadata.push(format!("[env: {}]", flag_env.var_name()));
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

fn opt_row(spec: &OptSpec) -> HelpRow {
    let mut metadata = Vec::new();
    if let Some(env_var) = spec.env {
        metadata.push(format!("[env: {env_var}]"));
    }
    if !spec.possible_values.is_empty() {
        metadata.push(format!(
            "[possible values: {}]",
            spec.possible_values.join(", ")
        ));
    }
    if spec.show_default
        && let Some(default) = &spec.default_display
    {
        metadata.push(format!("[default: {default}]"));
    }
    HelpRow {
        syntax: format_named_syntax(
            spec.name,
            &spec.visible_aliases,
            Some((spec.metavar, spec.require_equals)),
        ),
        description: spec.help.clone().unwrap_or_default(),
        metadata,
    }
}

fn positional_row(spec: &PosSpec) -> HelpRow {
    let mut metadata = Vec::new();
    if !spec.possible_values.is_empty() {
        metadata.push(format!(
            "[possible values: {}]",
            spec.possible_values.join(", ")
        ));
    }
    if spec.show_default
        && let Some(default) = &spec.default_display
    {
        metadata.push(format!("[default: {default}]"));
    }
    HelpRow {
        syntax: format_pos_usage(spec, false),
        description: spec.help.clone().unwrap_or_default(),
        metadata,
    }
}

fn format_pos_usage(spec: &PosSpec, force_optional: bool) -> String {
    let effective_arity = if force_optional {
        match spec.arity {
            Arity::Req | Arity::Opt | Arity::Defaulted => Arity::Opt,
            Arity::Many | Arity::Many1 => Arity::Many,
        }
    } else {
        spec.arity
    };
    let base_usage = match effective_arity {
        Arity::Req => format!("<{}>", spec.metavar),
        Arity::Opt | Arity::Defaulted => format!("[{}]", spec.metavar),
        Arity::Many => format!("[{}]...", spec.metavar),
        Arity::Many1 => format!("<{}>...", spec.metavar),
    };
    if spec.strict_mode == StrictMode::AfterDashDash {
        match effective_arity {
            Arity::Opt | Arity::Defaulted | Arity::Many => {
                format!("[-- {}]", base_usage.trim_matches(['[', ']']))
            }
            Arity::Req | Arity::Many1 => format!("-- {base_usage}"),
        }
    } else {
        base_usage
    }
}

fn render_usage(
    schema: &Schema,
    include_completion: bool,
    global_specs: &NamedSpecs<'_>,
) -> String {
    let optional_named_count = count_optional_named(schema)
        + global_specs
            .flags
            .iter()
            .filter(|flag| !flag.hidden)
            .count()
        + global_specs
            .options
            .iter()
            .filter(|opt| !opt.hidden)
            .count();
    let has_subcommands =
        find_subcommands(schema).is_some() || include_completion;
    let summarize_optional_options = optional_named_count
        > MAX_INLINE_OPTIONAL_OPTIONS
        || has_subcommands;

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
    if has_subcommands && find_subcommands(schema).is_none() {
        parts.push("<COMMAND>".to_owned());
    }
    parts.join(" ")
}

fn count_optional_named(schema: &Schema) -> usize {
    match schema {
        Schema::Empty
        | Schema::Pos(_)
        | Schema::Subcommands(_)
        | Schema::OneOf(_) => 0,
        Schema::Flag(spec) => usize::from(!spec.hidden && !spec.required),
        Schema::Opt(spec) => usize::from(
            !spec.hidden
                && matches!(
                    spec.arity,
                    Arity::Opt | Arity::Defaulted | Arity::Many
                ),
        ),
        Schema::All(items) => items.iter().map(count_optional_named).sum(),
        Schema::Group { inner, .. } | Schema::Optional(inner) => {
            count_optional_named(inner)
        }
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
                parts.push(spec.name.display_primary());
            } else if !summarize_optional_options {
                parts.push(format!("[{}]", spec.name.display_primary()));
            } else {
                // Summarized into [OPTIONS].
            }
        }
        Schema::Opt(spec) => {
            if spec.hidden {
                return;
            }
            let separator = if spec.require_equals { "=" } else { " " };
            let token = format!(
                "{}{separator}<{}>",
                spec.name.display_primary(),
                spec.metavar
            );
            let is_optional = inside_optional
                || !matches!(spec.arity, Arity::Req | Arity::Many1);
            if is_optional {
                if !summarize_optional_options {
                    parts.push(format!("[{token}]"));
                }
            } else {
                parts.push(token);
            }
        }
        Schema::Pos(spec) => {
            if !spec.hidden {
                parts.push(format_pos_usage(spec, inside_optional));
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
                if let Some(single) = branches.into_iter().next() {
                    if inside_optional {
                        parts.push(format!("[{single}]"));
                    } else {
                        parts.push(single);
                    }
                }
            } else if !branches.is_empty() {
                let joined = branches.join(" | ");
                if inside_optional {
                    parts.push(format!("[{joined}]"));
                } else {
                    parts.push(format!("({joined})"));
                }
            } else {
                // Empty alternative set produces no usage token.
            }
        }
        Schema::Subcommands(_) => {
            if inside_optional {
                parts.push("[COMMAND] [OPTIONS]...".to_owned());
            } else {
                parts.push("<COMMAND> [OPTIONS]...".to_owned());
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
