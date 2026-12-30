//! OpenTelemetry trace and span ids, as the exporter stores them: lowercase hex.

fn check_hex(s: &str, len: usize) -> Result<(), &'static str> {
    if s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else if len == 32 {
        Err("32 lowercase hex characters")
    } else {
        Err("16 lowercase hex characters")
    }
}

fn check_trace_id(s: &str) -> Result<(), &'static str> {
    check_hex(s, 32)
}

fn check_span_id(s: &str) -> Result<(), &'static str> {
    check_hex(s, 16)
}

string_newtype! {
    /// An OTel trace id: 32 lowercase hex characters, as in the raw tables' `TraceId`.
    pub struct TraceId, checked by check_trace_id;
}

string_newtype! {
    /// An OTel span id: 16 lowercase hex characters, as in the raw tables' `SpanId`.
    pub struct SpanId, checked by check_span_id;
}
