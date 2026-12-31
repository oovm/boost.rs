use sparkle_harness::{
    EVIDENCE_SCHEMA, EvidenceArtifact, EvidenceBuild, EvidenceGeometry, EvidenceReport, EvidenceRequirements, EvidenceRun,
    verify_evidence_json,
};

fn valid_report() -> EvidenceReport {
    EvidenceReport {
        schema: EVIDENCE_SCHEMA.to_string(),
        product: "counterstrike".to_string(),
        case: "capture/cs_italy".to_string(),
        mode: "product-capture".to_string(),
        status: "passed".to_string(),
        exit_code: 0,
        build: EvidenceBuild {
            product_commit: "a".repeat(40),
            worktree_dirty: false,
            source_tree_sha256: "b".repeat(64),
            cargo_lock_sha256: "c".repeat(64),
            boost_rev: "d".repeat(40),
            features: "dx12".to_string(),
            target: "x86_64-pc-windows-msvc".to_string(),
            rustc_version: "rustc 1.0.0".to_string(),
            binary_sha256: "e".repeat(64),
        },
        run: EvidenceRun {
            run_id: "run-001".to_string(),
            runtime_identity: "counterstrike+sparkle@test".to_string(),
            session_identity: "italy:123:45".to_string(),
            steps_committed: 120,
            light_step: 20,
            presentation_digest: "0123456789abcdef".to_string(),
            assertions_total: 4,
            assertions_passed: 4,
        },
        geometry: EvidenceGeometry {
            objects: 10,
            vertices: 300,
            triangles: 100,
        },
        artifacts: vec![EvidenceArtifact {
            name: "capture.png".to_string(),
            bytes: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string(),
        }],
    }
}

fn verify(report: &EvidenceReport) -> Result<(), String> {
    verify_evidence_json(&report.to_json(), &EvidenceRequirements::default())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn valid_report_passes_independent_verifier() {
    let summary = verify_evidence_json(&valid_report().to_json(), &EvidenceRequirements::default()).expect("valid");
    assert_eq!(summary.product, "counterstrike");
    assert_eq!(summary.artifacts, 1);
    assert!(verify_evidence_json(&valid_report().to_json(), &EvidenceRequirements {
        expected_product_commit: Some("a".repeat(40)),
        expected_boost_rev: Some("d".repeat(40)),
        expected_binary_sha256: Some("e".repeat(64)),
        artifact_root: None,
    }).is_ok());
}

#[test]
fn rejects_illegal_json_and_unescaped_windows_path() {
    let mut text = valid_report().to_json();
    text.push(',');
    assert!(verify_evidence_json(&text, &EvidenceRequirements::default()).is_err());
    let broken = valid_report().to_json().replace(
        "\"capture.png\"",
        "\"C:\\Users\\x\\capture.png\"",
    );
    assert!(verify_evidence_json(&broken, &EvidenceRequirements::default()).is_err());
    assert!(verify_evidence_json("{\"a\":1,}", &EvidenceRequirements::default()).is_err());
    assert!(verify_evidence_json("{\"a\":1,\"a\":2}", &EvidenceRequirements::default()).is_err());
}

#[test]
fn rejects_failed_status_nonzero_exit_and_unbacked_assertions() {
    let mut report = valid_report();
    report.status = "assertion_failed".to_string();
    assert!(verify(&report).unwrap_err().contains("not `passed`"));
    let mut report = valid_report();
    report.exit_code = 1;
    assert!(verify(&report).unwrap_err().contains("exit_code"));
    let mut report = valid_report();
    report.run.assertions_total = 0;
    assert!(verify(&report).unwrap_err().contains("assertions_total is 0"));
    let mut report = valid_report();
    report.run.assertions_total = 4;
    report.run.assertions_passed = 3;
    assert!(verify(&report).unwrap_err().contains("!= total"));
}

#[test]
fn rejects_dirty_build_empty_geometry_and_stale_artifact_binding() {
    let mut report = valid_report();
    report.build.worktree_dirty = true;
    assert!(verify(&report).unwrap_err().contains("worktree_dirty"));
    let mut report = valid_report();
    report.geometry.triangles = 0;
    assert!(verify(&report).unwrap_err().contains("empty geometry"));
    let report = valid_report();
    let requirements = EvidenceRequirements {
        expected_product_commit: Some("f".repeat(40)),
        ..Default::default()
    };
    assert!(verify_evidence_json(&report.to_json(), &requirements)
        .unwrap_err()
        .to_string()
        .contains("stale product build"));
    let mut report = valid_report();
    report.artifacts[0].bytes = 0;
    assert!(verify(&report).unwrap_err().contains("empty"));
    let mut report = valid_report();
    report.artifacts[0].sha256 = "0".repeat(64);
    assert!(verify(&report).unwrap_err().contains("sha256"));
}

#[test]
fn verifies_artifact_length_and_sha_against_disk() {
    let dir = std::env::temp_dir().join(format!("sparkle-evidence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("capture.png"), b"hello").unwrap();
    let report = valid_report();
    let requirements = EvidenceRequirements {
        artifact_root: Some(dir.clone()),
        ..Default::default()
    };
    assert!(verify_evidence_json(&report.to_json(), &requirements).is_ok());
    std::fs::write(dir.join("capture.png"), b"tampered").unwrap();
    let error = verify_evidence_json(&report.to_json(), &requirements).unwrap_err();
    assert!(error.0.contains("length mismatch") || error.0.contains("sha256 mismatch"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}
