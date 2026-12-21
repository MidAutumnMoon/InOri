//! Transactional image execution shared by manual commands and automation.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anstyle::AnsiColor;
use anstyle::Style;
use eros::Context as _;
use fs_err::OpenOptions;
use indicatif::ProgressBar;
use indicatif::ProgressStyle;
use ino_cli as cli;
use ino_cli::Parser;
use rayon::ThreadPoolBuilder;
use rayon::prelude::*;
use tempfile::Builder;
use tracing::debug;

use crate::completion::PathCompletion;
use crate::completion::path_completer;
use crate::fs::backup_path;
use crate::fs::collect_images;
use crate::fs::destination_path;
use crate::fs::selected_image;
use crate::img::Image;
use crate::img::ImageFormat;
use crate::recipe::Recipe;
use crate::transcoder::operation::Outcome;
use crate::transcoder::operation::Pixel;

const INFO_STYLE: Style = AnsiColor::BrightBlue.on_default();
const WARN_STYLE: Style = AnsiColor::Yellow.on_default();
const ERROR_STYLE: Style = AnsiColor::Red.on_default();

/// Shared CLI options for direct, single-recipe commands.
#[derive(Debug)]
pub struct SharedOpts {
    /// Starting point for discovery and the `.backup` tree. Defaults to PWD.
    pub workspace: Option<PathBuf>,

    /// Keep originals in place instead of moving them to `.backup`.
    pub no_backup: bool,

    /// Number of images processed concurrently. Encoders may use multiple
    /// threads internally, so expensive encoders default to one image at once.
    pub jobs: Option<NonZeroU64>,

    /// Only discover immediate children of each selected directory.
    pub no_recursive: bool,

    /// Explicit files or directories. Manual selection keeps originals.
    pub manual_selection: Option<Vec<PathBuf>>,
}

impl SharedOpts {
    #[must_use]
    pub fn skips_backup(&self) -> bool {
        self.no_backup || self.manual_selection.is_some()
    }
}

/// CLI parser for [`SharedOpts`].
#[must_use]
pub fn shared_cli() -> Parser<SharedOpts> {
    cli::fields!(SharedOpts {
        workspace: cli::option::<PathBuf>(('W', "workspace"), "DIR")
            .help("Starting point for discovery and the `.backup` tree. Defaults to PWD")
            .complete(path_completer(PathCompletion::Directories))
            .optional(),
        no_backup: cli::flag(('N', "no-backup")).help(
            "Keep originals in place instead of moving them to `.backup`",
        ),
        jobs: cli::option::<NonZeroU64>(('J', "jobs"), "N")
            .help("Images processed concurrently; expensive encoders default to one")
            .optional(),
        no_recursive: cli::flag(('R', "no-recursive")).help(
            "Only discover immediate children of each selected directory",
        ),
        manual_selection: cli::positional::<PathBuf>("PATH")
            .help("Explicit files or directories. Manual selection keeps originals")
            .complete(path_completer(PathCompletion::FilesAndDirectories))
            .one_or_more()
            .optional(),
    })
}

