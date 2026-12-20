//! Exact recvOnlineMessage.MessageReceiver.Client codec and configured binding.
//!
//! The Android receiver kind is NOT inferred from SipGateway or an outbound
//! method name. Bind the original registered kind/object/domain explicitly.
//! No new message channel readiness, SMS classification, public endpoint or
//! socket is granted by this decoder.
//!
//! `Sip.MessageGw.Oid` is captured into a bounded cache owned by this original
//! receiver binding (native 523EC0 writes it to a module-global). It is scope
//! state only, never an identity, credential, routing override or ack proof.
use super::{
    batch_scheduler::IncomingBatchRequest,
    native_events::IncomingMessage,
    rpc_batch::BatchRequest,
    rpc_envelope::RpcRequest,
    rpc_pending::RpcConnectionScope,
    rpc_stream::{CodecError, Reader, RpcBytes, RpcProperty, Writer, MAX_FIELD_BYTES, MAX_MAP_ENTRIES},
    session::AttemptOwner,
};
use std::fmt;

pub const ONLINE_MESSAGE_METHOD: &str = "recvOnlineMessage.MessageReceiver.Client";

pub struct OnlineMessage<'a> {
    pub receiver_kind: &'a [u8],
    pub properties: Vec<RpcProperty<'a>>,
    pub body: &'a [u8],
}

impl fmt::Debug for OnlineMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("OnlineMessage(<redacted>)") }
}

pub fn decode_online_message(arguments: &[u8]) -> Result<OnlineMessage<'_>, CodecError> {
    let reader = Reader::versioned(arguments)?;
    decode_tagged_message(reader).or_else(|original| {
        decode_gateway_stream(Reader::versioned(arguments)?).map_err(|_| original)
    })
}

pub(super) fn decode_tagged_message(mut reader: Reader<'_>) -> Result<OnlineMessage<'_>, CodecError> {
    let receiver_kind = reader.bytes()?;
    if receiver_kind.is_empty() { return Err(CodecError::InvalidField); }
    let mut properties = reader.properties()?;
    let body = reader.bytes()?;
    let smgw = receiver_kind == super::smgw_text::SMGW_RECEIVER;
    if smgw { normalize_gateway_keys(&mut properties)?; }
    let has_stream = smgw && !reader.is_empty();
    // An optional opaque stream is never part of the text. A tagged SMS
    // can also carry its entire sender and body in the gateway properties.
    if has_stream { reader.bytes()?; }
    reader.finish()?;
    if has_stream || smgw && properties.iter().any(|p| matches!(p.key, b"MtcSmgwMessageFromKey" | b"MtcSmgwMessageKey")) {
        return gateway_text(properties, body);
    }
    Ok(OnlineMessage { receiver_kind, properties, body })
}

/// Jochen also accepts a map, text and opaque stream without a kind field.
/// Require explicit SMGW metadata; a generic "from" or IM text is insufficient.
pub(super) fn decode_gateway_stream(mut reader: Reader<'_>) -> Result<OnlineMessage<'_>, CodecError> {
    let mut properties = reader.properties()?;
    let body = reader.bytes()?;
    let _stream = reader.bytes()?;
    reader.finish()?;
    normalize_gateway_keys(&mut properties)?;
    gateway_text(properties, body)
}

// Accept the gateway's ASCII header spelling variants, not arbitrary chat
// aliases. Never let ordering choose between duplicate spellings of a key.
fn normalize_gateway_keys(properties: &mut [RpcProperty<'_>]) -> Result<(), CodecError> {
    const KEYS: [&[u8]; 4] = [b"Sip.Message.From", b"Sip.Message.Time", b"MtcSmgwMessageFromKey", b"MtcSmgwMessageKey"];
    let mut seen = [false; KEYS.len()];
    for property in properties {
        if let Some(index) = KEYS.iter().position(|key| property.key.eq_ignore_ascii_case(key)) {
            if seen[index] { return Err(CodecError::DuplicateKey); }
            seen[index] = true;
            property.key = KEYS[index];
        }
    }
    Ok(())
}

fn gateway_text<'a>(mut properties: Vec<RpcProperty<'a>>, body: &'a [u8]) -> Result<OnlineMessage<'a>, CodecError> {
    let field = |name: &[u8]| properties.iter().find(|p| p.key == name).map(|p| p.value);
    let from = field(b"Sip.Message.From");
    let alternate = field(b"MtcSmgwMessageFromKey");
    if from.is_some() && alternate.is_some() && from != alternate { return Err(CodecError::InvalidField); }
    let sender = from.or(alternate).ok_or(CodecError::InvalidField)?;
    let text = match field(b"MtcSmgwMessageKey") {
        Some(value) if body.is_empty() || value == body => value,
        Some(_) => return Err(CodecError::InvalidField),
        None => body,
    };
    if text.is_empty() || !super::smgw_text::valid_fields(text, sender, field(b"Sip.Message.Time")) {
        return Err(CodecError::InvalidField);
    }
    if from.is_none() {
        let key = properties.iter_mut().find(|p| p.key == b"MtcSmgwMessageFromKey").ok_or(CodecError::InvalidField)?;
        key.key = b"Sip.Message.From";
    }
    Ok(OnlineMessage { receiver_kind: super::smgw_text::SMGW_RECEIVER, properties, body: text })
}

/// Result streams have type0+boolean followed by the mandatory Common footer,
/// not request version words. This acknowledges only configured local delivery;
/// the eventual backend must await its real inbox consumer before accepting.
pub fn encode_online_message_result(accepted: bool) -> Result<RpcBytes, CodecError> {
    let mut writer = Writer::new();
    writer.boolean(accepted)?;
    writer.bytes(b"")?;
    Ok(writer.finish())
}

pub struct IncomingBinding<'a> {
    pub object_id: &'a [u8],
    pub domain: &'a [u8],
    pub receiver_kind: &'a [u8],
}

impl fmt::Debug for IncomingBinding<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("IncomingBinding(<redacted>)") }
}

