//! Embedded CLDC, MIDP, JSR and vendor API declarations.
//!
//! Selection uses original JVM descriptors and invocation kinds. A selected class
//! always comes from one provider: incompatible SDK revisions are never combined
//! into a fictitious API. Separate bytecode-inferred compiler placeholders are
//! export-only and never participate in semantic analysis. The exported JAR is
//! a compile-time library, not an emulator.

mod inferred;
mod requirements;
mod schema;
mod selection;
mod writer;

use crate::hash::{HashMap, HashSet};
use crate::{
    Result,
    classfile::{ClassFile, binary::Reader},
};
#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use anyhow::ensure;
use std::{collections::BTreeMap, sync::OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::{io::Write, path::Path};

static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/j2me-api.bin"));

#[derive(Clone, Debug, Default)]
pub struct ApiOptions {
    /// Manifest MicroEdition-Configuration, normally `CLDC-1.0` or `CLDC-1.1`.
    pub configuration: Option<String>,
    /// Export the entire selected API surface rather than its dependency closure.
    pub include_all: bool,
    /// Additional real API declarations needed by mapping constant providers.
    /// Missing catalog owners do not manufacture analysis classes or stubs.
    pub additional_roots: Vec<String>,
}

/// Immutable, shared API metadata. Class bytes and names borrow the embedded pack.
pub struct ApiCatalog {
    libraries: Vec<Library>,
    providers: HashMap<&'static str, tinyvec::TinyVec<[Candidate; 1]>>,
    core_owners: HashSet<&'static str>,
    boot_providers: Vec<usize>,
}

struct Library {
    name: &'static str,
    fallback: bool,
    compile_only: bool,
    extension_bases: HashMap<&'static str, &'static [u8]>,
    classes: Vec<Definition>,
    by_name: HashMap<&'static str, usize>,
}

struct Definition {
    name: &'static str,
    access: u16,
    bytes: &'static [u8],
    parents: tinyvec::TinyVec<[&'static str; 1]>,
    members: &'static [[u8; 9]],
    member_names: &'static [u8],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Candidate {
    library: usize,
    class: usize,
}

/// Provenanced declarations for analysis, their exact corresponding compile
/// bytes, and separate export-only placeholders for unknown external classes.
pub struct ApiSelection {
    pub classes: Vec<ClassFile>,
    pub providers: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    bytes: BTreeMap<&'static str, &'static [u8]>,
    // Compiler placeholders must never join `classes`: hierarchy and exception
    // analysis may only consume declarations with actual API provenance.
    inferred: BTreeMap<String, inferred::CompileClass>,
}

impl ApiCatalog {
    pub fn bundled() -> Result<&'static Self> {
        static CATALOG: OnceLock<std::result::Result<ApiCatalog, String>> = OnceLock::new();
        match CATALOG.get_or_init(|| Self::read(PACKED).map_err(|error| format!("{error:#}"))) {
            Ok(catalog) => Ok(catalog),
            Err(message) => Err(anyhow::anyhow!(message.clone())),
        }
    }

    pub fn select(&self, project: &[ClassFile], options: &ApiOptions) -> Result<ApiSelection> {
        self.select_with_classpath(project, &[], options)
    }

    /// Explicit library declarations take precedence over bundled and inferred
    /// exports. They are supplied to semantic analysis separately by the caller.
    pub fn select_with_classpath(
        &self,
        project: &[ClassFile],
        classpath: &[ClassFile],
        options: &ApiOptions,
    ) -> Result<ApiSelection> {
        selection::select(self, project, classpath, options)
    }

    pub fn variant_count(&self) -> usize {
        self.libraries.len()
    }
    pub fn class_count(&self) -> usize {
        self.providers.len()
    }

    pub(crate) fn core_platform_class(&self, name: &str) -> bool {
        self.provided_by(name, |library, _| {
            library.starts_with("cldcapi") || library.starts_with("midpapi")
        })
    }

    /// Public Java boot classes present even on the minimum supported CLDC profile.
    pub(crate) fn baseline_java_class(&self, name: &str) -> bool {
        name.starts_with("java/")
            && self.provided_by(name, |library, class| {
                library.starts_with("cldcapi10-") && class.access & crate::classfile::PUBLIC != 0
            })
    }

    fn provided_by(&self, name: &str, matches: impl Fn(&str, &Definition) -> bool) -> bool {
        self.providers.get(name).is_some_and(|providers| {
            providers.iter().any(|&candidate| {
                matches(
                    self.libraries[candidate.library].name,
                    self.definition(candidate),
                )
            })
        })
    }

    fn definition(&self, candidate: Candidate) -> &Definition {
        &self.libraries[candidate.library].classes[candidate.class]
    }

    fn read(bytes: &'static [u8]) -> Result<Self> {
        let mut data = Reader::new(bytes);
        ensure!(
            data.take(8)? == b"SFAPI\0\x06\0",
            "unsupported API declaration pack"
        );
        let index_len = data.u4()? as usize;
        let definition_count = data.u4()? as usize;
        let mut input = Reader::new(data.take(index_len)?);
        let library_count = input.u4()? as usize;
        let mut libraries = Vec::with_capacity(library_count);
        let mut providers: HashMap<_, tinyvec::TinyVec<[Candidate; 1]>> =
            HashMap::with_capacity_and_hasher(definition_count, Default::default());
        for library in 0..library_count {
            let name = std::str::from_utf8(api_blob(&mut input)?)?;
            let fallback = input.u1()? != 0;
            let compile_only = input.u1()? != 0;
            let mut extension_bases = HashMap::default();
            if compile_only {
                for _ in 0..input.u4()? {
                    let owner = std::str::from_utf8(api_blob(&mut input)?)?;
                    extension_bases.insert(owner, data.take(input.u4()? as usize)?);
                }
            }
            let class_count = input.u4()? as usize;
            let mut classes = Vec::with_capacity(class_count);
            let mut by_name = HashMap::with_capacity_and_hasher(class_count, Default::default());
            for class in 0..class_count {
                let name = std::str::from_utf8(api_blob(&mut input)?)?;
                let access = input.u2()?;
                let bytes = data.take(input.u4()? as usize)?;
                let parent_count = input.u4()? as usize;
                let mut parents = tinyvec::TinyVec::with_capacity(parent_count);
                for _ in 0..parent_count {
                    parents.push(std::str::from_utf8(api_blob(&mut input)?)?);
                }
                let (members, remainder) = data.take(input.u4()? as usize)?.as_chunks::<9>();
                ensure!(remainder.is_empty(), "invalid API member index");
                let member_names = data.take(input.u4()? as usize)?;
                ensure!(
                    by_name.insert(name, class).is_none(),
                    "duplicate API class {name}"
                );
                classes.push(Definition {
                    name,
                    access,
                    bytes,
                    parents,
                    members,
                    member_names,
                });
                providers
                    .entry(name)
                    .or_default()
                    .push(Candidate { library, class });
            }
            libraries.push(Library {
                name,
                fallback,
                compile_only,
                extension_bases,
                classes,
                by_name,
            });
        }
        ensure!(
            input.remaining() == 0 && data.remaining() == 0,
            "trailing API declaration data"
        );
        let boot_providers: Vec<_> = providers
            .get("java/lang/Object")
            .into_iter()
            .flatten()
            .map(|candidate| candidate.library)
            .collect();
        let standalone: Vec<_> = boot_providers
            .iter()
            .copied()
            .filter(|&library| {
                !libraries[library]
                    .by_name
                    .contains_key("javax/microedition/midlet/MIDlet")
            })
            .collect();
        let mut core_owners = HashSet::default();
        for &library in if standalone.is_empty() {
            &boot_providers
        } else {
            &standalone
        } {
            core_owners.extend(
                libraries[library]
                    .by_name
                    .keys()
                    .copied()
                    .filter(|name| name.starts_with("java/")),
            );
        }
        Ok(Self {
            libraries,
            providers,
            core_owners,
            boot_providers,
        })
    }
}

impl Definition {
    fn declares(&self, member: &requirements::Member) -> bool {
        let requested = (
            member.name.as_bytes(),
            member.descriptor.as_bytes(),
            member.field,
            member.is_static,
        );
        self.members
            .binary_search_by_key(&requested, |entry| {
                let start = u32::from_be_bytes(entry[..4].try_into().unwrap()) as usize;
                let name_len = u16::from_be_bytes([entry[4], entry[5]]) as usize;
                let desc_len = u16::from_be_bytes([entry[6], entry[7]]) as usize;
                let (name, desc) =
                    self.member_names[start..start + name_len + desc_len].split_at(name_len);
                (
                    name,
                    desc,
                    entry[8] & 2 != 0,
                    member.is_static.map(|_| entry[8] & 1 != 0),
                )
            })
            .is_ok()
    }
}

impl ApiSelection {
    pub fn inferred_class_count(&self) -> usize {
        self.inferred.len()
    }

    /// Write deterministic compile-only declarations. No SDK implementation is copied.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_jar(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut pending = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("stage API stubs {}", path.display()))?;
        let mut archive = zip::ZipWriter::new(&mut pending);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        archive.start_file("META-INF/MANIFEST.MF", options)?;
        write!(
            archive,
            "Manifest-Version: 1.0\r\nJ2ME-Stub-Kind: compile-only\r\nJ2ME-Stub-Fallback: {}\r\nJ2ME-Inferred-Stub-Count: {}\r\n\r\n",
            !self.inferred.is_empty(),
            self.inferred.len()
        )?;
        for (name, bytes) in &self.bytes {
            archive.start_file(format!("{name}.class"), options)?;
            archive.write_all(bytes)?;
        }
        for (name, class) in &self.inferred {
            archive.start_file(format!("{name}.class"), options)?;
            archive.write_all(&class.bytes)?;
        }
        archive.start_file("META-INF/sporeflower-api.tsv", options)?;
        archive.write_all(b"class\tprovider\n")?;
        for (name, provider) in &self.providers {
            writeln!(archive, "{name}\t{provider}")?;
        }
        if !self.inferred.is_empty() {
            archive.start_file("META-INF/sporeflower-inferred-api.json", options)?;
            serde_json::to_writer_pretty(&mut archive, &self.inferred)?;
            archive.write_all(b"\n")?;
        }
        archive.finish()?;
        pending
            .persist(path)
            .with_context(|| format!("replace API stubs {}", path.display()))?;
        Ok(())
    }
}