#[derive(Debug, Clone)]
pub struct Job {
    pub image: Image,
    pub recipe: Arc<Recipe>,
    /// Reviewed encoded bytes that already implement `recipe` for this image.
    /// Missing review artifact remains a normal recipe execution.
    pub reviewed_output: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchSummary {
    pub processed: usize,
    pub already_complete: usize,
    /// Inputs an operation skipped; source and output stay untouched.
    pub skipped: usize,
}

#[derive(Debug)]
enum PreparedState {
    Complete,
    Pending(PendingJob),
}

#[derive(Debug)]
struct PendingJob {
    input: PathBuf,
    destination: PathBuf,
    source_commit: SourceCommit,
}

#[derive(Debug)]
enum SourceCommit {
    Keep,
    MoveToBackup(PathBuf),
}

#[derive(Debug, Clone, Copy)]
enum JobStatus {
    Produced,
    Skipped,
    Failed,
}

/// Run heterogeneous recipe jobs.
///
/// All recipes, tools, paths, and output collisions are checked before the
/// first source is moved.
///
/// # Errors
///
/// Fails preflight on invalid recipes, missing tools, stale filesystem state,
/// or output collisions. After execution starts, returns an error if
/// any image failed; successful images remain committed and resumable.
pub fn run_jobs(
    workspace: &Path,
    jobs: Vec<Job>,
    no_backup: bool,
    parallelism: NonZeroU64,
) -> eros::Result<BatchSummary> {
    let mut tools = BTreeSet::new();
    let mut validated = Vec::with_capacity(jobs.len());
    for job in jobs {
        let output_format = job
            .recipe
            .validate_for(job.image.format)
            .with_context(|| {
                format!("validate recipe for {}", job.image.path.display())
            })?;
        if let Some(reviewed) = &job.reviewed_output {
            eros::ensure!(
                fs_err::metadata(reviewed).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.len() > 0
                }),
                "reviewed output is missing or empty: {}",
                reviewed.display()
            );
        } else {
            job.recipe.required_tools(&mut tools);
        }
        validated.push((job, output_format));
    }
    for tool in tools {
        tool.verify()?;
    }

    orchestrate(
        workspace,
        validated,
        no_backup,
        parallelism,
        |(job, _)| &job.image,
        |(_, output_format)| *output_format,
        |(job, _), input, output| {
            if let Some(reviewed) = &job.reviewed_output {
                fs_err::copy(reviewed, output)
                    .context("reuse reviewed output")?;
                return Ok(Outcome::Produced(vec![format!(
                    "Reused reviewed candidate for {}",
                    job.image.path.display()
                )]));
            }
            job.recipe.execute(input, job.image.format, output)
        },
    )
}

/// Run one recipe over files discovered by the manual CLI surface.
///
/// # Errors
///
/// Returns an error when discovery, preflight, execution, backup, or atomic
/// output commit fails.
pub fn run_pipeline_recipe(
    shared: &SharedOpts,
    recipe: Recipe,
) -> eros::Result<BatchSummary> {
    let first = recipe
        .first_input_formats()
        .ok_or_else(|| eros::error!("recipe has no first step"))?;
    let (workspace, images) = collect_for(shared, first)?;
    let parallelism = shared.jobs.unwrap_or_else(|| recipe.default_jobs());
    let recipe = Arc::new(recipe);
    let jobs = images
        .into_iter()
        .map(|image| Job {
            image,
            recipe: Arc::clone(&recipe),
            reviewed_output: None,
        })
        .collect();
    run_jobs(&workspace, jobs, shared.skips_backup(), parallelism)
}

/// Run an in-process pixel transform through the same preflight, backup, and
/// atomic-commit path used by external recipes.
///
/// # Errors
///
/// Returns an error when discovery, decoding, transformation, backup, or
/// atomic output commit fails.
pub fn run_pipeline_pixel(
    shared: &SharedOpts,
    transcoder: &dyn Pixel,
) -> eros::Result<BatchSummary> {
    anstream::eprintln!(
        "{WARN_STYLE}[Transcoder is {}]{WARN_STYLE:#}",
        transcoder.id()
    );
    anstream::eprintln!(
        "{WARN_STYLE}Note: metadata (EXIF/ICC) is stripped; \
         GIF uses first frame only.{WARN_STYLE:#}"
    );
    let (workspace, images) =
        collect_for(shared, transcoder.input_formats())?;
    let parallelism =
        shared.jobs.unwrap_or_else(|| transcoder.default_jobs());
    let output_format = transcoder.output_format();

    orchestrate(
        &workspace,
        images,
        shared.skips_backup(),
        parallelism,
        |image| image,
        |_| output_format,
        |image, input, output| {
            let decoded = image::open(input)
                .with_context(|| format!("decode {}", input.display()))?;
            let mut warnings = Vec::new();
            let bits = decoded.color().bits_per_pixel();
            if bits > 32 {
                warnings.push(format!(
                    "{}: {bits}-bit input, downconverting to 8-bit",
                    image.path.display()
                ));
            }
            if image.format == ImageFormat::GIF {
                warnings.push(format!(
                    "{}: only the first GIF frame is processed",
                    image.path.display()
                ));
            }
            let mut rgba = decoded.to_rgba8();
            transcoder.transform(&mut rgba)?;
            rgba.save(output)
                .with_context(|| format!("encode {}", output.display()))?;
            Ok(Outcome::Produced(warnings))
        },
    )
}

