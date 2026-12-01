//! Small declaration-only classfile writer used for catalogs and inferred exports.
//!
//! The output contains no SDK implementation. Concrete methods throw immediately,
//! including constructors, which need not initialize `this` before throwing.
use super::schema;
use crate::classfile::{MethodDescriptor, binary::Pool, descriptor};
use anyhow::{Result, bail};

impl Pool {
    fn constant(&mut self, descriptor: &str, text: &str) -> Result<u16> {
        let (tag, bytes) = match descriptor {
            "J" => (5, text.parse::<i64>()?.to_be_bytes().to_vec()),
            "F" => (4, u32::from_str_radix(text, 16)?.to_be_bytes().to_vec()),
            "D" => (6, u64::from_str_radix(text, 16)?.to_be_bytes().to_vec()),
            "Ljava/lang/String;" => {
                let index = self.text(text)?;
                (8, index.to_be_bytes().to_vec())
            }
            "Z" | "B" | "C" | "S" | "I" => (3, text.parse::<i32>()?.to_be_bytes().to_vec()),
            _ => bail!("unsupported constant descriptor {descriptor}"),
        };
        self.insert(tag, bytes)
    }
}

fn u16be(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_be_bytes());
}
fn u32be(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_be_bytes());
}

fn attribute(pool: &mut Pool, name: &str, body: Vec<u8>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(body.len() + 6);
    u16be(&mut out, pool.text(name)?);
    u32be(&mut out, body.len().try_into()?);
    out.extend(body);
    Ok(out)
}

fn signature(pool: &mut Pool, value: &Option<String>, attrs: &mut Vec<Vec<u8>>) -> Result<()> {
    if let Some(value) = value {
        let index = pool.text(value)?;
        attrs.push(attribute(pool, "Signature", index.to_be_bytes().to_vec())?);
    }
    Ok(())
}

const SYNTHETIC: u16 = 0x1000;

fn declaration_access(
    pool: &mut Pool,
    access: u32,
    version: u16,
    attrs: &mut Vec<Vec<u8>>,
) -> Result<u16> {
    if access & 0x20000 != 0 {
        attrs.push(attribute(pool, "Deprecated", Vec::new())?);
    }
    let flags = access as u16;
    if version < 49 && flags & SYNTHETIC != 0 {
        attrs.push(attribute(pool, "Synthetic", Vec::new())?);
        Ok(flags & !SYNTHETIC)
    } else {
        Ok(flags)
    }
}

fn attributes(out: &mut Vec<u8>, attrs: Vec<Vec<u8>>) -> Result<()> {
    u16be(out, attrs.len().try_into()?);
    for attr in attrs {
        out.extend(attr);
    }
    Ok(())
}

// Modern SDK builds often contain plain Java 1.3 declarations. Keep the
// original version for declarations whose names, flags or attributes need it.
fn stub_version(class: &schema::Class) -> u32 {
    use crate::classfile::{
        ABSTRACT, FINAL, INTERFACE, NATIVE, PRIVATE, PROTECTED, PUBLIC, STATIC, STRICT, SUPER,
        SYNCHRONIZED, TRANSIENT, VOLATILE,
    };
    const VISIBILITY: u16 = PUBLIC | PRIVATE | PROTECTED;
    const CLASS: u16 = PUBLIC | FINAL | SUPER | INTERFACE | ABSTRACT | SYNTHETIC;
    const INNER: u16 = VISIBILITY | STATIC | FINAL | INTERFACE | ABSTRACT;
    const FIELD: u16 = VISIBILITY | STATIC | FINAL | VOLATILE | TRANSIENT | SYNTHETIC;
    const METHOD: u16 =
        VISIBILITY | STATIC | FINAL | SYNCHRONIZED | NATIVE | ABSTRACT | STRICT | SYNTHETIC;

    fn flags_fit(access: u32, allowed: u16) -> bool {
        access & !(u32::from(allowed) | 0x20000) == 0 // Deprecated is emitted as an attribute.
    }
    fn identifier(s: &str) -> bool {
        let mut bytes = s.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
            && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
    }
    fn binary_name(s: &str) -> bool {
        s.split('/').all(identifier)
    }
    fn legacy_types(s: &str) -> bool {
        descriptor::types(s)
            .is_ok_and(|mut types| types.all(|ty| ty.object_name().is_none_or(binary_name)))
    }
    if class.version as u16 <= 48
        || class.signature.is_some()
        || class.enclosing.is_some()
        || !flags_fit(class.access, CLASS)
        || !binary_name(&class.name)
        || !class
            .super_name
            .iter()
            .chain(&class.interfaces)
            .all(|s| binary_name(s))
        || !class
            .inner_classes
            .iter()
            .all(|(inner, outer, simple, flags)| {
                flags_fit(*flags, INNER)
                    && binary_name(inner)
                    && outer.as_deref().is_none_or(binary_name)
                    && simple.as_deref().is_none_or(identifier)
            })
        || !class.fields.iter().all(|f| {
            f.signature.is_none()
                && flags_fit(f.access, FIELD)
                && identifier(&f.name)
                && legacy_types(&f.descriptor)
        })
        || !class.methods.iter().all(|m| {
            m.signature.is_none()
                && flags_fit(m.access, METHOD)
                && (matches!(m.name.as_str(), "<init>" | "<clinit>") || identifier(&m.name))
                && (class.access as u16 & INTERFACE == 0
                    || m.name == "<clinit>"
                    || m.access as u16 & !SYNTHETIC == PUBLIC | ABSTRACT)
                && legacy_types(&m.descriptor)
                && m.exceptions.iter().all(|s| binary_name(s))
        })
    {
        class.version
    } else {
        47
    }
}

