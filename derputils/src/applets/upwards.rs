//! `upwards` — print the "toplevel" directory of the CWD.
//! Prints the absolute toplevel on stdout, or exits with status 1 and no
//! output when there is no upward boundary.

use std::env::current_dir;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use eros::Context as _;
use ino_cli::Command;
use tracing::debug;
use tracing::instrument;
use tracing::trace;

const NAME: &str = "upwards";
const SUMMARY: &str = "Find upward boundaries that `feel` right";

const NIX_STORE: &str = "/nix/store";

pub fn cmd() -> Command<()> {
    Command::new(NAME).about(SUMMARY)
}

#[instrument]
pub fn run() -> eros::Result<ExitCode> {
    let cwd = current_dir().context("Failed to get CWD")?;
    let toplevel = find_toplevel(&cwd)?;
    debug!(?toplevel);

    let Some(toplevel) = toplevel else {
        return Ok(ExitCode::FAILURE);
    };
    print_toplevel(&toplevel)?;
    Ok(ExitCode::SUCCESS)
}

/// Writes `toplevel` to stdout as raw bytes. Callers consume the output
/// as a path, and `Display` would lossily replace non-UTF-8 path bytes.
fn print_toplevel(toplevel: &Path) -> eros::Result<()> {
    use std::io::Write as _;
    use std::io::stdout;

    let mut out = stdout().lock();
    out.write_all(toplevel.as_os_str().as_encoded_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .context("Failed to write the toplevel path")?;
    Ok(())
}

#[instrument]
fn find_toplevel(cwd: &Path) -> eros::Result<Option<PathBuf>> {
    // Heuristics run cheapest-first: pure path comparison before parent
    // traversal with IO.
    if let Ok(relative_to_store) = cwd.strip_prefix(NIX_STORE) {
        trace!("CWD is inside the nix store, skipping git discovery");
        return Ok(relative_to_store
            .components()
            .next()
            .map(|package| Path::new(NIX_STORE).join(package)));
    }
    trace!("CWD is outside of the nix store, trying git discovery");

    for ancestor in cwd.ancestors() {
        if is_git_toplevel(ancestor)
            .context("Failed to inspect git metadata")?
        {
            return Ok(Some(ancestor.to_path_buf()));
        }
    }

    trace!("CWD is not inside a git repository");
    Ok(None)
}

fn is_git_toplevel(directory: &Path) -> io::Result<bool> {
    const BARE_REPO_REQUIRED_ENTRIES: [&str; 3] =
        ["HEAD", "objects", "refs"];

    if has_entry(directory, ".git")? {
        return Ok(true);
    }
    // A non-bare repository's `.git` has the bare layout; skip it so the walk
    // reaches the work tree above.
    if directory.ends_with(".git") {
        return Ok(false);
    }
    for required_entry in BARE_REPO_REQUIRED_ENTRIES {
        if !has_entry(directory, required_entry)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn has_entry(directory: &Path, name: &str) -> io::Result<bool> {
    match fs_err::symlink_metadata(directory.join(name)) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "Tests")]
mod test {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::fixture::ChildPath;
    use assert_fs::prelude::*;

    fn toplevel(path: &str) -> Option<PathBuf> {
        find_toplevel(Path::new(path)).unwrap()
    }

    #[test]
    fn nix_store_heuristic() {
        assert_eq!(toplevel("/nix/store"), None);
        assert_eq!(
            toplevel("/nix/store/abc-glibc-2.39"),
            Some("/nix/store/abc-glibc-2.39".into())
        );
        assert_eq!(
            toplevel("/nix/store/abc-glibc-2.39/share/man"),
            Some("/nix/store/abc-glibc-2.39".into())
        );
    }

    fn plant_git_files(git_dir: &ChildPath) {
        git_dir.create_dir_all().unwrap();
        git_dir
            .child("HEAD")
            .write_str("ref: refs/heads/main\n")
            .unwrap();
        git_dir.child("objects").create_dir_all().unwrap();
        git_dir.child("refs").create_dir_all().unwrap();
    }

    #[test]
    fn git_work_tree_resolves_to_its_root() {
        let repo = TempDir::new().unwrap();
        plant_git_files(&repo.child(".git"));
        let nested = repo.child("deep/nested");
        nested.create_dir_all().unwrap();

        for start in [repo.path(), nested.path()] {
            assert_eq!(
                find_toplevel(start).unwrap(),
                Some(repo.path().to_path_buf())
            );
        }
    }

    #[test]
    fn inside_git_dir_toplevel_is_work_tree() {
        let repo = TempDir::new().unwrap();
        plant_git_files(&repo.child(".git"));
        let inner = repo.child(".git/objects");

        assert_eq!(
            find_toplevel(inner.path()).unwrap(),
            Some(repo.path().to_path_buf())
        );
    }

    #[test]
    fn bare_git_repo_toplevel_is_git_dir() {
        let temp_dir = TempDir::new().unwrap();
        let bare = temp_dir.child("bare.git");
        plant_git_files(&bare);
        let inner = bare.child("objects");

        assert_eq!(
            find_toplevel(inner.path()).unwrap(),
            Some(bare.to_path_buf())
        );
    }

    #[test]
    fn outside_git_repo_is_unclassified() {
        let temp_dir = TempDir::new().unwrap();
        temp_dir.child("plain").create_dir_all().unwrap();
        assert_eq!(
            find_toplevel(temp_dir.child("plain").path()).unwrap(),
            None
        );
    }

    #[test]
    fn git_file_marks_work_tree_root() {
        let temp_dir = TempDir::new().unwrap();
        let worktree = temp_dir.child("worktree");
        worktree.create_dir_all().unwrap();
        worktree
            .child(".git")
            .write_str("gitdir: ../main/.git/worktrees/worktree\n")
            .unwrap();
        let nested = worktree.child("deep/nested");
        nested.create_dir_all().unwrap();

        assert_eq!(
            find_toplevel(nested.path()).unwrap(),
            Some(worktree.to_path_buf())
        );
    }
}
