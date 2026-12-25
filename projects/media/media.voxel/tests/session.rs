use geometry::Rgba;
use media_semantics::{EvolutionStep, ObservationRequest, TimeCheckpoint};
use media_voxel::{EditOp, EditSpec, Shading, VoxelEntry, VoxelSession, VoxelSpec, static_color_request};

fn empty_spec() -> VoxelSpec {
    VoxelSpec { width: None, height: None, background: None, voxels: Vec::new(), instances: Vec::new(), materials: Vec::new(), edits: Vec::new() }
}

fn spec() -> VoxelSpec {
    let mut spec = empty_spec();
    spec.voxels.push(VoxelEntry {
        at: [0, 0, 0],
        color: Some("#ff0000".to_owned()),
        material: None,
    });
    spec
}

#[test]
fn full_resident_loop_open_apply_observe_pick_undo_save_reopen_close() {
    let mut session = VoxelSession::open(spec()).expect("open");
    assert_eq!(session.revision().unwrap(), 0);
    let pin = session.snapshot().unwrap();
    let first = session
        .apply(Some(0), |_scene, patches| patches.paint([1, 0, 0], Some("#00ff00"), None))
        .expect("paint");
    assert_eq!(first.revision, 1);
    assert!(!first.impact.is_empty());

    let request = static_color_request();
    let ticket = session.issue_ticket(&request).unwrap();
    assert_eq!(ticket.revision, 1);
    let observed = session
        .observe_preview(&ticket, 32, 32, Rgba([0, 0, 0, 255]), Shading::default())
        .unwrap();
    assert!(observed.channel("color").is_some());
    let pick = session.pick(&ticket, [1, 0, 0]).unwrap();
    assert_eq!(pick.color, Rgba([0, 255, 0, 255]));
    assert_eq!(pick.revision, 1);
    // 冻结快照仍是修订 0，不含后续贡献。
    assert_eq!(pin.revision().unwrap(), 0);
    assert_eq!(pin.read_scene().unwrap().grid().unwrap().get([1, 0, 0]), None);

    let saved = session.save().unwrap();
    let mut reopened = VoxelSession::open_text(&saved).expect("reopen");
    assert_eq!(reopened.revision().unwrap(), 1);
    assert_eq!(reopened.grid().unwrap().get([1, 0, 0]), Some(Rgba([0, 255, 0, 255])));

    reopened.apply(Some(1), |_scene, patches| patches.paint([2, 0, 0], Some("#0000ff"), None)).unwrap();
    let restored = reopened.undo(Some(2)).unwrap();
    assert_eq!(restored, 3);
    assert_eq!(reopened.grid().unwrap().get([2, 0, 0]), None);
    assert_eq!(reopened.redo(Some(3)).unwrap(), 4);
    assert_eq!(reopened.grid().unwrap().get([2, 0, 0]), Some(Rgba([0, 0, 255, 255])));

    let old_ticket = reopened.issue_ticket(&request).unwrap();
    let closed_pin = { reopened.snapshot().unwrap() };
    reopened.close();
    assert!(!reopened.is_open());
    assert_eq!(reopened.revision().unwrap_err().to_string().contains("closed"), true);
    assert!(reopened.snapshot().is_err());
    assert!(reopened.save().is_err());
    assert!(reopened.observe_preview(&old_ticket, 32, 32, Rgba([0, 0, 0, 255]), Shading::default()).is_err());
    assert!(reopened.pick(&old_ticket, [0, 0, 0]).is_err());
    assert!(closed_pin.read_scene().is_err());
}

#[test]
fn observation_does_not_advance_state_and_stale_ticket_fails() {
    let mut session = VoxelSession::open(spec()).unwrap();
    let before = session.run_state().unwrap().clone();
    let request = static_color_request();
    let ticket = session.issue_ticket(&request).unwrap();
    let _ = session.observe_preview(&ticket, 16, 16, Rgba([0, 0, 0, 255]), Shading::default()).unwrap();
    let _ = session.pick(&ticket, [0, 0, 0]).unwrap();
    assert_eq!(session.run_state().unwrap(), &before, "观察不得推进 tick");

    session.advance_evolution(EvolutionStep::AdvanceTime { to_millis: 500 }).unwrap();
    assert_eq!(session.run_state().unwrap().tick, 1);
    assert!(session.undo_evolution().unwrap());
    assert_eq!(session.run_state().unwrap().tick, 0);
    assert!(session.redo_evolution().unwrap());
    assert_eq!(session.run_state().unwrap().tick, 1);

    session.apply(Some(0), |_scene, patches| patches.paint([2, 0, 0], Some("#0000ff"), None)).unwrap();
    assert!(session.observe_preview(&ticket, 16, 16, Rgba([0, 0, 0, 255]), Shading::default()).is_err(), "旧修订票据必须失效");
}

#[test]
fn ticket_time_fixes_time_filtered_edits() {
    let mut spec = empty_spec();
    spec.voxels.push(VoxelEntry { at: [0, 0, 0], color: Some("#ff0000".to_owned()), material: None });
    spec.edits.push(EditSpec {
        at: 1.0,
        op: EditOp::Fill {
            min: [5, 0, 0],
            max: [5, 0, 0],
            color: Some("#00ff00".to_owned()),
            material: None,
        },
    });
    let session = VoxelSession::open(spec).unwrap();
    let request = ObservationRequest { time: Some(TimeCheckpoint::zero()), ..static_color_request() };
    let before = session.issue_ticket(&request).unwrap();
    assert!(session.pick(&before, [5, 0, 0]).is_err(), "t=0 时时间化编辑尚未生效");
    let request = ObservationRequest { time: Some(TimeCheckpoint::from_millis(2000).unwrap()), ..static_color_request() };
    let after = session.issue_ticket(&request).unwrap();
    assert_eq!(session.pick(&after, [5, 0, 0]).unwrap().color, Rgba([0, 255, 0, 255]));
}