fn collect_for(
    shared: &SharedOpts,
    input_formats: &[ImageFormat],
) -> eros::Result<(PathBuf, Vec<Image>)> {
    use std::env;
    use std::io;

    let workspace = shared
        .workspace
        .clone()
        .map_or_else(env::current_dir, Ok::<PathBuf, io::Error>)?;
    let workspace =
        fs_err::canonicalize(&workspace).context("resolve workspace")?;

    let mut images = if let Some(selections) = &shared.manual_selection {
        let mut selected = Vec::new();
        for selection in selections {
            let path = if selection.is_absolute() {
                selection.clone()
            } else {
                workspace.join(selection)
            };
            if path.is_dir() {
                selected.extend(collect_images(
                    &path,
                    input_formats,
                    !shared.no_recursive,
                )?);
            } else {
                selected.push(selected_image(
                    &workspace,
                    selection,
                    input_formats,
                )?);
            }
        }
        selected
    } else {
        collect_images(&workspace, input_formats, !shared.no_recursive)?
    };

    images.sort_by(|left, right| left.path.cmp(&right.path));
    images.dedup_by(|left, right| left.path == right.path);
    Ok((workspace, images))
}

fn orchestrate<T, ImageOf, OutputOf, Execute>(
    workspace: &Path,
    items: Vec<T>,
    no_backup: bool,
    parallelism: NonZeroU64,
    image_of: ImageOf,
    output_of: OutputOf,
    execute: Execute,
) -> eros::Result<BatchSummary>
where
    T: Send + Sync,
    ImageOf: Fn(&T) -> &Image + Send + Sync,
    OutputOf: Fn(&T) -> ImageFormat + Send + Sync,
    Execute: Fn(&T, &Path, &Path) -> eros::Result<Outcome> + Send + Sync,
{
    if items.is_empty() {
        anstream::eprintln!(
            "{WARN_STYLE}No images to process.{WARN_STYLE:#}"
        );
        return Ok(BatchSummary::default());
    }

    let total = items.len();
    let prepared = preflight_states(
        workspace, &items, no_backup, &image_of, &output_of,
    )?;
    let mut work = Vec::with_capacity(total);
    for (item, state) in items.into_iter().zip(prepared) {
        if let PreparedState::Pending(pending) = state {
            work.push((item, pending));
        }
    }
    let mut summary = BatchSummary {
        already_complete: total - work.len(),
        ..BatchSummary::default()
    };
    if work.is_empty() {
        return Ok(summary);
    }

    let bar = progress_bar(work.len())?;
    let thread_count = usize::try_from(parallelism.get())?;
    let pool = ThreadPoolBuilder::new()
        .num_threads(thread_count)
        .build()
        .context("build image worker pool")?;

    let statuses = pool.install(|| {
        work.into_par_iter()
            .map(|(item, pending)| {
                let image = image_of(&item);
                let result = process_one(
                    image,
                    pending,
                    &bar,
                    |input, temporary| execute(&item, input, temporary),
                );
                let status = match result {
                    Ok(Outcome::Produced(warnings)) => {
                        for warning in warnings {
                            bar.suspend(|| {
                                anstream::eprintln!(
                                    "{WARN_STYLE}{warning}{WARN_STYLE:#}"
                                );
                            });
                        }
                        JobStatus::Produced
                    }
                    Ok(Outcome::Skipped(reason)) => {
                        bar.suspend(|| {
                            anstream::eprintln!(
                                "{WARN_STYLE}Skipped {}: {reason}{WARN_STYLE:#}",
                                image.path.display()
                            );
                        });
                        JobStatus::Skipped
                    }
                    Err(error) => {
                        bar.suspend(|| {
                            anstream::eprintln!(
                                "{ERROR_STYLE}Failed to process {}: {error:#?}{ERROR_STYLE:#}",
                                image.path.display()
                            );
                        });
                        JobStatus::Failed
                    }
                };
                bar.inc(1);
                status
            })
            .collect::<Vec<_>>()
    });
    bar.finish();

    let mut failed = 0_usize;
    for status in statuses {
        match status {
            JobStatus::Produced => summary.processed += 1,
            JobStatus::Skipped => summary.skipped += 1,
            JobStatus::Failed => failed += 1,
        }
    }
    eros::ensure!(
        failed == 0,
        "{failed} image(s) failed; completed outputs remain resumable"
    );
    Ok(summary)
}

