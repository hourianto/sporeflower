use super::{RemapReport, class};
use crate::{
    Result, input::safe_entry_name, mappings::MappingPlan, naming::NamePlan, program::Program,
};
use anyhow::{Context, ensure};
use rayon::prelude::*;
use std::{borrow::Cow, collections::BTreeMap, fs, path::Path};

pub(super) fn write(
    destination: &Path,
    program: &Program<'_>,
    names: &NamePlan,
    mappings: &MappingPlan,
) -> Result<RemapReport> {
    let input = program
        .input
        .and_then(|input| input.native())
        .context("native remapping requires Input::read_for_remap and Program::from_input")?;
    let mut report = RemapReport::default();
    let mut output = BTreeMap::new();
    let classes = (0..program.own_count())
        .into_par_iter()
        .map(|owner| {
            let original = &program.class(owner).name;
            let mut warnings = Vec::new();
            let bytes = class::remap(
                &input.classes[original],
                program,
                owner,
                names,
                mappings,
                &mut warnings,
            )
            .with_context(|| format!("remap {original}"))?;
            Ok((bytes, warnings))
        })
        .collect::<Vec<Result<_>>>();
    for (owner, class) in classes.into_iter().enumerate() {
        let (bytes, warnings) = class?;
        let mapped = format!("{}.class", names.class_name(owner));
        insert(&mut output, mapped, bytes.into())?;
        report.warnings.extend(warnings);
        report.classes += 1;
    }
    for (name, bytes) in &input.resources {
        if signature_file(name) {
            report
                .warnings
                .push(format!("removed invalidated JAR signature {name}"));
        } else {
            let bytes = if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
                Cow::Owned(manifest(bytes, names))
            } else {
                Cow::Borrowed(bytes.as_slice())
            };
            insert(&mut output, name.clone(), bytes)?;
        }
    }
    // Keep original paths for absolute lookups, and alias moved packages for
    // Class.getResourceAsStream's relative paths, including computed strings.
    // Conflicting aliases fail rather than choosing a resource nondeterministically.
    for (original, emitted) in names.package_moves() {
        let prefix = if original.is_empty() {
            String::new()
        } else {
            format!("{original}/")
        };
        for (name, bytes) in input.resources.range(prefix.clone()..) {
            let Some(tail) = name.strip_prefix(&prefix) else {
                break;
            };
            if name
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case("META-INF/"))
            {
                continue;
            }
            let alias = if emitted.is_empty() {
                tail.to_owned()
            } else {
                format!("{emitted}/{tail}")
            };
            insert(&mut output, alias, Cow::Borrowed(bytes.as_slice()))?;
        }
    }
    report.resources = output.len() - report.classes;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut jar = zip::ZipWriter::new(temporary.as_file_mut());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        // Aliases borrow the same input slice. Compress it under the first name in ZIP order.
        let mut first_names = crate::hash::HashMap::default();
        let entries: Vec<_> = output
            .iter()
            .map(|(name, bytes)| {
                let first = match bytes {
                    Cow::Borrowed(resource) => *first_names
                        .entry(std::ptr::from_ref(*resource))
                        .or_insert(name),
                    Cow::Owned(_) => name,
                };
                (name.as_str(), first.as_str(), bytes.as_ref())
            })
            .collect();
        for batch in entries.chunks(rayon::current_num_threads() * 2) {
            let prepared = batch
                .par_iter()
                .map(|&(name, first, bytes)| {
                    (name == first)
                        .then(|| zip::write::PreparedZipFile::from_data(name, options, bytes))
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()?;
            for (&(name, first, _), file) in batch.iter().zip(prepared) {
                if let Some(file) = file {
                    jar.add_prepared_file(file)?;
                } else {
                    // deep_copy_file skips the prepared writer's local-header length check.
                    ensure!(
                        name.len() + 30 < u16::MAX as usize,
                        "JAR entry name too long"
                    );
                    jar.deep_copy_file(first, name)?;
                }
            }
        }
        jar.finish()?;
    }
    temporary
        .persist(destination)
        .map_err(|error| error.error)
        .with_context(|| format!("write {}", destination.display()))?;
    report.warnings.sort();
    report.warnings.dedup();
    Ok(report)
}

fn insert<'a>(
    entries: &mut BTreeMap<String, Cow<'a, [u8]>>,
    name: String,
    bytes: Cow<'a, [u8]>,
) -> Result<()> {
    safe_entry_name(&name)?;
    if let Some(previous) = entries.get(&name) {
        ensure!(previous == &bytes, "remapped JAR entry collision at {name}");
    } else {
        entries.insert(name, bytes);
    }
    Ok(())
}

fn signature_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let Some(leaf) = upper.strip_prefix("META-INF/") else {
        return false;
    };
    !leaf.contains('/')
        && (leaf.starts_with("SIG-")
            || [".SF", ".RSA", ".DSA", ".EC"]
                .iter()
                .any(|suffix| leaf.ends_with(suffix)))
}

fn manifest(bytes: &[u8], names: &NamePlan) -> Vec<u8> {
    let mut lines: Vec<Vec<u8>> = Vec::new();
    for line in bytes.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(rest) = line.strip_prefix(b" ") {
            if let Some(previous) = lines.last_mut() {
                previous.extend_from_slice(rest);
            }
        } else {
            lines.push(line.to_vec());
        }
    }
    let mut result = Vec::new();
    for line in lines {
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            result.extend_from_slice(&line);
            result.extend_from_slice(b"\r\n");
            continue;
        };
        let key = String::from_utf8_lossy(&line[..colon]).to_ascii_lowercase();
        if key.ends_with("-digest")
            || key.contains("-digest-")
            || key == "signature-version"
            || key == "magic"
        {
            continue;
        }
        let raw = line[colon + 1..].trim_ascii_start();
        let mut changed = None;
        if let Ok(value) = std::str::from_utf8(raw) {
            if key == "main-class" || key == "midlet-class" {
                let original = value.trim().replace('.', "/");
                let mapped = names.class_name_for(&original);
                if mapped != original {
                    changed = Some(mapped.replace('/', "."));
                }
            } else if key.strip_prefix("midlet-").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit())
            }) {
                if let Some((prefix, original)) = value.rsplit_once(',') {
                    let original = original.trim().replace('.', "/");
                    let mapped = names.class_name_for(&original);
                    if mapped != original {
                        changed = Some(format!("{prefix}, {}", mapped.replace('/', ".")));
                    }
                }
            } else if key == "name" && value.ends_with(".class") {
                let original = &value[..value.len() - 6];
                let mapped = names.class_name_for(original);
                if mapped != original {
                    changed = Some(format!("{mapped}.class"));
                }
            }
        }
        let line = if let Some(value) = changed {
            let mut line = line[..=colon].to_vec();
            line.push(b' ');
            line.extend_from_slice(value.as_bytes());
            line
        } else {
            line
        };
        for (index, part) in line.chunks(70).enumerate() {
            if index != 0 {
                result.push(b' ');
            }
            result.extend_from_slice(part);
            result.extend_from_slice(b"\r\n");
        }
    }
    if !result.ends_with(b"\r\n\r\n") {
        result.extend_from_slice(b"\r\n");
    }
    result
}
