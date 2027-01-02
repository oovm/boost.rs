use data_text_ini::{IniLanguage, parse, parse_with};

#[test]
fn typed_default_parses_simple_assignment() {
    let root = parse("[A]\nB=1\n").expect("parse");
    assert_eq!(root.sections.len(), 1);
    assert_eq!(root.sections[0].name, "A");
    assert_eq!(root.sections[0].properties.len(), 1);
    assert_eq!(root.sections[0].properties[0].key, "B");
    assert_eq!(root.sections[0].properties[0].value, "1");
}

#[test]
fn westwood_allows_numeric_keys_and_list_values() {
    let src = "\
[VehicleTypes]
0=MTNK
1=HTNK

[MTNK]
Strength=400
Owner=Britishs,Americans
Armor=heavy
";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    let vehicles = root.sections.iter().find(|s| s.name == "VehicleTypes").unwrap();
    assert_eq!(vehicles.properties[0].key, "0");
    assert_eq!(vehicles.properties[0].value, "MTNK");
    let mtnk = root.sections.iter().find(|s| s.name == "MTNK").unwrap();
    assert_eq!(mtnk.properties.iter().find(|p| p.key == "Owner").unwrap().value, "Britishs,Americans");
}

#[test]
fn westwood_digit_leading_section_names() {
    let src = "[VehicleTypes]\n0=MTNK\n[MTNK]\nPrimary=90mm\n[90mm]\nDamage=75\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("90mm section");
    assert!(root.sections.iter().any(|s| s.name == "90mm"));
    let weapon = root.sections.iter().find(|s| s.name == "90mm").unwrap();
    assert_eq!(weapon.properties[0].key, "Damage");
    assert_eq!(weapon.properties[0].value, "75");
}

#[test]
fn westwood_preserves_duplicate_keys() {
    let root = parse_with("[D]\nK=first\nK=second\n", &IniLanguage::westwood()).unwrap();
    let values: Vec<_> = root.sections[0].properties.iter().map(|p| p.value.as_str()).collect();
    assert_eq!(values, ["first", "second"]);
}

#[test]
fn westwood_comment_decorations_and_empty_values() {
    let src = "[MirageWH]    // Supposed to be a heat ray.\nVerses=100%,100%,80%\n[General]\n***Crazy Ivan stuff***\nStrength=100\n// PCG comment\n842-GAWETH_ED\nName=Tank ; unit name\nEmpty=\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    let mirage = root.sections.iter().find(|s| s.name == "MirageWH").unwrap();
    assert_eq!(mirage.properties.len(), 1);
    assert_eq!(mirage.properties[0].value, "100%,100%,80%");
    let general = root.sections.iter().find(|s| s.name == "General").unwrap();
    assert_eq!(general.properties.len(), 3);
    assert_eq!(general.properties[0].key, "Strength");
    assert_eq!(general.properties[0].value, "100");
    assert_eq!(general.properties[1].value, "Tank");
    assert_eq!(general.properties[2].key, "Empty");
    assert_eq!(general.properties[2].value, "");
}

#[test]
fn westwood_preserves_urls_and_quoted_comment_markers() {
    let src = "[Net]\nUrl=http://example.com/path\nName=\"a;b\"\nSlash=\"a // b\"\nTrail=value // comment\nAfter= // comment\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    let net = root.sections.iter().find(|s| s.name == "Net").unwrap();
    let values: Vec<_> = net.properties.iter().map(|p| (p.key.as_str(), p.value.as_str())).collect();
    assert_eq!(
        values,
        vec![("Url", "http://example.com/path"), ("Name", "\"a;b\""), ("Slash", "\"a // b\""), ("Trail", "value"), ("After", ""),]
    );
}

#[test]
fn westwood_spaced_section_and_key_names_keep_original_spelling() {
    let src = "[My Section]\nMy Key=1\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    assert_eq!(root.sections[0].name, "My Section");
    assert_eq!(root.sections[0].properties[0].key, "My Key");
    assert_eq!(root.sections[0].properties[0].value, "1");
}

#[test]
fn westwood_leading_properties_and_trailing_comment_value_spans() {
    let src = "Pre=1 ; head\n[S]\nK=2\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    assert_eq!(root.properties.len(), 1);
    assert_eq!(root.properties[0].key, "Pre");
    assert_eq!(root.properties[0].value, "1");
}

#[test]
fn westwood_hex_like_keys_do_not_enter_number_lexer() {
    let src = "[AITriggerTypes]\n0=first\n09366EE4=second\n093652D4=third\n";
    let root = parse_with(src, &IniLanguage::westwood()).expect("westwood parse");
    let section = &root.sections[0];
    let keys: Vec<_> = section.properties.iter().map(|p| (p.key.as_str(), p.value.as_str())).collect();
    assert_eq!(keys, vec![("0", "first"), ("09366EE4", "second"), ("093652D4", "third")]);
}
