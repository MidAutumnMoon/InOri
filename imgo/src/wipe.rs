use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context as _;
use ino_cli as cli;
use ino_cli::Parser;
use walkdir::WalkDir;

use crate::BACKUP_DIR_NAME;
use crate::DEFAULT_PLAN_NAME;
use crate::REVIEW_DIR_NAME;
use crate::completion::PathCompletion;
use crate::completion::path_completer;

/// CLI options for `i wipe`.
#[derive(Debug, Default)]
pub struct Opts {
    /// Directories to scan for managed artifacts. Defaults to `.`.
    pub targets: Vec<PathBuf>,

    /// Preview what would be removed without deleting anything.
    pub dry_run: bool,

    /// Only inspect immediate children of each target directory.
    pub no_recursive: bool,

    /// Also remove pending `imgo-plan.json`, `.imgo-review/`, and blocked
    /// `.backup/` directories.
    pub all: bool,
}

/// CLI parser for [`Opts`].
pub fn cli() -> Parser<Opts> {
    cli::fields!(Opts {
        targets: cli::positional::<PathBuf>("DIR")
            .help("Directories to scan for `.backup` directories (default: .)")
            .complete(path_completer(PathCompletion::Directories))
            .many(),
        dry_run: cli::flag(('n', "dry-run"))
            .help("Preview removals without deleting anything"),
        no_recursive: cli::flag(('R', "no-recursive"))
            .help("Only inspect immediate children of each target directory"),
        all: cli::flag("all").help(
            "Also remove pending `imgo-plan.json`, `.imgo-review/`, and blocked `.backup/` directories",
        ),
    })
}

/// Summary of actions taken (or previewed) by [`run`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub removed: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct DirArtifacts {
    backup: bool,
    plan: bool,
    review: bool,
}

/// Recursively remove completed `.backup/` directories without touching
/// pending plans or incomplete runs unless `--all` is set.
///
/// # Errors
///
/// Returns an error if a target directory cannot be resolved, traversal fails,
/// or removing an artifact fails.
pub fn run(options: &Opts) -> anyhow::Result<Summary> {
    let default_targets = [PathBuf::from(".")];
    let raw_targets = if options.targets.is_empty() {
        default_targets.as_slice()
    } else {
        options.targets.as_slice()
    };

    let mut discovered: BTreeMap<PathBuf, DirArtifacts> = BTreeMap::new();
    for raw_target in raw_targets {
        let root = fs_err::canonicalize(raw_target).with_context(|| {
            format!("resolve target {}", raw_target.display())
        })?;
        anyhow::ensure!(
            root.is_dir(),
            "wipe target is not a directory: {}",
            root.display()
        );
        collect_artifacts(&root, !options.no_recursive, &mut discovered)?;
    }

    let mut summary = Summary::default();
    for (dir, artifacts) in discovered {
        wipe_directory(&dir, artifacts, options, &mut summary)?;
    }
    print_summary(summary, options.dry_run);
    Ok(summary)
}

