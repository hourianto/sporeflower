use super::{
    ApiCatalog, ApiOptions, ApiSelection, Candidate,
    requirements::{self, Member, Requirements},
};
use crate::hash::{HashMap, HashSet};
use crate::{
    Result,
    classfile::{ClassFile, INTERFACE},
};
use anyhow::Context;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

struct Selection<'a> {
    catalog: &'a ApiCatalog,
    project: HashMap<&'a str, &'a ClassFile>,
    requirements: Requirements,
    wants_cldc10: bool,
}

pub(super) fn select(
    catalog: &ApiCatalog,
    project: &[ClassFile],
    classpath: &[ClassFile],
    options: &ApiOptions,
) -> Result<ApiSelection> {
    let mut requirements = Requirements::inspect(project);
    requirements.classes.extend(
        options
            .additional_roots
            .iter()
            .filter(|name| catalog.providers.contains_key(name.as_str()))
            .cloned(),
    );
    // Resolve supplied declarations before collecting SDK dependencies:
    // application declarations win, then the last explicit classpath entry.
    let mut supplied: HashMap<_, _> = classpath
        .iter()
        .map(|class| (class.name.as_str(), class))
        .collect();
    for class in project {
        supplied.remove(class.name.as_str());
    }
    for class in supplied.values() {
        requirements.declaration(class);
        requirements.record_parent_kinds(class);
    }
    supplied.extend(project.iter().map(|class| (class.name.as_str(), class)));
    let wants_cldc10 = options
        .configuration
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case("CLDC-1.0"))
        && !requirements.floating_point
        && !requirements.classes.contains("java/lang/Float")
        && !requirements.classes.contains("java/lang/Double");
    let mut selection = Selection {
        catalog,
        project: supplied,
        requirements,
        wants_cldc10,
    };
    selection.propagate_project_demands();
    // Demands only grow. Each inherited requirement is inserted once per owner;
    // provider changes cannot cause an oscillating selection loop.
    let boot = loop {
        let boot = selection.choose_boot();
        let mut additions = Vec::new();
        for (owner, members) in &selection.requirements.members {
            let Some(candidate) = selection.choose(owner, boot) else {
                continue;
            };
            let definition = catalog.definition(candidate);
            for member in members {
                if member.name == "<init>" || definition.declares(member) {
                    continue;
                }
                for &parent in &definition.parents {
                    if catalog.providers.get(parent).is_some_and(|alternatives| {
                        alternatives.iter().any(|candidate| {
                            selection.definition_supports(
                                *candidate,
                                member,
                                &mut HashSet::default(),
                            )
                        })
                    }) {
                        additions.push((parent.to_owned(), member.clone()));
                        break;
                    }
                }
            }
        }
        let mut changed = false;
        for (owner, member) in additions {
            changed |= selection
                .requirements
                .members
                .entry(owner)
                .or_default()
                .insert(member);
        }
        if !changed {
            break boot;
        }
    };
    selection.materialize(boot, options.include_all)
}