fn api_blob<'a>(input: &mut Reader<'a>) -> Result<&'a [u8]> {
    let length = input.u4()? as usize;
    input.take(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_versions_follow_the_emitted_declarations() {
        use serde_json::json;
        let version = |changes: serde_json::Value| {
            let mut value =
                json!({"name":"Example","superName":"java/lang/Object","version":52,"access":33});
            value
                .as_object_mut()
                .unwrap()
                .extend(changes.as_object().unwrap().clone());
            let class = serde_json::from_value(value).unwrap();
            let bytes = writer::class_bytes(&class).unwrap();
            (
                u16::from_be_bytes([bytes[4], bytes[5]]),
                u16::from_be_bytes([bytes[6], bytes[7]]),
            )
        };
        assert_eq!(version(json!({"version": (3 << 16) | 45})), (3, 45));
        assert_eq!(
            version(
                json!({"methods":[{"name":"<init>","descriptor":"([Lsdk/Outer$Entry;)V","access":1}]})
            ),
            (0, 47)
        );
        assert_eq!(
            version(
                json!({"access":1537,"methods":[{"name":"ready","descriptor":"()V","access":1025}]})
            ),
            (0, 47)
        );
        for modern in [
            json!({"name":"post-1.4"}),
            json!({"access":0x4031}),
            json!({"enclosing":["Outer",null,null]}),
            json!({"innerClasses":[["Outer$Tag","Outer","Tag",0x2601]]}),
            json!({"fields":[{"name":"value","descriptor":"I","access":0x4019}]}),
            json!({"fields":[{"name":"values","descriptor":"Ljava/util/List;","access":1,"signature":"Ljava/util/List<Ljava/lang/String;>;"}]}),
            json!({"methods":[{"name":"write","descriptor":"([Lapi/1Data;)V","access":1}]}),
            json!({"methods":[{"name":"write","descriptor":"([I)V","access":0x81}]}),
            json!({"access":1537,"methods":[{"name":"ready","descriptor":"()V","access":1}]}),
            json!({"access":1537,"methods":[{"name":"ready","descriptor":"()V","access":9}]}),
        ] {
            assert_eq!(version(modern.clone()), (0, 52), "{modern}");
        }
    }

    #[test]
    fn legacy_stub_encodes_synthetic_members_as_attributes() {
        let declaration = serde_json::from_value(serde_json::json!({
            "name":"Outer$Inner","version":50,"superName":"java/lang/Object","access":33,
            "fields":[{"name":"this$0","descriptor":"LOuter;","access":0x1010}],
            "methods":[{"name":"access$000","descriptor":"()V","access":0x1008}]
        }))
        .unwrap();
        let class = ClassFile::parse(&writer::class_bytes(&declaration).unwrap()).unwrap();
        assert_eq!(class.major_version, 47);
        assert_eq!(class.fields[0].access_flags, 0x10);
        assert!(class.fields[0].synthetic);
        assert_eq!(class.methods[0].access_flags, 8);
        assert!(class.methods[0].synthetic);
    }

    #[test]
    fn provider_lookup_agrees_with_its_exported_field_and_method_declarations() {
        for library in &ApiCatalog::bundled().unwrap().libraries {
            for definition in &library.classes {
                let class = ClassFile::parse(definition.bytes).unwrap();
                let fields = class
                    .fields
                    .iter()
                    .map(|f| (&f.name, &f.descriptor, f.access_flags, true));
                let methods = class
                    .methods
                    .iter()
                    .map(|m| (&m.name, &m.descriptor, m.access_flags, false));
                let mut visible = 0;
                for (name, descriptor, access, field) in fields.chain(methods) {
                    let public_api = access & 2 == 0;
                    visible += usize::from(public_api);
                    for is_static in [None, Some(false), Some(true)] {
                        let member = requirements::Member {
                            name: name.clone(),
                            descriptor: descriptor.clone(),
                            field,
                            is_static,
                        };
                        assert_eq!(
                            definition.declares(&member),
                            public_api && is_static.is_none_or(|s| s == (access & 8 != 0)),
                            "{} in {}: {member:?}",
                            class.name,
                            library.name
                        );
                    }
                }
                assert_eq!(definition.members.len(), visible, "{}", class.name);
            }
        }
    }

    #[test]
    fn failed_export_preserves_previous_api_jar() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("api.jar");
        std::fs::write(&path, b"previous API").unwrap();
        // ZIP filenames are limited to u16 bytes; fail after writing the manifest.
        let invalid_name: &'static str = Box::leak("x".repeat(65536).into_boxed_str());
        let selected = ApiSelection {
            classes: vec![],
            providers: BTreeMap::new(),
            warnings: vec![],
            bytes: [(invalid_name, &b"class"[..])].into(),
            inferred: BTreeMap::new(),
        };
        assert!(selected.write_jar(&path).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"previous API");
        assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 1);
    }
}
