use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::Serialize;
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    input::{Input, source_path},
    java::{JavaOptions, SourceUnits, domain_sources},
    mappings,
    naming::{NamePlan, RenameOptions, bytecode_mapping_text},
    program::{Libraries, Program},
};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    artifact_plan::{ArtifactPlan, resolved},
    cli::DecompileArgs,
    compile_inputs::{ApiInput, Classpath, CompileInputs},
    mapping_reports, output, project,
};

#[derive(Default, Serialize)]
struct Summary {
    input: PathBuf,
    output: PathBuf,
    classes: usize,
    failed_classes: usize,
    methods: usize,
    failed_methods: usize,
    fallback_methods: usize,
    inspection_fallback_methods: usize,
    simplifications: sporeflower::ir::SimplificationCounts,
    elapsed_ms: u128,
    preserve_bytecode: bool,
    diagnostics: Vec<String>,
}

pub fn run(args: DecompileArgs, artifacts: Option<&Path>) -> Result<bool> {
    let project = args
        .project
        .as_deref()
        .map(project::Project::read)
        .transpose()?;
    run_resolved(args, project.as_ref(), artifacts, true)
}

pub fn run_project(
    args: DecompileArgs,
    project: &project::Project,
    artifacts: &Path,
    raw: bool,
) -> Result<bool> {
    run_resolved(args, Some(project), Some(artifacts), !raw)
}

