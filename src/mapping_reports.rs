//! Optional authoring aids. References are counted from original bytecode;
//! coverage measures authored mappings, never automatically repaired names.
use anyhow::{Context, Result};
use sporeflower::{
    bytecode::{Operand, decode},
    classfile::{JvmType, MethodDescriptor},
    mappings::{DerivedDomain, MappingPlan, Target},
    naming::NamePlan,
    program::{MemberId, Program},
};
use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Write},
    fs,
    path::Path,
};

pub const NAMES: [&str; 3] = ["coverage.md", "usage-priority.tsv", "semantic-summary.md"];

#[derive(Default)]
struct Coverage {
    classes: usize,
    named_classes: usize,
    fields: usize,
    named_fields: usize,
    methods: usize,
    named_methods: usize,
    unread_fields: usize,
    ignored_classes: usize,
}

impl fmt::Display for Coverage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let members = self.fields + self.methods;
        let named = self.named_fields + self.named_methods;
        write!(
            f,
            "Coverage: {}/{} classes, {}/{} fields, {}/{} methods",
            self.named_classes,
            self.classes,
            self.named_fields,
            self.fields,
            self.named_methods,
            self.methods
        )?;
        if members > 0 {
            write!(
                f,
                " ({:.1}% members, {} remaining)",
                100.0 * named as f64 / members as f64,
                members - named
            )?;
        }
        write_counts(
            f,
            "\nExcluded: ",
            &[
                ("unread fields", self.unread_fields),
                ("already mapped classes", self.ignored_classes),
            ],
        )
    }
}

#[derive(Default)]
struct Semantics {
    domains: usize,
    values: usize,
    fields: usize,
    returns: usize,
    parameters: usize,
    arrays: usize,
    indexes: usize,
    slots: usize,
    records: usize,
    planes: usize,
    elements: usize,
    calls: usize,
    return_sources: usize,
    slot_sources: usize,
    conditional: usize,
    container_roles: usize,
    class_names: usize,
}

impl Semantics {
    fn new(program: &Program<'_>, maps: &MappingPlan) -> Result<Self> {
        let mut stats = Self {
            domains: maps.domains().len(),
            values: maps
                .domains()
                .iter()
                .map(|domain| domain.values.len())
                .sum(),
            calls: maps.calls().len(),
            ..Self::default()
        };
        for (target, contract) in maps.bindings() {
            let ty = match *target {
                Target::Field(member) => JvmType::parse(&program.field(member).descriptor)?,
                Target::Return(member) => {
                    MethodDescriptor::parse(&program.method(member).descriptor)?.return_type
                }
                Target::Parameter { method, index } => {
                    MethodDescriptor::parse(&program.method(method).descriptor)?
                        .parameters
                        .into_iter()
                        .nth(index)
                        .context("invalid mapped parameter index")?
                }
            };
            if matches!(ty, JvmType::Array(_)) {
                stats.arrays += usize::from(contract.leaf.is_some() || !contract.arrays.is_empty());
                stats.elements += usize::from(contract.leaf.is_some());
            } else if contract.leaf.is_some() {
                match target {
                    Target::Field(_) => stats.fields += 1,
                    Target::Return(_) => stats.returns += 1,
                    Target::Parameter { .. } => stats.parameters += 1,
                }
            }
            match &contract.derived {
                Some(DerivedDomain::Parameter(_)) => stats.return_sources += 1,
                Some(DerivedDomain::Slot { .. }) => stats.slot_sources += 1,
                Some(DerivedDomain::Conditional(cases)) => stats.conditional += cases.len(),
                None => {}
            }
            if let Some(container) = &contract.container {
                stats.container_roles += [container.elements, container.keys, container.values]
                    .into_iter()
                    .flatten()
                    .count();
            }
            stats.class_names += usize::from(contract.class_name);
            for array in contract.arrays.values() {
                stats.indexes += usize::from(array.index.is_some());
                stats.slots += usize::from(array.slots.is_some());
                if let Some(layout) = &array.records {
                    if layout.planes {
                        stats.planes += 1;
                    } else {
                        stats.records += 1;
                    }
                }
            }
        }
        Ok(stats)
    }
}

