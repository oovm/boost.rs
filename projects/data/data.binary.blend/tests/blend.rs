//! A 2.8-style SDNA mesh whose topology and materials live in separate BHeads.
use data_binary_asset::{AssetCode, BuildMode};
use data_binary_blend::import_blend;

fn fixture(width: usize, be: bool, bad_corner: bool) -> Vec<u8> {
    let w16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() };
    let w32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
    let ptr = |v: u32| {
        if width == 4 {
            w32(v).to_vec()
        }
        else if be {
            (v as u64).to_be_bytes().to_vec()
        }
        else {
            (v as u64).to_le_bytes().to_vec()
        }
    };
    let word = |n: u32| w32(n).to_vec();
    let nums = |a: &[u32]| a.iter().flat_map(|&v| w32(v)).collect::<Vec<_>>();
    let vec3 = |xyz: [f32; 3]| xyz.into_iter().flat_map(|x| w32(x.to_bits())).collect::<Vec<_>>();
    let names = [
        "name[8]",
        "*mvert",
        "*mloop",
        "*mpoly",
        "**mat",
        "totvert",
        "totloop",
        "totpoly",
        "totcol",
        "co[3]",
        "v",
        "loopstart",
        "mat_nr",
        "*data",
        "*parent",
        "loc[3]",
        "uv[2]",
        "*mloopuv",
    ];
    let types = ["int", "char", "float", "Mesh", "MVert", "MLoop", "MPoly", "Material", "Object", "MLoopUV"];
    let specs: &[(u16, &[(u16, u16)])] = &[
        (3, &[(1, 0), (4, 1), (5, 2), (6, 3), (7, 4), (9, 17), (0, 5), (0, 6), (0, 7), (0, 8)]),
        (4, &[(2, 9)]),
        (5, &[(0, 10)]),
        (6, &[(0, 11), (0, 6), (0, 12)]),
        (7, &[(1, 0)]),
        (8, &[(1, 0), (3, 13), (8, 14), (2, 15)]),
        (9, &[(2, 16)]),
    ];
    fn names_into(out: &mut Vec<u8>, names: &[&str]) {
        for name in names {
            out.extend_from_slice(name.as_bytes());
            out.push(0);
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let mut dna = b"SDNANAME".to_vec();
    dna.extend(w32(names.len() as u32));
    names_into(&mut dna, &names);
    dna.extend(b"TYPE");
    dna.extend(w32(types.len() as u32));
    names_into(&mut dna, &types);
    dna.extend(b"TLEN");
    for n in [4, 1, 4, 24 + 5 * width, 12, 4, 12, 8, 20 + width * 2, 8] {
        dna.extend(w16(n as u16));
    }
    dna.extend(b"STRC");
    dna.extend(w32(specs.len() as u32));
    for &(ty, fields) in specs {
        dna.extend(w16(ty));
        dna.extend(w16(fields.len() as u16));
        for &(a, b) in fields {
            dna.extend(w16(a));
            dna.extend(w16(b));
        }
    }
    let mut b = b"BLENDER".to_vec();
    b.push(if width == 4 { b'_' } else { b'-' });
    b.push(if be { b'V' } else { b'v' });
    b.extend(b"280");
    let mut head = |code: &[u8; 4], id, ty, n, data: &[u8]| {
        b.extend(code);
        b.extend(w32(data.len() as u32));
        b.extend(ptr(id));
        b.extend(w32(ty));
        b.extend(w32(n));
        b.extend(data);
    };
    let mut mesh = b"Mesh\0\0\0\0".to_vec();
    for n in [0x2000, 0x3000, 0x4000, 0x6000, 0x7000] {
        mesh.extend(ptr(n));
    }
    mesh.extend(nums(&[3, 3, 1, 1]));
    head(b"ME\0\0", 0x1000, 0, 1, &mesh);
    head(b"DATA", 0x2000, 1, 3, &[[0., 0., 0.], [2., 0., 0.], [0., 3., 0.]].into_iter().flat_map(vec3).collect::<Vec<_>>());
    head(b"DATA", 0x3000, 2, 3, &nums(&[0, 1, if bad_corner { 9 } else { 2 }]));
    head(b"DATA", 0x4000, 3, 1, &nums(&[0, 3, 0]));
    head(b"MA\0\0", 0x5000, 4, 1, b"Paint\0\0\0");
    head(b"DATA", 0x6000, 0, 1, &ptr(0x5000));
    head(b"DATA", 0x7000, 6, 3, &[0., 0., 1., 0., 0., 1.].into_iter().flat_map(|x: f32| w32(x.to_bits())).collect::<Vec<_>>());
    let mut ob = b"Object\0\0".to_vec();
    ob.extend(ptr(0x1000));
    ob.extend(ptr(0));
    ob.extend(vec3([1., 2., 3.]));
    head(b"OB\0\0", 0x8000, 5, 1, &ob);
    head(b"DNA1", 0, 0, 1, &dna);
    head(b"ENDB", 0, 0, 0, &word(0)[..0]);
    b
}

#[test]
fn sdna_resolves_pointer_width_endian_topology_and_material_ids() {
    for (width, be) in [(8, false), (4, true)] {
        let d = import_blend(&fixture(width, be, false), BuildMode::Strict).unwrap();
        assert_eq!(d.objects[0].loc, Some([1., 2., 3.]));
        assert_eq!(d.objects[0].mesh_ref, Some(0));
        assert_eq!(d.meshes[0].vertices[2], [0., 3., 0.]);
        assert_eq!(d.meshes[0].faces, [vec![0, 1, 2]]);
        assert_eq!(d.meshes[0].material_refs, [4]);
        assert_eq!(d.meshes[0].uvs[0], [[0., 0.], [1., 0.], [0., 1.]]);
    }
}

#[test]
fn invalid_corner_is_a_diagnostic_or_strict_failure() {
    let bytes = fixture(8, false, true);
    assert_eq!(import_blend(&bytes, BuildMode::Strict).unwrap_err().code, AssetCode::IndexOutOfRange);
    let d = import_blend(&bytes, BuildMode::Soft).unwrap();
    assert_eq!(d.losses.soft_entries.len(), 1);
    assert!(d.meshes.is_empty());
}
