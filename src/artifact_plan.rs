//! Check output collisions and input aliases before generating files.
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

#[derive(Default)]
pub struct ArtifactPlan {
    outputs: BTreeMap<PathBuf, &'static str>,
    identities: BTreeMap<file_id::FileId, PathBuf>,
    cleared_directory: Option<PathBuf>,
}

impl ArtifactPlan {
    pub fn for_directory(directory: &Path) -> Result<Self> {
        Ok(Self {
            cleared_directory: Some(resolved(directory)?),
            ..Self::default()
        })
    }

    /// Entries below the generated root disappear before writing. Their old
    /// symlinks, casing, and file kinds do not describe the next generation.
    fn resolve_output(&self, path: &Path) -> Result<PathBuf> {
        // A generated source path already starts at the canonical output root.
        // Its old descendants disappear when we clear it. A parent traversal
        // can leave that root, so it still needs component-wise resolution.
        if let Some(directory) = &self.cleared_directory
            && let Ok(relative) = path.strip_prefix(directory)
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Ok(path.components().collect());
        }
        resolve(path, self.cleared_directory.as_deref())
    }

    /// Register a destination and return the path to use when writing it.
    pub fn output(&mut self, role: &'static str, path: impl AsRef<Path>) -> Result<PathBuf> {
        let path = self.resolve_output(path.as_ref())?;
        if let Some(directory) = &self.cleared_directory {
            anyhow::ensure!(
                !directory.starts_with(&path),
                "output collision: {role} {} conflicts with generated directory {}",
                path.display(),
                directory.display()
            );
        }
        let identity = if self
            .cleared_directory
            .as_ref()
            .is_some_and(|directory| path.starts_with(directory))
        {
            None
        } else {
            file_identity(&path)
        };
        if let Some(other) = self
            .overlapping(&path)
            .or_else(|| identity.and_then(|id| self.identities.get(&id).map(PathBuf::as_path)))
        {
            let other_role = &self.outputs[other];
            anyhow::bail!(
                "output collision: {role} {} conflicts with {other_role} {}",
                path.display(),
                other.display()
            );
        }
        if let Some(identity) = identity {
            self.identities.insert(identity, path.clone());
        }
        self.outputs.insert(path.clone(), role);
        Ok(path)
    }

    pub fn protect_input(&self, input: &Path) -> Result<()> {
        self.check_clear(&self.resolve_output(input)?)?;
        self.protect_file(&resolved(input)?)
    }

    fn protect_file(&self, input: &Path) -> Result<()> {
        self.check_clear(input)?;
        if let Some(output) = self.overlapping(input).or_else(|| {
            file_identity(input).and_then(|id| self.identities.get(&id).map(PathBuf::as_path))
        }) {
            let role = &self.outputs[output];
            anyhow::bail!(
                "output collision: {role} {} conflicts with input {}",
                output.display(),
                input.display()
            );
        }
        Ok(())
    }

    /// Directory inputs read only their selected files. Source output may live
    /// beneath a class directory without becoming a binary input itself.
    pub fn protect_directory(&self, input: &Path, extension: &str, recursive: bool) -> Result<()> {
        if input.is_dir() {
            self.check_clear(&self.resolve_output(input)?)?;
            let mut directories = vec![resolved(input)?];
            while let Some(directory) = directories.pop() {
                for entry in fs::read_dir(directory)? {
                    let entry = entry?;
                    let kind = entry.file_type()?;
                    if recursive && kind.is_dir() {
                        directories.push(entry.path());
                    } else if entry.path().extension().is_some_and(|ext| ext == extension) {
                        // Regular children of a canonical directory already have resolved paths.
                        if kind.is_file() {
                            self.protect_file(&entry.path())?;
                        } else if !recursive && entry.path().is_file() {
                            self.protect_input(&entry.path())?;
                        }
                    }
                }
            }
        } else {
            self.protect_input(input)?;
        }
        Ok(())
    }

    fn check_clear(&self, input: &Path) -> Result<()> {
        if let Some(directory) = &self.cleared_directory {
            anyhow::ensure!(
                !input.starts_with(directory),
                "output collision: generated directory {} would remove input {}",
                directory.display(),
                input.display()
            );
        }
        Ok(())
    }

    fn overlapping(&self, path: &Path) -> Option<&Path> {
        for ancestor in path.ancestors() {
            if let Some((key, _)) = self.outputs.get_key_value(ancestor) {
                return Some(key);
            }
        }
        self.outputs
            .range(path.to_path_buf()..)
            .next()
            .filter(|(candidate, _)| candidate.starts_with(path))
            .map(|(candidate, _)| candidate.as_path())
    }
}

pub(crate) fn file_identity(path: &Path) -> Option<file_id::FileId> {
    file_id::get_file_id(path).ok()
}

/// Resolve aliases in existing prefixes without creating an output directory.
/// Resolve `..` after its preceding component, preserving symlink semantics.
pub fn resolved(path: &Path) -> Result<PathBuf> {
    resolve(path, None)
}