impl fmt::Display for Semantics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Semantics: {} domains, {} values; scalars: {} fields, {} returns, {} parameters",
            self.domains, self.values, self.fields, self.returns, self.parameters
        )?;
        if self.arrays > 0 {
            write!(f, "\nArrays: {}", self.arrays)?;
            write_counts(
                f,
                "; dimensions: ",
                &[
                    ("index", self.indexes),
                    ("slot", self.slots),
                    ("record", self.records),
                    ("plane", self.planes),
                ],
            )?;
            if self.elements > 0 {
                write!(f, "; elements: {}", self.elements)?;
            }
        }
        write_counts(
            f,
            "\nDerived domains: ",
            &[
                ("parameter returns", self.return_sources),
                ("table columns", self.slot_sources),
            ],
        )?;
        write_counts(
            f,
            "\nBindings: ",
            &[
                ("conditional", self.conditional),
                ("container roles", self.container_roles),
                ("class names", self.class_names),
                ("scoped calls", self.calls),
            ],
        )
    }
}

fn write_counts(f: &mut fmt::Formatter<'_>, prefix: &str, counts: &[(&str, usize)]) -> fmt::Result {
    let mut separator = prefix;
    for &(label, count) in counts {
        if count > 0 {
            write!(f, "{separator}{count} {label}")?;
            separator = ", ";
        }
    }
    Ok(())
}

pub struct Summary {
    coverage: Coverage,
    semantics: Semantics,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n{}", self.coverage, self.semantics)
    }
}

struct UsageMember<'a> {
    uses: usize,
    field: bool,
    owner: usize,
    original: &'a str,
    descriptor: &'a str,
    emitted: &'a str,
    mapped: bool,
    unread: bool,
}

