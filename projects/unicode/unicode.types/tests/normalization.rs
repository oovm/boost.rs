use unicode_types::{normalize_nfc, normalize_nfd, normalize_nfkc, normalize_nfkd};

#[test]
fn nfc_and_nfd_round_trip_canonical_composition() {
    let decomposed = normalize_nfd("é");
    assert_eq!(decomposed, "e\u{301}");
    assert_eq!(normalize_nfc(&decomposed), "é");
    let composed = normalize_nfc("C\u{327}\u{301}");
    for form in [normalize_nfc, normalize_nfd, normalize_nfkc, normalize_nfkd] {
        let once = form(&composed);
        assert_eq!(form(&once), once, "规范化应当幂等");
    }
}

#[test]
fn canonical_order_sorts_combining_marks() {
    // U+1E0A 分解为 D + U+0307；与 U+0323（ccc=220）一起排序后 0323 在前、0307 在后。
    let ordered = normalize_nfd("\u{1E0A}\u{323}");
    let chars: Vec<char> = ordered.chars().collect();
    assert_eq!(chars, vec!['D', '\u{323}', '\u{307}']);
    assert_eq!(normalize_nfc(&ordered), "\u{1E0C}\u{307}");
}

#[test]
fn hangul_syllables_decompose_and_compose_algorithmically() {
    assert_eq!(normalize_nfd("\u{AC00}"), "\u{1100}\u{1161}");
    assert_eq!(normalize_nfc("\u{1100}\u{1161}"), "\u{AC00}");
    assert_eq!(normalize_nfd("\u{AC01}"), "\u{1100}\u{1161}\u{11A8}");
    assert_eq!(normalize_nfc("\u{1100}\u{1161}\u{11A8}"), "\u{AC01}");
}

#[test]
fn compatibility_forms_fold_ligatures_and_width_variants() {
    assert_eq!(normalize_nfkc("\u{FF21}"), "A");
    assert_eq!(normalize_nfkc("\u{2168}"), "IX");
    assert_eq!(normalize_nfkc("\u{FB03}"), "ffi");
    assert_eq!(normalize_nfkc("\u{2126}"), normalize_nfkc("\u{03A9}"));
    assert_eq!(normalize_nfkd("\u{2126}"), normalize_nfkd("\u{03A9}"));
    // 兼容分解不改变纯规范等价文本的 NFC 结果。
    assert_eq!(normalize_nfc("café"), "café");
}

#[test]
fn composition_exclusions_do_not_recompose() {
    // U+0958 的规范分解为 U+0915 + U+093C，但在 CompositionExclusions 中，NFC 不合成回 U+0958。
    let decomposed = normalize_nfd("\u{0958}");
    assert_eq!(decomposed, "\u{0915}\u{093C}");
    assert_eq!(normalize_nfc(&decomposed), "\u{0915}\u{093C}");
}