fn run_resolved(
    args: DecompileArgs,
    project: Option<&project::Project>,
    artifacts: Option<&Path>,
    project_mappings: bool,
) -> Result<bool> {
    anyhow::ensure!(args.threads > 0, "--threads must be positive");
    let start = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(args.threads)
        .build()?;
    let Loaded {
        input_path,
        mut input,
        mapping_inputs,
        libraries,
        selected_api,
        classpath,
        mapping_paths,
    } = pool.install(|| Loaded::read(&args, project, project_mappings, artifacts.is_some()))?;
    let output = resolved(
        &args
            .output
            .or(args.destination)
            .unwrap_or_else(|| PathBuf::from("decompiled")),
    )?;
    let mut summary = Summary {
        input: input_path,
        preserve_bytecode: args.preserve_bytecode,
        output: output.clone(),
        classes: input.classes().len(),
        diagnostics: std::mem::take(&mut input.warnings),
        ..Summary::default()
    };
    let program = Program::from_input(
        &input,
        Libraries {
            explicit: &libraries,
            bundled: selected_api
                .as_ref()
                .map_or(&[], |api| api.classes.as_slice()),
        },
    )?;
    // Naming needs initialization facts, while rendering also needs Boolean and throws facts.
    let (_, plans) = pool.install(|| {
        rayon::join(
            || program.prepare_source_effects(args.preserve_bytecode),
            || -> Result<_> {
                let (_, mappings) = rayon::join(
                    || program.prepare_source_initialization(args.preserve_bytecode),
                    || mapping_inputs.resolve(&program, !args.no_semantic_mappings),
                );
                let mappings = mappings?;
                let names = NamePlan::build_with_mapping_origins(
                    &program,
                    &RenameOptions {
                        rename_obfuscated: args.rename_obfuscated,
                    },
                    &mappings.names,
                    &mappings.origins,
                )?;
                Ok((mappings, names))
            },
        )
    });
    let (mappings, names) = plans?;
    summary
        .diagnostics
        .extend(mappings.diagnostics.iter().map(ToString::to_string));
    summary
        .diagnostics
        .extend(names.diagnostics.iter().cloned());
    let options = JavaOptions {
        mappings: Some(&mappings),
        preserve_bytecode: args.preserve_bytecode,
        rename_comments: !args.no_rename_comments
            && project.is_none_or(project::Project::rename_comments),
    };
    let mut plan = ArtifactPlan::for_directory(&output)?;
    let mut java_path = |name: &str| plan.output("Java source", source_path(&output, name)?);
    let units = SourceUnits::new(&program, &names);
    let mut source_paths = (0..program.own_count())
        .filter(|&id| units.root(id) == id)
        .map(|id| Ok((id, java_path(names.class_name(id))?)))
        .collect::<Result<Vec<_>>>()?;
    let domains = domain_sources(&mappings, &program, &names)?
        .into_iter()
        .map(|(name, source)| Ok((java_path(&name)?, source)))
        .collect::<Result<Vec<_>>>()?;
    let source_mapping = (!args.no_mapping)
        .then(|| plan.output("Tiny mapping", output.join("mapping.tiny")))
        .transpose()?;
    plan.output("compilation settings", output.join(CompileInputs::FILE))?;
    let stem = summary
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("project");
    let mapped_jar = artifacts
        .map(|directory| plan.output("mapped JAR", directory.join(format!("{stem}-mapped.jar"))))
        .transpose()?;
    let artifact_mapping = artifacts
        .map(|directory| plan.output("artifact Tiny", directory.join("mapping.tiny")))
        .transpose()?;
    let api_path = args
        .stubs
        .as_deref()
        .map(|path| plan.output("API", path))
        .transpose()?;
    let json_path = args
        .json
        .as_deref()
        .map(|path| plan.output("JSON summary", path))
        .transpose()?;
    let report_paths = args
        .mapping_report
        .iter()
        .flat_map(|directory| mapping_reports::NAMES.map(|name| directory.join(name)))
        .map(|path| plan.output("mapping report", path))
        .collect::<Result<Vec<_>>>()?;
    plan.protect_directory(&summary.input, "class", true)?;
    for path in classpath.paths() {
        plan.protect_directory(path, "class", true)?;
    }
    for path in &mapping_paths {
        plan.protect_directory(path, "map", false)?;
    }
    if let Some(project) = project {
        plan.protect_input(&project.root.join("j2me.toml"))?;
    }

    // Inputs, mappings, and every destination have been validated. Generated
    // sources are disposable; a failed write can be completed by rerunning.
    output::reset_directory(&output)?;
    let remap_report = if let Some(jar) = &mapped_jar {
        let mut report = pool.install(|| {
            sporeflower::remap::remap_jar_with_mappings(jar, &program, &names, &mappings)
        })?;
        summary.diagnostics.append(&mut report.warnings);
        Some(report)
    } else {
        None
    };
    if let Some(path) = artifact_mapping {
        output::write_file(&path, bytecode_mapping_text(&program, &names)?.as_bytes())?;
    }
    if let Some(path) = source_mapping {
        output::write_file(&path, units.mapping_text(&program, &names)?.as_bytes())?;
    }
    // Mapping validation must precede all artifact writes, including API stubs.
    let api = match (&selected_api, &api_path) {
        (Some(selected), Some(path)) => {
            selected.write_jar(path)?;
            ApiInput::Exported(path.clone())
        }
        (Some(_), None) => ApiInput::NotExported,
        (None, _) => ApiInput::Disabled,
    };
    let project_root = project
        .map(|project| project.root.as_path())
        .unwrap_or_else(|| {
            output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
        });
    let compile_inputs = CompileInputs {
        api,
        classpath,
        bytecode_major: input
            .classes()
            .iter()
            .map(|c| c.major_version)
            .max()
            .unwrap(),
    };
    // Include nested declarations in the estimate: they share the root's task.
    let mut source_costs = vec![0usize; program.own_count()];
    for id in 0..program.own_count() {
        source_costs[units.root(id)] += program
            .class(id)
            .methods
            .iter()
            .filter_map(|method| method.code.as_ref())
            .map(|code| code.bytes.len())
            .sum::<usize>();
    }
    source_paths.sort_by_key(|(id, _)| std::cmp::Reverse(source_costs[*id]));
    let mut results = pool.install(|| {
        source_paths
            .iter()
            .par_bridge()
            .map(|(id, path)| {
                let mut class = units.decompile(&program, &names, *id, &options)?;
                let source = std::mem::take(&mut class.source);
                if !source.is_empty() {
                    output::write_file(path, source.as_bytes())?;
                }
                Ok((*id, class, !source.is_empty()))
            })
            .collect::<Result<Vec<_>>>()
    })?;
    // Scheduling must not change diagnostic or summary ordering.
    results.sort_unstable_by_key(|(index, _, _)| *index);
    let mut source_files = domains.len();
    for (_, result, written) in results {
        source_files += usize::from(written);
        summary.failed_classes += result.failed_classes;
        summary.methods += result.total_methods;
        summary.failed_methods += result.failed_methods;
        summary.fallback_methods += result.fallback_methods;
        summary.inspection_fallback_methods += result.inspection_fallback_methods;
        summary.simplifications += result.simplifications;
        summary.diagnostics.extend(result.diagnostics);
    }
    for (path, source) in domains {
        output::write_file(&path, source.as_bytes())?;
    }
    compile_inputs.write(&output, project_root)?;
    let mapping_summary = args
        .mapping_report
        .as_deref()
        .map(|directory| mapping_reports::write(directory, &program, &names, &mappings))
        .transpose()?;
    summary.elapsed_ms = start.elapsed().as_millis();
    if let Some(path) = json_path {
        output::write_file(&path, &serde_json::to_vec_pretty(&summary)?)?;
    }
    for diagnostic in &summary.diagnostics {
        eprintln!("{diagnostic}");
    }
    if !args.quiet {
        if let Some(mapping_summary) = mapping_summary {
            eprintln!("{mapping_summary}");
        }
        let mode = if args.preserve_bytecode {
            "bytecode inspection"
        } else {
            "simplified Java"
        };
        if summary.failed_classes > 0 || summary.failed_methods > 0 {
            eprintln!(
                "Failed: {} classes, {} methods",
                summary.failed_classes, summary.failed_methods
            );
        }
        if summary.fallback_methods > 0 {
            eprintln!(
                "Control-flow fallbacks: {} methods use a generated state machine",
                summary.fallback_methods
            );
        }
        if summary.inspection_fallback_methods > 0 {
            eprintln!(
                "Inspection fallbacks: {} methods required simplification",
                summary.inspection_fallback_methods
            );
        }
        let root = project.map_or(Path::new(""), |project| project.root.as_path());
        let display = |path: &Path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        if project.is_some() {
            eprintln!("\nOutput: {}/", root.display());
        } else {
            eprintln!("\nOutput:");
        }
        eprintln!(
            "  {}/ ({source_files} Java files; {} classes, {} methods; {mode})",
            display(&output),
            summary.classes,
            summary.methods
        );
        if let (Some(path), Some(report)) = (&mapped_jar, remap_report) {
            eprintln!(
                "  {} ({} classes, {} resources)",
                display(path),
                report.classes,
                report.resources
            );
        }
        if let Some(path) = api_path {
            eprintln!("  {}", display(&path));
        }
        if let Some(parent) = report_paths.first().and_then(|path| path.parent())
            && report_paths
                .iter()
                .zip(mapping_reports::NAMES)
                .all(|(path, name)| {
                    path.parent() == Some(parent)
                        && path.file_name().is_some_and(|file| file == name)
                })
        {
            let directory = display(parent);
            eprintln!(
                "  {}/: {}",
                if directory.is_empty() {
                    "."
                } else {
                    &directory
                },
                mapping_reports::NAMES.join(" ")
            );
        } else {
            for path in report_paths {
                eprintln!("  {}", display(&path));
            }
        }
    }
    Ok(summary.failed_classes == 0 && summary.failed_methods == 0)
}