pub fn write(
    root: &Path,
    program: &Program<'_>,
    names: &NamePlan,
    maps: &MappingPlan,
) -> Result<Summary> {
    fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
    let mut stats = Summary {
        coverage: Coverage::default(),
        semantics: Semantics::new(program, maps)?,
    };
    let mut coverage = String::new();
    let mut usage = String::from(
        "uses\tkind\towner\tname\tdescriptor\tsource_owner\tsource_name\tmapped\tstatus\n",
    );
    let mut counts = HashMap::<(bool, MemberId), usize>::new();
    let mut read_fields = HashSet::new();
    for class in program.classes().iter().take(program.own_count()) {
        for method in &class.methods {
            let Some(code) = &method.code else { continue };
            // Malformed methods already have a decompilation diagnostic. Do not
            // let an optional priority report hide the rest of the source.
            let Ok(instructions) = decode(&code.bytes) else {
                continue;
            };
            for instruction in instructions {
                if !(0xb2..=0xb9).contains(&instruction.opcode) {
                    continue;
                }
                let index = match instruction.operand {
                    Operand::Constant(index) | Operand::InterfaceCall { index, .. } => index,
                    _ => continue,
                };
                let Ok(reference) = class.constant_pool.member_ref(index) else {
                    continue;
                };
                let field = instruction.opcode <= 0xb5;
                let member = if field {
                    program.resolve_field(reference.owner, reference.name, reference.descriptor)
                } else {
                    program.resolve_method(reference.owner, reference.name, reference.descriptor)
                };
                if let Some(member) = member.filter(|member| program.is_own(member.class)) {
                    *counts.entry((field, member)).or_default() += 1;
                    if matches!(instruction.opcode, 0xb2 | 0xb4) {
                        read_fields.insert(member);
                    }
                }
            }
        }
    }
    let mut members = Vec::new();
    for class_id in 0..program.own_count() {
        if maps.ignores(class_id) {
            stats.coverage.ignored_classes += 1;
            continue;
        }
        let class = program.class(class_id);
        stats.coverage.classes += 1;
        stats.coverage.named_classes += usize::from(maps.names.classes.contains_key(&class_id));
        let mut field_count = 0;
        let mut field_total = 0;
        let mut method_count = 0;
        let mut method_total = 0;
        for field in [true, false] {
            let len = if field {
                class.fields.len()
            } else {
                class.methods.len()
            };
            for index in 0..len {
                let id = MemberId {
                    class: class_id,
                    index,
                };
                let (original, descriptor, emitted, mapped) = if field {
                    let member = program.field(id);
                    if member.synthetic {
                        continue;
                    }
                    (
                        &member.name,
                        &member.descriptor,
                        names.field_name(id),
                        maps.names.fields.contains_key(&id),
                    )
                } else {
                    let member = program.method(id);
                    if member.name.starts_with('<')
                        || member.synthetic
                        || member.access_flags & 0x0040 != 0
                    {
                        continue;
                    }
                    (
                        &member.name,
                        &member.descriptor,
                        names.method_name(id),
                        maps.names.methods.contains_key(&id),
                    )
                };
                let unread = field && !read_fields.contains(&id);
                if !field {
                    method_total += 1;
                    method_count += usize::from(mapped);
                } else if !unread {
                    field_total += 1;
                    field_count += usize::from(mapped);
                } else {
                    stats.coverage.unread_fields += 1;
                }
                members.push(UsageMember {
                    uses: counts.get(&(field, id)).copied().unwrap_or(0),
                    field,
                    owner: class_id,
                    original,
                    descriptor,
                    emitted,
                    mapped,
                    unread,
                });
            }
        }
        stats.coverage.fields += field_total;
        stats.coverage.named_fields += field_count;
        stats.coverage.methods += method_total;
        stats.coverage.named_methods += method_count;
        writeln!(
            coverage,
            "|`{}`|`{}`|{}|{}/{}|{}/{}|",
            markdown(&class.name),
            markdown(names.class_name(class_id)),
            maps.names.classes.contains_key(&class_id),
            field_count,
            field_total,
            method_count,
            method_total
        )?;
    }
    coverage = format!(
        "# Authored mapping coverage\n\n{}\n\n|Original|Source|Named|Fields|Methods|\n|---|---|---:|---:|---:|\n{coverage}",
        stats.coverage
    );
    members.sort_by(|a, b| {
        a.unread
            .cmp(&b.unread)
            .then_with(|| b.uses.cmp(&a.uses))
            .then_with(|| {
                (a.owner, a.field, a.original, a.descriptor).cmp(&(
                    b.owner,
                    b.field,
                    b.original,
                    b.descriptor,
                ))
            })
    });
    for member in members {
        let status = if member.unread {
            "UNREAD"
        } else if member.mapped {
            "MAPPED"
        } else {
            "UNMAPPED"
        };
        writeln!(
            usage,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{status}",
            member.uses,
            if member.field { "field" } else { "method" },
            tsv(&program.class(member.owner).name),
            tsv(member.original),
            tsv(member.descriptor),
            tsv(names.class_name(member.owner)),
            tsv(member.emitted),
            member.mapped
        )?;
    }
    let mut semantics = String::from("# Semantic mappings\n\n");
    writeln!(semantics, "{}\n", stats.semantics)?;
    if !maps.domains().is_empty() {
        semantics.push_str("## Domains\n\nContract references use unique short names.\n\n|Domain|Kind|Values|Packed fields|\n|---|---|---:|---:|\n");
    }
    let mut short_counts = HashMap::<&str, usize>::new();
    for domain in maps.domains() {
        *short_counts
            .entry(domain.owner.rsplit('/').next().unwrap())
            .or_default() += 1;
    }
    let domain_names: Vec<_> = maps
        .domains()
        .iter()
        .map(|domain| {
            let short = domain.owner.rsplit('/').next().unwrap();
            markdown(if short_counts[short] == 1 {
                short
            } else {
                &domain.owner
            })
            .replace('/', ".")
        })
        .collect();
    for domain in maps.domains() {
        writeln!(
            semantics,
            "|`{}`|{:?}|{}|{}|",
            markdown(&domain.owner.replace('/', ".")),
            domain.kind,
            domain.values.len(),
            domain.bit_fields.len()
        )?;
    }
    if !maps.bindings().is_empty() {
        semantics.push_str("\n## Member contracts (original JVM names)\n");
    }
    let mut bindings: Vec<_> = maps.bindings().iter().collect();
    bindings.sort_by_key(|(target, _)| match **target {
        Target::Field(member) => (false, member, None),
        Target::Return(member) => (true, member, None),
        Target::Parameter { method, index } => (true, method, Some(index)),
    });
    let mut previous = None;
    for (target, contract) in bindings {
        let (member, role, field) = match *target {
            Target::Field(member) => (member, String::new(), true),
            Target::Return(member) => (member, "return".into(), false),
            Target::Parameter { method, index } => (method, format!("parameter {index}"), false),
        };
        if previous != Some((field, member)) {
            if previous.is_some() {
                semantics.push('\n');
            }
            if previous.is_none_or(|(was_field, _)| was_field != field) {
                writeln!(
                    semantics,
                    "\n### {}\n",
                    if field { "Fields" } else { "Methods" }
                )?;
            }
            write!(
                semantics,
                "- `{}`: ",
                markdown(&identity(program, member, field))
            )?;
        } else {
            semantics.push_str("; ");
        }
        if !field {
            write!(semantics, "{role}: ")?;
        }
        semantics.push_str(&describe_contract(&domain_names, contract));
        previous = Some((field, member));
    }
    if previous.is_some() {
        semantics.push('\n');
    }
    if !maps.calls().is_empty() {
        semantics.push_str("\n## Scoped calls\n\nOffsets are original invoke byte offsets; parameter indexes exclude `this`.\n\n");
        let mut calls: Vec<_> = maps.calls().iter().collect();
        calls.sort_by_key(|(site, _)| **site);
        for (site, domain) in calls {
            let role = site
                .parameter
                .map_or_else(|| "return".into(), |index| format!("parameter {index}"));
            writeln!(
                semantics,
                "- `{}` at {} ({role}): `{}`",
                markdown(&identity(program, site.method, false)),
                site.offset,
                domain_names[domain.0]
            )?;
        }
    }
    for (name, text) in NAMES.into_iter().zip([coverage, usage, semantics]) {
        let path = root.join(name);
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    }
    Ok(stats)
}