fn preflight_states<T, ImageOf, OutputOf>(
    workspace: &Path,
    items: &[T],
    no_backup: bool,
    image_of: &ImageOf,
    output_of: &OutputOf,
) -> eros::Result<Vec<PreparedState>>
where
    ImageOf: Fn(&T) -> &Image,
    OutputOf: Fn(&T) -> ImageFormat,
{
    let mut destinations: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut states = Vec::with_capacity(items.len());
    for item in items {
        let image = image_of(item);
        let destination = destination_path(&image.path, output_of(item));
        if let Some(previous) =
            destinations.insert(destination.clone(), image.path.clone())
            && previous != image.path
        {
            eros::bail!(
                "{} and {} both map to output {}",
                previous.display(),
                image.path.display(),
                destination.display()
            );
        }
        states.push(prepare_state(
            workspace,
            image,
            destination,
            no_backup,
        )?);
    }
    Ok(states)
}

fn prepare_state(
    workspace: &Path,
    image: &Image,
    destination: PathBuf,
    no_backup: bool,
) -> eros::Result<PreparedState> {
    let source = &image.path;
    let backup = backup_path(workspace, source);
    let source_exists = source.is_file();
    let backup_exists = backup.is_file();
    let same_path = destination == *source;
    let destination_exists = destination.is_file();

    if no_backup {
        eros::ensure!(
            source_exists,
            "source is missing: {}",
            source.display()
        );
        eros::ensure!(
            same_path || !destination_exists,
            "output already exists: {}",
            destination.display()
        );
        return Ok(PreparedState::Pending(PendingJob {
            input: source.clone(),
            destination,
            source_commit: SourceCommit::Keep,
        }));
    }

    if same_path {
        return match (source_exists, backup_exists) {
            (true, true) => {
                eros::ensure!(
                    fs_err::metadata(source)?.len() > 0,
                    "completed output is empty: {}",
                    source.display()
                );
                Ok(PreparedState::Complete)
            }
            (true, false) => Ok(PreparedState::Pending(PendingJob {
                input: source.clone(),
                destination,
                source_commit: SourceCommit::MoveToBackup(backup),
            })),
            (false, true) => Ok(PreparedState::Pending(PendingJob {
                input: backup,
                destination,
                source_commit: SourceCommit::Keep,
            })),
            (false, false) => {
                eros::bail!(
                    "source and backup are missing: {}",
                    source.display()
                )
            }
        };
    }

    match (source_exists, backup_exists, destination_exists) {
        (true, false, false) => Ok(PreparedState::Pending(PendingJob {
            input: source.clone(),
            destination,
            source_commit: SourceCommit::MoveToBackup(backup),
        })),
        (false, true, true) => {
            eros::ensure!(
                fs_err::metadata(&destination)?.len() > 0,
                "completed output is empty: {}",
                destination.display()
            );
            Ok(PreparedState::Complete)
        }
        (false, true, false) => Ok(PreparedState::Pending(PendingJob {
            input: backup,
            destination,
            source_commit: SourceCommit::Keep,
        })),
        (true, _, true) => eros::bail!(
            "refusing to overwrite existing output {} while source {} remains",
            destination.display(),
            source.display()
        ),
        (true, true, false) => eros::bail!(
            "both source and backup exist for {}; resolve the stale backup first",
            source.display()
        ),
        (false, false, true) => eros::bail!(
            "output {} exists but neither source nor backup can prove it belongs to the job",
            destination.display()
        ),
        (false, false, false) => {
            eros::bail!(
                "source and backup are missing: {}",
                source.display()
            )
        }
    }
}

