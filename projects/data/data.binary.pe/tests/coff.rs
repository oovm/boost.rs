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
