//! Synthetic `.unitypackage` fixtures: a self-encoded tar and tar-gzip package
//! are expanded back and checked against the source GUID/pathname mapping.

use data_binary_asset::BuildMode;
use data_binary_tar::{TarEntryDraft, TarGz, TarWriter};
use data_binary_unitypackage::{AssetKind, import_package};

fn build_tar(entries: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut writer = TarWriter::new();
    for (member, _suffix, bytes) in entries {
        writer.push(TarEntryDraft::file(*member, *bytes));
    }
    writer.into_bytes().expect("tar writes")
}

#[test]
fn plain_tar_expands_model_and_texture_with_guid_mapping() {
    let tar = build_tar(&[
        ("guid-model/asset", "asset", b"FBX-BYTES"),
        ("guid-model/asset.meta", "asset.meta", b"meta-model"),
        ("guid-model/pathname", "pathname", b"Assets/Models/hero.fbx"),
        ("guid-tex/asset", "asset", b"PNG-BYTES"),
        ("guid-tex/pathname", "pathname", b"Assets/Textures/hero.png"),
    ]);

    let package = import_package(&tar, BuildMode::Soft).expect("plain tar package");
    assert!(!package.compressed);
    assert_eq!(package.assets.len(), 2);

    let model = &package.assets[0];
    assert_eq!(model.guid, "guid-model");
    assert_eq!(model.pathname, "Assets/Models/hero.fbx");
    assert_eq!(model.kind, AssetKind::Model);
    assert_eq!(model.format_hint, "fbx");
    assert_eq!(model.asset_bytes, b"FBX-BYTES");
    assert_eq!(model.meta_bytes.as_deref(), Some(b"meta-model".as_slice()));

    let texture = &package.assets[1];
    assert_eq!(texture.kind, AssetKind::Texture);
    assert_eq!(texture.format_hint, "png");
    assert_eq!(package.mapping.meshes, vec![0]);
    assert_eq!(package.mapping.textures, vec![1]);
}

#[test]
fn gzip_tar_package_is_decoded_and_mapped() {
    let tar = build_tar(&[
        ("guid-a/asset", "asset", b"OBJ"),
        ("guid-a/pathname", "pathname", b"Assets/prop.obj"),
    ]);
    let gz = TarGz::encode(&tar);

    let package = import_package(&gz, BuildMode::Soft).expect("gzip package");
    assert!(package.compressed);
    assert_eq!(package.assets.len(), 1);
    assert_eq!(package.assets[0].pathname, "Assets/prop.obj");
    assert_eq!(package.assets[0].kind, AssetKind::Model);
}

#[test]
fn gzip_package_classifies_model_texture_meta_and_other() {
    let tar = build_tar(&[
        ("guid-m/asset", "asset", b"FBX"),
        ("guid-m/asset.meta", "asset.meta", b"meta-m"),
        ("guid-m/pathname", "pathname", b"Assets/Models/hero.fbx"),
        ("guid-t/asset", "asset", b"PNG"),
        ("guid-t/pathname", "pathname", b"Assets/Textures/hero.png"),
        ("guid-x/asset", "asset", b"TXT"),
        ("guid-x/pathname", "pathname", b"Assets/readme.txt"),
    ]);
    let gz = TarGz::encode(&tar);

    let package = import_package(&gz, BuildMode::Soft).expect("gzip multi-asset package");
    assert!(package.compressed);
    assert_eq!(package.assets.len(), 3);

    let by_guid: std::collections::BTreeMap<&str, &AssetKind> = package.assets.iter().map(|a| (a.guid.as_str(), &a.kind)).collect();
    assert_eq!(by_guid.get("guid-m"), Some(&&AssetKind::Model));
    assert_eq!(by_guid.get("guid-t"), Some(&&AssetKind::Texture));
    assert_eq!(by_guid.get("guid-x"), Some(&&AssetKind::Other));

    let model = package.assets.iter().find(|a| a.guid == "guid-m").expect("model");
    assert_eq!(model.pathname, "Assets/Models/hero.fbx");
    assert_eq!(model.format_hint, "fbx");
    assert_eq!(model.meta_bytes.as_deref(), Some(b"meta-m".as_slice()));

    assert_eq!(package.mapping.meshes, vec![0]);
    assert_eq!(package.mapping.textures, vec![1]);
}

#[test]
fn backslash_and_unicode_pathname_are_normalized() {
    let unicode = "Assets\\Textures\\小表.png".to_string();
    let tar = build_tar(&[
        ("guid-u/asset", "asset", b"X"),
        ("guid-u/pathname", "pathname", unicode.as_bytes()),
    ]);
    let package = import_package(&tar, BuildMode::Soft).expect("unicode package");
    assert_eq!(package.assets[0].pathname, "Assets/Textures/小表.png");
    assert_eq!(package.assets[0].kind, AssetKind::Texture);
}

#[test]
fn ambiguous_pathname_is_recorded_as_soft_diagnostic() {
    let tar = build_tar(&[
        ("guid-1/asset", "asset", b"X"),
        ("guid-1/pathname", "pathname", b"Assets/dup.obj"),
        ("guid-2/asset", "asset", b"Y"),
        ("guid-2/pathname", "pathname", b"Assets/dup.obj"),
    ]);
    let package = import_package(&tar, BuildMode::Soft).expect("ambiguous soft");
    assert_eq!(package.assets.len(), 2);
    assert!(package.losses.soft_entries.iter().any(|e| e.code.contains("ambiguous-resource")));
}

#[test]
fn traversal_pathname_is_rejected_from_assets() {
    let tar = build_tar(&[
        ("guid-e/asset", "asset", b"X"),
        ("guid-e/pathname", "pathname", b"../../escape.obj"),
    ]);
    let package = import_package(&tar, BuildMode::Soft).expect("soft keeps going");
    assert!(package.assets.is_empty());
    assert!(package.losses.soft_entries.iter().any(|e| e.code.contains("malformed-segment")));
}

#[test]
fn random_bytes_are_not_a_package() {
    let bytes = b"this is not a tar or gzip archive at all";
    let result = import_package(bytes, BuildMode::Soft);
    assert!(result.is_err());
}

#[test]
fn truncated_archive_is_rejected() {
    let tar = build_tar(&[("guid-x/asset", "asset", b"X"), ("guid-x/pathname", "pathname", b"Assets/x.obj")]);
    let truncated = &tar[..200.min(tar.len())];
    assert!(import_package(truncated, BuildMode::Soft).is_err());
}
