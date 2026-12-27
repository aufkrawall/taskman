// Shared by the build scripts of the three Windows binaries (`include!`).
//
// Writes a compiled resource with the name and version that Windows shows for
// an executable: in Explorer, Task Manager, Settings and the volume mixer. The
// version comes from Cargo, so a release bump cannot leave it behind, and no
// resource compiler is needed.

/// Write `<OUT_DIR>/version.res` and return its path.
fn write_version_resource(description: &str, exe_name: &str) -> std::path::PathBuf {
    let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let part = |name: &str| -> u32 {
        let value = std::env::var(format!("CARGO_PKG_VERSION_{name}")).expect("version part");
        value.parse().expect("a number")
    };
    let high = part("MAJOR") << 16 | part("MINOR");
    let low = part("PATCH") << 16;

    // VS_FIXEDFILEINFO: signature, structure version, file version, product
    // version, flags mask, flags, OS (NT/Win32), type (application), subtype,
    // date (unused).
    let fixed = [
        0xFEEF_04BD,
        0x0001_0000,
        high,
        low,
        high,
        low,
        0x3F,
        0,
        0x0004_0004,
        1,
        0,
        0,
        0,
    ];
    let fixed: Vec<u8> = fixed
        .iter()
        .flat_map(|word: &u32| word.to_le_bytes())
        .collect();

    let strings: Vec<u8> = [
        ("CompanyName", "aufkrawall"),
        ("FileDescription", description),
        ("FileVersion", &version),
        ("InternalName", exe_name),
        ("LegalCopyright", "© 2026 aufkrawall, MIT License"),
        ("OriginalFilename", exe_name),
        ("ProductName", "TRusty Task Man"),
        ("ProductVersion", &version),
    ]
    .iter()
    .flat_map(|(key, value)| {
        let value = utf16(value);
        version_block(key, 1, value.len() as u16 / 2, &value, &[])
    })
    .collect();
    // US English, UTF-16.
    let table = version_block("040904B0", 1, 0, &[], &strings);
    let translation = version_block("Translation", 0, 4, &[0x09, 0x04, 0xB0, 0x04], &[]);
    let mut children = version_block("StringFileInfo", 1, 0, &[], &table);
    children.extend(version_block("VarFileInfo", 1, 0, &[], &translation));
    let info = version_block("VS_VERSION_INFO", 0, fixed.len() as u16, &fixed, &children);

    // A .res file starts with an empty entry. Type 16 is RT_VERSION, name 1.
    let mut file = resource_header(0, 0, 0, 0);
    file.extend(resource_header(info.len() as u32, 16, 1, 0x0409));
    file.extend(info);

    let path =
        std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("version.res");
    std::fs::write(&path, file).expect("write version.res");
    path
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn pad4(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}

/// One node of the version tree, padded so that the next one can follow.
fn version_block(key: &str, kind: u16, value_len: u16, value: &[u8], children: &[u8]) -> Vec<u8> {
    let mut block = vec![0, 0];
    block.extend(value_len.to_le_bytes());
    block.extend(kind.to_le_bytes());
    block.extend(utf16(key));
    pad4(&mut block);
    block.extend(value);
    if !children.is_empty() {
        pad4(&mut block);
        block.extend(children);
    }
    let length = block.len() as u16;
    block[..2].copy_from_slice(&length.to_le_bytes());
    pad4(&mut block);
    block
}

fn resource_header(size: u32, kind: u16, name: u16, language: u16) -> Vec<u8> {
    let mut header = Vec::new();
    header.extend(size.to_le_bytes());
    header.extend(32u32.to_le_bytes());
    for id in [0xFFFF, kind, 0xFFFF, name] {
        header.extend(id.to_le_bytes());
    }
    header.extend([0; 4]); // data version
    header.extend([0; 2]); // memory flags
    header.extend(language.to_le_bytes());
    header.extend([0; 8]); // version, characteristics
    header
}

/// Have Windows look for the DLLs an executable is linked to in System32 only.
/// By default its own folder comes first, where a portable copy could find a
/// DLL somebody else put there, also when it runs elevated.
#[allow(dead_code)]
fn load_dlls_from_system32_only() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // LOAD_LIBRARY_SEARCH_SYSTEM32
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