fn identity(program: &Program<'_>, member: MemberId, field: bool) -> String {
    let (name, descriptor) = if field {
        let member = program.field(member);
        (&member.name, &member.descriptor)
    } else {
        let member = program.method(member);
        (&member.name, &member.descriptor)
    };
    format!(
        "{}.{}{}",
        program.class(member.class).name,
        name,
        descriptor
    )
}

fn describe_contract(
    domain_names: &[String],
    contract: &sporeflower::mappings::Contract,
) -> String {
    let mut parts = Vec::new();
    let domain = |id: sporeflower::mappings::DomainId| format!("`{}`", domain_names[id.0]);
    if let Some(leaf) = contract.leaf {
        parts.push(domain(leaf));
    }
    if contract.class_name {
        parts.push("class-name string".into());
    }
    for (dimension, array) in &contract.arrays {
        if let Some(id) = array.index {
            parts.push(format!("dimension {dimension} index {}", domain(id)));
        }
        if let Some(id) = array.slots {
            parts.push(format!("dimension {dimension} slots {}", domain(id)));
        }
        if let Some(layout) = &array.records {
            parts.push(format!(
                "dimension {dimension} {} {} (stride {}, header {})",
                if layout.planes { "planes" } else { "records" },
                domain(layout.domain),
                layout.stride,
                layout.offset
            ));
        }
    }
    if let Some(container) = &contract.container {
        for (role, id) in [
            ("elements", container.elements),
            ("keys", container.keys),
            ("values", container.values),
        ] {
            if let Some(id) = id {
                parts.push(format!("{role} {}", domain(id)));
            }
        }
    }
    if let Some(derived) = &contract.derived {
        use sporeflower::mappings::DerivedDomain;
        match derived {
            DerivedDomain::Parameter(index) => parts.push(format!("from parameter {index}")),
            DerivedDomain::Slot {
                parameter,
                dimension,
                slot,
            } => parts.push(format!(
                "from parameter {parameter}, dimension {dimension}, slot {slot}"
            )),
            DerivedDomain::Conditional(cases) => {
                for case in cases {
                    let condition = if let Some(value) = case.equals {
                        format!("== {value}")
                    } else if let Some(value) = case.not_equals {
                        format!("!= {value}")
                    } else {
                        "otherwise".into()
                    };
                    parts.push(format!(
                        "{} when parameter {} {condition}",
                        domain(case.domain),
                        case.parameter
                    ));
                }
            }
        }
    }
    parts.join("; ")
}

fn tsv(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\0', "\\0")
}
fn markdown(text: &str) -> String {
    tsv(text).replace('|', "&#124;").replace('`', "&#96;")
}