pub fn class_bytes(class: &schema::Class) -> Result<Vec<u8>> {
    let version = stub_version(class);
    let major = version as u16;
    let mut pool = Pool::default();
    let mut body = Vec::new();
    let mut class_attrs = Vec::new();
    u16be(
        &mut body,
        declaration_access(&mut pool, class.access, major, &mut class_attrs)?,
    );
    u16be(&mut body, pool.class(&class.name)?);
    u16be(
        &mut body,
        match &class.super_name {
            Some(name) => pool.class(name)?,
            None => 0,
        },
    );
    u16be(&mut body, class.interfaces.len().try_into()?);
    for interface in &class.interfaces {
        u16be(&mut body, pool.class(interface)?);
    }
    u16be(&mut body, class.fields.len().try_into()?);
    for field in &class.fields {
        let mut attrs = Vec::new();
        u16be(
            &mut body,
            declaration_access(&mut pool, field.access, major, &mut attrs)?,
        );
        u16be(&mut body, pool.text(&field.name)?);
        u16be(&mut body, pool.text(&field.descriptor)?);
        signature(&mut pool, &field.signature, &mut attrs)?;
        if let Some(value) = &field.constant {
            let index = pool.constant(&field.descriptor, value)?;
            attrs.push(attribute(
                &mut pool,
                "ConstantValue",
                index.to_be_bytes().to_vec(),
            )?);
        }
        attributes(&mut body, attrs)?;
    }
    u16be(&mut body, class.methods.len().try_into()?);
    for method in &class.methods {
        let mut attrs = Vec::new();
        u16be(
            &mut body,
            declaration_access(&mut pool, method.access, major, &mut attrs)?,
        );
        u16be(&mut body, pool.text(&method.name)?);
        u16be(&mut body, pool.text(&method.descriptor)?);
        signature(&mut pool, &method.signature, &mut attrs)?;
        if !method.exceptions.is_empty() {
            let mut exceptions = Vec::new();
            u16be(&mut exceptions, method.exceptions.len().try_into()?);
            for exception in &method.exceptions {
                u16be(&mut exceptions, pool.class(exception)?);
            }
            attrs.push(attribute(&mut pool, "Exceptions", exceptions)?);
        }
        if method.access & (0x0400 | 0x0100) == 0 {
            let mut code = Vec::new();
            u16be(&mut code, 1);
            u16be(
                &mut code,
                MethodDescriptor::parse(&method.descriptor)?.parameter_slots()
                    + u16::from(method.access & 8 == 0),
            );
            u32be(&mut code, 2);
            code.extend([0x01, 0xbf]); // aconst_null; athrow
            u16be(&mut code, 0);
            u16be(&mut code, 0);
            attrs.push(attribute(&mut pool, "Code", code)?);
        }
        attributes(&mut body, attrs)?;
    }
    signature(&mut pool, &class.signature, &mut class_attrs)?;
    if !class.inner_classes.is_empty() {
        let mut inner = Vec::new();
        u16be(&mut inner, class.inner_classes.len().try_into()?);
        for (name, outer, simple, access) in &class.inner_classes {
            u16be(&mut inner, pool.class(name)?);
            u16be(
                &mut inner,
                match outer {
                    Some(name) => pool.class(name)?,
                    None => 0,
                },
            );
            u16be(
                &mut inner,
                match simple {
                    Some(name) => pool.text(name)?,
                    None => 0,
                },
            );
            u16be(&mut inner, *access as u16);
        }
        class_attrs.push(attribute(&mut pool, "InnerClasses", inner)?);
    }
    if let Some((owner, name, descriptor)) = &class.enclosing {
        let mut enclosing = Vec::new();
        u16be(&mut enclosing, pool.class(owner)?);
        let method = match (name, descriptor) {
            (Some(name), Some(descriptor)) => pool.pair(name, descriptor)?,
            _ => 0,
        };
        u16be(&mut enclosing, method);
        class_attrs.push(attribute(&mut pool, "EnclosingMethod", enclosing)?);
    }
    attributes(&mut body, class_attrs)?;
    let mut result = Vec::new();
    u32be(&mut result, 0xcafebabe);
    u16be(&mut result, (version >> 16) as u16);
    u16be(&mut result, version as u16);
    pool.write(&mut result);
    result.extend(body);
    Ok(result)
}
