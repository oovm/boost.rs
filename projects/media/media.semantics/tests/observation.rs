use std::collections::BTreeMap;

use media_semantics::{
    BackendSpec, ObservationRequest, ObservationSession, SemanticsErrorCode, TimeCheckpoint, ViewKind, ViewSpec,
};

#[test]
fn one_ticket_binds_color_depth_id_pick_and_refuses_misaligned_channels() {
    let session = ObservationSession::new(3);
    let request = ObservationRequest {
        channels: vec!["color".into(), "depth".into(), "id".into(), "pick".into()],
        ..ObservationRequest::default()
    };
    let ticket = session.issue(&request).expect("issue");
    assert_eq!(ticket.revision, 3);
    assert_eq!(session.revision().expect("rev"), 3);

    let mut outputs = BTreeMap::new();
    outputs.insert("color".to_owned(), "rgba");
    outputs.insert("depth".to_owned(), "f32");
    outputs.insert("id".to_owned(), "u32");
    let missing = session.bind(ticket.clone(), outputs.clone()).unwrap_err();
    assert_eq!(missing.code(), SemanticsErrorCode::MissingChannel);
    outputs.insert("pick".to_owned(), "use#7");

    let mut extra = outputs.clone();
    extra.insert("normal".to_owned(), "f32");
    assert_eq!(session.bind(ticket.clone(), extra).unwrap_err().code(), SemanticsErrorCode::UnexpectedChannel);

    let observed = session.bind(ticket.clone(), outputs).expect("bind");
    assert_eq!(observed.ticket, ticket);
    assert_eq!(observed.channel("pick"), Some(&"use#7"));
}

#[test]
fn observation_does_not_advance_state_and_view_changes_need_no_revision_bump() {
    let session = ObservationSession::new(5);
    let first = session.issue(&ObservationRequest { view: ViewSpec { lod: 0, ..ViewSpec::default() }, ..ObservationRequest::default() }).expect("first");
    let second_request = ObservationRequest {
        camera: media_semantics::CameraSnapshot { eye: [9.0, 0.0, 0.0], ..Default::default() },
        view: ViewSpec { kind: ViewKind::Perspective, lod: 2, ..ViewSpec::default() },
        ..ObservationRequest::default()
    };
    let second = session.issue(&second_request).expect("second");
    assert_ne!(first.id, second.id);
    assert_eq!(first.revision, second.revision, "切换相机/视图/LOD 只换派生观察");
    assert_eq!(session.revision().expect("rev"), 5, "观察不推进修订");
    assert_eq!(session.issue(&ObservationRequest { time: Some(TimeCheckpoint::from_millis(250).unwrap()), ..ObservationRequest::default() }).expect("timed").time.unwrap().millis(), 250);
}

#[test]
fn advancing_revision_invalidates_old_tickets_until_new_issue() {
    let session = ObservationSession::new(1);
    let old = session.issue(&ObservationRequest::default()).expect("old");
    session.advance(2).expect("advance");
    assert_eq!(session.validate(&old).unwrap_err().code(), SemanticsErrorCode::StaleRevision);
    let fresh = session.issue(&ObservationRequest::default()).expect("fresh");
    assert_eq!(fresh.revision, 2);
    assert!(session.validate(&fresh).is_ok());
}

#[test]
fn closing_session_makes_old_ticket_pick_and_export_bind_stably_fail() {
    let session = ObservationSession::new(4);
    let ticket = session.issue(&ObservationRequest::default()).expect("ticket");
    let clone = session.clone();
    session.close();
    assert!(!clone.is_open());
    assert_eq!(clone.validate(&ticket).unwrap_err().code(), SemanticsErrorCode::SessionClosed);
    let mut outputs = BTreeMap::new();
    outputs.insert("color".to_owned(), "rgba");
    assert_eq!(clone.bind(ticket, outputs).unwrap_err().code(), SemanticsErrorCode::SessionClosed);
    assert_eq!(clone.issue(&ObservationRequest::default()).unwrap_err().code(), SemanticsErrorCode::SessionClosed);
    assert_eq!(clone.revision().unwrap_err().code(), SemanticsErrorCode::SessionClosed);
}

#[test]
fn foreign_ticket_and_bad_request_are_rejected_explicitly() {
    let a = ObservationSession::new(1);
    let b = ObservationSession::new(1);
    let ticket = a.issue(&ObservationRequest::default()).expect("ticket");
    assert_eq!(b.validate(&ticket).unwrap_err().code(), SemanticsErrorCode::ForeignSession);
    let empty = ObservationRequest { channels: vec![], ..ObservationRequest::default() };
    assert_eq!(a.issue(&empty).unwrap_err().code(), SemanticsErrorCode::InvalidObservationRequest);
    let duplicated = ObservationRequest { channels: vec!["color".into(), "color".into()], ..ObservationRequest::default() };
    assert_eq!(a.issue(&duplicated).unwrap_err().code(), SemanticsErrorCode::InvalidObservationRequest);
    assert!(TimeCheckpoint::from_millis(-1).is_err());
    let backend = BackendSpec::cpu();
    assert!(!backend.gpu && !backend.degraded);
}