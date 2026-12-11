//! Structural edits to javac fixtures. Keep unrelated attributes and pool entries
//! byte-for-byte, even when two methods have identical instruction sequences.
use sporeflower::classfile::{ClassFile, Constant, ConstantPool, Field, Method};
use std::ops::Range;

fn u2(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn u4(bytes: &[u8], at: usize) -> usize {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}

// The parser supplies decoded strings and handles double-slot entries. Only
// the original byte offsets are needed here, including modified UTF-8 lengths.
fn walk_pool(
    bytes: &[u8],
    pool: &ConstantPool,
    mut visit: impl FnMut(usize, Range<usize>, &Constant),
) -> usize {
    let mut at = 10;
    for (index, entry) in pool.entries.iter().enumerate().skip(1) {
        let size = match entry {
            Constant::Unusable => continue,
            Constant::Utf8(_) => 3 + usize::from(u2(bytes, at + 1)),
            Constant::Long(_) | Constant::Double(_) => 9,
            Constant::Class(_)
            | Constant::String(_)
            | Constant::MethodType(_)
            | Constant::Module(_)
            | Constant::Package(_) => 3,
            Constant::MethodHandle { .. } => 4,
            Constant::Integer(_)
            | Constant::Float(_)
            | Constant::Fieldref { .. }
            | Constant::Methodref { .. }
            | Constant::InterfaceMethodref { .. }
            | Constant::NameAndType { .. }
            | Constant::Dynamic { .. }
            | Constant::InvokeDynamic { .. } => 5,
        };
        visit(index, at + 1..at + size, entry);
        at += size;
    }
    at
}

pub fn constant(bytes: &mut [u8], index: usize) -> &mut [u8] {
    let class = ClassFile::parse(bytes).unwrap();
    let mut payload = None;
    walk_pool(bytes, &class.constant_pool, |i, range, _| {
        if i == index {
            payload = Some(range);
        }
    });
    &mut bytes[payload.unwrap()]
}

pub fn replace_class_utf8(bytes: &[u8], mut replace: impl FnMut(&str) -> String) -> Vec<u8> {
    let class = ClassFile::parse(bytes).unwrap();
    let mut out = Vec::new();
    let mut copied = 0;
    walk_pool(bytes, &class.constant_pool, |_, range, entry| {
        let Constant::Utf8(value) = entry else { return };
        let next = replace(value);
        if next != *value {
            assert!(
                next.is_ascii() && !next.contains('\0'),
                "fixture replacements use ASCII"
            );
            out.extend_from_slice(&bytes[copied..range.start]);
            out.extend(u16::try_from(next.len()).unwrap().to_be_bytes());
            out.extend_from_slice(next.as_bytes());
            copied = range.end;
        }
    });
    out.extend_from_slice(&bytes[copied..]);
    out
}

pub fn replace_utf8(bytes: &mut Vec<u8>, old: &str, new: &str) {
    let mut matched = 0;
    *bytes = replace_class_utf8(bytes, |value| {
        if value == old {
            matched += 1;
            new.into()
        } else {
            value.into()
        }
    });
    assert_eq!(matched, 1, "expected one {old:?} in the fixture pool");
}

struct Member {
    range: Range<usize>,
    code: Option<Range<usize>>,
}

fn members(bytes: &[u8]) -> (ClassFile, Vec<Member>, Vec<Member>) {
    let class = ClassFile::parse(bytes).unwrap();
    let mut at =
        walk_pool(bytes, &class.constant_pool, |_, _, _| {}) + 8 + 2 * class.interfaces.len();
    let mut table = |count| {
        assert_eq!(usize::from(u2(bytes, at)), count);
        at += 2;
        (0..count)
            .map(|_| {
                let start = at;
                let attributes = u2(bytes, at + 6);
                at += 8;
                let mut code = None;
                for _ in 0..attributes {
                    let name = class.constant_pool.utf8(u2(bytes, at)).unwrap();
                    let length = u4(bytes, at + 2);
                    at += 6;
                    if name == "Code" {
                        code = Some(at + 8..at + 8 + u4(bytes, at + 4));
                    }
                    at += length;
                }
                Member {
                    range: start..at,
                    code,
                }
            })
            .collect()
    };
    let fields = table(class.fields.len());
    let methods = table(class.methods.len());
    (class, fields, methods)
}

pub fn code_range(bytes: &[u8], name: &str, descriptor: &str) -> Range<usize> {
    let (class, _, methods) = members(bytes);
    class
        .methods
        .iter()
        .zip(methods)
        .find(|(method, _)| method.name == name && method.descriptor == descriptor)
        .and_then(|(_, member)| member.code)
        .unwrap_or_else(|| panic!("missing Code for {}.{name}{descriptor}", class.name))
}

pub fn code<'a>(bytes: &'a mut [u8], name: &str, descriptor: &str) -> &'a mut [u8] {
    let range = code_range(bytes, name, descriptor);
    &mut bytes[range]
}

