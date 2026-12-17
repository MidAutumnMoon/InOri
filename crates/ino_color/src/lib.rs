//! Coloring the terminal output.
//!
//! # Basic Usage
//!
//! ```rust
//! use ino_color::cprintln;
//! use ino_color::fg;
//! use ino_color::bg;
//! use ino_color::style;
//!
//! // Foreground color only
//! cprintln!(fg::Yellow, "Hello Fancy");
//!
//! // Foreground + style
//! cprintln!((fg::Blue, style::Italic), "Savoy blue");
//!
//! // Foreground + background + style
//! cprintln!((fg::Green, bg::Black, style::Bold),
//!     "Green on black, bold");
//!
//! // All format traits work as expected
//! cprintln!(fg::Green, "{:?}", vec![123]);
//! cprintln!(fg::Green, "{:X}", 123);
//! ```

use std::io::IsTerminal;
use std::sync::LazyLock;

/// Check whether ANSI color should be enabled.
///
/// This implements <https://force-color.org/> and
/// <https://bixense.com/clicolors>, with `TERM=dumb` disabling
/// automatic color. Empty environment variables are treated as unset.
///
/// Environment variables are read **once** at first use and cached.
/// Runtime changes to `NO_COLOR`, `FORCE_COLOR`, `CLICOLOR_FORCE`,
/// `CLICOLOR`, or `TERM` after that point will not be reflected.
///
/// This trait has a blanket impl for all [`IsTerminal`] types;
/// it cannot be implemented manually.
pub trait HasColors: IsTerminal {
    fn has_colors(&self) -> bool;
}

#[derive(Clone, Copy)]
enum ColorMode {
    Always,
    Never,
    Auto,
}

impl ColorMode {
    fn from_env() -> Self {
        let non_empty_env = |name: &str| {
            std::env::var_os(name).filter(|value| !value.is_empty())
        };

        // Priority: FORCE_COLOR > NO_COLOR > CLICOLOR_FORCE
        // > CLICOLOR > TERM > tty.
        // FORCE_COLOR overrides everything per force-color.org.
        if non_empty_env("FORCE_COLOR").is_some() {
            return Self::Always;
        }
        if non_empty_env("NO_COLOR").is_some() {
            return Self::Never;
        }
        if non_empty_env("CLICOLOR_FORCE")
            .is_some_and(|value| value != "0")
        {
            return Self::Always;
        }
        if non_empty_env("CLICOLOR").is_some_and(|value| value == "0")
            || std::env::var_os("TERM")
                .is_some_and(|value| value == "dumb")
        {
            return Self::Never;
        }
        Self::Auto
    }
}

static COLOR_MODE: LazyLock<ColorMode> =
    LazyLock::new(ColorMode::from_env);

impl<T: IsTerminal> HasColors for T {
    #[inline]
    fn has_colors(&self) -> bool {
        match *COLOR_MODE {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => self.is_terminal(),
        }
    }
}

/// An attribute in the [ANSI SGR](https://w.wiki/DBZ2) list.
pub trait AnsiSgr {
    const ATTR: u8;
}

/// The corresponding attribute is for *foreground color*.
pub trait FG: AnsiSgr {}
/// The corresponding attribute is for *background color*.
pub trait BG: AnsiSgr {}
/// The corresponding attribute is for attributes which mainly
/// affects the *style* of output, such as italic or bold.
pub trait Style: AnsiSgr {}

macro_rules! lets_colors {
    ( $( $name:ident $fg:literal $bg:literal ),* $(,)? ) => {
        /// Named 16 foreground colors.
        pub mod fg {
            $(
                #[expect(
                    clippy::exhaustive_structs,
                    reason = "ANSI colors are fixed"
                )]
                pub struct $name;
                impl crate::AnsiSgr for $name {
                    const ATTR: u8 = $fg;
                }
                impl crate::FG for $name {}
            )*
        }
        /// Named 16 background colors.
        pub mod bg {
            $(
                #[expect(
                    clippy::exhaustive_structs,
                    reason = "ANSI colors are fixed"
                )]
                pub struct $name;
                impl crate::AnsiSgr for $name {
                    const ATTR: u8 = $bg;
                }
                impl crate::BG for $name {}
            )*
        }
    };
}

lets_colors! {
    Default       39  49,
    Black         30  40,
    Red           31  41,
    Green         32  42,
    Yellow        33  43,
    Blue          34  44,
    Magenta       35  45,
    Cyan          36  46,
    White         37  47,
    BrightBlack   90 100,
    BrightRed     91 101,
    BrightGreen   92 102,
    BrightYellow  93 103,
    BrightBlue    94 104,
    BrightMagenta 95 105,
    BrightCyan    96 106,
    BrightWhite   97 107,
}

macro_rules! lets_styles {
    ( $( $name:ident $attr:literal ),* $(,)? ) => {
        /// Commonly used style attributes.
        pub mod style {
            $(
                #[expect(
                    clippy::exhaustive_structs,
                    reason = "ANSI styles are fixed"
                )]
                pub struct $name;
                impl crate::AnsiSgr for $name {
                    const ATTR: u8 = $attr;
                }
                impl crate::Style for $name {}
            )*
        }
    };
}

lets_styles! {
    // Reset (SGR 0) clears all attributes. Using it as a style
    // in a tuple like `(Blue, Reset)` would produce `\e[34;0m`
    // which immediately undoes the color — almost certainly not
    // what the caller wants.
    Reset 0,
    Bold 1,
    Dim 2,
    Italic 3,
    Underline 4,
    Blink 5,
    Invert 7,
    Hide 8,
    Strike 9,
    DoubleUnderline 21,
    Overline 53,
}