/// Captured when the original authenticated ARC incarnation installs receivers,
/// not assigned while processing a packet. Exact kind only: native wildcard
/// registry and generic receivers are intentionally NOT accepted by this subset.
///
/// `Sip.MessageGw.Oid` from a received Sip.Request is written to a cache that
/// lives INSIDE this original receiver binding scope. Native 523EC0 writes the
/// same property into a module-global; this subset deliberately keeps it
/// scope-bound, bounded and zeroized instead of process-global state. The value
/// is never an identity, sender, credential or delivery-readiness proof.
pub struct IncomingDispatcher {
    owner: AttemptOwner,
    connection: RpcConnectionScope,
    object_id: Vec<u8>,
    domain: Vec<u8>,
    receiver_kind: Vec<u8>,
    latest_gateway_oid: std::sync::Mutex<Option<zeroize::Zeroizing<Vec<u8>>>>,
    native: Option<super::native_receiver::NativeReceiverBinding>,
}

const MAX_GATEWAY_OID_BYTES: usize = 256;

/// Native stores `Sip.MessageGw.Oid` as an opaque object reference and never
/// decodes it. Keep the same opacity: only a bounded non-empty value replaces
/// the cache, and its bytes are preserved verbatim.
fn usable_gateway_oid(value: &[u8]) -> bool { !value.is_empty() && value.len() <= MAX_GATEWAY_OID_BYTES }

impl fmt::Debug for IncomingDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("IncomingDispatcher(<redacted>)") }
}

impl IncomingDispatcher {
    pub(super) fn for_arc_session(owner: AttemptOwner, connection: RpcConnectionScope, binding: IncomingBinding<'_>)
        -> Result<Self, CodecError> {
        for value in [binding.object_id, binding.domain, binding.receiver_kind] {
            if value.is_empty() || value.iter().any(u8::is_ascii_control)
                || value.windows(4).any(|v| v == b"ENC(") { return Err(CodecError::InvalidField); }
            if value.len() > MAX_FIELD_BYTES { return Err(CodecError::TooLarge); }
        }
        if binding.receiver_kind.contains(&b'*') || !connection.is_open() { return Err(CodecError::InvalidField); }
        Ok(Self { owner, connection, object_id: binding.object_id.to_vec(), domain: binding.domain.to_vec(),
            receiver_kind: binding.receiver_kind.to_vec(), latest_gateway_oid: std::sync::Mutex::new(None), native: None })
    }

    pub(super) fn for_native_client(owner: AttemptOwner, scope: RpcConnectionScope, policy: std::sync::Arc<super::native_receiver::NativeReceiverPolicy>)
        -> Result<Self, CodecError> {
        let native = super::native_receiver::NativeReceiverBinding::original(owner.clone(), scope.clone(), policy)?;
        Ok(Self { owner, connection: scope, object_id: super::native_receiver::MESSAGE_OBJECT.to_vec(), domain: Vec::new(),
            receiver_kind: super::smgw_text::SMGW_RECEIVER.to_vec(), latest_gateway_oid: std::sync::Mutex::new(None), native: Some(native) })
    }

    pub(super) fn binding(&self) -> IncomingBinding<'_> {
        IncomingBinding { object_id: &self.object_id, domain: &self.domain, receiver_kind: &self.receiver_kind }
    }

    /// Latest in-scope `Sip.MessageGw.Oid` observed on an accepted Sip.Request.
    /// Scope closure retires the value with the binding; it is never global.
    pub fn latest_gateway_oid(&self) -> Option<Vec<u8>> {
        self.latest_gateway_oid.lock().unwrap_or_else(|poison| poison.into_inner())
            .as_ref().map(|oid| oid.to_vec())
    }

