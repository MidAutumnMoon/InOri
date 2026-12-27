#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathCompletion {
    Plans,
    Directories,
    FilesAndDirectories,
}

pub fn path_completer(
    completion: PathCompletion,
) -> impl Fn(&str) -> Vec<(String, Option<String>)> {
    move |input| {
        let (parent_prefix, name_prefix) = match input.rsplit_once('/') {
            Some((parent, name)) => (format!("{parent}/"), name),
            None => (String::new(), input),
        };
        let search_directory = if parent_prefix.is_empty() {
            "."
        } else {
            &parent_prefix
        };
        let mut candidates = Vec::new();
        let Ok(entries) = fs_err::read_dir(search_directory) else {
            return candidates;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            let dotfile = name.starts_with('.');
            if !name.starts_with(name_prefix)
                || (dotfile && !name_prefix.starts_with('.'))
            {
                continue;
            }
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir())
            {
                candidates.push((format!("{parent_prefix}{name}/"), None));
                continue;
            }
            let description = match completion {
                PathCompletion::Plans => {
                    if !name.ends_with(".json") {
                        continue;
                    }
                    Some("imgo plan".to_owned())
                }
                PathCompletion::Directories => continue,
                PathCompletion::FilesAndDirectories => None,
            };
            candidates
                .push((format!("{parent_prefix}{name}"), description));
        }
        candidates.sort_unstable();
        candidates
    }
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn completes_json_plans_and_directories() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        fs_err::write(root.join("imgo-plan.json"), "{}")?;
        fs_err::write(root.join("notes.txt"), "text")?;
        fs_err::write(root.join(".imgo-review.json"), "{}")?;
        fs_err::create_dir_all(root.join("nested"))?;
        let root_prefix = format!("{}/", root.display());
        let completer = path_completer(PathCompletion::Plans);

        assert_eq!(
            completer(&format!("{root_prefix}.")),
            vec![(
                format!("{root_prefix}.imgo-review.json"),
                Some("imgo plan".to_owned()),
            )],
        );
        assert_eq!(
            completer(&root_prefix),
            vec![
                (
                    format!("{root_prefix}imgo-plan.json"),
                    Some("imgo plan".to_owned()),
                ),
                (format!("{root_prefix}nested/"), None),
            ],
        );
        assert_eq!(
            completer(&format!("{root_prefix}nest")),
            vec![(format!("{root_prefix}nested/"), None)],
        );
        Ok(())
    }

    #[test]
    fn completes_directories_only_for_directory_arguments()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        fs_err::write(root.join("imgo-plan.json"), "{}")?;
        fs_err::create_dir_all(root.join("nested"))?;
        let root_prefix = format!("{}/", root.display());
        let completer = path_completer(PathCompletion::Directories);

        assert_eq!(
            completer(&root_prefix),
            vec![(format!("{root_prefix}nested/"), None)],
        );
        Ok(())
    }
}
