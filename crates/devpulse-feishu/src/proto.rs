//! 飞书长连接 `pbbp2.Frame` 纯 Rust Protobuf 线协议编解码（无 prost / protoc 依赖）。
//!
//! 线格式定义：
//! - 1 (varint): SeqID (uint64)
//! - 2 (varint): LogID (uint64)
//! - 3 (varint): service (int32)
//! - 4 (varint): method (int32) — 0 = 控制帧（ping/pong），1 = 数据帧（事件/回调）
//! - 5 (bytes, repeated): Header { 1: key (string), 2: value (string) }
//! - 6 (bytes): payload_encoding (string)
//! - 7 (bytes): payload_type (string)
//! - 8 (bytes): payload (bytes)
//! - 9 (bytes): LogIDNew (string)

/// 飞书长连接二进制帧。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PbFrame {
    pub seq: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<(String, String)>,
    pub encoding: String,
    pub typ: String,
    pub payload: Vec<u8>,
    pub log_id_new: String,
}

impl PbFrame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_header(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if let Some((_, existing)) = self.headers.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
        } else {
            self.headers.push((key, value));
        }
    }

    pub fn ping(service: i32) -> Self {
        Self {
            service,
            method: 0,
            headers: vec![("type".into(), "ping".into())],
            ..Default::default()
        }
    }
}

const WIRE_VARINT: u64 = 0;
const WIRE_I64: u64 = 1;
const WIRE_BYTES: u64 = 2;
const WIRE_I32: u64 = 5;

fn append_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
            buf.push(byte);
        } else {
            buf.push(byte);
            break;
        }
    }
}

fn append_tag(buf: &mut Vec<u8>, field: u32, wire: u64) {
    append_varint(buf, ((field as u64) << 3) | wire);
}

fn append_bytes(buf: &mut Vec<u8>, field: u32, data: &[u8]) {
    append_tag(buf, field, WIRE_BYTES);
    append_varint(buf, data.len() as u64);
    buf.extend_from_slice(data);
}

fn consume_varint(input: &mut &[u8]) -> Result<u64, String> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    for _ in 0..10 {
        let Some((&b, rest)) = input.split_first() else {
            return Err("protobuf varint 意外截断".into());
        };
        *input = rest;
        result |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("protobuf varint 超过 10 字节".into())
}

fn consume_bytes<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], String> {
    let len = consume_varint(input)? as usize;
    if input.len() < len {
        return Err("protobuf bytes 长度越界".into());
    }
    let (head, rest) = input.split_at(len);
    *input = rest;
    Ok(head)
}

fn skip_field(wire: u64, input: &mut &[u8]) -> Result<(), String> {
    match wire {
        WIRE_VARINT => {
            consume_varint(input)?;
            Ok(())
        }
        WIRE_I64 => {
            if input.len() < 8 {
                return Err("protobuf fixed64 截断".into());
            }
            *input = &input[8..];
            Ok(())
        }
        WIRE_BYTES => {
            consume_bytes(input)?;
            Ok(())
        }
        WIRE_I32 => {
            if input.len() < 4 {
                return Err("protobuf fixed32 截断".into());
            }
            *input = &input[4..];
            Ok(())
        }
        other => Err(format!("不支持的 protobuf wire type: {other}")),
    }
}

/// 编码 `pbbp2.Frame`。
pub fn encode_frame(f: &PbFrame) -> Vec<u8> {
    let mut b = Vec::with_capacity(64 + f.payload.len());
    append_tag(&mut b, 1, WIRE_VARINT);
    append_varint(&mut b, f.seq);
    append_tag(&mut b, 2, WIRE_VARINT);
    append_varint(&mut b, f.log_id);
    append_tag(&mut b, 3, WIRE_VARINT);
    append_varint(&mut b, (f.service as u32) as u64);
    append_tag(&mut b, 4, WIRE_VARINT);
    append_varint(&mut b, (f.method as u32) as u64);
    for (k, v) in &f.headers {
        let mut hb = Vec::with_capacity(k.len() + v.len() + 8);
        append_bytes(&mut hb, 1, k.as_bytes());
        append_bytes(&mut hb, 2, v.as_bytes());
        append_bytes(&mut b, 5, &hb);
    }
    if !f.encoding.is_empty() {
        append_bytes(&mut b, 6, f.encoding.as_bytes());
    }
    if !f.typ.is_empty() {
        append_bytes(&mut b, 7, f.typ.as_bytes());
    }
    if !f.payload.is_empty() {
        append_bytes(&mut b, 8, &f.payload);
    }
    if !f.log_id_new.is_empty() {
        append_bytes(&mut b, 9, f.log_id_new.as_bytes());
    }
    b
}

