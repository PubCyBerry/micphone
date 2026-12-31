//! Assembles the `classes.dex` of the Android app.
//!
//! Android starts services and receivers by class name, so the app needs classes. They hold no logic: they
//! load the native library, the constructor calls the one of the parent, and every other method is native,
//! implemented in `soundlink-mobile`.
//! Format: <https://source.android.com/docs/core/runtime/dex-format>

use std::collections::BTreeSet;

const CONTEXT: &str = "Landroid/content/Context;";
const INTENT: &str = "Landroid/content/Intent;";
const STRING: &str = "Ljava/lang/String;";
const SYSTEM: &str = "Ljava/lang/System;";

struct Class {
    name: &'static str,
    parent: &'static str,
    /// Virtual methods as name, return type and parameter types, sorted by name. Android finds them in
    /// the library as `Java_com_soundlink_app_<class>_<method>`.
    natives: &'static [(&'static str, &'static str, &'static [&'static str])],
}

const CLASSES: [Class; 2] = [
    Class {
        name: "Lcom/soundlink/app/MicService;",
        parent: "Landroid/app/Service;",
        natives: &[
            ("onBind", "Landroid/os/IBinder;", &[INTENT]),
            ("onDestroy", "V", &[]),
            ("onStartCommand", "I", &[INTENT, "I", "I"]),
            ("onTaskRemoved", "V", &[INTENT]),
        ],
    },
    Class {
        name: "Lcom/soundlink/app/UpdateReceiver;",
        parent: "Landroid/content/BroadcastReceiver;",
        natives: &[("onReceive", "V", &[CONTEXT, INTENT])],
    },
];

const LIBRARY: &str = "soundlink_mobile";
const CLINIT: &str = "<clinit>";
const INIT: &str = "<init>";
const ACC_PUBLIC: u32 = 0x1;
const ACC_STATIC: u32 = 0x8;
const ACC_FINAL: u32 = 0x10;
const ACC_NATIVE: u32 = 0x100;
const ACC_CONSTRUCTOR: u32 = 0x1_0000;
const HEADER_SIZE: usize = 0x70;
const NO_INDEX: u32 = u32::MAX;

type Proto<'a> = (&'a str, &'a [&'a str]);
type Method<'a> = (&'a str, &'a str, Proto<'a>);

fn main() {
    let path = std::env::args().nth(1).expect("usage: soundlink-dex <output file>");
    std::fs::write(&path, assemble()).unwrap_or_else(|e| panic!("cannot write {path}: {e}"));
}

/// One letter per type, return type first, with `L` for every reference.
fn shorty((ret, params): Proto) -> String {
    std::iter::once(ret).chain(params.iter().copied()).map(|t| &t[..1]).collect()
}

fn index<T: Ord>(sorted: &BTreeSet<T>, item: &T) -> u32 {
    sorted.iter().position(|i| i == item).expect("every referenced item is in its table") as u32
}

