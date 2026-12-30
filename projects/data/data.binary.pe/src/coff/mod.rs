use std::fmt;

const RELOCATION_SIZE: usize = 10;
const IMAGE_SCN_LNK_NRELOC_OVFL: u32 = 0x0100_0000;

fn has_extended_relocations(section: &CoffSection) -> bool {
    section.relocations.len() > usize::from(u16::MAX)
}

/// `COFF` 写出错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoffWriteError {
    /// 节数量超过 `u16` 上限。
    SectionCountOverflow,
    /// 符号数量超过 `u32` 上限。
    SymbolCountOverflow,
    /// 文件偏移超过 32 位范围。
    OffsetOverflow,
    /// 节数据过大。
    SectionDataTooLarge,
    /// 重定位项过多。
    RelocationCountOverflow,
    /// 重定位引用了未知符号。
    UnknownRelocationSymbol(String),
    /// 字符串表过大。
    StringTableTooLarge,
    /// 机器类型不能为 `Unknown`。
    UnknownMachine,
}

impl fmt::Display for CoffWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SectionCountOverflow => write!(f, "节数量超过 `COFF` 上限"),
            Self::SymbolCountOverflow => write!(f, "符号数量超过 `COFF` 上限"),
            Self::OffsetOverflow => write!(f, "`COFF` 偏移超过 32 位范围"),
            Self::SectionDataTooLarge => write!(f, "节数据过大"),
            Self::RelocationCountOverflow => write!(f, "重定位项过多"),
            Self::UnknownRelocationSymbol(name) => write!(f, "重定位引用未知符号 `{name}`"),
            Self::StringTableTooLarge => write!(f, "`COFF` 字符串表过大"),
            Self::UnknownMachine => write!(f, "`COFF` 机器类型不能为 `Unknown`"),
        }
    }
}

impl std::error::Error for CoffWriteError {}

/// 与宿主目标架构对应的 `COFF` 机器选择输入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoffArch {
    /// `x86`
    X86,
    /// `x64`
    X64,
    /// `arm64`
    Arm64,
    /// 未指定。
    Any,
}

/// `COFF` 机器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoffMachine {
    /// 未指定。
    Unknown,
    /// `x86`
    I386,
    /// `x64`
    Amd64,
    /// `arm64`
    Arm64,
}

/// `COFF` 对象种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoffObjectKind {
    /// 对象文件（`.obj`）。
    ObjectFile,
}

impl CoffMachine {
    /// 从宿主架构枚举转换。
    pub fn from_arch(arch: CoffArch) -> Self {
        match arch {
            CoffArch::X86 => Self::I386,
            CoffArch::X64 => Self::Amd64,
            CoffArch::Arm64 => Self::Arm64,
            CoffArch::Any => Self::Unknown,
        }
    }
}

/// `COFF` 文件头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoffHeader {
    /// 机器类型。
    pub machine: CoffMachine,
    /// 节数量。
    pub section_count: u16,
    /// 符号表偏移。
    pub symbol_table_offset: u32,
    /// 符号数量。
    pub symbol_count: u32,
    /// 特征位。
    pub characteristics: u16,
}

/// `COFF` 节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoffSection {
    /// 节名。
    pub name: String,
    /// 原始数据。
    pub data: Vec<u8>,
    /// 重定位信息。
    pub relocations: Vec<CoffRelocation>,
    /// 特征位。
    pub characteristics: u32,
}

/// 重定位种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoffRelocationKind {
    /// `IMAGE_REL_AMD64_ADDR64`
    Addr64,
    /// `IMAGE_REL_AMD64_REL32`
    Rel32,
    /// 绝对地址（占位）。
    Absolute,
    /// 相对地址（占位）。
    Relative,
    /// 段地址（占位）。
    SectionRelative,
}

impl CoffRelocationKind {
    fn amd64_type(self) -> u16 {
        match self {
            Self::Addr64 => 0x0001,
            Self::Rel32 => 0x0004,
            Self::Absolute | Self::Relative | Self::SectionRelative => 0x0004,
        }
    }
}

