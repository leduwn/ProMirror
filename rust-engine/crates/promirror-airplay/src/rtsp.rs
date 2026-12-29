//! Bounded streaming RTSP/1.0 & HTTP/1.1 parser and response builder for AirPlay control channels.

use std::collections::BTreeMap;

pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtspRequest {
    pub method: String,
    pub uri: String,
    pub version: String,
    /// Lowercase header names -> trimmed values.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl RtspRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn cseq(&self) -> Option<&str> {
        self.header("cseq")
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseStatus {
    Incomplete,
    Complete { req: RtspRequest, consumed: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtspError {
    HeaderTooLarge,
    BodyTooLarge(usize),
    InvalidStartLine,
    InvalidHeaderLine,
    InvalidContentLength,
}

/// Parses one RTSP/1.0 or HTTP/1.1 request from a streaming TCP buffer without consuming
/// trailing bytes belonging to the next pipelined request.
pub fn try_parse_request(buf: &[u8]) -> Result<ParseStatus, RtspError> {
    let Some(hdr_end) = find_crlf_crlf(buf) else {
        if buf.len() > MAX_HEADER_BYTES {
            return Err(RtspError::HeaderTooLarge);
        }
        return Ok(ParseStatus::Incomplete);
    };

    if hdr_end > MAX_HEADER_BYTES {
        return Err(RtspError::HeaderTooLarge);
    }

    let head = std::str::from_utf8(&buf[..hdr_end]).map_err(|_| RtspError::InvalidStartLine)?;
    let mut lines = head.split("\r\n");
    let start_line = lines.next().ok_or(RtspError::InvalidStartLine)?;
    let mut parts = start_line.split_whitespace();
    let method = parts.next().ok_or(RtspError::InvalidStartLine)?.to_string();
    let uri = parts.next().ok_or(RtspError::InvalidStartLine)?.to_string();
    let version = parts
        .next()
        .ok_or(RtspError::InvalidStartLine)?
        .to_string();
    if parts.next().is_some() {
        return Err(RtspError::InvalidStartLine);
    }

    let mut headers = BTreeMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(RtspError::InvalidHeaderLine);
        };
        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
    }

    let content_len = match headers.get("content-length") {
        Some(raw) => {
            let n = raw
                .parse::<usize>()
                .map_err(|_| RtspError::InvalidContentLength)?;
            if n > MAX_BODY_BYTES {
                return Err(RtspError::BodyTooLarge(n));
            }
            n
        }
        None => 0,
    };

    let body_start = hdr_end + 4;
    let total_len = body_start + content_len;
    if buf.len() < total_len {
        return Ok(ParseStatus::Incomplete);
    }

    Ok(ParseStatus::Complete {
        req: RtspRequest {
            method,
            uri,
            version,
            headers,
            body: buf[body_start..total_len].to_vec(),
        },
        consumed: total_len,
    })
}

/// Serializes an RTSP/1.0 (or HTTP/1.1) response preserving protocol version & CSeq.
pub fn build_response(
    protocol: &str,
    status_code: u16,
    reason: &str,
    cseq: Option<&str>,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = String::with_capacity(256 + body.len());
    out.push_str(&format!("{protocol} {status_code} {reason}\r\n"));
    if let Some(seq) = cseq {
        out.push_str(&format!("CSeq: {seq}\r\n"));
    }
    out.push_str("Server: AirTunes/350.2\r\n");
    for (k, v) in extra_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        if let Some(ct) = content_type {
            out.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    } else {
        out.push_str("Content-Length: 0\r\n");
    }
    out.push_str("\r\n");

    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fragmented_and_pipelined_rtsp_requests() {
        let req1 = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nUser-Agent: AirPlay/740.1\r\n\r\n";
        let req2 = b"POST /pair-setup RTSP/1.0\r\nCSeq: 2\r\nContent-Length: 4\r\n\r\nABCD";

        // Fragmented first request
        assert_eq!(try_parse_request(&req1[..15]).unwrap(), ParseStatus::Incomplete);

        // Combined buffer with two pipelined requests
        let mut combined = Vec::new();
        combined.extend_from_slice(req1);
        combined.extend_from_slice(req2);

        let (r1, c1) = match try_parse_request(&combined).unwrap() {
            ParseStatus::Complete { req, consumed } => (req, consumed),
            ParseStatus::Incomplete => panic!("expected req1 complete"),
        };
        assert_eq!(r1.method, "OPTIONS");
        assert_eq!(r1.cseq(), Some("1"));
        assert!(r1.body.is_empty());

        let (r2, c2) = match try_parse_request(&combined[c1..]).unwrap() {
            ParseStatus::Complete { req, consumed } => (req, consumed),
            ParseStatus::Incomplete => panic!("expected req2 complete"),
        };
        assert_eq!(r2.method, "POST");
        assert_eq!(r2.uri, "/pair-setup");
        assert_eq!(r2.cseq(), Some("2"));
        assert_eq!(r2.body, b"ABCD");
        assert_eq!(c1 + c2, combined.len());
    }

    #[test]
    fn rejects_oversized_content_length() {
        let bad = b"POST /fp-setup RTSP/1.0\r\nContent-Length: 99999999\r\n\r\n";
        assert!(matches!(try_parse_request(bad), Err(RtspError::BodyTooLarge(_))));
    }

    #[test]
    fn serializes_rtsp_response_with_binary_body() {
        let resp = build_response(
            "RTSP/1.0",
            200,
            "OK",
            Some("3"),
            Some("application/x-apple-binary-plist"),
            &[],
            &[0x62, 0x70, 0x6C, 0x69, 0x73, 0x74],
        );
        let head_end = find_crlf_crlf(&resp).unwrap();
        let head = std::str::from_utf8(&resp[..head_end]).unwrap();
        assert!(head.contains("RTSP/1.0 200 OK"));
        assert!(head.contains("CSeq: 3"));
        assert!(head.contains("Content-Length: 6"));
        assert_eq!(&resp[head_end + 4..], &[0x62, 0x70, 0x6C, 0x69, 0x73, 0x74]);
    }
}
