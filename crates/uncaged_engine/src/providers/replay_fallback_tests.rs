use super::*;

#[test]
fn dropped_blocks_stay_with_their_conversation() {
    let a = block_id("sig-a");
    let b = block_id("sig-b");
    assert_ne!(a, b);
    assert_eq!(a, block_id("sig-a"));
    drop_blocks("gh106-conversation-1", vec![a]);
    drop_blocks("gh106-conversation-1", vec![b]);
    drop_blocks("gh106-conversation-1", Vec::new());
    assert_eq!(dropped("gh106-conversation-1"), HashSet::from([a, b]));
    assert!(dropped("gh106-conversation-2").is_empty());
}