fn uleb(out: &mut Vec<u8>, mut value: u32) {
    while value > 0x7F {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn words(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
}

fn halves(out: &mut Vec<u8>, values: &[u16]) {
    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
}

fn align4(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn assemble() -> Vec<u8> {
    let nothing: Proto = ("V", &[]);
    let load_library: Method = (SYSTEM, "loadLibrary", ("V", &[STRING]));
    let mut methods = BTreeSet::from([load_library]);
    for class in &CLASSES {
        methods.extend(class.natives.iter().map(|&(name, ret, params)| (class.name, name, (ret, params))));
        methods.extend([(class.name, CLINIT, nothing), (class.name, INIT, nothing), (class.parent, INIT, nothing)]);
    }
    // Sorting by name is sorting by index, because every table below is ordered by its strings.
    let protos: BTreeSet<Proto> = methods.iter().map(|m| m.2).collect();
    let types: BTreeSet<&str> =
        protos.iter().flat_map(|p| p.1.iter().copied().chain([p.0])).chain(methods.iter().map(|m| m.0)).collect();
    let strings: BTreeSet<String> = types
        .iter()
        .map(|t| t.to_string())
        .chain(methods.iter().map(|m| m.1.to_string()))
        .chain(protos.iter().map(|p| shorty(*p)))
        .chain([LIBRARY.to_string()])
        .collect();

    let string_ids = HEADER_SIZE;
    let type_ids = string_ids + strings.len() * 4;
    let proto_ids = type_ids + types.len() * 4;
    let method_ids = proto_ids + protos.len() * 12;
    let class_defs = method_ids + methods.len() * 8;
    let data = class_defs + CLASSES.len() * 32;

    // Everything after the tables, addressed by its offset in the file.
    let mut dex = vec![0u8; data];
    let code_at = dex.len();
    let mut method_code = |arguments: u16, code: &[u16]| {
        align4(&mut dex);
        let at = dex.len() as u32;
        halves(&mut dex, &[1, arguments, 1, 0]); // registers, arguments, outgoing arguments, tries
        words(&mut dex, &[0, code.len() as u32]); // no debug info
        halves(&mut dex, code);
        at
    };
    // const-string v0; invoke-static {v0}, System.loadLibrary; return-void
    let library = index(&strings, &LIBRARY.to_string()) as u16;
    let load = method_code(0, &[0x001A, library, 0x1071, index(&methods, &load_library) as u16, 0, 0x000E]);
    let constructors = CLASSES.each_ref().map(|class| {
        let parent = index(&methods, &(class.parent, INIT, nothing)) as u16;
        method_code(1, &[0x1070, parent, 0, 0x000E]) // invoke-direct {v0}, <init> of the parent; return-void
    });

    let mut parameter_lists = Vec::new();
    for (_, params) in &protos {
        if params.is_empty() {
            parameter_lists.push(0);
            continue;
        }
        align4(&mut dex);
        parameter_lists.push(dex.len() as u32);
        words(&mut dex, &[params.len() as u32]);
        halves(&mut dex, &params.iter().map(|p| index(&types, p) as u16).collect::<Vec<_>>());
    }

    let mut string_data = Vec::new();
    for s in &strings {
        string_data.push(dex.len() as u32);
        uleb(&mut dex, s.len() as u32);
        dex.extend(s.bytes().chain([0]));
    }

    let class_data: Vec<u32> = CLASSES.iter().zip(constructors).map(|(class, constructor)| {
        let at = dex.len() as u32;
        for count in [0, 0, 2, class.natives.len() as u32] {
            uleb(&mut dex, count); // static fields, instance fields, direct methods, virtual methods
        }
        let own = |name, proto| index(&methods, &(class.name, name, proto));
        let direct = [
            (own(CLINIT, nothing), ACC_STATIC | ACC_CONSTRUCTOR, load),
            (own(INIT, nothing), ACC_PUBLIC | ACC_CONSTRUCTOR, constructor),
        ];
        let natives = class.natives.iter().map(|&(name, ret, params)| (own(name, (ret, params)), ACC_PUBLIC | ACC_NATIVE, 0));
        for list in [direct.to_vec(), natives.collect()] {
            let mut previous = 0;
            for (method, flags, code) in list {
                for value in [method - previous, flags, code] {
                    uleb(&mut dex, value);
                }
                previous = method;
            }
        }
        at
    }).collect();

    align4(&mut dex);
    let map = dex.len();
    let lists: Vec<u32> = parameter_lists.iter().copied().filter(|o| *o != 0).collect();
    let sections = [
        (0x0000, 1, 0),
        (0x0001, strings.len(), string_ids),
        (0x0002, types.len(), type_ids),
        (0x0003, protos.len(), proto_ids),
        (0x0005, methods.len(), method_ids),
        (0x0006, CLASSES.len(), class_defs),
        (0x2001, 1 + CLASSES.len(), code_at),
        (0x1001, lists.len(), lists[0] as usize),
        (0x2002, strings.len(), string_data[0] as usize),
        (0x2000, class_data.len(), class_data[0] as usize),
        (0x1000, 1, map),
    ];
    words(&mut dex, &[sections.len() as u32]);
    for (kind, size, offset) in sections {
        words(&mut dex, &[kind, size as u32, offset as u32]);
    }

    let mut tables = Vec::with_capacity(data - HEADER_SIZE);
    words(&mut tables, &string_data);
    words(&mut tables, &types.iter().map(|t| index(&strings, &t.to_string())).collect::<Vec<_>>());
    for (proto, params) in protos.iter().zip(&parameter_lists) {
        words(&mut tables, &[index(&strings, &shorty(*proto)), index(&types, &proto.0), *params]);
    }
    for (class, name, proto) in &methods {
        halves(&mut tables, &[index(&types, class) as u16, index(&protos, proto) as u16]);
        words(&mut tables, &[index(&strings, &name.to_string())]);
    }
    for (class, class_data) in CLASSES.iter().zip(&class_data) {
        let (name, parent) = (index(&types, &class.name), index(&types, &class.parent));
        words(&mut tables, &[name, ACC_PUBLIC | ACC_FINAL, parent, 0, NO_INDEX, 0, *class_data, 0]);
    }
    dex[HEADER_SIZE..data].copy_from_slice(&tables);

    let mut header = Vec::with_capacity(HEADER_SIZE);
    header.extend(b"dex\n035\0");
    header.extend([0; 24]); // checksum and signature
    let size = dex.len();
    words(&mut header, &[size as u32, HEADER_SIZE as u32, 0x1234_5678, 0, 0, map as u32]);
    for (count, offset) in [
        (strings.len(), string_ids),
        (types.len(), type_ids),
        (protos.len(), proto_ids),
        (0, 0), // fields
        (methods.len(), method_ids),
        (CLASSES.len(), class_defs),
        (size - data, data),
    ] {
        words(&mut header, &[count as u32, offset as u32]);
    }
    dex[..HEADER_SIZE].copy_from_slice(&header);
    let signature = sha1(&dex[32..]);
    dex[12..32].copy_from_slice(&signature);
    let checksum = adler32(&dex[12..]);
    dex[8..12].copy_from_slice(&checksum.to_le_bytes());
    dex
}

fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), byte| {
        let a = (a + *byte as u32) % 65521;
        (a, (b + a) % 65521)
    });
    b << 16 | a
}

