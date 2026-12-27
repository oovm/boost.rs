use sparkle_types::{CloseReason, MICROS_PER_SECOND, Micros, ResourceHandle, SparkError, Tick, codes};

#[test]
fn handle_roundtrip_and_code_display() {
    let h = ResourceHandle::from_parts(7, 3);
    assert_eq!(ResourceHandle::from_bits(h.to_bits()), h);
    assert_eq!(h.index(), 7);
    assert_eq!(h.generation(), 3);
    let e = SparkError::new(codes::invalid_argument());
    assert!(e.to_string().contains('.'));
    assert_ne!(CloseReason::UserRequested, CloseReason::WindowClosed);
    assert_eq!(Tick(2).0 * 60, 120);
    assert_eq!(Micros(1_000_000).as_micros(), MICROS_PER_SECOND);
}