/// `COFF` 重定位项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoffRelocation {
    /// 节内偏移。
    pub offset: u32,
    /// 目标符号。
    pub symbol_name: String,
    /// 重定位种类。
    pub kind: CoffRelocationKind,
}

/// `COFF` 符号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoffSymbol {
    /// 符号名。
    pub name: String,
    /// 节索引。
    pub section_index: i16,
    /// 符号值。
    pub value: u32,
    /// 存储类。
    pub storage_class: u8,
}

/// `COFF` 对象文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoffObject {
    /// 文件头。
    pub header: CoffHeader,
    /// 对象种类。
    pub object_kind: CoffObjectKind,
    /// 节表。
    pub sections: Vec<CoffSection>,
    /// 符号表。
    pub symbols: Vec<CoffSymbol>,
}

/// `COFF` 对象写出器。
pub struct CoffObjectWriter;

impl CoffObjectWriter {
    /// 将 `COFF` 对象编码为字节流。
    pub fn write(object: &CoffObject) -> Result<Vec<u8>, CoffWriteError> {
        let section_count = u16::try_from(object.sections.len()).map_err(|_| CoffWriteError::SectionCountOverflow)?;
        let symbol_count = u32::try_from(object.symbols.len()).map_err(|_| CoffWriteError::SymbolCountOverflow)?;
        let header_size = 20usize;
        let section_headers_size = object.sections.len() * 40usize;
        let mut raw_data_offset = header_size + section_headers_size;
        let mut section_raw_offsets = Vec::with_capacity(object.sections.len());
        let mut section_reloc_offsets = Vec::with_capacity(object.sections.len());

        for section in &object.sections {
            section_reloc_offsets.push(u32::try_from(raw_data_offset).map_err(|_| CoffWriteError::OffsetOverflow)?);
            let count = section.relocations.len().checked_add(usize::from(has_extended_relocations(section)))
                .ok_or(CoffWriteError::RelocationCountOverflow)?;
            u32::try_from(count).map_err(|_| CoffWriteError::RelocationCountOverflow)?;
            raw_data_offset = count.checked_mul(RELOCATION_SIZE).and_then(|size| raw_data_offset.checked_add(size))
                .ok_or(CoffWriteError::OffsetOverflow)?;
            section_raw_offsets.push(u32::try_from(raw_data_offset).map_err(|_| CoffWriteError::OffsetOverflow)?);
            raw_data_offset = raw_data_offset.checked_add(section.data.len()).ok_or(CoffWriteError::OffsetOverflow)?;
        }

        let symbol_table_offset = u32::try_from(raw_data_offset).map_err(|_| CoffWriteError::OffsetOverflow)?;
        let symbol_name_to_index = build_symbol_index_map(object);
        let mut bytes = Vec::new();
        let mut string_table = CoffStringTable::new();

        bytes.extend_from_slice(&machine_to_u16(object.header.machine)?.to_le_bytes());
        bytes.extend_from_slice(&section_count.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&symbol_table_offset.to_le_bytes());
        bytes.extend_from_slice(&symbol_count.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&object.header.characteristics.to_le_bytes());

        for (index, section) in object.sections.iter().enumerate() {
            encode_name(&section.name, &mut bytes, &mut string_table)?;
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(u32::try_from(section.data.len()).map_err(|_| CoffWriteError::SectionDataTooLarge)?).to_le_bytes());
            bytes.extend_from_slice(&section_raw_offsets[index].to_le_bytes());
            let relocation_offset = if section.relocations.is_empty() { 0 } else { section_reloc_offsets[index] };
            bytes.extend_from_slice(&relocation_offset.to_le_bytes());
            // PointerToLinenumbers, even when NumberOfLinenumbers is zero.
            bytes.extend_from_slice(&0u32.to_le_bytes());
            let extended = has_extended_relocations(section);
            let count = if extended { u16::MAX } else { section.relocations.len() as u16 };
            let flags = (section.characteristics & !IMAGE_SCN_LNK_NRELOC_OVFL)
                | if extended { IMAGE_SCN_LNK_NRELOC_OVFL } else { 0 };
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&flags.to_le_bytes());
        }

        for section in &object.sections {
            if has_extended_relocations(section) {
                // The first entry is a count, including itself, and is not a fixup.
                let count = (section.relocations.len() + 1) as u32;
                bytes.extend_from_slice(&count.to_le_bytes());
                bytes.extend_from_slice(&[0; RELOCATION_SIZE - 4]);
            }
            for relocation in &section.relocations {
                let symbol_index = *symbol_name_to_index
                    .get(&relocation.symbol_name)
                    .ok_or_else(|| CoffWriteError::UnknownRelocationSymbol(relocation.symbol_name.clone()))?;
                bytes.extend_from_slice(&relocation.offset.to_le_bytes());
                bytes.extend_from_slice(&symbol_index.to_le_bytes());
                bytes.extend_from_slice(&relocation.kind.amd64_type().to_le_bytes());
            }
            bytes.extend_from_slice(&section.data);
        }

        for symbol in &object.symbols {
            encode_name(&symbol.name, &mut bytes, &mut string_table)?;
            bytes.extend_from_slice(&symbol.value.to_le_bytes());
            bytes.extend_from_slice(&symbol.section_index.to_le_bytes());
            bytes.extend_from_slice(&0x0020u16.to_le_bytes());
            bytes.push(symbol.storage_class);
            bytes.push(0);
        }

        bytes.extend_from_slice(&string_table.to_bytes()?);
        Ok(bytes)
    }
}

