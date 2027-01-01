#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::missing_assert_message,
    clippy::tests_outside_test_module,
    reason = "Tests"
)]

use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixture")
        .join(name)
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    fs_err::read(fixture(name)).unwrap()
}

enum Version {
    MV,
    MZ,
}

struct Layout {
    version: Version,
    dir: tempfile::TempDir,
}

impl Layout {
    fn new(version: Version) -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        Self { version, dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn base_dir(&self) -> PathBuf {
        match self.version {
            Version::MV => self.dir.path().join("www"),
            Version::MZ => self.dir.path().to_owned(),
        }
    }

    fn setup_system_json(&self) {
        let dir = self.base_dir();
        let path = dir.join("data/System.json");
        fs_err::create_dir_all(path.parent().unwrap()).unwrap();
        fs_err::write(&path, include_str!("./fixture/System.json"))
            .unwrap();
    }

    fn setup_layout(&self) {
        let dir = self.base_dir();
        let mapping: [(&str, &str); 2] = match self.version {
            Version::MV => [
                ("img/pictures/Clouds.rpgmvp", "Clouds.rpgmvp"),
                ("audio/bgm/Castle1.rpgmvo", "Castle1.rpgmvo"),
            ],
            Version::MZ => [
                ("img/pictures/Clouds.png_", "Clouds.rpgmvp"),
                ("audio/bgm/Castle1.ogg_", "Castle1.rpgmvo"),
            ],
        };

        for (child, fixture_name) in mapping {
            let path = dir.join(child);
            fs_err::create_dir_all(path.parent().unwrap()).unwrap();
            fs_err::write(&path, fixture_bytes(fixture_name)).unwrap();
        }

        // Non-RPG-Maker file — tool must ignore it
        fs_err::write(dir.join("junk-to-be-ignored"), b"").unwrap();
    }

    fn restored_png_path(&self) -> PathBuf {
        self.base_dir().join("img/pictures/Clouds.png")
    }

    fn restored_ogg_path(&self) -> PathBuf {
        self.base_dir().join("audio/bgm/Castle1.ogg")
    }

    fn encrypted_audio_path(&self) -> PathBuf {
        let name = match self.version {
            Version::MV => "audio/bgm/Castle1.rpgmvo",
            Version::MZ => "audio/bgm/Castle1.ogg_",
        };
        self.base_dir().join(name)
    }

    fn junk_path(&self) -> PathBuf {
        self.base_dir().join("junk-to-be-ignored")
    }
}

fn assert_file_matches(path: &Path, expected: &[u8]) {
    let actual = fs_err::read(path).unwrap_or_else(|err| {
        panic!("expected file {} to exist: {err}", path.display())
    });
    assert_eq!(
        actual,
        expected,
        "content mismatch for {}",
        path.display()
    );
}

fn assert_file_not_exists(path: &Path) {
    assert!(
        !fs_err::exists(path).unwrap(),
        "file should not exist: {}",
        path.display()
    );
}

fn run_main_program(dirs: &[&Path], mode: &str) {
    let mut args = vec![OsStr::new("--mode"), OsStr::new(mode)];
    for dir in dirs {
        args.push(dir.as_os_str());
    }

    let status = Command::new(env!("CARGO_BIN_EXE_rpgdemake"))
        .args(&args)
        .status()
        .unwrap();
    assert!(status.success());
}

fn check_all_restore(version: Version) {
    let layout = Layout::new(version);

    layout.setup_system_json();
    layout.setup_layout();

    run_main_program(&[layout.path()], "all");

    // Both PNG and OGG should be restored correctly
    assert_file_matches(
        &layout.restored_png_path(),
        &fixture_bytes("Clouds.png"),
    );
    assert_file_matches(
        &layout.restored_ogg_path(),
        &fixture_bytes("Castle1.ogg"),
    );
    // Junk file should still exist
    assert!(fs_err::exists(layout.junk_path()).unwrap());
}

fn check_png_restore(version: Version) {
    let layout = Layout::new(version);

    layout.setup_layout();

    run_main_program(&[layout.path()], "png");

    // Only PNG should be restored
    assert_file_matches(
        &layout.restored_png_path(),
        &fixture_bytes("Clouds.png"),
    );
    // Audio should NOT be restored —
    // encrypted file unchanged, no .ogg output
    assert_file_matches(
        &layout.encrypted_audio_path(),
        &fixture_bytes("Castle1.rpgmvo"),
    );
    assert_file_not_exists(&layout.restored_ogg_path());
    // Junk file should still exist
    assert!(fs_err::exists(layout.junk_path()).unwrap());
}

#[test]
fn mv_all() {
    check_all_restore(Version::MV);
}

#[test]
fn mz_all() {
    check_all_restore(Version::MZ);
}

#[test]
fn mv_png() {
    check_png_restore(Version::MV);
}

#[test]
fn mz_png() {
    check_png_restore(Version::MZ);
}

#[test]
fn png_multiple_dirs() {
    let first = Layout::new(Version::MV);
    let second = Layout::new(Version::MZ);
    first.setup_layout();
    second.setup_layout();

    run_main_program(&[first.path(), second.path()], "png");

    assert_file_matches(
        &first.restored_png_path(),
        &fixture_bytes("Clouds.png"),
    );
    assert_file_matches(
        &second.restored_png_path(),
        &fixture_bytes("Clouds.png"),
    );
}

#[test]
fn defaults_to_png_in_current_dir() {
    let layout = Layout::new(Version::MV);
    layout.setup_layout();

    let status = Command::new(env!("CARGO_BIN_EXE_rpgdemake"))
        .current_dir(layout.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_file_matches(
        &layout.restored_png_path(),
        &fixture_bytes("Clouds.png"),
    );
}