pub fn replace_code_attribute(
    bytes: &mut Vec<u8>,
    name: &str,
    descriptor: &str,
    attribute: Vec<u8>,
) {
    let start = code_range(bytes, name, descriptor).start - 8;
    let length = u4(bytes, start - 4);
    bytes[start - 4..start].copy_from_slice(&u32::try_from(attribute.len()).unwrap().to_be_bytes());
    bytes.splice(start..start + length, attribute);
}

pub fn replace_opcode(bytes: &mut [u8], name: &str, descriptor: &str, from: u8, to: u8) {
    let code = code(bytes, name, descriptor);
    let mut matches = sporeflower::bytecode::decode(code)
        .unwrap()
        .into_iter()
        .filter(|i| i.opcode == from);
    let instruction = matches.next().unwrap();
    assert!(
        matches.next().is_none(),
        "multiple {from:#x} in {name}{descriptor}"
    );
    code[instruction.pc as usize] = to;
}

pub fn edit_methods(bytes: &mut Vec<u8>, flags: impl Fn(&Method) -> Option<u16>) {
    let (class, _, methods) = members(bytes);
    let Some(first) = methods.first() else { return };
    let table = first.range.start - 2;
    let mut count = u2(bytes, table);
    for (method, member) in class.methods.iter().zip(methods).rev() {
        let start = member.range.start;
        if let Some(flags) = flags(method) {
            bytes[start..start + 2].copy_from_slice(&flags.to_be_bytes());
        } else {
            bytes.drain(member.range);
            count -= 1;
        }
    }
    bytes[table..table + 2].copy_from_slice(&count.to_be_bytes());
}

pub fn make_final(bytes: &mut Vec<u8>, select: impl Fn(&Field) -> bool, value: Option<Constant>) {
    let (class, fields, _) = members(bytes);
    let index = |constant: &Constant| {
        class
            .constant_pool
            .entries
            .iter()
            .position(|v| v == constant)
            .unwrap() as u16
    };
    let mut found = false;
    for (field, member) in class.fields.iter().zip(fields).rev() {
        if !select(field) {
            continue;
        }
        found = true;
        let start = member.range.start;
        bytes[start..start + 2].copy_from_slice(&(field.access_flags | 0x10).to_be_bytes());
        if let Some(value) = &value {
            assert!(field.constant_value.is_none());
            let count = u2(bytes, start + 6) + 1;
            bytes[start + 6..start + 8].copy_from_slice(&count.to_be_bytes());
            let name = index(&Constant::Utf8("ConstantValue".into()));
            let end = member.range.end;
            bytes.splice(
                end..end,
                name.to_be_bytes()
                    .into_iter()
                    .chain(2u32.to_be_bytes())
                    .chain(index(value).to_be_bytes()),
            );
        }
    }
    assert!(found, "no matching field in {}", class.name);
}
