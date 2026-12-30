//! Win64 delivery of the versioned in-image allocator and collector.

use std::{fmt, fs, path::{Path, PathBuf}, process::Command, sync::Arc};

use data_binary_pe::pe::{parse_pe, read_delay_imports, read_exports, read_imports};
use data_checksum::sha2::Sha256;

use crate::Result;

use super::extension::{Win64ManagedExtensionObject, X64ExtensionProgramInput, X64LoweredExtension, assemble_win64_managed_extension_object};

/// Immutable, digest-checked COFF archive for the nyar_gc_v0 runtime ABI.
#[derive(Clone, PartialEq, Eq)]
pub struct Win64ManagedRuntimeArchive {
    bytes: Arc<[u8]>,
    sha256: [u8; 32],
}

impl fmt::Debug for Win64ManagedRuntimeArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Win64ManagedRuntimeArchive").field("sha256", &self.sha256).field("length", &self.bytes.len()).finish()
    }
}

impl Win64ManagedRuntimeArchive {
    /// Verify the archive bytes against the identity from the selected runtime delivery.
    pub fn verify(bytes: Vec<u8>, expected_sha256: [u8; 32]) -> Result<Self> {
        if !bytes.starts_with(b"!<arch>\n") {
            return Err("Win64 GC runtime must be a COFF archive".into());
        }
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != expected_sha256 {
            return Err("Win64 GC runtime archive does not match its selected SHA-256".into());
        }
        Ok(Self { bytes: bytes.into(), sha256: expected_sha256 })
    }

    /// Archive identity for artifact provenance and cache keys.
    pub fn sha256(&self) -> [u8; 32] { self.sha256 }
}

/// Tools and platform import library selected by the Win64 delivery configuration.
pub struct Win64ManagedExtensionTools<'a> {
    /// Absolute path to the selected MSVC linker.
    pub linker: &'a Path,
    /// Absolute path to the selected MSVC librarian.
    pub librarian: &'a Path,
    /// Absolute path to the selected Windows SDK x64 Kernel32 import library.
    pub kernel32: &'a Path,
}

/// Frozen managed Node delivery. Tool selection belongs to the caller;
/// target preparation neither discovers a runtime nor falls back to another ABI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Win64ManagedExtensionDelivery {
    runtime: Win64ManagedRuntimeArchive,
    linker: PathBuf,
    librarian: PathBuf,
    kernel32: PathBuf,
    runtime_sha256: String,
}

impl Win64ManagedExtensionDelivery {
    /// Bind the checked runtime and explicit Win64 tools before target preparation.
    pub fn new(runtime: Win64ManagedRuntimeArchive, tools: Win64ManagedExtensionTools<'_>) -> Result<Self> {
        for path in [tools.linker, tools.librarian, tools.kernel32] {
            if !path.is_absolute() || !path.is_file() {
                return Err(format!("Win64 managed delivery requires an existing absolute tool or SDK path: {}", path.display()));
            }
        }
        let runtime_sha256 = runtime.sha256().iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self {
            runtime, runtime_sha256,
            linker: tools.linker.to_owned(), librarian: tools.librarian.to_owned(), kernel32: tools.kernel32.to_owned(),
        })
    }

    /// Identity of the selected versioned runtime archive, for delivery evidence.
    pub fn runtime_sha256(&self) -> &str { &self.runtime_sha256 }

    /// Link into a private scratch folder. Only the verified image is returned.
    pub fn assemble(&self, input: &X64ExtensionProgramInput) -> Result<X64LoweredExtension> {
        let scratch = boost_fs::temp::create_folder().map_err(|e| format!("create managed link scratch: {e}"))?;
        assemble_win64_managed_extension_image(input, &self.runtime, Win64ManagedExtensionTools {
            linker: &self.linker, librarian: &self.librarian, kernel32: &self.kernel32,
        }, &scratch.path().join("link"))
    }
}