fn collect_artifacts(
    root: &Path,
    recursive: bool,
    discovered: &mut BTreeMap<PathBuf, DirArtifacts>,
) -> anyhow::Result<()> {
    let walker = WalkDir::new(root).follow_links(false);
    let walker = if recursive {
        walker
    } else {
        walker.max_depth(1)
    };

    let mut iter = walker.into_iter();
    while let Some(result) = iter.next() {
        let entry = result.context("walk wipe target")?;
        if entry.depth() == 0 {
            continue;
        }
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };
        let file_type = entry.file_type();
        match name {
            BACKUP_DIR_NAME if file_type.is_dir() => {
                if let Some(parent) = entry.path().parent() {
                    discovered
                        .entry(parent.to_path_buf())
                        .or_default()
                        .backup = true;
                }
                iter.skip_current_dir();
            }
            REVIEW_DIR_NAME if file_type.is_dir() => {
                if let Some(parent) = entry.path().parent() {
                    discovered
                        .entry(parent.to_path_buf())
                        .or_default()
                        .review = true;
                }
                iter.skip_current_dir();
            }
            DEFAULT_PLAN_NAME if file_type.is_file() => {
                if let Some(parent) = entry.path().parent() {
                    discovered
                        .entry(parent.to_path_buf())
                        .or_default()
                        .plan = true;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn wipe_directory(
    dir: &Path,
    artifacts: DirArtifacts,
    options: &Opts,
    summary: &mut Summary,
) -> anyhow::Result<()> {
    let entries = [
        (
            artifacts.backup,
            dir.join(BACKUP_DIR_NAME),
            true,
            artifacts.plan.then(|| {
                format!(
                    "active {DEFAULT_PLAN_NAME} exists (resume with `i run` or pass --all)"
                )
            }),
        ),
        (
            artifacts.plan,
            dir.join(DEFAULT_PLAN_NAME),
            false,
            Some("pending plan (pass --all to remove)".to_owned()),
        ),
        (
            artifacts.review,
            dir.join(REVIEW_DIR_NAME),
            true,
            Some("review directory (pass --all to remove)".to_owned()),
        ),
    ];

    for (present, path, is_dir, skip_reason) in entries {
        if !present {
            continue;
        }
        if !options.all
            && let Some(reason) = skip_reason
        {
            println!("Skipped {}: {reason}", path.display());
            summary.skipped += 1;
            continue;
        }
        remove_path(&path, is_dir, options.dry_run)?;
        summary.removed += 1;
    }
    Ok(())
}

fn remove_path(
    path: &Path,
    is_dir: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if dry_run {
        println!("Would remove {}", path.display());
        return Ok(());
    }
    if is_dir {
        fs_err::remove_dir_all(path)
    } else {
        fs_err::remove_file(path)
    }
    .with_context(|| format!("remove {}", path.display()))?;
    println!("Removed {}", path.display());
    Ok(())
}

fn print_summary(summary: Summary, dry_run: bool) {
    if summary.removed == 0 && summary.skipped == 0 {
        println!("Nothing to wipe.");
        return;
    }
    let verb = if dry_run { "Would remove" } else { "Removed" };
    if summary.skipped == 0 {
        println!("{verb} {} item(s).", summary.removed);
    } else {
        println!(
            "{verb} {} item(s), skipped {}.",
            summary.removed, summary.skipped
        );
    }
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn, reason = "test assertions")]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &[u8]) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        fs_err::write(path, content)?;
        Ok(())
    }

    #[test]
    fn wipe_respects_dry_run_depth_plan_guard_and_all()
    -> anyhow::Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let target = vec![root.to_path_buf()];

        write_file(&root.join(".backup/root.png"), b"orig")?;
        write_file(&root.join("done/.backup/001.png"), b"orig")?;
        write_file(&root.join("pending/imgo-plan.json"), b"{}")?;
        write_file(&root.join("pending/.imgo-review/x"), b"cand")?;
        write_file(&root.join("failed/imgo-plan.json"), b"{}")?;
        write_file(&root.join("failed/.backup/001.png"), b"orig")?;
        write_file(&root.join("failed/.imgo-review/x"), b"cand")?;

        let dry = run(&Opts {
            targets: target.clone(),
            dry_run: true,
            ..Opts::default()
        })?;
        assert_eq!(
            dry,
            Summary {
                removed: 2,
                skipped: 5,
            }
        );
        assert!(root.join(".backup").exists());
        assert!(root.join("done/.backup").exists());

        let shallow = run(&Opts {
            targets: target.clone(),
            no_recursive: true,
            ..Opts::default()
        })?;
        assert_eq!(
            shallow,
            Summary {
                removed: 1,
                skipped: 0,
            }
        );
        assert!(!root.join(".backup").exists());
        assert!(root.join("done/.backup").exists());

        let default_pass = run(&Opts {
            targets: target.clone(),
            ..Opts::default()
        })?;
        assert_eq!(
            default_pass,
            Summary {
                removed: 1,
                skipped: 5,
            }
        );
        assert!(!root.join("done/.backup").exists());
        assert!(root.join("pending/imgo-plan.json").exists());
        assert!(root.join("pending/.imgo-review").exists());
        assert!(root.join("failed/imgo-plan.json").exists());
        assert!(root.join("failed/.backup").exists());
        assert!(root.join("failed/.imgo-review").exists());

        let all_pass = run(&Opts {
            targets: target,
            all: true,
            ..Opts::default()
        })?;
        assert_eq!(
            all_pass,
            Summary {
                removed: 5,
                skipped: 0,
            }
        );
        assert!(!root.join("pending/imgo-plan.json").exists());
        assert!(!root.join("pending/.imgo-review").exists());
        assert!(!root.join("failed/imgo-plan.json").exists());
        assert!(!root.join("failed/.backup").exists());
        assert!(!root.join("failed/.imgo-review").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_named_backup_is_neither_followed_nor_removed()
    -> anyhow::Result<()> {
        use std::os::unix::fs as unix_fs;

        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let outside = root.join("outside");
        write_file(&outside.join("keep.txt"), b"keep")?;
        write_file(&outside.join(".backup/real.png"), b"real")?;

        let workspace = root.join("workspace");
        fs_err::create_dir_all(&workspace)?;
        unix_fs::symlink(&outside, workspace.join(BACKUP_DIR_NAME))?;

        let summary = run(&Opts {
            targets: vec![workspace.clone()],
            all: true,
            ..Opts::default()
        })?;
        assert_eq!(summary, Summary::default());
        assert!(workspace.join(BACKUP_DIR_NAME).is_symlink());
        assert!(outside.join("keep.txt").exists());
        assert!(outside.join(".backup/real.png").exists());
        Ok(())
    }
}
