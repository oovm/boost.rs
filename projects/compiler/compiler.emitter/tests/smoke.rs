//! Minimal smoke for the emitter crate.
//!
//! Detailed target conformance lives in the consuming product repository; this file only
//! proves the crate links and its shared contracts answer on the public surface.

use compiler_emitter::bundled_backend_capability_descriptor;
use compiler_target::TargetBackendFamily;

#[test]
fn bundled_capabilities_answer_for_managed_and_wasm_targets() {
    for family in [TargetBackendFamily::Jvm, TargetBackendFamily::Clr, TargetBackendFamily::Wasm] {
        let descriptor = bundled_backend_capability_descriptor(family).expect("bundled descriptor");
        assert_eq!(descriptor.backend_family, family);
    }
}