    fn record_gateway_oid(&self, properties: &[RpcProperty<'_>]) {
        let Some(value) = properties.iter().find(|p| p.key == b"Sip.MessageGw.Oid").map(|p| p.value) else { return; };
        // An empty/oversized value carries no usable oid: it does not replace a
        // previous reference and is never truncated into one.
        if !usable_gateway_oid(value) { return; }
        *self.latest_gateway_oid.lock().unwrap_or_else(|poison| poison.into_inner()) =
            Some(zeroize::Zeroizing::new(value.to_vec()));
    }

    pub(super) fn matches(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> bool {
        &self.owner == owner && self.connection.matches(scope) && self.connection.is_open() && !self.connection.session_revoked()
    }

    /// Returns no event for an unrelated original scope or an unsupported method
    /// before parsing its arguments. In-scope malformed routing is an error.
    pub fn on_batch_request(&self, request: &IncomingBatchRequest) -> Result<Option<IncomingMessage>, CodecError> {
        if !request.ticket().matches(&self.owner, &self.connection) { return Ok(None); }
        self.dispatch(&request.request(), super::native_receiver::ReceiverTransport::Batch)
    }

    pub(super) fn on_direct_request(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, request: &RpcRequest<'_>)
        -> Result<Option<IncomingMessage>, CodecError> {
        if !self.matches(owner, scope) { return Ok(None); }
        self.dispatch(&BatchRequest { method: request.method, arguments: request.arguments, metadata: request.metadata.clone() }, super::native_receiver::ReceiverTransport::Direct)
    }

    /// 积压提示是位置，不是消息正文；先匹配原对象/域再读取参数。
    pub(super) fn on_direct_offline_hint(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, request: &RpcRequest<'_>)
        -> Result<Option<i64>, CodecError> {
        if !self.matches(owner, scope) || request.method != super::rpc_offline::MORE_OFFLINE_METHOD.as_bytes() { return Ok(None); }
        self.offline_hint(&request.metadata, request.arguments, super::native_receiver::ReceiverTransport::Direct).map(Some)
    }
    pub(super) fn on_batch_offline_hint(&self, request: &IncomingBatchRequest) -> Result<Option<i64>, CodecError> {
        if !request.ticket().matches(&self.owner, &self.connection) { return Ok(None); }
        let request = request.request();
        if request.method != super::rpc_offline::MORE_OFFLINE_METHOD.as_bytes() { return Ok(None); }
        self.offline_hint(&request.metadata, request.arguments, super::native_receiver::ReceiverTransport::Batch).map(Some)
    }
    fn offline_hint(&self, metadata: &[RpcProperty<'_>], arguments: &[u8], transport: super::native_receiver::ReceiverTransport) -> Result<i64, CodecError> {
        if metadata.len() > MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
        for (index, property) in metadata.iter().enumerate() {
            if property.key.len() > MAX_FIELD_BYTES || property.value.len() > MAX_FIELD_BYTES { return Err(CodecError::TooLarge); }
            if metadata[..index].iter().any(|prior| prior.key == property.key) { return Err(CodecError::DuplicateKey); }
        }
        let property = |key: &[u8]| metadata.iter().find(|property| property.key == key).map(|property| property.value);
        if let Some(native) = &self.native {
            if !native.matches(&self.owner, &self.connection) { return Err(CodecError::InvalidField); }
            native.policy().validate(super::native_receiver::ReceiverObject::Message, metadata, transport)?;
        } else if property(b"id") != Some(self.object_id.as_slice()) || property(b"domain") != Some(self.domain.as_slice()) {
            return Err(CodecError::InvalidField);
        }
        super::rpc_offline::decode_more_offline(arguments)
    }

    fn dispatch(&self, request: &BatchRequest<'_>, transport: super::native_receiver::ReceiverTransport) -> Result<Option<IncomingMessage>, CodecError> {
        if request.method != ONLINE_MESSAGE_METHOD.as_bytes() { return Ok(None); }
        if request.metadata.len() > MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
        for (index, p) in request.metadata.iter().enumerate() {
            if p.key.len() > MAX_FIELD_BYTES || p.value.len() > MAX_FIELD_BYTES { return Err(CodecError::TooLarge); }
            if request.metadata[..index].iter().any(|prior| prior.key == p.key) { return Err(CodecError::DuplicateKey); }
        }
        let property = |key: &[u8]| request.metadata.iter().find(|p| p.key == key).map(|p| p.value);
        if let Some(native) = &self.native {
            if !native.matches(&self.owner, &self.connection) { return Err(CodecError::InvalidField); }
            native.policy().validate(super::native_receiver::ReceiverObject::Message, &request.metadata, transport)?;
        } else if property(b"id") != Some(self.object_id.as_slice()) || property(b"domain") != Some(self.domain.as_slice()) {
            return Err(CodecError::InvalidField);
        }
        // __magic is opaque native request dedup input, never interpreted as
        // credentials, text, a line id or a delivery-readiness assertion.
        let message = decode_online_message(request.arguments)?;
        if message.receiver_kind != self.receiver_kind { return Ok(None); }
        self.record_gateway_oid(&message.properties);
        let find = |key: &[u8]| message.properties.iter().find(|p| p.key == key).map(|p| p.value.to_vec());
        Ok(Some(IncomingMessage { body: message.body.to_vec(), from: find(b"Sip.Message.From"), time: find(b"Sip.Message.Time") }))
    }
}

#[cfg(test)]
#[path = "rpc_incoming_tests.rs"]
mod tests;
