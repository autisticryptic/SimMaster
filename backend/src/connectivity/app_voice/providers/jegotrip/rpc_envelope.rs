//! Recovered Common RPC envelopes, after authenticated transport processing.
//!
//! These are not TCP/TLS frames. Object routing, __magic deduplication, pending
//! operation ownership and authorization belong to the backend, not the codec.
use super::rpc_stream::{CodecError, Reader, RpcBytes, RpcProperty, Writer};
use std::fmt;

pub struct RpcRequest<'a> {
    pub call_id: i32,
    pub metadata: Vec<RpcProperty<'a>>,
    pub method: &'a [u8],
    pub arguments: &'a [u8],
}

impl fmt::Debug for RpcRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RpcRequest").field("call_id", &self.call_id)
            .field("metadata_entries", &self.metadata.len()).field("data", &"<redacted>").finish()
    }
}

pub struct RpcReply<'a> {
    pub call_id: i32,
    pub result_code: u32,
    pub result_stream: &'a [u8],
}

impl fmt::Debug for RpcReply<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RpcReply").field("call_id", &self.call_id)
            .field("result_code", &self.result_code).field("data", &"<redacted>").finish()
    }
}

fn require_call_id(id: i32) -> Result<(), CodecError> {
    if id <= 0 { Err(CodecError::InvalidCallId) } else { Ok(()) }
}

pub fn encode_request(call_id: i32, metadata: &[RpcProperty<'_>], method: &[u8],
    arguments: &[u8]) -> Result<RpcBytes, CodecError> {
    require_call_id(call_id)?;
    if method.is_empty() { return Err(CodecError::InvalidField); }
    let mut writer = Writer::new();
    writer.i32(call_id)?;
    writer.properties(metadata)?;
    writer.bytes(method)?;
    writer.bytes(arguments)?;
    Ok(writer.finish())
}

/// The server-first Jegotrip agent uses an ordered map, unlike the native
/// Common codec's length-sorted properties. Do not change normal RPCs or
/// accept arbitrary metadata here. The domain is a public routing namespace.
pub(super) fn encode_router_agent(call_id: i32, prefix: [u8; 12], method: &[u8], arguments: &[u8])
    -> Result<RpcBytes, CodecError> {
    require_call_id(call_id)?;
    let connect = match method {
        b"clientConnect1.RouterClient.Common" | b"clientConnect2.RouterClient.Common" => true,
        b"clientResolveHosts.RouterClient.Common" => false,
        _ => return Err(CodecError::InvalidField),
    };
    let mut magic = [0u8; 16];
    magic[..12].copy_from_slice(&prefix);
    magic[12..].copy_from_slice(&call_id.to_be_bytes());
    let mut w = Writer::new();
    w.i32(call_id)?;
    w.u32(if connect { 4 } else { 3 })?;
    w.bytes(b"domain")?; w.bytes(b"102286")?;
    w.bytes(b"id")?; w.bytes(b"Router")?;
    if connect { w.bytes(b"arcVer")?; w.bytes(b"16777216")?; }
    w.bytes(b"__magic")?; w.bytes(&magic)?;
    w.bytes(method)?; w.bytes(arguments)?;
    Ok(w.finish())
}

/// The direct AccountEntry agent puts the service domain before the object id.
/// The Common actor has already bound that id. Other profiles keep their
/// original canonical encoding, including duplicate-key validation.
pub(super) fn encode_entry_request(id: i32, metadata: &[RpcProperty<'_>], method: &[u8], arguments: &[u8])
    -> Result<RpcBytes, CodecError> {
    let (domain, magic, locate, object, credential) = match metadata {
        [domain, magic, locate, object] if method == super::rpc_bootstrap::GET_APP_CONFIGS_METHOD.as_bytes() =>
            (domain, magic, locate, object, None),
        [domain, magic, locate, pwd, object] if method == super::rpc_login::LOGIN_SESSION_METHOD.as_bytes() && pwd.key == b"pwd" =>
            (domain, magic, locate, object, Some(pwd)),
        _ => return encode_request(id, metadata, method, arguments),
    };
    if domain.key != b"domain" || domain.value != b"102286" || object.key != b"id" || object.value != b"AccountEntry"
        || magic.key != b"__magic" || magic.value.len() != 16 || locate.key != b"__locate" || locate.value != b"direct" {
        return encode_request(id, metadata, method, arguments);
    }
    require_call_id(id)?;
    let mut w = Writer::new();
    w.i32(id)?; w.u32(metadata.len() as u32)?;
    for field in [domain, object].into_iter().chain(credential).chain([magic, locate]) {
        w.bytes(field.key)?; w.bytes(field.value)?;
    }
    w.bytes(method)?; w.bytes(arguments)?;
    Ok(w.finish())
}

pub fn decode_request(bytes: &[u8]) -> Result<RpcRequest<'_>, CodecError> {
    let mut reader = Reader::new(bytes)?;
    let call_id = reader.i32()?;
    require_call_id(call_id)?;
    let metadata = reader.properties()?;
    let method = reader.bytes()?;
    if method.is_empty() { return Err(CodecError::InvalidField); }
    let arguments = reader.bytes()?;
    reader.finish()?;
    Ok(RpcRequest { call_id, metadata, method, arguments })
}

/// Common result envelope; method-specific stream includes its terminal footer.
pub fn encode_reply(call_id: i32, result_code: u32, result_stream: &[u8]) -> Result<RpcBytes, CodecError> {
    require_call_id(call_id)?;
    let mut writer = Writer::new();
    writer.i32(call_id)?;
    writer.u32(result_code)?;
    writer.bytes(result_stream)?;
    Ok(writer.finish())
}

/// Nonzero result codes are preserved; callers must never treat them as success.
pub fn decode_reply(bytes: &[u8]) -> Result<RpcReply<'_>, CodecError> {
    let mut reader = Reader::new(bytes)?;
    let call_id = reader.i32()?;
    require_call_id(call_id)?;
    let result_code = reader.u32()?;
    let result_stream = reader.bytes()?;
    reader.finish()?;
    Ok(RpcReply { call_id, result_code, result_stream })
}

#[cfg(test)]
#[path = "rpc_envelope_tests.rs"]
mod tests;
