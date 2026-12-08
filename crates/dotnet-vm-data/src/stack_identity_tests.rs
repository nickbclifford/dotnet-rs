use crate::stack::FrameStack;

#[test]
fn segment_identities_are_distinct_and_survive_clear() {
    let mut first_segment = FrameStack::new();
    let second_segment = FrameStack::new();
    let first_id = first_segment.segment_id();
    assert_ne!(first_id, second_segment.segment_id());

    first_segment.clear();
    assert_eq!(first_segment.segment_id(), first_id);
}
