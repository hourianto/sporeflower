#[allow(dead_code)]
#[path = "src/classfile/mod.rs"]
mod classfile;
#[path = "src/api/schema.rs"]
mod schema;
#[path = "src/api/writer.rs"]
mod writer;

use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, path::PathBuf};

fn text(out: &mut Vec<u8>, text: &str) -> Result<()> {
    out.extend(u32::try_from(text.len())?.to_be_bytes());
    out.extend(text.as_bytes());
    Ok(())
}

fn generate() -> Result<()> {
    println!("cargo:rerun-if-changed=api");
    println!("cargo:rerun-if-changed=src/api/schema.rs");
    println!("cargo:rerun-if-changed=src/api/writer.rs");
    println!("cargo:rerun-if-changed=src/classfile");
    let mut paths = fs::read_dir("api")?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "json"));
    paths.sort();
    let mut out = Vec::new();
    let mut payload = Vec::new();
    let mut definition_count = 0usize;
    out.extend(u32::try_from(paths.len())?.to_be_bytes());
    for path in paths {
        let mut catalog: schema::Catalog = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| path.display().to_string())?;
        text(&mut out, path.file_stem().unwrap().to_str().unwrap())?;
        out.push(u8::from(catalog.fallback));
        out.push(u8::from(catalog.compile_only));
        ensure!(
            catalog.compile_only || catalog.extensions.is_empty(),
            "SDK extensions must be compile-only"
        );
        if catalog.compile_only {
            out.extend(u32::try_from(catalog.extensions.len())?.to_be_bytes());
        }
        for ext in catalog.extensions {
            let donor_path = path.with_file_name(format!("{}.json", ext.provider));
            let donor: schema::Catalog = serde_json::from_slice(
                &fs::read(&donor_path).with_context(|| donor_path.display().to_string())?,
            )?;
            ensure!(
                !donor.compile_only,
                "an SDK extension needs a verified base"
            );
            let mut base = donor
                .classes
                .into_iter()
                .find(|c| c.name == ext.name)
                .with_context(|| format!("{} missing from {}", ext.name, ext.provider))?;
            text(&mut out, &base.name)?;
            let bytes = writer::class_bytes(&base)?;
            out.extend(u32::try_from(bytes.len())?.to_be_bytes());
            payload.extend(bytes);
            for field in ext.fields {
                ensure!(
                    !base.fields.iter().any(|f| f.name == field.name),
                    "extension redeclares field {}.{}",
                    base.name,
                    field.name
                );
                base.fields.push(field);
            }
            for method in ext.methods {
                ensure!(
                    !base.methods.iter().any(|m| m.name == method.name
                        && m.descriptor.split(')').next() == method.descriptor.split(')').next()),
                    "extension redeclares {}.{}{}",
                    base.name,
                    method.name,
                    method.descriptor
                );
                base.methods.push(method);
            }
            catalog.classes.push(base);
        }
        catalog.classes.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(u32::try_from(catalog.classes.len())?.to_be_bytes());
        definition_count += catalog.classes.len();
        for class in catalog.classes {
            text(&mut out, &class.name)?;
            out.extend((class.access as u16).to_be_bytes());
            let bytes = writer::class_bytes(&class)
                .with_context(|| format!("{} in {}", class.name, path.display()))?;
            out.extend(u32::try_from(bytes.len())?.to_be_bytes());
            payload.extend(bytes);
            out.extend(
                u32::try_from(class.interfaces.len() + usize::from(class.super_name.is_some()))?
                    .to_be_bytes(),
            );
            if let Some(parent) = &class.super_name {
                text(&mut out, parent)?;
            }
            for parent in &class.interfaces {
                text(&mut out, parent)?;
            }
            // The runtime searches this sorted index in place. Only classes
            // requested by the project need their member names paged in.
            let mut members: Vec<_> = class
                .fields
                .iter()
                .map(|f| (&f.name, &f.descriptor, f.access, true))
                .chain(
                    class
                        .methods
                        .iter()
                        .map(|m| (&m.name, &m.descriptor, m.access, false)),
                )
                .filter(|&(_, _, access, _)| access & 2 == 0)
                .map(|(name, descriptor, access, field)| {
                    (
                        name,
                        descriptor,
                        (u8::from(field) << 1) | u8::from(access & 8 != 0),
                    )
                })
                .collect();
            members.sort_unstable();
            let mut strings = Vec::new();
            out.extend(u32::try_from(members.len() * 9)?.to_be_bytes());
            for (name, descriptor, flags) in members {
                payload.extend(u32::try_from(strings.len())?.to_be_bytes());
                payload.extend(u16::try_from(name.len())?.to_be_bytes());
                payload.extend(u16::try_from(descriptor.len())?.to_be_bytes());
                payload.push(flags);
                strings.extend_from_slice(name.as_bytes());
                strings.extend_from_slice(descriptor.as_bytes());
            }
            out.extend(u32::try_from(strings.len())?.to_be_bytes());
            payload.extend(strings);
        }
    }
    let path =
        PathBuf::from(std::env::var_os("OUT_DIR").context("missing OUT_DIR")?).join("j2me-api.bin");
    let mut file = fs::File::create(path)?;
    file.write_all(b"SFAPI\0\x06\0")?;
    file.write_all(&u32::try_from(out.len())?.to_be_bytes())?;
    file.write_all(&u32::try_from(definition_count)?.to_be_bytes())?;
    file.write_all(&out)?;
    file.write_all(&payload)?;
    Ok(())
}

fn main() {
    generate().expect("generate bundled J2ME API declarations");
}