fn process_one(
    image: &Image,
    pending: PendingJob,
    bar: &ProgressBar,
    execute: impl FnOnce(&Path, &Path) -> eros::Result<Outcome>,
) -> eros::Result<Outcome> {
    let PendingJob {
        input,
        destination,
        source_commit,
    } = pending;
    bar.suspend(|| {
        anstream::eprintln!(
            "{INFO_STYLE}Processing: {}{INFO_STYLE:#}",
            image.path.display()
        );
    });
    let parent = destination.parent().ok_or_else(|| {
        eros::error!("destination has no parent directory")
    })?;
    let suffix = destination
        .extension()
        .and_then(|extension| extension.to_str())
        .map_or_else(String::new, |extension| format!(".{extension}"));
    let temporary = Builder::new()
        .prefix(".imgo-")
        .suffix(&suffix)
        .tempfile_in(parent)
        .with_context(|| {
            format!("create output beside {}", destination.display())
        })?;

    let warnings = match execute(&input, temporary.path())? {
        Outcome::Skipped(reason) => return Ok(Outcome::Skipped(reason)),
        Outcome::Produced(warnings) => warnings,
    };
    let metadata = fs_err::metadata(temporary.path())?;
    eros::ensure!(
        metadata.len() > 0,
        "encoder produced an empty output for {}",
        image.path.display()
    );
    let source_permissions = fs_err::metadata(&input)?.permissions();
    fs_err::set_permissions(temporary.path(), source_permissions)?;
    // External tools may replace the path's inode. Reopen the encoded path
    // rather than syncing NamedTempFile's original descriptor.
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(temporary.path())?
        .sync_all()?;

    if let SourceCommit::MoveToBackup(backup) = source_commit {
        if let Some(backup_parent) = backup.parent() {
            fs_err::create_dir_all(backup_parent)?;
        }
        fs_err::rename(&input, &backup)?;
        debug!(path = %backup.display(), "source backed up");
    }

    temporary
        .persist(&destination)
        .map_err(|error| error.error)
        .with_context(|| {
            format!("commit encoded output to {}", destination.display())
        })?;
    Ok(Outcome::Produced(warnings))
}