/// Original-identity inputs, resolved once for analysis and source generation.
struct Loaded {
    input_path: PathBuf,
    input: Input,
    mapping_inputs: mappings::MappingInputs,
    libraries: Vec<sporeflower::classfile::ClassFile>,
    selected_api: Option<sporeflower::api::ApiSelection>,
    classpath: Classpath,
    mapping_paths: Vec<PathBuf>,
}

impl Loaded {
    fn read(
        args: &DecompileArgs,
        project: Option<&project::Project>,
        project_mappings: bool,
        remap: bool,
    ) -> Result<Self> {
        let mut mapping_paths = args.mappings.clone();
        let input_path = if let Some(project) = project {
            let directory = project.root.join("mappings");
            if project_mappings && directory.is_dir() {
                mapping_paths.insert(0, directory);
            }
            project.jar()
        } else {
            args.input
                .clone()
                .context("input or --project is required")?
        };
        let read = if remap {
            Input::read_for_remap
        } else {
            Input::read
        };
        let (input, mapping_inputs) = rayon::join(
            || read(&input_path),
            || mappings::MappingInputs::read(&mapping_paths),
        );
        let mut input = input?;
        let mapping_inputs = mapping_inputs?;
        let mut paths = project
            .map(|project| project.classpath())
            .unwrap_or_default();
        paths.extend(args.classpath.iter().cloned());
        let classpath = Classpath::resolve(paths)?;
        let mut explicit = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for path in classpath.paths() {
            let mut external = Input::read(path)?;
            input.warnings.append(&mut external.warnings);
            explicit.extend(
                external
                    .into_classes()
                    .into_iter()
                    .filter(|c| seen.insert(c.name.clone())),
            );
        }
        let selected_api = if args.no_api {
            anyhow::ensure!(
                args.stubs.is_none(),
                "--stubs requires bundled APIs (remove --no-api)"
            );
            None
        } else {
            let mut selected = ApiCatalog::bundled()?.select_with_classpath(
                input.classes(),
                &explicit,
                &ApiOptions {
                    configuration: input.manifest.get("microedition-configuration").cloned(),
                    additional_roots: mapping_inputs
                        .required_api_roots(input.classes(), !args.no_semantic_mappings)?,
                    ..ApiOptions::default()
                },
            )?;
            input.warnings.append(&mut selected.warnings);
            Some(selected)
        };
        Ok(Self {
            input_path,
            input,
            mapping_inputs,
            libraries: explicit,
            selected_api,
            classpath,
            mapping_paths,
        })
    }
}
