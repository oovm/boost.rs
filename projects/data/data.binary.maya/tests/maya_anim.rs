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

#[test]
fn blend_colors_uses_maya_default_half_blend() {
    let doc = parse_ma(
        r#"
createNode transform -n "probe";
createNode blendColors -n "bc";
setAttr ".c1r" 1.0;
setAttr ".c2r" 0.3;
connectAttr "bc.opr" "probe.tx";
createNode transform -n "probe2";
createNode blendColors -n "bc2";
setAttr ".b" 0.0;
setAttr ".c1r" 1.0;
setAttr ".c2r" 0.3;
connectAttr "bc2.opr" "probe2.tx";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let p1 = ev.node_index_by_name("probe").unwrap();
    let p2 = ev.node_index_by_name("probe2").unwrap();
    let (s, diag) = ev.evaluate_frame(0.0, &[p1, p2]);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    assert!((s.world_positions[0][0] - 0.65).abs() < 1e-9, "default blend: {:?}", s.world_positions[0]);
    assert!((s.world_positions[1][0] - 1.0).abs() < 1e-9, "explicit b=0: {:?}", s.world_positions[1]);
}

#[test]
fn point_on_curve_info_exposes_tangent_normal_curvature_and_arc_length() {
    let doc = parse_ma(
        r#"
createNode transform -n "curveTf";
createNode nurbsCurve -n "nc" -p "curveTf";
setAttr ".cc" -type "nurbsCurve" 2 1 0 no 3 2 0 1 3 0 0 0 1 2 0 2 0 0;
createNode transform -n "posOut";
createNode transform -n "tanOut";
createNode transform -n "norOut";
createNode transform -n "cenOut";
createNode transform -n "curOut";
createNode transform -n "radOut";
createNode transform -n "arcOut";
createNode pointOnCurveInfo -n "poi";
setAttr ".pr" 0.5;
connectAttr "nc.ws" "poi.ic";
connectAttr "poi.px" "posOut.tx";
connectAttr "poi.py" "posOut.ty";
connectAttr "poi.pz" "posOut.tz";
connectAttr "poi.tx" "tanOut.tx";
connectAttr "poi.ty" "tanOut.ty";
connectAttr "poi.tz" "tanOut.tz";
connectAttr "poi.nx" "norOut.tx";
connectAttr "poi.ny" "norOut.ty";
connectAttr "poi.nz" "norOut.tz";
connectAttr "poi.cx" "cenOut.tx";
connectAttr "poi.cy" "cenOut.ty";
connectAttr "poi.cz" "cenOut.tz";
connectAttr "poi.curvature" "curOut.tx";
connectAttr "poi.curvatureRadius" "radOut.tx";
connectAttr "poi.arcLength" "arcOut.tx";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let idx = |n: &str| ev.node_index_by_name(n).unwrap();
    let names = ["posOut", "tanOut", "norOut", "cenOut", "curOut", "radOut", "arcOut"];
    let targets: Vec<i64> = names.iter().map(|n| idx(n)).collect();
    let (s, diag) = ev.evaluate_frame(0.0, &targets);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    let near = |got: [f64; 3], want: [f64; 3], tol: f64, what: &str| {
        for k in 0..3 {
            assert!((got[k] - want[k]).abs() < tol, "{what}: got {got:?}, want {want:?}");
        }
    };
    near(s.world_positions[0], [1.0, 1.0, 0.0], 1e-9, "position");
    near(s.world_positions[1], [1.0, 0.0, 0.0], 1e-9, "tangent");
    near(s.world_positions[2], [0.0, -1.0, 0.0], 1e-9, "normal");
    near(s.world_positions[3], [1.0, 0.5, 0.0], 1e-9, "curvatureCenter");
    assert!((s.world_positions[4][0] - 2.0).abs() < 1e-9, "curvature {:?}", s.world_positions[4]);
    assert!((s.world_positions[5][0] - 0.5).abs() < 1e-9, "curvatureRadius {:?}", s.world_positions[5]);
    // Analytic arc length of (2t, 4t - 4t^2) from t=0 to t=0.5 is 1.47894, polyline approximation is within 2%.
    let arc = s.world_positions[6][0];
    assert!((arc - 1.47894).abs() < 0.01, "arcLength {arc}");
}

#[test]
fn rational_nurbs_curve_evaluates_weighted_position() {
    let doc = parse_ma(
        r#"
createNode transform -n "curveTf";
createNode nurbsCurve -n "nc" -p "curveTf";
setAttr ".cc" -type "nurbsCurve" 2 1 0 yes 4 2 0 1 3 0 0 0 1 1 2 0 0.5 2 0 0 1;
createNode transform -n "probe";
createNode pointOnCurveInfo -n "poi";
setAttr ".pr" 0.5;
connectAttr "nc.ws" "poi.ic";
connectAttr "poi.px" "probe.tx";
connectAttr "poi.py" "probe.ty";
connectAttr "poi.pz" "probe.tz";
"#,
    );
    let nc = doc.nodes.iter().find(|n| n.name == "nc").unwrap();
    let curve = nc.nurbs_curve.as_ref().expect("rational nurbsCurve parsed");
    assert_eq!(curve.weights, vec![1.0, 0.5, 1.0]);
    assert_eq!(curve.cvs, vec![[0.0, 0.0, 0.0], [1.0, 2.0, 0.0], [2.0, 0.0, 0.0]]);
    let ev = MayaAnimEvaluator::new(&doc);
    let probe = ev.node_index_by_name("probe").unwrap();
    let (s, diag) = ev.evaluate_frame(0.0, &[probe]);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    let p = s.world_positions[0];
    // Weighted quad: numerator (0.25*P0 + 0.25*P1 + 0.25*P2) / denominator 0.75 = (1, 2/3, 0).
    assert!((p[0] - 1.0).abs() < 1e-9 && (p[1] - 2.0 / 3.0).abs() < 1e-9 && p[2].abs() < 1e-9, "{p:?}");
}

#[test]
fn curve_info_exposes_knots_weights_and_world_control_points() {
    let doc = parse_ma(
        r#"
createNode transform -n "curveTf";
setAttr ".t" -type "double3" 1 2 3;
createNode nurbsCurve -n "nc" -p "curveTf";
setAttr ".cc" -type "nurbsCurve" 1 2 0 no 3 3 0 1 2 3 0 0 0 10 0 0 10 10 0;
createNode curveInfo -n "ci";
connectAttr "nc.ws" "ci.ic";
createNode transform -n "probe";
connectAttr "ci.xv[1]" "probe.tx";
connectAttr "ci.yv[1]" "probe.ty";
connectAttr "ci.zv[1]" "probe.tz";
createNode transform -n "cpOut";
connectAttr "ci.cp[1]" "cpOut.tx";
createNode transform -n "knotOut";
connectAttr "ci.kn[2]" "knotOut.tx";
createNode transform -n "weightOut";
connectAttr "ci.wt[0]" "weightOut.tx";
createNode transform -n "curveTf2";
createNode nurbsCurve -n "nc2" -p "curveTf2";
setAttr ".cc" -type "nurbsCurve" 2 1 0 yes 4 2 0 1 3 0 0 0 1 1 2 0 0.5 2 0 0 1;
createNode curveInfo -n "ci2";
connectAttr "nc2.ws" "ci2.ic";
createNode transform -n "rationalWeightOut";
connectAttr "ci2.wt[1]" "rationalWeightOut.tx";
connectAttr "ci2.kn[1]" "rationalWeightOut.ty";
"#,
    );
    let ev = MayaAnimEvaluator::new(&doc);
    let idx = |n: &str| ev.node_index_by_name(n).unwrap();
    let names = ["probe", "knotOut", "weightOut", "rationalWeightOut", "cpOut"];
    let targets: Vec<i64> = names.iter().map(|n| idx(n)).collect();
    let (s, diag) = ev.evaluate_frame(0.0, &targets);
    assert!(diag.unsupported.is_empty(), "{:?}", diag.unsupported);
    let probe = s.world_positions[0];
    for (k, want) in [(0, 11.0), (1, 2.0), (2, 3.0)] {
        assert!((probe[k] - want).abs() < 1e-9, "world control point {probe:?}");
    }
    // Linear curve knot vector rebuilt as [0, 0, 1, 2, 2]; non-rational weights default to 1.
    assert!((s.world_positions[1][0] - 1.0).abs() < 1e-9, "knot {:?}", s.world_positions[1]);
    assert!((s.world_positions[2][0] - 1.0).abs() < 1e-9, "weight {:?}", s.world_positions[2]);
    assert!((s.world_positions[3][0] - 0.5).abs() < 1e-9, "rational weight {:?}", s.world_positions[3]);
    // Rational quadratic knot vector is [0, 0, 0, 1, 1, 1]; index 1 is the first interior repeat.
    assert!(s.world_positions[3][1].abs() < 1e-9, "rational knot {:?}", s.world_positions[3]);
    assert!((s.world_positions[4][0] - 11.0).abs() < 1e-9, "double3 array entry x {:?}", s.world_positions[4]);
}