fn progress_bar(length: usize) -> eros::Result<ProgressBar> {
    let bar = ProgressBar::new(u64::try_from(length)?);
    let style = ProgressStyle::with_template(
        "{spinner:.green} [{elapsed_precise}] [{bar:40.blue/gray}] {pos}/{len} ({eta})",
    )?
    .progress_chars("#>-");
    bar.set_style(style);
    bar.enable_steady_tick(Duration::from_millis(100));
    Ok(bar)
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn, reason = "test assertions")]
#[expect(clippy::unwrap_used, reason = "test verifies a batch error")]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::recipe::Step;
    use crate::transcoder::avif::Avif;

    #[test]
    fn commits_once_and_resumes_from_backup_state() -> eros::Result<()> {
        let temporary = tempfile::tempdir()?;
        let workspace = temporary.path();
        let source = workspace.join("page.png");
        fs_err::write(&source, b"original")?;
        let image = Image {
            path: source.clone(),
            format: ImageFormat::PNG,
        };
        let calls = AtomicUsize::new(0);

        let initial_summary = orchestrate(
            workspace,
            vec![image.clone()],
            false,
            NonZeroU64::MIN,
            |image| image,
            |_| ImageFormat::AVIF,
            |_, input, output| {
                assert_eq!(input, source);
                calls.fetch_add(1, Ordering::Relaxed);
                fs_err::write(output, b"encoded")?;
                Ok(Outcome::produced())
            },
        )?;
        assert_eq!(
            initial_summary,
            BatchSummary {
                processed: 1,
                already_complete: 0,
                skipped: 0,
            }
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!source.exists());
        assert_eq!(
            fs_err::read(workspace.join(".backup/page.png"))?,
            b"original"
        );
        assert_eq!(fs_err::read(workspace.join("page.avif"))?, b"encoded");

        let resumed_summary = orchestrate(
            workspace,
            vec![image],
            false,
            NonZeroU64::MIN,
            |image| image,
            |_| ImageFormat::AVIF,
            |_, _, _| -> eros::Result<Outcome> {
                calls.fetch_add(1, Ordering::Relaxed);
                eros::bail!("completed work must not execute again")
            },
        )?;
        assert_eq!(resumed_summary.processed, 0);
        assert_eq!(resumed_summary.already_complete, 1);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn one_failure_does_not_cancel_independent_images() -> eros::Result<()>
    {
        let temporary = tempfile::tempdir()?;
        let workspace = temporary.path();
        let failed = workspace.join("a.png");
        let successful = workspace.join("b.png");
        fs_err::write(&failed, b"a")?;
        fs_err::write(&successful, b"b")?;
        let images = [&failed, &successful]
            .into_iter()
            .map(|path| Image {
                path: path.clone(),
                format: ImageFormat::PNG,
            })
            .collect();

        let result = orchestrate(
            workspace,
            images,
            false,
            NonZeroU64::MIN,
            |image| image,
            |_| ImageFormat::AVIF,
            |image, _, output| {
                if image.path == failed {
                    eros::bail!("deliberate failure");
                }
                fs_err::write(output, b"encoded")?;
                Ok(Outcome::produced())
            },
        );
        result.unwrap_err();
        assert!(failed.exists());
        assert!(!workspace.join(".backup/a.png").exists());
        assert!(!successful.exists());
        assert!(workspace.join(".backup/b.png").exists());
        assert_eq!(fs_err::read(workspace.join("b.avif"))?, b"encoded");
        Ok(())
    }

    #[test]
    fn declined_inputs_stay_untouched() -> eros::Result<()> {
        let temporary = tempfile::tempdir()?;
        let workspace = temporary.path();
        let source = workspace.join("page.png");
        fs_err::write(&source, b"original")?;
        let image = Image {
            path: source.clone(),
            format: ImageFormat::PNG,
        };

        let summary = orchestrate(
            workspace,
            vec![image],
            false,
            NonZeroU64::MIN,
            |image| image,
            |_| ImageFormat::AVIF,
            |_, _, _| {
                Ok(Outcome::Skipped("deliberate decline".to_owned()))
            },
        )?;

        assert_eq!(summary.skipped, 1);
        assert_eq!(fs_err::read(&source)?, b"original");
        assert!(!workspace.join(".backup").exists());
        assert!(!workspace.join("page.avif").exists());
        Ok(())
    }

    #[test]
    fn reviewed_bytes_override_clean_scan_color_gate() -> eros::Result<()>
    {
        use crate::transcoder::magick::CleanScan;

        let temporary = tempfile::tempdir()?;
        let workspace = temporary.path();
        let source = workspace.join("page.png");
        let reviewed = workspace.join("reviewed.png");
        fs_err::write(&reviewed, b"reviewed bytes")?;
        image::RgbaImage::from_pixel(
            16,
            16,
            image::Rgba([220, 40, 80, 255]),
        )
        .save(&source)?;

        let summary = run_jobs(
            workspace,
            vec![Job {
                image: Image {
                    path: source.clone(),
                    format: ImageFormat::PNG,
                },
                recipe: Arc::new(Recipe::single(Step::CleanScan(
                    CleanScan::default(),
                ))),
                reviewed_output: Some(reviewed),
            }],
            false,
            NonZeroU64::MIN,
        )?;

        assert_eq!(summary.processed, 1);
        assert_eq!(fs_err::read(&source)?, b"reviewed bytes");
        Ok(())
    }

    #[test]
    fn reviewed_candidate_commits_without_reencoding() -> eros::Result<()>
    {
        let temporary = tempfile::tempdir()?;
        let workspace = temporary.path();
        let source = workspace.join("page.png");
        let reviewed = workspace.join("reviewed.avif");
        fs_err::write(&source, b"original")?;
        fs_err::write(&reviewed, b"reviewed encoded bytes")?;

        let summary = run_jobs(
            workspace,
            vec![Job {
                image: Image {
                    path: source.clone(),
                    format: ImageFormat::PNG,
                },
                recipe: Arc::new(Recipe::single(Step::Avif(
                    Avif::default(),
                ))),
                reviewed_output: Some(reviewed),
            }],
            false,
            NonZeroU64::MIN,
        )?;

        assert_eq!(summary.processed, 1);
        assert_eq!(
            fs_err::read(workspace.join("page.avif"))?,
            b"reviewed encoded bytes"
        );
        assert!(!source.exists());
        assert_eq!(
            fs_err::read(workspace.join(".backup/page.png"))?,
            b"original"
        );
        Ok(())
    }
}
