//! A large Agent catalog is mostly invariant between collections. Compress
//! that portion once, keeping the response timestamp fresh for each request.
use crate::{ok, sources::Payload};
use axum::{
    http::{HeaderMap, header::ACCEPT_ENCODING},
    response::{IntoResponse, Response},
};
use crc32fast::Hasher;
use flate2::{Compression, write::GzEncoder};
use miobridge_protocol::iso_now;
use std::{
    io::{self, Write},
    sync::Arc,
};

const THRESHOLD: usize = 8 * 1024;
const PREFIX: &[u8] = br#"{"success":true,"data":"#;

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.trim().split(';');
            if !parts
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("gzip"))
            {
                return false;
            }
            parts.all(|parameter| {
                parameter.trim().split_once('=').is_some_and(|(key, val)| {
                    key.trim().eq_ignore_ascii_case("q")
                        && val.trim().parse::<f32>().is_ok_and(|n| n > 0.0 && n <= 1.0)
                })
            })
        })
}

pub(super) struct GzipPrefix {
    bytes: Vec<u8>,
    checksum: Hasher,
    size: u32,
}

impl GzipPrefix {
    fn prepare(data: &[u8]) -> io::Result<Option<Self>> {
        let mut stream = GzEncoder::new(Vec::new(), Compression::fast());
        let mut checksum = Hasher::new();
        for part in [PREFIX, data] {
            stream.write_all(part)?;
            checksum.update(part);
        }
        // A sync flush ends at a byte boundary so every response can have
        // its own final block. Fall back to identity if the compressor did
        // not produce that boundary or the saving is too small.
        stream.flush()?;
        let bytes = std::mem::take(stream.get_mut());
        if !bytes.ends_with(&[0, 0, 255, 255]) || bytes.len() > data.len() / 2 {
            return Ok(None);
        }
        Ok(Some(Self {
            bytes,
            checksum,
            size: (PREFIX.len() + data.len()) as u32,
        }))
    }
    fn finish(&self) -> Vec<u8> {
        let tail = format!(r#","timestamp":"{}"}}"#, iso_now());
        let len = u16::try_from(tail.len()).expect("ISO timestamp fits a stored block");
        let mut checksum = self.checksum.clone();
        checksum.update(tail.as_bytes());
        let mut result = Vec::with_capacity(self.bytes.len() + tail.len() + 13);
        result.extend_from_slice(&self.bytes);
        // RFC 1951 §3.2.4. One final uncompressed block with LEN and NLEN.
        result.push(1);
        result.extend_from_slice(&len.to_le_bytes());
        result.extend_from_slice(&(!len).to_le_bytes());
        result.extend_from_slice(tail.as_bytes());
        // RFC 1952 §2.3.1. Trailer for the complete single gzip member.
        result.extend_from_slice(&checksum.finalize().to_le_bytes());
        result.extend_from_slice(&self.size.wrapping_add(u32::from(len)).to_le_bytes());
        result
    }
}

pub(super) async fn catalog(data: &Arc<Payload>, headers: &HeaderMap) -> Response {
    if data.encoded.get().len() >= THRESHOLD && accepts_gzip(headers) {
        let compressed = data
            .compressed
            .get_or_init(|| async {
                let snapshot = data.clone();
                tokio::task::spawn_blocking(move || {
                    GzipPrefix::prepare(snapshot.encoded.get().as_bytes())
                })
                .await
                .ok()?
                .ok()?
            })
            .await;
        if let Some(prefix) = compressed {
            return (
                [
                    ("content-type", "application/json"),
                    ("content-encoding", "gzip"),
                ],
                prefix.finish(),
            )
                .into_response();
        }
    }
    ok(&data.encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use serde_json::{Value, json};
    use std::io::Read;

    #[test]
    fn encoding_is_explicit_and_zero_quality_disables_it() {
        let mut headers = HeaderMap::new();
        assert!(!accepts_gzip(&headers));
        for (value, expected) in [
            ("gzip", true),
            ("br, gzip, deflate", true),
            ("GZip; q=0.5", true),
            ("gzip;q=0, br", false),
            ("gzip;q=0.000", false),
            ("gzip;q=bogus", false),
            ("x-gzip", false),
            ("*", false),
            ("identity", false),
        ] {
            headers.insert(ACCEPT_ENCODING, value.parse().unwrap());
            assert_eq!(accepts_gzip(&headers), expected, "{value}");
        }
    }
    #[test]
    fn each_delivery_decodes_as_a_single_complete_member() -> anyhow::Result<()> {
        for size in [1024, 16384, 32768, 100_000, 512_000] {
            let data = json!({"label":"订阅来源","text":"a".repeat(size)});
            let prefix = GzipPrefix::prepare(data.to_string().as_bytes())?.unwrap();
            for _ in 0..2 {
                let compressed = prefix.finish();
                let mut decoded = String::new();
                GzDecoder::new(compressed.as_slice()).read_to_string(&mut decoded)?;
                let body: Value = serde_json::from_str(&decoded)?;
                assert_eq!(body["success"], true);
                assert_eq!(body["data"], data);
                assert!(body["timestamp"].as_str().unwrap().ends_with('Z'));
            }
        }
        Ok(())
    }
}