fn build_symbol_index_map(object: &CoffObject) -> std::collections::BTreeMap<String, u32> {
    object.symbols.iter().enumerate().map(|(index, symbol)| (symbol.name.clone(), index as u32)).collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CoffStringTable {
    bytes: Vec<u8>,
}

impl CoffStringTable {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn intern(&mut self, value: &str) -> Result<u32, CoffWriteError> {
        let offset = u32::try_from(self.bytes.len() + 4).map_err(|_| CoffWriteError::StringTableTooLarge)?;
        self.bytes.extend_from_slice(value.as_bytes());
        self.bytes.push(0);
        Ok(offset)
    }

    fn to_bytes(&self) -> Result<Vec<u8>, CoffWriteError> {
        let total_size = u32::try_from(self.bytes.len() + 4).map_err(|_| CoffWriteError::StringTableTooLarge)?;
        let mut out = Vec::with_capacity(self.bytes.len() + 4);
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        Ok(out)
    }
}

fn machine_to_u16(machine: CoffMachine) -> Result<u16, CoffWriteError> {
    match machine {
        CoffMachine::Unknown => Err(CoffWriteError::UnknownMachine),
        CoffMachine::I386 => Ok(0x014C),
        CoffMachine::Amd64 => Ok(0x8664),
        CoffMachine::Arm64 => Ok(0xAA64),
    }
}

fn encode_name(name: &str, out: &mut Vec<u8>, string_table: &mut CoffStringTable) -> Result<(), CoffWriteError> {
    if name.len() <= 8 && name.is_ascii() {
        let mut bytes = [0u8; 8];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&bytes);
        return Ok(());
    }

    out.extend_from_slice(&0u32.to_le_bytes());
    let offset = string_table.intern(name)?;
    out.extend_from_slice(&offset.to_le_bytes());
    Ok(())
}

/// 从原生镜像构建 `COFF` 对象 sidecar。
pub fn coff_object_from_sections(machine: CoffMachine, sections: Vec<CoffSection>, symbols: Vec<CoffSymbol>) -> CoffObject {
    CoffObject {
        header: CoffHeader {
            machine,
            section_count: u16::try_from(sections.len()).unwrap_or(0),
            symbol_table_offset: 0,
            symbol_count: u32::try_from(symbols.len()).unwrap_or(0),
            characteristics: 0,
        },
        object_kind: CoffObjectKind::ObjectFile,
        sections,
        symbols,
    }
}