/// Write the ANSI SGR prefix for 1–3 attributes.
#[macro_export]
#[doc(hidden)]
macro_rules! __ino_sgr {
    ($lock:ident, $fg:path) => {
        write!($lock, "\x1b[{}m", <$fg as $crate::AnsiSgr>::ATTR).unwrap()
    };
    ($lock:ident, $fg:path, $sty:path) => {
        write!(
            $lock,
            "\x1b[{};{}m",
            <$fg as $crate::AnsiSgr>::ATTR,
            <$sty as $crate::AnsiSgr>::ATTR
        )
        .unwrap()
    };
    ($lock:ident, $fg:path, $bg:path, $sty:path) => {
        write!(
            $lock,
            "\x1b[{};{};{}m",
            <$fg as $crate::AnsiSgr>::ATTR,
            <$bg as $crate::AnsiSgr>::ATTR,
            <$sty as $crate::AnsiSgr>::ATTR
        )
        .unwrap()
    };
}

/// Core color-print logic.
///
/// Called by the print macros with the stream, newline flag,
/// SGR attributes, and format arguments.
#[macro_export]
#[doc(hidden)]
macro_rules! __ino_print {
    (
        $stream:expr,
        $newline:tt,
        ($($attr:path),+),
        $($param:tt)*
    ) => {{
        use $crate::HasColors;
        use std::io::Write;
        let stream = $stream;
        let should_color = stream.has_colors();
        let mut lock = stream.lock();
        if should_color {
            $crate::__ino_sgr!(lock, $($attr),+);
        }
        write!(lock, $($param)*).unwrap();
        if should_color {
            write!(lock, "\x1b[0m").unwrap();
        }
        if $newline {
            writeln!(lock).unwrap();
        }
    }};
}

/// Create the color printing macros.
///
/// ## Dollar sign workaround
///
/// To create new macros, nested macro is used.
/// However, it hits sorta of rustc limitation and the dollar sign
/// needs to be escaped while creating nested macros.
///
/// Ref: <https://github.com/rust-lang/rust/issues/35853>.
macro_rules! create_print_macro {
    // Create a single macro
    // `$dol`          the "escaped" dollar sign
    // `$print_macro`  the underlying std print macro (for docs)
    // `$stream`       the stream function for HasColors check
    // `$newline`      whether to append a trailing newline
    (
        $name:ident,
        $print_macro:path,
        $stream:path,
        $newline:tt,
        $dol:tt
    ) => {
        #[macro_export]
        #[doc = concat!(
            "Print with color, wraps [`", stringify!($print_macro), "!`].",
            "\n\n",
            "## Syntax\n",
            "- `", stringify!($name), "!(FG, ..)` — foreground only\n",
            "- `", stringify!($name), "!((FG, STYLE), ..)` — foreground + style\n",
            "- `", stringify!($name), "!((FG, BG, STYLE), ..)`", " — foreground + background + style\n",
            "\n",
            "Color/style is only emitted when the target stream supports it (see [`HasColors`]).\n\n",
            "## Example\n",
            "```rust\n",
            "use ino_color::", stringify!($name), ";\n",
            "use ino_color::fg::Yellow;\n",
            "use ino_color::style::Italic;\n",
            stringify!($name), "!(Yellow, \"Hello\");\n",
            stringify!($name), "!((Yellow, Italic), \"Hello\");\n",
            "```\n",
        )]
        macro_rules! $name {
            (
                $dol fg:path,
                $dol ($dol param:tt)*
            ) => {
                $crate::__ino_print!(
                    $stream(), $newline, ($dol fg),
                    $dol ($dol param)*
                )
            };
            (
                ($dol fg:path, $dol sty:path),
                $dol ($dol param:tt)*
            ) => {
                $crate::__ino_print!(
                    $stream(), $newline,
                    ($dol fg, $dol sty),
                    $dol ($dol param)*
                )
            };
            (
                ($dol fg:path, $dol bg:path, $dol sty:path),
                $dol ($dol param:tt)*
            ) => {
                $crate::__ino_print!(
                    $stream(), $newline,
                    ($dol fg, $dol bg, $dol sty),
                    $dol ($dol param)*
                )
            };
        }
    };
    // Repetition to create each named print macro
    (
        $(($name:ident, $print_macro:path, $stream:path, $newline:tt)),*
        $(,)?
    ) => {
        $(create_print_macro!(
            $name,
            $print_macro,
            $stream,
            $newline,
            $
        );)*
    };
}

create_print_macro! {
    (cprint, std::print, std::io::stdout, false),
    (cprintln, std::println, std::io::stdout, true),
    (ceprint, std::eprint, std::io::stderr, false),
    (ceprintln, std::eprintln, std::io::stderr, true),
}

#[cfg(test)]
mod test {
    use super::*;
    use fg::*;
    use style::*;

    #[test]
    fn fg_only() {
        cprintln!(Blue, "hello");
        cprintln!(Yellow, "hello {}", "world");
    }

    #[test]
    fn fg_and_style() {
        cprintln!((Blue, Italic), "hello");
        cprintln!((Yellow, Bold), "hello {}", "world");
    }

    #[test]
    fn fg_bg_style() {
        cprintln!((Blue, bg::Red, Italic), "hello");
        cprintln!((Yellow, bg::Magenta, Bold), "hello {}", "world");
    }

    #[test]
    fn all_four_macros() {
        cprint!(Green, "no newline ");
        cprintln!(Green, "with newline");
        ceprint!(Cyan, "no newline ");
        ceprintln!(Cyan, "with newline");
    }

    #[test]
    fn format_traits() {
        cprintln!(Green, "{:?}", vec![123]);
        cprintln!(Green, "{:X}", 123);
    }
}
