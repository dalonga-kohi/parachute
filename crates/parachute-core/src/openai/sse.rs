//! Incremental Server-Sent Events parser for the HTTP streaming fallback.

/// Feed raw bytes; get back the `data` payload of each completed event (multi-line data joined by '\n').
/// Comment lines and `[DONE]` are dropped.
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.line(&String::from_utf8_lossy(&line), &mut out);
        }
        out
    }

    /// Flush a trailing event that wasn't followed by a blank line.
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest).trim_end_matches('\r').to_owned();
            self.line(&line, &mut out);
        }
        self.dispatch(&mut out);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<String>) {
        if line.is_empty() {
            self.dispatch(out);
        } else if line.starts_with(':') {
            // comment / keep-alive
        } else if let Some(rest) = line.strip_prefix("data:") {
            self.data.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
        } else if line == "data" {
            self.data.push(String::new());
        }
        // `event:`, `id:`, `retry:` are not needed: every payload carries its own "type".
    }

    fn dispatch(&mut self, out: &mut Vec<String>) {
        if self.data.is_empty() {
            return;
        }
        let payload = self.data.join("\n");
        self.data.clear();
        if payload.trim() != "[DONE]" {
            out.push(payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_chunks() {
        let mut p = SseParser::default();
        let mut got = p.feed(b"event: response.created\ndata: {\"type\":\"response.cr");
        assert!(got.is_empty());
        got.extend(p.feed(b"eated\"}\r\n\r\n: ping\n\ndata: {\"a\":\n"));
        got.extend(p.feed(b"data: 1}\n\ndata: [DONE]\n\n"));
        assert_eq!(got, vec!["{\"type\":\"response.created\"}".to_owned(), "{\"a\":\n1}".to_owned()]);
    }

    #[test]
    fn utf8_across_chunks_and_finish() {
        let mut p = SseParser::default();
        let s = "data: {\"t\":\"zażółć\"}".as_bytes();
        let (a, b) = s.split_at(14);
        assert!(p.feed(a).is_empty());
        assert!(p.feed(b).is_empty());
        assert_eq!(p.finish(), vec!["{\"t\":\"zażółć\"}".to_owned()]);
    }
}