fn resolve(path: &Path, cleared_directory: Option<&Path>) -> Result<PathBuf> {
    // Windows drive-relative paths (`C:out`) need the drive's current directory,
    // including when the output does not exist yet. On Unix, absolute preserves
    // `..` so the walk below can still resolve it after a preceding symlink.
    let absolute = std::path::absolute(path)?;
    let mut result = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) => {
                // A Windows prefix such as `\\?\C:` needs its root separator
                // before it can be opened. Drive-relative inputs have already
                // been expanded by absolute above.
                result.push(component.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(component.as_os_str()),
        }
        if cleared_directory.is_some_and(|directory| result.starts_with(directory)) {
            continue;
        }
        match fs::canonicalize(&result) {
            Ok(path) => result = path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("resolve {}", result.display()));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_paths_and_missing_descendants_resolve_consistently() {
        let work = tempfile::tempdir().unwrap();
        let canonical = work.path().canonicalize().unwrap();
        // On Windows canonicalize produces a verbatim path (`\\?\C:\...`).
        // Project commands pass these paths back through the artifact planner.
        for root in [work.path(), canonical.as_path()] {
            assert_eq!(resolved(root).unwrap(), canonical);
            assert_eq!(
                resolved(&root.join("missing/output")).unwrap(),
                canonical.join("missing/output")
            );
            let mut plan = ArtifactPlan::for_directory(&root.join("generated")).unwrap();
            plan.output("source", root.join("generated/Example.java"))
                .unwrap();
            plan.protect_input(&root.join("input.jar")).unwrap();
            assert!(
                plan.protect_input(&root.join("generated/input.jar"))
                    .is_err()
            );
        }
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 0);
    }

    #[test]
    fn aliases_and_ancestor_roles_are_rejected_without_creating_paths() {
        let work = tempfile::tempdir().unwrap();
        let mut plan = ArtifactPlan::default();
        plan.output("manifest", work.path().join("output/manifest"))
            .unwrap();
        assert!(
            plan.output("summary", work.path().join("output/./manifest"))
                .is_err()
        );
        assert!(plan.output("API", work.path().join("output")).is_err());
        assert!(!work.path().join("output").exists());
    }

    #[test]
    fn hardlink_input_and_output_aliases_are_rejected() {
        let work = tempfile::tempdir().unwrap();
        let input = work.path().join("input.jar");
        fs::write(&input, b"input").unwrap();
        let alias = work.path().join("alias.jar");
        fs::hard_link(&input, &alias).unwrap();
        let mut plan = ArtifactPlan::default();
        plan.output("API", alias).unwrap();
        assert!(plan.protect_input(&input).is_err());
        assert!(plan.output("summary", &input).is_err());
        assert_eq!(fs::read(&input).unwrap(), b"input");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_resolution_keeps_parent_components_in_filesystem_order() {
        use std::os::unix::fs::symlink;
        let work = tempfile::tempdir().unwrap();
        fs::create_dir_all(work.path().join("real/child")).unwrap();
        symlink(work.path().join("real/child"), work.path().join("alias")).unwrap();
        assert_eq!(
            resolved(&work.path().join("alias/../output")).unwrap(),
            work.path().canonicalize().unwrap().join("real/output")
        );
        let mut plan = ArtifactPlan::default();
        plan.output("API", work.path().join("alias")).unwrap();
        assert!(plan.protect_input(&work.path().join("real/child")).is_err());
    }

    #[test]
    fn directory_read_set_allows_sources_but_protects_binary_aliases() {
        let work = tempfile::tempdir().unwrap();
        let input = work.path().join("classes");
        fs::create_dir(&input).unwrap();
        let class = input.join("Example.class");
        fs::write(&class, b"class").unwrap();
        let mut sources = ArtifactPlan::default();
        sources
            .output("source", input.join("generated/Example.java"))
            .unwrap();
        sources.protect_directory(&input, "class", true).unwrap();
        let alias = work.path().join("summary.json");
        fs::hard_link(&class, &alias).unwrap();
        sources.output("summary", alias).unwrap();
        assert!(sources.protect_directory(&input, "class", true).is_err());
    }

    #[test]
    fn clearing_protects_input_roots_but_allows_auxiliary_outputs() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("generated");
        let mut plan = ArtifactPlan::for_directory(&root).unwrap();
        plan.output("API", root.join("api.jar")).unwrap();
        plan.output("summary", root.join("result.json")).unwrap();
        assert!(plan.protect_input(&root.join("input.jar")).is_err());
        assert!(plan.protect_directory(&root, "class", true).is_err());
        assert!(plan.output("ancestor", work.path()).is_err());
        let report = plan.cleared_directory.as_ref().unwrap().join("report.json");
        let planned = plan.output("report", report.join(".")).unwrap();
        assert_eq!(planned.as_os_str(), report.as_os_str());
        assert!(!root.exists());
    }
}