/// 解码 `pbbp2.Frame`。
pub fn decode_frame(mut input: &[u8]) -> Result<PbFrame, String> {
    let mut f = PbFrame::default();
    while !input.is_empty() {
        let tag = consume_varint(&mut input)?;
        let field = (tag >> 3) as u32;
        let wire = tag & 0x07;
        match (field, wire) {
            (1, WIRE_VARINT) => f.seq = consume_varint(&mut input)?,
            (2, WIRE_VARINT) => f.log_id = consume_varint(&mut input)?,
            (3, WIRE_VARINT) => f.service = consume_varint(&mut input)? as u32 as i32,
            (4, WIRE_VARINT) => f.method = consume_varint(&mut input)? as u32 as i32,
            (5, WIRE_BYTES) => {
                let mut h = consume_bytes(&mut input)?;
                let mut key = String::new();
                let mut val = String::new();
                while !h.is_empty() {
                    let htag = consume_varint(&mut h)?;
                    let hfield = (htag >> 3) as u32;
                    let hwire = htag & 0x07;
                    if hwire == WIRE_BYTES {
                        let raw = consume_bytes(&mut h)?;
                        let s = String::from_utf8_lossy(raw).into_owned();
                        match hfield {
                            1 => key = s,
                            2 => val = s,
                            _ => {}
                        }
                    } else {
                        skip_field(hwire, &mut h)?;
                    }
                }
                f.headers.push((key, val));
            }
            (6, WIRE_BYTES) => f.encoding = String::from_utf8_lossy(consume_bytes(&mut input)?).into_owned(),
            (7, WIRE_BYTES) => f.typ = String::from_utf8_lossy(consume_bytes(&mut input)?).into_owned(),
            (8, WIRE_BYTES) => f.payload = consume_bytes(&mut input)?.to_vec(),
            (9, WIRE_BYTES) => f.log_id_new = String::from_utf8_lossy(consume_bytes(&mut input)?).into_owned(),
            (_, other) => skip_field(other, &mut input)?,
        }
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_event_and_ping_frames() {
        let original = PbFrame {
            seq: 42,
            log_id: 9876543210,
            service: 33554433,
            method: 1,
            headers: vec![
                ("type".into(), "event".into()),
                ("message_id".into(), "om_abc123".into()),
                ("sum".into(), "1".into()),
                ("seq".into(), "0".into()),
            ],
            encoding: "utf8".into(),
            typ: "event".into(),
            payload: br#"{"header":{"event_type":"im.message.receive_v1"}}"#.to_vec(),
            log_id_new: "log-xyz".into(),
        };
        let encoded = encode_frame(&original);
        let decoded = decode_frame(&encoded).unwrap();
        assert_eq!(decoded, original);
        assert_eq!(decoded.header("message_id"), Some("om_abc123"));

        let ping = PbFrame::ping(12345);
        let decoded_ping = decode_frame(&encode_frame(&ping)).unwrap();
        assert_eq!(decoded_ping.service, 12345);
        assert_eq!(decoded_ping.method, 0);
        assert_eq!(decoded_ping.header("type"), Some("ping"));
    }

    #[test]
    fn skips_unknown_fields_and_rejects_truncated() {
        let mut raw = encode_frame(&PbFrame::ping(99));
        // 追加未知字段 15 (fixed32)
        append_tag(&mut raw, 15, WIRE_I32);
        raw.extend_from_slice(&[1, 2, 3, 4]);
        let decoded = decode_frame(&raw).unwrap();
        assert_eq!(decoded.service, 99);

        assert!(decode_frame(&[0x08, 0x80]).is_err());
    }
}
