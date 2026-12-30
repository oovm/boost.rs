use data_binary_pe::coff::{
    CoffHeader, CoffMachine, CoffObject, CoffObjectKind, CoffObjectWriter, CoffRelocation, CoffRelocationKind, CoffSection, CoffSymbol,
};

#[test]
fn writes_section_relocations() {
    let object = CoffObject {
        header: CoffHeader { machine: CoffMachine::Amd64, section_count: 1, symbol_table_offset: 0, symbol_count: 1, characteristics: 0 },
        object_kind: CoffObjectKind::ObjectFile,
        sections: vec![CoffSection {
            name: ".text".to_string(),
            data: vec![0, 0, 0, 0],
            relocations: vec![CoffRelocation { offset: 0, symbol_name: "main".to_string(), kind: CoffRelocationKind::Rel32 }],
            characteristics: 0x6000_0020,
        }],
        symbols: vec![CoffSymbol { name: "main".to_string(), section_index: 1, value: 0, storage_class: 2 }],
    };
    let bytes = CoffObjectWriter::write(&object).expect("write coff");
    let u32_at = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    let u16_at = |offset| u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap());
    assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), 0x8664);
    let section = 20;
    let raw = u32_at(section + 20) as usize;
    let relocation = u32_at(section + 24) as usize;
    assert_eq!(u32_at(section + 28), 0); // PointerToLinenumbers
    assert_eq!(u16_at(section + 32), 1);
    assert_eq!(u16_at(section + 34), 0);
    assert_eq!(u32_at(section + 36), 0x6000_0020);
    assert!(raw >= section + 40 && relocation >= section + 40);
    assert_eq!(&bytes[raw..raw + 4], &[0; 4]);
    assert_eq!(u32_at(relocation + 4), 0); // index of main
    assert_eq!(u16_at(relocation + 8), 4); // AMD64 REL32
}

#[test]
fn relocation_overflow_records_preserve_following_sections() {
    use data_binary_pe::coff::coff_object_from_sections;

    for (count, extended) in [(65_534, false), (65_535, false), (65_536, true)] {
        let object = coff_object_from_sections(
            CoffMachine::Amd64,
            vec![
                CoffSection {
                    name: ".text".into(),
                    data: vec![0; count * 4],
                    relocations: (0..count)
                        .map(|index| CoffRelocation { offset: (index * 4) as u32, symbol_name: "payload".into(), kind: CoffRelocationKind::Rel32 })
                        .collect(),
                    characteristics: 0x6000_0020,
                },
                CoffSection { name: ".rdata".into(), data: vec![0x12, 0x34, 0x56, 0x78], relocations: vec![], characteristics: 0x4000_0040 },
            ],
            vec![CoffSymbol { name: "payload".into(), section_index: 2, value: 0, storage_class: 2 }],
        );
        let bytes = CoffObjectWriter::write(&object).expect("write large COFF section");
        let u32_at = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let u16_at = |offset| u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap());
        let entries = u32_at(44) as usize;
        let raw = u32_at(40) as usize;
        assert_eq!(u32_at(56), if extended { 0x6100_0020 } else { 0x6000_0020 });
        assert_eq!(u16_at(52) as usize, count.min(65_535));
        let first = if extended {
            assert_eq!(u32_at(entries) as usize, count + 1);
            assert_eq!(&bytes[entries + 4..entries + 10], &[0; 6]);
            entries + 10
        } else {
            entries
        };
        assert_eq!(u32_at(first), 0);
        let last = first + (count - 1) * 10;
        assert_eq!(u32_at(last) as usize, (count - 1) * 4);
        assert_eq!(u32_at(last + 4), 0);
        assert_eq!(u16_at(last + 8), 4);
        assert_eq!(last + 10, raw);
        let payload = u32_at(80) as usize;
        assert_eq!(payload, raw + count * 4);
        assert_eq!(&bytes[payload..payload + 4], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(u32_at(8) as usize, payload + 4);

        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Some(link) = std::env::var_os("NYAR_WIN64_LINK") {
            link_relocation_fixture(&link, &bytes, count);
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn link_relocation_fixture(link: &std::ffi::OsStr, object: &[u8], count: usize) {
    let folder = std::env::temp_dir().join(format!("coff-relocations-{}-{count}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("fixture.obj"), object).unwrap();
    let result = std::process::Command::new(link)
        .current_dir(&folder)
        .args(["/nologo", "/dll", "/noentry", "/nodefaultlib", "/machine:x64", "/out:fixture.dll", "fixture.obj"])
        .output().unwrap();
    assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));

    use data_binary_pe::pe::parse_pe;
    let image = std::fs::read(folder.join("fixture.dll")).unwrap();
    let pe = parse_pe(&image).unwrap();
    let section = |name| pe.sections.iter().find(|section| section.name == name).unwrap();
    let code = section(".text");
    let data = section(".rdata");
    let raw = code.pointer_to_raw_data as usize;
    for index in 0..count {
        let offset = index * 4;
        let displacement = i32::from_le_bytes(image[raw + offset..raw + offset + 4].try_into().unwrap());
        let next_rva = i64::from(code.virtual_address) + offset as i64 + 4;
        assert_eq!(next_rva + i64::from(displacement), i64::from(data.virtual_address), "relocation {index}");
    }
    std::fs::remove_file(folder.join("fixture.obj")).unwrap();
    std::fs::remove_file(folder.join("fixture.dll")).unwrap();
    std::fs::remove_dir(&folder).unwrap();
}
