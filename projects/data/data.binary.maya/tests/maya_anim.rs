use data_binary_asset::BuildMode;
use data_binary_maya::{MayaAnimCurve, MayaAnimEvaluator, eval_anim_curve, import_maya};

fn curve(tan: Option<i32>, keys: &[(f64, f64)]) -> MayaAnimCurve {
    MayaAnimCurve { node: 1, name: "c".into(), kind: "animCurveTA".into(), keys: keys.to_vec(), tan, ..MayaAnimCurve::default() }
}

#[test]
fn anim_curve_modes_and_infinities() {
    let keys = [(0.0, 0.0), (10.0, 100.0)];
    let lin = curve(Some(2), &keys);
    assert!((eval_anim_curve(&lin, 5.0) - 50.0).abs() < 1e-9);
    assert_eq!(eval_anim_curve(&lin, 25.0), 100.0);

    let mut pre_lin = lin.clone();
    pre_lin.pre = Some(1);
    pre_lin.pst = Some(1);
    assert!((eval_anim_curve(&pre_lin, -5.0) + 50.0).abs() < 1e-9);
    assert!((eval_anim_curve(&pre_lin, 15.0) - 150.0).abs() < 1e-9);

    let step = curve(Some(5), &keys);
    assert_eq!(eval_anim_curve(&step, 5.0), 0.0);
    let step_next = curve(Some(17), &keys);
    assert_eq!(eval_anim_curve(&step_next, 5.0), 100.0);

    let mut cyc = lin.clone();
    cyc.pst = Some(3);
    assert!((eval_anim_curve(&cyc, 12.0) - 20.0).abs() < 1e-9);
    let mut cyc_off = lin.clone();
    cyc_off.pst = Some(4);
    assert!((eval_anim_curve(&cyc_off, 12.0) - 120.0).abs() < 1e-9);

    let mut flat = curve(Some(3), &keys);
    assert!((eval_anim_curve(&flat, 5.0) - 50.0).abs() < 1e-6);
    flat.tan = Some(18);
    let _ = flat;
}

fn parse_ma(extra: &str) -> data_binary_maya::MayaDocument {
    let src = format!(
        "//Maya ASCII 2026 scene\nrequires maya \"2026\";\ncurrentUnit -l centimeter -a degree -t film;\n{extra}\n"
    );
    import_maya(src.as_bytes(), BuildMode::Soft).unwrap()
}