impl Selection<'_> {
    fn supports(
        &self,
        library: usize,
        owner: &str,
        member: &Member,
        visited: &mut HashSet<String>,
    ) -> bool {
        if !visited.insert(owner.to_owned()) {
            return false;
        }
        let own = self.catalog.libraries[library]
            .by_name
            .get(owner)
            .map(|&class| Candidate { library, class });
        let result = if let Some(candidate) = own {
            self.definition_supports(candidate, member, visited)
        } else {
            self.catalog
                .providers
                .get(owner)
                .is_some_and(|alternatives| {
                    alternatives
                        .iter()
                        .any(|&candidate| self.definition_supports(candidate, member, visited))
                })
        };
        visited.remove(owner);
        result
    }

    fn definition_supports(
        &self,
        candidate: Candidate,
        member: &Member,
        visited: &mut HashSet<String>,
    ) -> bool {
        let definition = self.catalog.definition(candidate);
        definition.declares(member)
            || member.name != "<init>"
                && definition
                    .parents
                    .iter()
                    .any(|parent| self.supports(candidate.library, parent, member, visited))
    }

    fn inherited_owner(
        &self,
        owner: &str,
        member: &Member,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        if !visited.insert(owner.to_owned()) {
            return None;
        }
        let result = if let Some(class) = self.project.get(owner) {
            if member.name == "<init>" || requirements::declares(class, member) {
                None
            } else {
                class
                    .super_name
                    .iter()
                    .chain(&class.interfaces)
                    .find_map(|parent| self.inherited_owner(parent, member, visited))
            }
        } else if self
            .catalog
            .providers
            .get(owner)
            .is_some_and(|alternatives| {
                alternatives.iter().any(|candidate| {
                    self.definition_supports(*candidate, member, &mut HashSet::default())
                })
            })
        {
            Some(owner.to_owned())
        } else if self.requirements.superclasses.contains(owner)
            && self.catalog.providers.get(owner).is_none_or(|providers| {
                providers
                    .iter()
                    .all(|c| self.catalog.libraries[c.library].compile_only)
            })
        {
            // This is an unresolved superclass boundary, not a real declaration.
            // Carry the observed shape only into its export-only placeholder.
            Some(owner.to_owned())
        } else {
            None
        };
        visited.remove(owner);
        result
    }

    fn propagate_project_demands(&mut self) {
        let mut additions = Vec::new();
        for (owner, members) in &self.requirements.members {
            if !self.project.contains_key(owner.as_str()) {
                continue;
            }
            for member in members {
                if let Some(inherited) =
                    self.inherited_owner(owner, member, &mut HashSet::default())
                {
                    additions.push((inherited, member.clone()));
                }
            }
        }
        for (owner, member) in additions {
            self.requirements.classes.insert(owner.clone());
            self.requirements
                .members
                .entry(owner)
                .or_default()
                .insert(member);
        }
    }

    fn missing(&self, candidate: Candidate) -> usize {
        let definition = self.catalog.definition(candidate);
        self.requirements
            .members
            .get(definition.name)
            .map_or(0, |members| {
                members
                    .iter()
                    .filter(|member| {
                        !self.definition_supports(candidate, member, &mut HashSet::default())
                    })
                    .count()
            })
    }

    fn choose_boot(&self) -> Option<usize> {
        let mut required_core: BTreeSet<_> = self
            .requirements
            .classes
            .iter()
            .map(String::as_str)
            .chain(self.requirements.members.keys().map(String::as_str))
            .filter(|name| self.catalog.core_owners.contains(name))
            .collect();
        if self.requirements.floating_point {
            required_core.extend(["java/lang/Float", "java/lang/Double"]);
        }
        // The last five tie breakers depend only on the provider. In that order
        // a complete match ends the search, including the member checks.
        let mut providers = self.catalog.boot_providers.clone();
        providers.sort_by_key(|&library| {
            let provider = &self.catalog.libraries[library];
            (
                provider
                    .by_name
                    .contains_key("javax/microedition/midlet/MIDlet"),
                provider.by_name.contains_key("java/lang/Float") == self.wants_cldc10,
                provider.fallback,
                provider.classes.len(),
                provider.name,
            )
        });
        let mut best = None;
        for library in providers {
            let provider = &self.catalog.libraries[library];
            let mut absent = 0;
            let mut missing = 0;
            for owner in &required_core {
                if let Some(&class) = provider.by_name.get(*owner) {
                    missing += self.missing(Candidate { library, class });
                } else {
                    absent += 1;
                }
            }
            if (absent, missing) == (0, 0) {
                return Some(library);
            }
            if best.is_none_or(|(score, _)| (absent, missing) < score) {
                best = Some(((absent, missing), library));
            }
        }
        best.map(|(_, library)| library)
    }

    fn choose(&self, owner: &str, boot: Option<usize>) -> Option<Candidate> {
        if self.project.contains_key(owner) {
            return None;
        }
        let accepts = |candidate| {
            let interface = self.catalog.definition(candidate).access & INTERFACE != 0;
            if interface {
                !self.requirements.instantiated_classes.contains(owner)
                    && !self.requirements.superclasses.contains(owner)
                    && !self.requirements.invoked_classes.contains(owner)
            } else {
                !self.requirements.declared_interfaces.contains(owner)
                    && !self.requirements.invoked_interfaces.contains(owner)
            }
        };
        if self.catalog.core_owners.contains(owner) {
            let library = boot?;
            let &class = self.catalog.libraries[library].by_name.get(owner)?;
            let candidate = Candidate { library, class };
            return accepts(candidate).then_some(candidate);
        }
        let alternatives = self.catalog.providers.get(owner)?;
        if let [only] = alternatives.as_slice()
            && !self.catalog.libraries[only.library].compile_only
        {
            return accepts(*only).then_some(*only);
        }
        alternatives
            .iter()
            .copied()
            .filter(|candidate| accepts(*candidate))
            .filter_map(|candidate| {
                let library = &self.catalog.libraries[candidate.library];
                let missing = self.missing(candidate);
                if library.compile_only && missing != 0 {
                    return None;
                }
                // A pool entry can be unused. Its tag breaks a tie between
                // candidates compatible with the instructions and hierarchy.
                let interface = self.catalog.definition(candidate).access & INTERFACE != 0;
                let pool_mismatch = self
                    .requirements
                    .interface_owners
                    .get(owner)
                    .is_some_and(|kinds| !kinds.contains(&interface));
                Some((
                    (
                        missing,
                        pool_mismatch,
                        library.compile_only,
                        library.fallback,
                        library.by_name.contains_key("java/lang/Object"),
                        library.classes.len(),
                        library.name,
                    ),
                    candidate,
                ))
            })
            .min_by_key(|(score, _)| *score)
            .map(|(_, candidate)| candidate)
    }

    fn supports_selected(
        &self,
        selected: &BTreeMap<&str, Candidate>,
        owner: &str,
        member: &Member,
        visited: &mut HashSet<String>,
    ) -> bool {
        if !visited.insert(owner.to_owned()) {
            return false;
        }
        let result = selected.get(owner).is_some_and(|&candidate| {
            let definition = self.catalog.definition(candidate);
            definition.declares(member)
                || member.name != "<init>"
                    && definition
                        .parents
                        .iter()
                        .any(|parent| self.supports_selected(selected, parent, member, visited))
        });
        visited.remove(owner);
        result
    }

    fn materialize(mut self, boot: Option<usize>, include_all: bool) -> Result<ApiSelection> {
        let mut extensions = BTreeMap::new();
        let mut pending: VecDeque<String> = if include_all {
            self.catalog
                .providers
                .keys()
                .map(|name| (*name).to_owned())
                .collect()
        } else {
            self.requirements.classes.iter().cloned().collect()
        };
        // The Java compiler needs language-level roots even when no constant
        // pool explicitly names them (for example Error in checked-exception
        // analysis of an ordinary method invocation).
        pending.extend(
            [
                "java/lang/Object",
                "java/lang/Class",
                "java/lang/String",
                "java/lang/Throwable",
                "java/lang/Exception",
                "java/lang/RuntimeException",
                "java/lang/Error",
                // Legacy javac lowers class literals through Class.forName
                // and translates a lookup failure to this supported CLDC error.
                "java/lang/NoClassDefFoundError",
            ]
            .into_iter()
            // Bytecode can throw these without naming them in its constant pool.
            .chain(crate::ir::failures::RUNTIME_EXCEPTIONS)
            // Literal presentation can introduce these constant owners without
            // a class-pool reference. Export them with the compiler roots too.
            .chain(crate::java::STANDARD_CONSTANT_OWNERS.iter().copied())
            .map(str::to_owned),
        );
        let mut visited = HashSet::default();
        let mut selected = BTreeMap::new();
        let mut classes = BTreeMap::new();
        let mut bytes = BTreeMap::new();
        let mut providers = BTreeMap::new();
        while let Some(name) = pending.pop_front() {
            if !visited.insert(name.clone()) || name.starts_with('[') {
                continue;
            }
            let Some(candidate) = self.choose(&name, boot) else {
                continue;
            };
            let definition = self.catalog.definition(candidate);
            selected.insert(definition.name, candidate);
            let class = ClassFile::parse(definition.bytes)
                .with_context(|| format!("parse bundled API {}", definition.name))?;
            let mut dependencies = Requirements::default();
            dependencies.declaration(&class);
            pending.extend(dependencies.classes);
            let library = &self.catalog.libraries[candidate.library];
            providers.insert(name.clone(), library.name.to_owned());
            if library.compile_only {
                // A handset extension adds methods to the exported stub. Only the
                // original SDK class is authoritative for hierarchy, access and throws.
                if let Some(base) = library.extension_bases.get(name.as_str()) {
                    classes.insert(name.clone(), ClassFile::parse(base)?);
                }
                let members = self
                    .requirements
                    .members
                    .get(&name)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();
                extensions.insert(
                    name,
                    super::inferred::CompileClass::reconstructed(definition.bytes, members),
                );
            } else {
                bytes.insert(definition.name, definition.bytes);
                classes.insert(name, class);
            }
        }
        let (mut inferred, inference_warnings) =
            super::inferred::build(&self.requirements, |name| {
                self.project.contains_key(name)
                    || selected.contains_key(name)
                    || !visited.contains(name) && self.choose(name, boot).is_some()
            })?;
        inferred.append(&mut extensions);
        self.requirements.warnings.extend(inference_warnings);
        for (owner, members) in &self.requirements.members {
            if self.project.contains_key(owner.as_str()) || !selected.contains_key(owner.as_str()) {
                continue;
            }
            for member in members {
                if !self.supports_selected(&selected, owner, member, &mut HashSet::default()) {
                    let kind = match member.is_static {
                        Some(true) => "static ",
                        Some(false) => "instance ",
                        None => "",
                    };
                    self.requirements.warnings.push(format!(
                        "selected API has no {kind}{} {}.{}{}",
                        if member.field { "field" } else { "method" },
                        owner,
                        member.name,
                        member.descriptor
                    ));
                }
            }
        }
        self.requirements.warnings.sort();
        self.requirements.warnings.dedup();
        Ok(ApiSelection {
            classes: classes.into_values().collect(),
            providers,
            warnings: self.requirements.warnings,
            bytes,
            inferred,
        })
    }
}