fn sha1(bytes: &[u8]) -> [u8; 20] {
    let mut message = bytes.to_vec();
    message.push(0x80);
    message.resize((message.len() + 8).next_multiple_of(64) - 8, 0);
    message.extend((bytes.len() as u64 * 8).to_be_bytes());

    let mut hash = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    for block in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (word, b) in w.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = hash;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5A82_7999),
                1 => (b ^ c ^ d, 0x6ED9_EBA1),
                2 => (b & c | b & d | c & d, 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (h, v) in hash.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (o, h) in out.chunks_exact_mut(4).zip(hash) {
        o.copy_from_slice(&h.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        let hex: String = sha1(b"abc").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn header_describes_the_file() {
        let dex = assemble();
        let word = |at: usize| u32::from_le_bytes(dex[at..at + 4].try_into().unwrap());
        assert_eq!(word(32) as usize, dex.len());
        assert_eq!(word(8), adler32(&dex[12..]));
        assert_eq!(dex[12..32], sha1(&dex[32..]));
        assert_eq!((word(104) + word(108)) as usize, dex.len(), "the data section ends the file");
        assert_eq!(word(52) % 4, 0, "the map is aligned");
    }

    #[test]
    fn natives_are_sorted_by_name() {
        assert!(CLASSES.iter().all(|c| c.natives.windows(2).all(|w| w[0].0 < w[1].0)));
    }
}