/// Link the versioned GC into one Node extension and check the resulting image.
/// Uses a new caller-owned work directory; failures leave intermediates there for diagnosis.
pub fn assemble_win64_managed_extension_image(
    input: &X64ExtensionProgramInput,
    runtime: &Win64ManagedRuntimeArchive,
    tools: Win64ManagedExtensionTools<'_>,
    work: &Path,
) -> Result<X64LoweredExtension> {
    for path in [tools.linker, tools.librarian, tools.kernel32, work] {
        if !path.is_absolute() {
            return Err(format!("Win64 managed link requires an absolute path: {}", path.display()));
        }
    }
    let object = assemble_win64_managed_extension_object(input)?;
    let mut node_def = String::from("LIBRARY node.exe\nEXPORTS\n");
    for (library, symbol) in &object.imports {
        if library.eq_ignore_ascii_case("node.exe") {
            if !super::is_c_identifier(symbol) {
                return Err(format!("Win64 managed Node import is not a C symbol: {symbol:?}"));
            }
            node_def.push_str("    ");
            node_def.push_str(symbol);
            node_def.push('\n');
        } else if !library.eq_ignore_ascii_case("kernel32.dll") {
            return Err(format!("no selected Win64 import library for {library}"));
        }
    }
    fs::create_dir(work).map_err(|e| format!("create link directory {}: {e}", work.display()))?;
    let write = |name, data| fs::write(work.join(name), data).map_err(|e| format!("write {name}: {e}"));
    write("guest.obj", object.object.as_slice())?;
    write("nyar-gc-v0.lib", runtime.bytes.as_ref())?;
    write("node.def", node_def.as_bytes())?;

    run(tools.librarian, work, &["/nologo", "/machine:x64", "/def:node.def", "/out:node.lib"], None)?;
    let export = format!("/export:{}", object.entry_symbol);
    run(tools.linker, work, &[
        "/nologo", "/dll", "/noentry", "/nodefaultlib", "/machine:x64", "/incremental:no", "/Brepro", "/out:linked.node",
        &export, "guest.obj", "node.lib", "nyar-gc-v0.lib",
    ], Some(tools.kernel32))?;
    let executable = fs::read(work.join("linked.node")).map_err(|e| format!("read linked Node extension: {e}"))?;
    verify_linked_image(&object, &executable)?;
    Ok(input.lowered_image(executable, object.entry_symbol))
}

fn run(tool: &Path, work: &Path, args: &[&str], library: Option<&Path>) -> Result<()> {
    let output = Command::new(tool).current_dir(work).args(args).args(library)
        .env_remove("LINK").env_remove("_LINK_").env_remove("LIB").env_remove("LIBPATH")
        .output().map_err(|e| format!("start {}: {e}", tool.display()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!("{} failed: {}\n{}\n{}", tool.display(), output.status,
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))
}

fn verify_linked_image(object: &Win64ManagedExtensionObject, executable: &[u8]) -> Result<()> {
    let pe = parse_pe(executable).map_err(|e| format!("read linked Win64 image: {e}"))?;
    if pe.coff.machine != 0x8664 || pe.coff.characteristics & 0x2000 == 0
        || pe.optional.magic != 0x20b || pe.optional.address_of_entry_point != 0
    {
        return Err("managed Node output is not an AMD64 PE32+ DLL without a process entry".into());
    }
    // The only runtime initialization is via Node registration. In particular,
    // the static archive must not introduce a second entry via TLS callbacks.
    let tls = pe.optional.data_directories[9];
    if tls.rva != 0 || tls.size != 0 {
        return Err("managed Node output must not have a TLS directory".into());
    }
    let exports = read_exports(&pe, executable).map_err(|e| format!("read linked Win64 exports: {e}"))?;
    if !matches!(exports.as_slice(), [export] if export.name.as_deref() == Some(object.entry_symbol.as_str())
        && export.forwarder.is_none() && pe.sections.iter().any(|section| section.characteristics & 0x2000_0000 != 0
            && export.rva.checked_sub(section.virtual_address).is_some_and(|offset| offset < section.virtual_size)))
    {
        return Err("managed Node output must expose only the local Node registration entry".into());
    }
    if !read_delay_imports(&pe, executable).map_err(|e| format!("read linked Win64 delay imports: {e}"))?.modules.is_empty() {
        return Err("managed Node output must not use delay imports".into());
    }
    let imports = read_imports(&pe, executable).map_err(|e| format!("read linked Win64 imports: {e}"))?;
    if !imports.iter().any(|i| i.library.eq_ignore_ascii_case("node.exe") && i.name.as_deref() == Some("napi_add_env_cleanup_hook")) {
        return Err("managed Node output lacks the Node environment cleanup hook".into());
    }
    for import in imports {
        if import.library.eq_ignore_ascii_case("kernel32.dll") && import.name.is_some() {
            continue;
        }
        if import.library.eq_ignore_ascii_case("node.exe") && object.imports.iter().any(|(dll, symbol)|
            dll.eq_ignore_ascii_case(&import.library) && Some(symbol.as_str()) == import.name.as_deref()) {
            continue;
        }
        return Err(format!("unselected Win64 managed import: {} {:?}", import.library, import.name));
    }
    Ok(())
}
