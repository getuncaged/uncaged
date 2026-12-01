//! A minimal Server-Sent Events line decoder.
//!
//! Both the Anthropic and OpenAI streaming APIs send newline-delimited frames
//! where the JSON payload is on a `data:` line. We don't need full SSE
//! semantics (event types, multi-line data, retry) — just the `data:` payloads.

/// Accumulates bytes and yields complete `data:` payloads as they arrive.
///
/// Bytes are kept until a line is complete, so a multi-byte character split
/// across network chunks decodes intact. That matters for reasoning: an
/// Anthropic thinking block must be sent back exactly as it arrived.
#[derive(Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of bytes; returns any newly-complete `data:` payloads.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(rest) = line.strip_prefix("data:") {
                out.push(rest.trim().to_string());
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "sse_tests.rs"]
mod tests;
