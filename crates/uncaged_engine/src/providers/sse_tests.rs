use super::SseDecoder;

#[test]
fn a_character_split_across_chunks_decodes_intact() {
    let frame = "data: {\"thinking\":\"naïve – ok\"}\n\n".as_bytes();
    // Split inside the two-byte "ï".
    let split = frame.iter().position(|&byte| byte == 0xC3).unwrap() + 1;

    let mut decoder = SseDecoder::new();
    assert!(decoder.push(&frame[..split]).is_empty());
    assert_eq!(
        decoder.push(&frame[split..]),
        vec!["{\"thinking\":\"naïve – ok\"}".to_string()]
    );
}

#[test]
fn only_data_lines_are_payloads() {
    let mut decoder = SseDecoder::new();
    let payloads = decoder.push(b"event: ping\r\ndata: {}\r\n\r\n: comment\ndata: [DONE]\n");
    assert_eq!(payloads, vec!["{}".to_string(), "[DONE]".to_string()]);
}