#[test]
fn curves_and_multiply_divide_drive_joint_rotation() {
    let doc = parse_ma(
        r#"
createNode joint -n "jRoot";
setAttr ".ro" 0;
createNode animCurveTA -n "cRx";
setAttr ".tan" 2;
setAttr -s 2 ".ktv" 0 0 10 45;
createNode multiplyDivide -n "md";
setAttr ".i2x" 2;
setAttr ".i2y" 2;
setAttr ".i2z" 2;
connectAttr "cRx.o" "md.i1x";
connectAttr "md.ox" "jRoot.rx";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let j = ev.node_index_by_name("jRoot").unwrap();
    let (s0, d0) = ev.evaluate_frame(0.0, &[j]);
    let (s10, d10) = ev.evaluate_frame(10.0, &[j]);
    assert!(d0.unsupported.is_empty() && d10.unsupported.is_empty(), "{:?}", d10.unsupported);
    assert!(d0.cycles.is_empty());
    let r10 = s10.world_rotations[0];
    assert!((r10[1][2] + 1.0).abs() < 1e-9, "expected rx=+90: {r10:?}");
    assert!((r10[2][1] - 1.0).abs() < 1e-9, "expected +90 deg X rotation, got {r10:?}");
    assert!((s0.world_rotations[0][1][1] - 1.0).abs() < 1e-9);
}

#[test]
fn orient_and_point_constraints_drive_transform_and_joint() {
    let doc = parse_ma(
        r#"
createNode joint -n "targetJ";
setAttr ".rx" 30;
createNode joint -n "childJ";
createNode orientConstraint -n "oc";
connectAttr "targetJ.r" "oc.tg[0].tr";
connectAttr "oc.crx" "childJ.rx";
connectAttr "oc.cry" "childJ.ry";
connectAttr "oc.crz" "childJ.rz";
createNode transform -n "pTrans";
createNode pointConstraint -n "pc";
setAttr ".tg[0].tt" 3 4 5;
connectAttr "pc.ctx" "pTrans.tx";
connectAttr "pc.cty" "pTrans.ty";
connectAttr "pc.ctz" "pTrans.tz";
"#,
    );
    // Add the pointConstraint target weight so pc_slots discovers slot 0 from links.
    let mut doc = doc;
    let t_id = doc.nodes.iter().find(|n| n.name == "targetJ").unwrap().index;
    let pc_id = doc.nodes.iter().find(|n| n.name == "pc").unwrap().index;
    doc.attr_links.push(data_binary_maya::MayaAttrLink {
        src: t_id, src_attr: "wm".into(), dst: pc_id, dst_attr: "tg[0].tpm".into(),
    });
    let ev = MayaAnimEvaluator::new(&doc);
    let child = ev.node_index_by_name("childJ").unwrap();
    let pt = ev.node_index_by_name("pTrans").unwrap();
    let (s, diag) = ev.evaluate_frame(0.0, &[child, pt]);
    assert!(diag.cycles.is_empty(), "{:?}", diag.cycles);
    let r = s.world_rotations[0];
    assert!((r[1][2] + 0.5).abs() < 1e-4, "expected ~30deg rx from orientConstraint: {r:?}");
    let p = s.world_positions[1];
    assert!((p[0] - 3.0).abs() < 1e-9 && (p[1] - 4.0).abs() < 1e-9 && (p[2] - 5.0).abs() < 1e-9, "{p:?}");
}

#[test]
fn nurbs_curve_and_point_on_curve_info_evaluate() {
    let doc = parse_ma(
        r#"
createNode transform -n "curveTf";
createNode nurbsCurve -n "nc" -p "curveTf";
setAttr ".cc" -type "nurbsCurve" 1 2 0 no 3 3 0 1 2 3 0 0 0 10 0 0 10 10 0;
createNode transform -n "probe";
createNode pointOnCurveInfo -n "poi";
setAttr ".pr" 0.5;
connectAttr "nc.ws" "poi.ic";
connectAttr "poi.px" "probe.tx";
"#,
    );
    let nc = doc.nodes.iter().find(|n| n.name == "nc").unwrap();
    let nc_def = nc.nurbs_curve.as_ref().expect("nurbsCurve .cc parsed");
    assert_eq!(nc_def.degree, 1);
    assert_eq!(nc_def.cvs.len(), 3);
    assert_eq!(nc_def.knots, vec![0.0, 1.0, 2.0]);
    let ev = MayaAnimEvaluator::new(&doc);
    let probe = ev.node_index_by_name("probe").unwrap();
    let (s, diag) = ev.evaluate_frame(0.0, &[probe]);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    assert!((s.world_positions[0][0] - 5.0).abs() < 1e-9, "{:?}", s.world_positions[0]);
}

#[test]
fn cycles_and_unsupported_nodes_are_reported() {
    let doc = parse_ma(
        r#"
createNode joint -n "j";
createNode multiplyDivide -n "mA";
createNode multiplyDivide -n "mB";
connectAttr "mA.ox" "mB.i1x";
connectAttr "mB.ox" "mA.i1x";
connectAttr "mA.ox" "j.rx";
createNode ikSolver -n "ik1";
connectAttr "ik1.or" "j.ry";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let j = ev.node_index_by_name("j").unwrap();
    let (_, diag) = ev.evaluate_frame(1.0, &[j]);
    assert!(!diag.cycles.is_empty(), "cycle should be reported: {diag:?}");
    assert!(diag.unsupported.iter().any(|u| u.starts_with("ikSolver:")), "unsupported ikSolver should be reported: {diag:?}");
}

#[test]
fn parent_constraint_target_translate_components_drive_world_position() {
    let doc = parse_ma(
        r#"
createNode transform -n "srcParent";
setAttr ".t" -type "double3" 1 2 3;
createNode transform -n "srcNode" -p "srcParent";
createNode animCurveTL -n "cx";
setAttr ".tan" 2;
setAttr -s 2 ".ktv" 0 0 10 10;
createNode animCurveTL -n "cy";
setAttr ".tan" 2;
setAttr -s 2 ".ktv" 0 0 10 20;
createNode animCurveTL -n "cz";
setAttr ".tan" 2;
setAttr -s 2 ".ktv" 0 0 10 30;
connectAttr "cx.o" "srcNode.tx";
connectAttr "cy.o" "srcNode.ty";
connectAttr "cz.o" "srcNode.tz";
createNode joint -n "parJ";
setAttr ".jo" -type "double3" -90 0 0;
createNode joint -n "driven" -p "parJ";
createNode parentConstraint -n "pc1" -p "driven";
setAttr ".tg[0].tot" -type "double3" 0.5 0 0;
connectAttr "srcNode.t" "pc1.tg[0].tt";
connectAttr "srcNode.pm" "pc1.tg[0].tpm";
connectAttr "pc1.ctx" "driven.tx";
connectAttr "pc1.cty" "driven.ty";
connectAttr "pc1.ctz" "driven.tz";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let driven = ev.node_index_by_name("driven").unwrap();
    for (frame, want) in [(0.0, [1.5, 2.0, 3.0]), (5.0, [6.5, 12.0, 18.0]), (10.0, [11.5, 22.0, 33.0])] {
        let (s, diag) = ev.evaluate_frame(frame, &[driven]);
        assert!(diag.cycles.is_empty() && diag.unsupported.is_empty(), "{diag:?}");
        let p = s.world_positions[0];
        for k in 0..3 {
            assert!((p[k] - want[k]).abs() < 1e-9, "frame {frame}: got {p:?}, want {want:?}");
        }
    }
}

#[test]
fn distance_nodes_drive_joint_rotation() {
    let src = br#"//Maya ASCII 2024 scene
createNode transform -n "a";
createNode transform -n "b";
createNode transform -n "j";
createNode distanceBetween -n "db";
createNode distanceDimShape -n "dd";
setAttr "a.translate" -type "double3" 0 0 0;
setAttr "b.translate" -type "double3" 3 4 0;
connectAttr "a.worldMatrix[0]" "db.inMatrix1";
connectAttr "b.worldMatrix[0]" "db.inMatrix2";
connectAttr "b.translate" "dd.endPoint";
connectAttr "db.distance" "j.rotateX";
connectAttr "dd.distance" "j.rotateY";
"#;
    let doc = import_maya(src, BuildMode::Soft).unwrap();
    let ev = MayaAnimEvaluator::new(&doc);
    let j = doc.nodes.iter().find(|n| n.name == "j").unwrap().index;
    let (s, diag) = ev.evaluate_frame(0.0, &[j]);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    let r = &s.world_rotations[0];
    let expected_sin = 5.0_f64.to_radians().sin();
    assert!((-r[1][2] - expected_sin).abs() < 1e-6, "matrix {r:?}");
    assert!((r[0][2] - expected_sin * expected_sin.cos()).abs() < 1e-6, "matrix {r:?}");
}
